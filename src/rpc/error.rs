use serde_json::Value;

use crate::error::{ExecutionError, NodeError, StorageError};

#[derive(Debug, Clone)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn parse_error() -> Self {
        Self {
            code: -32700,
            message: "Parse error".into(),
            data: None,
        }
    }

    pub fn invalid_request(reason: impl Into<String>) -> Self {
        Self {
            code: -32600,
            message: reason.into(),
            data: None,
        }
    }

    pub fn method_not_found(method: &str) -> Self {
        Self {
            code: -32601,
            message: format!("Method not found: {method}"),
            data: None,
        }
    }

    pub fn invalid_params(reason: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: reason.into(),
            data: None,
        }
    }

    pub fn internal(reason: impl Into<String>) -> Self {
        Self {
            code: -32603,
            message: reason.into(),
            data: None,
        }
    }

    pub fn execution(reason: impl Into<String>) -> Self {
        Self {
            code: -32000,
            message: reason.into(),
            data: None,
        }
    }
}

impl From<StorageError> for RpcError {
    fn from(err: StorageError) -> Self {
        RpcError::internal(err.to_string())
    }
}

impl From<ExecutionError> for RpcError {
    fn from(err: ExecutionError) -> Self {
        match err {
            ExecutionError::Storage(inner) => inner.into(),
            ExecutionError::Reverted(output) => {
                let mut rpc_err = RpcError::execution("execution reverted");
                rpc_err.data = serde_json::to_value(output).ok();
                rpc_err
            }
            other => RpcError::execution(other.to_string()),
        }
    }
}

impl From<NodeError> for RpcError {
    fn from(err: NodeError) -> Self {
        match err {
            NodeError::Storage(inner) => inner.into(),
            NodeError::Execution(inner) => inner.into(),
            NodeError::Inconsistent(msg) => RpcError::internal(msg),
        }
    }
}
