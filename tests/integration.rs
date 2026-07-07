//! Phase 4: the mandatory end-to-end integration test, plus restart persistence.
//!
//! Both tests drive a real node over HTTP — nothing reaches into internals — so
//! they exercise the whole stack (JSON-RPC → EVM → sled) exactly as a client
//! would. The first proves the deploy → interact → mine → verify loop; the
//! second proves that all of that state survives a full node restart.
//!
//! Reading state via `eth_call`: the counter contract increments storage slot 0
//! and returns the *new* value on every call. Because `eth_call` executes but
//! discards its state changes, a call made when the committed slot is `N`
//! returns `N + 1` without persisting it. So "the committed counter is `N`" is
//! observed as "`eth_call` returns `N + 1`".

mod common;

use alloy_primitives::{Address, TxKind, U256};
use alloy_signer_local::PrivateKeySigner;
use common::{COUNTER_DEPLOY_CODE, DEV_KEY_0, TestNode, hex_bytes, rpc_call, sign_raw_tx};
use serde_json::json;

/// Parse a `0x`-prefixed JSON string result into a `U256`.
fn as_u256(value: &serde_json::Value) -> U256 {
    value
        .as_str()
        .expect("result is a hex string")
        .parse()
        .expect("valid hex quantity")
}

/// Deploy the counter, read back its address from the receipt.
async fn deploy_counter(
    client: &reqwest::Client,
    url: &str,
    signer: &PrivateKeySigner,
    nonce: u64,
) -> Address {
    let raw = sign_raw_tx(
        signer,
        nonce,
        TxKind::Create,
        hex_bytes(COUNTER_DEPLOY_CODE).into(),
    );
    let send = rpc_call(client, url, "eth_sendRawTransaction", json!([raw])).await;
    let tx_hash = send["result"].as_str().expect("deploy returns a tx hash");

    let receipt = rpc_call(client, url, "eth_getTransactionReceipt", json!([tx_hash])).await;
    assert_eq!(receipt["result"]["status"], "0x1", "deploy should succeed");
    receipt["result"]["contractAddress"]
        .as_str()
        .expect("deploy receipt has a contract address")
        .parse()
        .expect("valid address")
}

/// Send one increment call to the counter and assert the receipt succeeded.
async fn increment(
    client: &reqwest::Client,
    url: &str,
    signer: &PrivateKeySigner,
    nonce: u64,
    contract: Address,
) {
    let raw = sign_raw_tx(signer, nonce, TxKind::Call(contract), Default::default());
    let send = rpc_call(client, url, "eth_sendRawTransaction", json!([raw])).await;
    let tx_hash = send["result"].as_str().expect("call returns a tx hash");
    let receipt = rpc_call(client, url, "eth_getTransactionReceipt", json!([tx_hash])).await;
    assert_eq!(
        receipt["result"]["status"], "0x1",
        "increment should succeed"
    );
}

/// Read the counter via `eth_call` (returns committed slot + 1, uncommitted).
async fn read_counter(client: &reqwest::Client, url: &str, contract: Address) -> U256 {
    let call = rpc_call(
        client,
        url,
        "eth_call",
        json!([{ "to": contract.to_string(), "input": "0x" }, "latest"]),
    )
    .await;
    as_u256(&call["result"])
}

#[tokio::test]
async fn full_lifecycle_deploy_interact_mine_verify() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let signer: PrivateKeySigner = DEV_KEY_0.parse().unwrap();
    let sender = signer.address();

    let balance_before = as_u256(
        &rpc_call(
            &client,
            &url,
            "eth_getBalance",
            json!([sender.to_string(), "latest"]),
        )
        .await["result"],
    );

    // Deploy (block 1) then interact (block 2).
    let contract = deploy_counter(&client, &url, &signer, 0).await;
    increment(&client, &url, &signer, 1, contract).await;

    // The mined chain advanced to block 2, and that block references the
    // increment transaction.
    let latest = rpc_call(
        &client,
        &url,
        "eth_getBlockByNumber",
        json!(["latest", false]),
    )
    .await;
    assert_eq!(latest["result"]["number"], "0x2");
    assert_eq!(
        latest["result"]["transactions"].as_array().unwrap().len(),
        1
    );

    // Committed counter is 1, so eth_call (which re-runs increment and discards)
    // returns 2.
    assert_eq!(read_counter(&client, &url, contract).await, U256::from(2));

    // Gas was charged: the sender's balance decreased across the two txs.
    let balance_after = as_u256(
        &rpc_call(
            &client,
            &url,
            "eth_getBalance",
            json!([sender.to_string(), "latest"]),
        )
        .await["result"],
    );
    assert!(balance_after < balance_before, "gas should reduce balance");

    node.shutdown().await;
}

