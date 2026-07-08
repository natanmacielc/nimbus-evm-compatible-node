# Security

## Input Validation

All RPC parameters are validated before use:
- Addresses are checked for valid hex encoding
- Transaction bytes must be valid EIP-2718 envelopes
- Block tags must be recognized keywords or valid hex numbers
- Gas calculations use `checked_add` to prevent overflow

Malformed input returns JSON-RPC error codes, never panics.

## Integer Safety

- Cumulative gas used across multi-transaction blocks: `checked_add` with overflow → `NodeError::Inconsistent`
- Block number, gas limit, nonce, and other counters: standard `u64` range
- Balance/amount arithmetic: `U256` (alloy), checked at revm level

## Memory Safety

- Zero `unsafe` blocks in Rust code
- All allocations bounded by block gas limit
- No raw pointer manipulation
- revm is a well-audited EVM implementation

## Dev Accounts

Three well-known hardhat/anvil dev accounts are pre-funded at genesis with 10,000 ETH each:

```
0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266 (key: 0xac09...ff80)
0x70997970C51812dc3A010C7d01b50e0d17dc79C8
0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC
```

These accounts are public by design (common across anvil/hardhat) and must never be used with real funds.

## Dependency Audit

| Crate | Risk | Notes |
|-------|------|-------|
| revm | Low | EVM engine, audited, actively maintained |
| sled | Low | Embedded DB, crash-safe |
| alloy-\* | Low | Ethereum type system, well-maintained |
| axum | Low | HTTP framework, actively maintained |
| serde/serde_json | Low | Serialization, widely audited |

## Limitations

- No authentication (intended for local dev only)
- No TLS (HTTP only)
- No rate limiting or DoS protection
- No access control on admin methods (`evm_mine`)
