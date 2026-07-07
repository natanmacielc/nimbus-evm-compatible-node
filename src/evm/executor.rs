//! Transaction execution: raw bytes in, applied state and a receipt out.
//!
//! This is the seam between the Ethereum transaction format (alloy) and the EVM
//! (revm), and between the EVM and our persistence layer. The flow for one
//! transaction is:
//!
//! 1. Decode the EIP-2718 envelope and recover the sender from its signature.
//! 2. Translate it into a revm [`TxEnv`] and run it against a [`StateDb`] view
//!    of current storage, under a block environment supplied by the caller.
//! 3. Persist the resulting state diff (balances, nonces, code, slots) back to
//!    storage, then summarize the outcome as an [`Execution`] for receipt-building.
//!
//! Design choices (documented in the README):
//! - **Fee model.** The block base fee is zero and we pass the transaction's
//!   *effective* gas price straight to revm, dropping the 1559 max/priority
//!   split and any access list. Gas is still charged to the sender (so balances
//!   change observably), but exact gas accounting is intentionally simplified —
//!   we assert receipt status and state, not precise gas, in tests.
//! - **Reverts are not errors.** A transaction that reverts executed
//!   successfully from the node's perspective: its nonce/gas effects are applied
//!   and it yields a status-0 receipt. Only pre-execution rejection (bad nonce,
//!   insufficient funds, undecodable bytes, bad signature) is an [`ExecutionError`].

use alloy_consensus::TxEnvelope;
use alloy_consensus::transaction::{SignerRecoverable, Transaction};
use alloy_eips::eip2718::Decodable2718;
use alloy_primitives::{Address, B256, Bytes, Log, TxKind, U256, keccak256};
use revm::context::result::{ExecutionResult, ResultAndState};
use revm::context::{BlockEnv, TxEnv};
use revm::primitives::KECCAK_EMPTY;
use revm::primitives::hardfork::SpecId;
use revm::state::EvmState;
use revm::{Context, ExecuteEvm, MainBuilder, MainContext};

use crate::error::ExecutionError;
use crate::evm::db::StateDb;
use crate::storage::Storage;
use crate::storage::types::AccountRecord;

/// The block-level environment a transaction executes under.
///
/// Kept separate from the persisted [`crate::storage::types::StoredBlock`]
/// header because the values the EVM needs at execution time (a `beneficiary`
/// to credit gas to, a `basefee`) are a different, smaller set than what a
/// finalized header records.
#[derive(Debug, Clone)]
pub struct BlockContext {
    /// Height of the block being produced.
    pub number: u64,
    /// Block timestamp (seconds).
    pub timestamp: u64,
    /// Address credited with gas fees (the "coinbase").
    pub beneficiary: Address,
    /// Maximum gas the block may consume.
    pub gas_limit: u64,
    /// Base fee per gas; zero in this node so any signed tx clears the check.
    pub basefee: u64,
}

/// Everything about a completed execution that receipt-building needs.
///
/// Distilled from revm's [`ExecutionResult`] plus the recovered sender so the
/// chain layer can assemble a [`crate::storage::types::StoredReceipt`] without
/// re-touching revm or alloy types.
#[derive(Debug, Clone)]
pub struct Execution {
    /// Hash of the transaction (keccak of its raw 2718 bytes).
    pub tx_hash: B256,
    /// Recovered sender.
    pub sender: Address,
    /// Call target, or `None` for contract creation.
    pub to: Option<Address>,
    /// Address of the created contract, if this was a deployment.
    pub contract_address: Option<Address>,
    /// `true` on success, `false` on revert.
    pub status: bool,
    /// Gas consumed by this transaction.
    pub gas_used: u64,
    /// Logs emitted during execution.
    pub logs: Vec<Log>,
}

/// Execute one raw transaction against current storage and persist its effects.
///
/// On `Ok`, the state diff has already been written to `storage`; the returned
/// [`Execution`] describes the outcome. On `Err`, nothing was persisted — the
/// transaction was rejected before its state could be committed.
pub fn execute(
    storage: &Storage,
    raw: &Bytes,
    ctx: &BlockContext,
    chain_id: u64,
) -> Result<Execution, ExecutionError> {
    // 1. Decode and authenticate the transaction.
    let envelope = TxEnvelope::decode_2718(&mut raw.as_ref())
        .map_err(|e| ExecutionError::Decode(e.to_string()))?;
    let sender = envelope
        .recover_signer()
        .map_err(|e| ExecutionError::Recovery(e.to_string()))?;
    // The raw bytes are the canonical 2718 encoding, so their keccak is the hash.
    let tx_hash = keccak256(raw);

    // 2. Translate into revm's transaction and block environments.
    let tx_env = build_tx_env(&envelope, sender, ctx);
    let block_env = build_block_env(ctx);

    let mut evm = Context::mainnet()
        .with_db(StateDb::new(storage))
        .modify_cfg_chained(|cfg| {
            cfg.chain_id = chain_id;
            // Pin a stable, well-understood post-merge hardfork rather than the
            // library default (which tracks the newest, still-changing fork).
            cfg.spec = SpecId::CANCUN;
        })
        .build_mainnet();
    evm.set_block(block_env);

    let ResultAndState { result, state } = evm
        .transact(tx_env)
        .map_err(|e| ExecutionError::Evm(e.to_string()))?;

    // 3. Persist the state diff before returning, so the next transaction in the
    //    block sees this one's effects.
    apply_state(storage, state)?;

    let to = match envelope.kind() {
        TxKind::Call(addr) => Some(addr),
        TxKind::Create => None,
    };

    Ok(Execution {
        tx_hash,
        sender,
        to,
        contract_address: result.created_address(),
        status: result.is_success(),
        gas_used: result.tx_gas_used(),
        logs: result.logs().to_vec(),
        // `result` is consumed by the accessors above in field order; logs last.
    })
}

