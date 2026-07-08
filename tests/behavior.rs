//! Behavioral reliability tests: the failure paths and real-world scenarios
//! that the phase tests don't cover.
//!
//! The phase tests prove the happy path works; these prove the node *rejects*
//! bad input, handles reverts/logs/value-transfers correctly, and serializes
//! concurrent writes without corrupting the chain. All run over real HTTP.

mod common;

use std::collections::HashSet;

use alloy_primitives::{Address, TxKind, U256};
use alloy_signer_local::PrivateKeySigner;
use common::{
    DEV_ADDR_1, DEV_KEY_0, LOG_EMITTER_DEPLOY_CODE, NON_DEV_KEY, STORE_THEN_REVERT_DEPLOY_CODE,
    TestNode, hex_bytes, rpc_call, sign_legacy, sign_raw_tx,
};
use nimbus::chain::CHAIN_ID;
use serde_json::{Value, json};

/// One ETH in wei.
const ONE_ETH: u128 = 1_000_000_000_000_000_000;

fn genesis_balance() -> U256 {
    U256::from(10_000u64) * U256::from(ONE_ETH)
}

async fn balance(client: &reqwest::Client, url: &str, addr: &str) -> U256 {
    let r = rpc_call(client, url, "eth_getBalance", json!([addr, "latest"])).await;
    r["result"].as_str().unwrap().parse().unwrap()
}

async fn block_number(client: &reqwest::Client, url: &str) -> u64 {
    let r = rpc_call(client, url, "eth_blockNumber", json!([])).await;
    let hex = r["result"].as_str().unwrap();
    u64::from_str_radix(hex.trim_start_matches("0x"), 16).unwrap()
}

/// Submit a signed raw tx, return its receipt (after automine).
async fn send_and_receipt(client: &reqwest::Client, url: &str, raw: &str) -> Value {
    let send = rpc_call(client, url, "eth_sendRawTransaction", json!([raw])).await;
    let hash = send["result"]
        .as_str()
        .expect("submission returned a tx hash");
    rpc_call(client, url, "eth_getTransactionReceipt", json!([hash])).await
}

#[tokio::test]
async fn invalid_transactions_are_rejected_and_do_not_mine() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let dev0: PrivateKeySigner = DEV_KEY_0.parse().unwrap();
    let poor: PrivateKeySigner = NON_DEV_KEY.parse().unwrap();

    // A helper asserting a raw tx is rejected with an execution error and that
    // the chain does not advance.
    async fn assert_rejected(client: &reqwest::Client, url: &str, raw: &str) {
        let before = block_number(client, url).await;
        let resp = rpc_call(client, url, "eth_sendRawTransaction", json!([raw])).await;
        assert!(
            resp["result"].is_null(),
            "rejected tx must not return a hash: {resp}"
        );
        assert_eq!(
            resp["error"]["code"], -32000,
            "expected execution error: {resp}"
        );
        assert_eq!(
            block_number(client, url).await,
            before,
            "a rejected tx must not mine a block"
        );
    }

    // Nonce too high (account nonce is 0, tx claims 5).
    assert_rejected(
        &client,
        &url,
        &sign_raw_tx(&dev0, 5, TxKind::Call(Address::ZERO), Default::default()),
    )
    .await;

    // Insufficient funds: the signer controls an unfunded account.
    assert_rejected(
        &client,
        &url,
        &sign_raw_tx(&poor, 0, TxKind::Call(Address::ZERO), Default::default()),
    )
    .await;

    // Wrong chain id (signed for 9999, node is 1337) — replay protection.
    assert_rejected(
        &client,
        &url,
        &sign_legacy(
            &dev0,
            9999,
            0,
            1_000_000_000,
            1_000_000,
            TxKind::Call(Address::ZERO),
            U256::ZERO,
            Default::default(),
        ),
    )
    .await;

    // Undecodable raw bytes.
    assert_rejected(&client, &url, "0xdeadbeef").await;

    // After all rejections, the chain is still at genesis.
    assert_eq!(block_number(&client, &url).await, 0);

    node.shutdown().await;
}

