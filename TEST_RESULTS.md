# Test Results

Recorded **2026-07-07**, toolchain `cargo 1.96.1`, platform macOS (darwin).

Summary of the full quality gate across all phases built so far (0–3):

| Gate | Command | Result |
|------|---------|--------|
| Build | `cargo build` | ✅ compiles |
| Unit + integration tests | `cargo test` | ✅ **8 passed, 0 failed** |
| Formatting | `cargo fmt --check` | ✅ no diffs |
| Lint | `cargo clippy --all-targets -- -D warnings` | ✅ no issues |
| Manual smoke | node binary + `curl` | ✅ responses correct |

All tests are deterministic (fixed genesis timestamp, parent-relative block
timestamps, no wall-clock or randomness) and pass reliably on repeated runs.

---

## `cargo test` — full output

```
running 7 tests
test storage::tests::code_round_trip ... ok
test chain::tests::genesis_funds_dev_accounts_and_seals_block_zero ... ok
test storage::tests::slot_round_trip_and_prefix_delete ... ok
test storage::tests::account_round_trip ... ok
test storage::tests::block_by_number_hash_and_latest_pointer ... ok
test storage::tests::data_survives_reopen ... ok
test chain::tests::deploy_then_increment_updates_receipt_and_state ... ok

test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.14s

     Running tests/rpc.rs
running 1 test
test send_raw_transaction_then_fetch_receipt_and_block ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.11s
```

Total: **8 tests passed, 0 failed.**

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

## Not yet covered (upcoming phases)

- **Phase 4** will add the mandatory full end-to-end integration test and an
  explicit **restart-persistence over HTTP** test: mine state, shut the node
  down, reopen the same data directory, and verify blocks/receipts/code/slots/
  balances all persisted. (The storage-level reopen is already proven by
  `data_survives_reopen`; Phase 4 proves it end-to-end through the RPC surface.)
- **Phase 5** will re-run the full gate one final time and record the result.
