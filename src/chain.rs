//! Chain orchestration: genesis initialization and block production.
//!
//! [`Chain`] ties the storage and EVM layers together into the node's core
//! state machine. It owns the invariant that there is always a genesis block,
//! pre-funds a set of development accounts on first boot, and turns incoming
//! transactions into mined blocks.
//!
//! Mining model: **automine**. Each accepted transaction is executed
//! immediately and sealed into its own single-transaction block, the way
//! anvil/hardhat behave by default. This satisfies the "mine blocks"
//! requirement without a mempool or block-building scheduler — deliberately
//! out of scope for this assessment.

use std::collections::BTreeMap;
use std::sync::Arc;

use alloy_consensus::proofs::{
    calculate_receipt_root, calculate_transaction_root, state_root_unhashed, storage_root_unhashed,
};
use alloy_consensus::{EMPTY_ROOT_HASH, Eip658Value, Header, Receipt, ReceiptEnvelope, TxEnvelope};
use alloy_eips::eip1559::{BaseFeeParams, calc_next_block_base_fee};
use alloy_eips::eip2718::Decodable2718;
use alloy_primitives::{Address, B256, Bytes, Log, U256, address};
use alloy_trie::TrieAccount;
use revm::primitives::KECCAK_EMPTY;

use crate::error::NodeError;
use crate::evm::executor::{self, BlockContext, Included};
use crate::storage::Storage;
use crate::storage::types::{AccountRecord, StateDiff, StoredBlock, StoredReceipt, StoredTx};

/// Development chain id. 1337 is the long-standing convention for local dev
/// chains (ganache/hardhat), so standard tooling and signers Just Work.
pub const CHAIN_ID: u64 = 1337;

/// Per-block gas limit. 30M matches Ethereum mainnet, comfortably large for
/// any single deploy/call this node will see.
pub const BLOCK_GAS_LIMIT: u64 = 30_000_000;

/// Address credited with gas fees. A fixed, obviously-fake coinbase keeps
/// block production deterministic (no miner selection to model).
pub const COINBASE: Address = address!("0000000000000000000000000000000000000000");

/// Timestamp stamped on the genesis block. Fixed so a fresh chain is
/// byte-for-byte reproducible across runs (important for deterministic tests).
const GENESIS_TIMESTAMP: u64 = 1_700_000_000;

/// Base fee per gas for the genesis block, from which every later block's base
/// fee is derived by the EIP-1559 rule. 1 gwei is the value Ethereum itself
/// used at the London fork's first block.
const INITIAL_BASE_FEE: u64 = 1_000_000_000;

/// Well-known development accounts, pre-funded at genesis.
///
/// These are the canonical anvil/hardhat test addresses; their private keys are
/// public, which is exactly the point — tests and manual `curl` sessions can
/// sign transactions from them without any key management. Never use on a real
/// network.
pub const DEV_ACCOUNTS: [Address; 3] = [
    address!("f39fd6e51aad88f6f4ce6ab8827279cfffb92266"),
    address!("70997970c51812dc3a010c7d01b50e0d17dc79c8"),
    address!("3c44cdddb6a900fa2b585dd299e03d12fa4293bc"),
];

/// Genesis balance per dev account: 10,000 ETH, ample for gas in any test.
fn genesis_balance() -> U256 {
    // 10_000 * 10^18 wei.
    U256::from(10_000u64) * U256::from(1_000_000_000_000_000_000u128)
}

/// The node's chain state machine over a shared [`Storage`].
///
/// Holds an [`Arc`] so the eventual RPC layer can share one chain across async
/// handlers. Write operations are expected to be serialized by the caller (a
/// single-writer mutex at the RPC boundary); the type itself does no locking,
/// keeping the mining path straightforward.
pub struct Chain {
    storage: Arc<Storage>,
}

impl Chain {
    /// Open a chain over `storage`, initializing genesis if this is a fresh DB.
    ///
    /// Idempotent: reopening an existing chain detects the genesis block and
    /// leaves all persisted state untouched, which is what makes node restarts
    /// preserve state.
    pub fn open(storage: Arc<Storage>) -> Result<Self, NodeError> {
        let chain = Self { storage };
        chain.init_genesis()?;
        Ok(chain)
    }

