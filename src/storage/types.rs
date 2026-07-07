//! Serializable record types persisted by [`crate::storage::Storage`].
//!
//! These are deliberately *storage-shaped*, not RPC-shaped: they hold the
//! minimum the node must remember to serve queries and re-execute against
//! current state. RPC responses are derived from them at the edge (Phase 3),
//! which keeps the disk format independent from the wire format.

use alloy_consensus::Header;
use alloy_primitives::{Address, B256, Bytes, KECCAK256_EMPTY, Log, U256};
use serde::{Deserialize, Serialize};

/// Persistent state of a single account (EOA or contract).
///
/// Contract bytecode is stored separately, keyed by `code_hash`, so many
/// accounts deploying identical code share one copy and account records stay
/// small and cheap to rewrite on every balance/nonce change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    /// Balance in wei.
    pub balance: U256,
    /// Number of transactions sent from this account (replay protection).
    pub nonce: u64,
    /// keccak256 of the account's bytecode; [`KECCAK256_EMPTY`] for EOAs.
    pub code_hash: B256,
}

impl AccountRecord {
    /// A fresh account with no history — the implicit state of every address
    /// that has never been touched. Used when crediting a previously unseen
    /// address rather than special-casing "missing" everywhere.
    pub fn empty() -> Self {
        Self {
            balance: U256::ZERO,
            nonce: 0,
            code_hash: KECCAK256_EMPTY,
        }
    }
}

/// A mined block as persisted to disk.
///
/// Wraps the consensus [`Header`] verbatim (its keccak hash *is* the block
/// hash, so we must store exactly what was hashed) plus the ordered list of
/// transaction hashes. Full transaction bodies live in their own tree keyed
/// by hash, so blocks stay small and transactions are addressable directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredBlock {
    /// Consensus header; `header.hash_slow()` reproduces the block hash.
    pub header: Header,
    /// Hashes of the transactions included in this block, in execution order.
    pub tx_hashes: Vec<B256>,
}

/// A transaction as persisted to disk.
///
/// We keep the raw EIP-2718 encoded bytes rather than a decoded form: the raw
/// bytes are the canonical representation (the tx hash is their keccak), and
/// any decoded view (for RPC) can always be re-derived from them. The sender
/// is cached because signature recovery is expensive and needed often.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTx {
    /// Transaction hash (keccak256 of `raw`).
    pub hash: B256,
    /// Raw EIP-2718 encoded signed transaction, exactly as submitted.
    pub raw: Bytes,
    /// Sender recovered from the signature at execution time.
    pub sender: Address,
    /// Number of the block that included this transaction.
    pub block_number: u64,
    /// Hash of the block that included this transaction.
    pub block_hash: B256,
    /// Position of this transaction within its block.
    pub tx_index: u64,
}

/// A batch of state mutations produced by executing a transaction, ready to be
/// committed atomically.
///
/// Execution (see [`crate::evm::executor`]) is deliberately *pure* with respect
/// to the disk: it computes *what* changed and returns this diff rather than
/// writing anything. The storage layer then applies the whole diff — together
/// with the block, transaction, and receipt — inside a single sled transaction
/// (see [`crate::storage::Storage::commit_block`]). Keeping execution and
/// persistence apart is what lets a crash mid-mine leave either everything or
/// nothing, and it is the seam a future parallel executor will commit behind.
#[derive(Debug, Clone, Default)]
pub struct StateDiff {
    /// Accounts to create or overwrite with a new balance/nonce/code hash.
    pub account_upserts: Vec<(Address, AccountRecord)>,
    /// Accounts to erase entirely (selfdestructed or EIP-161 emptied).
    pub account_deletes: Vec<Address>,
    /// Newly deployed bytecode, keyed by its keccak hash.
    pub code_upserts: Vec<(B256, Bytes)>,
    /// Storage slots to write, as `(address, slot, non-zero value)`.
    pub slot_upserts: Vec<(Address, U256, U256)>,
    /// Storage slots to clear (a slot written back to zero is deleted so it
    /// reads as the implicit zero rather than a stored zero).
    pub slot_deletes: Vec<(Address, U256)>,
    /// Accounts whose *entire* storage must be wiped (selfdestruct).
    pub storage_wipes: Vec<Address>,
}

/// Execution outcome of a transaction, persisted alongside it.
///
/// Carries every field the `eth_getTransactionReceipt` response needs so the
/// RPC layer never has to re-execute or join across trees to answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredReceipt {
    /// Hash of the transaction this receipt belongs to.
    pub tx_hash: B256,
    /// Position of the transaction within its block.
    pub tx_index: u64,
    /// Number of the block that included the transaction.
    pub block_number: u64,
    /// Hash of the block that included the transaction.
    pub block_hash: B256,
    /// Recovered sender of the transaction.
    pub from: Address,
    /// Call target; `None` for contract creation.
    pub to: Option<Address>,
    /// Address of the created contract, if this was a deployment.
    pub contract_address: Option<Address>,
    /// `true` if execution succeeded, `false` if it reverted.
    pub status: bool,
    /// Gas consumed by this transaction alone.
    pub gas_used: u64,
    /// Total gas consumed in the block up to and including this transaction.
    pub cumulative_gas_used: u64,
    /// Logs emitted during execution, in order.
    pub logs: Vec<Log>,
}
