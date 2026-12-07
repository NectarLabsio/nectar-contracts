# Pre-beta security review and test hardening

Internal review done before the mainnet private beta, ahead of the external audit. It does not
replace the audit. Contract source is unchanged: everything here is tests plus this note. The
optimized WASM built from this branch matches the `audit-freeze-v2` hashes in `FREEZE-NOTE.md`
(see "Build check" below).

## Scope

| Contract | Source |
|---|---|
| nectar-pool | `contracts/nectar-pool/src/*` |
| operator-registry | `contracts/operator-registry/src/lib.rs` |
| timelock | `contracts/timelock/src/lib.rs` |
| blend-supply-adapter | `contracts/blend-supply-adapter/src/lib.rs` |
| blend-liquidation-executor | `contracts/blend-liquidation-executor/src/lib.rs` |

Integration runs against the real Blend v2 WASM in `harness/blend`.

## Method

1. Read every contract line by line against `docs/SPEC.md`, `docs/INVARIANTS.md` and
   `docs/THREAT_MODEL.md`. Focus areas: arithmetic and rounding, auth, reentrancy, caps, the
   loss waterfall, the breaker, timelock delays, TTL, upgrades, executor parameters, the
   profit check, the adapter buffer and recall path, and events.
2. For each suspected issue, wrote a test that asserts the intended behaviour. Tests that fail
   on the frozen code are marked `#[ignore = "PB-xx ..."]`, so CI stays green while the finding
   stays reproducible. Run them with `cargo test --all -- --ignored`. All 14 fail as described
   in the table.
3. Property and fuzz testing:
   - A deterministic xorshift full-system fuzzer (`fuzz_full_system_with_lines_execute_and_losses`).
     It runs 20 operation kinds covering deposits, exits, lines, executions, premium, the
     adapter, losses, the breaker and pause. It checks the INVARIANTS.md properties after every
     step. Defaults are 6 seeds × 150 steps; widen with `NECTAR_FUZZ_SEEDS` and `NECTAR_FUZZ_STEPS`.
   - Two `proptest` properties on share pricing, 2,000 cases each.
4. Stress tests: 200 depositors, 100 lines, extreme share prices, and 256 operators.
5. Budget measurements of the hot paths. These use the optimized WASM on real Blend, with the
   SDK's mainnet per-invocation resource limits enforced.

## Findings

Severity reflects impact during a capped private beta. "Suspicion" means the issue was
reasoned about but not demonstrated.

