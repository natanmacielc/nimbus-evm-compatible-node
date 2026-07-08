#![allow(dead_code)]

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

pub const DEV_KEY_0: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

pub const DEV_ADDR_1: &str = "0x70997970c51812dc3a010c7d01b50e0d17dc79c8";

pub const NON_DEV_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";

pub const COUNTER_DEPLOY_CODE: &str =
    "6012600c60003960126000f36000546001018060005560005260206000f3";

pub const REVERT_DEPLOY_CODE: &str = "6005600c60003960056000f360006000fd";

pub const STORE_THEN_REVERT_DEPLOY_CODE: &str = "600a600c600039600a6000f3600160005560006000fd";

pub const LOG_EMITTER_DEPLOY_CODE: &str = "600b600c600039600b6000f3602a60005260206000a000";
pub struct TestNode {
    pub addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl TestNode {
    pub async fn spawn(data_dir: &Path) -> Self {
        Self::spawn_with_mode(data_dir, MiningMode::Auto).await
    }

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

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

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

pub fn hex_bytes(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

pub fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}
