//! Error types shared across the node.
//!
//! Kept in one place so every layer (storage, EVM, RPC) converges on a small,
//! predictable set of failure modes instead of ad-hoc `String` errors.

use thiserror::Error;

/// Failures originating in the persistence layer.
///
/// Split from other node errors so callers can distinguish "the disk/database
/// is unhappy" (likely fatal, worth surfacing loudly) from ordinary domain
/// errors like "unknown block" (which are `Ok(None)` in this codebase, never
/// an `Err`).
#[derive(Debug, Error)]
pub enum StorageError {
    /// The underlying sled database failed (I/O, corruption, lock contention).
    #[error("sled database error: {0}")]
    Sled(#[from] sled::Error),

    /// A stored value could not be (de)serialized. Indicates either data
    /// written by an incompatible version of the node or on-disk corruption.
    #[error("codec error: {0}")]
    Codec(#[from] serde_json::Error),
}

/// Failures while executing a transaction through the EVM.
///
/// These are *domain* failures of a specific transaction (bad encoding, bad
/// signature, EVM rejection) as opposed to storage/infrastructure failures.
/// The RPC layer maps them to JSON-RPC errors; a caller's malformed tx should
/// never take down the node. Inner revm/alloy error details are flattened to
/// `String` because their concrete error types are generic over the database
/// and awkward to thread through our own enum — the message is what a client
/// needs, not the type.
#[derive(Debug, Error)]
pub enum ExecutionError {
    /// The raw transaction bytes were not valid EIP-2718 envelope encoding.
    #[error("failed to decode transaction: {0}")]
    Decode(String),

    /// The transaction signature did not recover to a valid sender address.
    #[error("failed to recover transaction signer: {0}")]
    Recovery(String),

    /// revm rejected the transaction before or during execution (e.g. nonce
    /// mismatch, insufficient funds, gas too low). A *revert* is not this —
    /// reverts execute successfully and produce a status-0 receipt.
    #[error("EVM rejected transaction: {0}")]
    Evm(String),

    /// The message reverted (`REVERT` opcode), carrying any returned revert
    /// data. Distinct from [`ExecutionError::Evm`] because `eth_call` surfaces
    /// this to clients as a spec "execution reverted" error *with* the data,
    /// whereas a mined transaction that reverts is not an error at all.
    #[error("execution reverted")]
    Reverted(alloy_primitives::Bytes),

    /// The EVM halted (out of gas, invalid opcode, etc.) with no return data.
    #[error("execution halted: {0}")]
    Halted(String),

    /// A storage operation failed while reading inputs or persisting results.
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// Top-level node error covering chain-orchestration operations (genesis,
/// mining). Wraps the lower-level error kinds so `main`/RPC has one type.
#[derive(Debug, Error)]
pub enum NodeError {
    /// Persistence failure.
    #[error(transparent)]
    Storage(#[from] StorageError),

    /// Transaction execution failure.
    #[error(transparent)]
    Execution(#[from] ExecutionError),

    /// The stored chain violated an invariant this node relies on (e.g. the
    /// latest-block pointer references a block that isn't present). Signals
    /// corruption rather than ordinary "not found", which is `Ok(None)`.
    #[error("chain state inconsistency: {0}")]
    Inconsistent(String),
}