    /// Borrow the underlying storage (used by RPC read handlers in Phase 3).
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// Write the genesis block and fund dev accounts, unless already present.
    fn init_genesis(&self) -> Result<(), NodeError> {
        if self.storage.latest_block_number()?.is_some() {
            return Ok(()); // Chain already initialized; preserve existing state.
        }

        for address in DEV_ACCOUNTS {
            self.storage.put_account(
                &address,
                &AccountRecord {
                    balance: genesis_balance(),
                    nonce: 0,
                    code_hash: KECCAK_EMPTY,
                },
            )?;
        }

        // State root over the just-funded accounts (now on disk, so the scan sees
        // them). The empty diff means "no pending changes".
        let state_root = state_root_after(&self.storage, &StateDiff::default())?;

        let header = Header {
            number: 0,
            timestamp: GENESIS_TIMESTAMP,
            gas_limit: BLOCK_GAS_LIMIT,
            beneficiary: COINBASE,
            state_root,
            // Seed the EIP-1559 base fee so block 1 has a parent value to adjust.
            base_fee_per_gas: Some(INITIAL_BASE_FEE),
            ..Default::default()
        };
        self.storage.put_block(&StoredBlock {
            header,
            tx_hashes: vec![],
        })?;
        self.storage.flush()?;
        Ok(())
    }

    /// Execute one raw transaction and seal it into its own block (automine).
    ///
    /// Returns the transaction hash on success. Execution failures (bad nonce,
    /// insufficient funds, undecodable bytes) propagate as errors and produce no
    /// block; a *revert* is not a failure here — it mines normally with a
    /// status-0 receipt. This is the strict path: a rejected transaction is an
    /// error to the caller, never silently dropped.
    pub fn mine_transaction(&self, raw: Bytes) -> Result<B256, NodeError> {
        let parent = self.tip()?;
        let ctx = self.next_context(&parent);

        // Execute strictly: a rejected automine transaction is an error, and
        // nothing is written. Reverts execute and are included.
        let (execution, diff) = executor::execute(&self.storage, &raw, &ctx, CHAIN_ID)?;
        let sealed = self.seal(&parent, &ctx, vec![Included { raw, execution }], diff)?;

        // Exactly one transaction was included (a strict single-tx block).
        Ok(sealed.tx_hashes[0])
    }

    /// Execute a batch of pooled transactions into a single block and seal it.
    ///
    /// Transactions run in order, each seeing the effects of the ones before it;
    /// any that cannot execute are dropped from the block (see
    /// [`executor::execute_block`]). Mines even when `txs` is empty (an empty
    /// block still advances the chain), matching `evm_mine`-style semantics.
    pub fn seal_block(&self, txs: Vec<Bytes>) -> Result<SealedBlock, NodeError> {
        let parent = self.tip()?;
        let ctx = self.next_context(&parent);
        let executor::BlockExecution { included, diff } =
            executor::execute_block(&self.storage, txs, &ctx, CHAIN_ID);
        self.seal(&parent, &ctx, included, diff)
    }

    /// Derive the block environment for the block that would extend `parent`.
    ///
    /// Height and timestamp are parent-relative (deterministic, wall-clock free);
    /// the base fee follows the EIP-1559 rule from how full the parent was.
    fn next_context(&self, parent: &StoredBlock) -> BlockContext {
        let basefee = calc_next_block_base_fee(
            parent.header.gas_used,
            parent.header.gas_limit,
            parent.header.base_fee_per_gas.unwrap_or(INITIAL_BASE_FEE),
            BaseFeeParams::ethereum(),
        );
        BlockContext {
            number: parent.header.number + 1,
            timestamp: parent.header.timestamp + 1,
            beneficiary: COINBASE,
            gas_limit: BLOCK_GAS_LIMIT,
            basefee,
        }
    }

