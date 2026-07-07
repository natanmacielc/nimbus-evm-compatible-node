//! Node binary entry point.
//!
//! Opens (or creates) the on-disk state, initializes genesis on first boot, and
//! serves the JSON-RPC API over HTTP. Configuration is via two optional
//! environment variables, keeping the binary dependency-free of any arg parser:
//!
//! - `NIMBUS_DATA_DIR` — storage directory (default `./data`)
//! - `NIMBUS_ADDR` — listen address (default `127.0.0.1:8545`)

use std::sync::Arc;

use nimbus::chain::Chain;
use nimbus::rpc;
use nimbus::storage::Storage;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = std::env::var("NIMBUS_DATA_DIR").unwrap_or_else(|_| "./data".to_string());
    let addr = std::env::var("NIMBUS_ADDR").unwrap_or_else(|_| "127.0.0.1:8545".to_string());

    // Open storage and bring up the chain (genesis is created if this is fresh).
    let storage = Arc::new(Storage::open(&data_dir)?);
    let chain = Arc::new(Chain::open(storage)?);

    let listener = TcpListener::bind(&addr).await?;
    println!("nimbus listening on http://{addr} (data dir: {data_dir})");
    rpc::serve(chain, listener).await?;
    Ok(())
}
