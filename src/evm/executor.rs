//! Transaction execution: raw bytes in, applied state and a receipt out.
//!
//! This is the seam between the Ethereum transaction format (alloy) and the EVM
//! (revm), and between the EVM and our persistence layer. The flow for one
//! transaction is:
//!
//! 1. Decode the EIP-2718 envelope and recover the sender from its signature.
//! 2. Translate it into a revm [`TxEnv`] and run it against a [`StateDb`] view
//!    of current storage, under a block environment supplied by the caller.
//! 3. Collect the resulting state changes (balances, nonces, code, slots) into a
//!    [`StateDiff`] and summarize the outcome as an [`Execution`]. Execution
//!    itself writes *nothing*: the caller commits the diff atomically alongside
//!    the block it produces (see [`crate::storage::Storage::commit_block`]).
//!
//! Design choices (documented in the README):
//! - **Fee model.** Blocks carry a real EIP-1559 base fee (see [`crate::chain`]).
//!   Each transaction's max-fee and max-priority-fee are passed through to revm,
//!   which computes the effective price, burns the base fee, and credits the
//!   priority tip to the block's coinbase. Legacy transactions map cleanly onto
//!   this (max fee == gas price, no separate tip). Access lists are still ignored.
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
use crate::storage::types::{AccountRecord, StateDiff};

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

/// Execute one raw transaction against current storage, returning its outcome
/// and the state changes it produced (without writing them).
///
/// On `Ok`, the returned [`Execution`] describes the outcome and the [`StateDiff`]
/// holds every mutation to persist; the caller commits both atomically. On
/// `Err`, the transaction was rejected before producing any effects.
pub fn execute(
    storage: &Storage,
    raw: &Bytes,
    ctx: &BlockContext,
    chain_id: u64,
) -> Result<(Execution, StateDiff), ExecutionError> {
    // 1. Decode and authenticate the transaction.
    let envelope = TxEnvelope::decode_2718(&mut raw.as_ref())
        .map_err(|e| ExecutionError::Decode(e.to_string()))?;
    let sender = envelope
        .recover_signer()
        .map_err(|e| ExecutionError::Recovery(e.to_string()))?;
    // The raw bytes are the canonical 2718 encoding, so their keccak is the hash.
    let tx_hash = keccak256(raw);

    // 2. Translate into revm's transaction and block environments.
    let tx_env = build_tx_env(&envelope, sender);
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

    // 3. Collect the state diff for the caller to commit atomically with the
    //    block. We do not write here.
    let diff = build_diff(state);

    let to = match envelope.kind() {
        TxKind::Call(addr) => Some(addr),
        TxKind::Create => None,
    };

    let execution = Execution {
        tx_hash,
        sender,
        to,
        contract_address: result.created_address(),
        status: result.is_success(),
        gas_used: result.tx_gas_used(),
        logs: result.logs().to_vec(),
        // `result` is consumed by the accessors above in field order; logs last.
    };
    Ok((execution, diff))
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
            // read-only query never fails on a nonce it doesn't care about, and
            // skip the base-fee check so a caller need not supply a gas price
            // that clears the block's base fee (geth's `eth_call` behaves the same).
            cfg.disable_nonce_check = true;
            cfg.disable_base_fee = true;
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
fn build_tx_env(envelope: &TxEnvelope, sender: Address) -> TxEnv {
    TxEnv::builder()
        .caller(sender)
        .gas_limit(envelope.gas_limit())
        // Honor the real 1559 split: `gas_price` is the max fee per gas and
        // `gas_priority_fee` the max priority tip. revm derives the effective
        // price under the block's base fee, burns the base fee, and pays the tip
        // to the coinbase. Legacy txs report `max_fee == gas_price` and no tip,
        // which revm treats as a flat-priced transaction.
        .gas_price(envelope.max_fee_per_gas())
        .gas_priority_fee(envelope.max_priority_fee_per_gas())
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

/// Translate revm's post-execution state into a [`StateDiff`].
///
/// revm returns every account it *touched*; we distil that into our record types
/// and slot changes without touching the disk. Selfdestructed and (EIP-161)
/// emptied accounts are marked for erasure along with their storage; everyone
/// else contributes an upsert plus only their *changed* slots. The caller
/// commits the whole diff in one atomic transaction.
fn build_diff(state: EvmState) -> StateDiff {
    let mut diff = StateDiff::default();

    for (address, account) in state {
        // Untouched accounts were only read, never modified — nothing to record.
        if !account.is_touched() {
            continue;
        }

        // Selfdestructed or emptied (EIP-161 state clearing) accounts are erased
        // entirely, including any storage they held.
        if account.is_selfdestructed() || account.is_empty() {
            diff.account_deletes.push(address);
            diff.storage_wipes.push(address);
            continue;
        }

        let info = &account.info;

        // Record newly deployed bytecode (content-addressed by its hash).
        if info.code_hash != KECCAK_EMPTY
            && let Some(code) = &info.code
        {
            diff.code_upserts
                .push((info.code_hash, code.original_bytes()));
        }

        diff.account_upserts.push((
            address,
            AccountRecord {
                balance: info.balance,
                nonce: info.nonce,
                code_hash: info.code_hash,
            },
        ));

        // Only slots that actually changed are recorded; a slot cleared to zero
        // is deleted so it reads back as the implicit zero rather than stored zero.
        for (slot, value) in account.changed_storage_slots() {
            if value.present_value.is_zero() {
                diff.slot_deletes.push((address, *slot));
            } else {
                diff.slot_upserts
                    .push((address, *slot, value.present_value));
            }
        }
    }

    diff
}
