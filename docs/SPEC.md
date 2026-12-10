# Nectar v2 — Contract specification

This is the specification the five launch contracts implement. Each invariant is mapped to its tests in [INVARIANTS.md](./INVARIANTS.md). Threats and responses are in [THREAT_MODEL.md](./THREAT_MODEL.md), and what is in and out of the audit is in [AUDIT-SCOPE.md](./AUDIT-SCOPE.md).

Toolchain: soroban-sdk `=30.0.0` (Protocol 30), Rust 1.97, target `wasm32v1-none`. USDC uses 7 decimals. Every amount is an `i128` in token base units. Basis points (bps) are out of 10,000.

## 1. What the system does

Depositors put USDC into **NectarPool** as one of two classes:

- **Junior** takes losses first and earns a weighted share of risk income.
- **Senior** is protected by junior capital and earns the rest.

Idle cash can be lent to Blend through **BlendSupplyAdapter**. The pool commits capital to liquidations through **commitment lines**. A bonded operator, registered in **OperatorRegistry**, calls `execute`. The pool lends USDC to an allow-listed executor, **BlendLiquidationExecutor**, for the length of one transaction, and requires at least that much back before the call returns. **Timelock** is the admin of every contract, so every parameter change and upgrade is public and delayed.

Design rules the code enforces:

1. The core trusts only its own token balance. Return values from modules (adapter, executor, oracle) are never trusted for settlement.
2. Keepers never hold pool funds. Capital is lent and returned inside one transaction.
3. Losses hit junior first.
4. Pause and the circuit breaker never block withdrawals.
5. Every fee and limit has an immutable ceiling in code.

## 2. NectarPool

### 2.1 State

| Item | Storage | Notes |
|---|---|---|
| `Config` | instance | usdc, admin, guardian, caps, limits, fees, `junior_weight`, `capacity_bps`, `premium_grace_secs`, `adapter_buffer_bps`; validated against ceilings (§2.9) |
| Tranche state ×2 | instance | `assets`, `shares`, `epoch` per tranche |
| Position (tranche, owner) | persistent | `shares`, `epoch`, `last_deposit` (cooldown), daily window (senior) |
| `FeesAccrued`, `PrepaidTotal`, `AdapterPrincipal`, `AdapterYieldCash`, `CommittedTotal` | instance | Buckets held outside the tranches |
| Lines, collateral configs, collateral caps and exposure, breaker flags | persistent | |
| `Lock` | instance | Reentrancy flag held while `execute` is running |

TTL is extended on every public entrypoint: instance by about 30 days, and touched persistent entries by about 180 days.

### 2.2 Accounting identity

`A_s + A_j + fees + prepaid ≤ cash + adapter_principal` (INV-1). `obligations()` returns the left-hand side. `cash` is the pool's USDC balance. USDC sent directly to the pool is not booked anywhere: it stays as surplus cash and can't move the share price.

### 2.3 Share math (`math.rs`)

Each tranche keeps its own `A` (assets) and `S` (shares), with a virtual offset `V = 10^6`.

| Operation | Formula | Rounding |
|---|---|---|
| deposit (assets → shares) | `x·(S+V)/(A+V)` | floor |
| mint (shares → assets owed) | `sh·(A+V)/(S+V)` | ceil |
| redeem (shares → assets) | min(offset formula, `sh·A/S`) | floor |
| withdraw (assets → shares burned) | max(offset formula, `x·S/A`) | ceil |

The exit side takes the pool-favourable of the offset formula and exact pro rata, so the sum of all claims never exceeds `A`, even when the share price is below 1 (INV-5). `mul_div` uses `u128`-safe checked arithmetic and returns `MathOverflow` instead of wrapping.

**Epochs.** When a tranche's `A` reaches 0 while shares are outstanding, the tranche's `epoch` increments and its `shares` reset to 0 (`TrancheReset` event). A position from an older epoch reads as 0 shares, so dead shares can't dilute new depositors.

### 2.4 Deposits and withdrawals

