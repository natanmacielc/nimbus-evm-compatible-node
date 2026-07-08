# Technical Assessment: EVM Compatible Node

Create an EVM compatible node.

## Requirements Fulfilled

### Tier 1 — Required (6/6 ✅)

| # | Requirement | Status | Notes |
|---|-------------|--------|-------|
| 1a | `eth_sendRawTransaction` | ✅ | Auto-mine per-tx, or pool + `evm_mine` in Manual mode |
| 1b | `eth_getBlockByNumber` | ✅ | Supports `latest`, `pending`, `earliest`, `safe`, `finalized`, and hex block numbers |
| 1c | `eth_getBlockByHash` | ✅ | Full and abbreviated transaction objects (`fullTransactions` flag) |
| 1d | `eth_getTransactionReceipt` | ✅ | Spec-shaped response with status, logs, bloom, cumulative gas |
| 1e | `eth_getBalance` | ✅ | Latest state only |
| 1f | `eth_call` | ✅ | EIP-1559 fields respected, revert data propagated |

### Tier 2 — EVM Execution (3/3 ✅)

| # | Requirement | Status | Notes |
|---|-------------|--------|-------|
| 2a | Contract deployment and interaction | ✅ | Counter contract deploy + increment via `eth_sendRawTransaction` |
| 2b | Persist bytecode and storage | ✅ | Code stored by hash, storage slots via sled prefix tree |
| 2c | Mine blocks | ✅ | Automine and `evm_mine` for multi-tx blocks |

### Tier 3 — Storage (3/3 ✅)

| # | Requirement | Status | Notes |
|---|-------------|--------|-------|
| 3a | Persist blocks, txs, receipts, state to disk | ✅ | sled-backed, atomic commit via `commit_block()` |
| 3b | State survives restarts | ✅ | Tested: `state_persists_across_restart` |
| 3c | Maintain balances, nonces, code, storage slots | ✅ | Full `AccountRecord`, code tree, slot tree |

### Tier 4 — Automated Tests (1/1 ✅)

| # | Requirement | Status | Notes |
|---|-------------|--------|-------|
| 4 | Deploy → interact → mine → verify receipt + state | ✅ | `full_lifecycle_deploy_interact_mine_verify` + 24 other tests |

### Tier 5 — Bonus: Node Distribution (❌ Not attempted)

| # | Requirement | Status | Notes |
|---|-------------|--------|-------|
| 5a | Connect multiple node instances | ❌ | Out of scope — single node only |
| 5b | Replicate blocks and state | ❌ | Out of scope — single node only |

### Tier 6 — Bonus: Parallel Execution (❌ Not attempted)

| # | Requirement | Status | Notes |
|---|-------------|--------|-------|
| 6a | Parallel tx execution with R/W conflict handling | ❌ | Out of scope — serialized write lock |
| 6b | Benchmark showing throughput improvement | ❌ | Out of scope |

## Additional Methods Implemented

| Method | Notes |
|--------|-------|
| `eth_chainId` | Returns 1337 (0x539) |
| `net_version` | Returns "1337" |
| `eth_blockNumber` | Chain tip height |
| `eth_getTransactionByHash` | Full tx object with v/r/s/yParity |
| `eth_getTransactionCount` | Account nonce (latest) |
| `eth_getCode` | Deployed bytecode |
| `eth_getStorageAt` | 32-byte storage slot value |
| `eth_estimateGas` | Gas estimate for a call |
| `eth_gasPrice` | Current base fee |
| `web3_clientVersion` | Returns "nimbus/v0.1.0" |
| `net_listening` | Returns true |
| `evm_mine` | Manual mining (multi-tx blocks) |
| Batch requests | JSON-RPC 2.0 batch support |

## Scope Decisions

- **Historical state**: Not stored — only latest state is queryable.
- **P2P networking**: Not implemented — single node for local development.
- **WebSocket**: Not implemented — HTTP only.
- **Pub/sub**: Not implemented — no `eth_subscribe`.
- **`eth_getLogs`**: Not implemented — bloom filters are computed (real) but no log filtering API.
- **`eth_feeHistory`**: Not implemented.
- **Parallel execution**: Not implemented — writes serialize behind a single mutex.

## Evaluation Criteria

| Criterion | Status |
|-----------|--------|
| Working, functional application | ✅ 25 tests pass, release build |
| Priority management | ✅ Required features complete; bonuses scoped out deliberately |
| Code quality | ✅ Zero clippy/fmt warnings, no unsafe, clean layering |