#[tokio::test]
async fn reverting_transaction_mines_status_zero_and_rolls_back_state() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let dev0: PrivateKeySigner = DEV_KEY_0.parse().unwrap();

    // Deploy a contract whose runtime writes slot 0 = 1 and then reverts.
    let deploy_receipt = send_and_receipt(
        &client,
        &url,
        &sign_raw_tx(
            &dev0,
            0,
            TxKind::Create,
            hex_bytes(STORE_THEN_REVERT_DEPLOY_CODE).into(),
        ),
    )
    .await;
    assert_eq!(deploy_receipt["result"]["status"], "0x1", "deploy succeeds");
    let contract: Address = deploy_receipt["result"]["contractAddress"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // Call it: the call reverts, but the transaction still mines.
    let call_receipt = send_and_receipt(
        &client,
        &url,
        &sign_raw_tx(&dev0, 1, TxKind::Call(contract), Default::default()),
    )
    .await;
    assert_eq!(
        call_receipt["result"]["status"], "0x0",
        "a reverting call mines with status 0"
    );
    assert_eq!(call_receipt["result"]["blockNumber"], "0x2");

    // The SSTORE was rolled back: slot 0 is still zero.
    let slot = rpc_call(
        &client,
        &url,
        "eth_getStorageAt",
        json!([contract.to_string(), "0x0", "latest"]),
    )
    .await;
    assert_eq!(
        slot["result"].as_str().unwrap().parse::<U256>().unwrap(),
        U256::ZERO,
        "reverted storage write must not persist"
    );

    // But the reverted tx still consumed the sender's nonce (now 2).
    let count = rpc_call(
        &client,
        &url,
        "eth_getTransactionCount",
        json!([dev0.address().to_string(), "latest"]),
    )
    .await;
    assert_eq!(
        count["result"], "0x2",
        "a reverted tx still advances the nonce"
    );

    node.shutdown().await;
}

#[tokio::test]
async fn value_transfer_between_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let dev0: PrivateKeySigner = DEV_KEY_0.parse().unwrap();
    let recipient: Address = DEV_ADDR_1.parse().unwrap();

    let sender_before = balance(&client, &url, &dev0.address().to_string()).await;
    let recipient_before = balance(&client, &url, DEV_ADDR_1).await;
    assert_eq!(recipient_before, genesis_balance());

    // Transfer 1 ETH from dev0 to dev1.
    let receipt = send_and_receipt(
        &client,
        &url,
        &sign_legacy(
            &dev0,
            CHAIN_ID,
            0,
            1_000_000_000,
            1_000_000,
            TxKind::Call(recipient),
            U256::from(ONE_ETH),
            Default::default(),
        ),
    )
    .await;
    assert_eq!(receipt["result"]["status"], "0x1");

    // Recipient gained exactly 1 ETH.
    let recipient_after = balance(&client, &url, DEV_ADDR_1).await;
    assert_eq!(recipient_after, recipient_before + U256::from(ONE_ETH));

    // Sender lost 1 ETH plus gas.
    let sender_after = balance(&client, &url, &dev0.address().to_string()).await;
    assert!(
        sender_after < sender_before - U256::from(ONE_ETH),
        "sender pays value plus gas"
    );

    node.shutdown().await;
}

#[tokio::test]
async fn log_emitting_contract_populates_receipt_logs_and_bloom() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let dev0: PrivateKeySigner = DEV_KEY_0.parse().unwrap();

    // Deploy the log emitter.
    let deploy = send_and_receipt(
        &client,
        &url,
        &sign_raw_tx(
            &dev0,
            0,
            TxKind::Create,
            hex_bytes(LOG_EMITTER_DEPLOY_CODE).into(),
        ),
    )
    .await;
    let contract: Address = deploy["result"]["contractAddress"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // Call it: the runtime emits a LOG0 carrying the value 42.
    let receipt = send_and_receipt(
        &client,
        &url,
        &sign_raw_tx(&dev0, 1, TxKind::Call(contract), Default::default()),
    )
    .await;
    assert_eq!(receipt["result"]["status"], "0x1");

    let logs = receipt["result"]["logs"].as_array().expect("logs array");
    assert_eq!(logs.len(), 1, "one log emitted");
    assert_eq!(
        logs[0]["address"]
            .as_str()
            .unwrap()
            .parse::<Address>()
            .unwrap(),
        contract
    );
    assert!(
        logs[0]["topics"].as_array().unwrap().is_empty(),
        "LOG0 has no topics"
    );
    // Data is the 32-byte word 0x…2a (42).
    let data = logs[0]["data"].as_str().unwrap();
    assert_eq!(data.parse::<U256>().unwrap(), U256::from(42));

    // The receipt's logs bloom is non-zero now that a log was emitted.
    let bloom = receipt["result"]["logsBloom"].as_str().unwrap();
    assert!(
        bloom.trim_start_matches("0x").chars().any(|c| c != '0'),
        "logsBloom must reflect the emitted log"
    );

    node.shutdown().await;
}

