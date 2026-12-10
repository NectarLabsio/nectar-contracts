# Nectar v2 — Threat model

This document has four parts:

- A STRIDE analysis of the five launch contracts (§2).
- A scenario register in the format Audit Bank asked for (§3). Each scenario is written out with actor, preconditions, steps, failure path, impact, likelihood, detection, alert threshold, response, and mitigation linked to tests.
- The monitoring and response plan (§4).
- The self-identified issue list (§5).

Behaviour is specified in [SPEC.md](./SPEC.md), and invariant IDs (INV-*) refer to [INVARIANTS.md](./INVARIANTS.md).

## 1. Assets, actors and trust boundaries

**Assets at risk:** depositor USDC held by NectarPool; USDC supplied to Blend through the adapter (≤ 50% of pool assets); USDC on loan to the executor during `execute` (≤ `per_exec_cap`, $5K at launch); operator bonds held by OperatorRegistry; protocol fees and prepaid premiums held by the pool.

| Actor | Trust | Powers |
|---|---|---|
| Depositor | Untrusted | Deposit and withdraw their own position |
| Operator (keeper) | Untrusted, bonded | Call `execute` on active lines with chosen `params` |
| Anyone | Untrusted | Trip the breaker, `supply_to_adapter`, `harvest`, `accrue_premium`, close expired lines, `Timelock.execute` once ready |
| Admin | Trusted but delayed | 3-of-5 multisig, acts only through the Timelock (48h; 7 days for upgrades, admin handover and fund-moving config: `set_admin`, `set_delays`, `set_adapter`, `set_config`, `write_down_adapter`) |
| Guardian | Trusted, limited | 2-of-3 multisig: pause and unpause, clear the breaker, recall adapter funds, deactivate operators. Can't move funds anywhere except back into the pool |
| Premium payer | Untrusted | Fund a line's premium |
| Executor, adapter | Untrusted modules | Code the pool calls. The pool checks results only by its own balance |
| Reflector | External, semi-trusted | Price feeds. Two independent feeds cross-check each other |
| Blend, Soroswap | External | Liquidation auctions, lending, swaps |

Trust boundaries: depositor → pool; pool → adapter → Blend; pool → executor → Blend and Soroswap; pool and executor → Reflector; admin → Timelock → all contracts; pool → registry.

## 2. STRIDE