#[tokio::test]
async fn state_persists_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let client = reqwest::Client::new();
    let signer: PrivateKeySigner = DEV_KEY_0.parse().unwrap();
    let sender = signer.address();

    // --- First boot: deploy + two increments (blocks 1..=3, slot = 2). ---
    let contract;
    let balance_before_restart;
    let block2_hash;
    let deploy_tx_hash;
    {
        let node = TestNode::spawn(dir.path()).await;
        let url = node.url();

        // Capture the deploy tx hash so we can re-fetch its receipt post-restart.
        let raw = sign_raw_tx(
            &signer,
            0,
            TxKind::Create,
            hex_bytes(COUNTER_DEPLOY_CODE).into(),
        );
        let send = rpc_call(&client, &url, "eth_sendRawTransaction", json!([raw])).await;
        deploy_tx_hash = send["result"].as_str().unwrap().to_string();
        let receipt = rpc_call(
            &client,
            &url,
            "eth_getTransactionReceipt",
            json!([deploy_tx_hash]),
        )
        .await;
        contract = receipt["result"]["contractAddress"]
            .as_str()
            .unwrap()
            .parse::<Address>()
            .unwrap();

        increment(&client, &url, &signer, 1, contract).await;
        increment(&client, &url, &signer, 2, contract).await;

        // Record block 2's hash so we can look it up by hash after restarting.
        let block2 = rpc_call(&client, &url, "eth_getBlockByNumber", json!(["0x2", false])).await;
        block2_hash = block2["result"]["hash"].as_str().unwrap().to_string();

        balance_before_restart = as_u256(
            &rpc_call(
                &client,
                &url,
                "eth_getBalance",
                json!([sender.to_string(), "latest"]),
            )
            .await["result"],
        );

        // Committed counter is 2 → eth_call returns 3.
        assert_eq!(read_counter(&client, &url, contract).await, U256::from(3));

        // Shut down: awaits the server task, dropping the chain and releasing
        // the sled lock so the same directory can be reopened.
        node.shutdown().await;
    }

    // --- Second boot: same data directory, brand-new process state. ---
    let node = TestNode::spawn(dir.path()).await;
    let url = node.url();

    // Chain tip persisted at block 3.
    let latest = rpc_call(
        &client,
        &url,
        "eth_getBlockByNumber",
        json!(["latest", false]),
    )
    .await;
    assert_eq!(latest["result"]["number"], "0x3", "tip should persist");

    // Block lookups by number and by hash still resolve.
    let block2 = rpc_call(
        &client,
        &url,
        "eth_getBlockByHash",
        json!([block2_hash, false]),
    )
    .await;
    assert_eq!(block2["result"]["number"], "0x2", "block persists by hash");

    // The deploy receipt (and its contract address) survived.
    let receipt = rpc_call(
        &client,
        &url,
        "eth_getTransactionReceipt",
        json!([deploy_tx_hash]),
    )
    .await;
    assert_eq!(receipt["result"]["status"], "0x1");
    assert_eq!(
        receipt["result"]["contractAddress"]
            .as_str()
            .unwrap()
            .parse::<Address>()
            .unwrap(),
        contract,
        "contract address persists in the receipt"
    );

    // Contract code + storage slot persisted: committed counter is still 2, so
    // eth_call returns 3.
    assert_eq!(
        read_counter(&client, &url, contract).await,
        U256::from(3),
        "contract code and storage slot persisted"
    );

    // Balance persisted exactly.
    let balance_after_restart = as_u256(
        &rpc_call(
            &client,
            &url,
            "eth_getBalance",
            json!([sender.to_string(), "latest"]),
        )
        .await["result"],
    );
    assert_eq!(
        balance_after_restart, balance_before_restart,
        "account balance persists across restart"
    );

    // The chain is fully live after restart: the persisted nonce (3) lets a new
    // increment mine as block 4, bumping the committed counter to 3 (eth_call → 4).
    increment(&client, &url, &signer, 3, contract).await;
    let tip = rpc_call(
        &client,
        &url,
        "eth_getBlockByNumber",
        json!(["latest", false]),
    )
    .await;
    assert_eq!(
        tip["result"]["number"], "0x4",
        "chain continues after restart"
    );
    assert_eq!(read_counter(&client, &url, contract).await, U256::from(4));

    node.shutdown().await;
}
