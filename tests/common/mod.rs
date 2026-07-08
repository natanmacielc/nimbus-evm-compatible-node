//! Shared helpers for integration tests: signing transactions, the counter
//! contract fixture, and spawning a real node over HTTP with clean shutdown.
//!
//! Kept in `tests/common` so both the RPC round-trip test and the full
//! integration/restart test build on the same, single definition.

#![allow(dead_code)] // Not every helper is used by every test binary.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use alloy_consensus::{SignableTransaction, TxLegacy};
use alloy_eips::eip2718::Encodable2718;
use alloy_primitives::{Bytes, TxKind, U256};
use alloy_signer::SignerSync;
use alloy_signer_local::PrivateKeySigner;
use nimbus::chain::{CHAIN_ID, Chain};
use nimbus::rpc::{self, MiningMode};
use nimbus::storage::Storage;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Private key of dev account 0 (`0xf39F…2266`). Public by design.
pub const DEV_KEY_0: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

/// Address of dev account 1 (`0x7099…79C8`), pre-funded at genesis — a handy
/// recipient for value-transfer tests.
pub const DEV_ADDR_1: &str = "0x70997970c51812dc3a010c7d01b50e0d17dc79c8";

/// A private key that is **not** a genesis dev account, so the address it
/// controls starts with a zero balance — used to test rejection of transactions
/// from accounts that can't cover gas.
pub const NON_DEV_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";

/// Counter contract: increments storage slot 0 on each call and returns the new
/// value. See `src/chain.rs` tests for the opcode-by-opcode breakdown.
pub const COUNTER_DEPLOY_CODE: &str =
    "6012600c60003960126000f36000546001018060005560005260206000f3";

/// A contract whose runtime always reverts with no data (`PUSH1 0 PUSH1 0
/// REVERT`), prefixed with the standard constructor that returns it. Used to
/// exercise `eth_call` revert handling.
pub const REVERT_DEPLOY_CODE: &str = "6005600c60003960056000f360006000fd";

/// A contract whose runtime writes `1` to storage slot 0 and *then* reverts
/// (`PUSH1 1 PUSH1 0 SSTORE PUSH1 0 PUSH1 0 REVERT`). Used to prove that a mined
/// transaction which reverts rolls back its storage writes while still consuming
/// the sender's nonce.
pub const STORE_THEN_REVERT_DEPLOY_CODE: &str = "600a600c600039600a6000f3600160005560006000fd";

/// A contract whose runtime emits a single `LOG0` carrying the 32-byte value
/// `42`, then stops. Used to exercise the receipt log + bloom encoding path.
pub const LOG_EMITTER_DEPLOY_CODE: &str = "600b600c600039600b6000f3602a60005260206000a000";

/// A running node under test: its address and the handle needed to stop it.
///
/// Dropping/`shutdown`-ing releases the sled database lock, which is what makes
/// the restart-persistence test able to reopen the same data directory.
pub struct TestNode {
    pub addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl TestNode {
    /// Boot a node against `data_dir` on an ephemeral port (automine) and return
    /// once it is listening.
    pub async fn spawn(data_dir: &Path) -> Self {
        Self::spawn_with_mode(data_dir, MiningMode::Auto).await
    }

    /// Boot a node with an explicit mining mode (e.g. [`MiningMode::Manual`] to
    /// exercise mempool batching and `evm_mine`).
    pub async fn spawn_with_mode(data_dir: &Path, mining_mode: MiningMode) -> Self {
        let storage = Arc::new(Storage::open(data_dir).expect("open storage"));
        let chain = Arc::new(Chain::open(storage).expect("open chain"));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let app = rpc::router(rpc::AppState::with_mode(chain, mining_mode));

        let (tx, rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .expect("serve");
        });

        Self {
            addr,
            shutdown: Some(tx),
            handle: Some(handle),
        }
    }

    /// The base URL clients should POST to.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Stop the server and wait for it to fully release its resources (notably
    /// the sled lock), so the same data directory can be reopened afterwards.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

/// Send a JSON-RPC request and return the parsed response envelope.
pub async fn rpc_call(client: &reqwest::Client, url: &str, method: &str, params: Value) -> Value {
    client
        .post(url)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        }))
        .send()
        .await
        .expect("send request")
        .json::<Value>()
        .await
        .expect("parse response")
}

/// Sign a legacy transaction with full control over its fields, returning the
/// raw EIP-2718 bytes as a `0x` string.
///
/// The general form behind [`sign_raw_tx`]; tests use it directly when they need
/// a non-default `chain_id` (replay-protection tests) or `value` (transfers).
#[allow(clippy::too_many_arguments)]
pub fn sign_legacy(
    signer: &PrivateKeySigner,
    chain_id: u64,
    nonce: u64,
    gas_price: u128,
    gas_limit: u64,
    to: TxKind,
    value: U256,
    input: Bytes,
) -> String {
    let tx = TxLegacy {
        chain_id: Some(chain_id),
        nonce,
        gas_price,
        gas_limit,
        to,
        value,
        input,
    };
    let signature = signer.sign_hash_sync(&tx.signature_hash()).expect("sign");
    let raw = tx.into_signed(signature).encoded_2718();
    format!("0x{}", hex_encode(&raw))
}

/// Sign a standard value-less legacy transaction on the node's chain — the
/// common case for most tests.
pub fn sign_raw_tx(signer: &PrivateKeySigner, nonce: u64, to: TxKind, input: Bytes) -> String {
    sign_legacy(
        signer,
        CHAIN_ID,
        nonce,
        1_000_000_000,
        1_000_000,
        to,
        U256::ZERO,
        input,
    )
}

/// Decode a hex string (no `0x`) into bytes — for test fixtures.
pub fn hex_bytes(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

/// Encode bytes as a lowercase hex string (no `0x`).
pub fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}