| Category | Threat | Where | Control | Tests |
|---|---|---|---|---|
| **S**poofing | Acting for another depositor | pool deposit/withdraw | `require_auth` on `from`/`owner`; receiver is always the caller | `deposit_and_withdraw_require_owner_auth` |
| S | Fake operator calls `execute` | pool | `operator.require_auth()` + `registry.is_active` | `execute_requires_operator_auth`, `execution_guards` |
| S | Someone other than the pool records telemetry, or drives the adapter or executor | registry, adapter, executor | `pool.require_auth()` | `telemetry_is_pool_only`, `pool_auth_required`, `only_the_pool_can_run` |
| S | Bypassing the Timelock with the admin key | all | The admin of each contract is the Timelock address | `admin_cannot_bypass_the_timelock` |
| **T**ampering | Donation moves the share price | pool | Internal `A` ledger + virtual offset | `donation_does_not_move_share_price` |
| T | Adapter or executor lies about amounts | pool | Balance-delta checks only | `short_paying_adapter_cannot_make_pool_pay_from_nothing`, `executor_returning_less_reverts_everything`, `harvest_ignores_an_adapter_that_claims_but_does_not_pay` |
| T | Manipulated price used for settlement | pool, executor | Two-feed deviation check, staleness, Reflector minimum swap output | `deviation_trips_above_threshold_only`, `swap_below_oracle_floor_reverts` |
| T | Malicious parameter or upgrade | all | Timelock delays, immutable ceilings | `fee_config_ceilings_enforced`, `upgrade_calls_wait_seven_days` |
| **R**epudiation | Untraceable admin or operator actions | all | Events for every state change (SPEC §7); Timelock `Queued`/`Executed`/`Cancelled` | `events_emitted` |
| **I**nformation disclosure | — | — | All state is public by design; no secrets on-chain | — |
| **D**enial of service | Breaker griefing | pool | Trips need an objective on-chain condition; only executions pause | `healthy_feeds_cannot_be_tripped_and_price_is_usable` |
| D | Withdrawals blocked by pause, breaker or admin | pool | Withdrawals check neither | `pause_blocks_deposits_but_never_withdrawals`, `breaker_does_not_block_withdrawals` |
| D | Reverting adapter bricks withdrawals | pool | try-call; treated as illiquid | `reverting_adapter_becomes_illiquid_not_a_panic` |
| D | Rounding dust traps the last exit | pool | Junior ratio applies only while senior shares exist | `last_junior_can_exit_past_orphaned_senior_dust` |
| D | Storage archival | all | TTL extended on every entrypoint | §3 TS-15 |
| D | Operator bond trapped by deactivation | registry | Exit works from Deactivated | `guardian_deactivation_blocks_execution_but_never_traps_bond` |
| **E**levation of privilege | Executor re-enters the pool mid-execution | pool | Soroban re-entry ban + `Lock` | `executor_cannot_reenter_the_pool` |
| E | Guardian moves funds | pool | Guardian functions can only pause or send funds back to the pool | `set_paused_requires_guardian_auth`, `recall_and_adapter_switch` |
| E | Adapter sends funds elsewhere | adapter | `to` must equal the pool | `funds_only_go_to_the_pool` |
| E | Timelock floors lowered | timelock | Floors enforced in `set_delays`, including when called on itself | `delays_change_only_through_the_timelock_and_respect_floors` |

## 3. Scenario register

Likelihood scale: **Low** (needs a key compromise or a bug in an audited dependency), **Medium** (plausible market condition), **High** (expected during normal operation).

### TS-01 — Executor returns less than it drew
- **Actor:** a malicious or buggy executor, or an operator passing bad `params`.
- **Preconditions:** an active line pointing at the executor.
- **Steps:** an operator calls `execute`; the executor keeps part of the USDC, or the fill loses money.
- **Failure path:** `cash_after < cash_before`, so `NotProfitable` reverts the whole transaction, including the transfer to the executor.
- **Impact:** none to depositors. If the check had a bug, the worst case is `per_exec_cap` ($5K) per transaction, and `notional_cap` ($25K) per line.
- **Likelihood:** Medium for attempts, Low for loss.
- **Detection:** failed `execute` transactions; `Executed.profit` is never negative.
- **Alert threshold:** any pool cash drop not explained by a `Withdraw` or `AdapterSupplied` event.
- **Response:** guardian pauses; admin queues `update_line` to deactivate the line.
- **Mitigation and tests:** INV-E1. `executor_returning_less_reverts_everything`, `break_even_execution_is_allowed`; harness `house_line_liquidation_end_to_end_on_real_blend`.

### TS-02 — Executor reports a fake escrow receipt
- **Out of launch scope.** `Mode::Hold` returns `ModeNotSupported` (`invalid_line_params_rejected`). RedemptionEscrow ships later with its own audit. Planned control: the core verifies the escrow's balance delta and marks escrow at the lower of cost and haircutted oracle value.

### TS-03 — Oracle manipulation to justify a bad fill (YieldBlox pattern)
- **Actor:** an attacker who moves the Stellar DEX price.
- **Preconditions:** a thin DEX market for the collateral.
- **Steps:** push the DEX price away from the CEX price so a fill or swap settles at a manipulated value.
- **Failure path:**
  - The pool's `checked_price` needs both feeds fresh and within `max_deviation_bps` (5%), else `OracleUnavailable`.
  - Anyone can call `trip_deviation`.
  - The executor's swap needs `min_out` from Reflector, else Soroswap reverts.