#[tokio::test]
async fn concurrent_submissions_serialize_into_distinct_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let dev0: PrivateKeySigner = DEV_KEY_0.parse().unwrap();
    let sender = dev0.address();

    // Pre-sign 8 self-transfers with sequential nonces, then fire them all at
    // once. The single write lock must serialize them; whichever succeed must
    // land in distinct, contiguous blocks with no lost or duplicated numbers.
    const N: u64 = 8;
    let raws: Vec<String> = (0..N)
        .map(|nonce| sign_raw_tx(&dev0, nonce, TxKind::Call(sender), Default::default()))
        .collect();

    let mut handles = Vec::new();
    for raw in raws {
        let client = client.clone();
        let url = url.clone();
        handles.push(tokio::spawn(async move {
            rpc_call(&client, &url, "eth_sendRawTransaction", json!([raw])).await
        }));
    }

    let mut hashes = Vec::new();
    for handle in handles {
        let resp = handle.await.unwrap();
        if let Some(hash) = resp["result"].as_str() {
            hashes.push(hash.to_string());
        }
    }
    assert!(!hashes.is_empty(), "at least the nonce-0 tx must succeed");

    // Collect the block number each successful tx mined into.
    let mut blocks = Vec::new();
    for hash in &hashes {
        let receipt = rpc_call(&client, &url, "eth_getTransactionReceipt", json!([hash])).await;
        let hex = receipt["result"]["blockNumber"].as_str().unwrap();
        blocks.push(u64::from_str_radix(hex.trim_start_matches("0x"), 16).unwrap());
    }

    // Invariants that only hold if the write lock prevented races:
    let count = hashes.len() as u64;
    let unique: HashSet<u64> = blocks.iter().copied().collect();
    assert_eq!(
        unique.len(),
        hashes.len(),
        "no two txs share a block number"
    );
    blocks.sort_unstable();
    assert_eq!(
        blocks,
        (1..=count).collect::<Vec<_>>(),
        "mined blocks are contiguous 1..=count"
    );
    assert_eq!(
        block_number(&client, &url).await,
        count,
        "tip equals successes"
    );

    let nonce = rpc_call(
        &client,
        &url,
        "eth_getTransactionCount",
        json!([sender.to_string(), "latest"]),
    )
    .await;
    let nonce = u64::from_str_radix(
        nonce["result"].as_str().unwrap().trim_start_matches("0x"),
        16,
    )
    .unwrap();
    assert_eq!(nonce, count, "final nonce equals number of mined txs");

    node.shutdown().await;
}

#[tokio::test]
async fn rpc_edge_cases() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();

    // Missing params → invalid params.
    let missing = rpc_call(&client, &url, "eth_getBalance", json!([])).await;
    assert_eq!(missing["error"]["code"], -32602);

    // Malformed address → invalid params.
    let bad_addr = rpc_call(
        &client,
        &url,
        "eth_getBalance",
        json!(["not-an-address", "latest"]),
    )
    .await;
    assert_eq!(bad_addr["error"]["code"], -32602);

    // Unknown block number → null (not an error).
    let unknown_block = rpc_call(
        &client,
        &url,
        "eth_getBlockByNumber",
        json!(["0x999", false]),
    )
    .await;
    assert!(unknown_block["result"].is_null());

    // "earliest" resolves to the genesis block.
    let earliest = rpc_call(
        &client,
        &url,
        "eth_getBlockByNumber",
        json!(["earliest", false]),
    )
    .await;
    assert_eq!(earliest["result"]["number"], "0x0");

    // Unknown block hash → null.
    let unknown_hash = rpc_call(
        &client,
        &url,
        "eth_getBlockByHash",
        json!([
            "0x0000000000000000000000000000000000000000000000000000000000000001",
            false
        ]),
    )
    .await;
    assert!(unknown_hash["result"].is_null());

    node.shutdown().await;
}

