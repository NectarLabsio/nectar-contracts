# Mainnet private beta runbook

How to deploy, verify, operate and, if needed, stop the Nectar v2 private beta on Stellar mainnet. The deploy script is [`scripts/mainnet/deploy-beta.mjs`](../scripts/mainnet/deploy-beta.mjs); its modes and environment are in [`scripts/mainnet/README.md`](../scripts/mainnet/README.md).

> **Read this first.**
> - **The contracts are unaudited** until the Audit Bank report arrives and every finding is resolved. The beta runs with tight caps for that reason.
> - **The deposit allowlist is not enforced on-chain.** "Private" beta means the app and the invitation list are private. Anyone who finds the pool address can call `deposit` / `junior_deposit` directly. The caps in the table below are the only on-chain limit on how much can come in.
> - **No Blend supply exposure in the beta.** The yield adapter is not deployed, `set_adapter` is never called, and `adapter_buffer_bps` is 10000. All deposits stay in the pool as USDC. Reason: **PB-01** (juniors can exit ahead of an adapter write-down; contracts #38). Leaving the adapter out also removes **PB-04** and **PB-09**. See §8 for how Blend is enabled later.
> - No step in this runbook has a target date. Each phase starts when the gate before it is met.

## Beta parameters ("tight")

| Parameter | Beta value | SPEC §8 launch value |
|---|---|---|
| `senior_cap` | 20,000 USDC | 50,000 |
| `junior_cap` | 5,000 USDC | — (junior seed ≥ 5,000) |
| `senior_daily_limit` (per address, fixed 24h window) | 10,000 USDC | 10,000 |
| `cooldown_secs` | 3,600 | 3,600 |
| `min_coverage_bps` / `min_junior_ratio_bps` | 1,000 / 1,000 | same |
| `fee_base` / `fee_premium` / `fee_discount` / `keeper` bps | 0 / 1,500 / 1,000 / 1,000 | same |
| `junior_weight` / `capacity_bps` / `premium_grace_secs` | 3 / 10,000 / 86,400 | same |
| `adapter_buffer_bps` | **10,000** (no lending; changing it needs `set_config`, a 7-day call) | 2,000 (ADR 0004) |
| Yield adapter | **none**: BlendSupplyAdapter not deployed, `adapter()` = None, `supply_to_adapter` → `NotConfigured` (#15) | BlendSupplyAdapter, cap 50% of pool assets, max util 9,500 |
| XLM collateral cap | 5,000 USDC (= house line notional) | — |
| Breaker `max_deviation_bps` / `max_staleness_secs` | 500 / 600 | same |
| Executor route (XLM) `max_slippage_bps` / `max_staleness_secs` | 200 / 600 | set at deploy |
| House line `notional_cap` / `per_exec_cap` / premium | 5,000 / 1,000 / 0, **queued through the Timelock after deposits** | 25,000 / 5,000 / 0 |
| Registry `min_bond` / `unbonding_secs` | 1,000 USDC / 7 days | same |
| Timelock delays | 48h standard; 7 days for `upgrade`, `set_admin`, `set_delays`, `set_adapter`, `set_config`, `write_down_adapter` | same |

Maximum value at risk on day one: 25,000 USDC of deposits, none of it lent to Blend, and at most 1,000 USDC lent per liquidation (returned in the same transaction or the transaction reverts).

## External contracts

| | Address | Verified by the script |
|---|---|---|
| Circle USDC (SAC) | `CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75`, derived from issuer `GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN` | name, decimals |
| Reflector external CEX/DEX (USD base) | `CAFJZQWSED6YAWZU3GWRTOCNPPCGBN32L7QV43XX5LZLFTK6JLN34DLN` | 14 decimals, 300 s, fresh XLM price |
| Reflector Stellar DEX (USDC base) | `CALI2BYU2JE6WVRUFYTS6MSBNEHGJ35P4AVCZYF3B6QOE3QKOB2PLE6M` | same |
| Blend v2 Fixed pool (liquidations only; no supply) | `CAJJZSGMMM3PD7N33TAPHGBUGTB43OC73HVIK2L2G6BNGGGYOSSYBXBD` | registered by pool factory v2 `CDSYOAVXFY7SM5S64IZPPPYB4GVGGLMQVFREPSQQEZVIWXX5R23G4QSU`; USDC and XLM reserves enabled |
| Aquarius XLM/USDC pool (concentrated) | `CBBMQBNHB2FYVZYV7VNHOJHUMTFJLR4PUMRVQYNW6RHIKZO2NQMIBUCV` | holds XLM and USDC; selling one per-execution cap of XLM (~8.3K XLM) costs ≤ 50 bps (measured: 3 bps) |
| AquariusRouterShim (deployed by the script) | — | Soroswap router interface over the Aquarius pool (contracts #51). Not part of `audit-freeze-v2`; WASM hash pinned in `deploy-beta.mjs` |
| Soroswap router (comparison only) | `CAG5LRYQ5JVEUI5TEID72EYOVX44TTUJT5BQR2J6J77FH65PCCFAJDDH` | not used: the same sale costs ~4,700 bps on its XLM/USDC pair (~$2.3K deep) |

## 1. Prerequisites

### Accounts (all created and held by Kunal; no key ever passes through a script or an agent)

| Account | Setup | Funding |
|---|---|---|
| **Deployer** | Plain account. Its key lives in a file with mode 0600, outside the repo; `NECTAR_MAINNET_KEYS` points to it. It has no power once the handover finishes. | ≥ 250 XLM. The dry run measured 119.8 XLM of resource fees for the four WASM uploads alone; deploys and wiring add roughly another 20–40 XLM. Keep the rest as margin. |
| **Admin multisig** (Timelock admin) | 5 signers of weight 1 on separate devices/people; low/med/high thresholds 3; master key weight 0 | ≥ 20 XLM (base reserve, signer sub-entries, fees for queue/execute/cancel) |
| **Guardian multisig** | 3 signers of weight 1; thresholds 2; master key weight 0 | ≥ 10 XLM |
| **Seed junior depositor** | Plain account with a Circle USDC trustline | 5,000 USDC (fills `junior_cap`) + a few XLM |
| **Keeper operator** | Plain account with a USDC trustline | 1,000 USDC bond + XLM for fees |

The script checks the multisig thresholds and signer weights on Horizon and refuses to submit if they don't match.

### Config file (public keys only)

```json
{ "deployer": "G…", "admin_multisig": "G…", "guardian_multisig": "G…" }
```

### Build and freeze

```bash
git checkout audit-freeze-v2          # the frozen WASM the auditors receive
stellar contract build
shasum -a 256 target/wasm32v1-none/release/{nectar_pool,operator_registry,timelock,blend_supply_adapter,blend_liquidation_executor}.wasm
```

The hashes must equal the table in `FREEZE-NOTE.md`. The script checks this first and stops on any mismatch.

### Gates before submission

- [ ] Internal pre-beta review ([PREBETA-REVIEW.md](./PREBETA-REVIEW.md)) complete. Every open finding is removed or bounded by the beta configuration: no adapter, 100% buffer, tight caps (ADR 0006).
- [ ] Audit request filed. The private beta runs **before** the audit (ADR 0006). The audit report and fix review gate raising the caps, enabling Blend (§8) and any public launch, not this deployment.
- [ ] Testnet stress and end-to-end runs green on the exact WASM being deployed ([TESTNET.md](./TESTNET.md)).
- [ ] Dry run clean except for the steps that can't be simulated before upload (below).
- [ ] Kunal's explicit go-ahead for this deployment (that is what `--i-have-confirmation` stands for).

## 2. Deployment, step by step

```bash
cd scripts/mainnet && npm ci
export NECTAR_MAINNET_RPC=https://mainnet.sorobanrpc.com     # or another mainnet RPC
export NECTAR_MAINNET_CONFIG=/secure/nectar/beta-config.json
```

**Step 1: dry run with the real config.**

```bash
node deploy-beta.mjs
```

Expect: `WASM freeze check: 5/5`, `external checks: all verified`, `beta plan: no adapter, no set_adapter, no create_line; adapter_buffer_bps 10000; caps 20,000 / 5,000; house line 5,000 / 1,000`, `4 simulated` (the uploads), and 13 steps `not simulatable yet` with `Error(Storage, MissingValue)`; deploys and wiring need the uploaded WASM and the deployed contracts. `problems:` must be empty. Read `deployments/mainnet-beta.dryrun.json`: the contract ids listed are the real addresses the deployment will produce.

**Step 2: submit.**

```bash
export NECTAR_MAINNET_KEYS=/secure/nectar/deployer.json     # mode 0600
node deploy-beta.mjs --submit --i-have-confirmation
```

The script uploads four WASMs, deploys Timelock → OperatorRegistry → NectarPool → BlendLiquidationExecutor, wires them while the deployer is still admin (`set_pool`, `set_registry`, `set_oracles`, `set_collateral(XLM)`, `set_collateral_cap(XLM, 5,000)`, `set_route(XLM)`; **no** adapter and **no** `set_adapter`), then calls `set_admin(Timelock)` on the three core contracts it deployed. It stops at the first failure; re-running skips what is already on chain (deterministic addresses). When every step is confirmed it runs the on-chain verification (`--verify`) and records the result. Output: `deployments/mainnet-beta.json`.

**Step 3: remove the deployer key from the machine.** It has no remaining power, but there is no reason to keep it.

**Step 4: seed the junior tranche** (the seed junior account, from the app or Stellar Lab): `junior_deposit(from, 5_000_0000000)`.

**Step 5: register the keeper**: `registry.register(operator, "nectar-keeper-1", 1_000_0000000)`.

**Step 6: open senior deposits to invited users** (app side). The on-chain limits are the caps above.

**Step 7: propose the house line through the Timelock** once deposits cover it (pool assets ≥ 5,000 and junior ≥ 500):

```bash
node deploy-beta.mjs --emit-house-line
```

This prints an unsigned transaction (`Timelock.queue(pool, "create_line", LineParams)`) with the admin multisig as source. Three of the five admin signers sign it (Stellar Lab) and submit. After the 48h eta anyone calls `timelock.execute(id)`. The queued operation is public the whole time. Regenerate the XDR if more than a few minutes pass before signing (the sequence number and line expiry are set at emit time).

The house line is the Blend Fixed V2 / XLM share (2,500) of the 5,000 total.

**Step 7b: propose the other venues** (contracts #53). Total notional stays 5,000:

```bash
node deploy-beta.mjs --emit-venues
```

It first re-checks on mainnet that Circle EURC exists, Reflector `Other("EURC")` is fresh, the Aquarius EURC/USDC pool quotes within the 200 bps route floor and a 1,000 sale costs ≤ 50 bps, and BLNT Fixed is open (no access controller) with XLM/USDC/EURC reserves. It refuses if any check fails. It then prints one unsigned `queue` transaction per call, to be executed in this order:

| # | Call | Effect |
|---|---|---|
| 1 | `pool.set_collateral(EURC)` | external feed `Other("EURC")`, `dex_feed: Disabled` (the Reflector DEX feed has no EURC) |
| 2 | `pool.set_collateral_cap(EURC, 1,000)` | |
| 3 | `shim.set_venue(EURC→USDC, Aquarius CDTSE6RL…)` | |
| 4 | `executor.set_route(EURC)` | router = shim, 200 bps, 600 s |
| 5 | `executor.set_blend_pools([Blend Fixed V2, BLNT Fixed])` | |
| 6 | `pool.create_line(Blend Fixed V2 / XLM, 2,500)` | skipped when line 1 already is this line |
| 7 | `pool.create_line(BLNT Fixed / XLM, 1,500)` | |
| 8 | `pool.create_line(BLNT Fixed / EURC, 1,000)` | |
| 9 | `pool.set_collateral_cap(XLM, 4,000)` | XLM and EURC caps sum to 5,000 |

Every line has 1,000 per execution. The harness test `venue_proposals_then_eurc_liquidation_on_blnt_v3` applies this exact sequence and liquidates an EURC borrower on the BLNT V3 pool WASM through line 3. Then append `CACSQWCMKG45TUHCQ3LXHOB7YEEJH4W376ZHQPXH2IZ3TE4NJHFZMCY7:active` to the keeper's `BLEND_POOLS`.

**Step 8: start the keeper** against the new line ids.

## 3. Verification checklist

Run after step 2, and again after step 7. `node deploy-beta.mjs --verify` automates the items marked (v).

- [ ] (v) `pool.adapter()` = None, and `supply_to_adapter(1 USDC)` fails with `NotConfigured` (#15).
- [ ] (v) `pool.config().adapter_buffer_bps` = 10000; `senior_cap` = 20,000 USDC; `junior_cap` = 5,000 USDC.
- [ ] (v) `config().admin` is the Timelock on NectarPool, OperatorRegistry and BlendLiquidationExecutor. BlendSupplyAdapter is not deployed in the beta.
- [ ] (v) `timelock.config()`: admin = admin multisig, standard delay 172,800, upgrade delay 604,800.
- [ ] `pool.config()` equals the beta table exactly; `usdc` = the Circle SAC; `guardian` = the guardian multisig.
- [ ] `pool.paused()` = false; `collateral_paused(XLM)` = false; `oracle_price(XLM)` returns a fresh price.
- [ ] `collateral_config(XLM)`: external `Other("XLM")`, DEX feed `Stellar(XLM SAC)`, 500 bps, 600 s.
- [ ] Executor `config()`: reflector = external feed, `blend_pools` = [Fixed V2]; `route(XLM)` = AquariusRouterShim, 200 bps, 600 s.
- [ ] Shim: `admin()` = Timelock; `venue(XLM, USDC).pool` = the Aquarius pool above; `router_get_amounts_out(1 XLM)` matches the Reflector price within 1%.
- [ ] Registry `config()`: min bond 1,000, unbonding 7 days; `pool` = NectarPool.
- [ ] No line exists before step 7 (`line(1)` → `LineNotFound`). After step 7: `line(1)` matches the house line row, `committed_total` = 5,000.
- [ ] Deployer: an attempted `set_config` from the deployer fails (admin is the Timelock).
- [ ] WASM hashes of the deployed contracts (`getLedgerEntries` on each instance) equal `FREEZE-NOTE.md`.
- [ ] A 1 USDC senior deposit and, after an hour, its withdrawal both succeed from a team account.

## 4. Pause and emergency procedure

Who can do what, fastest first:

| Action | Who | Effect | Delay |
|---|---|---|---|
| `pool.set_paused(true)` | Guardian (2 of 3) | Blocks deposits and `execute`. **Withdrawals keep working.** | Immediate |
| `pool.trip_stale(XLM)` / `trip_deviation(XLM)` | Anyone, when the condition holds | Blocks `execute` for XLM | Immediate |
| `registry.deactivate(operator)` | Guardian | Stops a misbehaving keeper | Immediate |
| `pool.close_line(admin, id)` / `update_line` / `set_config` / `upgrade` | Admin = Timelock | Any parameter or code change | 48h (7 days for `upgrade`, `set_admin`, `set_config`, `set_adapter`, `set_delays`, `write_down_adapter`) |

**Incident steps:**

1. Guardian pauses the pool. Two signers, one transaction: `set_paused(true)` with the guardian multisig as source.
2. (No adapter in the beta, so there is nothing to recall from Blend. If one is enabled later, see §8.)
3. If a keeper misbehaves: guardian `deactivate(operator)`.
4. Tell beta users that withdrawals remain open and how to use them (the app, or `withdraw` / `redeem` directly).
5. Diagnose. Any fix that changes parameters or code goes through the Timelock and is visible for 48h (7 days for an upgrade). Cancel a queued operation with `timelock.cancel(id)` (admin, 3 of 5) if it turns out to be wrong.
6. Unpause only after the cause is fixed: `set_paused(false)`. Clearing a breaker needs the oracle condition healthy first: `clear_breaker(guardian, XLM)`.

The tested behaviour behind these steps (pause blocks deposits/execute/supply but not withdrawals or recall; breaker trips and clears; withdrawals while tripped) is in the "Stress and integration" section of [TESTNET.md](./TESTNET.md).

## 5. Rollback

There is no in-place rollback of state; "rollback" means winding the beta down.

1. Guardian pauses (no new deposits or executions).
2. Admin multisig queues `close_line(id)` for the house line through the Timelock (or anyone calls it after expiry). Committed capacity is released.
3. Depositors withdraw. Juniors can exit only while the remaining junior covers `min_junior_ratio_bps` of senior and `min_coverage_bps` of committed capital, so seniors leave first; once the line is closed and seniors have exited, juniors can leave in full.
4. Admin claims accrued protocol fees (`claim_fees`, through the Timelock).
5. A code fix ships as a Timelock `upgrade` (7-day delay) on the affected contract, or as a fresh deployment with new addresses. Never reuse the beta addresses for a different parameter set without the Timelock trail.

Deploy-time rollback: if the script stops before `set_admin(Timelock)`, the deployer still administers the half-wired contracts. Fix and re-run (it resumes), or abandon the addresses; no user funds are involved before step 4.

## 6. Known limits

- **Unaudited** until the audit report and fix review are complete.
- **Deposit allowlist not enforced on-chain.** Anyone can deposit up to the caps; the per-address daily limit only slows a single address.
- One collateral (XLM), one Blend pool (Fixed V2), one sell route (AquariusRouterShim → one Aquarius pool); only `Mode::Atomic` lines.
- The executor sells collateral through that route with a 2% oracle floor. In a thin market fills fail (no loss to the pool, the whole transaction reverts) rather than sell cheaply.
- The shim is new, unaudited code outside the freeze. Its blast radius is the executor's: it can only move the collateral the executor authorizes for one swap, the oracle floor bounds the output, and the pool reverts any shortfall. If Aquarius depth drops, the Timelock can point the venue at another pool (`set_venue`) or the route back at a router (`set_route`).
- No yield from Blend lending during the beta (no adapter). Income is liquidation profit only. Withdrawals are paid from the pool's own cash, which always covers the tranches, so `Illiquid` (#11) can't occur from lending.
- Shares are non-transferable.
- Each tranche keeps a few thousand stroops of virtual-offset rounding that no holder can redeem (pool-favourable rounding, by design; measured on testnet).
- Parameter changes take 48h (7 days for `set_config` and the other fund-moving calls); there is no fast path except pause, breaker and recall.
- Juniors cannot withdraw while seniors need their cover (`min_junior_ratio_bps` of senior assets). In the beta the junior tranche is the team's own seed.
- `add_profit` (Launch Boost) is permissionless and is not bounded by `senior_cap`; a large boost can freeze junior exits (pre-deploy audit, accepted for the beta because the junior is the team seed).
- Guardian `deactivate` does not stop a determined operator (registration is permissionless); the emergency stop is `pool.set_paused`.
- Oracle dependency: if either Reflector feed stops updating for more than 600 s, executions stop (the breaker can be tripped by anyone). Deposits and withdrawals don't depend on the oracle.

## 7. Monitoring

| Signal | Source | Alert when |
|---|---|---|
| Solvency: `cash + adapter_principal ≥ obligations()` | pool views + USDC balance | ever false |
| Tranche totals vs caps | `total_assets`, `junior_total_assets` | > 90% of a cap (invite pacing) |
| Junior cover | `junior_total_assets` vs 10% of senior and of `committed_total` | within 5% of the bound |
| No Blend exposure | `adapter()`, `adapter_position()`, `config().adapter_buffer_bps`; Timelock `Queued` events naming `set_adapter` or `set_config` | adapter not None, principal ≠ 0, buffer ≠ 10000, or any such proposal |
| Oracle freshness | Reflector `lastprice` timestamps for XLM on both feeds; `oracle_price(XLM)` | age > 300 s; any `OracleUnavailable` |
| Breaker | `collateral_paused(XLM)`, `BreakerTripped` events | tripped |
| Pause | `paused()`, `PausedSet` events | any change |
| Executions | `Executed` events, registry `operator()` telemetry | `NotProfitable` attempts, failures in a row, profit outliers |
| Governance | Timelock `Queued` / `Executed` / `Cancelled` events | any `Queued` (48h review window starts) |
| Admin/guardian rotation | `role_set` events | any |
| Multisig accounts | Horizon signer and threshold changes on the admin and guardian accounts | any change |
| Deposits/withdrawals | `Deposit` / `Withdraw` events | addresses outside the invitation list (allowlist is off-chain) |

## 8. Enabling Blend after the beta

Blend supply stays off until **PB-01 (contracts #38) is fixed and the fix is audited**. PB-01: a junior can exit ahead of an adapter write-down, leaving seniors to absorb a loss juniors should take first. Turning the adapter on before the fix brings back PB-01 together with PB-04 and PB-09.

When that gate is met, Blend is enabled with two Timelock proposals, each visible for the full 48h delay:

1. Deploy BlendSupplyAdapter (admin = Timelock from construction, pool = NectarPool, Fixed V2 pool, cap ≤ 50% of pool assets, `max_util_bps` 9,500), from the audited WASM whose hash is in the updated freeze note.
2. Queue `pool.set_adapter(Some(adapter))` through the Timelock (admin multisig, 3 of 5).
3. Queue `pool.set_config(…)` with `adapter_buffer_bps` lowered from 10000 to the launch value (2000, ADR 0004), every other field unchanged.
4. After both execute: `supply_to_adapter` works within the buffer. Add the adapter rows back to §3 (verification), §4 (guardian `recall_from_adapter`) and §7 (adapter position, Blend utilization, pool cash vs buffer).

Either proposal can be cancelled by the admin multisig during its delay. Until both have executed, nothing can be lent: the adapter is unset, and even with one set, a 100% buffer leaves nothing to supply.
