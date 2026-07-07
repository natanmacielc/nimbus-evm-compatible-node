//! Phase 3 acceptance test: the JSON-RPC server round-trips a real transaction.
//!
//! Boots a node over HTTP, submits a signed deployment via
//! `eth_sendRawTransaction`, then reads it back with `eth_getTransactionReceipt`
//! and `eth_getBlockByNumber`, asserting the response envelopes and field shapes
//! match the Ethereum JSON-RPC spec.

mod common;

use alloy_primitives::{Address, TxKind, U256};
use alloy_signer_local::PrivateKeySigner;
use common::{
    COUNTER_DEPLOY_CODE, DEV_KEY_0, REVERT_DEPLOY_CODE, TestNode, hex_bytes, rpc_call, sign_raw_tx,
};
use serde_json::json;

#[tokio::test]
async fn send_raw_transaction_then_fetch_receipt_and_block() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();

    let signer: PrivateKeySigner = DEV_KEY_0.parse().unwrap();

    // --- eth_getBalance: dev account is funded at genesis. ---
    let balance = rpc_call(
        &client,
        &url,
        "eth_getBalance",
        json!([signer.address().to_string(), "latest"]),
    )
    .await;
    assert_eq!(balance["jsonrpc"], "2.0");
    assert_eq!(balance["id"], 1);
    let balance_hex = balance["result"].as_str().expect("balance is a hex string");
    assert!(balance_hex.starts_with("0x"));
    assert_ne!(balance_hex, "0x0", "genesis account should be funded");

    // --- eth_sendRawTransaction: deploy the counter contract. ---
    let raw = sign_raw_tx(
        &signer,
        0,
        TxKind::Create,
        hex_bytes(COUNTER_DEPLOY_CODE).into(),
    );
    let send = rpc_call(&client, &url, "eth_sendRawTransaction", json!([raw])).await;
    let tx_hash = send["result"].as_str().expect("result is a tx hash");
    assert!(tx_hash.starts_with("0x") && tx_hash.len() == 66);

    // --- eth_getTransactionReceipt: spec-shaped receipt for that tx. ---
    let receipt = rpc_call(&client, &url, "eth_getTransactionReceipt", json!([tx_hash])).await;
    let r = &receipt["result"];
    assert_eq!(r["transactionHash"], tx_hash);
    assert_eq!(r["status"], "0x1", "deployment should succeed");
    assert_eq!(r["blockNumber"], "0x1");
    assert!(
        r["contractAddress"].as_str().is_some(),
        "deployment receipt carries a contract address"
    );
    assert_eq!(r["from"], signer.address().to_string().to_lowercase());
    assert!(r["logsBloom"].as_str().unwrap().starts_with("0x"));

    // --- eth_getBlockByNumber: the mined block, with full tx objects. ---
    let block = rpc_call(&client, &url, "eth_getBlockByNumber", json!(["0x1", true])).await;
    let b = &block["result"];
    assert_eq!(b["number"], "0x1");
    assert!(b["hash"].as_str().unwrap().starts_with("0x"));
    let txs = b["transactions"].as_array().expect("transactions array");
    assert_eq!(txs.len(), 1);
    assert_eq!(txs[0]["hash"], tx_hash);
    assert_eq!(txs[0]["blockNumber"], "0x1");

    // --- Error path: unknown method maps to -32601. ---
    let unknown = rpc_call(&client, &url, "eth_notARealMethod", json!([])).await;
    assert_eq!(unknown["error"]["code"], -32601);

    // --- Absent data returns JSON null, not an error. ---
    let missing = rpc_call(
        &client,
        &url,
        "eth_getTransactionReceipt",
        json!(["0x0000000000000000000000000000000000000000000000000000000000000000"]),
    )
    .await;
    assert!(missing["result"].is_null());

    node.shutdown().await;
}