| ID | Severity | Location | Description | Test | Recommendation |
|---|---|---|---|---|---|
| PB-01 | Medium | `nectar-pool/src/lib.rs:450` (`write_down_adapter`), `adapter.rs` | Adapter losses (a Blend bad-debt haircut) only reach share prices when the admin calls `write_down_adapter`, which goes through the 48h timelock. There is no mark-to-market. In the meantime, anyone who sees the loss can exit at the pre-loss price. When juniors exit first, the loss lands on seniors, which inverts the waterfall. In the test (25,000 USDC pool, 6,000 USDC adapter loss), junior withdraws 3,000 USDC first and seniors lose 4,000 instead of at most 1,000. | `pb01_junior_exits_ahead_of_adapter_write_down_and_senior_takes_the_loss` (ignored, fails) | Mark adapter assets to `total_managed_assets()` when computing tranche assets, or let the guardian write down or pause exits directly without the timelock. At minimum, the guardian should pause junior exits as soon as a Blend loss is seen. |
| PB-02 | Low | `blend-liquidation-executor/src/lib.rs:213-273` (`_line_id` unused), `nectar-pool/src/lines.rs:409` | The pool checks the breaker, price and collateral cap of the line's `collateral`. The executor, however, liquidates and sells `FillParams.collateral` and `FillParams.blend_pool`, which the operator picks. `line_id`, `market` and `discount_floor_bps` are never consulted. Demonstrated on real Blend: with XLM's breaker tripped, XLM is still liquidated and sold through a line on another collateral. With `collateral = USDC`, the route and Reflector floor are skipped entirely. Principal is still protected by the pool's balance and profit check. What gets bypassed is the breaker and the per-collateral cap. Suspicion, not tested: a multi-collateral lot could leave unsold collateral in the executor's Blend position. | `pb02_tripped_breaker_cannot_be_bypassed_through_another_line` (harness, ignored, fails); `pb02_run_refuses_collateral_without_a_route` (executor, ignored, fails) | Pass the line's collateral and market into `run`, and require `FillParams.collateral == line.collateral` and `blend_pool == line.market`. Reject `collateral == usdc`. |
| PB-09 | Low (design) | `timelock/src/lib.rs:170-178` (`delay_for`) | The delay depends only on the function name: `upgrade` and `set_admin` wait the upgrade delay, everything else waits 48h. `pool.set_adapter` waits 48h, yet because `supply_to_adapter` is permissionless, it can redirect up to (1 − buffer) of pool cash. | `pb09_set_adapter_waits_the_upgrade_delay` (ignored, fails) | Give fund-routing setters the upgrade delay: `set_adapter`, `set_registry`, `set_oracles`, and the executor's `set_route` and `set_blend_pools`. A per-(target, function) delay table would do this. |
| PB-12 | Low | `nectar-pool/src/storage.rs:179` (epoch reset only at `assets == 0`), `math.rs:49` | A loss that leaves 1..10^6 units of a tranche does not reset the epoch. The next deposit then mints about `x·S/10^6` shares. After two such near-wipeouts, within configured caps, a 999,000 USDC junior deposit is accepted but can never be redeemed (`MathOverflow`). Likelihood is low because both losses must land within 1 USDC of the whole tranche. The impact would be funds locked until an upgrade. Found by the `near_wipeout_dilution` proptest. | `pb12_deposit_after_two_near_wipeouts_can_still_be_redeemed` (ignored, fails); companion `pb12_companion_single_near_wipeout_is_redeemable` passes | Reset the epoch when assets fall below the virtual offset (or another dust threshold), or refuse deposits once `shares·(assets+V)` would overflow. |
| PB-03 | Low | `nectar-pool/src/lines.rs:226`, `234-236`, `333` | The premium grace period starts at the accrual that discovers prepaid is empty, not at the moment it actually ran out, and unpaid premium is forgiven. A line that has been unfunded for a long time can still execute within one grace period of its next accrual. Funding it with dust resets `exhausted_at`. | `pb03_line_whose_premium_ran_out_long_ago_still_executes` (ignored, fails); `pb03_companion_dust_funding_keeps_a_premium_line_executing` passes and documents the current behaviour | Record the time prepaid would have run out (`last_accrual + prepaid/rate`). Require funding to cover arrears before `exhausted_at` is cleared. |
| PB-04 | Low | `nectar-pool/src/lines.rs:348-357` (`close_line`), `lib.rs:714` (`claim_fees`) | `close_line` refunds prepaid premium, and `claim_fees` pays from pool cash only, without pulling from the adapter. Ordinary exits can use the reserved cash, so the refund or claim then reverts (Illiquid) while the pool is solvent. Nothing is lost: it works again after a recall. | `pb04_close_line_reverts_while_solvent_after_withdrawals_use_reserved_cash` (ignored, fails) | Pull the shortfall from the adapter, as withdrawals do. |
| PB-11 | Low | `nectar-pool/src/oracle.rs:103-115`, `lines.rs:136-141` | Reading collateral config, collateral cap or the paused flag never extends their TTL. A collateral that is configured but rarely changed can expire. Protocol 23 automatic restore reduces the impact, but restoring costs extra and an expired `CollateralPaused` entry reads as "not paused". | `pb11_collateral_config_ttl_is_extended_by_use` (ignored, fails) | Extend TTL on read, as is already done for positions and lines, or have the keeper extend these entries. |
| PB-05 | Info | `nectar-pool/src/lib.rs:94` vs SPEC §2.4 | The SPEC says `senior_cap = 0` means no cap. The code treats 0 as a cap of zero, refusing every deposit; the same applies to `senior_daily_limit`. This fails safe. | `pb05_senior_cap_zero_means_no_cap_per_spec` (ignored, fails) | Fix the SPEC, or the code. |
| PB-06 | Info | `nectar-pool/src/lines.rs:163` | INV-E4 (committed ≤ capacity) is checked only when a line is created. Senior exits can leave committed notional above capacity. Executions still respect cash and caps. | `pb06_capacity_invariant_survives_senior_exits` (ignored, fails) | Restate INV-E4 as a creation-time invariant, or check it on execute as well. |
| PB-07 | Info | `nectar-pool/src/lib.rs:234-248` (`max_withdraw_of`) vs `lib.rs:186` | `junior_max_withdraw` can report 0 when the exit rule would allow a full exit (orphan senior dust). The view is wrong; funds are not affected. | `pb07_junior_max_withdraw_matches_exit_rule_with_orphan_senior_dust` (ignored, fails) | Make the view use the same rule as the exit path. |
| PB-08 | Info | pool `fund_premium`, `set_registry`, `set_oracles`, `set_collateral_cap`, `upgrade`; executor `set_route`, `remove_route`, `set_blend_pools`; adapter `set_limits`; registry `set_pool`, `set_params` | These state changes publish no event, so off-chain monitoring cannot see them. The timelock events cover only admin calls routed through the timelock. | `pb08_fund_premium_emits_an_event`, `pb08_set_route_emits_an_event` (ignored, fail) | Emit events. |
| PB-10 | Info | `nectar-pool/src/lines.rs:217-227` | Premium is floored on every accrual call. Calling `accrue_premium` (which is permissionless) frequently on a small line erases its premium: 0 earned over 10,000 s in the test. Each call loses less than 1 unit, so the amounts are tiny. | `pb10_frequent_accrual_does_not_erase_premium` (ignored, fails) | Carry the remainder forward, or accrue on elapsed time only when at least 1 unit is due. |
| PB-13 | Info | `operator-registry/src/lib.rs:230` | Registration is permissionless and capped at 256 operators. 256 bonded Sybils (refundable bonds) can lock new operators out. At the cap, the list rewrite costs about 11 KB of writes, which is well within limits. | `stress_operator_list_at_cap` (passes, documents) | Keep in mind once registration is opened. Consider guardian removal of inactive operators, or a larger bond. |

