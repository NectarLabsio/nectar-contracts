# Mainnet scripts (private beta)

`deploy-beta.mjs` deploys Nectar v2 to Stellar mainnet with the private-beta ("tight") parameters. It follows the same order as `scripts/testnet/deploy.mjs` (SPEC §4, "Deploy order") but uses the real Circle USDC, Reflector, Blend v2 and Aquarius contracts, and it does not create the house line (ADR 0005).

Collateral is sold through `AquariusRouterShim` (contracts #51), deployed by the script. Soroswap's mainnet XLM/USDC pair is too thin for liquidation sizes. The shim is not part of `audit-freeze-v2`; the script checks its WASM against a hash pinned in `deploy-beta.mjs` (`SHIM_SHA256`).

**The beta has no Blend supply exposure.** BlendSupplyAdapter is not deployed and `set_adapter` is never called, so the pool's adapter stays `None` and `supply_to_adapter` fails with `NotConfigured` (#15) for everyone. As a second layer the beta config sets `adapter_buffer_bps = 10000` (the launch value is 2000). Reason: PB-01 (juniors can exit ahead of an adapter write-down); this also removes PB-04 and PB-09. The script refuses to run if its plan contains an adapter deployment, `set_adapter` or `create_line`, or if the buffer or caps differ from the beta values. Blend is still used for liquidations: the executor fills Blend v2 auctions.

The step-by-step procedure, checklists and emergency steps are in [`docs/MAINNET-BETA-RUNBOOK.md`](../../docs/MAINNET-BETA-RUNBOOK.md).

```bash
cd scripts/mainnet
npm ci
NECTAR_MAINNET_RPC=https://mainnet.sorobanrpc.com node deploy-beta.mjs     # dry run (default)
```

## Modes

| Command | What it does |
|---|---|
| `node deploy-beta.mjs` | **Dry run.** Checks the WASM against `FREEZE-NOTE.md`, verifies every external address on mainnet, encodes every call against the contract specs, and simulates what mainnet can simulate. Signs nothing, submits nothing. Writes `deployments/mainnet-beta.dryrun.json`. |
| `node deploy-beta.mjs --submit --i-have-confirmation` | **Real deployment.** Refuses unless both flags are present, the config and key file are set, both multisigs have the right thresholds, and every check passed. Writes `deployments/mainnet-beta.json`. |
| `node deploy-beta.mjs --verify` | On-chain checks of a deployed beta (`deployments/mainnet-beta.json`): `adapter()` = None, `supply_to_adapter` → #15, `adapter_buffer_bps` = 10000, caps 20,000 / 5,000, every admin = Timelock, Timelock admin = the multisig. Runs automatically right after a submission. Exit code 6 on any failure. |
| `node deploy-beta.mjs --emit-house-line` | Prints the unsigned `Timelock.queue(pool, "create_line", …)` transaction for the admin multisig to sign. Reads `deployments/mainnet-beta.json`. |
| `node deploy-beta.mjs --emit-venues` | Re-checks EURC, Aquarius EURC depth and BLNT Fixed on mainnet, then prints every venue proposal (EURC collateral and route, BLNT Fixed allowlist, three lines totalling 5,000) as unsigned Timelock `queue` transactions. Before deployment it only encodes them against dry-run ids. |

`--submit` without `--i-have-confirmation` exits with code 2 before anything else happens.

## Environment

| Variable | Needed for | Meaning |
|---|---|---|
| `NECTAR_MAINNET_RPC` | all modes | A mainnet Soroban RPC URL. The script checks the network passphrase and refuses anything that isn't mainnet. |
| `NECTAR_MAINNET_CONFIG` | submit (optional in a dry run) | JSON with public keys only: `{"deployer": "G…", "admin_multisig": "G…", "guardian_multisig": "G…"}` |
| `NECTAR_MAINNET_KEYS` | submit only | Path to a JSON file `{"deployer": "S…"}`, mode 0600. Read at submit time, never printed or copied. The script never generates mainnet keys. |
| `NECTAR_MAINNET_HORIZON` | optional | Defaults to `https://horizon.stellar.org` (used to check multisig thresholds) |
| `NECTAR_BLEND_POOL` | optional | Overrides the Blend v2 pool (default: Fixed V2). It must still pass the factory and reserve checks. |

Without `NECTAR_MAINNET_CONFIG`, the dry run simulates from a stand-in source (the Circle USDC issuer account, which exists on mainnet). The contract ids it prints are then illustrative: real ids depend on the deployer's address.

## External addresses and how they are checked

| Contract | Address | Source | On-chain check |
|---|---|---|---|
| Circle USDC (SAC) | derived: `CCW67TSZ…MI75` | `Asset('USDC', GA5ZSEJY…KZVN).contractId(PUBLIC)` | SAC exists; `name()` = `USDC:GA5Z…KZVN`; `decimals()` = 7 |
| Reflector external CEX/DEX | `CAFJZQWS…4DLN` | developers.stellar.org, Oracle providers | `decimals()` = 14, `resolution()` = 300, `lastprice(Other("XLM"))` < 15 min old |
| Reflector Stellar DEX | `CALI2BYU…LE6M` | same page | same, with `lastprice(Stellar(XLM SAC))` |
| Blend v2 pool (Fixed V2) | `CAJJZSGM…BXBD` | blend-capital/blend-utils `mainnet.contracts.json` | `poolFactoryV2.is_pool(pool)` = true; USDC and XLM reserves exist and are enabled |
| Blend v2 pool factory | `CDSYOAVX…4QSU` | same file | used for the check above |
| Aquarius XLM/USDC pool | `CBBMQBNH…BUCV` (override: `NECTAR_AQUARIUS_POOL`) | Aquarius router `get_pools([XLM, USDC])` | `get_tokens` holds XLM and USDC; selling one per-execution cap of XLM moves `estimate_swap` by ≤ 50 bps vs a 1 XLM quote |
| Soroswap router | `CAG5LRYQ…JDDH` | soroswap/core `public/mainnet.contracts.json` | reported for comparison only (price impact of the same sale) |

Setting any of them to `null` in `EXTERNAL` makes the script refuse to run.

## What the dry run can and can't simulate

The beta deploys four contracts (all five WASMs are still checked against the freeze note). Mainnet can simulate the four WASM uploads (it reports their resource fees: 119.8 XLM in total, measured). It can't simulate the contract deployments or the wiring calls until the WASM is on chain and the contracts exist, because those calls read ledger entries that aren't there yet (`Error(Storage, MissingValue)`). The dry run still encodes every one of those calls against the contract spec, so a wrong type or field name fails here rather than on mainnet. The same sequence, with the same WASM hashes, runs end to end on testnet (`scripts/testnet/deploy.mjs`).
