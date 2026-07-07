//! JSON-RPC 2.0 error objects with the standard reserved codes.
//!
//! Every failure that reaches the client is one of these, so the RPC surface
//! never leaks a Rust panic or an opaque 500. The reserved codes follow the
//! JSON-RPC 2.0 spec; `-32000` is used for Ethereum-style execution errors,
//! which live in the implementation-defined server-error range.

use serde_json::Value;

use crate::error::{ExecutionError, NodeError, StorageError};

/// A JSON-RPC 2.0 error.
#[derive(Debug, Clone)]
pub struct RpcError {
    /// Numeric error code (see the reserved ranges in the JSON-RPC 2.0 spec).
    pub code: i64,
    /// Human-readable message.
    pub message: String,
    /// Optional structured detail (e.g. revert data); omitted when `None`.
    pub data: Option<Value>,
}

impl RpcError {
    /// `-32700`: the request was not well-formed JSON.
    pub fn parse_error() -> Self {
        Self {
            code: -32700,
            message: "Parse error".into(),
            data: None,
        }
    }

    /// `-32600`: valid JSON, but not a valid JSON-RPC request object.
    pub fn invalid_request(reason: impl Into<String>) -> Self {
        Self {
            code: -32600,
            message: reason.into(),
            data: None,
        }
    }

    /// `-32601`: the requested method is not implemented.
    pub fn method_not_found(method: &str) -> Self {
        Self {
            code: -32601,
            message: format!("Method not found: {method}"),
            data: None,
        }
    }

    /// `-32602`: the method exists but the params are wrong/missing.
    pub fn invalid_params(reason: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: reason.into(),
            data: None,
        }
    }

    /// `-32603`: an internal error the client can do nothing about.
    pub fn internal(reason: impl Into<String>) -> Self {
        Self {
            code: -32603,
            message: reason.into(),
            data: None,
        }
    }

    /// `-32000`: transaction execution failed (rejected, reverted with reason,
    /// etc.) — the Ethereum convention for a server-defined execution error.
    pub fn execution(reason: impl Into<String>) -> Self {
        Self {
            code: -32000,
            message: reason.into(),
            data: None,
        }
    }
}

/// Storage failures are always internal: the client's request was fine, the
/// node's disk was not.
impl From<StorageError> for RpcError {
    fn from(err: StorageError) -> Self {
        RpcError::internal(err.to_string())
    }
}

/// Execution failures map to the Ethereum execution-error code, except storage
/// faults surfaced through them, which remain internal.
impl From<ExecutionError> for RpcError {
    fn from(err: ExecutionError) -> Self {
        match err {
            ExecutionError::Storage(inner) => inner.into(),
            // A revert carries return data; expose it as the `data` field so
            // clients can decode the revert reason, matching geth's behavior.
            ExecutionError::Reverted(output) => {
                let mut rpc_err = RpcError::execution("execution reverted");
                rpc_err.data = serde_json::to_value(output).ok();
                rpc_err
            }
            other => RpcError::execution(other.to_string()),
        }
    }
}

/// Node-level failures split by their underlying cause.
impl From<NodeError> for RpcError {
    fn from(err: NodeError) -> Self {
        match err {
            NodeError::Storage(inner) => inner.into(),
            NodeError::Execution(inner) => inner.into(),
            NodeError::Inconsistent(msg) => RpcError::internal(msg),
        }
    }
}
