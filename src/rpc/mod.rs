//! HTTP JSON-RPC 2.0 server exposing the node's `eth_*` methods.
//!
//! A single `POST /` endpoint accepts JSON-RPC 2.0 request objects, dispatches
//! by method name, and returns spec-shaped result or error responses. The
//! envelope is parsed by hand (rather than via a framework) so malformed input
//! maps precisely to the reserved `-32700`/`-32600` codes.
//!
//! Concurrency: reads hit shared storage directly; the mutating paths (mining,
//! whether via automine on `eth_sendRawTransaction` or an explicit `evm_mine`)
//! serialize behind a single async write lock so two blocks can't be produced at
//! the same height.
//!
//! Mining mode ([`MiningMode`]): in `Auto` each submitted transaction is sealed
//! into its own block immediately; in `Manual` submissions pool in a mempool and
//! `evm_mine` seals them together into one multi-transaction block.
//!
//! Batch requests (a top-level JSON array of request objects) are supported: each
//! element is dispatched in turn and the responses are returned as an array, per
//! the JSON-RPC 2.0 spec.

pub mod encode;
pub mod error;
pub mod methods;

use std::sync::Arc;

use alloy_primitives::Bytes;
use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use crate::chain::Chain;
use error::RpcError;

/// How submitted transactions become blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiningMode {
    /// Each submission is executed and sealed into its own block immediately
    /// (anvil/hardhat's default). One transaction per block.
    Auto,
    /// Submissions accumulate in the mempool and are sealed together into one
    /// block on an explicit `evm_mine` call. Enables multi-transaction blocks.
    Manual,
}

/// Shared state handed to every request handler.
///
/// Cloned per request by axum (every field is an `Arc` or `Copy`, so cloning is
/// cheap and all clones observe the same chain, mempool, and write lock).
#[derive(Clone)]
pub struct AppState {
    /// The node's chain state machine.
    pub chain: Arc<Chain>,
    /// Serializes the mutating path (mining) to a single writer at a time.
    pub write_lock: Arc<Mutex<()>>,
    /// Pending transactions awaiting a block, in submission order. Only used in
    /// [`MiningMode::Manual`]; empty at all times under [`MiningMode::Auto`].
    pub mempool: Arc<Mutex<Vec<Bytes>>>,
    /// Whether submissions mine immediately or pool for an explicit `evm_mine`.
    pub mining_mode: MiningMode,
}

impl AppState {
    /// Wrap a chain in fresh RPC state that mines each transaction immediately.
    pub fn new(chain: Arc<Chain>) -> Self {
        Self::with_mode(chain, MiningMode::Auto)
    }

    /// Wrap a chain in fresh RPC state with the given mining mode.
    pub fn with_mode(chain: Arc<Chain>, mining_mode: MiningMode) -> Self {
        Self {
            chain,
            write_lock: Arc::new(Mutex::new(())),
            mempool: Arc::new(Mutex::new(Vec::new())),
            mining_mode,
        }
    }
}

/// A parsed JSON-RPC 2.0 request object.
///
/// `params` and `id` default to null so requests that omit them still parse;
/// the spec allows missing `params`, and we echo whatever `id` we were given
/// (including null) back on the response.
#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[serde(default)]
    jsonrpc: String,
    method: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    id: Value,
}

/// Build the axum router for the RPC service.
pub fn router(state: AppState) -> Router {
    Router::new().route("/", post(handle)).with_state(state)
}

/// Bind nothing new; serve the router on an already-bound listener.
///
/// Taking a pre-bound [`TcpListener`] lets callers (and tests) choose the port
/// — including an ephemeral `:0` — and know the address before serving starts.
pub async fn serve(
    chain: Arc<Chain>,
    listener: TcpListener,
    mining_mode: MiningMode,
) -> std::io::Result<()> {
    axum::serve(listener, router(AppState::with_mode(chain, mining_mode))).await
}