/// Simulate a call without persisting anything, returning the raw output.
///
/// Backs `eth_call` (Phase 3): builds a revm transaction from an already-formed
/// [`TxEnv`], executes it against a snapshot of current storage, and discards
/// the state diff. Returns the returned/reverted output bytes.
pub fn call(
    storage: &Storage,
    tx_env: TxEnv,
    ctx: &BlockContext,
    chain_id: u64,
) -> Result<Bytes, ExecutionError> {
    let mut evm = Context::mainnet()
        .with_db(StateDb::new(storage))
        .modify_cfg_chained(|cfg| {
            cfg.chain_id = chain_id;
            cfg.spec = SpecId::CANCUN;
            // A call is not a real transaction: skip the nonce check so a
            // read-only query never fails on a nonce it doesn't care about.
            // (The base fee is already zero, so no fee check needs disabling.)
            cfg.disable_nonce_check = true;
        })
        .build_mainnet();
    evm.set_block(build_block_env(ctx));

    let ResultAndState { result, .. } = evm
        .transact(tx_env)
        .map_err(|e| ExecutionError::Evm(e.to_string()))?;

    // Unlike a mined transaction (where a revert is a valid status-0 outcome),
    // `eth_call` must distinguish outcomes: success returns the output, a revert
    // is surfaced as an error carrying the revert data, and a halt is an error.
    match result {
        ExecutionResult::Success { output, .. } => Ok(output.into_data()),
        ExecutionResult::Revert { output, .. } => Err(ExecutionError::Reverted(output)),
        ExecutionResult::Halt { reason, .. } => Err(ExecutionError::Halted(format!("{reason:?}"))),
    }
}

/// Build a revm [`TxEnv`] from a decoded envelope and recovered sender.
fn build_tx_env(envelope: &TxEnvelope, sender: Address, ctx: &BlockContext) -> TxEnv {
    TxEnv::builder()
        .caller(sender)
        .gas_limit(envelope.gas_limit())
        // Collapse the 1559 max/priority pair to a single effective price under
        // this block's (zero) base fee; legacy txs pass their gas price through.
        .gas_price(envelope.effective_gas_price(Some(ctx.basefee)))
        .kind(envelope.kind())
        .value(envelope.value())
        .data(envelope.input().clone())
        .nonce(envelope.nonce())
        .chain_id(envelope.chain_id())
        .build_fill()
}

/// Build a revm [`BlockEnv`] from the node's block context.
fn build_block_env(ctx: &BlockContext) -> BlockEnv {
    BlockEnv {
        number: U256::from(ctx.number),
        beneficiary: ctx.beneficiary,
        timestamp: U256::from(ctx.timestamp),
        gas_limit: ctx.gas_limit,
        basefee: ctx.basefee,
        difficulty: U256::ZERO,
        // Post-merge blocks carry prevrandao instead of difficulty; a fixed
        // value is fine for a single-node dev chain with no real randomness.
        prevrandao: Some(B256::ZERO),
        ..Default::default()
    }
}

/// Write revm's post-execution state diff back to storage.
///
/// revm returns every account it *touched*; we translate that into our record
/// types and slot writes. Selfdestructed and (EIP-161) emptied accounts are
/// removed along with their storage; everyone else has their balance/nonce/code
/// rewritten and only their *changed* slots persisted.
fn apply_state(storage: &Storage, state: EvmState) -> Result<(), ExecutionError> {
    for (address, account) in state {
        // Untouched accounts were only read, never modified — nothing to write.
        if !account.is_touched() {
            continue;
        }

        // Selfdestructed or emptied (EIP-161 state clearing) accounts are erased
        // entirely, including any storage they held.
        if account.is_selfdestructed() || account.is_empty() {
            storage.delete_account(&address)?;
            storage.delete_account_storage(&address)?;
            continue;
        }

        let info = &account.info;

        // Persist newly deployed bytecode (content-addressed by its hash).
        if info.code_hash != KECCAK_EMPTY
            && let Some(code) = &info.code
        {
            storage.put_code(&info.code_hash, &code.original_bytes())?;
        }

        storage.put_account(
            &address,
            &AccountRecord {
                balance: info.balance,
                nonce: info.nonce,
                code_hash: info.code_hash,
            },
        )?;

        // Only slots that actually changed are rewritten; a slot cleared to zero
        // is deleted so it reads back as the implicit zero rather than stored zero.
        for (slot, value) in account.changed_storage_slots() {
            if value.present_value.is_zero() {
                storage.delete_slot(&address, slot)?;
            } else {
                storage.put_slot(&address, slot, &value.present_value)?;
            }
        }
    }
    Ok(())
}