    /// Assemble the block header (with real roots) over the included transactions,
    /// then commit the state diff, block, transactions, and receipts atomically.
    ///
    /// Shared by automine (one included transaction) and batch sealing (many).
    /// The state root is computed from current storage with `diff` overlaid —
    /// before the commit writes it — so the block and the state it commits to
    /// still land together.
    fn seal(
        &self,
        parent: &StoredBlock,
        ctx: &BlockContext,
        included: Vec<Included>,
        diff: StateDiff,
    ) -> Result<SealedBlock, NodeError> {
        let number = ctx.number;

        // Roots and receipts — all independent of the (not-yet-computed) block hash.
        let raws: Vec<Bytes> = included.iter().map(|inc| inc.raw.clone()).collect();
        let transactions_root = transactions_root(&raws)?;

        let mut receipt_envelopes = Vec::with_capacity(included.len());
        let mut cumulative_through = Vec::with_capacity(included.len());
        let mut cumulative_gas_used = 0u64;
        for inc in &included {
            cumulative_gas_used += inc.execution.gas_used;
            cumulative_through.push(cumulative_gas_used);
            receipt_envelopes.push(receipt_envelope(
                inc.execution.status,
                cumulative_gas_used,
                inc.execution.logs.clone(),
            ));
        }
        let receipts_root = calculate_receipt_root(&receipt_envelopes);
        let state_root = state_root_after(&self.storage, &diff)?;

        let header = Header {
            parent_hash: parent.header.hash_slow(),
            number,
            timestamp: ctx.timestamp,
            gas_used: cumulative_gas_used,
            gas_limit: BLOCK_GAS_LIMIT,
            beneficiary: COINBASE,
            base_fee_per_gas: Some(ctx.basefee),
            state_root,
            transactions_root,
            receipts_root,
            ..Default::default()
        };
        let block_hash = header.hash_slow();
        let tx_hashes: Vec<B256> = included.iter().map(|inc| inc.execution.tx_hash).collect();

        // Now that the block hash is known, build the stored transactions and
        // receipts, positioned by index with running cumulative gas.
        let mut stored_txs = Vec::with_capacity(included.len());
        let mut stored_receipts = Vec::with_capacity(included.len());
        for (index, inc) in included.into_iter().enumerate() {
            let exec = inc.execution;
            stored_txs.push(StoredTx {
                hash: exec.tx_hash,
                raw: inc.raw,
                sender: exec.sender,
                block_number: number,
                block_hash,
                tx_index: index as u64,
            });
            stored_receipts.push(StoredReceipt {
                tx_hash: exec.tx_hash,
                tx_index: index as u64,
                block_number: number,
                block_hash,
                from: exec.sender,
                to: exec.to,
                contract_address: exec.contract_address,
                status: exec.status,
                gas_used: exec.gas_used,
                cumulative_gas_used: cumulative_through[index],
                logs: exec.logs,
            });
        }

        let block = StoredBlock {
            header,
            tx_hashes: tx_hashes.clone(),
        };

        // Atomic durability point: the state diff, block, and all its transactions
        // and receipts land in one sled transaction, then flush. A crash mid-mine
        // leaves either the whole block or none of it.
        self.storage
            .commit_block(&diff, &block, &stored_txs, &stored_receipts)?;

        Ok(SealedBlock {
            number,
            hash: block_hash,
            tx_hashes,
        })
    }

    /// Build the block environment for a read-only `eth_call`, evaluated on top
    /// of the current chain tip.
    ///
    /// A call doesn't produce a block, so it reuses the tip's height and
    /// timestamp rather than inventing a new block — it observes the same state
    /// a client sees as "latest".
    pub fn latest_context(&self) -> Result<BlockContext, NodeError> {
        let tip = self.tip()?;
        Ok(BlockContext {
            number: tip.header.number,
            timestamp: tip.header.timestamp,
            beneficiary: COINBASE,
            gas_limit: BLOCK_GAS_LIMIT,
            // Evaluate calls against the tip's base fee. The call path disables
            // the base-fee check anyway, so a caller need not price a gas fee.
            basefee: tip.header.base_fee_per_gas.unwrap_or(INITIAL_BASE_FEE),
        })
    }

    /// Fetch the current chain tip, erroring if the chain is in a broken state
    /// (a latest pointer with no corresponding block).
    fn tip(&self) -> Result<StoredBlock, NodeError> {
        let number = self
            .storage
            .latest_block_number()?
            .ok_or_else(|| NodeError::Inconsistent("no genesis block".into()))?;
        self.storage.get_block_by_number(number)?.ok_or_else(|| {
            NodeError::Inconsistent(format!("latest pointer references missing block {number}"))
        })
    }
}

/// A block that was executed, assembled, and committed.
#[derive(Debug, Clone)]
pub struct SealedBlock {
    /// Height of the sealed block.
    pub number: u64,
    /// Its block hash.
    pub hash: B256,
    /// Hashes of the transactions it included, in order.
    pub tx_hashes: Vec<B256>,
}

