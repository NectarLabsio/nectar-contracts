// Reproducible Nectar v2 testnet deployment.
//
//   cd scripts/testnet && npm ci && npm run deploy
//
// Idempotent: every contract lives at a deterministic address (deployer + salt), so a re-run
// skips what already exists and finishes what doesn't. Output: deployments/testnet.json.
//
// Order (SPEC §4, "Deploy order"):
//   1. Accounts: deployer, admin multisig (3-of-5), guardian multisig (2-of-3).
//   2. Test assets: USDC and BLND issued by the deployer; native XLM as collateral.
//   3. Testnet stand-ins: two settable SEP-40 oracles (external + DEX feed) and a fixed-rate
//      router (testnet/mock-*; never on mainnet).
//   4. A Blend v2.0.0 instance from the vendored WASM (harness/blend/wasm), with a USDC/XLM pool.
//   5. Nectar core with the deployer as admin, wired with SPEC §8 launch parameters.
//   6. set_admin(Timelock) on all four core contracts. The deployer is left with no power over
//      Nectar; the Timelock's admin is the 3-of-5 multisig.

import {
  S, U, log, keys, fund, sendClassic, invoke, view, deploy, upload, sac, saltFor, contractIdFor,
  contractExists, sendOp, explorer, usdcHolder, readJson, writeJson, ROOT, PASSPHRASE, sha256, wasmPath,
} from './lib.mjs';
import fs from 'node:fs';
import path from 'node:path';

const OUT = path.join(ROOT, 'deployments', 'testnet.json');
const HORIZON = 'https://horizon-testnet.stellar.org';
const DAY = 86_400n;

const K = keys([
  'deployer',
  'admin_msig', 'admin_s1', 'admin_s2', 'admin_s3', 'admin_s4', 'admin_s5',
  'guardian_msig', 'guardian_s1', 'guardian_s2', 'guardian_s3',
  'seed_junior', 'seed_senior_1', 'seed_senior_2',
]);
const D = K.deployer;
const dp = D.publicKey();
const state = readJson(OUT, { network: 'testnet', steps: {} });
const save = () => writeJson(OUT, state);

/** Run `fn` once; remember its result in deployments/testnet.json. */
async function step(name, fn) {
  if (state.steps[name] !== undefined) return state.steps[name];
  const r = await fn();
  state.steps[name] = r ?? true;
  save();
  return state.steps[name];
}

const addr = (a) => ({ tag: 'Stellar', values: [a] });
/** Stellar Asset Contract call by the deployer (the issuer and SAC admin of the test assets). */
const sacCall = (c, fn, ...args) => sendOp(dp, [D], new S.Contract(c).call(fn, ...args));

// ------------------------------------------------------------------ 1. accounts

async function multisig(name, signerNames, threshold) {
  const acct = K[name];
  await fund(acct.publicKey());
  const info = await (await fetch(`${HORIZON}/accounts/${acct.publicKey()}`)).json();
  const configured = info.thresholds?.med_threshold === threshold && info.signers?.length === signerNames.length + 1;
  if (!configured) {
    const ops = signerNames.map((s) =>
      S.Operation.setOptions({ signer: { ed25519PublicKey: K[s].publicKey(), weight: 1 } }),
    );
    ops.push(S.Operation.setOptions({
      masterWeight: 0, lowThreshold: threshold, medThreshold: threshold, highThreshold: threshold,
    }));
    await sendClassic(acct.publicKey(), [acct], ops);
    log(`${name}: ${threshold}-of-${signerNames.length}, master key disabled`);
  }
  return acct.publicKey();
}

// ------------------------------------------------------------------ main

log(`deployer ${dp}`);
await fund(dp);
state.accounts = {
  deployer: dp,
  admin_multisig: await multisig('admin_msig', ['admin_s1', 'admin_s2', 'admin_s3', 'admin_s4', 'admin_s5'], 3),
  guardian_multisig: await multisig('guardian_msig', ['guardian_s1', 'guardian_s2', 'guardian_s3'], 2),
};
save();

// 2. assets ---------------------------------------------------------
const usdcAsset = new S.Asset('USDC', dp);
const blndAsset = new S.Asset('BLND', dp);
const usdc = await sac(dp, D, usdcAsset);
const blnd = await sac(dp, D, blndAsset);
const xlm = await sac(dp, D, S.Asset.native());
state.assets = { usdc, usdc_classic: `USDC:${dp}`, blnd, xlm };
save();

