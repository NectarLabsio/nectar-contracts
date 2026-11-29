# nectar-contracts

Soroban contracts for **Nectar Protocol v2**: committed exit liquidity for tokenized collateral on Stellar.

| Contract | Role |
|---|---|
| `nectar-pool` | USDC vault with Senior/Junior tranches, commitment lines, `execute` settlement, circuit breaker |
| `operator-registry` | Bonded keeper operators (refundable bond, 7-day unbonding, no principal slashing) |
| `timelock` | Delayed admin actions, guardian role |
| `blend-supply-adapter` | Idle-cash yield on the Blend v2.1 Fixed pool (capped) |
| `blend-liquidation-executor` | Atomic Blend fill + repay + withdraw in a single `submit` |

This repository is the audit scope (Stellar Audit Bank). The specification lives in `docs/`.
v1 contracts (tag `audit-freeze-v1`) are in [NectarLabsio/nectar](https://github.com/NectarLabsio/nectar).

## Build

Requires Rust (pinned in `rust-toolchain.toml`) and stellar-cli ≥ 30.0.0.

```bash
cargo test --all
stellar contract build
```

Security: report vulnerabilities through a private security advisory, never a public issue.