/// Compute the transactions root over a block's ordered raw transactions.
///
/// Re-decodes the canonical 2718 bytes — cheap, since the expensive signature
/// recovery already happened during execution — so alloy can hash them into the
/// same Merkle-Patricia root Ethereum uses.
fn transactions_root(raws: &[Bytes]) -> Result<B256, NodeError> {
    let mut envelopes = Vec::with_capacity(raws.len());
    for raw in raws {
        envelopes.push(TxEnvelope::decode_2718(&mut raw.as_ref()).map_err(|e| {
            NodeError::Inconsistent(format!("just-executed tx failed to re-decode: {e}"))
        })?);
    }
    Ok(calculate_transaction_root(&envelopes))
}

/// Build the canonical (legacy-typed) receipt envelope for one execution, given
/// the block-cumulative gas used through it, for the receipts-root computation.
fn receipt_envelope(status: bool, cumulative_gas_used: u64, logs: Vec<Log>) -> ReceiptEnvelope {
    let receipt = Receipt {
        status: Eip658Value::Eip658(status),
        cumulative_gas_used,
        logs,
    };
    ReceiptEnvelope::Legacy(receipt.with_bloom())
}

/// Compute the Ethereum state root over the current on-disk state with `diff`
/// overlaid — i.e. the state that will exist *after* this block commits.
///
/// It folds in the entire account set (a state root is a commitment to all
/// accounts, not just the ones a transaction touched), giving each account its
/// own storage-trie root. Computing it from disk + overlay, rather than after
/// writing the diff, keeps the block's write atomic (the diff and the block that
/// records its root land together). O(state) per block — fine at dev-chain scale;
/// a real node keeps an incremental in-memory trie instead.
fn state_root_after(storage: &Storage, diff: &StateDiff) -> Result<B256, NodeError> {
    // Accounts: the on-disk set with the diff's upserts/deletes applied.
    let mut accounts: BTreeMap<Address, AccountRecord> =
        storage.iter_accounts()?.into_iter().collect();
    for address in &diff.account_deletes {
        accounts.remove(address);
    }
    for (address, record) in &diff.account_upserts {
        accounts.insert(*address, record.clone());
    }

    let mut entries = Vec::with_capacity(accounts.len());
    for (address, record) in accounts {
        let storage_root = storage_root_after(storage, &address, diff)?;
        entries.push((
            address,
            TrieAccount {
                nonce: record.nonce,
                balance: record.balance,
                storage_root,
                code_hash: record.code_hash,
            },
        ));
    }

    Ok(state_root_unhashed(entries))
}