/// Axum entry point: parse the body, dispatch a single request or a batch, and
/// wrap the outcome.
///
/// The body is read as raw bytes and parsed here (not via `Json<...>`
/// extraction) so a JSON syntax error becomes a `-32700` JSON-RPC error with a
/// `200 OK` envelope, as clients expect, rather than a bare `400`. A top-level
/// array is a batch: each element is handled independently and the responses are
/// returned as an array.
async fn handle(State(state): State<AppState>, body: axum::body::Bytes) -> impl IntoResponse {
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return Json(error_response(Value::Null, RpcError::parse_error())),
    };

    match value {
        Value::Array(requests) => {
            // An empty batch array is itself an invalid request (JSON-RPC 2.0).
            if requests.is_empty() {
                return Json(error_response(
                    Value::Null,
                    RpcError::invalid_request("batch must contain at least one request"),
                ));
            }
            let mut responses = Vec::with_capacity(requests.len());
            for request in requests {
                responses.push(handle_one(&state, request).await);
            }
            Json(Value::Array(responses))
        }
        single => Json(handle_one(&state, single).await),
    }
}

/// Handle one JSON-RPC request value, returning its response envelope.
///
/// Shared by the single-request and batch paths. A value that isn't a valid
/// request object maps to `-32600` rather than taking down the whole batch.
async fn handle_one(state: &AppState, value: Value) -> Value {
    let request: JsonRpcRequest = match serde_json::from_value(value) {
        Ok(request) => request,
        Err(_) => {
            return error_response(
                Value::Null,
                RpcError::invalid_request("not a valid JSON-RPC request object"),
            );
        }
    };

    // The only structural requirement we enforce: a 2.0 request declares so.
    if request.jsonrpc != "2.0" {
        return error_response(
            request.id,
            RpcError::invalid_request("jsonrpc field must be exactly \"2.0\""),
        );
    }

    let id = request.id.clone();
    tracing::info!(method = %request.method, "rpc request");
    match dispatch(state, &request.method, &request.params).await {
        Ok(result) => success_response(id, result),
        Err(err) => {
            tracing::warn!(method = %request.method, code = err.code, message = %err.message, "rpc error");
            error_response(id, err)
        }
    }
}

/// Route a method name to its handler.
///
/// The first six methods are the assessment's required set; the rest are common
/// read methods most Ethereum clients expect on connect (chain id, block number,
/// tx/account/code/storage lookups), added for practical spec compliance.
async fn dispatch(state: &AppState, method: &str, params: &Value) -> Result<Value, RpcError> {
    match method {
        "eth_sendRawTransaction" => methods::send_raw_transaction(state, params).await,
        "eth_getBlockByNumber" => methods::get_block_by_number(state, params).await,
        "eth_getBlockByHash" => methods::get_block_by_hash(state, params).await,
        "eth_getTransactionReceipt" => methods::get_transaction_receipt(state, params).await,
        "eth_getBalance" => methods::get_balance(state, params).await,
        "eth_call" => methods::call(state, params).await,
        "eth_chainId" => methods::chain_id(state, params).await,
        "net_version" => methods::net_version(state, params).await,
        "eth_blockNumber" => methods::block_number(state, params).await,
        "eth_getTransactionByHash" => methods::get_transaction_by_hash(state, params).await,
        "eth_getTransactionCount" => methods::get_transaction_count(state, params).await,
        "eth_getCode" => methods::get_code(state, params).await,
        "eth_getStorageAt" => methods::get_storage_at(state, params).await,
        "evm_mine" => methods::mine(state, params).await,
        other => Err(RpcError::method_not_found(other)),
    }
}

/// Build a JSON-RPC 2.0 success envelope.
fn success_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// Build a JSON-RPC 2.0 error envelope.
fn error_response(id: Value, err: RpcError) -> Value {
    let mut error = json!({ "code": err.code, "message": err.message });
    if let Some(data) = err.data {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}
