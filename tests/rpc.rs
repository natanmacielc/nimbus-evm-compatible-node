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
async fn batch_requests_return_an_array_of_responses() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();

    // A batch mixing a valid read, an unknown method, and a second valid read.
    let batch = json!([
        { "jsonrpc": "2.0", "id": 1, "method": "eth_chainId", "params": [] },
        { "jsonrpc": "2.0", "id": 2, "method": "eth_notARealMethod", "params": [] },
        { "jsonrpc": "2.0", "id": 3, "method": "eth_blockNumber", "params": [] },
    ]);
    let responses: serde_json::Value = client
        .post(&url)
        .json(&batch)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let arr = responses.as_array().expect("batch yields an array");
    assert_eq!(arr.len(), 3, "one response per request");
    // Responses carry their request's id and the expected result/error.
    assert_eq!(arr[0]["id"], 1);
    assert_eq!(arr[0]["result"], "0x539");
    assert_eq!(arr[1]["id"], 2);
    assert_eq!(arr[1]["error"]["code"], -32601);
    assert_eq!(arr[2]["id"], 3);
    assert_eq!(arr[2]["result"], "0x0");

    // An empty batch is a single invalid-request error, not an array.
    let empty: serde_json::Value = client
        .post(&url)
        .json(&json!([]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty["error"]["code"], -32600);

    node.shutdown().await;
}

#[tokio::test]
async fn transaction_object_carries_signature_and_block_carries_real_roots() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let signer: PrivateKeySigner = DEV_KEY_0.parse().unwrap();

    let raw = sign_raw_tx(
        &signer,
        0,
        TxKind::Create,
        hex_bytes(COUNTER_DEPLOY_CODE).into(),
    );
    let send = rpc_call(&client, &url, "eth_sendRawTransaction", json!([raw])).await;
    let tx_hash = send["result"].as_str().unwrap().to_string();

    // The full transaction object now includes v/r/s/yParity, all recoverable
    // from the stored raw bytes.
    let tx = rpc_call(&client, &url, "eth_getTransactionByHash", json!([tx_hash])).await;
    let t = &tx["result"];
    let zero_word = "0x0000000000000000000000000000000000000000000000000000000000000000";
    for field in ["v", "yParity", "r", "s"] {
        assert!(
            t[field].as_str().is_some(),
            "tx object must carry `{field}`"
        );
    }
    assert_ne!(t["r"], "0x0", "r must be the real signature scalar");
    assert_ne!(t["s"], "0x0", "s must be the real signature scalar");
    // A legacy tx on chain 1337 encodes v as 35 + 2*1337 + yParity ∈ {2709, 2710}.
    let v = u64::from_str_radix(t["v"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
    assert!(
        v == 2709 || v == 2710,
        "legacy v must be EIP-155 encoded, got {v}"
    );

    // The mined block's transactions and receipts roots are real (non-zero),
    // not the header's zero defaults.
    let block = rpc_call(&client, &url, "eth_getBlockByNumber", json!(["0x1", false])).await;
    let b = &block["result"];
    assert_ne!(
        b["transactionsRoot"], zero_word,
        "transactionsRoot must be computed"
    );
    assert_ne!(
        b["receiptsRoot"], zero_word,
        "receiptsRoot must be computed"
    );

    node.shutdown().await;
}

#[tokio::test]
async fn state_root_is_real_and_deterministic() {
    /// Fetch a block's `stateRoot`.
    async fn state_root(client: &reqwest::Client, url: &str, tag: &str) -> String {
        let block = rpc_call(client, url, "eth_getBlockByNumber", json!([tag, false])).await;
        block["result"]["stateRoot"]
            .as_str()
            .expect("block carries a stateRoot")
            .to_string()
    }

    // The all-zero hash (a defaulted root) and the empty-trie root — the state
    // root must be neither, since genesis funds three accounts.
    let zero = "0x0000000000000000000000000000000000000000000000000000000000000000";
    let empty_trie = "0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421";

    let dir_a = tempfile::tempdir().unwrap();
    let node_a = TestNode::spawn(dir_a.path()).await;
    let client = reqwest::Client::new();
    let url_a = node_a.url();
    let signer: PrivateKeySigner = DEV_KEY_0.parse().unwrap();

    let genesis_root = state_root(&client, &url_a, "0x0").await;
    assert_ne!(
        genesis_root, zero,
        "genesis state root is computed, not default"
    );
    assert_ne!(
        genesis_root, empty_trie,
        "genesis funds accounts, so not empty"
    );

    // Mutating state changes the root.
    let raw = sign_raw_tx(
        &signer,
        0,
        TxKind::Create,
        hex_bytes(COUNTER_DEPLOY_CODE).into(),
    );
    rpc_call(&client, &url_a, "eth_sendRawTransaction", json!([raw])).await;
    let block1_root = state_root(&client, &url_a, "0x1").await;
    assert_ne!(
        block1_root, genesis_root,
        "a state change must change the state root"
    );

    // A second, independent node reaches the identical genesis root — the root is
    // a deterministic function of state, which is what makes it a cross-node check.
    let dir_b = tempfile::tempdir().unwrap();
    let node_b = TestNode::spawn(dir_b.path()).await;
    let url_b = node_b.url();
    assert_eq!(
        state_root(&client, &url_b, "0x0").await,
        genesis_root,
        "genesis state root is deterministic across nodes"
    );

    node_a.shutdown().await;
    node_b.shutdown().await;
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
