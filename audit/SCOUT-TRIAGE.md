# Scout triage

[Scout](https://github.com/CoinFabrik/scout-audit) `cargo-scout-audit 0.3.17` (toolchain `nightly-2025-09-18`, target `wasm32v1-none`) was run on each of the five in-scope contracts. Raw output is in `audit/scout/<contract>.json`. Every finding is either fixed or justified below.

## Summary

| Contract | Findings | By detector |
|---|---|---|
| nectar-pool | 73 | integer_overflow_or_underflow 42, storage_change_events 29, unsafe_unwrap 1, unused_return_enum 1 |
| operator-registry | 13 | dynamic_storage 1, integer_overflow_or_underflow 2, storage_change_events 9, unsafe_unwrap 1 |
| timelock | 8 | avoid_vec_map_input 1, integer_overflow_or_underflow 3, storage_change_events 3, unsafe_unwrap 1 |
| blend-supply-adapter | 10 | front_running 1, integer_overflow_or_underflow 6, storage_change_events 1, unsafe_map_get 1, unsafe_unwrap 1 |
| blend-liquidation-executor | 9 | avoid_vec_map_input 1, integer_overflow_or_underflow 4, storage_change_events 3, unsafe_unwrap 1 |

**Fixed:** `divide_before_multiply` ×2 and two unchecked `10^x` in `BlendLiquidationExecutor::min_out`. It now multiplies first, divides once, and uses checked exponents, so unusual token decimals return `MathOverflow` instead of panicking and rounding loses at most one unit. These findings no longer appear in the executor's output.

**Open critical/medium/minor:** none. Every remaining finding is justified below.

## integer_overflow_or_underflow (reported as Critical)

The workspace release profile sets `overflow-checks = true`, so any overflow aborts the transaction instead of wrapping: none of these can corrupt state. Each location was still checked for a reachable panic:

- **B:** Bounded sum or product of token amounts. USDC supply is about 10^17 base units, far below i128::MAX (≈1.7·10^38); `overflow-checks = true` would revert, never wrap.
- **G:** Guarded: the subtrahend is ≤ the minuend by a check or by construction just before (see note).
- **C:** Counter incremented by 1 (u32/u64); cannot reach its maximum.
- **T:** Ledger timestamp plus a delay bounded by constants (≤ 30 days + 14-day grace).
- **D:** Exponent bounded: decimals are capped at 18, so 10^d fits in i128.
- **M:** Divisor checked non-zero earlier in the function.

| Location | Class | Note |
|---|---|---|
| `contracts/blend-liquidation-executor/src/lib.rs:178` | G | `max_slippage_bps ≤ 1,000` validated in `set_route`. |
| `contracts/blend-liquidation-executor/src/lib.rs:186` | G | Inside `if udec >= den_exp`. |
| `contracts/blend-liquidation-executor/src/lib.rs:190` | G | Inside the `else` of that branch. |
| `contracts/blend-liquidation-executor/src/lib.rs:266` | G | Collateral balance only increases in this call (Blend withdrawal to the executor). |
| `contracts/blend-supply-adapter/src/blend.rs:93` | B | b-token × b_rate with checked_mul before it. |
| `contracts/blend-supply-adapter/src/lib.rs:134` | G | `0 < liabilities < supply` checked just before. |
| `contracts/blend-supply-adapter/src/lib.rs:141` | B | Signed, clamped with `.max(0)`. |
| `contracts/blend-supply-adapter/src/lib.rs:173` | B |  |
| `contracts/blend-supply-adapter/src/lib.rs:223` | G | `from_idle = idle.min(amount)`. |
| `contracts/blend-supply-adapter/src/lib.rs:239` | G | The pool's balance only increases during this call; the adapter has no allowance over pool funds. |
| `contracts/nectar-pool/src/adapter.rs:118` | B |  |
| `contracts/nectar-pool/src/adapter.rs:120` | B |  |
| `contracts/nectar-pool/src/adapter.rs:121` | B |  |
| `contracts/nectar-pool/src/adapter.rs:126` | B |  |
| `contracts/nectar-pool/src/adapter.rs:146` | G | Signed difference; only used when `gain > 0`. |
| `contracts/nectar-pool/src/adapter.rs:153` | G | Clamped with `.max(0)`. |
| `contracts/nectar-pool/src/adapter.rs:155` | B |  |
| `contracts/nectar-pool/src/adapter.rs:171` | G | Clamped with `.max(0)`. |
| `contracts/nectar-pool/src/adapter.rs:187` | G | `write_down_adapter` rejects amount > principal. |
| `contracts/nectar-pool/src/adapter.rs:43` | G | Only reached when `before < need`. |
| `contracts/nectar-pool/src/adapter.rs:50` | G | Only reached when `after ≥ need > before`. |
| `contracts/nectar-pool/src/adapter.rs:54` | G | Same as line 50. |
| `contracts/nectar-pool/src/adapter.rs:80` | G | `repaid = received.min(p)`. |
| `contracts/nectar-pool/src/adapter.rs:85` | G | Inside `if received > repaid`. |
| `contracts/nectar-pool/src/income.rs:101` | G | `junior_hit = amount.min(a_j)`. |
| `contracts/nectar-pool/src/income.rs:105` | G | `junior_hit + senior_hit ≤ amount` by construction. |
| `contracts/nectar-pool/src/income.rs:144` | G | `junior_hit ≤ A_j` (allocate_loss). |
| `contracts/nectar-pool/src/income.rs:145` | G | `senior_hit ≤ A_s` (allocate_loss). |
| `contracts/nectar-pool/src/income.rs:69` | G | fee + keeper ≤ gross: `fee_discount_bps + keeper_bps ≤ 10,000` is validated; keeper is 0 for other kinds. |
| `contracts/nectar-pool/src/income.rs:78` | B |  |
| `contracts/nectar-pool/src/income.rs:85` | G | `junior = net · w_j / (A_s + w_j) ≤ net`. |
| `contracts/nectar-pool/src/lib.rs:194` | G | `InsufficientShares` check earlier in the same function. |
| `contracts/nectar-pool/src/lib.rs:246` | B | Signed difference clamped with `.max(0)`. |
| `contracts/nectar-pool/src/lines.rs:197` | B |  |
| `contracts/nectar-pool/src/lines.rs:202` | B |  |
| `contracts/nectar-pool/src/lines.rs:216` | G | `last_accrual` is always a past ledger timestamp. |
| `contracts/nectar-pool/src/lines.rs:229` | G | `paid ≤ prepaid_premium` (min). |
| `contracts/nectar-pool/src/lines.rs:230` | G | `PrepaidTotal` is the sum of line prepaid balances. |
| `contracts/nectar-pool/src/lines.rs:256` | C |  |
| `contracts/nectar-pool/src/lines.rs:299` | B | Signed delta of two caps. |
| `contracts/nectar-pool/src/lines.rs:301` | B | Signed delta of two caps. |
| `contracts/nectar-pool/src/lines.rs:334` | B |  |
| `contracts/nectar-pool/src/lines.rs:344` | G | The line's cap was added to committed on creation. |
| `contracts/nectar-pool/src/lines.rs:350` | G | `refund ≤ prepaid_premium ≤ PrepaidTotal`. |
| `contracts/nectar-pool/src/lines.rs:423` | G | `used + amount ≤ notional_cap` checked before. |
| `contracts/nectar-pool/src/lines.rs:434` | G | Inside the branch after `cash_after ≥ cash_before`. |
| `contracts/nectar-pool/src/lines.rs:435` | G | Undoes the `+= amount` above. |
| `contracts/nectar-pool/src/lines.rs:448` | C |  |
| `contracts/nectar-pool/src/math.rs:39` | M |  |
| `contracts/nectar-pool/src/oracle.rs:158` | D | `d = max(decimals)` so `d − q.decimals ≥ 0`; both ≤ 18. |
| `contracts/nectar-pool/src/oracle.rs:163` | G | `hi ≥ lo` by construction. |
| `contracts/operator-registry/src/lib.rs:338` | C |  |
| `contracts/operator-registry/src/lib.rs:340` | C |  |
| `contracts/timelock/src/lib.rs:186` | T |  |
| `contracts/timelock/src/lib.rs:188` | C |  |
| `contracts/timelock/src/lib.rs:220` | T |  |

## Other detectors

| Detector | Count | Verdict |
|---|---|---|
| `avoid_vec_map_input` | 2 | Justified. Both inputs are bounded and admin-only: Timelock `queue` args ≤ 16 (`TooManyArgs`), executor `set_blend_pools` ≤ 8 pools (`InvalidConfig`). |
| `dynamic_storage` | 1 | Justified. The operator list is a persistent `Vec<Address>` capped at 256 entries (`TooManyOperators`), well under the entry size limit. |
| `front_running` | 1 | False positive. `withdraw_liquid` is callable only by the pool (`pool.require_auth()`) and can only send to the pool (`to == pool`); no third party can order around it for gain. |
| `storage_change_events` | 45 | Justified. Deposits, withdrawals, income, losses, breaker trips, lines, executions, adapter moves, registrations and status changes all emit events from shared helpers, which the detector does not follow (SPEC §7). The flagged admin setters (`set_oracles`, `set_registry`, `set_collateral_cap`, `set_limits`, `set_route`, `remove_route`, `set_blend_pools`, `set_pool`, `set_params`) are only reachable through the Timelock, whose `Queued` and `Executed` events carry target, function and arguments, so every admin change is on-chain and alerted (THREAT_MODEL §4). |
| `unsafe_map_get` | 1 | False positive. The code uses `.unwrap_or(0)`: a missing Blend position means zero. |
| `unsafe_unwrap` | 5 | False positive. `Config` is written by `__constructor`, which runs atomically with deployment, so it is always present. An `unwrap` that can never fail adds no risk; replacing it would add an error path that is never taken. |
| `unused_return_enum` | 1 | False positive. `recall_from_adapter` returns `Err(Unauthorized)` early by design; the enum is the return value. |

## Reproducing

```bash
cargo install cargo-scout-audit --locked            # 0.3.17
rustup toolchain install nightly-2025-09-18 --component rustc-dev,llvm-tools-preview,rust-src --target wasm32v1-none
STELLAR_CLI_VERSION=30.0.1 cargo scout-audit -m contracts/<contract>/Cargo.toml -o raw-json --output-path audit/scout/<contract>.json
```

Known tool issue: Scout 0.3.17's driver build fails on `revparse_ext failed for master` ([scout-audit#350](https://github.com/CoinFabrik/scout-audit/issues/350)), because rust-clippy renamed its default branch to `main`. Workaround used here: in the local cargo cache, change `"master"` to `"main"` in `dylint_internal-4.1.2/src/clippy_utils/repository.rs`. Contract code is unaffected. `STELLAR_CLI_VERSION` is required because soroban-sdk 30 refuses wasm builds without it.