// 3. testnet stand-ins ---------------------------------------------
const oracleExt = await deploy(D, 'mock-oracle-external', 'nectar_mock_oracle', { admin: dp });
const oracleDex = await deploy(D, 'mock-oracle-dex', 'nectar_mock_oracle', { admin: dp });
const router = await deploy(D, 'mock-router', 'nectar_mock_router', { admin: dp });
for (const o of [oracleExt, oracleDex]) {
  await invoke(dp, [D], o, 'nectar_mock_oracle', 'set_price', { asset: addr(usdc), price: 1n * U });
  await invoke(dp, [D], o, 'nectar_mock_oracle', 'set_price', { asset: addr(xlm), price: 1_200_000n });
}
await step('router_funded', async () => (await sacCall(usdc, 'mint',
  S.nativeToScVal(router, { type: 'address' }), S.nativeToScVal(100_000n * U, { type: 'i128' }))).hash);
await step('router_rate', () => invoke(dp, [D], router, 'nectar_mock_router', 'set_rate', { num: 1_200_000n, den: 10_000_000n }).then((r) => r.hash));
state.testnet_mocks = { oracle_external: oracleExt, oracle_dex: oracleDex, router };
save();

// 4. Blend v2.0.0 ---------------------------------------------------
const backstopId = contractIdFor(dp, saltFor('blend-backstop'));
const factoryId = contractIdFor(dp, saltFor('blend-pool-factory'));
const emitter = await deploy(D, 'blend-emitter', 'emitter');
const comet = await deploy(D, 'blend-comet', 'comet');
await step('comet_init', async () => (await invoke(dp, [D], comet, 'comet', 'init', {
  controller: dp, tokens: [blnd, usdc], weights: [8_000_000n, 2_000_000n],
  balances: [1_000n * U, 25n * U], swap_fee: 30_000n,
})).hash);
await step('comet_join', async () => (await invoke(dp, [D], comet, 'comet', 'join_pool', {
  pool_amount_out: 199_900n * U, max_amounts_in: [2_000_000n * U, 50_000n * U], user: dp,
})).hash);
await step('blnd_admin_to_emitter', async () => (await sacCall(blnd, 'set_admin',
  S.nativeToScVal(emitter, { type: 'address' }))).hash);
await step('emitter_init', async () => (await invoke(dp, [D], emitter, 'emitter', 'initialize', {
  blnd_token: blnd, backstop: backstopId, backstop_token: comet,
})).hash);
const backstop = await deploy(D, 'blend-backstop', 'backstop', {
  backstop_token: comet, emitter, blnd_token: blnd, usdc_token: usdc, pool_factory: factoryId, drop_list: [],
});
const poolHash = await upload(dp, D, 'pool');
const factory = await deploy(D, 'blend-pool-factory', 'pool_factory', {
  pool_init_meta: { backstop, blnd_id: blnd, pool_hash: Buffer.from(poolHash, 'hex') },
});
if (backstop !== backstopId || factory !== factoryId) throw new Error('precomputed Blend addresses do not match');
const blendPool = await step('blend_pool', async () => (await invoke(dp, [D], factory, 'pool_factory', 'deploy', {
  admin: dp, name: 'nectar-testnet', salt: saltFor('blend-pool'), oracle: oracleExt,
  backstop_take_rate: 1_000_000, max_positions: 4, min_collateral: 1n * U,
})).value);
const reserve = (index) => ({
  decimals: 7, c_factor: 7_500_000, l_factor: 7_500_000, util: 7_500_000, max_util: 9_500_000,
  r_base: 100_000, r_one: 500_000, r_two: 5_000_000, r_three: 15_000_000, reactivity: 20,
  index, supply_cap: 100_000_000n * U, enabled: true,
});
for (const [i, a] of [[0, usdc], [1, xlm]]) {
  await step(`reserve_${i}`, async () => {
    await invoke(dp, [D], blendPool, 'pool', 'queue_set_reserve', { asset: a, metadata: reserve(i) });
    return (await invoke(dp, [D], blendPool, 'pool', 'set_reserve', { asset: a })).hash;
  });
}
await step('backstop_deposit', async () => (await invoke(dp, [D], backstop, 'backstop', 'deposit', {
  from: dp, pool_address: blendPool, amount: 50_000n * U,
})).hash);
await step('blend_active', async () => {
  await invoke(dp, [D], blendPool, 'pool', 'set_status', { pool_status: 3 });
  return (await invoke(dp, [D], blendPool, 'pool', 'update_status')).hash;
});
state.blend = {
  version: 'v2.0.0 (vendored WASM, harness/blend/wasm)', emitter, comet, backstop, pool_factory: factory,
  pool: blendPool, pool_wasm_hash: poolHash,
};
save();

