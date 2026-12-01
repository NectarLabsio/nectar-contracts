# Nectar v2 invariants

Each invariant names the tests that enforce it. File shorthand:

- **pool**: `contracts/nectar-pool/src/test.rs`
- **props**: `contracts/nectar-pool/src/props.rs` (proptest, 2,000 cases each)
- **math**: unit tests in `contracts/nectar-pool/src/math.rs`
- **fuzz**: `fuzz_stateful_invariants` in pool: seeded random sequences against a live pool, checked after every step
- **registry**, **timelock**, **adapter**, **executor**: each contract's `src/test.rs`
- **harness**: `harness/blend/src/tests.rs`, against the real Blend v2.0.0 WASM

Run the deep fuzz locally with `NECTAR_FUZZ_SEEDS=300 NECTAR_FUZZ_STEPS=150 cargo test -p nectar-pool fuzz_stateful`. CI runs 12 seeds × 120 steps.

## Solvency and accounting (NectarPool)

| ID | Invariant | Enforced by |
|---|---|---|
| INV-1 | **Solvency.** cash + adapter principal ≥ A_s + A_j + fees + prepaid premiums (`obligations()`). | fuzz (every step); pool `harvest_books_only_what_arrives`, `adapter_loss_write_down_hits_junior_first`, `withdrawal_pulls_repay_principal_first_and_excess_waits_for_harvest`, `fees_and_prepaid_are_never_lent_out`; harness both scenarios |
| INV-2 | Adapter yield received but not yet booked is held in cash. | fuzz; pool `withdrawal_pulls_repay_principal_first_and_excess_waits_for_harvest` |
| INV-3 | Tranche assets and shares, fees and prepaid premiums are never negative. | fuzz; props `sequential_exits_stay_non_negative` |
| INV-4 | **Share conservation.** The holders' shares in a tranche sum to that tranche's supply, and this survives epoch resets after a wipeout. | fuzz; pool `new_junior_after_wipeout_is_not_diluted_by_dead_shares` |
| INV-5 | **Claims ≤ assets.** Every holder redeeming at once is covered. | fuzz; props `combined_claims_are_solvent`; math `user_conversions_are_solvent_and_non_profitable` |
| INV-6 | An honest adapter always holds at least the principal it owes. | fuzz |
| INV-7 | **Exit liveness.** With no committed lines, every holder can fully redeem after the cooldown. Rounding dust never blocks an exit. | fuzz (final full exit); pool `last_junior_can_exit_past_orphaned_senior_dust` |

## Share math

| ID | Invariant | Enforced by |
|---|---|---|
| INV-S1 | Deposit then redeem never returns more than was paid. | props `deposit_redeem_never_profits`; math `round_trip_never_profits` |
| INV-S2 | Mint then withdraw burns at least the shares minted. | props `mint_withdraw_never_profits`; pool `mint_withdraw_round_trip_never_profits`, `mint_and_withdraw_round_up_at_non_unit_price` |
| INV-S3 | A donation can't move the share price enough to steal from the next depositor (virtual offset 10^6). | pool `donation_does_not_move_share_price` |
| INV-S4 | `mul_div` is exact for both rounding directions and fails on overflow instead of wrapping. | props `mul_div_exact`; math `overflow_is_an_error_not_a_wrap`, `ceil_and_floor_differ_only_on_remainder` |
| INV-S5 | Previews match execution. | pool `senior_previews_match_execution` |

## Income and losses

| ID | Invariant | Enforced by |
|---|---|---|
| INV-W1 | The waterfall distributes exactly the gross amount, and no part is negative. | props `waterfall_conserves_and_weights`; harness `house_line_liquidation_end_to_end_on_real_blend` (senior + junior + fee + keeper = profit) |
| INV-W2 | Fee and keeper are exactly floor(gross × bps) and capped by immutable ceilings. With no eligible depositor, the net goes to the protocol and is never stranded. | props `waterfall_conserves_and_weights`; pool `fee_config_ceilings_enforced`, `income_into_empty_pool_goes_to_protocol` |
| INV-W3 | Junior earns at least senior's per-dollar return (±1 unit) on Base, Premium and Discount income. A Boost pays senior only. | props `waterfall_conserves_and_weights`; pool `premium_waterfall_weights_junior_and_accrues_fee` |
| INV-L1 | Losses hit junior first, then senior, and are fully accounted (junior + senior + uncovered = loss). | props `loss_is_junior_first`; pool `losses_hit_junior_first_then_senior`, `adapter_loss_write_down_hits_junior_first` |

## Commitment lines and execution