#[tokio::test]
async fn eth_call_on_reverting_contract_returns_error() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let signer: PrivateKeySigner = DEV_KEY_0.parse().unwrap();

    // Deploy a contract whose every call reverts.
    let raw = sign_raw_tx(
        &signer,
        0,
        TxKind::Create,
        hex_bytes(REVERT_DEPLOY_CODE).into(),
    );
    let send = rpc_call(&client, &url, "eth_sendRawTransaction", json!([raw])).await;
    let tx_hash = send["result"].as_str().unwrap();
    let receipt = rpc_call(&client, &url, "eth_getTransactionReceipt", json!([tx_hash])).await;
    let contract = receipt["result"]["contractAddress"].as_str().unwrap();

    // eth_call against it must surface a JSON-RPC execution error (not a
    // successful empty result).
    let call = rpc_call(
        &client,
        &url,
        "eth_call",
        json!([{ "to": contract, "input": "0x" }, "latest"]),
    )
    .await;
    assert!(call["result"].is_null(), "revert must not yield a result");
    assert_eq!(call["error"]["code"], -32000);
    assert_eq!(call["error"]["message"], "execution reverted");

    node.shutdown().await;
}

#[tokio::test]
async fn additional_read_methods() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let signer: PrivateKeySigner = DEV_KEY_0.parse().unwrap();

    // eth_chainId / net_version reflect chain id 1337 (0x539).
    let chain_id = rpc_call(&client, &url, "eth_chainId", json!([])).await;
    assert_eq!(chain_id["result"], "0x539");
    let net = rpc_call(&client, &url, "net_version", json!([])).await;
    assert_eq!(net["result"], "1337");

    // Fresh chain: tip is block 0.
    let bn = rpc_call(&client, &url, "eth_blockNumber", json!([])).await;
    assert_eq!(bn["result"], "0x0");

    // Deploy the counter (block 1) and increment it once (block 2).
    let deploy = sign_raw_tx(
        &signer,
        0,
        TxKind::Create,
        hex_bytes(COUNTER_DEPLOY_CODE).into(),
    );
    let send = rpc_call(&client, &url, "eth_sendRawTransaction", json!([deploy])).await;
    let deploy_hash = send["result"].as_str().unwrap().to_string();
    let receipt = rpc_call(
        &client,
        &url,
        "eth_getTransactionReceipt",
        json!([deploy_hash.clone()]),
    )
    .await;
    let contract: Address = receipt["result"]["contractAddress"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let inc = sign_raw_tx(&signer, 1, TxKind::Call(contract), Default::default());
    rpc_call(&client, &url, "eth_sendRawTransaction", json!([inc])).await;

    // eth_blockNumber advanced to 2.
    let bn = rpc_call(&client, &url, "eth_blockNumber", json!([])).await;
    assert_eq!(bn["result"], "0x2");

    // eth_getTransactionCount: the sender has sent 2 transactions.
    let count = rpc_call(
        &client,
        &url,
        "eth_getTransactionCount",
        json!([signer.address().to_string(), "latest"]),
    )
    .await;
    assert_eq!(count["result"], "0x2");

    // eth_getCode: the contract has deployed bytecode (18-byte runtime → 0x + 36 hex).
    let code = rpc_call(
        &client,
        &url,
        "eth_getCode",
        json!([contract.to_string(), "latest"]),
    )
    .await;
    let code_hex = code["result"].as_str().unwrap();
    assert!(code_hex.starts_with("0x") && code_hex.len() == 2 + 36);

    // eth_getStorageAt: slot 0 holds the counter value, now 1, as 32-byte data.
    let slot = rpc_call(
        &client,
        &url,
        "eth_getStorageAt",
        json!([contract.to_string(), "0x0", "latest"]),
    )
    .await;
    assert_eq!(
        slot["result"].as_str().unwrap().parse::<U256>().unwrap(),
        U256::from(1)
    );

    // eth_getTransactionByHash: returns the deploy tx object.
    let tx = rpc_call(
        &client,
        &url,
        "eth_getTransactionByHash",
        json!([deploy_hash.clone()]),
    )
    .await;
    assert_eq!(tx["result"]["hash"], deploy_hash);
    assert_eq!(tx["result"]["blockNumber"], "0x1");

    node.shutdown().await;
}
