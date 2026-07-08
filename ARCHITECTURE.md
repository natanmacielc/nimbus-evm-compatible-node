# Architecture

## System Overview

```
                         HTTP (JSON-RPC 2.0)
                              │
                              ▼
                      ┌───────────────┐
                      │   axum Router │
                      │  POST /       │
                      └───────┬───────┘
                              │ dispatch()
                          ┌───┴──────────────────────┐
                          │                          │
                   read methods              write methods
                  (eth_call, ...)      (eth_sendRawTransaction,
                                          evm_mine)
                          │                          │
                          ▼                          ▼
                  ┌──────────────┐          ┌──────────────────┐
                  │    EVM       │          │  Write Lock      │
                  │  (revm)      │          │  (tokio::Mutex)  │
                  └──────┬───────┘          └────────┬─────────┘
                         │                           │
                         ▼                           ▼
                  ┌──────────────────────────────────────────┐
                  │              Chain                       │
                  │  mine_transaction / seal_block           │
                  │  genesis, state roots, receipts         │
                  └──────────────────┬───────────────────────┘
                                     │
                                     ▼
                  ┌──────────────────────────────────────────┐
                  │              Storage (sled)              │
                  │  blocks, txs, receipts, accounts,        │
                  │  code, storage slots, latest pointer    │
                  └──────────────────────────────────────────┘
```

## Layer Responsibilities

- **RPC layer** (`src/rpc/`): HTTP server, JSON-RPC 2.0 dispatch, parameter parsing, response encoding. No business logic.
- **Chain layer** (`src/chain.rs`): Block production, state root computation, genesis initialization, EIP-1559 base fee calculation. Coordinates storage and EVM.
- **EVM layer** (`src/evm/`): revm integration — transaction execution, state overlay merging, eth_call simulation.
- **Storage layer** (`src/storage/`): sled-backed persistence — accounts, code, storage slots, blocks, transactions, receipts, atomic commits.

## Concurrency Model

- **Read path**: Uncontested — handlers read from `Arc<Storage>` directly. sled's lock-free reads provide high throughput.
- **Write path**: Serialized behind a single `tokio::sync::Mutex` write lock held by the RPC handler for the duration of mining.
- **Mempool**: `Arc<Mutex<Vec<Bytes>>>` — only accessed under the write lock during mining or evm_mine.

## Storage Schema

| Tree           | Key                          | Value                          |
|----------------|------------------------------|--------------------------------|
| `accounts`     | `Address`                    | `AccountRecord` (balance, nonce, code_hash) |
| `code`         | `B256` (code_hash)           | `Bytes`                        |
| `slots`        | `Address ++ U256`            | `U256`                         |
| `blocks`       | `u64` (number)               | `StoredBlock`                  |
| `block_hashes` | `B256` (hash)                | `u64` (number)                 |
| `txs`          | `B256` (tx_hash)             | `StoredTx`                     |
| `receipts`     | `B256` (tx_hash)             | `StoredReceipt`                |
| `latest`       | `"latest"`                   | `u64` (block number)           |

## Deviations from Full Nodes

- No historical state — only latest state is queryable
- No P2P networking — single node only
- No WebSocket transport, no subscriptions
- No uncle/ommer blocks
- Deterministic timestamp (`parent.timestamp + 1`)
- State root recomputed from scratch each block (O(all accounts))
- Empty coinbase address (`0x0...0`)