Senior entrypoints follow SEP-56 names: `deposit`, `mint`, `withdraw`, `redeem`, `total_assets`, `total_supply`, `balance`, `convert_to_*`, `preview_*`, `max_withdraw`. The junior equivalents are prefixed `junior_`. The receiver is always the caller, and shares can't be transferred.

| Rule | Senior | Junior |
|---|---|---|
| Auth | `from` / `owner` | same |
| Tranche cap | `senior_cap` (0 = none) | `junior_cap` |
| Per-address 24h limit | `senior_daily_limit`, fixed window | — |
| Cooldown before exit | `cooldown_secs` since last deposit (≤ 7 days) | same |
| Entry cover | `A_j ≥ min_junior_ratio_bps × (A_s + x)` | — |
| Exit cover | — | after exit: `A_j ≥ min_coverage_bps × committed_total`, and, while senior shares exist, `A_j ≥ min_junior_ratio_bps × A_s` |
| Paused | deposits blocked | deposits blocked |

Withdrawals never check `paused` or the breaker. **Liquidity:** a withdrawal is paid from cash first. Any shortfall is pulled from the adapter with `withdraw_liquid(pool, shortfall)` and verified by the pool's balance delta. If cash is still short, the call reverts with `Illiquid`. There is no queue.

### 2.5 Income waterfall (`income.rs`)

`split(cfg, kind, gross, A_s, A_j)` is a pure function:

| Kind | Fee bps (ceiling) | Keeper bps (ceiling) | Junior weight |
|---|---|---|---|
| Base (adapter yield) | `fee_base_bps` (1,000) | 0 | 1 |
| Premium (line premiums) | `fee_premium_bps` (2,500) | 0 | `junior_weight` (1–5) |
| Discount (execution profit) | `fee_discount_bps` (2,000) | `keeper_bps` (2,500) | `junior_weight` |
| Boost (`add_profit`) | 0 | 0 | 0 (senior only) |

- `fee = floor(gross × fee_bps)` and `keeper = floor(gross × keeper_bps)`.
- `net = gross − fee − keeper`.
- `junior = floor(net × A_j·w / (A_s + A_j·w))` and `senior = net − junior`.
- If `A_s + A_j·w = 0`, the net goes to fees.
- The parts always sum to `gross` (INV-W1).

`fee_discount_bps + keeper_bps ≤ 10,000`. `add_profit` requires senior shares to exist.

### 2.6 Losses

`allocate_loss(amount, A_s, A_j)` takes `min(amount, A_j)` from junior, then the remainder up to `A_s` from senior. Anything beyond that is reported as `uncovered`. It emits `LossRealized(source, amount, junior_hit, senior_hit)`. The only loss source at launch is `write_down_adapter` (admin, ≤ principal).

### 2.7 Yield adapter (`adapter.rs`)

| Entrypoint | Auth | Behaviour |
|---|---|---|
| `set_adapter(Option<Address>)` | admin | Fails with `AdapterInUse` while principal or unbooked yield is non-zero |
| `supply_to_adapter(amount)` | anyone; not when paused | Keeps `adapter_buffer_bps × (A_s+A_j) + fees + prepaid + yield_cash` in cash, else `BufferBreached`. Transfers, calls `adapter.supply`, increases principal |
| `harvest()` | anyone | Asks the adapter for the reported gain; books only the balance delta it actually receives, plus held yield cash, as Base income |
| `recall_from_adapter(caller, amount)` | guardian or admin; works while paused | Pulls up to `amount`; repays principal first, excess becomes yield cash |
| `write_down_adapter(amount)` | admin | Reduces principal and applies a junior-first loss |
| `obligations()`, `adapter_position()` | view | |

Every pull goes through one routine: the pool calls `withdraw_liquid` inside a try-call, measures its own balance delta, and ignores the return value. A reverting adapter is treated as illiquid, not as a panic.

### 2.8 Commitment lines and execution (`lines.rs`)

`LineParams { market, collateral, executor, mode, notional_cap, per_exec_cap, haircut_bps, discount_floor_bps, premium_bps_per_year, payer: Option, expiry }`. Only `Mode::Atomic` is supported at launch. `Mode::Hold` returns `ModeNotSupported`.

