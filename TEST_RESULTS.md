# Test Results

Recorded **2026-07-07**, toolchain `cargo 1.96.1`, platform macOS (darwin).
Final gate — all five phases (0–5) complete.

Summary of the full quality gate across all phases:

| Gate | Command | Result |
|------|---------|--------|
| Build | `cargo build` | ✅ compiles |
| Unit + integration tests | `cargo test` | ✅ **18 passed, 0 failed** |
| Formatting | `cargo fmt --check` | ✅ no diffs |
| Lint | `cargo clippy --all-targets -- -D warnings` | ✅ no issues |
| Manual smoke | node binary + `curl` | ✅ responses correct (incl. new methods + tracing logs) |

> The count grew 10 → 12 → 18 across two post-assessment passes: a spec-review
> polish (fixed `eth_call` revert handling, added read methods) and a
> reliability pass adding failure-path and real-scenario coverage. Both are
> documented at the bottom of this file.

All tests are deterministic (fixed genesis timestamp, parent-relative block
timestamps, no wall-clock or randomness) and pass reliably on repeated runs —
the Phase 4 integration suite was run 3× back-to-back with identical results.

---

## `cargo test` — full output

```
     Running unittests src/lib.rs
running 7 tests
test storage::tests::account_round_trip ... ok
test chain::tests::genesis_funds_dev_accounts_and_seals_block_zero ... ok
test storage::tests::code_round_trip ... ok
test storage::tests::slot_round_trip_and_prefix_delete ... ok
test storage::tests::block_by_number_hash_and_latest_pointer ... ok
test storage::tests::data_survives_reopen ... ok
test chain::tests::deploy_then_increment_updates_receipt_and_state ... ok
test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.11s

     Running tests/integration.rs
running 2 tests
test full_lifecycle_deploy_interact_mine_verify ... ok
test state_persists_across_restart ... ok
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s

     Running tests/rpc.rs
running 3 tests
test send_raw_transaction_then_fetch_receipt_and_block ... ok
test eth_call_on_reverting_contract_returns_error ... ok
test additional_read_methods ... ok
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.11s
```

Total: **12 tests passed, 0 failed.**

---

## Coverage by phase

### Phase 1 — storage layer (5 tests)

| Test | What it proves |
|------|----------------|
| `storage::tests::account_round_trip` | Accounts write, read back identically, and delete. |
| `storage::tests::slot_round_trip_and_prefix_delete` | Storage slots round-trip; per-contract prefix delete clears only the target contract's slots, leaving a neighbor's intact. |
| `storage::tests::code_round_trip` | Contract bytecode is stored and retrieved by keccak hash. |
| `storage::tests::block_by_number_hash_and_latest_pointer` | Blocks are findable by number and by hash; the latest-block pointer advances correctly. |
| `storage::tests::data_survives_reopen` | Accounts, slots, code, and blocks survive closing and reopening the sled DB — the core **restart-persistence** guarantee at the storage level. |

### Phase 2 — EVM execution + mining (2 tests)

| Test | What it proves |
|------|----------------|
| `chain::tests::genesis_funds_dev_accounts_and_seals_block_zero` | Genesis seals block 0 and pre-funds all three dev accounts with 10,000 ETH at nonce 0. |
| `chain::tests::deploy_then_increment_updates_receipt_and_state` | Deploys a hand-assembled counter contract, then calls it twice: asserts deploy receipt success + contract address, 18-byte deployed runtime code, storage slot 0 incrementing 0 → 1 → 2 across separate mined blocks, and the sender's nonce advancing to 2 with balance reduced by gas. Exercises the full decode → revm → apply-state → receipt path. |

### Phase 3 — JSON-RPC server (1 integration test)

| Test | What it proves |
|------|----------------|
| `send_raw_transaction_then_fetch_receipt_and_block` | Boots a real node over HTTP on an ephemeral port and round-trips the API: `eth_getBalance` (funded genesis account), `eth_sendRawTransaction` (deploy the counter), `eth_getTransactionReceipt` (status `0x1`, block `0x1`, `contractAddress` present, `from` correct, `logsBloom` present), and `eth_getBlockByNumber` with `full=true` (block `0x1` carries one full tx object). Also checks error paths: unknown method → `-32601`, and an unknown receipt hash → JSON `null`. |

### Phase 4 — full integration + restart persistence (2 integration tests)

Both drive a real node over HTTP end to end.

