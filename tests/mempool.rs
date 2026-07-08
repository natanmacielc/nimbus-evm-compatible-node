mod common;

use alloy_primitives::{Address, TxKind, U256};
use alloy_signer_local::PrivateKeySigner;
use common::{
    COUNTER_DEPLOY_CODE, DEV_ADDR_1, DEV_KEY_0, TestNode, hex_bytes, rpc_call, sign_legacy,
    sign_raw_tx,
};
use nimbus::chain::CHAIN_ID;
use nimbus::rpc::MiningMode;
use serde_json::json;

const ONE_ETH: u128 = 1_000_000_000_000_000_000;

async fn block_number(client: &reqwest::Client, url: &str) -> u64 {
    let r = rpc_call(client, url, "eth_blockNumber", json!([])).await;
    u64::from_str_radix(r["result"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}

async fn balance(client: &reqwest::Client, url: &str, addr: &str) -> U256 {
    let r = rpc_call(client, url, "eth_getBalance", json!([addr, "latest"])).await;
    r["result"].as_str().unwrap().parse().unwrap()
}

#[tokio::test]
async fn manual_mode_pools_then_seals_many_txs_into_one_block() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn_with_mode(dir.path(), MiningMode::Manual).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let dev0: PrivateKeySigner = DEV_KEY_0.parse().unwrap();
    let recipient: Address = DEV_ADDR_1.parse().unwrap();

    let dev1_before = balance(&client, &url, DEV_ADDR_1).await;
    let value = U256::from(ONE_ETH);

    let mut hashes = Vec::new();
    for nonce in 0..3u64 {
        let raw = sign_legacy(
            &dev0,
            CHAIN_ID,
            nonce,
            1_000_000_000,
            1_000_000,
            TxKind::Call(recipient),
            value,
            Default::default(),
        );
        let send = rpc_call(&client, &url, "eth_sendRawTransaction", json!([raw])).await;
        hashes.push(
            send["result"]
                .as_str()
                .expect("pooled tx returns a hash")
                .to_string(),
        );
    }

    assert_eq!(
        block_number(&client, &url).await,
        0,
        "pooling must not mine"
    );

    let mined = rpc_call(&client, &url, "evm_mine", json!([])).await;
    assert_eq!(mined["result"], "0x1", "evm_mine seals block 1");
    assert_eq!(block_number(&client, &url).await, 1);

    let block = rpc_call(&client, &url, "eth_getBlockByNumber", json!(["0x1", true])).await;
    let txs = block["result"]["transactions"].as_array().unwrap();
    assert_eq!(txs.len(), 3, "all three txs are in the one block");

    let mut last_cumulative = 0u64;
    for (index, hash) in hashes.iter().enumerate() {
        let receipt = rpc_call(&client, &url, "eth_getTransactionReceipt", json!([hash])).await;
        let r = &receipt["result"];
        assert_eq!(r["status"], "0x1");
        assert_eq!(r["blockNumber"], "0x1");
        assert_eq!(
            u64::from_str_radix(
                r["transactionIndex"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("0x"),
                16
            )
            .unwrap(),
            index as u64,
            "receipt carries its position in the block"
        );
        let cumulative = u64::from_str_radix(
            r["cumulativeGasUsed"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x"),
            16,
        )
        .unwrap();
        assert!(
            cumulative > last_cumulative,
            "cumulative gas must increase across the block"
        );
        last_cumulative = cumulative;
    }

    assert_eq!(
        balance(&client, &url, DEV_ADDR_1).await - dev1_before,
        U256::from(3u64) * value
    );
    let count = rpc_call(
        &client,
        &url,
        "eth_getTransactionCount",
        json!([dev0.address().to_string(), "latest"]),
    )
    .await;
    assert_eq!(count["result"], "0x3");

    node.shutdown().await;
}

#[tokio::test]
async fn one_block_can_deploy_and_then_call_the_same_contract() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn_with_mode(dir.path(), MiningMode::Manual).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let dev0: PrivateKeySigner = DEV_KEY_0.parse().unwrap();

    let contract = dev0.address().create(0);

    let deploy = sign_raw_tx(
        &dev0,
        0,
        TxKind::Create,
        hex_bytes(COUNTER_DEPLOY_CODE).into(),
    );
    let inc1 = sign_raw_tx(&dev0, 1, TxKind::Call(contract), Default::default());
    let inc2 = sign_raw_tx(&dev0, 2, TxKind::Call(contract), Default::default());
    for raw in [deploy, inc1, inc2] {
        rpc_call(&client, &url, "eth_sendRawTransaction", json!([raw])).await;
    }

    let mined = rpc_call(&client, &url, "evm_mine", json!([])).await;
    assert_eq!(mined["result"], "0x1");

    let slot = rpc_call(
        &client,
        &url,
        "eth_getStorageAt",
        json!([contract.to_string(), "0x0", "latest"]),
    )
    .await;
    assert_eq!(
        slot["result"].as_str().unwrap().parse::<U256>().unwrap(),
        U256::from(2),
        "both increments in the block saw the freshly-deployed contract"
    );

    node.shutdown().await;
}