- **Impact:** availability only (executions pause). Price exposure per swap is bounded by `max_slippage_bps`.
- **Likelihood:** Medium.
- **Detection:** `BreakerTripped` events; spread between the two feeds.
- **Alert threshold:** spread above 3%, or any trip.
- **Response:** investigate; guardian clears once the condition is Healthy.
- **Mitigation and tests:** INV-B1, INV-E7. `deviation_trips_above_threshold_only`, `deviation_normalises_feed_decimals`, `swap_below_oracle_floor_reverts`.

### TS-04 — Stale Reflector feed
- **Actor:** none (an outage), or an attacker exploiting stale prices.
- **Preconditions:** the feed stops updating.
- **Steps:** execute against an outdated price.
- **Failure path:** `checked_price` refuses quotes older than `max_staleness_secs` (600 s); anyone can call `trip_stale`; the executor refuses quotes older than its own route limit.
- **Impact:** availability only.
- **Likelihood:** Medium.
- **Detection:** feed age.
- **Alert threshold:** age above 450 s.
- **Response:** wait for the feed; guardian clears.
- **Mitigation and tests:** `stale_price_trips_by_anyone_at_the_boundary`, `missing_or_non_positive_price_counts_as_stale`, `stale_dex_feed_blocks_settlement_price`, `stale_or_missing_oracle_reverts`.

### TS-05 — Breaker griefing
- **Actor:** an attacker who repeatedly forces a deviation.
- **Preconditions:** a manipulable DEX market.
- **Steps:** create a deviation, trip, repeat.
- **Failure path:** the trip needs a real on-chain condition; the guardian clears only when Healthy.
- **Impact:** executions pause, so liquidation income is missed. No loss to funds; withdrawals unaffected.
- **Likelihood:** Medium.
- **Detection:** trip frequency.
- **Alert threshold:** more than 3 trips in 24h.
- **Response:** raise `max_deviation_bps` or disable the DEX feed for that collateral through the Timelock.
- **Mitigation and tests:** `healthy_feeds_cannot_be_tripped_and_price_is_usable`, `breaker_does_not_block_withdrawals`.

### TS-06 — Adapter impairment (Blend bad debt or a manipulated b-rate)
- **Actor:** Blend market conditions, or a Blend exploit.
- **Preconditions:** principal supplied to Blend.
- **Steps:** Blend loses value, or reports a balance it can't pay.
- **Failure path:**
  - The pool books adapter yield only when cash arrives.
  - Settlement and withdrawals use cash.
  - The admin writes down the loss, which hits junior first.
- **Impact:** at most the adapter principal, capped at 50% of pool assets, absorbed by junior first.
- **Likelihood:** Low.
- **Detection:** Blend b-rate, utilization, `LossRealized` events.
- **Alert threshold:** b-rate falls, or utilization above 95%.
- **Response:** guardian `recall_from_adapter`; admin `write_down_adapter`.
- **Mitigation and tests:** INV-A1, INV-L1. `adapter_loss_write_down_hits_junior_first`, `harvest_ignores_an_adapter_that_claims_but_does_not_pay`.

### TS-07 — Withdrawals blocked by high Blend utilization
- **Actor:** Blend borrowers.
- **Preconditions:** most pool cash supplied to Blend; Blend utilization near 100%.
- **Steps:** a depositor withdraws more than the pool's cash.
- **Failure path:** the adapter pays what Blend allows; anything still short reverts with `Illiquid`. Nothing is lost, and the depositor retries later.
- **Impact:** delayed withdrawals. A 20% cash buffer stays in the pool.
- **Likelihood:** Medium.
- **Detection:** buffer ratio; failed withdrawals.
- **Alert threshold:** buffer below 10% of tranche assets.
- **Response:** guardian recalls from the adapter when Blend has liquidity; stop supplying.
- **Mitigation and tests:** INV-A2, INV-A4. `supply_to_adapter_keeps_the_buffer`, `withdrawals_bounded_by_blend_liquidity`, `no_adapter_shortfall_is_illiquid`.