| Test | What it proves |
|------|----------------|
| `full_lifecycle_deploy_interact_mine_verify` | The mandatory loop: deploy the counter via `eth_sendRawTransaction` (block 1), interact with it via a second signed tx (block 2), confirm the chain tip advanced to `0x2` with one transaction, verify the updated state through `eth_call` (committed counter is 1, so the call re-runs increment and returns `2`), and confirm `eth_getBalance` decreased because gas was charged. |
| `state_persists_across_restart` | Deploys + increments twice (blocks 1–3, committed counter 2), records balance and block-2 hash, then **shuts the node down and reopens the same data directory in a fresh process**. Asserts every category of state persisted through the RPC surface: chain tip still `0x3`, block lookup by hash still resolves, the deploy receipt and its `contractAddress` survived, contract code + storage slot persisted (`eth_call` returns `3`), and the balance matches exactly. Then mines one more increment — proving the persisted **nonce** (3) is honored, the chain continues to block `0x4`, and the counter advances to `4`. |

---

## Manual smoke test (Phase 3)

Booted the release-mode-equivalent debug binary against a temporary data dir on
`127.0.0.1:18545` and issued live `curl` requests:

```
$ curl ... eth_getBalance ["0xf39F…2266","latest"]
{"jsonrpc":"2.0","id":1,"result":"0x21e19e0c9bab2400000"}
   # 0x21e19e0c9bab2400000 = 10,000 × 10^18 wei = 10,000 ETH  ✅

$ curl ... eth_getBlockByNumber ["0x0",false]
{"jsonrpc":"2.0","id":2,"result":{"number":"0x0","hash":"0x1dd03a89…",
   "parentHash":"0x000…000","gasLimit":"0x1c9c380","timestamp":"0x6553f100",
   "transactions":[],"uncles":[], … }}
   # well-formed genesis block, gasLimit 0x1c9c380 = 30,000,000  ✅

$ curl ... eth_bogus []
{"jsonrpc":"2.0","id":3,"error":{"code":-32601,"message":"Method not found: eth_bogus"}}
   # correct JSON-RPC method-not-found error  ✅
```

---

## Final pass (Phase 5)

The full gate was re-run after the documentation pass: `cargo fmt --check`
clean, `cargo clippy --all-targets -- -D warnings` reports no issues, and all
tests pass.

## Post-assessment polish pass

After the five phases, a review against the JSON-RPC spec surfaced one real
correctness gap and a few low-risk usability additions, applied here:

| Change | Test |
|--------|------|
| `eth_call` now returns a `-32000` "execution reverted" error (with revert data) instead of a silent empty success | `rpc::eth_call_on_reverting_contract_returns_error` |
| Added common read methods: `eth_chainId`, `net_version`, `eth_blockNumber`, `eth_getTransactionByHash`, `eth_getTransactionCount`, `eth_getCode`, `eth_getStorageAt` | `rpc::additional_read_methods` |
| Request/startup logging via `tracing` | Manual smoke (log lines observed) |
| Multi-stage `Dockerfile` + `.dockerignore` | Authored; **not** built here — no Docker daemon in the sandbox |

The native binary was re-smoke-tested over `curl` — `eth_chainId` → `0x539`,
`net_version` → `1337`, and the `tracing` request logs appear as expected.

## Reliability pass — failure paths & real scenarios

The original suite was happy-path-heavy. This pass added `tests/behavior.rs`
(6 tests) targeting the paths where reliability bugs hide — the node's *rejection*
behavior and scenarios the phase tests never exercised. All passed on the first
run, confirming the existing implementation was already correct on each:

| Test | What it guards against |
|------|------------------------|
| `invalid_transactions_are_rejected_and_do_not_mine` | Silently accepting bad transactions. Covers nonce-too-high, insufficient funds, wrong chain id, and undecodable bytes — each must return `-32000` **and** leave the chain height unchanged. |
| `reverting_transaction_mines_status_zero_and_rolls_back_state` | A mined tx that reverts must produce a `status: 0x0` receipt, roll back its storage writes (verified via `eth_getStorageAt`), yet still consume the sender's nonce. |
| `value_transfer_between_accounts` | Plain ETH transfer (no contract) — recipient gains exactly the value, sender loses value + gas. |
| `log_emitting_contract_populates_receipt_logs_and_bloom` | Exercises the receipt log + `logsBloom` path with a `LOG0`-emitting contract (previously built but never run). |
| `concurrent_submissions_serialize_into_distinct_blocks` | The single write lock: 8 concurrent submissions must land in distinct, contiguous blocks with the tip and sender nonce matching the number of successes — no races, no duplicate block numbers. |
| `rpc_edge_cases` | Spec edge cases: invalid params → `-32602`, unknown block/hash → `null`, `earliest` → genesis. |

Final count: **18 tests pass, 0 failed**; `fmt` and `clippy -D warnings` clean.
