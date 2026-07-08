use alloy_primitives::{Address, B256, Bytes, TxKind, U256};
use alloy_rpc_types::TransactionRequest;
use revm::context::TxEnv;
use revm::primitives::KECCAK_EMPTY;
use serde_json::{Value, json};

use crate::chain::CHAIN_ID;
use crate::evm::executor;
use crate::rpc::encode::{
    block_to_json, data_u256, quantity, quantity_u256, receipt_to_json, tx_to_json,
};
use crate::rpc::error::RpcError;
use crate::rpc::{AppState, MiningMode};

pub async fn send_raw_transaction(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let raw = parse_bytes(params, 0)?;

    match state.mining_mode {
        MiningMode::Auto => {
            let _guard = state.write_lock.lock().await;
            let tx_hash = state.chain.mine_transaction(raw)?;
            Ok(json!(tx_hash))
        }
        MiningMode::Manual => {
            let tx_hash = executor::validate(&raw)?;
            state.mempool.lock().await.push(raw);
            Ok(json!(tx_hash))
        }
    }
}

pub async fn mine(state: &AppState, _params: &Value) -> Result<Value, RpcError> {
    let _guard = state.write_lock.lock().await;
    let pending = std::mem::take(&mut *state.mempool.lock().await);
    let sealed = state.chain.seal_block(pending)?;
    Ok(quantity(sealed.number))
}

pub async fn get_block_by_number(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let tag = parse_str(params, 0)?;
    let full = param_at(params, 1)
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let storage = state.chain.storage();
    let number = match resolve_block_tag(state, tag)? {
        Some(number) => number,
        None => return Ok(Value::Null),
    };
    match storage.get_block_by_number(number)? {
        Some(block) => block_to_json(&block, full, storage),
        None => Ok(Value::Null),
    }
}

pub async fn get_block_by_hash(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let hash = parse_b256(params, 0)?;
    let full = param_at(params, 1)
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let storage = state.chain.storage();
    match storage.get_block_by_hash(&hash)? {
        Some(block) => block_to_json(&block, full, storage),
        None => Ok(Value::Null),
    }
}

pub async fn get_transaction_receipt(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let hash = parse_b256(params, 0)?;
    let storage = state.chain.storage();
    match storage.get_receipt(&hash)? {
        Some(receipt) => receipt_to_json(&receipt, storage),
        None => Ok(Value::Null),
    }
}

pub async fn get_balance(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let address = parse_address(params, 0)?;
    let balance = state
        .chain
        .storage()
        .get_account(&address)?
        .map(|account| account.balance)
        .unwrap_or(U256::ZERO);
    Ok(quantity_u256(balance))
}

pub async fn call(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let request: TransactionRequest = serde_json::from_value(
        param_at(params, 0)
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("missing call object"))?,
    )
    .map_err(|e| RpcError::invalid_params(format!("invalid call object: {e}")))?;

    let tx_env = tx_env_from_request(&request);
    let ctx = state.chain.latest_context()?;
    let output = executor::call(state.chain.storage(), tx_env, &ctx, CHAIN_ID)?;
    Ok(json!(output))
}

pub async fn chain_id(_state: &AppState, _params: &Value) -> Result<Value, RpcError> {
    Ok(quantity(CHAIN_ID))
}

pub async fn net_version(_state: &AppState, _params: &Value) -> Result<Value, RpcError> {
    Ok(json!(CHAIN_ID.to_string()))
}

pub async fn block_number(state: &AppState, _params: &Value) -> Result<Value, RpcError> {
    let number = state.chain.storage().latest_block_number()?.unwrap_or(0);
    Ok(quantity(number))
}

pub async fn get_transaction_by_hash(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let hash = parse_b256(params, 0)?;
    let storage = state.chain.storage();
    match storage.get_tx(&hash)? {
        Some(tx) => tx_to_json(&tx, storage),
        None => Ok(Value::Null),
    }
}

pub async fn get_transaction_count(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let address = parse_address(params, 0)?;
    let nonce = state
        .chain
        .storage()
        .get_account(&address)?
        .map(|account| account.nonce)
        .unwrap_or(0);
    Ok(quantity(nonce))
}

