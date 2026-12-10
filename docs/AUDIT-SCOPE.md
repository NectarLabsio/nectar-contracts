# Nectar v2 — Audit scope

The initial Audit Bank audit covers the five contracts that hold or move live funds at launch. Every other module stays at a cap of 0 until it has its own audit.

The frozen commit and the optimized WASM hashes are recorded in `FREEZE-NOTE.md` at the `audit-freeze-v2` tag (#15). The counts below were measured at the freeze.

## 1. In scope

| Contract | Source files | Functional LOC¹ | Why it's in scope |
|---|---|---|---|
| NectarPool | `contracts/nectar-pool/src/{lib,storage,math,income,adapter,lines,oracle,events,errors}.rs` | 1,909 | Holds all depositor funds: tranches, share math, waterfall, losses, commitment lines, `execute` settlement, circuit breaker, adapter accounting |
| OperatorRegistry | `contracts/operator-registry/src/lib.rs` | 387 | Operator bonds (USDC), activation, telemetry |
| Timelock | `contracts/timelock/src/lib.rs` | 210 | Admin of every contract: parameters, modules, lines, upgrades |
| BlendSupplyAdapter | `contracts/blend-supply-adapter/src/{lib,blend}.rs` | 337 | Holds up to 50% of pool assets in Blend |
| BlendLiquidationExecutor | `contracts/blend-liquidation-executor/src/{lib,ext}.rs` | 368 | Receives drawn USDC on every execution; depositor profit flows through it |
| **Total** | | **3,211** | |

¹ Non-blank, non-comment Rust lines, excluding `test.rs`, `props.rs` and inline `#[cfg(test)]` modules.

Specification: [SPEC.md](./SPEC.md). Invariants mapped to tests: [INVARIANTS.md](./INVARIANTS.md). Threats and scenarios: [THREAT_MODEL.md](./THREAT_MODEL.md).

### 1a. Added after the freeze

| Contract | Source files | Functional LOC¹ | Why it's in scope |
|---|---|---|---|
| AquariusRouterShim | `contracts/aquarius-router-shim/src/lib.rs` | ~240 | Speaks the Soroswap router interface to the frozen executor and swaps on an Aquarius pool (contracts #51). Mainnet XLM/USDC depth is on Aquarius, not Soroswap. It holds collateral and USDC for the length of one swap. Not upgradeable; admin (Timelock) can only choose the pool for a token pair |
| VaultRedeemPool | `contracts/vault-redeem-pool/src/lib.rs` | ~97 | Aquarius pool interface over a SEP-56-style vault's `redeem`, so the shim can exit vault-share collateral (Templar Precept's earnUSDC) for USDC (contracts #57). Immutable, no admin. Holds shares only inside one call. **Not deployed in the beta**: the Precept venue goes live only after this audit |

The mainnet private beta runs AquariusRouterShim before this audit, bounded by the beta caps (5,000 notional, 1,000 per execution) and the executor's Reflector floor. Its WASM hash is pinned in `scripts/mainnet/deploy-beta.mjs` (`SHIM_SHA256`). The five frozen hashes are unchanged.

## 2. Out of scope

| Item | Why |
|---|---|
| `harness/blend` | Test-only crate. It vendors Blend's official v2.0.0 WASM to run integration tests |
| Test files (`test.rs`, `props.rs`, mocks inside tests) | Not deployed |
| `testnet/mock-oracle`, `testnet/mock-router`, `scripts/testnet` | Testnet-only stand-ins (settable price feed, fixed-rate router) and deploy scripts. Never deployed to mainnet |
| Go keeper (`nectar-keeper`) | Holds no pool funds; can only call `execute`, which the core checks |
| App, indexer and API (`nectar-app`) | Off-chain; reads state and builds transactions for users to sign |
| Blend, Soroswap, Reflector, Circle USDC | External dependencies (§5) |
| Phase 2 modules: RedemptionEscrow, RWA executors, T-bill adapter, transferable senior token, cross-chain adapter | Not built. Each one is audited before its cap goes above 0. `Mode::Hold` is rejected at launch |

## 3. Areas we most want reviewed

1. **Share math and exit rounding** (`math.rs`, tranche paths in `lib.rs`): the epoch reset, the exit side taking the pool-favourable of offset and pro rata, and dust handling.
2. **`execute` settlement** (`lines.rs`): the order of checks, the balance-delta check, the `Lock` handling on every exit path, the keeper transfer, and the cross-contract auth into the registry.
3. **Adapter accounting** (`adapter.rs`): principal versus yield cash, `harvest` booking only what arrives, buffer computation, write-down.
4. **Executor auth and swap** (`blend-liquidation-executor`): the pre-authorized collateral transfer to the Soroswap pair, `min_out` from Reflector, and returning the whole USDC balance.
5. **Timelock self-dispatch**: `apply_self` and delay floors; the operation is removed before the call and stays queued if the call fails.
6. **AquariusRouterShim**: that the executor's single pre-authorized transfer cannot be redirected; the nested `authorize_as_current_contract` for the pool's pull; balance-delta output measurement; that nothing can be left in or pulled from the shim by a third party.
7. **VaultRedeemPool**: the one-way index check, that the shares pulled are exactly those redeemed, balance-delta output against `out_min`, and the use of a USDC price as the executor's floor for vault shares.
8. **Oracle condition logic**: staleness, decimal normalisation, and the case where the DEX feed is missing.

## 4. Deployment wiring (testnet now, mainnet after the audit)

- Each contract is deployed with the deployer as admin and wired. The deployer then calls `set_admin(Timelock)` on all four, so the Timelock is the admin of NectarPool, OperatorRegistry, BlendSupplyAdapter and BlendLiquidationExecutor.
- The Timelock's admin is a native 3-of-5 Stellar multisig account. The guardian of the pool and registry is a 2-of-3 multisig.
- NectarPool: `set_registry`, `set_oracles`, `set_collateral` (XLM), `set_collateral_cap`, `set_adapter`. The house line (premium 0) is created afterwards through the Timelock (below). Parameters as in SPEC §8, including `adapter_buffer_bps = 2000`.
- OperatorRegistry: `set_pool(NectarPool)`.
- Executor: `blend_pools = [v2 Fixed pool]`, plus a route for XLM through the Soroswap router with a Reflector `Other("XLM")` price.
- Adapter: `blend_pool = v2.1 Fixed pool`, `cap = 50%` of the pool's target size, `max_util_bps = 9500`.
- The house line is created only once deposits cover its notional (capacity rule). Mainnet (ADR 0005): after the handover, the admin multisig queues `create_line` on the Timelock and it executes 48h later, so no line exists while the deployer holds admin. Testnet created it before the handover only to avoid the 48h wait.
- Deploy scripts: `scripts/testnet`. Address registry: `deployments/testnet.json`. Results with transaction links: [TESTNET.md](./TESTNET.md).

## 5. External dependencies and assumptions

| Dependency | Version / address | Assumption |
|---|---|---|
| soroban-sdk | `=30.0.0` | Protocol 30 host semantics: re-entry forbidden; `require_auth` from the direct invoker |
| Blend v2 pool | Code hash `a41fc53d6753b6c04eb15b021c55052366a4c8e0e21bc72700f461264ec1350e` (official v2.0.0 release). Mainnet v2 Fixed `CAJJZSGMMM3PD7N33TAPHGBUGTB43OC73HVIK2L2G6BNGGGYOSSYBXBD` and v2.1 Fixed `CBAKAZUEJBAFA2DCGBRS2WKJT3FNIMJBHTFL76AY7XMAVEINQNNIQWAO` run this exact hash | `submit_with_allowance` behaves as in the tested WASM; fill, repay and withdraw work in one submit from a contract |
| Reflector | External `CAFJZQWSED6YAWZU3GWRTOCNPPCGBN32L7QV43XX5LZLFTK6JLN34DLN`, DEX `CALI2BYU2JE6WVRUFYTS6MSBNEHGJ35P4AVCZYF3B6QOE3QKOB2PLE6M` | SEP-40 `lastprice` and `decimals`; two independent feeds |
| Soroswap router | soroswap/core | `swap_exact_tokens_for_tokens` with `to.require_auth()` and the pair transfer inside the router |
| Aquarius pools | XLM/USDC concentrated `CBBMQBNHB2FYVZYV7VNHOJHUMTFJLR4PUMRVQYNW6RHIKZO2NQMIBUCV`, EURC/USDC concentrated `CDTSE6RLRI7ZO25JSER6E4SQR4PHJJNONEGS5HDJ3Y6LAKECRZKYN5CA` | `swap(user, in_idx, out_idx, in, out_min)` requires `user` auth and pulls input with one `token_in.transfer(user, pool, in)` (recorded on mainnet for both pool types) |
| Blend v2 forks | BLNT V3 pool WASM `0e4f8f45…` (BLNT Fixed `CACSQWCMKG45TUHCQ3LXHOB7YEEJH4W376ZHQPXH2IZ3TE4NJHFZMCY7`, no access controller); Templar Precept `acf7a128…` | Same `submit_with_allowance` / liquidation interface as Blend v2; tested unchanged in `harness/blend` |
| USDC | Circle SAC | Standard SEP-41 token; no fee-on-transfer, no rebasing |

## 6. What changed from v1 (`audit-freeze-v1`)

| | Change |
|---|---|
| **Removed** | Keeper custody of drawn funds; principal slashing; `draw` / `return_proceeds`; `flash_draw`; referral engine and the AuthorizedModule hook |
| **Added** | Senior and junior tranches with epochs; income waterfall with immutable fee ceilings; junior-first losses; commitment lines with prepaid premiums and capacity rules; single-transaction `execute` through allow-listed executors; two-feed circuit breaker; yield adapter with a cash buffer and balance-delta accounting; Timelock as admin of every contract; refundable operator bonds |
| **Deferred** | RedemptionEscrow and Hold mode; RWA executors; T-bill adapter; transferable senior share token; Blend interest auctions |
| **Toolchain** | soroban-sdk 22 → 30.0.0 (Protocol 30) |

## 7. How to build and test

```bash
rustup target add wasm32v1-none
stellar contract build                     # optimized WASM in target/wasm32v1-none/release
cargo test                                 # 143 tests: unit, property, stateful fuzz, real-Blend harness, testnet stand-ins
NECTAR_FUZZ_SEEDS=300 NECTAR_FUZZ_STEPS=150 cargo test -p nectar-pool fuzz_stateful   # deep fuzz
cargo clippy --all-targets -- -D warnings
```

## 8. Readiness package checklist

| Item | Where | Status |
|---|---|---|
| Specification | `docs/SPEC.md` | Done |
| Invariants mapped to tests | `docs/INVARIANTS.md` | Done |
| STRIDE threat model and scenario register | `docs/THREAT_MODEL.md` | Done |
| Monitoring and response plan | `docs/THREAT_MODEL.md` §4 | Done |
| Self-identified issue list with remediation | `docs/THREAT_MODEL.md` §5 | Done |
| v1 → v2 change summary | §6 above | Done |
| Scout output, each warning fixed or justified | `audit/SCOUT-TRIAGE.md`, `audit/scout/` | Done |
| Coverage report | `audit/COVERAGE.md` (95.4% lines) | Done |
| Testnet deployment and end-to-end transaction links | [TESTNET.md](./TESTNET.md), `deployments/testnet*.json` | Done |
| Freeze tag, commit and WASM hashes | [FREEZE-NOTE.md](../FREEZE-NOTE.md), tag `audit-freeze-v2` | Done |