### TS-08 — Junior withdraws first-loss cover
- **Actor:** junior depositors.
- **Preconditions:** senior deposits or committed lines outstanding.
- **Steps:** juniors exit ahead of an expected loss.
- **Failure path:** a junior exit must leave A_j ≥ 10% of committed notional and ≥ 10% of senior assets, else `JuniorCoverageBreached`.
- **Impact:** none beyond the configured cover ratio.
- **Likelihood:** High (expected behaviour).
- **Detection:** coverage ratio.
- **Alert threshold:** coverage below 12%.
- **Response:** pause new senior deposits by lowering the cap through the Timelock.
- **Mitigation and tests:** INV-E4. `junior_withdraw_respects_senior_ratio`, `committed_lines_hold_junior_coverage`, `senior_requires_junior_cover`.

### TS-09 — Admin key compromise or a malicious timelocked change
- **Actor:** whoever controls 3 of the 5 admin keys.
- **Preconditions:** keys compromised.
- **Steps:** queue a harmful change (new adapter, bad line, malicious upgrade, fee increase).
- **Failure path:**
  - Changes wait 48h publicly. Upgrades and every call that can move or freeze funds (`set_admin`, `set_delays`, `set_adapter`, `set_config`, `write_down_adapter`) wait 7 days. Before the pre-deploy audit, `set_config(buffer 0)` + `set_adapter(evil)` could drain the pool after 48h; fixed in audit-freeze-v2.1.
  - Fees are capped by immutable ceilings.
  - Depositors can withdraw during the delay; the guardian can pause meanwhile.
  - Any remaining admin can cancel.
- **Impact:** bounded by depositor reaction time. After the delay, an upgrade could take any funds still in the pool.
- **Likelihood:** Low.
- **Detection:** `Queued` events.
- **Alert threshold:** any `Queued` event, paged immediately.
- **Response:** verify with signers; `cancel`; announce; guardian pauses.
- **Mitigation and tests:** INV-G1, INV-G2. `admin_cannot_bypass_the_timelock`, `upgrade_calls_wait_seven_days`, `queue_and_cancel_are_admin_only`.

### TS-10 — Guardian compromise
- **Actor:** whoever controls 2 of the 3 guardian keys.
- **Steps:** pause, recall the adapter, deactivate operators, clear the breaker.
- **Failure path:**
  - The guardian can't move funds anywhere except back into the pool, and can't block withdrawals.
  - Clearing the breaker only works when Healthy.
- **Impact:** availability only.
- **Likelihood:** Low.
- **Detection:** `PausedSet` and `StatusChanged` events.
- **Alert threshold:** any such event.
- **Response:** admin rotates the guardian through the Timelock.
- **Mitigation and tests:** INV-B2, INV-B3. `set_paused_requires_guardian_auth`, `clear_requires_guardian_or_admin_and_healthy_condition`.

### TS-11 — First-depositor inflation or rounding drift
- **Actor:** the first depositor, or a repeated small-transaction attacker.
- **Steps:** donate to inflate the price; round-trip to extract rounding.
- **Failure path:**
  - The internal ledger ignores donations.
  - The 10^6 virtual offset applies.
  - Every exit rounds in the pool's favour.
- **Impact:** at most rounding dust, which stays in the pool.
- **Likelihood:** Medium for attempts, Low for profit.
- **Detection:** share-price jumps.
- **Alert threshold:** price moves more than 1% without an `Income` or `LossRealized` event.
- **Response:** investigate.
- **Mitigation and tests:** INV-S1–S3. Property tests `deposit_redeem_never_profits`, `mint_withdraw_never_profits`, `combined_claims_are_solvent`; `donation_does_not_move_share_price`; the stateful fuzz.