Other notes (Info, no action needed for the beta):
- When a tranche is nearly wiped out, a new depositor's dilution is bounded by about the 10^6
  virtual offset (proptest).
- Orphan dust left after full exits is captured by the next depositor.
- The per-line `notional_cap` is not cumulative: `used` is always 0. This matches TS-01.
- A single deposit around 10^30 units is accepted, but its redeem overflows. That amount is
  above the total USDC supply.
- The deviation check fails closed (`MathOverflow`) on absurd prices instead of tripping.
- Malformed `FillParams` XDR traps in the host instead of returning `InvalidParams`. The call
  still reverts.
- USDC donated to the executor is swept to the pool as profit on the next run.
- Idle USDC donated to the adapter counts toward its cap.
- Suspicion: Blend rounding may leave principal dust in the adapter, which would need a
  `write_down_adapter` before `set_adapter` can switch adapters.
- No auth gaps were found. Reentrancy is blocked by Soroban's re-entry rule, by the pool's lock,
  and by the adapter and registry requiring pool auth. The test
  `executor_cannot_use_pool_auth_to_drain_the_adapter_into_profit` covers the cross-contract
  case.

## Test inventory

| Crate | Before | After (pass + ignored) | Added |
|---|---|---|---|
| nectar-pool | 93 | 124 (114 + 10) | 31, in `src/test_prebeta.rs` |
| blend-liquidation-executor | 10 | 16 (14 + 2) | 6 |
| blend-supply-adapter | 12 | 15 | 3 |
| operator-registry | 13 | 17 | 4 |
| timelock | 11 | 15 (14 + 1) | 4 |
| blend-harness | 2 | 4 (3 + 1) | 2, in `src/budget.rs` |
| mock-oracle, mock-router | 2 | 2 | 0 |
| **Total** | **143** | **193 (179 + 14)** | **50** |

The new tests fall into these groups:
- 14 finding tests (ignored).
- Error-code edge cases:
  - Pool: `ZeroShares`, `MathOverflow`, `Locked`, `NotConfigured`, adapter and line input
    validation, `claim_fees`, config bounds, breaker configuration, deviation overflow, and
    guardian trip rules.
  - Executor: `InvalidParams`, `PoolNotAllowed`, `NoRoute`, `OracleUnavailable`, `MathOverflow`,
    and staleness bounds.
  - Registry: `InvalidAmount`, `NotUnbonding`, `NotRegistered`, and `TooManyOperators`.
  - Timelock: `TooManyArgs`, grace boundaries, and `BadSelfCall`.
  - Adapter: `MathOverflow`, non-positive withdrawals, and donations.