| ID | Invariant | Enforced by |
|---|---|---|
| INV-E1 | **Atomic settlement.** After `execute`, pool cash ≥ cash before (principal back, checked by balance delta only). Otherwise the whole transaction reverts. | pool `executor_returning_less_reverts_everything`, `break_even_execution_is_allowed`; harness end to end |
| INV-E2 | An executor can't re-enter the pool. | pool `executor_cannot_reenter_the_pool` |
| INV-E3 | Execution requires: not paused, line active and unexpired, premium funded or within grace, within the caps, breaker clear with a fresh and consistent price, and an active operator with auth. | pool `execution_guards`, `expired_line_refuses_and_anyone_can_close_it`, `premiums_stream_into_income_with_grace`, `execute_requires_operator_auth` |
| INV-E4 | Committed notional ≤ capacity_bps × (A_s + A_j) and ≤ the collateral cap. Junior covers committed notional, both when lines are created and when juniors exit. | pool `capacity_rules_on_line_creation`, `committed_lines_hold_junior_coverage` |
| INV-E5 | Prepaid premiums sit outside the tranches until earned. Closing a line refunds the unearned part to the payer. | pool `closing_refunds_unearned_premium_to_payer`, `premiums_stream_into_income_with_grace` |
| INV-E6 | The executor ends every run holding no USDC, no collateral and no Blend position. | executor `full_fill_sells_collateral_and_returns_everything_with_real_auth`; harness end to end |
| INV-E7 | Collateral is never sold below the Reflector value × (1 − max slippage), and never on a stale price. | executor `swap_below_oracle_floor_reverts`, `stale_or_missing_oracle_reverts` |

## Circuit breaker

| ID | Invariant | Enforced by |
|---|---|---|
| INV-B1 | Anyone can trip the breaker on objective conditions only (stale or invalid price, or feed deviation > threshold). | pool `stale_price_trips_by_anyone_at_the_boundary`, `deviation_trips_above_threshold_only`, `healthy_feeds_cannot_be_tripped_and_price_is_usable` |
| INV-B2 | Only the guardian or admin can clear it, and only once the condition has cleared. | pool `clear_requires_guardian_or_admin_and_healthy_condition` |
| INV-B3 | Pause and breaker never block withdrawals. | pool `pause_blocks_deposits_but_never_withdrawals`, `breaker_does_not_block_withdrawals`, `supply_blocked_while_paused_but_recall_is_not` |

## Yield adapter

| ID | Invariant | Enforced by |
|---|---|---|
| INV-A1 | The pool never trusts adapter return values. Short-paying, lying or reverting adapters can't make the pool pay out of nothing or panic. | pool `short_paying_adapter_cannot_make_pool_pay_from_nothing`, `lying_adapter_that_pays_nothing_is_illiquid`, `reverting_adapter_becomes_illiquid_not_a_panic`, `harvest_ignores_an_adapter_that_claims_but_does_not_pay` |
| INV-A2 | Supply keeps the cash buffer and never lends out fees, prepaid premiums or unbooked yield. | pool `supply_to_adapter_keeps_the_buffer`, `fees_and_prepaid_are_never_lent_out` |
| INV-A3 | Adapter funds only ever go back to the pool. Only the pool can move them. | adapter `funds_only_go_to_the_pool`, `pool_auth_required` |
| INV-A4 | Supply refused at ≥ 95% Blend utilization, on a disabled reserve, or above the cap. Withdrawals are bounded by Blend liquidity instead of reverting. | adapter `utilization_guard_blocks_supply_at_95_percent`, `cap_enforced_on_supply`, `disabled_reserve_and_bad_amounts`, `withdrawals_bounded_by_blend_liquidity`; harness `supply_adapter_earns_and_exits_on_real_blend` |

## Operators and governance

| ID | Invariant | Enforced by |
|---|---|---|
| INV-R1 | A bond is only ever refunded to its own operator, in full, after unbonding. Deactivation never traps it. | registry `register_and_full_bond_lifecycle`, `guardian_deactivation_blocks_execution_but_never_traps_bond` |
| INV-R2 | Only the pool records execution telemetry. | registry `telemetry_is_pool_only`, `telemetry_without_pool_auth_fails` |
| INV-G1 | Parameter changes wait ≥ 48 h; upgrades and admin handover wait ≥ 7 days. The floors can't be lowered. | timelock `queued_call_executes_after_delay_without_any_signature`, `upgrade_calls_wait_seven_days`, `delays_change_only_through_the_timelock_and_respect_floors`, `constructor_rejects_short_delays`, `admin_rotation_goes_through_the_timelock`, `target_role_rotation_through_the_timelock` |
| INV-G2 | The admin multisig can't bypass the Timelock. A queued call runs at most once and expires after the grace window. | timelock `admin_cannot_bypass_the_timelock`, `failing_target_call_reverts_and_keeps_the_operation`, `operations_expire_after_grace` |
| INV-G3 | Every contract's `upgrade` is admin-gated (admin = Timelock in production). | pool and registry `upgrade_requires_admin` |
| INV-G4 | Parameters and roles change only by the admin. `set_config` re-checks every ceiling and can't change `usdc`, `admin` or `guardian`. After rotation, the old admin or guardian has no power. | pool `set_config_is_admin_only_and_bounded`, `role_rotation_moves_power`; registry `role_rotation_is_admin_only`; adapter and executor `admin_rotation_is_admin_only`; timelock `target_role_rotation_through_the_timelock` |

## Findings from this suite

- **Fixed (#11):** after every senior had exited, rounding could leave a few units of senior assets with zero senior shares. The junior ratio check still demanded cover for that unowned dust, which blocked the last junior from ever exiting. The stateful fuzz found it (seed 0: 128,749 units). The ratio now applies only while senior shares exist. Regression test: `last_junior_can_exit_past_orphaned_senior_dust`.
- **Fixed (#4):** a premium line that had never been funded could execute. Found while writing the line tests.
- **Fixed (#3):** offset-only exits were insolvent below a share price of 1, and dead shares diluted new depositors after a wipeout. Fixed with pool-favourable exit rounding and tranche epochs.
