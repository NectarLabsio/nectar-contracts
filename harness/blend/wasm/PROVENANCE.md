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
