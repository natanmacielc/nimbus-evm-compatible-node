//! Node binary entry point.
//!
//! Opens (or creates) the on-disk state, initializes genesis on first boot, and
//! serves the JSON-RPC API over HTTP. Configuration is via two optional
//! environment variables, keeping the binary dependency-free of any arg parser:
//!
//! - `NIMBUS_DATA_DIR` — storage directory (default `./data`)
//! - `NIMBUS_ADDR` — listen address (default `127.0.0.1:8545`)
//! - `NIMBUS_MINING` — `auto` (default; one block per transaction) or `manual`
//!   (transactions pool until an `evm_mine` call seals them into one block)

use std::sync::Arc;

use nimbus::chain::Chain;
use nimbus::rpc::{self, MiningMode};
use nimbus::storage::Storage;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Structured logging; verbosity is controlled by RUST_LOG (default: info).
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let data_dir = std::env::var("NIMBUS_DATA_DIR").unwrap_or_else(|_| "./data".to_string());
    let addr = std::env::var("NIMBUS_ADDR").unwrap_or_else(|_| "127.0.0.1:8545".to_string());
    let mining_mode = match std::env::var("NIMBUS_MINING").as_deref() {
        Ok("manual") => MiningMode::Manual,
        _ => MiningMode::Auto,
    };

    // Open storage and bring up the chain (genesis is created if this is fresh).
    let storage = Arc::new(Storage::open(&data_dir)?);
    let chain = Arc::new(Chain::open(storage)?);

    let listener = TcpListener::bind(&addr).await?;
    tracing::info!(%addr, %data_dir, ?mining_mode, "nimbus listening on http://{addr}");
    rpc::serve(chain, listener, mining_mode).await?;
    Ok(())
}
