# Audit freeze: `audit-freeze-v2.1`

The code submitted for the Audit Bank audit of Nectar v2.

**v2.1 (pre-deploy internal audit).** Two contracts changed from `audit-freeze-v2`; NectarPool, OperatorRegistry and BlendSupplyAdapter are byte-identical:
- **Timelock:** `set_delays`, `set_adapter`, `set_config` and `write_down_adapter` now wait the upgrade delay (7 days), like `upgrade` and `set_admin`. Before, a compromised admin could queue `set_config(adapter_buffer_bps = 0)` and `set_adapter(evil)` and drain the pool after 48h.
- **BlendLiquidationExecutor:** `run` fails with `PositionLeft` (#7) if the Blend submit leaves the executor with any position. Before, a multi-asset lot or partial repay could strand value in an unmanaged position.
The regression tests are `adapter_drain_path_waits_the_upgrade_delay_and_depositors_exit_first`, `fund_moving_config_calls_wait_the_upgrade_delay`, `raised_upgrade_delay_cannot_be_shortcut` and `executor_refuses_to_keep_a_blend_position`. The fix review should cover the diff from `audit-freeze-v2`.

| | |
|---|---|
| Tag | `audit-freeze-v2.1` (previous: `audit-freeze-v2`) |
| Audited code as of | `fa5a208` (main after #34). The tag adds only this note and documentation updates; no file under `contracts/` changes between `fa5a208` and the tag |
| Scope | [docs/AUDIT-SCOPE.md](docs/AUDIT-SCOPE.md) |

## Contracts and WASM hashes

Optimized WASM from `stellar contract build`. Testnet still runs the `audit-freeze-v2` Timelock and executor ([docs/TESTNET.md](docs/TESTNET.md)); the other three hashes are the same.

| Contract | WASM | Size (bytes) | SHA-256 |
|---|---|---|---|
| NectarPool | `nectar_pool.wasm` | 55,440 | `51b9b60df53acba4413fa7487d36a1e4675100c48d4db8110ca11bac7800fccc` |
| OperatorRegistry | `operator_registry.wasm` | 12,768 | `30db892ffd12b4a69997b5424fc042611b22d48aab69d90f194eaf3b491ad6c8` |
| Timelock | `timelock.wasm` | 6,636 | `553172a83ab8b1304666683be96257fb37817a0a778335cb0f7503cd13534dd1` |
| BlendSupplyAdapter | `blend_supply_adapter.wasm` | 13,605 | `11ed49d07cd7efa6f1d29456a02eb97071db7b1734dd0e877edf0c38613d5b13` |
| BlendLiquidationExecutor | `blend_liquidation_executor.wasm` | 13,951 | `f28da8eeebea8d309d01cd59fa6af9d43bd094bad2d11f85ed743a6fe998a1ca` |

## Reproducing the build

| Tool | Version |
|---|---|
| Rust | 1.97.1 (`rust-toolchain`), target `wasm32v1-none` |
| stellar-cli | 30.0.1 |
| soroban-sdk | `=30.0.0` |

```bash
git checkout audit-freeze-v2.1
rustup target add wasm32v1-none
stellar contract build
shasum -a 256 target/wasm32v1-none/release/{nectar_pool,operator_registry,timelock,blend_supply_adapter,blend_liquidation_executor}.wasm
```

## State at freeze

- 3,211 functional LOC in scope. The method and the per-contract split are in AUDIT-SCOPE §1.
- 143 tests: unit, property (7 × 2,000 cases), stateful fuzz, real-Blend harness, testnet stand-ins.
- Coverage: 95.4% of lines, 93.8% of regions ([audit/COVERAGE.md](audit/COVERAGE.md)).
- Scout 0.3.17: every finding fixed or justified ([audit/SCOUT-TRIAGE.md](audit/SCOUT-TRIAGE.md)).
- Testnet: deployed with the Timelock as admin; end-to-end liquidation, breaker and governance checks (27/27) ([docs/TESTNET.md](docs/TESTNET.md)).

## Change policy during the audit

No changes to `contracts/` on `main` until the report arrives, except fixes for findings the auditors raise. Each fix lands as its own PR that references the finding, and the fix review covers the diff from this tag.