pub async fn get_code(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let address = parse_address(params, 0)?;
    let storage = state.chain.storage();
    let code = match storage.get_account(&address)? {
        Some(account) if account.code_hash != KECCAK_EMPTY => {
            storage.get_code(&account.code_hash)?.unwrap_or_default()
        }
        _ => Bytes::new(),
    };
    Ok(json!(code))
}

pub async fn get_storage_at(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let address = parse_address(params, 0)?;
    let slot = parse_u256(params, 1)?;
    let value = state
        .chain
        .storage()
        .get_slot(&address, &slot)?
        .unwrap_or(U256::ZERO);
    Ok(data_u256(value))
}

pub async fn estimate_gas(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let request: TransactionRequest = serde_json::from_value(
        param_at(params, 0)
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("missing call object"))?,
    )
    .map_err(|e| RpcError::invalid_params(format!("invalid call object: {e}")))?;

    let tx_env = tx_env_from_request(&request);
    let ctx = state.chain.latest_context()?;
    let gas_used = executor::estimate_gas(state.chain.storage(), tx_env, &ctx, CHAIN_ID)?;
    Ok(quantity(gas_used))
}

pub async fn gas_price(state: &AppState, _params: &Value) -> Result<Value, RpcError> {
    let ctx = state.chain.latest_context()?;
    Ok(quantity(ctx.basefee))
}

pub async fn client_version(_state: &AppState, _params: &Value) -> Result<Value, RpcError> {
    Ok(json!("nimbus/v0.1.0"))
}

pub async fn net_listening(_state: &AppState, _params: &Value) -> Result<Value, RpcError> {
    Ok(json!(true))
}

fn tx_env_from_request(request: &TransactionRequest) -> TxEnv {
    TxEnv::builder()
        .caller(request.from.unwrap_or(Address::ZERO))
        .kind(request.to.unwrap_or(TxKind::Create))
        .value(request.value.unwrap_or(U256::ZERO))
        .data(request.input.input().cloned().unwrap_or_default())
        .gas_limit(request.gas.unwrap_or(crate::chain::BLOCK_GAS_LIMIT))
        .gas_price(request.gas_price.or(request.max_fee_per_gas).unwrap_or(0))
        .gas_priority_fee(Some(request.max_priority_fee_per_gas.unwrap_or(0)))
        .chain_id(Some(CHAIN_ID))
        .build_fill()
}

fn resolve_block_tag(state: &AppState, tag: &str) -> Result<Option<u64>, RpcError> {
    match tag {
        "latest" | "pending" | "safe" | "finalized" => {
            Ok(state.chain.storage().latest_block_number()?)
        }
        "earliest" => Ok(Some(0)),
        hex => {
            let number = parse_hex_u64(hex)
                .ok_or_else(|| RpcError::invalid_params(format!("invalid block number: {hex}")))?;
            Ok(Some(number))
        }
    }
}

fn param_at(params: &Value, index: usize) -> Option<&Value> {
    params.as_array().and_then(|arr| arr.get(index))
}

fn parse_str(params: &Value, index: usize) -> Result<&str, RpcError> {
    param_at(params, index)
        .and_then(Value::as_str)
        .ok_or_else(|| {
            RpcError::invalid_params(format!("expected string param at position {index}"))
        })
}

fn parse_bytes(params: &Value, index: usize) -> Result<Bytes, RpcError> {
    let s = parse_str(params, index)?;
    s.parse::<Bytes>()
        .map_err(|e| RpcError::invalid_params(format!("invalid hex bytes: {e}")))
}

fn parse_b256(params: &Value, index: usize) -> Result<B256, RpcError> {
    let s = parse_str(params, index)?;
    s.parse::<B256>()
        .map_err(|e| RpcError::invalid_params(format!("invalid hash: {e}")))
}

fn parse_u256(params: &Value, index: usize) -> Result<U256, RpcError> {
    let s = parse_str(params, index)?;
    s.parse::<U256>()
        .map_err(|e| RpcError::invalid_params(format!("invalid 256-bit integer: {e}")))
}

fn parse_address(params: &Value, index: usize) -> Result<Address, RpcError> {
    let s = parse_str(params, index)?;
    s.parse::<Address>()
        .map_err(|e| RpcError::invalid_params(format!("invalid address: {e}")))
}

fn parse_hex_u64(s: &str) -> Option<u64> {
    let stripped = s.strip_prefix("0x")?;
    u64::from_str_radix(stripped, 16).ok()
}