// 5. Nectar core ----------------------------------------------------
const guardian = state.accounts.guardian_multisig;
const timelock = await deploy(D, 'timelock', 'timelock', {
  config: { admin: state.accounts.admin_multisig, standard_delay: 48n * 3_600n, upgrade_delay: 7n * DAY },
});
const registry = await deploy(D, 'operator-registry', 'operator_registry', {
  config: { admin: dp, guardian, usdc, min_bond: 1_000n * U, unbonding_secs: 7n * DAY },
});
const POOL_CONFIG = {
  usdc, admin: dp, guardian,
  senior_cap: 50_000n * U, junior_cap: 1_000_000n * U, senior_daily_limit: 10_000n * U, cooldown_secs: 3_600n,
  min_coverage_bps: 1_000, min_junior_ratio_bps: 1_000,
  fee_base_bps: 0, fee_premium_bps: 1_500, fee_discount_bps: 1_000, keeper_bps: 1_000,
  junior_weight: 3, capacity_bps: 10_000, premium_grace_secs: DAY, adapter_buffer_bps: 2_000,
};
const pool = await deploy(D, 'nectar-pool', 'nectar_pool', { config: POOL_CONFIG });
const adapter = await deploy(D, 'blend-supply-adapter', 'blend_supply_adapter', {
  config: { pool, blend_pool: blendPool, usdc, admin: dp, cap: 25_000n * U, max_util_bps: 9_500 },
});
const executor = await deploy(D, 'blend-liquidation-executor', 'blend_liquidation_executor', {
  config: { pool, usdc, admin: dp, reflector: oracleExt, blend_pools: [blendPool] },
});

// Wiring, while the deployer is still admin.
const isAdmin = async (c, sp) => (await view(dp, c, sp, 'config')).admin === dp;
if (await isAdmin(pool, 'nectar_pool')) {
  await step('wire_registry', async () => {
    await invoke(dp, [D], registry, 'operator_registry', 'set_pool', { pool });
    return (await invoke(dp, [D], pool, 'nectar_pool', 'set_registry', { registry })).hash;
  });
  await step('wire_oracles', async () => (await invoke(dp, [D], pool, 'nectar_pool', 'set_oracles', {
    oracles: { external: oracleExt, dex: oracleDex },
  })).hash);
  await step('wire_collateral', async () => {
    await invoke(dp, [D], pool, 'nectar_pool', 'set_collateral', {
      collateral: xlm,
      cfg: { external_asset: addr(xlm), dex_feed: { tag: 'Asset', values: [addr(xlm)] }, max_deviation_bps: 500, max_staleness_secs: 600n },
    });
    return (await invoke(dp, [D], pool, 'nectar_pool', 'set_collateral_cap', { collateral: xlm, cap: 25_000n * U })).hash;
  });
  await step('wire_adapter', async () => (await invoke(dp, [D], pool, 'nectar_pool', 'set_adapter', { adapter })).hash);
  await step('wire_route', async () => (await invoke(dp, [D], executor, 'blend_liquidation_executor', 'set_route', {
    collateral: xlm,
    route: { router, oracle_asset: addr(xlm), max_slippage_bps: 200, max_staleness_secs: 600n },
  })).hash);
  // A line needs capacity (committed ≤ pool assets, junior ≥ 10% of committed), so seed the
  // pool first: junior 5,000 (the launch seed) and two senior deposits of 10,000 (the per-address
  // daily limit). On mainnet the house line is likewise created only once deposits cover it.
  await step('seed_deposits', async () => {
    const j = K.seed_junior, s1 = K.seed_senior_1, s2 = K.seed_senior_2;
    await usdcHolder(D, j, usdc, 5_000n * U);
    await usdcHolder(D, s1, usdc, 10_000n * U);
    await usdcHolder(D, s2, usdc, 10_000n * U);
    const out = {};
    out.junior = (await invoke(j.publicKey(), [j], pool, 'nectar_pool', 'junior_deposit', { from: j.publicKey(), assets: 5_000n * U })).hash;
    out.senior_1 = (await invoke(s1.publicKey(), [s1], pool, 'nectar_pool', 'deposit', { from: s1.publicKey(), assets: 10_000n * U })).hash;
    out.senior_2 = (await invoke(s2.publicKey(), [s2], pool, 'nectar_pool', 'deposit', { from: s2.publicKey(), assets: 10_000n * U })).hash;
    return out;
  });
  await step('house_line', async () => {
    const now = BigInt(Math.floor(Date.now() / 1000));
    const r = await invoke(dp, [D], pool, 'nectar_pool', 'create_line', {
      params: {
        market: blendPool, collateral: xlm, executor, mode: 0, // Mode::Atomic
        notional_cap: 25_000n * U, per_exec_cap: 5_000n * U, haircut_bps: 1_000, discount_floor_bps: 200,
        premium_bps_per_year: 0, payer: undefined, expiry: now + 365n * DAY,
      },
    });
    return { id: r.value, tx: r.hash };
  });
}