| Entrypoint | Auth | Behaviour |
|---|---|---|
| `create_line(params)` / `update_line(id, params)` | admin (Timelock) | Validates params. Capacity rules: `committed_total ≤ capacity_bps × (A_s+A_j)`, per-collateral committed ≤ `CollateralCap` (default 0 = no lines), and `A_j ≥ min_coverage_bps × committed_total` |
| `fund_premium(from, id, amount)` | `from` | Adds to the line's prepaid premium and to `PrepaidTotal` |
| `accrue_premium(id)` | anyone | Streams earned premium per second into the Premium waterfall; records `exhausted_at` when prepaid reaches 0 |
| `close_line(caller, id)` | admin, or anyone after expiry | Accrues, refunds unearned premium to the payer, releases committed capacity |
| `execute(id, operator, amount, params)` | `operator` | See below |

A line may execute (`premium_ok`) when its premium rate is 0, or its prepaid premium is above 0, or it ran out within `premium_grace_secs`. A line that was never funded can't execute.

`execute` order:

1. Checks (in order): not paused, `Lock` not set, `amount > 0`, line exists, line active, not expired, premium OK, `amount ≤ per_exec_cap`, `used + amount ≤ notional_cap`, `oracle::checked_price(collateral)` (§2.9), `registry.is_active(operator)`.
2. `adapter::ensure_cash(amount)`, then snapshot `before = cash`.
3. Set `Lock`, transfer `amount` to `executor`, call `executor.run(pool, id, amount, params)`, clear `Lock`.
4. Require `cash_after ≥ before`, else `NotProfitable`. Any failure reverts the whole transaction.
5. `profit = cash_after − before`, applied as Discount income. The keeper share is transferred to `operator`; `registry.record_execution(operator, profit, latency)`; `Executed` event.

Soroban already forbids re-entry into a contract on the call stack. `Lock` is a second safeguard.

### 2.9 Oracle and circuit breaker (`oracle.rs`)

Two SEP-40 Reflector feeds, set with `set_oracles(Oracles{external, dex})` (admin):

- external CEX/DEX: `CAFJZQWSED6YAWZU3GWRTOCNPPCGBN32L7QV43XX5LZLFTK6JLN34DLN`, base USD
- Stellar DEX: `CALI2BYU2JE6WVRUFYTS6MSBNEHGJ35P4AVCZYF3B6QOE3QKOB2PLE6M`, base USDC

Both use 14 decimals and a 300 s resolution, with timestamps in seconds.

`set_collateral(collateral, CollateralConfig{external_asset, dex_feed: DexFeed::{Disabled|Asset}, max_deviation_bps ∈ [10, 5000], max_staleness_secs ∈ [60, 86400]})` (admin).

`condition(collateral)` returns:
- **Stale** if the external quote is missing, ≤ 0, its feed call fails, or it is older than `max_staleness_secs`; also if a configured DEX feed can't confirm it.
- **Deviated** if both quotes are fresh and `deviation_bps > max_deviation_bps`. Deviation is decimal-normalised, relative to the lower price, and rounded up.
- **Healthy** otherwise.

A timestamp in the future counts as fresh.

| Entrypoint | Auth | Behaviour |
|---|---|---|
| `trip_stale(c)` | anyone | Pauses `c` only if the condition is Stale, else `ConditionNotMet` |
| `trip_deviation(c)` | anyone | Pauses `c` only if the condition is Deviated (`NoDexFeed` if the DEX feed is disabled) |
| `clear_breaker(caller, c)` | guardian or admin | Only when the condition is Healthy |
| `checked_price(c)` | internal | Fails with `CollateralPaused` if `c` is paused; `OracleUnavailable` unless Healthy |

### 2.10 Roles and other entrypoints

| Entrypoint | Auth |
|---|---|
| `set_paused(bool)` | guardian (blocks deposits, `execute`, `supply_to_adapter`) |
| `set_registry`, `set_collateral_cap`, `claim_fees(to)`, `upgrade(wasm_hash)` | admin |
| `set_config(Config)` | admin. Every value re-checked against the ceilings; `usdc`, `admin` and `guardian` must be unchanged (`InvalidConfig`) |
| `set_guardian(addr)` / `set_admin(addr)` | admin. Emit `role_set` |
| `version()` and views | none |

