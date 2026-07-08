use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("sled database error: {0}")]
    Sled(#[from] sled::Error),
    #[error("codec error: {0}")]
    Codec(#[from] serde_json::Error),
}

#[derive(Debug, Error)]
pub enum ExecutionError {
    #[error("failed to decode transaction: {0}")]
    Decode(String),
    #[error("failed to recover transaction signer: {0}")]
    Recovery(String),
    #[error("EVM rejected transaction: {0}")]
    Evm(String),
    #[error("execution reverted")]
    Reverted(alloy_primitives::Bytes),
    #[error("execution halted: {0}")]
    Halted(String),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

#[derive(Debug, Error)]
pub enum NodeError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Execution(#[from] ExecutionError),
    #[error("chain state inconsistency: {0}")]
    Inconsistent(String),
}