### TS-12 — Premium payer stops paying
- **Actor:** the payer.
- **Steps:** don't refund the prepaid premium.
- **Failure path:** the line keeps executing only within the grace period after running out; a line that was never funded can't execute.
- **Impact:** lost premium income only.
- **Likelihood:** Medium.
- **Detection:** prepaid runway.
- **Alert threshold:** runway below 7 days.
- **Response:** contact the payer; close the line.
- **Mitigation and tests:** INV-E5. `premiums_stream_into_income_with_grace`, `closing_refunds_unearned_premium_to_payer`.

### TS-13 — Operator extracts value within the minimum-output bound
- **Actor:** an operator, or a searcher sandwiching the swap.
- **Steps:**
  - Pick `fill_pct` or timing that favours themselves.
  - Sandwich the Soroswap leg down to `min_out`.
- **Failure path:**
  - Swap output ≥ Reflector value × (1 − `max_slippage_bps`).
  - The pool requires profit ≥ 0.
  - The only operator payout is the keeper share.
- **Impact:** lost profit, up to `max_slippage_bps` of the collateral value per execution.
- **Likelihood:** Medium.
- **Detection:** realized discount compared with Blend's auction discount.
- **Alert threshold:** an operator's median profit below 50% of the pool median.
- **Response:** guardian deactivates the operator; tighten `max_slippage_bps`.
- **Mitigation and tests:** `swap_below_oracle_floor_reverts`, `partial_fill_scales_lot_and_bid`.

### TS-14 — Thin DEX liquidity leaves bad debt unfilled
- **Actor:** market conditions.
- **Steps:** a liquidation needs a swap larger than DEX depth.
- **Failure path:** `min_out` fails, so the transaction reverts and the pool is unaffected.
- **Impact:** availability only (Blend bad debt stays unfilled by Nectar).
- **Likelihood:** Medium.
- **Detection:** revert rate.
- **Alert threshold:** more than 3 reverted executions in an hour.
- **Response:** lower `per_exec_cap`; add a route.
- **Mitigation and tests:** `swap_below_oracle_floor_reverts`.

### TS-15 — TTL archival of pool, operator or user entries
- **Actor:** time.
- **Steps:** an entry isn't touched long enough to be archived.
- **Failure path:**
  - Every public entrypoint extends the instance TTL (about 30 days) and the persistent entries it touches (about 180 days).
  - An archived entry can be restored by anyone with `RestoreFootprint`; Soroban keeps archived state, it doesn't delete it.
- **Impact:** temporary unavailability.
- **Likelihood:** Low.
- **Detection:** TTL monitor on instance and position keys.
- **Alert threshold:** under 14 days left.
- **Response:** extend TTL; restore runbook.
- **Mitigation and tests:** TTL bumps in `storage.rs`. The fuzz runs many cycles of time advance.

### TS-16 — Per-wallet limits evaded with many wallets
- **Actor:** a large depositor.
- **Steps:** split deposits across addresses.
- **Failure path:** the senior tranche cap ($50K) bounds the total. The daily limit is a rate control, not a security boundary.
- **Impact:** faster fill of the cap.
- **Likelihood:** High.
- **Detection:** clustering of deposits.
- **Alert threshold:** none (informational).
- **Response:** none needed.
- **Mitigation and tests:** `senior_cap_enforced`, `daily_limit_rolls_after_24h`.

### TS-17 — Malicious contract upgrade
- **Actor:** compromised admin (see TS-09), or a buggy new WASM.
- **Steps:** queue `upgrade(hash)`.
- **Failure path:** the 7-day delay, the public WASM hash, and depositors' ability to exit; cancel.
- **Impact:** as TS-09.
- **Likelihood:** Low.
- **Detection:** a `Queued` event with func `upgrade`.
- **Alert threshold:** any.
- **Response:** verify the hash builds from a tagged commit; cancel otherwise.
- **Mitigation and tests:** `upgrade_calls_wait_seven_days`, `upgrade_requires_admin` (pool, registry). ADR 0004 D5 commits to publishing a plan to make the contracts immutable.