// 6. Hand admin to the Timelock --------------------------------------
const core = [
  ['nectar_pool', pool], ['operator_registry', registry],
  ['blend_supply_adapter', adapter], ['blend_liquidation_executor', executor],
];
for (const [sp, c] of core) {
  if (await isAdmin(c, sp)) {
    const r = await invoke(dp, [D], c, sp, 'set_admin', { admin: timelock });
    state.steps[`handoff_${sp}`] = r.hash;
    save();
    log(`${sp}: admin → Timelock`);
  }
}
for (const [sp, c] of core) {
  const a = (await view(dp, c, sp, 'config')).admin;
  if (a !== timelock) throw new Error(`${sp} admin is ${a}, expected the Timelock`);
}
const tlAdmin = (await view(dp, timelock, 'timelock', 'config')).admin;
if (tlAdmin !== state.accounts.admin_multisig) throw new Error('Timelock admin is not the admin multisig');

// Record ------------------------------------------------------------
const hashes = {};
for (const n of ['nectar_pool', 'operator_registry', 'timelock', 'blend_supply_adapter', 'blend_liquidation_executor', 'nectar_mock_oracle', 'nectar_mock_router']) {
  hashes[n] = sha256(fs.readFileSync(wasmPath(n))).toString('hex');
}
Object.assign(state, {
  network: 'testnet',
  passphrase: PASSPHRASE,
  nectar: { pool, operator_registry: registry, timelock, blend_supply_adapter: adapter, blend_liquidation_executor: executor },
  wasm_sha256: hashes,
  parameters: {
    pool: Object.fromEntries(Object.entries(POOL_CONFIG).filter(([k]) => !['usdc', 'admin', 'guardian'].includes(k))),
    adapter: { cap: (25_000n * U).toString(), max_util_bps: 9_500 },
    collateral_xlm: { cap: (25_000n * U).toString(), max_deviation_bps: 500, max_staleness_secs: 600 },
    route_xlm: { max_slippage_bps: 200, max_staleness_secs: 600 },
    registry: { min_bond: (1_000n * U).toString(), unbonding_secs: (7n * DAY).toString() },
    timelock: { standard_delay: (48n * 3_600n).toString(), upgrade_delay: (7n * DAY).toString() },
  },
  roles: {
    nectar_admin: 'Timelock (all four core contracts)',
    timelock_admin: `${state.accounts.admin_multisig} (3-of-5)`,
    guardian: `${guardian} (2-of-3)`,
    deployer: 'no remaining power over Nectar; admin of the testnet stand-ins and the test Blend pool',
  },
});
save();
log('done →', path.relative(ROOT, OUT));
for (const [k, v] of Object.entries(state.nectar)) log(`${k.padEnd(28)} ${explorer(v)}`);
