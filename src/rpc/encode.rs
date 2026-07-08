use alloy_consensus::transaction::Transaction;
use alloy_consensus::{TxEnvelope, TxType};
use alloy_eips::eip2718::Decodable2718;
use alloy_primitives::{Bloom, Log, U256};
use serde_json::{Value, json};

use crate::rpc::error::RpcError;
use crate::storage::Storage;
use crate::storage::types::{StoredBlock, StoredReceipt, StoredTx};

pub fn quantity(n: u64) -> Value {
    Value::String(format!("0x{n:x}"))
}

pub fn quantity_u128(n: u128) -> Value {
    Value::String(format!("0x{n:x}"))
}

pub fn quantity_u256(n: U256) -> Value {
    Value::String(format!("0x{n:x}"))
}

pub fn data_u256(value: U256) -> Value {
    Value::String(format!("0x{value:064x}"))
}

pub fn block_to_json(
    block: &StoredBlock,
    full: bool,
    storage: &Storage,
) -> Result<Value, RpcError> {
    let header = &block.header;
    let hash = header.hash_slow();

    let transactions = if full {
        let mut objects = Vec::with_capacity(block.tx_hashes.len());
        for tx_hash in &block.tx_hashes {
            if let Some(tx) = storage.get_tx(tx_hash)? {
                objects.push(tx_to_json(&tx, storage)?);
            }
        }
        Value::Array(objects)
    } else {
        Value::Array(block.tx_hashes.iter().map(|h| json!(h)).collect())
    };

    Ok(json!({
        "number": quantity(header.number),
        "hash": hash,
        "parentHash": header.parent_hash,
        "nonce": header.nonce,
        "sha3Uncles": header.ommers_hash,
        "logsBloom": header.logs_bloom,
        "transactionsRoot": header.transactions_root,
        "stateRoot": header.state_root,
        "receiptsRoot": header.receipts_root,
        "miner": header.beneficiary,
        "difficulty": quantity_u256(header.difficulty),
        "totalDifficulty": "0x0",
        "extraData": header.extra_data,
        "size": "0x0",
        "gasLimit": quantity(header.gas_limit),
        "gasUsed": quantity(header.gas_used),
        "timestamp": quantity(header.timestamp),
        "baseFeePerGas": header.base_fee_per_gas.map(quantity),
        "transactions": transactions,
        "uncles": [],
    }))
}

pub fn tx_to_json(tx: &StoredTx, storage: &Storage) -> Result<Value, RpcError> {
    let envelope = TxEnvelope::decode_2718(&mut tx.raw.as_ref())
        .map_err(|e| RpcError::internal(format!("stored tx failed to decode: {e}")))?;

    let base_fee = storage
        .get_block_by_number(tx.block_number)?
        .and_then(|block| block.header.base_fee_per_gas)
        .unwrap_or(0);

    let signature = envelope.signature();
    let y_parity = signature.v() as u64;
    let v = match envelope.tx_type() {
        TxType::Legacy => match envelope.chain_id() {
            Some(chain_id) => 35 + chain_id * 2 + y_parity,
            None => 27 + y_parity,
        },
        _ => y_parity,
    };

    let mut object = json!({
        "hash": tx.hash,
        "nonce": quantity(envelope.nonce()),
        "blockHash": tx.block_hash,
        "blockNumber": quantity(tx.block_number),
        "transactionIndex": quantity(tx.tx_index),
        "from": tx.sender,
        "to": envelope.to(),
        "value": quantity_u256(envelope.value()),
        "gas": quantity(envelope.gas_limit()),
        "gasPrice": quantity_u128(envelope.effective_gas_price(Some(base_fee))),
        "input": envelope.input(),
        "chainId": envelope.chain_id().map(quantity),
        "type": quantity(envelope.tx_type() as u64),
        "v": quantity(v),
        "yParity": quantity(y_parity),
        "r": quantity_u256(signature.r()),
        "s": quantity_u256(signature.s()),
    });

    if envelope.tx_type() != TxType::Legacy {
        object["maxFeePerGas"] = quantity_u128(envelope.max_fee_per_gas());
        if let Some(tip) = envelope.max_priority_fee_per_gas() {
            object["maxPriorityFeePerGas"] = quantity_u128(tip);
        }
    }

    Ok(object)
}

pub fn receipt_to_json(receipt: &StoredReceipt, storage: &Storage) -> Result<Value, RpcError> {
    let base_fee = storage
        .get_block_by_number(receipt.block_number)?
        .and_then(|block| block.header.base_fee_per_gas)
        .unwrap_or(0);
    let effective_gas_price = match storage.get_tx(&receipt.tx_hash)? {
        Some(tx) => TxEnvelope::decode_2718(&mut tx.raw.as_ref())
            .map(|e| e.effective_gas_price(Some(base_fee)))
            .unwrap_or(0),
        None => 0,
    };

    let logs: Vec<Value> = receipt
        .logs
        .iter()
        .enumerate()
        .map(|(index, log)| log_to_json(log, receipt, index as u64))
        .collect();

    Ok(json!({
        "transactionHash": receipt.tx_hash,
        "transactionIndex": quantity(receipt.tx_index),
        "blockHash": receipt.block_hash,
        "blockNumber": quantity(receipt.block_number),
        "from": receipt.from,
        "to": receipt.to,
        "cumulativeGasUsed": quantity(receipt.cumulative_gas_used),
        "gasUsed": quantity(receipt.gas_used),
        "contractAddress": receipt.contract_address,
        "logs": logs,
        "logsBloom": logs_bloom(&receipt.logs),
        "status": if receipt.status { "0x1" } else { "0x0" },
        "type": "0x0",
        "effectiveGasPrice": quantity_u128(effective_gas_price),
    }))
}

fn log_to_json(log: &Log, receipt: &StoredReceipt, log_index: u64) -> Value {
    json!({
        "address": log.address,
        "topics": log.topics(),
        "data": log.data.data,
        "blockHash": receipt.block_hash,
        "blockNumber": quantity(receipt.block_number),
        "transactionHash": receipt.tx_hash,
        "transactionIndex": quantity(receipt.tx_index),
        "logIndex": quantity(log_index),
        "removed": false,
    })
}

fn logs_bloom(logs: &[Log]) -> Bloom {
    let mut bloom = Bloom::default();
    for log in logs {
        bloom.m3_2048(log.address.as_slice());
        for topic in log.topics() {
            bloom.m3_2048(topic.as_slice());
        }
    }
    bloom
}