### TS-18 — Malicious route or Blend pool configured on the executor
- **Actor:** compromised admin.
- **Steps:** set a route `router` that steals collateral, or allow-list a fake Blend pool.
- **Failure path:**
  - Route and pool changes go through the 48h Timelock.
  - Even with a malicious router, the pool's cash check reverts any execution that loses principal.
- **Impact:** at most a loss of profit; principal is protected by INV-E1.
- **Likelihood:** Low.
- **Detection:** `Queued` events targeting the executor.
- **Alert threshold:** any.
- **Response:** cancel.
- **Mitigation and tests:** `route_and_pool_admin_bounds`, `only_allow_listed_pools_and_routed_collateral`.

## 4. Monitoring and response

**Pipeline:** an indexer (Railway, Postgres) reads contract events and Reflector prices. A public dashboard shows TVL, per-source yield, coverage and buffer. Alerts go to the on-call channel.

| Signal | Threshold | Severity |
|---|---|---|
| `LossRealized` | any | Page |
| `BreakerTripped` | any | Page |
| Timelock `Queued` | any | Page |
| Pool cash drop not explained by events | any | Page |
| Junior coverage | < 12% | Page |
| Cash buffer | < 10% of tranche assets | Warn |
| Reflector feed age | > 450 s | Warn |
| Feed spread | > 3% | Warn |
| Failed executions | > 3 per hour | Warn |
| Keeper uptime | < 99% over 24h | Warn |
| TTL remaining | < 14 days | Warn |

**Runbooks** (owner and backup listed in nectar-ops):
1. Guardian pause.
2. Adapter recall.
3. Operator deactivation.
4. Cancelling a queued Timelock action.
5. Breaker clear after recovery.
6. TTL restore.
7. Write-down after an adapter loss.

## 5. Self-identified issues and limitations

| # | Item | Severity | Status |
|---|---|---|---|
| 1 | Last junior could not exit when rounding left senior assets with zero senior shares | Medium (liveness) | Fixed in #11; regression test |
| 2 | A premium line that had never been funded could execute | Medium | Fixed in #4 |
| 3 | Offset-only exits were insolvent below a share price of 1; dead shares diluted new depositors after a wipeout | High | Fixed in #3 (pool-favourable exits, epochs) |
| 4 | No withdrawal queue: when cash and the adapter are short, withdrawals revert with `Illiquid` | Design limitation | Disclosed; 20% buffer; guardian recall |
| 5 | Upgradeable contracts | Design limitation | 7-day Timelock; immutability plan (ADR 0004 D5) |
| 6 | Per-address daily limit is evadable with many wallets | Informational | Tranche cap is the real bound (TS-16) |
| 7 | USDC sent directly to the pool is not booked; it stays as surplus cash | Informational | By design (it can't move the share price) |
| 8 | Reflector timestamps in the future count as fresh | Informational | Reflector rounds to its resolution; deviation check still applies |
| 9 | Admin can set an adapter or executor; a malicious module is bounded but not impossible | Design limitation | `set_adapter` and `set_config` wait 7 days (v2.1; before, 48h allowed a full drain); executors: 48h `create_line`, atomic balance check, `per_exec_cap`. The adapter cap is enforced by the adapter itself, so it does not bound a malicious adapter |
| 11 | No setter for pool parameters or roles after deploy: SPEC promised Timelock-delayed changes, but only `upgrade` could change them | Medium | Fixed in #32: `set_config` (ceilings re-checked, `usdc`/roles fixed), `set_guardian` (48h), `set_admin` (7-day delay) |
| 10 | Executor `min_out` divided before multiplying and used an unchecked `10^x` (Scout) | Low | Fixed in #13: multiply first, single division, checked exponents |
