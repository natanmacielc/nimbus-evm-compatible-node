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
use nimbus::rpc;
use nimbus::storage::Storage;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Private key of dev account 0 (`0xf39F…2266`). Public by design.
pub const DEV_KEY_0: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

/// Counter contract: increments storage slot 0 on each call and returns the new
/// value. See `src/chain.rs` tests for the opcode-by-opcode breakdown.
pub const COUNTER_DEPLOY_CODE: &str =
    "6012600c60003960126000f36000546001018060005560005260206000f3";

/// A contract whose runtime always reverts with no data (`PUSH1 0 PUSH1 0
/// REVERT`), prefixed with the standard constructor that returns it. Used to
/// exercise `eth_call` revert handling.
pub const REVERT_DEPLOY_CODE: &str = "6005600c60003960056000f360006000fd";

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
    /// Boot a node against `data_dir` on an ephemeral port and return once it is
    /// listening.
    pub async fn spawn(data_dir: &Path) -> Self {
        let storage = Arc::new(Storage::open(data_dir).expect("open storage"));
        let chain = Arc::new(Chain::open(storage).expect("open chain"));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let app = rpc::router(rpc::AppState::new(chain));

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

/// Sign a legacy transaction and return its raw EIP-2718 bytes as a `0x` string.
pub fn sign_raw_tx(signer: &PrivateKeySigner, nonce: u64, to: TxKind, input: Bytes) -> String {
    let tx = TxLegacy {
        chain_id: Some(CHAIN_ID),
        nonce,
        gas_price: 1_000_000_000,
        gas_limit: 1_000_000,
        to,
        value: U256::ZERO,
        input,
    };
    let signature = signer.sign_hash_sync(&tx.signature_hash()).expect("sign");
    let raw = tx.into_signed(signature).encoded_2718();
    format!("0x{}", hex_encode(&raw))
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