- Full-system fuzz, 2 proptests, 4 stress tests, the cross-contract auth test, and the budget test.

## Budget

**Optimized WASM, real Blend v2.** Nectar contracts are loaded from
`target/wasm32v1-none/release`, and the SDK's mainnet per-invocation limits are enforced. The
test asserts that each path stays under 25% of the 400M instruction limit. Source:
`harness/blend/src/budget.rs::budget_hot_paths_within_mainnet_limits`. Build the WASM first;
without it, the test falls back to native contracts, which undercount.

| path | instructions | mem bytes | read entries | write entries | write bytes | rent bumps | fee estimate (stroops) |
|---|---|---|---|---|---|---|---|
| deposit (senior) | 1,395,478 | 1,437,873 | 8 | 5 | 2,340 | 1 | 10,470,502 |
| junior_deposit | 1,384,419 | 1,441,413 | 8 | 5 | 2,340 | 1 | 10,470,495 |
| supply_to_adapter (Blend supply) | 6,659,344 | 4,770,592 | 17 | 7 | 3,180 | 3 | 6,678,230 |
| execute (Blend fill + repay + withdraw, swap) | 8,839,432 | 4,512,995 | 41 | 18 | 6,360 | 5 | 9,488,079 |
| harvest (Blend withdraw of yield) | 7,669,826 | 4,964,207 | 15 | 10 | 73,140 | 13 | 13,953,937,815 |
| withdraw (pulls from adapter) | 5,488,306 | 4,362,019 | 19 | 8 | 3,380 | 1 | 2,252,014 |
| recall_from_adapter (all) | 4,894,892 | 4,359,557 | 17 | 6 | 2,816 | 0 | 1,116,661 |
| junior_redeem | 1,651,250 | 1,483,902 | 8 | 5 | 2,504 | 2 | 3,795,656 |

- `execute` uses 2.2% of the instruction limit and 41 of 200 read entries.
- The fee estimates come from the SDK's default fee configuration. Most of each fee is rent,
  which depends on the TTL state of the entries.
- The `harvest` row was measured right after a simulated 30-day jump. It rewrites and
  rent-extends 13 Blend entries (73 KB), so its fee estimate (about 1,395 XLM) is very likely a
  test-environment artifact rather than a real cost. Even so, 73 KB is more than half the
  132 KB write limit. Measure `harvest` on testnet before relying on it from the keeper.

**Native stress tests.** These measure the pool with mock executor and adapter in the native
test host.
- **Deposits:** footprint is O(1) in the number of depositors: 8 reads, 5 writes and 1,956 bytes
  for the first deposit and for the 200th. Modelled instructions grow from 1,092,738 to
  1,909,616 across the 200 deposits. A control experiment shows this growth comes from the test
  host, not the contract: adding 200 unrelated ledger entries before a fresh pool's deposit
  raises it from 369,467 to 1,094,227 instructions. The growth tracks the test host's total
  entry count, not anything the pool reads.
- **Execute:** footprint is the same with 1 line and with 100 lines (6 writes). Instructions are
  1,056,537 with 1 line and 1,537,094 with 100; the difference is the same test-host effect.
- **Registry at 256 operators:** `register` costs 2,293,792 instructions and 11,284 write bytes.
  `withdraw_bond` costs 1,708,252 instructions and 10,812 write bytes.

## Build check

`STELLAR_CLI_VERSION=30.0.1 stellar contract build` (stellar 30.0.1, rustc 1.97.1) on this
branch gives the same sha256 values as `FREEZE-NOTE.md`:

```
nectar_pool                 51b9b60df53acba4413fa7487d36a1e4675100c48d4db8110ca11bac7800fccc
operator_registry           30db892ffd12b4a69997b5424fc042611b22d48aab69d90f194eaf3b491ad6c8
timelock                    c4d3f328b335b22a47ae212140a5bdc0a8a24e561c13a04bcd303b0cf6b9c4ec
blend_supply_adapter        11ed49d07cd7efa6f1d29456a02eb97071db7b1734dd0e877edf0c38613d5b13
blend_liquidation_executor  aebde55d88b300c7fcc2b7ff25dcc22445f375d1c6f16b23510b9bbf232d3e9a
```

`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test --all`
all pass.