/// The EIP-1559 fee mechanism is real: the block base fee adjusts with demand,
/// the priority tip is credited to the coinbase, and the base fee is burned.
#[tokio::test]
async fn base_fee_adjusts_and_priority_is_paid_while_base_is_burned() {
    /// Read a block's `baseFeePerGas` as a `u128`.
    async fn base_fee(client: &reqwest::Client, url: &str, tag: &str) -> u128 {
        let block = rpc_call(client, url, "eth_getBlockByNumber", json!([tag, false])).await;
        let hex = block["result"]["baseFeePerGas"]
            .as_str()
            .expect("block carries a baseFeePerGas");
        u128::from_str_radix(hex.trim_start_matches("0x"), 16).unwrap()
    }

    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::spawn(dir.path()).await;
    let client = reqwest::Client::new();
    let url = node.url();
    let dev0: PrivateKeySigner = DEV_KEY_0.parse().unwrap();
    let dev1: Address = DEV_ADDR_1.parse().unwrap();
    let coinbase = "0x0000000000000000000000000000000000000000";

    // Balances before any transaction.
    let dev0_before = balance(&client, &url, &dev0.address().to_string()).await;
    let dev1_before = balance(&client, &url, DEV_ADDR_1).await;
    assert_eq!(
        balance(&client, &url, coinbase).await,
        U256::ZERO,
        "coinbase starts empty"
    );

    // Genesis seeds the base fee at 1 gwei; every block derives its own from the
    // parent. These blocks are far under the gas target, so the base fee falls.
    let genesis_base_fee = base_fee(&client, &url, "0x0").await;
    assert_eq!(
        genesis_base_fee, 1_000_000_000,
        "genesis base fee is 1 gwei"
    );

    // A value transfer of 1 ETH, priced as a legacy tx at 1 gwei.
    let value = U256::from(ONE_ETH);
    let gas_price = 1_000_000_000u128;
    let receipt = send_and_receipt(
        &client,
        &url,
        &sign_legacy(
            &dev0,
            CHAIN_ID,
            0,
            gas_price,
            1_000_000,
            TxKind::Call(dev1),
            value,
            Default::default(),
        ),
    )
    .await;
    assert_eq!(receipt["result"]["status"], "0x1");
    // The receipt reports the effective price actually paid.
    let effective = receipt["result"]["effectiveGasPrice"].as_str().unwrap();
    assert_eq!(
        u128::from_str_radix(effective.trim_start_matches("0x"), 16).unwrap(),
        gas_price,
        "a legacy tx pays exactly its gas price"
    );

    // The base fee dropped from genesis to block 1, and keeps dropping while the
    // chain stays under target: mine one more block and compare.
    let block1_base_fee = base_fee(&client, &url, "0x1").await;
    assert!(
        block1_base_fee < genesis_base_fee,
        "an under-full block lowers the base fee ({block1_base_fee} !< {genesis_base_fee})"
    );
    send_and_receipt(
        &client,
        &url,
        &sign_legacy(
            &dev0,
            CHAIN_ID,
            1,
            gas_price,
            1_000_000,
            TxKind::Call(dev1),
            value,
            Default::default(),
        ),
    )
    .await;
    let block2_base_fee = base_fee(&client, &url, "0x2").await;
    assert!(
        block2_base_fee < block1_base_fee,
        "the base fee keeps falling while under target"
    );

    // Balances after two transfers of 1 ETH each.
    let dev0_after = balance(&client, &url, &dev0.address().to_string()).await;
    let dev1_after = balance(&client, &url, DEV_ADDR_1).await;
    let coinbase_after = balance(&client, &url, coinbase).await;

    // The recipient received exactly the transferred value (fees don't touch it).
    assert_eq!(
        dev1_after - dev1_before,
        U256::from(2u64) * value,
        "recipient receives the full transferred value"
    );

    // The sender paid the value plus gas; the gas it paid splits into a tip to
    // the coinbase and a burned base fee. So: coinbase got a real (non-zero) tip,
    // and the sender's gas cost strictly exceeds that tip — the difference burned.
    let sender_gas_cost = (dev0_before - dev0_after) - U256::from(2u64) * value;
    assert!(coinbase_after > U256::ZERO, "priority tip paid to coinbase");
    assert!(
        sender_gas_cost > coinbase_after,
        "sender's gas cost ({sender_gas_cost}) exceeds the coinbase tip \
         ({coinbase_after}) — the base fee was burned"
    );

    node.shutdown().await;
}
