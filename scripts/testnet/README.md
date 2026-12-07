# Testnet scripts

Reproducible deployment and end-to-end checks on Stellar testnet. Requires Node ≥ 20 and the optimized WASM (`stellar contract build` at the repo root).

```bash
cd scripts/testnet
npm ci
npm run deploy   # → deployments/testnet.json
npm run e2e      # → deployments/testnet-e2e.json (about 25 minutes: the Blend auction matures over 200 ledgers)
npm run stress   # → deployments/testnet-stress.json (about 3 hours: two 1h cooldowns between phases)
npm run report   # → docs/TESTNET.md
```

`stress.mjs` creates up to 50 funded accounts and runs concurrent deposits and withdrawals, every limit and cap at its exact boundary, the execute guards, pause, breaker, adapter buffer and illiquidity cases, and real liquidations through the house line. It records each operation's outcome, error code, fee charged, simulated resources and confirmation latency. Anything that moves an oracle price, the router rate, the pause flag or the breaker runs under the shared mutex directory `/Volumes/nectarlabs-ws/testnet.lock` (override with `NECTAR_TESTNET_LOCK`), and prices are restored to USDC 1.00 / XLM 0.12 before the lock is released. `--only phase1|phase2` stops after a phase; re-running resumes.

Both scripts are idempotent and resumable. Contracts sit at deterministic addresses (deployer + salt), and finished steps are recorded in the JSON files, so a re-run picks up where it stopped.

**Keys** are generated on first run into `~/.nectar/testnet-keys.json` (mode 0600; the directory is 0700) and funded by friendbot. They never go anywhere else, and the scripts never print them.

**What gets deployed:**
- Test USDC and BLND, issued by the deployer. Native XLM is the collateral.
- A Blend v2.0.0 instance from the vendored WASM in `harness/blend/wasm` (emitter, Comet BLND:USDC, backstop, pool factory, and a USDC/XLM pool).
- Testnet stand-ins from `testnet/`: two settable SEP-40 oracles (external and DEX feed) and a fixed-rate Soroswap-compatible router. These exist so prices can move on demand; they are never deployed to mainnet and are outside audit scope.
- Nectar core with the SPEC §8 launch parameters (`adapter_buffer_bps = 2000`), wired by the deployer and then handed to the Timelock with `set_admin`. The Timelock's admin is a 3-of-5 multisig; the guardian is a 2-of-3 multisig.

Results and transaction links are in [`docs/TESTNET.md`](../../docs/TESTNET.md).
