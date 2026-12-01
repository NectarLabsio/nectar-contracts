# nectar-contracts

Soroban contracts for **Nectar Protocol v2**: committed exit liquidity for tokenized collateral on Stellar.

| Contract | Role |
|---|---|
| `nectar-pool` | USDC vault with Senior/Junior tranches, commitment lines, `execute` settlement, circuit breaker |
| `operator-registry` | Bonded keeper operators (refundable bond, 7-day unbonding, no principal slashing) |
| `timelock` | Delayed admin actions, guardian role |
| `blend-supply-adapter` | Idle-cash yield on the Blend v2.1 Fixed pool (capped) |
| `blend-liquidation-executor` | Atomic Blend fill + repay + withdraw in a single `submit` |

This repository is the audit scope (Stellar Audit Bank). The specification lives in `docs/`:

- [SPEC.md](docs/SPEC.md): contract specification
- [INVARIANTS.md](docs/INVARIANTS.md): invariants mapped to tests
- [THREAT_MODEL.md](docs/THREAT_MODEL.md): STRIDE, scenario register, monitoring and response
- [AUDIT-SCOPE.md](docs/AUDIT-SCOPE.md): scope, dependencies, v1 → v2 changes, readiness checklist
- [TESTNET.md](docs/TESTNET.md): testnet deployment, end-to-end results and transaction links
- [FREEZE-NOTE.md](FREEZE-NOTE.md): the audited commit and WASM hashes (tag `audit-freeze-v2`)
- [audit/](audit): Scout triage and coverage report

v1 contracts (tag `audit-freeze-v1`) are in [NectarLabsio/nectar](https://github.com/NectarLabsio/nectar).

## Build

Requires Rust (pinned in `rust-toolchain.toml`) and stellar-cli ≥ 30.0.0.

```bash
cargo test --all
stellar contract build
```

Security: report vulnerabilities through a private security advisory, never a public issue.
