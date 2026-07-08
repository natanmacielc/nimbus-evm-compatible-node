# nimbus — EVM-compatible node

A single-node Ethereum-compatible blockchain in Rust. Executes real EVM bytecode
via [revm], persists state to disk via [sled], and exposes an HTTP JSON-RPC 2.0
API. Built as a technical assessment; production testing on dedicated infrastructure
is recommended before any mainnet-like use.

## Requirements

- **Rust** edition 2024 (tested with `cargo 1.96+`). Install via [rustup].
- No external services — sled is embedded, no database to run.

## Quick start

```bash
# Build and run
cargo run --release
# → nimbus listening on http://127.0.0.1:8545
```

The node creates `./data` on first boot, writes a genesis block (block 0), and
pre-funds three canonical development accounts with 10,000 ETH each. Private keys
are public — never use on a real network.

| Account | Address |
|---------|---------|
| 0 | `0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266` |
| 1 | `0x70997970C51812dc3A010C7d01b50e0d17dc79C8` |
| 2 | `0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC` |

Chain ID: **1337**.

## Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `NIMBUS_DATA_DIR` | `./data` | Storage directory (delete to reset chain) |
| `NIMBUS_ADDR` | `127.0.0.1:8545` | HTTP listen address |
| `NIMBUS_MINING` | `auto` | `auto` (one block per tx) or `manual` (pool via `evm_mine`) |

Logging verbosity via `RUST_LOG` (default `info`), e.g. `RUST_LOG=debug cargo run`.

## Example requests

```bash
# Balance of dev account 0
curl -s -X POST http://127.0.0.1:8545 \
  -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"eth_getBalance",
       "params":["0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266","latest"]}'
# → {"jsonrpc":"2.0","id":1,"result":"0x21e19e0c9bab2400000"}

# Genesis block
curl -s -X POST http://127.0.0.1:8545 \
  -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":2,"method":"eth_getBlockByNumber","params":["0x0",false]}'

# Chain ID
curl -s -X POST http://127.0.0.1:8545 \
  -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":3,"method":"eth_chainId","params":[]}'
# → {"jsonrpc":"2.0","id":3,"result":"0x539"}
```

## Docker

```bash
docker build -t nimbus .
docker run --rm -p 8545:8545 -v nimbus-data:/data nimbus
```

## Testing

```bash
cargo test                    # all tests
cargo test --test rpc         # JSON-RPC integration tests
cargo test --test integration # lifecycle + restart persistence
cargo test --test behavior    # failure paths and edge cases
cargo test --test mempool     # multi-transaction block tests
cargo fmt --check             # formatting gate
cargo clippy --all-targets -- -D warnings  # lint gate
```

Tests use ephemeral ports and `tempfile` directories — no cleanup needed.

## Implemented methods

Six required methods:

| Method | Notes |
|--------|-------|
| `eth_sendRawTransaction` | Automines each tx in its own block (auto mode) or pools (manual mode). Revert mines with status-0, only pre-execution rejection is an error. |
| `eth_getBlockByNumber` | Accepts `latest`/`earliest`/`pending`/`safe`/`finalized`/hex |
| `eth_getBlockByHash` | Returns `null` for unknown hashes |
| `eth_getTransactionReceipt` | Full spec receipt with logs and bloom |
| `eth_getBalance` | Latest-state balance |
| `eth_call` | Execute without committing; revert surfaces as `-32000` with revert data |

Additional: `eth_chainId`, `net_version`, `eth_blockNumber`, `eth_getTransactionByHash`,
`eth_getTransactionCount`, `eth_getCode`, `eth_getStorageAt`, `evm_mine`.

Batch requests (JSON array) are supported per JSON-RPC 2.0 spec.

## Documentation

| File | Contents |
|------|----------|
| `ARCHITECTURE.md` | System design, data flow, concurrency model |
| `SECURITY.md` | Security considerations and audit notes |
| `TECHNICAL_ASSESSMENT.md` | Original assessment specification |

## Project structure

```
src/
  main.rs            entry point
  lib.rs             module wiring
  error.rs           StorageError / ExecutionError / NodeError
  chain.rs           genesis, base fee, block sealing
  storage/           sled-backed persistence layer
  evm/               revm execution + state overlay
  rpc/               axum HTTP server, JSON-RPC dispatch
tests/
  common/            shared test harness
  rpc.rs             API round-trip tests
  integration.rs     lifecycle + restart persistence
  behavior.rs        failure paths, fees, concurrency
  mempool.rs         multi-transaction block tests
```

## Out of scope

- **Node distribution** (bonus): P2P networking, block propagation, state sync
- **Parallel execution** (bonus): concurrent transaction execution with conflict detection
- Historical state queries (archive node): `eth_getBalance` at past blocks
- Event filters: `eth_getLogs`, `eth_newFilter`
- WebSocket: `eth_subscribe`

[revm]: https://github.com/bluealloy/revm
[sled]: https://github.com/spacejam/sled
[rustup]: https://rustup.rs
