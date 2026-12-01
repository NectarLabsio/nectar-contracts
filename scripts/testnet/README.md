# Testnet scripts

Reproducible deployment and end-to-end checks on Stellar testnet. Requires Node ≥ 20 and the optimized WASM (`stellar contract build` at the repo root).

```bash
cd scripts/testnet
npm ci
npm run deploy   # → deployments/testnet.json
npm run e2e      # → deployments/testnet-e2e.json (about 25 minutes: the Blend auction matures over 200 ledgers)
```

Both scripts are idempotent and resumable. Contracts sit at deterministic addresses (deployer + salt), and finished steps are recorded in the JSON files, so a re-run picks up where it stopped.

**Keys** are generated on first run into `~/.nectar/testnet-keys.json` (mode 0600; the directory is 0700) and funded by friendbot. They never go anywhere else, and the scripts never print them.

**What gets deployed:**
- Test USDC and BLND, issued by the deployer. Native XLM is the collateral.
- A Blend v2.0.0 instance from the vendored WASM in `harness/blend/wasm` (emitter, Comet BLND:USDC, backstop, pool factory, and a USDC/XLM pool).
- Testnet stand-ins from `testnet/`: two settable SEP-40 oracles (external and DEX feed) and a fixed-rate Soroswap-compatible router. These exist so prices can move on demand; they are never deployed to mainnet and are outside audit scope.
- Nectar core with the SPEC §8 launch parameters (`adapter_buffer_bps = 2000`), wired by the deployer and then handed to the Timelock with `set_admin`. The Timelock's admin is a 3-of-5 multisig; the guardian is a 2-of-3 multisig.

Results and transaction links are in [`docs/TESTNET.md`](../../docs/TESTNET.md).