Ceilings checked in `Config::validate`:

| Parameter | Ceiling |
|---|---|
| fee_base / fee_premium / fee_discount | 1,000 / 2,500 / 2,000 bps |
| keeper | 2,500 bps |
| cooldown | 7 days |
| premium grace | 30 days |
| junior weight | 1–5 |
| other bps fields | ≤ 10,000 |

Errors 1–31 are listed in `errors.rs`.

## 3. OperatorRegistry

`Config{admin, guardian, usdc, min_bond, unbonding_secs ≤ 30 days}`. Up to 256 operators, with names of at most 64 bytes.

| Entrypoint | Auth | Behaviour |
|---|---|---|
| `register(operator, name, bond)` | operator | `bond ≥ min_bond`; transfers the bond in; status Active |
| `add_bond(operator, amount)` | operator | Not while unbonding |
| `request_exit(operator)` | operator | Status Unbonding; `unlock_at = now + unbonding_secs` |
| `withdraw_bond(operator)` | operator | After `unlock_at`; refunds the full bond to the operator; entry removed |
| `is_active(operator)` | view | Active and `bond ≥ min_bond` |
| `record_execution(operator, profit, latency)` | pool (`set_pool`) | Telemetry only |
| `deactivate` / `reactivate` | guardian | Never blocks `request_exit` / `withdraw_bond` |
| `set_pool`, `set_params(min_bond, unbonding_secs)`, `set_guardian`, `set_admin`, `upgrade` | admin | |

There is no slashing: operators never hold pool funds (ADR 0004, D1).

## 4. Timelock

`Config{admin, standard_delay ≥ 48h, upgrade_delay ≥ 7 days}`. Both delays are ≤ 30 days.

- `queue(target, func, args ≤ 16)`: admin only. `eta = now + delay_for(func)`, where the function names `upgrade` and `set_admin` get `upgrade_delay` (handing over admin is as powerful as an upgrade) and everything else, including `set_guardian`, gets `standard_delay`.
- `execute(id)`: anyone, once `now ≥ eta` and `now ≤ eta + 14 days` (else `NotReady` / `Expired`). The operation is removed, then invoked. If the target call fails, the whole transaction reverts and the operation stays queued.
- `cancel(id)`: admin only.
- When `target == self`, the Timelock applies `set_delays`, `set_admin` and `upgrade` internally, because Soroban forbids self-calls. Delays can't go below their floors.

Production wiring: the Timelock is the admin of NectarPool, OperatorRegistry, BlendSupplyAdapter and BlendLiquidationExecutor. The Timelock's own admin is a native 3-of-5 Stellar multisig account, and the guardian is a 2-of-3 multisig. Because the Timelock invokes the target directly, the target's `admin.require_auth()` is satisfied without a signature from anyone.

Deploy order: each contract is constructed with the deployer as admin, so wiring (`set_registry`, `set_oracles`, `set_collateral`, `set_adapter`, `create_line`, `set_pool`, routes) takes effect immediately. On mainnet `create_line` is not part of this step (below). A line needs capacity (committed ≤ `capacity_bps` × pool assets and junior ≥ `min_coverage_bps` of committed), so `create_line` runs only once deposits cover its `notional_cap`. **Mainnet (ADR 0005):** no line exists at the handover. Once deposits cover it, the house line is proposed through the Timelock and executes after the 48h delay, publicly visible the whole time. Testnet seeds deposits and creates the line before the handover only so the end-to-end run needs no 48h wait. The deployer then calls `set_admin(Timelock)` on all four contracts and is left with no power. From that point every change, including later admin and guardian rotation, goes through the Timelock.

## 5. BlendSupplyAdapter

`Config{pool, blend_pool, usdc, admin, cap, max_util_bps}`.