/// Compute one account's storage-trie root over its on-disk slots with `diff`
/// overlaid. Returns the empty-trie root for an account with no storage.
fn storage_root_after(
    storage: &Storage,
    address: &Address,
    diff: &StateDiff,
) -> Result<B256, NodeError> {
    // A selfdestruct wipe discards all prior slots; only same-block writes remain.
    let wiped = diff.storage_wipes.contains(address);
    let mut slots: BTreeMap<U256, U256> = if wiped {
        BTreeMap::new()
    } else {
        storage.iter_account_slots(address)?.into_iter().collect()
    };

    if !wiped {
        for (slot_address, slot) in &diff.slot_deletes {
            if slot_address == address {
                slots.remove(slot);
            }
        }
    }
    for (slot_address, slot, value) in &diff.slot_upserts {
        if slot_address == address {
            slots.insert(*slot, *value);
        }
    }

    if slots.is_empty() {
        return Ok(EMPTY_ROOT_HASH);
    }

    let hashed = slots
        .into_iter()
        .map(|(slot, value)| (B256::from(slot.to_be_bytes::<32>()), value));
    Ok(storage_root_unhashed(hashed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_consensus::{SignableTransaction, TxLegacy};
    use alloy_eips::eip2718::Encodable2718;
    use alloy_primitives::TxKind;
    use alloy_signer::SignerSync;
    use alloy_signer_local::PrivateKeySigner;

    /// Private key of dev account 0 (`0xf39F…2266`). Public by design.
    const DEV_KEY_0: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

    /// Counter contract. Runtime code, on every call, increments storage slot 0
    /// and returns the new value:
    ///
    /// ```text
    ///   PUSH1 0x00  SLOAD          ; load slot 0
    ///   PUSH1 0x01  ADD            ; + 1
    ///   DUP1                       ; keep a copy to return
    ///   PUSH1 0x00  SSTORE         ; store back to slot 0
    ///   PUSH1 0x00  MSTORE         ; write the copy to memory[0]
    ///   PUSH1 0x20  PUSH1 0x00  RETURN  ; return 32 bytes
    /// ```
    ///
    /// Prefixed with the standard constructor that copies the 18-byte runtime to
    /// memory and returns it as the deployed code.
    const COUNTER_DEPLOY_CODE: &str =
        "6012600c60003960126000f36000546001018060005560005260206000f3";

    /// Sign a legacy transaction from the given signer and return its raw
    /// EIP-2718 bytes, ready for [`Chain::mine_transaction`].
    fn sign_raw_tx(signer: &PrivateKeySigner, nonce: u64, to: TxKind, input: Bytes) -> Bytes {
        let tx = TxLegacy {
            chain_id: Some(CHAIN_ID),
            nonce,
            gas_price: 1_000_000_000, // 1 gwei; sender has ample balance.
            gas_limit: 1_000_000,
            to,
            value: U256::ZERO,
            input,
        };
        let signature = signer.sign_hash_sync(&tx.signature_hash()).unwrap();
        Bytes::from(tx.into_signed(signature).encoded_2718())
    }

    fn new_chain() -> (tempfile::TempDir, Chain) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(Storage::open(dir.path()).unwrap());
        let chain = Chain::open(storage).unwrap();
        (dir, chain)
    }

    #[test]
    fn genesis_funds_dev_accounts_and_seals_block_zero() {
        let (_dir, chain) = new_chain();

        assert_eq!(chain.storage().latest_block_number().unwrap(), Some(0));
        for addr in DEV_ACCOUNTS {
            let acct = chain.storage().get_account(&addr).unwrap().unwrap();
            assert_eq!(acct.balance, genesis_balance());
            assert_eq!(acct.nonce, 0);
        }
    }

    #[test]
    fn deploy_then_increment_updates_receipt_and_state() {
        let (_dir, chain) = new_chain();
        let signer: PrivateKeySigner = DEV_KEY_0.parse().unwrap();
        let sender = signer.address();

        // --- Deploy the counter contract (nonce 0). ---
        let deploy_code = Bytes::from(hex_bytes(COUNTER_DEPLOY_CODE));
        let deploy_hash = chain
            .mine_transaction(sign_raw_tx(&signer, 0, TxKind::Create, deploy_code))
            .unwrap();

        let deploy_receipt = chain.storage().get_receipt(&deploy_hash).unwrap().unwrap();
        assert!(deploy_receipt.status, "deployment should succeed");
        assert_eq!(deploy_receipt.block_number, 1);
        let contract = deploy_receipt
            .contract_address
            .expect("deployment yields a contract address");

        // Deployed runtime code is the 18-byte counter body.
        let deployed = chain.storage().get_account(&contract).unwrap().unwrap();
        let code = chain
            .storage()
            .get_code(&deployed.code_hash)
            .unwrap()
            .unwrap();
        assert_eq!(code.len(), 18);

        // Slot 0 starts unset (implicit zero).
        assert!(
            chain
                .storage()
                .get_slot(&contract, &U256::ZERO)
                .unwrap()
                .is_none()
        );

        // --- Call increment (nonce 1). ---
        let call_hash = chain
            .mine_transaction(sign_raw_tx(
                &signer,
                1,
                TxKind::Call(contract),
                Bytes::new(),
            ))
            .unwrap();

        let call_receipt = chain.storage().get_receipt(&call_hash).unwrap().unwrap();
        assert!(call_receipt.status, "increment call should succeed");
        assert_eq!(call_receipt.block_number, 2);
        assert_eq!(call_receipt.to, Some(contract));

        // Slot 0 now holds 1.
        assert_eq!(
            chain.storage().get_slot(&contract, &U256::ZERO).unwrap(),
            Some(U256::from(1))
        );

        // Sender nonce advanced to 2 and balance decreased by gas paid.
        let sender_acct = chain.storage().get_account(&sender).unwrap().unwrap();
        assert_eq!(sender_acct.nonce, 2);
        assert!(
            sender_acct.balance < genesis_balance(),
            "gas should be charged"
        );

        // A second call bumps the counter to 2, proving persisted state is read
        // back and mutated across blocks.
        chain
            .mine_transaction(sign_raw_tx(
                &signer,
                2,
                TxKind::Call(contract),
                Bytes::new(),
            ))
            .unwrap();
        assert_eq!(
            chain.storage().get_slot(&contract, &U256::ZERO).unwrap(),
            Some(U256::from(2))
        );
    }

    /// Minimal hex decoder for test fixtures (avoids pulling in a hex crate).
    fn hex_bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
}
