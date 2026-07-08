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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiningMode {
    Auto,
    Manual,
}

#[derive(Clone)]
pub struct AppState {
    pub chain: Arc<Chain>,
    pub write_lock: Arc<Mutex<()>>,
    pub mempool: Arc<Mutex<Vec<Bytes>>>,
    pub mining_mode: MiningMode,
}

impl AppState {
    pub fn with_mode(chain: Arc<Chain>, mining_mode: MiningMode) -> Self {
        Self {
            chain,
            write_lock: Arc::new(Mutex::new(())),
            mempool: Arc::new(Mutex::new(Vec::new())),
            mining_mode,
        }
    }
}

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

pub fn router(state: AppState) -> Router {
    Router::new().route("/", post(handle)).with_state(state)
}

pub async fn serve(
    chain: Arc<Chain>,
    listener: TcpListener,
    mining_mode: MiningMode,
) -> std::io::Result<()> {
    axum::serve(listener, router(AppState::with_mode(chain, mining_mode))).await
}

async fn handle(State(state): State<AppState>, body: axum::body::Bytes) -> impl IntoResponse {
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return Json(error_response(Value::Null, RpcError::parse_error())),
    };

    match value {
        Value::Array(requests) => {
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
        "eth_estimateGas" => methods::estimate_gas(state, params).await,
        "eth_gasPrice" => methods::gas_price(state, params).await,
        "web3_clientVersion" => methods::client_version(state, params).await,
        "net_listening" => methods::net_listening(state, params).await,
        "evm_mine" => methods::mine(state, params).await,
        other => Err(RpcError::method_not_found(other)),
    }
}

fn success_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_response(id: Value, err: RpcError) -> Value {
    let mut error = json!({ "code": err.code, "message": err.message });
    if let Some(data) = err.data {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}
