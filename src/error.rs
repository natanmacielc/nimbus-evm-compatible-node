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
