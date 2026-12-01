// End-to-end scenario against the testnet deployment (deployments/testnet.json).
//
//   cd scripts/testnet && npm run e2e
//
// 1. Blend lender supplies; the pool supplies idle cash to the adapter (permissionless).
// 2. An operator bonds 1,000 USDC in the registry.
// 3. A Blend borrower posts XLM and borrows USDC; XLM falls 0.12 → 0.09; anyone opens the
//    liquidation auction.
// 4. While the auction matures (~200 ledgers), breaker manipulation tests: healthy feeds can't
//    be tripped; a stale price trips (anyone); feed deviation > 5% trips (anyone); withdrawals
//    still work while tripped; only the guardian 2-of-3 multisig can clear, and only once healthy.
// 5. The operator calls `execute` on the house line: the executor fills the auction, sells the
//    XLM and returns principal + profit in one transaction. Checked: profit > 0, pool cash delta,
//    executor ends empty, waterfall sums to profit, Blend debt shrank, telemetry, solvency.
// 6. Governance: the deployer can't change anything; the Timelock admin is 3-of-5 (2 signatures
//    are rejected); a queued `set_config` waits 48h; the multisig cancels it.
//
// Resumable: finished steps are recorded in deployments/testnet-e2e.json.

import {
  S, U, log, keys, fund, invoke, view, trySim, sendOp, server, explorer, readJson, writeJson,
  ROOT, PASSPHRASE, spec, usdcHolder,
} from './lib.mjs';
import path from 'node:path';

const DEP = readJson(path.join(ROOT, 'deployments', 'testnet.json'));
const OUT = path.join(ROOT, 'deployments', 'testnet-e2e.json');
const st = readJson(OUT, { steps: {}, checks: [] });
const save = () => writeJson(OUT, st);
const K = keys([
  'deployer', 'admin_msig', 'admin_s1', 'admin_s2', 'admin_s3', 'guardian_msig', 'guardian_s1', 'guardian_s2',
  'seed_senior_1', 'lender', 'borrower', 'operator',
]);
const D = K.deployer, dp = D.publicKey();
const { usdc, xlm } = DEP.assets;
const { pool, operator_registry: registry, timelock, blend_supply_adapter: adapter, blend_liquidation_executor: executor } = DEP.nectar;
const { oracle_external: oExt, oracle_dex: oDex, router } = DEP.testnet_mocks;
const blend = DEP.blend.pool;
const lineId = BigInt(DEP.steps.house_line.id); // stored as a string in JSON
const A = (a) => ({ tag: 'Stellar', values: [a] });
const addrV = (a) => S.nativeToScVal(a, { type: 'address' });

