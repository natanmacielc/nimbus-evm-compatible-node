# nimbus — an EVM-compatible node

A minimal, single-node Ethereum-compatible blockchain node written in Rust. It
executes real EVM bytecode via [`revm`](https://github.com/bluealloy/revm),
persists all chain state to disk with [`sled`](https://github.com/spacejam/sled)
so it survives restarts, and exposes a spec-compliant HTTP JSON-RPC API.

Built as a technical assessment. The emphasis is on **correctness and clean
scope** over feature count: the core requirements (JSON-RPC, EVM execution,
durable storage, an automated end-to-end test) are implemented properly, and the
bonus items (node distribution, parallel execution) are deliberately left out —
see [Out of scope](#out-of-scope).

---

## Status

The build is executed in phases; each phase ends green (compiles, tests pass,
`cargo fmt` + `cargo clippy -D warnings` clean) and is committed separately.

| Phase | Scope | State |
|------:|-------|-------|
| 0 | Project rules (`CLAUDE.md`), git init | ✅ Done |
| 1 | Cargo scaffold + sled-backed storage layer | ✅ Done |
| 2 | revm-backed EVM execution + block mining (automine) | ✅ Done |
| 3 | HTTP JSON-RPC 2.0 server (6 `eth_*` methods) | ✅ Done |
| 4 | Full integration test + restart-persistence test | ✅ Done |
| 5 | Documentation polish + final quality pass | ✅ Done |

All five phases are complete. The node builds clean, passes `cargo fmt --check`
and `cargo clippy --all-targets -- -D warnings`, and all 25 tests pass.

Current test results are recorded in [`TEST_RESULTS.md`](./TEST_RESULTS.md).

---

## Requirements

- Rust (edition 2024; developed with cargo 1.96). Install via
  [rustup](https://rustup.rs).
- No external services. `sled` is embedded; there is no database to run.

## Setup & run

```bash
# Build
cargo build

# Run the node (creates ./data on first boot and initializes genesis)
cargo run
# → nimbus listening on http://127.0.0.1:8545 (data dir: ./data)
```

Configuration is via two optional environment variables:

| Variable | Default | Purpose |
|----------|---------|---------|
| `NIMBUS_DATA_DIR` | `./data` | Storage directory (delete it to reset the chain) |
| `NIMBUS_ADDR` | `127.0.0.1:8545` | HTTP listen address |
| `NIMBUS_MINING` | `auto` | `auto` (one block per transaction) or `manual` (pool transactions until an `evm_mine` call seals them into one block) |

On first boot the node writes a genesis block and pre-funds three well-known
development accounts (the canonical anvil/hardhat keys — public by design, for
local use only) with 10,000 ETH each:

| Account | Address |
|--------:|---------|
| 0 | `0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266` |
| 1 | `0x70997970C51812dc3A010C7d01b50e0d17dc79C8` |
| 2 | `0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC` |

Chain id is **1337**.

### Try it with curl

```bash
# Balance of dev account 0 (returns 0x21e19e0c9bab2400000 = 10,000 ETH)
curl -s -X POST http://127.0.0.1:8545 -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"eth_getBalance",
       "params":["0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266","latest"]}'

# Genesis block
curl -s -X POST http://127.0.0.1:8545 -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":2,"method":"eth_getBlockByNumber","params":["0x0",false]}'
```

Logging verbosity is controlled by `RUST_LOG` (default `info`); the node logs
startup and each RPC method it serves via `tracing`.

### Run with Docker

A multi-stage `Dockerfile` is included. It listens on `0.0.0.0:8545` and stores
chain data on a `/data` volume so it survives container restarts:

```bash
docker build -t nimbus .
docker run --rm -p 8545:8545 -v nimbus-data:/data nimbus
```

> Note: the Docker build was authored but could not be executed in the
> development sandbox (no Docker daemon available there); the binary itself is
> verified natively via `cargo run` and the test suite.

## Test

```bash
cargo test                 # all unit + integration tests
cargo test --test rpc      # just the JSON-RPC integration test
cargo fmt --check          # formatting gate
cargo clippy --all-targets -- -D warnings   # lint gate
```

The integration tests spin up a real node on an ephemeral port and drive it over
HTTP, so they exercise the full stack (RPC → EVM → storage), not just isolated
units.

---

## Architecture

Four layers, each with a single responsibility, stacked bottom-up:

```
            ┌───────────────────────────────────────────────┐
  HTTP  ───►│  rpc/      axum server, JSON-RPC 2.0 envelope, │
            │            6 eth_* handlers, spec JSON encoding │
            └───────────────────────┬───────────────────────┘
                                    │
            ┌───────────────────────▼───────────────────────┐
            │  chain.rs  genesis, base fee, block sealing    │
            │            (1 or many txs), roots + assembly    │
            └───────────────────────┬───────────────────────┘
                                    │
            ┌───────────────────────▼───────────────────────┐
            │  evm/      revm Database adapter over storage;  │
            │            tx decode → execute → apply diff     │
            └───────────────────────┬───────────────────────┘
                                    │
            ┌───────────────────────▼───────────────────────┐
  disk  ◄──►│  storage/  sled trees: accounts, code, slots,  │
            │            blocks, txs, receipts, chain meta    │
            └───────────────────────────────────────────────┘
```

### Modules

- **`storage/`** — the only layer that touches disk. Wraps one `sled` database
  with a tree per record kind (accounts, contract code by hash, storage slots,
  blocks by number, a block-hash→number index, transactions, receipts, and
  metadata). Keys are fixed-width big-endian bytes so tree order matches numeric
  order; structured values are JSON, code/slot values are raw bytes. Exposes
  typed get/put/delete plus an explicit `flush()` used at commit points.
  Because all state lives here, "state survives restarts" is a property of this
  module alone.
- **`evm/`** — the execution core. `db.rs` presents storage to revm through its
  `Database` trait (read-only). `executor.rs` decodes an EIP-2718 transaction,
  recovers the sender, runs it through revm, and returns the resulting state diff
  *without writing anything* — the chain layer commits it. `overlay.rs` stacks an
  in-memory overlay on those same reads so a block of several transactions can
  execute in order, each seeing the previous ones, before the merged diff is
  committed. It also provides a commit-free `call()` for `eth_call`.
- **`chain.rs`** — ties the layers together. Initializes genesis on first boot
  (idempotent, so reopening preserves state), derives each block's EIP-1559 base
  fee, and seals blocks: it executes one transaction (automine) or a pooled batch
  (manual mode) into a single block, computes the real roots, and commits the
  state diff, block, transactions, and receipts atomically in one `sled`
  transaction.
- **`rpc/`** — the HTTP surface. A single `POST /` endpoint parses JSON-RPC 2.0
  requests (single or batch), dispatches by method name, and returns spec-shaped
  results or errors (`error.rs`), with block/receipt/tx JSON built in `encode.rs`.
  The mutating paths (automine and `evm_mine`) are serialized behind a write lock.
- **`error.rs`** — `thiserror` error types split by layer (`StorageError`,
  `ExecutionError`, `NodeError`).

### Data flow: sending a transaction

`eth_sendRawTransaction` → decode + recover signer → build a revm `TxEnv` →
execute against a `StateDb` view of current storage → collect the state diff →
assemble a block/tx/receipt (with real roots) → commit the diff, block, tx, and
receipt atomically in one `sled` transaction → return the tx hash. A later
`eth_getTransactionReceipt` reads the stored receipt straight back.

### Project layout

```
src/
  main.rs            entry point: open storage, init chain, serve HTTP
  lib.rs             module wiring
  error.rs           StorageError / ExecutionError / NodeError
  chain.rs           genesis, base fee, block sealing (1..N txs), roots
  storage/
    mod.rs           sled trees + typed get/put/delete + atomic commit_block
    types.rs         AccountRecord, StateDiff, StoredBlock/Tx/Receipt
  evm/
    db.rs            revm Database adapter over storage (shared reads)
    overlay.rs       in-memory overlay for multi-tx blocks → StateDiff
    executor.rs      tx decode → execute (single + block); eth_call path
  rpc/
    mod.rs           axum server, JSON-RPC envelope, dispatch, mining mode
    methods.rs       the eth_* + evm_mine handlers + param parsing
    encode.rs        spec-shaped JSON for blocks/txs/receipts/logs
    error.rs         JSON-RPC error codes + mappings
tests/
  common/mod.rs      shared harness: sign txs, spawn node, rpc_call
  rpc.rs             JSON-RPC round-trip, revert handling, roots, read methods
  integration.rs     full lifecycle + restart persistence
  behavior.rs        failure paths, value transfer, logs, fees, concurrency
  mempool.rs         manual mining: multi-tx blocks via mempool + evm_mine
Dockerfile           multi-stage build → slim runtime image
```

---

## Implemented JSON-RPC methods

All six required methods, following the Ethereum JSON-RPC specification:

| Method | Notes |
|--------|-------|
| `eth_sendRawTransaction` | Decodes, executes, automines one block, returns the tx hash. A revert still mines and yields a status-0 receipt; only pre-execution rejection is an error. |
| `eth_getBlockByNumber` | Accepts `latest`/`earliest`/`pending`/`safe`/`finalized` and hex heights; honors the `fullTransactions` flag; returns `null` if absent. |
| `eth_getBlockByHash` | Lookup by block hash; honors `fullTransactions`; `null` if absent. |
| `eth_getTransactionReceipt` | Full spec receipt (status, gas, logs, bloom, contract address); `null` if unknown. |
| `eth_getBalance` | Balance at latest state, as a hex quantity. |
| `eth_call` | Builds a message from a `TransactionRequest`, executes without committing, returns output bytes. A revert is surfaced as a `-32000` "execution reverted" error carrying the revert data (not a success), matching geth. |

Beyond the six required methods, a handful of common read methods that standard
clients (wallets, `ethers`/`web3`) expect on connect are also implemented:
`eth_chainId`, `net_version`, `eth_blockNumber`, `eth_getTransactionByHash`,
`eth_getTransactionCount`, `eth_getCode`, and `eth_getStorageAt`. `evm_mine`
(anvil convention) seals the pooled transactions into a block in manual mining
mode.

Standard JSON-RPC error codes are returned: `-32700` parse error, `-32600`
invalid request, `-32601` method not found, `-32602` invalid params, `-32603`
internal error, and `-32000` for execution errors.

Batch requests are supported: a top-level JSON array of request objects is
dispatched element by element and answered with an array of responses, per the
JSON-RPC 2.0 spec.

---

## Design decisions

Choices made where the brief left room, kept as simple as correctness allows:

- **Single crate, four modules** — right-sized for a one-night assessment; no
  workspace ceremony.
- **Two mining modes** — `auto` (default) seals each submitted transaction into
  its own block immediately, like anvil/hardhat; `manual` pools submissions in a
  mempool and seals them together into one **multi-transaction block** on an
  explicit `evm_mine` call. Within a multi-tx block, transactions execute in
  order against a shared in-memory overlay (`evm/overlay.rs`), so a later
  transaction sees the effects of earlier ones, and the whole block — state diff,
  block, all its transactions and receipts — still commits in one atomic `sled`
  transaction. Multi-tx blocks are the substrate the parallel-execution bonus
  builds on.
- **EIP-1559 fees** — each block carries a real base fee, seeded at 1 gwei in
  genesis and adjusted per block from how full its parent was relative to the gas
  target (the standard 1559 rule, via alloy's `calc_next_block_base_fee`).
  Transactions pass their max-fee and max-priority-fee to revm, which computes the
  effective price, **burns the base fee**, and **credits the priority tip to the
  coinbase**; legacy transactions map onto this as flat-priced. `eth_call`
  disables the base-fee check so a caller need not price gas. Access lists are the
  one fee-adjacent input still ignored.
- **Cancun hardfork** — pinned explicitly rather than tracking revm's newest
  default fork, for stable and predictable execution semantics.
- **Single-writer concurrency** — the mutating path (execute + mine) is
  serialized behind one async lock; reads hit shared storage directly. This is
  the boundary that a parallel-execution bonus would replace.
- **Atomic block commit** — the state diff, block, transaction, receipt, and
  advanced tip pointer are written in a single `sled` transaction, then flushed.
  Execution produces a diff but writes nothing; persistence is the storage
  layer's job. A crash mid-mine therefore leaves either the whole block or none
  of it — never state applied without the block that produced it.
- **Real block-header roots** — the transactions, receipts, *and* state roots are
  all computed the way Ethereum computes them (Merkle-Patricia tries; the state
  root is a secure trie over every account, each with its own storage-trie root).
  The state root is recomputed from disk + the block's diff each block — O(state)
  per block, which is fine at dev-chain scale; a production node keeps an
  incremental in-memory trie instead. This makes the header a faithful commitment
  to the post-state and gives a single value that two nodes can compare to prove
  they agree (the seam the distribution bonus builds on).
- **Latest-state queries only** — the *current* state root is real, but there are
  no historical state tries, so `eth_getBalance`/`eth_call`/`eth_getStorageAt`
  answer against latest; a historical block tag is accepted syntactically and
  treated as latest. (Block lookups by any height work.)
- **Deterministic timestamps** — each block's timestamp is its parent's plus
  one, keeping mining reproducible and independent of the wall clock.

---

## Out of scope

Deliberately not implemented, to protect quality on the core requirements under
a deadline:

- **Node distribution** (bonus) — connecting multiple nodes into a network and
  replicating blocks/state. Not started.
- **Parallel execution** (bonus) — concurrent transaction execution with
  read/write-conflict handling and a throughput benchmark. Not started; the
  single-writer lock in `rpc/` is exactly the seam this would replace.

These are the two bonus items from the brief. Everything in the core
requirements (the six RPC methods, real EVM execution with persisted bytecode
and storage slots, durable state across restarts, and the mandatory automated
test) is in scope.

---

## Known gaps & next steps

What works today: all six required RPC methods plus seven common read methods,
real EVM execution with contract deployment and interaction, persisted
bytecode/storage/balances/nonces, block mining, and durable state across
restarts — all verified end-to-end over HTTP (see
[`TEST_RESULTS.md`](./TEST_RESULTS.md)).

Given more time, in rough priority order, I would:

1. **Historical state.** The current-state root is already real; persist the
   trie nodes (content-addressed) so `eth_getBalance`/`eth_call`/`eth_getStorageAt`
   can answer against a past block's root, not just latest.
2. **The bonus items** — parallel execution and node distribution — starting from
   the multi-transaction block builder (`chain::seal_block` over the execute →
   overlay → diff → atomic-commit pipeline) as the batch to parallelize, and from
   that same pure diff as the unit to replicate to peers.

Already addressed: transactions now flow through a **mempool** and can be sealed
into **multi-transaction blocks** (`manual` mining mode + `evm_mine`), executing
in order against a shared overlay and committing atomically; the header's
**state, transactions, and receipts roots** are all computed for real (the state
root is a secure account trie, each account carrying its own storage-trie root);
blocks carry a **real EIP-1559 base fee** (adjusted per block, priority tip paid
to the coinbase, base fee burned); the per-block writes (state diff + block + txs
+ receipts + tip) commit in a **single atomic `sled` transaction**;
full-transaction objects now carry **`v`/`r`/`s`/`yParity`**; the JSON-RPC server
handles **batch** request arrays; `eth_call` returns a proper "execution reverted" error
instead of a silent empty success; the common wallet-connect read methods
(`eth_chainId`, `eth_blockNumber`, `eth_getTransactionByHash`,
`eth_getTransactionCount`, `eth_getCode`, `eth_getStorageAt`, `net_version`) are
implemented; and request/startup logging plus a `Dockerfile` were added.