| Entrypoint | Auth | Behaviour |
|---|---|---|
| `supply(amount)` | pool | Checks: idle balance ≥ amount; reserve enabled; Blend utilization < `max_util_bps`; managed + amount ≤ `cap`. Then approves and calls `submit_with_allowance([Supply])` |
| `withdraw_liquid(to, amount)` | pool; `to` must equal pool | Idle balance first, then up to `min(position, b_supply_assets − d_supply_assets − WITHDRAW_MARGIN(2))`; returns what it sent, never reverts on a liquidity shortfall |
| `total_managed_assets()`, `liquid_assets()`, `utilization_bps()` | view | Uses the Blend b-rate with 12 decimals |
| `set_limits(cap, max_util_bps)`, `set_admin`, `upgrade` | admin | |

## 6. BlendLiquidationExecutor

`Config{pool, usdc, admin, reflector, blend_pools: Vec (≤ 8)}`. `Route{router, oracle_asset, max_slippage_bps ≤ 1000, max_staleness_secs ≤ 3600}` for each collateral.

`run(pool, line_id, amount, params)`: only the configured pool, with its auth. `params` is the XDR of `FillParams{blend_pool, user, fill_pct 1–100, collateral, repay, deadline}`.

1. Validate: pool match, `fill_pct`, `repay ≤ amount`, `deadline ≥ now`, `blend_pool` allow-listed, route exists.
2. Approve `repay` USDC to Blend, then make one `submit_with_allowance` with three requests: `FillUserLiquidationAuction(user, fill_pct)`, `Repay(usdc, repay)`, `WithdrawCollateral(collateral, WITHDRAW_ALL)`.
3. Price the received collateral from Reflector `lastprice(route.oracle_asset)`. It must be fresh within `max_staleness_secs`, with decimals normalised. `min_out = value × (1 − max_slippage_bps)`.
4. Authorize the collateral transfer to `router_pair_for(collateral, usdc)` as the current contract, then `swap_exact_tokens_for_tokens(qty, min_out, [collateral, usdc], self, deadline)`.
5. Transfer the executor's whole USDC balance to the pool. The executor ends holding no USDC, no collateral and no Blend position (INV-E6).

Admin: `set_route`, `remove_route`, `set_blend_pools`, `set_admin`, `upgrade`.

## 7. Events

| Contract | Events |
|---|---|
| NectarPool | `Deposit`, `Withdraw`, `Income`, `LossRealized`, `FeesClaimed`, `TrancheReset`, `PausedSet`, `AdapterSet`, `AdapterSupplied`, `AdapterPulled`, `Harvested`, `CollateralSet`, `BreakerTripped`, `BreakerCleared`, `LineSet`, `Executed` |
| OperatorRegistry | `Registered`, `BondAdded`, `Exited`, `StatusChanged`, `ExecutionRecorded` |
| Timelock | `Queued`, `Executed`, `Cancelled` |
| BlendSupplyAdapter | `Supplied`, `Withdrawn` |
| BlendLiquidationExecutor | `Filled` |

## 8. Launch parameters (L3 capped beta)

| Parameter | Value |
|---|---|
| `senior_cap` / `senior_daily_limit` / `cooldown_secs` | $50K / $10K / 3,600 |
| Junior seed | ≥ $5K |
| `min_coverage_bps` / `min_junior_ratio_bps` | 1,000 / 1,000 |
| `junior_weight` | 3 |
| `fee_base` / `fee_premium` / `fee_discount` / `keeper` bps | 0 / 1,500 / 1,000 / 1,000 |
| `capacity_bps` | 10,000 |
| `adapter_buffer_bps` | 2,000 (ADR 0004) |
| Adapter `cap` / `max_util_bps` | 50% of pool assets / 9,500 |
| House line `notional_cap` / `per_exec_cap` / premium | $25K / $5K / 0 |
| Breaker `max_deviation_bps` / `max_staleness_secs` | 500 / 600 |
| Executor `max_slippage_bps` | set per route at deploy |
| `min_bond` / `unbonding_secs` | 1,000 USDC / 7 days |
| Timelock delays | 48h standard; 7 days for `upgrade`, `set_admin`, `set_delays`, `set_adapter`, `set_config`, `write_down_adapter` |