async function step(name, fn) {
  if (st.steps[name] !== undefined) return st.steps[name];
  const r = await fn();
  st.steps[name] = r ?? true;
  save();
  return st.steps[name];
}
function check(name, ok, detail = '') {
  st.checks = st.checks.filter((c) => c.name !== name);
  st.checks.push({ name, ok: !!ok, detail: String(detail) });
  save();
  log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`);
  if (!ok) throw new Error(`check failed: ${name}`);
}

/** Read-only call to a contract without a spec (SAC balances). */
async function raw(contract, fn, ...args) {
  const acct = await server.getAccount(dp);
  const tx = new S.TransactionBuilder(acct, { fee: '100', networkPassphrase: PASSPHRASE })
    .addOperation(new S.Contract(contract).call(fn, ...args)).setTimeout(60).build();
  const s = await server.simulateTransaction(tx);
  if (S.rpc.Api.isSimulationError(s)) throw new Error(`${fn}: ${s.error}`);
  return S.scValToNative(s.result.retval);
}
const bal = (token, who) => raw(token, 'balance', addrV(who)).then(BigInt);
const P = (c, fn, args) => view(dp, pool, 'nectar_pool', fn, args);
const ledger = async () => (await server.getLatestLedger()).sequence;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
// Spec-decoded Soroban maps arrive as [[key, value], …] arrays (or Map/objects); keys compared as strings.
const entries = (m) => (m instanceof Map ? [...m.entries()] : Array.isArray(m) ? m : Object.entries(m ?? {}));
const get = (m, k) => entries(m).find(([key]) => String(key) === String(k))?.[1];

async function setPrices(xlmExt, xlmDex = xlmExt) {
  for (const [o, p] of [[oExt, xlmExt], [oDex, xlmDex]]) {
    await invoke(dp, [D], o, 'nectar_mock_oracle', 'set_price', { asset: A(usdc), price: 1n * U });
    await invoke(dp, [D], o, 'nectar_mock_oracle', 'set_price', { asset: A(xlm), price: p });
  }
}
const guardian = () => [st.guardianSource, [K.guardian_s1, K.guardian_s2]];
st.guardianSource = K.guardian_msig.publicKey();

// ------------------------------------------------------------------ 1–2. liquidity and operator
const lender = K.lender, borrower = K.borrower, op = K.operator;
await step('lender_supply', async () => {
  await usdcHolder(D, lender, usdc, 20_000n * U);
  return (await invoke(lender.publicKey(), [lender], blend, 'pool', 'submit', {
    from: lender.publicKey(), spender: lender.publicKey(), to: lender.publicKey(),
    requests: [{ request_type: 0, address: usdc, amount: 20_000n * U }],
  })).hash;
});
await step('adapter_supply', async () => {
  await setPrices(1_200_000n);
  const r = await invoke(lender.publicKey(), [lender], pool, 'nectar_pool', 'supply_to_adapter', { amount: 10_000n * U });
  return { tx: r.hash, principal: r.value };
});
check('adapter holds principal in Blend', BigInt(await view(dp, adapter, 'blend_supply_adapter', 'total_managed_assets')) >= 10_000n * U - 2n,
  `managed ${await view(dp, adapter, 'blend_supply_adapter', 'total_managed_assets')}`);
await step('operator_register', async () => {
  await usdcHolder(D, op, usdc, 1_000n * U);
  return (await invoke(op.publicKey(), [op], registry, 'operator_registry', 'register', {
    operator: op.publicKey(), name: 'testnet-keeper-1', bond: 1_000n * U,
  })).hash;
});
check('operator is active', await view(dp, registry, 'operator_registry', 'is_active', { operator: op.publicKey() }));

// ------------------------------------------------------------------ 3. borrower and auction
await step('borrower_position', async () => {
  await usdcHolder(D, borrower, usdc, 0n);
  await setPrices(1_200_000n);
  return (await invoke(borrower.publicKey(), [borrower], blend, 'pool', 'submit', {
    from: borrower.publicKey(), spender: borrower.publicKey(), to: borrower.publicKey(),
    requests: [
      { request_type: 2, address: xlm, amount: 9_000n * U },
      { request_type: 4, address: usdc, amount: 590n * U },
    ],
  })).hash;
});
const auction = await step('auction', async () => {
  await setPrices(900_000n);
  for (let pct = 100; pct >= 1; pct--) {
    const args = { auction_type: 0, user: borrower.publicKey(), bid: [usdc], lot: [xlm], percent: pct };
    if ((await trySim(dp, blend, 'pool', 'new_auction', args)).ok) {
      const r = await invoke(dp, [D], blend, 'pool', 'new_auction', args);
      const a = await view(dp, blend, 'pool', 'get_auction', { auction_type: 0, user: borrower.publicKey() });
      return { tx: r.hash, pct, block: Number(a.block) };
    }
  }
  throw new Error('no valid liquidation size');
});
log(`auction at ledger ${auction.block} (${auction.pct}%); fill at ${auction.block + 200}`);

// ------------------------------------------------------------------ 4. breaker tests while waiting
await step('breaker_healthy_cannot_trip', async () => {
  await setPrices(900_000n);
  const d = await trySim(lender.publicKey(), pool, 'nectar_pool', 'trip_deviation', { collateral: xlm });
  const s = await trySim(lender.publicKey(), pool, 'nectar_pool', 'trip_stale', { collateral: xlm });
  check('healthy feeds: trip_deviation and trip_stale refused', !d.ok && !s.ok);
  return { refreshed_at: Date.now() };
});
await step('breaker_stale', async () => {
  const since = st.steps.breaker_healthy_cannot_trip.refreshed_at;
  const wait = since + 615_000 - Date.now();
  if (wait > 0) {
    log(`waiting ${Math.ceil(wait / 1000)}s for prices to go stale (600s)`);
    await sleep(wait);
  }
  const r = await invoke(lender.publicKey(), [lender], pool, 'nectar_pool', 'trip_stale', { collateral: xlm });
  check('stale price: anyone can trip', await P(0, 'collateral_paused', { collateral: xlm }), r.hash);
  // Clearing needs a healthy condition first, then the guardian.
  const early = await trySim(st.guardianSource, pool, 'nectar_pool', 'clear_breaker', { caller: st.guardianSource, collateral: xlm });
  check('clear refused while still stale', !early.ok);
  await setPrices(900_000n);
  const notGuardian = await trySim(lender.publicKey(), pool, 'nectar_pool', 'clear_breaker', { caller: lender.publicKey(), collateral: xlm });
  check('non-guardian cannot clear', !notGuardian.ok);
  const c = await invoke(...guardian(), pool, 'nectar_pool', 'clear_breaker', { caller: st.guardianSource, collateral: xlm });
  check('guardian 2-of-3 clears once healthy', !(await P(0, 'collateral_paused', { collateral: xlm })), c.hash);
  return { trip: r.hash, clear: c.hash };
});
await step('breaker_deviation', async () => {
  await setPrices(900_000n, 1_000_000n); // DEX feed 11% above external
  // Resumable: an earlier run may already have tripped it; reuse that transaction.
  const r = (await P(0, 'collateral_paused', { collateral: xlm })) && st.devTrip
    ? { hash: st.devTrip }
    : await invoke(lender.publicKey(), [lender], pool, 'nectar_pool', 'trip_deviation', { collateral: xlm });
  st.devTrip = r.hash;
  check('feed deviation 11% > 5%: anyone can trip', await P(0, 'collateral_paused', { collateral: xlm }), r.hash);
  const ex = await trySim(op.publicKey(), pool, 'nectar_pool', 'execute', {
    id: lineId, operator: op.publicKey(), amount: 1n * U, params: Buffer.alloc(0),
  });
  check('execute refused while tripped (CollateralPaused = 18)', !ex.ok && /#18\)/.test(ex.error), ex.error?.slice(0, 80));
  await setPrices(900_000n);
  const c = await invoke(...guardian(), pool, 'nectar_pool', 'clear_breaker', { caller: st.guardianSource, collateral: xlm });
  check('guardian clears after feeds agree', !(await P(0, 'collateral_paused', { collateral: xlm })), c.hash);
  return { trip: r.hash, clear: c.hash };
});

// ------------------------------------------------------------------ 5. the liquidation
for (;;) {
  const l = await ledger();
  if (l >= auction.block + 200) break;
  log(`ledger ${l}, ${auction.block + 200 - l} to go`);
  await sleep(Math.min(60_000, (auction.block + 200 - l) * 5_500));
}
await step('liquidation', async () => {
  await setPrices(900_000n);
  await invoke(dp, [D], router, 'nectar_mock_router', 'set_rate', { num: 895n, den: 10_000n }); // 0.0895 vs oracle 0.09
  const a = await view(dp, blend, 'pool', 'get_auction', { auction_type: 0, user: borrower.publicKey() });
  const bidD = BigInt(get(a.bid, usdc));
  const lotB = BigInt(get(a.lot, xlm));
  const repay = (bidD * 102n) / 100n;
  const before = {
    cash: await bal(usdc, pool), keeper: await bal(usdc, op.publicKey()),
    s: BigInt(await P(0, 'total_assets')), j: BigInt(await P(0, 'junior_total_assets')), fees: BigInt(await P(0, 'fees_accrued')),
    liab: BigInt(get((await view(dp, blend, 'pool', 'get_positions', { address: borrower.publicKey() })).liabilities, 0) ?? 0),
  };
  const f = (o) => S.xdr.ScVal.scvMap(Object.keys(o).sort().map((k) => new S.xdr.ScMapEntry({ key: S.xdr.ScVal.scvSymbol(k), val: o[k] })));
  const deadline = BigInt(Math.floor(Date.now() / 1000) + 300);
  const params = f({
    blend_pool: addrV(blend), user: addrV(borrower.publicKey()), fill_pct: S.nativeToScVal(100, { type: 'u32' }),
    collateral: addrV(xlm), repay: S.nativeToScVal(repay, { type: 'i128' }), deadline: S.nativeToScVal(deadline, { type: 'u64' }),
  }).toXDR();
  const r = await invoke(op.publicKey(), [op], pool, 'nectar_pool', 'execute', {
    id: lineId, operator: op.publicKey(), amount: repay, params,
  });
  const profit = BigInt(r.value);
  const after = {
    cash: await bal(usdc, pool), keeper: await bal(usdc, op.publicKey()),
    s: BigInt(await P(0, 'total_assets')), j: BigInt(await P(0, 'junior_total_assets')), fees: BigInt(await P(0, 'fees_accrued')),
    liab: BigInt(get((await view(dp, blend, 'pool', 'get_positions', { address: borrower.publicKey() })).liabilities, 0) ?? 0),
  };
  const keeper = after.keeper - before.keeper;
  log(`bid ${bidD}, lot ${lotB}, repay ${repay}, profit ${profit}, keeper ${keeper}`);
  check('execute returned a profit', profit > 0n, `${profit} base units`);
  check('keeper share paid to the operator', keeper > 0n, keeper);
  check('pool cash = before + profit − keeper', after.cash === before.cash + profit - keeper);
  check('executor holds no USDC', (await bal(usdc, executor)) === 0n);
  check('executor holds no XLM', (await bal(xlm, executor)) === 0n);
  const ds = after.s - before.s, dj = after.j - before.j, df = after.fees - before.fees;
  check('waterfall: senior + junior + fee + keeper = profit', ds + dj + df + keeper === profit, `${ds} + ${dj} + ${df} + ${keeper}`);
  check('senior and junior both earned', ds > 0n && dj > 0n);
  check('Blend debt shrank', after.liab < before.liab, `${before.liab} → ${after.liab}`);
  const exPos = await view(dp, blend, 'pool', 'get_positions', { address: executor });
  const empty = (m) => entries(m).every(([, v]) => BigInt(v) === 0n);
  check('executor kept no Blend position', empty(exPos.liabilities) && empty(exPos.collateral));
  check('registry recorded the execution', Number((await view(dp, registry, 'operator_registry', 'operator', { operator: op.publicKey() })).executions) >= 1);
  return { tx: r.hash, pct: auction.pct, bid: bidD, lot: lotB, repay, profit, keeper, senior: ds, junior: dj, fee: df };
});

await step('solvency', async () => {
  const cash = await bal(usdc, pool);
  const obligations = BigInt(await P(0, 'obligations'));
  const [principal] = (await P(0, 'adapter_position')).map(BigInt); // (principal, unbooked yield)
  check('solvency: cash + adapter principal ≥ obligations', cash + principal >= obligations, `${cash} + ${principal} ≥ ${obligations}`);
  return { cash, principal, obligations };
});

// ------------------------------------------------------------------ 6. governance
await step('governance', async () => {
  const cfg = await P(0, 'config');
  // Simulation records auth rather than enforcing it, so this is tested by submitting.
  let refused = '';
  try {
    await invoke(dp, [D], pool, 'nectar_pool', 'set_config', { config: { ...cfg, senior_cap: 60_000n * U } });
  } catch (e) {
    refused = e.message;
  }
  check('deployer can no longer change the pool (admin is the Timelock)', refused && cfg.admin === timelock, refused.slice(0, 90));
  const queueOp = () => new S.Contract(timelock).call('queue', ...spec('timelock').funcArgsToScVals('queue', {
    target: pool, func: 'set_config',
    args: [spec('nectar_pool').funcArgsToScVals('set_config', { config: { ...cfg, senior_cap: 60_000n * U } })[0]],
  }));
  const ms = K.admin_msig.publicKey();
  let twoSig = '';
  try {
    await sendOp(ms, [K.admin_s1, K.admin_s2], queueOp());
  } catch (e) {
    twoSig = e.message;
  }
  check('Timelock admin: 2 of 5 signatures rejected (tx_bad_auth)', twoSig.includes('tx_bad_auth'), twoSig.slice(0, 90));
  const q = await sendOp(ms, [K.admin_s1, K.admin_s2, K.admin_s3], queueOp());
  const id = S.scValToNative(q.result.returnValue);
  const operation = await view(dp, timelock, 'timelock', 'operation', { id });
  const now = BigInt(Math.floor(Date.now() / 1000));
  const eta = BigInt(operation.eta);
  check('3 of 5 queue set_config; eta ≈ now + 48h', eta >= now + 47n * 3_600n && eta <= now + 49n * 3_600n, `eta ${eta}`);
  const early = await trySim(dp, timelock, 'timelock', 'execute', { id });
  check('queued change cannot execute before eta', !early.ok);
  const c = await sendOp(ms, [K.admin_s1, K.admin_s2, K.admin_s3], new S.Contract(timelock).call('cancel',
    ...spec('timelock').funcArgsToScVals('cancel', { id })));
  return { queue: q.hash, op_id: id, eta, cancel: c.hash };
});

// ------------------------------------------------------------------ withdrawals while tripped
await step('withdraw_while_tripped', async () => {
  const s1 = K.seed_senior_1;
  await setPrices(900_000n, 1_000_000n);
  const t = await invoke(lender.publicKey(), [lender], pool, 'nectar_pool', 'trip_deviation', { collateral: xlm });
  const w = await trySim(s1.publicKey(), pool, 'nectar_pool', 'withdraw', { owner: s1.publicKey(), assets: 1n * U });
  let tx = null;
  if (w.ok) {
    tx = (await invoke(s1.publicKey(), [s1], pool, 'nectar_pool', 'withdraw', { owner: s1.publicKey(), assets: 1n * U })).hash;
    check('senior withdrawal succeeds while the breaker is tripped', true, tx);
  } else {
    // The only acceptable refusal is the 1h cooldown since the seed deposit (CooldownActive = 9).
    check('withdrawal refused only by the deposit cooldown (#9), not the breaker', /Error\(Contract, #9\)/.test(w.error), w.error.slice(0, 100));
  }
  await setPrices(900_000n);
  const c = await invoke(...guardian(), pool, 'nectar_pool', 'clear_breaker', { caller: st.guardianSource, collateral: xlm });
  return { trip: t.hash, withdraw: tx, clear: c.hash };
});

st.finished = true;
save();
log(`all ${st.checks.length} checks passed`);
log('liquidation tx', explorer(st.steps.liquidation.tx));
