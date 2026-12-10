# Blend v2.0.0 WASM provenance

| File | Source | SHA-256 |
|---|---|---|
| `pool.wasm` | GitHub release `v2.0.0_pool_cli22.0.1` (blend-capital/blend-contracts-v2), `pool_v2.0.0.wasm` | `a41fc53d…1350e` |
| `backstop.wasm` | release `v2.0.0_backstop_cli22.0.1`, `backstop_v2.0.0.wasm` | `c1f4502a…ffbc2` |
| `pool_factory.wasm` | release `v2.0.0_pool-factory_cli22.0.1`, `pool-factory_v2.0.0.wasm` | `31328050…55ca9` |
| `emitter.wasm` | crates.io `blend-contract-sdk` 2.22.0, `wasm/emitter.wasm` | `438a5528…e7b89` |
| `comet.wasm` | crates.io `blend-contract-sdk` 2.22.0, `wasm/comet.wasm` | `5d721fa5…36dd8` |

The pool, backstop and pool-factory files in `blend-contract-sdk` 2.22.0 are byte-identical to the
release assets above. Full hashes: `SHA256SUMS`. Re-verify with `shasum -a 256 -c SHA256SUMS`.

These binaries are loaded only by tests in this crate. Nothing here is deployed.

## Mainnet match (verified 2026-11-29, `stellar contract fetch` + SHA-256)

| Mainnet pool | Role | Code hash |
|---|---|---|
| `CBAKAZUEJBAFA2DCGBRS2WKJT3FNIMJBHTFL76AY7XMAVEINQNNIQWAO` (v2.1 Fixed) | BlendSupplyAdapter target | `a41fc53d…1350e` = `pool.wasm` |
| `CAJJZSGMMM3PD7N33TAPHGBUGTB43OC73HVIK2L2G6BNGGGYOSSYBXBD` (v2 Fixed, status 3) | House-line liquidation target | `a41fc53d…1350e` = `pool.wasm` |

Both pools we integrate with run byte-for-byte the pool WASM these tests load.

## Blend v2 forks (other liquidation venues, contracts #48)

Fetched from mainnet with `stellar contract fetch` (read-only). Loaded only by `src/venues.rs`.

| File | Mainnet pool(s) | Protocol | SHA-256 |
|---|---|---|---|
| `precept_pool.wasm` | `CBH2ITLUBJ7H5A4ZZOWCUJ6LSXSDVN3LAMKVJ3JWIQ6TT5YCYVNA2LDH` (dejaaa-usdc), `CB3EELUOCAXATRGECNKX4YBOMJ7G3GMDC6C2DFVJ6VLPFO35FHGBBULJ` (earnusdc-usdc): same code | Templar Precept (Templar-Protocol/precept) | `acf7a128…728086` |
| `blnt_v3_pool.wasm` | `CACSQWCMKG45TUHCQ3LXHOB7YEEJH4W376ZHQPXH2IZ3TE4NJHFZMCY7` (Fixed), `CAUTPSQDAJEUV5XEU3EXFVYRGDJLEJGVTFJCFZCSPTDCREAMZ573VF4D` (YieldBlent): same code | BLNT V3 (BLNT-Protocol/blnt-contracts-v3) | `0e4f8f45…da1e7356` |

Interface diff against `pool.wasm`:
- Precept: identical apart from `ReserveConfig.min_position`.
- BLNT V3: `submit_with_allowance`, `new_auction`, `get_auction`, `get_positions` and `Request` are unchanged. It adds an `access_controller` constructor argument and forced-exit, clawback and reconcile entrypoints.

The tests mock the backstop: user liquidations never call it, and the forks read it only for the admin status checks.
