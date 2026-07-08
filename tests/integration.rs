mod common;

use alloy_primitives::{Address, TxKind, U256};
use alloy_signer_local::PrivateKeySigner;
use common::{COUNTER_DEPLOY_CODE, DEV_KEY_0, TestNode, hex_bytes, rpc_call, sign_raw_tx};
use serde_json::json;

fn as_u256(value: &serde_json::Value) -> U256 {
    value
        .as_str()
        .expect("result is a hex string")
        .parse()
        .expect("valid hex quantity")
}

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

    let contract = deploy_counter(&client, &url, &signer, 0).await;
    increment(&client, &url, &signer, 1, contract).await;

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

    assert_eq!(read_counter(&client, &url, contract).await, U256::from(2));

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

    let contract;
    let balance_before_restart;
    let block2_hash;
    let deploy_tx_hash;
    {
        let node = TestNode::spawn(dir.path()).await;
        let url = node.url();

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

        assert_eq!(read_counter(&client, &url, contract).await, U256::from(3));

        node.shutdown().await;
    }

    let node = TestNode::spawn(dir.path()).await;
    let url = node.url();

    let latest = rpc_call(
        &client,
        &url,
        "eth_getBlockByNumber",
        json!(["latest", false]),
    )
    .await;
    assert_eq!(latest["result"]["number"], "0x3", "tip should persist");

    let block2 = rpc_call(
        &client,
        &url,
        "eth_getBlockByHash",
        json!([block2_hash, false]),
    )
    .await;
    assert_eq!(block2["result"]["number"], "0x2", "block persists by hash");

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

    assert_eq!(
        read_counter(&client, &url, contract).await,
        U256::from(3),
        "contract code and storage slot persisted"
    );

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
