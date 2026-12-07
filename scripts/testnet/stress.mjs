// Stress and integration run against the testnet deployment (deployments/testnet.json).
//
//   cd scripts/testnet && node stress.mjs            # resumable; N=20 then N=50 accounts
//   node stress.mjs --only phase1                    # stop after a phase (phase1 | phase2 | phase3)
//
// What it exercises (each op is recorded with success, error code, fee charged, simulated
// CPU instructions / read / write bytes / footprint, and submit→confirm latency):
//   - concurrent senior and junior deposits and withdrawals from distinct source accounts
//     (one batch of 20, one of 50), with a share-price consistency check after every batch
//   - the per-address 24h deposit limit at the exact boundary (±1 stroop), the 1h cooldown at
//     the ledger where it expires, senior_cap and junior_cap at the exact boundary
//   - junior exit refusals (min_coverage_bps / min_junior_ratio_bps, #12) and the senior entry
//     refusal (#8), each at the exact boundary
//   - adapter supply at the buffer boundary (#31), guardian recall (also while paused)
//   - execute refusals: paused (#5), unknown line (#22), per-exec cap (#27), breaker (#18),
//     unregistered operator (#28), illiquid (#11), unprofitable (#29)
//   - breaker trip/clear (stale and deviation) and withdrawals while tripped or paused
//   - real liquidations through the house line: full fills of different sizes and a partial fill
//
// Coordination: anything that moves an oracle price, the router rate, the pause flag or the
// breaker runs under the shared mutex directory /Volumes/nectarlabs-ws/testnet.lock (mkdir is
// atomic). Before releasing, prices are restored to USDC 1.00 / XLM 0.12 on both feeds and the
// router rate to the value it had when the lock was taken.
//
// Output: deployments/testnet-stress.json (steps for resuming, every op record, checks).

import { S, U, log, keys, fund, server, ROOT, PASSPHRASE, spec, readJson, writeJson, explorer } from './lib.mjs';
import fs from 'node:fs';
import path from 'node:path';

const ARGS = process.argv.slice(2);
const ONLY = ARGS.includes('--only') ? ARGS[ARGS.indexOf('--only') + 1] : null;
const DEP = readJson(path.join(ROOT, 'deployments', 'testnet.json'));
const OUT = path.join(ROOT, 'deployments', 'testnet-stress.json');
const LOCK = process.env.NECTAR_TESTNET_LOCK ?? '/Volumes/nectarlabs-ws/testnet.lock';
const LOCK_NAME = 'nectar-contracts stress.mjs (worktree contracts-live, branch test/live-stress)';

const st = readJson(OUT, { network: 'testnet', steps: {}, ops: [], checks: [], locks: [] });
delete st._saving;
let dirty = false;
let saving = false;
const save = () => { writeJson(OUT, st); dirty = false; };

const N_MAX = 50;
const STRESS = Array.from({ length: N_MAX }, (_, i) => `stress_${String(i).padStart(2, '0')}`);
const EXTRA = ['stress_cap_1', 'stress_cap_2', 'stress_cap_3', 'stress_cap_4', 'stress_cap_5', 'stress_daily_1', 'stress_daily_2',
  'stress_cool', 'stress_jbig', 'stress_fresh', 'stress_op', 'stress_borrower_1', 'stress_borrower_2', 'stress_borrower_3',
  'stress_donor_1', 'stress_donor_2', 'stress_drain',
  'stress_borrower_4', 'stress_borrower_5', 'stress_borrower_6', 'stress_donor_3', 'stress_donor_4'];
const K = keys(['deployer', 'guardian_msig', 'guardian_s1', 'guardian_s2', 'seed_junior', 'seed_senior_1', 'seed_senior_2', ...STRESS, ...EXTRA]);
const D = K.deployer, dp = D.publicKey();
const { usdc, xlm } = DEP.assets;
const { pool, operator_registry: registry, blend_supply_adapter: adapter, blend_liquidation_executor: executor } = DEP.nectar;
const { oracle_external: oExt, oracle_dex: oDex, router } = DEP.testnet_mocks;
const blend = DEP.blend.pool;
const HOUSE = BigInt(DEP.steps.house_line.id);
const GUARD = K.guardian_msig.publicKey();
const GSIG = [K.guardian_s1, K.guardian_s2];
const XLM_012 = 1_200_000n;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const g = (o, k) => (typeof o?.[k] === 'function' ? o[k]() : o?.[k]);
const A = (a) => ({ tag: 'Stellar', values: [a] });
const addrV = (a) => S.nativeToScVal(a, { type: 'address' });
const pk = (n) => K[n].publicKey();
const short = (a) => `${a.slice(0, 4)}…${a.slice(-4)}`;
const usd = (x) => (Number(x) / 1e7).toFixed(7);
const rnd = (lo, hi) => lo + BigInt(Math.floor(Math.random() * Number(hi - lo)));

// ------------------------------------------------------------------ RPC with retries

async function retry(fn, label, tries = 6) {
  for (let i = 0; ; i++) {
    try {
      return await fn();
    } catch (e) {
      const msg = String(e?.message ?? e);
      const transient = /429|503|502|504|ECONNRESET|ETIMEDOUT|fetch failed|socket hang up|timeout|EAI_AGAIN/i.test(msg);
      if (!transient || i >= tries) throw e;
      await sleep(1000 * 2 ** i);
    }
  }
}

async function simulate(source, op) {
  const acct = await retry(() => server.getAccount(source));
  const tx = new S.TransactionBuilder(acct, { fee: '10000', networkPassphrase: PASSPHRASE }).addOperation(op).setTimeout(120).build();
  const t0 = Date.now();
  const s = await retry(() => server.simulateTransaction(tx));
  return { tx, s, simMs: Date.now() - t0 };
}

function simResources(s) {
  try {
    const d = s.transactionData.build();
    const r = g(d, 'resources');
    const fp = g(r, 'footprint');
    return {
      cpu_insns: Number(g(r, 'instructions')),
      read_bytes: Number(g(r, 'diskReadBytes')),
      write_bytes: Number(g(r, 'writeBytes')),
      fp_read: g(fp, 'readOnly').length,
      fp_write: g(fp, 'readWrite').length,
      min_resource_fee: Number(s.minResourceFee),
    };
  } catch {
    return {};
  }
}

const errCode = (msg) => {
  const all = [...String(msg).matchAll(/Error\(Contract, #(\d+)\)/g)].map((m) => Number(m[1]));
  return all.length ? all[0] : null;
};

/** Read-only view through simulation; decoded with the contract spec. */
async function view(contract, specName, fn, args = {}) {
  const sp = spec(specName);
  const { s } = await simulate(dp, new S.Contract(contract).call(fn, ...sp.funcArgsToScVals(fn, args)));
  if (S.rpc.Api.isSimulationError(s)) throw new Error(`${specName}.${fn}: ${s.error}`);
  const v = sp.funcResToNative(fn, s.result.retval);
  return v && typeof v === 'object' && typeof v.unwrap === 'function' ? v.unwrap() : v;
}
async function rawView(contract, fn, ...args) {
  const { s } = await simulate(dp, new S.Contract(contract).call(fn, ...args));
  if (S.rpc.Api.isSimulationError(s)) throw new Error(`${fn}: ${s.error}`);
  return S.scValToNative(s.result.retval);
}
const bal = async (token, who) => BigInt(await rawView(token, 'balance', addrV(who)));
const P = (fn, args) => view(pool, 'nectar_pool', fn, args);
const latest = () => retry(() => server.getLatestLedger());

// ------------------------------------------------------------------ the op runner

const deployerQueue = { p: Promise.resolve() };
/** Serialise transactions from one source within this process (sequence numbers). */
function serial(source, fn) {
  if (source !== dp) return fn();
  const next = deployerQueue.p.then(fn, fn);
  deployerQueue.p = next.catch(() => {});
  return next;
}

/**
 * Simulate, then (if the simulation succeeds and success is expected) sign, submit and wait.
 * `expect`: undefined → success expected; a number → that contract error expected (never
 * submitted). Every call is recorded in st.ops.
 */
async function run(scn, label, { source, signers, contract, specName, fn, args = {}, op, expect, decode = true }) {
  const sp = specName ? spec(specName) : null;
  op ??= new S.Contract(contract).call(fn, ...sp.funcArgsToScVals(fn, args));
  const rec = { scn, label, fn: fn ?? 'classic', src: short(source), at: new Date().toISOString(), expect: expect ?? 'ok' };
  return serial(source, async () => {
    for (let attempt = 0; ; attempt++) {
      const { tx, s, simMs } = await simulate(source, op);
      rec.sim_ms = simMs;
      if (S.rpc.Api.isSimulationError(s)) {
        Object.assign(rec, { ok: false, stage: 'sim', code: errCode(s.error), error: s.error.split('\n')[0].slice(0, 160) });
        rec.pass = expect !== undefined && rec.code === expect;
        return finish(rec);
      }
      Object.assign(rec, simResources(s));
      if (expect !== undefined) {
        Object.assign(rec, { ok: true, stage: 'sim', pass: false, error: `expected #${expect}, simulation succeeded` });
        return finish(rec);
      }
      for (const a of s.result?.auth ?? []) {
        const cred = JSON.stringify(a.credentials, (_, v) => (typeof v === 'bigint' ? v.toString() : v));
        if (!cred.includes('source_account')) {
          Object.assign(rec, { ok: false, stage: 'auth', pass: false, error: 'needs an authorization from an address other than the source (not signable by this caller)' });
          return finish(rec);
        }
      }
      const ready = S.rpc.assembleTransaction(tx, s).build();
      for (const k of signers) ready.sign(k);
      const t0 = Date.now();
      let sent = await retry(() => server.sendTransaction(ready));
      for (let i = 0; sent.status === 'TRY_AGAIN_LATER' && i < 10; i++) {
        await sleep(1500);
        sent = await retry(() => server.sendTransaction(ready));
      }
      if (sent.status === 'ERROR') {
        const txt = JSON.stringify(sent.errorResult, (_, v) => (typeof v === 'bigint' ? v.toString() : v));
        if (/txBadSeq|tx_bad_seq/i.test(txt) && attempt < 4) { await sleep(1500); continue; }
        Object.assign(rec, { ok: false, stage: 'send', error: txt.slice(0, 200), pass: false });
        return finish(rec);
      }
      rec.tx = sent.hash;
      for (let i = 0; i < 240; i++) {
        const r = await retry(() => server.getTransaction(sent.hash));
        if (r.status === 'SUCCESS' || r.status === 'FAILED') {
          rec.latency_ms = Date.now() - t0;
          rec.ledger = r.ledger;
          rec.close_time = Number(r.createdAt);
          try { rec.fee_charged = Number(g(r.resultXdr, 'feeCharged')); } catch { /* */ }
          if (r.status === 'SUCCESS') {
            rec.ok = true;
            rec.pass = true;
            if (r.returnValue && sp && decode) {
              let v = sp.funcResToNative(fn, r.returnValue);
              if (v && typeof v === 'object' && typeof v.unwrap === 'function') v = v.unwrap();
              rec.value = v;
            }
          } else {
            const txt = JSON.stringify(r.resultXdr, (_, v) => (typeof v === 'bigint' ? v.toString() : v));
            Object.assign(rec, { ok: false, stage: 'chain', error: txt.slice(0, 240), pass: false });
          }
          return finish(rec);
        }
        await sleep(500);
      }
      Object.assign(rec, { ok: false, stage: 'confirm', error: 'not confirmed in 120 s', pass: false });
      return finish(rec);
    }
  });
}
function finish(rec) {
  st.ops.push(rec);
  dirty = true;
  if (!saving) { saving = true; setTimeout(() => { saving = false; save(); }, 250); }
  const tag = rec.pass ? 'ok  ' : 'FAIL';
  log(`${tag} [${rec.scn}] ${rec.label}${rec.code != null ? ` #${rec.code}` : ''}${rec.tx ? ` ${rec.tx.slice(0, 10)}` : ''}${rec.latency_ms ? ` ${rec.latency_ms}ms` : ''}${!rec.pass && rec.error ? ` — ${rec.error.slice(0, 120)}` : ''}`);
  return rec;
}
function check(scn, name, ok, detail = '') {
  st.checks.push({ scn, name, ok: !!ok, detail: String(detail), at: new Date().toISOString() });
  save();
  log(`${ok ? 'PASS' : 'FAIL'} [${scn}] ${name}${detail ? ` — ${detail}` : ''}`);
  return !!ok;
}
async function step(name, fn) {
  if (st.steps[name] !== undefined) return st.steps[name];
  const r = await fn();
  st.steps[name] = r ?? true;
  save();
  return st.steps[name];
}

// Convenience wrappers ------------------------------------------------
const poolCall = (scn, label, who, fn, args, expect) => run(scn, label, {
  source: who.publicKey(), signers: [who], contract: pool, specName: 'nectar_pool', fn, args, expect,
});
const guardianCall = (scn, label, fn, args, expect) => run(scn, label, {
  source: GUARD, signers: GSIG, contract: pool, specName: 'nectar_pool', fn, args, expect,
});
const blendSubmit = (scn, label, who, requests) => run(scn, label, {
  source: who.publicKey(), signers: [who], contract: blend, specName: 'pool', fn: 'submit',
  args: { from: who.publicKey(), spender: who.publicKey(), to: who.publicKey(), requests }, decode: false,
});
function must(rec) {
  if (!rec.pass) throw new Error(`${rec.scn}/${rec.label} failed: ${rec.error ?? ''}`);
  return rec;
}

// ------------------------------------------------------------------ lock and price control

let lockHeld = false;
let savedRate = null;
let iPaused = false;
let iTripped = false;

async function setPrice(oracle, asset, price) {
  return must(await run('oracle', `set_price ${asset === xlm ? 'XLM' : 'USDC'} ${usd(price)} on ${oracle === oExt ? 'ext' : 'dex'}`, {
    source: dp, signers: [D], contract: oracle, specName: 'nectar_mock_oracle', fn: 'set_price', args: { asset: A(asset), price },
  }));
}
async function setPrices(xlmExt, xlmDex = xlmExt) {
  if (!lockHeld) throw new Error('price change without the lock');
  for (const [o, p] of [[oExt, xlmExt], [oDex, xlmDex]]) {
    await setPrice(o, usdc, 1n * U);
    await setPrice(o, xlm, p);
  }
}
async function routerRate() {
  const e = await retry(() => server.getLedgerEntries(new S.Contract(router).getFootprint()));
  const inst = e.entries[0].val.value.val.instance;
  for (const m of inst.storage) if (S.scValToNative(m.key) === 'rate') return S.scValToNative(m.val).map(BigInt);
  return null;
}
async function setRouterRate(num, den) {
  if (!lockHeld) throw new Error('router change without the lock');
  if (!savedRate) savedRate = await routerRate();
  return must(await run('router', `set_rate ${num}/${den}`, {
    source: dp, signers: [D], contract: router, specName: 'nectar_mock_router', fn: 'set_rate', args: { num, den },
  }));
}

async function restoreAll() {
  await setPrices(XLM_012);
  if (savedRate) {
    const [num, den] = savedRate;
    must(await run('router', `restore set_rate ${num}/${den}`, {
      source: dp, signers: [D], contract: router, specName: 'nectar_mock_router', fn: 'set_rate', args: { num, den },
    }));
    savedRate = null;
  }
  if (iPaused) { must(await guardianCall('restore', 'unpause', 'set_paused', { paused: false })); iPaused = false; }
  if (iTripped || (await P('collateral_paused', { collateral: xlm }))) {
    must(await guardianCall('restore', 'clear breaker', 'clear_breaker', { caller: GUARD, collateral: xlm }));
    iTripped = false;
  }
}

async function withLock(why, fn) {
  const t0 = Date.now();
  let waited = false;
  for (;;) {
    try {
      fs.mkdirSync(LOCK);
      break;
    } catch (e) {
      if (e.code !== 'EEXIST') throw e;
      if (!waited) {
        let owner = '?';
        try { owner = fs.readdirSync(LOCK).map((f) => fs.readFileSync(path.join(LOCK, f), 'utf8').trim()).join(' | '); } catch { /* */ }
        log(`lock busy (${owner}); waiting`);
        waited = true;
      }
      await sleep(15_000);
    }
  }
  fs.writeFileSync(path.join(LOCK, 'owner'), `${LOCK_NAME} pid ${process.pid}: ${why} (since ${new Date().toISOString()})\n`);
  lockHeld = true;
  const tAcq = Date.now();
  log(`lock acquired: ${why}`);
  try {
    return await fn();
  } finally {
    let restored = false;
    for (let i = 0; i < 8 && !restored; i++) {
      try { await restoreAll(); restored = true; } catch (e) { log(`restore failed (${i + 1}/8): ${e.message.slice(0, 160)}`); await sleep(5000 * (i + 1)); }
    }
    fs.rmSync(LOCK, { recursive: true, force: true });
    lockHeld = false;
    st.locks.push({ why, waited_ms: tAcq - t0, held_ms: Date.now() - tAcq, restored });
    save();
    log(`lock released: ${why} (held ${Math.round((Date.now() - tAcq) / 1000)} s, restored=${restored})`);
  }
}
for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, async () => {
    log(`${sig}: cleaning up`);
    if (lockHeld) {
      try { await restoreAll(); } catch (e) { log(`restore failed: ${e.message}`); }
      fs.rmSync(LOCK, { recursive: true, force: true });
    }
    if (dirty) save();
    process.exit(130);
  });
}

// ------------------------------------------------------------------ accounts

const HORIZON = 'https://horizon-testnet.stellar.org';
async function hasTrust(pub) {
  const info = await retry(async () => (await fetch(`${HORIZON}/accounts/${pub}`)).json());
  return (info.balances ?? []).some((b) => b.asset_code === 'USDC' && b.asset_issuer === dp);
}
async function pool_(items, n, fn) {
  const out = [];
  let i = 0;
  await Promise.all(Array.from({ length: n }, async () => {
    while (i < items.length) { const k = i++; out[k] = await fn(items[k], k); }
  }));
  return out;
}
/** Classic transaction (several ops, several signers) recorded like the rest. */
async function classic(label, source, signers, ops) {
  const rec = { scn: 'setup', label, fn: 'classic', src: short(source), at: new Date().toISOString(), expect: 'ok' };
  return serial(source, async () => {
    for (let attempt = 0; ; attempt++) {
      const acct = await retry(() => server.getAccount(source));
      const b = new S.TransactionBuilder(acct, { fee: '10000', networkPassphrase: PASSPHRASE }).setTimeout(120);
      for (const o of ops) b.addOperation(o);
      const tx = b.build();
      for (const k of signers) tx.sign(k);
      const t0 = Date.now();
      const sent = await retry(() => server.sendTransaction(tx));
      if (sent.status === 'ERROR') {
        const txt = JSON.stringify(sent.errorResult, (_, v) => (typeof v === 'bigint' ? v.toString() : v));
        if (/txBadSeq|tx_bad_seq/i.test(txt) && attempt < 4) { await sleep(1500); continue; }
        throw new Error(`${label}: ${txt.slice(0, 200)}`);
      }
      for (let i = 0; i < 240; i++) {
        const r = await retry(() => server.getTransaction(sent.hash));
        if (r.status === 'SUCCESS') {
          Object.assign(rec, { ok: true, pass: true, tx: sent.hash, latency_ms: Date.now() - t0, fee_charged: Number(g(r.resultXdr, 'feeCharged')) });
          return finish(rec);
        }
        if (r.status === 'FAILED') throw new Error(`${label}: tx ${sent.hash} failed`);
        await sleep(500);
      }
      throw new Error(`${label}: not confirmed`);
    }
  });
}

/** Friendbot-fund, add the USDC trustline, and mint `amount` USDC (classic payments, batched). */
async function setupAccounts(names, amountFor) {
  await pool_(names, 4, async (n) => {
    for (let i = 0; i < 5; i++) {
      try { await fund(pk(n)); return; } catch (e) { await sleep(3000 * (i + 1)); if (i === 4) throw e; }
    }
  });
  const usdcAsset = new S.Asset('USDC', dp);
  await pool_(names, 8, async (n) => {
    if (!(await hasTrust(pk(n)))) await classic(`trustline ${n}`, pk(n), [K[n]], [S.Operation.changeTrust({ asset: usdcAsset })]);
  });
  const pays = [];
  for (const n of names) {
    const want = amountFor(n);
    if (want <= 0n) continue;
    const have = await bal(usdc, pk(n));
    if (have < want) pays.push(S.Operation.payment({ destination: pk(n), asset: usdcAsset, amount: usd(want - have) }));
  }
  for (let i = 0; i < pays.length; i += 50) await classic(`mint USDC to ${Math.min(50, pays.length - i)} accounts`, dp, [D], pays.slice(i, i + 50));
}

// ------------------------------------------------------------------ consistency

const V = 1_000_000n;
const redeemAssets = (sh, a, s) => {
  if (sh === 0n || s === 0n) return 0n;
  const off = (sh * (a + V)) / (s + V);
  const pro = (sh * a) / s;
  return off < pro ? off : pro;
};
const HOLDERS = ['seed_junior', 'seed_senior_1', 'seed_senior_2', ...STRESS, ...EXTRA];

/** Every address that ever deposited, from the pool's `deposit` events (RPC retention permitting). */
const evHolders = { cursor: null, set: new Set(), start: null };
async function depositors() {
  try {
    if (!evHolders.start) evHolders.start = Math.max(1, (await latest()).sequence - 120_000);
    // The RPC scans a bounded ledger window per request and returns a cursor; follow it to the tip.
    for (let i = 0; i < 2_000; i++) {
      const req = { filters: [{ type: 'contract', contractIds: [pool], topics: [[S.xdr.ScVal.scvSymbol('deposit').toXDR('base64'), '*', '*']] }], limit: 200 };
      if (evHolders.cursor) req.cursor = evHolders.cursor; else req.startLedger = evHolders.start;
      const r = await retry(() => server.getEvents(req));
      for (const e of r.events) evHolders.set.add(S.scValToNative(e.topic[2]));
      const next = r.cursor ?? (r.events.length ? r.events[r.events.length - 1].id : null);
      if (!next || next === evHolders.cursor) break;
      evHolders.cursor = next;
      if (Number(BigInt(next.split('-')[0]) >> 32n) >= r.latestLedger) break;
    }
  } catch (e) {
    log(`deposit event scan failed (${e.message.slice(0, 80)}); using known holders only`);
  }
  return [...evHolders.set];
}

async function consistency(scn) {
  const out = {};
  const known = new Set(HOLDERS.map(pk));
  const owners = [...known, ...(await depositors()).filter((a) => !known.has(a))];
  for (const [t, pre] of [[0, ''], [1, 'junior_']]) {
    const A_ = BigInt(await P(`${pre}total_assets`));
    const S_ = BigInt(await P(`${pre}total_supply`));
    const shares = await pool_(owners, 10, (o) => P(`${pre}balance`, { owner: o }).then(BigInt));
    const sumSh = shares.reduce((a, b) => a + b, 0n);
    const sumA = shares.reduce((a, sh) => a + redeemAssets(sh, A_, S_), 0n);
    const sumPro = shares.reduce((a, sh) => a + (S_ > 0n ? (sh * A_) / S_ : 0n), 0n);
    const holders = shares.filter((x) => x > 0n).length;
    const covered = sumSh === S_;
    const name = t === 0 ? 'senior' : 'junior';
    // Spot-check the local formula against the contract's own conversion for the largest holder.
    const big = shares.reduce((m, x) => (x > m ? x : m), 0n);
    if (big > 0n) {
      const onChain = BigInt(await P(`${pre}convert_to_assets`, { shares: big }));
      check(scn, `${name}: local redeem formula = contract convert_to_assets`, onChain === redeemAssets(big, A_, S_), `${onChain}`);
    }
    if (covered) {
      // Σ balance × price (pro rata, floored per holder) = total_assets up to one stroop per holder;
      // what holders can actually redeem is that minus the virtual-offset haircut (never more).
      const gap = A_ - sumPro;
      check(scn, `${name}: Σ balances × price = total_assets within rounding (≤ 1 stroop per holder)`, gap >= 0n && gap <= BigInt(holders),
        `A=${usd(A_)} Σ=${usd(sumPro)} gap=${gap} stroops, ${holders} holders`);
      check(scn, `${name}: Σ redeemable ≤ total_assets`, sumA <= A_, `offset haircut ${sumPro - sumA} stroops`);
    } else {
      check(scn, `${name}: Σ known claims ≤ total_assets (unknown holders own ${S_ - sumSh} shares)`, sumA <= A_, `A=${usd(A_)} Σknown=${usd(sumA)}`);
    }
    out[name] = { assets: A_, supply: S_, sum_pro_rata: sumPro, sum_claims: sumA, holders, covered, price_e7: S_ > 0n ? (A_ * U) / S_ : 0n };
  }
  const cash = await bal(usdc, pool);
  const obligations = BigInt(await P('obligations'));
  const [principal] = (await P('adapter_position')).map(BigInt);
  check(scn, 'solvency: cash + adapter principal ≥ obligations', cash + principal >= obligations, `${usd(cash)} + ${usd(principal)} ≥ ${usd(obligations)}`);
  out.cash = cash; out.principal = principal; out.obligations = obligations;
  return out;
}

// ------------------------------------------------------------------ helpers for timing

async function waitUntilTs(ts, why) {
  for (;;) {
    const l = await latest();
    const now = Number(l.closeTime);
    if (now >= ts) return l;
    const left = ts - now;
    log(`waiting ${left}s: ${why}`);
    await sleep(Math.min(60_000, left * 1000));
  }
}
async function waitUntilLedger(seq, why) {
  for (;;) {
    const l = await latest();
    if (l.sequence >= seq) return l;
    log(`ledger ${l.sequence}, ${seq - l.sequence} to go: ${why}`);
    await sleep(Math.min(60_000, (seq - l.sequence) * 5500));
  }
}
const position = async (t, n) => P('position', { tranche: t, owner: pk(n) });

// =================================================================== PHASE 1

log(`stress run → ${path.relative(ROOT, OUT)}`);
st.started ??= new Date().toISOString();

await step('setup_accounts', async () => {
  const names = [...STRESS, 'stress_cap_1', 'stress_cap_2', 'stress_cap_3', 'stress_cap_4', 'stress_cap_5', 'stress_daily_1', 'stress_daily_2',
    'stress_cool', 'stress_jbig', 'stress_fresh', 'stress_op', 'stress_borrower_1', 'stress_borrower_2', 'stress_borrower_3', 'stress_drain'];
  await setupAccounts(names, (n) => (n.startsWith('stress_cap') || n.startsWith('stress_daily') ? 10_100n * U
    : n === 'stress_op' ? 1_000n * U : n.startsWith('stress_borrower') || n === 'stress_drain' || n === 'stress_jbig' ? 0n : 2_000n * U));
  // The big borrower needs ~30k XLM: merge two friendbot accounts into it.
  for (const d of ['stress_donor_1', 'stress_donor_2']) {
    if (await fund(pk(d))) {
      await classic(`merge ${d} into borrower_3`, pk(d), [K[d]], [S.Operation.accountMerge({ destination: pk('stress_borrower_3') })]);
    }
  }
  st.accounts = Object.fromEntries([...names, 'stress_donor_1', 'stress_donor_2'].map((n) => [n, pk(n)]));
  return { n: names.length };
});

await step('register_operator', async () => {
  const reg = await view(registry, 'operator_registry', 'is_active', { operator: pk('stress_op') });
  if (reg) return { already: true };
  return must(await run('setup', 'register stress operator (1,000 USDC bond)', {
    source: pk('stress_op'), signers: [K.stress_op], contract: registry, specName: 'operator_registry', fn: 'register',
    args: { operator: pk('stress_op'), name: 'stress-keeper', bond: 1_000n * U },
  })).tx;
});

await step('initial_state', () => consistency('initial'));

// ---- adapter supply at the buffer boundary (#31) --------------------
await step('adapter_buffer', async () => {
  const scn = 'adapter';
  const cfg = await P('config');
  const cash = await bal(usdc, pool);
  const As = BigInt(await P('total_assets')), Aj = BigInt(await P('junior_total_assets'));
  const fees = BigInt(await P('fees_accrued')), prepaid = BigInt(await P('prepaid_total'));
  const [, ycash] = (await P('adapter_position')).map(BigInt);
  const buf = ((As + Aj) * BigInt(cfg.adapter_buffer_bps) + 9_999n) / 10_000n;
  const max = cash - buf - fees - prepaid - ycash;
  log(`adapter: cash ${usd(cash)} buffer ${usd(buf)} reserved ${usd(fees + prepaid + ycash)} → max supply ${usd(max)}`);
  const who = K.stress_00;
  const over = await poolCall(scn, 'supply_to_adapter(max + 1 stroop) → BufferBreached', who, 'supply_to_adapter', { amount: max + 1n }, 31);
  const zero = await poolCall(scn, 'supply_to_adapter(0) → InvalidAmount', who, 'supply_to_adapter', { amount: 0n }, 2);
  const exact = await poolCall(scn, 'supply_to_adapter(max) at the exact buffer boundary', who, 'supply_to_adapter', { amount: max });
  const cashAfter = await bal(usdc, pool);
  check(scn, 'cash after max supply = buffer + reserved (exactly)', cashAfter === buf + fees + prepaid + ycash, `${usd(cashAfter)}`);
  return { max, buffer: buf, over: over.code, zero: zero.code, tx: exact.tx };
});

// ---- guarded section: operator, illiquid -------------------------------
await step('execute_refusals_priced', () => withLock('execute refusals + illiquid (XLM temporarily 10.00 to drain Blend)', async () => {
  const scn = 'execute guards';
  await setPrices(XLM_012);
  const line = await P('line', { id: HOUSE });
  const cap = BigInt(line.params.per_exec_cap);
  const r = {};
  const stranger = K.stress_10;
  r.unregistered = (await poolCall(scn, 'unregistered operator → OperatorInactive', stranger, 'execute', {
    id: HOUSE, operator: stranger.publicKey(), amount: 1n * U, params: Buffer.alloc(0),
  }, 28)).code;
  // At exactly per_exec_cap every pool check passes; the executor then rejects the empty params.
  const atCap = await poolCall(scn, 'amount = per_exec_cap passes the pool checks (fails later in the executor on empty params)', K.stress_op, 'execute', {
    id: HOUSE, operator: pk('stress_op'), amount: cap, params: Buffer.alloc(0),
  }, -1);
  r.at_cap_error = atCap.error;
  check(scn, 'amount = per_exec_cap is not refused by the cap check (#27)', atCap.code !== 27, atCap.error?.slice(0, 100));
  st.ops[st.ops.length - 1].pass = atCap.code !== 27;

  // Illiquid: lend the pool's spare cash to the adapter, drain Blend's free USDC with a borrower
  // (XLM briefly priced at 10.00 so one friendbot account can borrow it), then ask for more than
  // pool cash + what the adapter can pull.
  const scnI = 'illiquid';
  await setPrices(100_000_000n);
  const res = await view(blend, 'pool', 'get_reserve', { asset: usdc });
  const supply = (BigInt(res.data.b_supply) * BigInt(res.data.b_rate)) / 10n ** 12n;
  const liab = (BigInt(res.data.d_supply) * BigInt(res.data.d_rate)) / 10n ** 12n;
  let borrow = (supply * 9_480n) / 10_000n - liab;
  const drain = K.stress_drain;
  let drained = null;
  for (let i = 0; i < 12 && !drained; i++) {
    const reqs = [{ request_type: 2, address: xlm, amount: 9_900n * U }, { request_type: 4, address: usdc, amount: borrow }];
    const { s } = await simulate(drain.publicKey(), new S.Contract(blend).call('submit', ...spec('pool').funcArgsToScVals('submit', {
      from: drain.publicKey(), spender: drain.publicKey(), to: drain.publicKey(), requests: reqs })));
    if (S.rpc.Api.isSimulationError(s)) { borrow = (borrow * 98n) / 100n; continue; }
    drained = must(await blendSubmit(scnI, `drain: borrow ${usd(borrow)} of Blend's ${usd(supply - liab)} free USDC`, drain, reqs));
  }
  if (!drained) throw new Error('could not drain Blend');
  const liquid = BigInt(await view(adapter, 'blend_supply_adapter', 'liquid_assets'));
  let cash = await bal(usdc, pool);
  // Bring pool cash below one execution: a senior seed withdraws part of its position.
  const s2 = K.seed_senior_2;
  let pulled = 0n;
  if (cash + liquid >= cap) {
    pulled = cash - (cap - liquid) / 2n;
    const s2max = BigInt(await P('max_withdraw', { owner: s2.publicKey() }));
    if (pulled > s2max) throw new Error(`seed senior 2 can only withdraw ${usd(s2max)}, need ${usd(pulled)}`);
    if (pulled > 0n) must(await poolCall(scnI, `seed senior withdraws ${usd(pulled)} (cash only)`, s2, 'withdraw', { owner: s2.publicKey(), assets: pulled }));
    cash = await bal(usdc, pool);
  }
  log(`illiquid: pool cash ${usd(cash)}, adapter liquid ${usd(liquid)}, ask ${usd(cap)}`);
  r.illiquid_execute = (await poolCall(scnI, `execute(${usd(cap)}) with cash ${usd(cash)} + adapter liquid ${usd(liquid)} → Illiquid`, K.stress_op, 'execute', {
    id: HOUSE, operator: pk('stress_op'), amount: cap, params: Buffer.alloc(0),
  }, 11)).code;
  const s1 = K.seed_senior_1;
  const s1max = BigInt(await P('max_withdraw', { owner: s1.publicKey() }));
  const s1bal = BigInt(await P('convert_to_assets', { shares: BigInt(await P('balance', { owner: s1.publicKey() })) }));
  r.illiquid_withdraw = (await poolCall(scnI, `senior withdraw ${usd(s1bal)} > liquid → Illiquid`, s1, 'withdraw', { owner: s1.publicKey(), assets: s1bal }, 11)).code;
  check(scnI, 'max_withdraw reports only what is liquid', s1max <= cash + liquid, `${usd(s1max)}`);
  // A withdrawal that fits in cash + adapter liquidity still succeeds.
  const small = (cash + liquid) / 2n;
  const okW = await poolCall(scnI, `senior withdraw ${usd(small)} ≤ cash + adapter liquid → succeeds (pulls from the adapter)`, s1, 'withdraw', { owner: s1.publicKey(), assets: small });
  r.partial_withdraw = okW.tx;
  // Undo: repay the drain borrow (mint a little extra for interest), give back collateral.
  const debt = borrow + borrow / 100n;
  await classic('mint repay buffer to drain borrower', dp, [D], [S.Operation.payment({ destination: drain.publicKey(), asset: new S.Asset('USDC', dp), amount: usd(borrow / 100n + 1n * U) })]);
  must(await blendSubmit(scnI, 'drain borrower repays and withdraws collateral', drain, [
    { request_type: 5, address: usdc, amount: debt },
    { request_type: 3, address: xlm, amount: 9_900n * U },
  ]));
  // Seed seniors put back what they took out at the end of phase 1 (a deposit restarts their
  // cooldown, and the pause and breaker sections still need them to withdraw).
  r.pulled = pulled; r.small = okW.pass ? small : 0n;
  return r;
}));

// ---- liquidation set-up: borrowers and auctions (lock) ---------------
const BORROWERS = [
  { name: 'stress_borrower_1', xlm: 3_000n, label: 'small' },
  { name: 'stress_borrower_2', xlm: 9_000n, label: 'medium (partial fill)' },
  { name: 'stress_borrower_3', xlm: 29_000n, label: 'large' },
];
const auctions = await step('auctions', () => openAuctions(BORROWERS, true));
async function openAuctions(BORROWERS, unprofitable) {
  return withLock('liquidation set-up: borrowers, XLM 0.12 → 0.09, auctions', async () => {
  const scn = 'liquidation';
  await setPrices(XLM_012);
  for (const b of BORROWERS) {
    const pos = await view(blend, 'pool', 'get_positions', { address: pk(b.name) });
    const has = [...(pos.liabilities instanceof Map ? pos.liabilities.values() : Object.values(pos.liabilities ?? {}))].length > 0;
    if (has) continue;
    // Same leverage as the e2e borrower: borrow = XLM × 0.0655 (health ≈ 1.03 at 0.12, < 1 at 0.09).
    b.borrow = (b.xlm * 655n * U) / 10_000n;
    must(await blendSubmit(scn, `${b.label} borrower: ${b.xlm} XLM collateral, borrow ${usd(b.borrow)} USDC`, K[b.name], [
      { request_type: 2, address: xlm, amount: b.xlm * U },
      { request_type: 4, address: usdc, amount: b.borrow },
    ]));
  }
  await setPrices(900_000n);
  const out = {};
  for (const b of BORROWERS) {
    for (let pct = 100; pct >= 1; pct--) {
      const args = { auction_type: 0, user: pk(b.name), bid: [usdc], lot: [xlm], percent: pct };
      const { s } = await simulate(pk('stress_fresh'), new S.Contract(blend).call('new_auction', ...spec('pool').funcArgsToScVals('new_auction', args)));
      if (S.rpc.Api.isSimulationError(s)) continue;
      const r = must(await run(scn, `new_auction ${b.label} (${pct}%)`, {
        source: pk('stress_fresh'), signers: [K.stress_fresh], contract: blend, specName: 'pool', fn: 'new_auction', args, decode: false,
      }));
      const a = await view(blend, 'pool', 'get_auction', { auction_type: 0, user: pk(b.name) });
      out[b.name] = { pct, block: Number(a.block), tx: r.tx, label: b.label };
      break;
    }
    if (!out[b.name]) throw new Error(`no auction size for ${b.name}`);
  }
  if (!unprofitable) return out;
  // Unprofitable fill (#29): ~12 ledgers in, the lot has only scaled to ~6% while the bid is
  // already 100%, so selling the lot can't cover the repayment.
  const first = BORROWERS[2].name;
  await waitUntilLedger(out[first].block + 12, 'early fill for the unprofitable case');
  await setPrices(900_000n);
  await setRouterRate(895n, 10_000n);
  const a = await view(blend, 'pool', 'get_auction', { auction_type: 0, user: pk(first) });
  const bid = BigInt(entriesOf(a.bid).find(([k]) => String(k) === usdc)[1]);
  const repay = (bid * 102n) / 100n;
  const rec = await poolCall(scn, 'execute on a fresh auction (lot ~6%, bid 100%) → NotProfitable', K.stress_op, 'execute', {
    id: HOUSE, operator: pk('stress_op'), amount: repay, params: fillParams(pk(first), 100, repay),
  }, 29);
  out.unprofitable = { code: rec.code, repay, error: rec.error };
  return out;
  });
}

function entriesOf(m) {
  return m instanceof Map ? [...m.entries()] : Array.isArray(m) ? m : Object.entries(m ?? {});
}
function fillParams(user, pct, repay) {
  const f = (o) => S.xdr.ScVal.scvMap(Object.keys(o).sort().map((k) => new S.xdr.ScMapEntry({ key: S.xdr.ScVal.scvSymbol(k), val: o[k] })));
  const deadline = BigInt(Math.floor(Date.now() / 1000) + 300);
  return f({
    blend_pool: addrV(blend), user: addrV(user), fill_pct: S.nativeToScVal(pct, { type: 'u32' }),
    collateral: addrV(xlm), repay: S.nativeToScVal(repay, { type: 'i128' }), deadline: S.nativeToScVal(deadline, { type: 'u64' }),
  }).toXDR();
}

// ---- concurrent deposits ---------------------------------------------
async function depositBatch(name, n) {
  return step(name, async () => {
    const scn = `concurrent deposits (N=${n})`;
    const who = STRESS.slice(0, n);
    const t0 = Date.now();
    const recs = await Promise.all(who.map((nm, i) => {
      const amt = rnd(20n * U, 200n * U);
      return i % 2 === 0
        ? poolCall(scn, `senior deposit ${usd(amt)}`, K[nm], 'deposit', { from: pk(nm), assets: amt })
        : poolCall(scn, `junior deposit ${usd(amt)}`, K[nm], 'junior_deposit', { from: pk(nm), assets: amt });
    }));
    const wall = Date.now() - t0;
    const ok = recs.filter((r) => r.pass).length;
    const ledgers = new Set(recs.filter((r) => r.ledger).map((r) => r.ledger));
    check(scn, `${ok}/${n} parallel deposits confirmed`, ok === n, `wall ${wall} ms across ${ledgers.size} ledgers`);
    const c = await consistency(scn);
    return { ok, n, wall_ms: wall, ledgers: ledgers.size, after: c };
  });
}
const b20 = await depositBatch('deposits_20', 20);
if (b20.wall_ms < 120_000) await depositBatch('deposits_50', 50);

// ---- per-address 24h limit at the exact boundary --------------------
await step('daily_limit', async () => {
  const scn = 'senior_daily_limit';
  const lim = BigInt((await P('config')).senior_daily_limit);
  const a = K.stress_daily_1, b = K.stress_daily_2;
  const r1 = await poolCall(scn, 'deposit(limit + 1 stroop) in one call → DailyLimitExceeded', a, 'deposit', { from: a.publicKey(), assets: lim + 1n }, 7);
  const r2 = must(await poolCall(scn, 'deposit(limit) exactly', a, 'deposit', { from: a.publicKey(), assets: lim }));
  const r3 = await poolCall(scn, 'then deposit(1 USDC) in the same window → DailyLimitExceeded', a, 'deposit', { from: a.publicKey(), assets: 1n * U }, 7);
  // Two deposits that sum to the limit, then one stroop-scale amount over it.
  const part = lim - 1n * U;
  must(await poolCall(scn, 'deposit(limit − 1 USDC)', b, 'deposit', { from: b.publicKey(), assets: part }));
  const r5 = await poolCall(scn, 'deposit(1 USDC + 1 stroop) → DailyLimitExceeded (window sum = limit + 1 stroop)', b, 'deposit', { from: b.publicKey(), assets: 1n * U + 1n }, 7);
  const r6 = must(await poolCall(scn, 'deposit(1 USDC) → window sum = limit exactly', b, 'deposit', { from: b.publicKey(), assets: 1n * U }));
  const pa = await position(0, 'stress_daily_1');
  check(scn, 'window_amount = limit after the exact-limit deposit', BigInt(pa.window_amount) === lim, `${pa.window_amount}`);
  return { window_start: Number(pa.window_start), r1: r1.code, r2: r2.tx, r3: r3.code, r5: r5.code, r6: r6.tx };
});

// ---- cooldown anchor ---------------------------------------------------
await step('cooldown_deposit', async () => {
  const r = must(await poolCall('cooldown', 'deposit 100 (cooldown anchor)', K.stress_cool, 'deposit', { from: pk('stress_cool'), assets: 100n * U }));
  const p = await position(0, 'stress_cool');
  const early = await poolCall('cooldown', 'withdraw right after deposit → CooldownActive', K.stress_cool, 'withdraw', { owner: pk('stress_cool'), assets: 1n * U }, 9);
  return { tx: r.tx, last_deposit: Number(p.last_deposit), early: early.code };
});

// ---- execute refusals that need no price change ------------------------
await step('execute_refusals_static', async () => {
  const scn = 'execute guards';
  const line = await P('line', { id: HOUSE });
  const cap = BigInt(line.params.per_exec_cap);
  const op = K.stress_op;
  const ex = (label, args, code) => poolCall(scn, label, op, 'execute', { id: HOUSE, operator: pk('stress_op'), params: Buffer.alloc(0), ...args }, code);
  const r = {};
  r.zero = (await ex('amount 0 → InvalidAmount', { amount: 0n }, 2)).code;
  r.nf = (await ex('unknown line id 99 → LineNotFound', { id: 99n, amount: 1n * U }, 22)).code;
  r.cap = (await ex(`per_exec_cap + 1 stroop (${usd(cap + 1n)}) → LineCapExceeded`, { amount: cap + 1n }, 27)).code;
  r.notional = (await ex('amount above notional_cap → LineCapExceeded', { amount: BigInt(line.params.notional_cap) + 1n }, 27)).code;
  return r;
});

// ---- pause via the guardian multisig ------------------------------------
await step('pause', () => withLock('guardian pause / unpause', async () => {
  const scn = 'pause';
  await setPrices(XLM_012);
  const r0 = {};
  r0.fresh = (await poolCall('breaker', 'trip_stale on fresh, agreeing feeds → ConditionNotMet', K.stress_16, 'trip_stale', { collateral: xlm }, 16)).code;
  r0.fresh_dev = (await poolCall('breaker', 'trip_deviation on agreeing feeds → ConditionNotMet', K.stress_16, 'trip_deviation', { collateral: xlm }, 16)).code;
  const nonG = await poolCall(scn, 'non-guardian set_paused (submitted) is rejected', K.stress_11, 'set_paused', { paused: true });
  // Simulation records auth rather than enforcing it, so a non-guardian attempt is expected to
  // reach the chain and fail there.
  st.ops[st.ops.length - 1].pass = !nonG.ok; st.ops[st.ops.length - 1].expect = 'chain failure (auth)';
  check(scn, 'non-guardian cannot pause', !nonG.ok && !(await P('paused')), nonG.tx ?? nonG.error?.slice(0, 80));
  const p = must(await guardianCall(scn, 'guardian 2-of-3 pauses', 'set_paused', { paused: true }));
  iPaused = true;
  const r = { pause: p.tx, ...r0 };
  r.deposit = (await poolCall(scn, 'deposit while paused → Paused', K.stress_12, 'deposit', { from: pk('stress_12'), assets: 10n * U }, 5)).code;
  r.jdeposit = (await poolCall(scn, 'junior_deposit while paused → Paused', K.stress_13, 'junior_deposit', { from: pk('stress_13'), assets: 10n * U }, 5)).code;
  r.execute = (await poolCall(scn, 'execute while paused → Paused', K.stress_op, 'execute', { id: HOUSE, operator: pk('stress_op'), amount: 1n * U, params: Buffer.alloc(0) }, 5)).code;
  r.supply = (await poolCall(scn, 'supply_to_adapter while paused → Paused', K.stress_14, 'supply_to_adapter', { amount: 1n * U }, 5)).code;
  r.withdraw = must(await poolCall(scn, 'senior withdraw 1 USDC while paused succeeds', K.seed_senior_2, 'withdraw', { owner: pk('seed_senior_2'), assets: 1n * U })).tx;
  r.recall = must(await guardianCall(scn, 'guardian recall_from_adapter 1,000 while paused succeeds', 'recall_from_adapter', { caller: GUARD, amount: 1_000n * U })).tx;
  r.recall_stranger = (await poolCall(scn, 'recall_from_adapter by a non-guardian → Unauthorized', K.stress_15, 'recall_from_adapter', { caller: pk('stress_15'), amount: 1n * U }, 20)).code;
  const u = must(await guardianCall(scn, 'guardian unpauses', 'set_paused', { paused: false }));
  iPaused = false;
  r.unpause = u.tx;
  return r;
}));

// ---- breaker: stale, then deviation ------------------------------------
async function staleAtNow() {
  const lp = await view(oExt, 'nectar_mock_oracle', 'lastprice', { asset: A(xlm) });
  const lpd = await view(oDex, 'nectar_mock_oracle', 'lastprice', { asset: A(xlm) });
  const cc = await P('collateral_config', { collateral: xlm });
  return Math.max(Number(lp.timestamp), Number(lpd.timestamp)) + Number(cc.max_staleness_secs) + 1;
}
await step('breaker', async () => {
  // Let the prices age without holding the lock; re-check inside it (someone may refresh).
  if (!st.steps.breaker) await waitUntilTs((await staleAtNow()) - 20, 'prices to age toward stale (lock not held)');
  return withLock('breaker trip/clear (stale, deviation)', () => breaker());
});
async function breaker() {
  const scn = 'breaker';
  const r = {};
  // Stale: wait (inside the lock, so nobody refreshes) until the last price is > 600 s old.
  const staleAt = await staleAtNow();
  if (Number((await latest()).closeTime) < staleAt - 30) {
    r.fresh = (await poolCall(scn, 'trip_stale while fresh → ConditionNotMet', K.stress_16, 'trip_stale', { collateral: xlm }, 16)).code;
    r.fresh_dev = (await poolCall(scn, 'trip_deviation while feeds agree → ConditionNotMet', K.stress_16, 'trip_deviation', { collateral: xlm }, 16)).code;
  }
  await waitUntilTs(staleAt, 'price to go stale (inside the lock)');
  const t = must(await poolCall(scn, 'stale price > 600 s: anyone trips (trip_stale)', K.stress_16, 'trip_stale', { collateral: xlm }));
  iTripped = true;
  r.stale_trip = t.tx;
  r.exec_stale = (await poolCall(scn, 'execute while tripped → CollateralPaused', K.stress_op, 'execute', { id: HOUSE, operator: pk('stress_op'), amount: 1n * U, params: Buffer.alloc(0) }, 18)).code;
  r.clear_early = (await guardianCall(scn, 'guardian clear while still stale → ConditionNotMet', 'clear_breaker', { caller: GUARD, collateral: xlm }, 16)).code;
  r.w_stale = must(await poolCall(scn, 'senior withdraw 1 USDC while tripped (stale) succeeds', K.seed_senior_2, 'withdraw', { owner: pk('seed_senior_2'), assets: 1n * U })).tx;
  r.jw_stale = must(await poolCall(scn, 'junior withdraw 1 USDC while tripped (stale) succeeds', K.seed_junior, 'junior_withdraw', { owner: pk('seed_junior'), assets: 1n * U })).tx;
  await setPrices(XLM_012);
  r.clear_stranger = (await poolCall(scn, 'non-guardian clear_breaker → Unauthorized', K.stress_17, 'clear_breaker', { caller: pk('stress_17'), collateral: xlm }, 20)).code;
  r.stale_clear = must(await guardianCall(scn, 'guardian clears once fresh', 'clear_breaker', { caller: GUARD, collateral: xlm })).tx;
  iTripped = false;
  // Deviation: boundary first. 5.00% is allowed, 5.01% is not (deviation rounded up).
  await setPrices(XLM_012, (XLM_012 * 10_500n) / 10_000n);
  r.dev_500 = (await poolCall(scn, 'DEX feed exactly +5.00% → trip_deviation refused (ConditionNotMet)', K.stress_16, 'trip_deviation', { collateral: xlm }, 16)).code;
  await setPrices(XLM_012, (XLM_012 * 10_501n) / 10_000n);
  const d = must(await poolCall(scn, 'DEX feed +5.01% → anyone trips (trip_deviation)', K.stress_16, 'trip_deviation', { collateral: xlm }));
  iTripped = true;
  r.dev_trip = d.tx;
  r.w_dev = must(await poolCall(scn, 'senior withdraw 1 USDC while tripped (deviation) succeeds', K.seed_senior_2, 'withdraw', { owner: pk('seed_senior_2'), assets: 1n * U })).tx;
  r.dev_clear_early = (await guardianCall(scn, 'guardian clear while feeds still disagree → ConditionNotMet', 'clear_breaker', { caller: GUARD, collateral: xlm }, 16)).code;
  await setPrices(XLM_012);
  r.dev_clear = must(await guardianCall(scn, 'guardian clears after feeds agree', 'clear_breaker', { caller: GUARD, collateral: xlm })).tx;
  iTripped = false;
  return r;
}

// ---- seeds put back what the illiquid, pause and breaker sections took out -------
await step('restore_seed_seniors', async () => {
  const scn = 'unwind';
  const ill = st.steps.execute_refusals_priced;
  const s2 = BigInt(ill.pulled ?? 0) + 3n * U, s1 = BigInt(ill.small ?? 0);
  const r = {};
  r.s2 = must(await poolCall(scn, `seed senior 2 re-deposits ${usd(s2)}`, K.seed_senior_2, 'deposit', { from: pk('seed_senior_2'), assets: s2 })).tx;
  if (s1 > 0n) r.s1 = must(await poolCall(scn, `seed senior 1 re-deposits ${usd(s1)}`, K.seed_senior_1, 'deposit', { from: pk('seed_senior_1'), assets: s1 })).tx;
  r.j = must(await poolCall(scn, 'seed junior re-deposits 1 USDC', K.seed_junior, 'junior_deposit', { from: pk('seed_junior'), assets: 1n * U })).tx;
  return r;
});

// ---- liquidations at maturity (lock) --------------------------------------
async function fillAuctions(BORROWERS, auctions) {
  const blocks = BORROWERS.map((b) => auctions[b.name].block);
  await waitUntilLedger(Math.max(...blocks) + 201, 'auctions to mature (200 ledgers)');
  return withLock('liquidation fills', async () => {
    const scn = 'liquidation';
    const l0 = (await latest()).sequence;
    if (l0 >= Math.min(...blocks) + 395) throw new Error(`auctions too old to fill (ledger ${l0}, opened ${blocks.join('/')}); the bid decays to 0 at +400`);
    await setPrices(XLM_012);
    // Oracle 0.12, router 0.118 (inside the 2% slippage floor of 0.1176). If Blend refuses the
    // fill once the borrower is healthy again, fall back to the creation price (0.09 / 0.0895).
    await setRouterRate(1_180n, 10_000n);
    const out = {};
    {
      const b = BORROWERS[0];
      const a = await view(blend, 'pool', 'get_auction', { auction_type: 0, user: pk(b.name) });
      const bid = BigInt(entriesOf(a.bid).find(([k]) => String(k) === usdc)[1]);
      const repay = (bid * 102n) / 100n;
      const { s } = await simulate(pk('stress_op'), new S.Contract(pool).call('execute', ...spec('nectar_pool').funcArgsToScVals('execute', {
        id: HOUSE, operator: pk('stress_op'), amount: repay, params: fillParams(pk(b.name), 100, repay) })));
      if (S.rpc.Api.isSimulationError(s)) {
        log(`fill at 0.12 refused (${s.error.split('\n')[0].slice(0, 100)}); using 0.09`);
        out.price_regime = '0.09 / router 0.0895';
        await setPrices(900_000n);
        await setRouterRate(895n, 10_000n);
      } else out.price_regime = '0.12 / router 0.118';
    }
    const fill = async (b, pct, tag) => {
      const a = await view(blend, 'pool', 'get_auction', { auction_type: 0, user: pk(b.name) });
      const bid = BigInt(entriesOf(a.bid).find(([k]) => String(k) === usdc)[1]);
      const lot = BigInt(entriesOf(a.lot).find(([k]) => String(k) === xlm)[1]);
      const repay = (bid * BigInt(pct) * 102n) / 10_000n + 1n;
      const before = { cash: await bal(usdc, pool), keeper: await bal(usdc, pk('stress_op')), s: BigInt(await P('total_assets')), j: BigInt(await P('junior_total_assets')), f: BigInt(await P('fees_accrued')) };
      const rec = await poolCall(scn, `execute ${b.label} ${tag}: fill ${pct}% (bid ${usd(bid)}, lot ${usd(lot)} XLM, repay ${usd(repay)})`, K.stress_op, 'execute', {
        id: HOUSE, operator: pk('stress_op'), amount: repay, params: fillParams(pk(b.name), pct, repay),
      });
      if (!rec.pass) return { error: rec.error, code: rec.code };
      const profit = BigInt(rec.value);
      const after = { cash: await bal(usdc, pool), keeper: await bal(usdc, pk('stress_op')), s: BigInt(await P('total_assets')), j: BigInt(await P('junior_total_assets')), f: BigInt(await P('fees_accrued')) };
      const keeper = after.keeper - before.keeper;
      const ds = after.s - before.s, dj = after.j - before.j, df = after.f - before.f;
      check(scn, `${b.label} ${tag}: profit > 0`, profit > 0n, usd(profit));
      check(scn, `${b.label} ${tag}: senior + junior + fee + keeper = profit`, ds + dj + df + keeper === profit, `${ds} + ${dj} + ${df} + ${keeper} = ${profit}`);
      check(scn, `${b.label} ${tag}: pool cash = before + profit − keeper`, after.cash - before.cash === profit - keeper);
      check(scn, `${b.label} ${tag}: executor ends with no USDC and no XLM`, (await bal(usdc, executor)) === 0n && (await bal(xlm, executor)) === 0n);
      return { tx: rec.tx, pct, bid, lot, repay, profit, keeper, senior: ds, junior: dj, fee: df, fee_charged: rec.fee_charged, cpu: rec.cpu_insns };
    };
    const [b1, b2, b3] = BORROWERS;
    out.small = await fill(b1, 100, 'full');
    out.partial_1 = await fill(b2, 50, 'partial');
    const left = await view(blend, 'pool', 'get_auction', { auction_type: 0, user: pk(b2.name) }).catch(() => null);
    check(scn, 'partial fill leaves the rest of the auction open', !!left, left ? `bid left ${entriesOf(left.bid)[0]?.[1]}` : 'auction gone');
    out.large = await fill(b3, 100, 'full');
    if (left) out.partial_2 = await fill(b2, 100, 'remainder');
    // Fill an auction that no longer exists → the executor/Blend refuses, nothing moves.
    const gone = await poolCall(scn, 'execute on a filled (non-existent) auction is refused', K.stress_op, 'execute', {
      id: HOUSE, operator: pk('stress_op'), amount: 10n * U, params: fillParams(pk(b1.name), 100, 10n * U),
    }, -1);
    st.ops[st.ops.length - 1].pass = !gone.ok;
    out.gone_error = gone.error;
    return out;
  });
}

const BORROWERS2 = [
  { name: 'stress_borrower_4', xlm: 3_000n, label: 'small' },
  { name: 'stress_borrower_5', xlm: 9_000n, label: 'medium (partial fill)' },
  { name: 'stress_borrower_6', xlm: 29_000n, label: 'large' },
];
// The first set of auctions (step 'auctions') was filled only after its bid had fully decayed
// (> 400 ledgers), which the executor can't do: see 'decayed_auction_probe'. A second set is
// opened here and filled inside the 200–400 ledger window.
await step('setup_borrowers2', async () => {
  await setupAccounts(['stress_borrower_4', 'stress_borrower_5', 'stress_borrower_6'], () => 0n);
  for (const d of ['stress_donor_3', 'stress_donor_4']) {
    if (await fund(pk(d))) await classic(`merge ${d} into borrower_6`, pk(d), [K[d]], [S.Operation.accountMerge({ destination: pk('stress_borrower_6') })]);
  }
  return true;
});
await step('decayed_auction_probe', () => withLock('probe a fully decayed auction', async () => {
  // Blend v2 scales the bid to 0 between +200 and +400 ledgers. The executor always sends
  // Repay(usdc, repay > 0); with no liability left Blend rejects it (InvalidDTokenBurnAmount #1219).
  const scn = 'finding: fill after the bid fully decayed';
  await setPrices(XLM_012);
  await setRouterRate(1_180n, 10_000n);
  const b = BORROWERS[0];
  const l = (await latest()).sequence;
  const age = l - auctions[b.name].block;
  const rec = await poolCall(scn, `execute on an auction ${age} ledgers old (bid decayed to 0) → Blend #1219`, K.stress_op, 'execute', {
    id: HOUSE, operator: pk('stress_op'), amount: 10n * U, params: fillParams(pk(b.name), 100, 10n * U),
  }, 1219);
  return { age, code: rec.code, error: rec.error };
}));
const auctions2 = await step('auctions2', () => openAuctions(BORROWERS2, false));

await step('phase1_state', () => consistency('after phase 1'));
if (ONLY === 'phase1') { save(); process.exit(0); }

// =================================================================== PHASE 2 (after the 1h cooldown)

await step('cooldown_boundary', async () => {
  const scn = 'cooldown';
  const { last_deposit } = st.steps.cooldown_deposit;
  const cd = BigInt((await P('config')).cooldown_secs);
  const until = last_deposit + Number(cd);
  await waitUntilTs(until - 40, 'cooldown boundary approach');
  let lastFail = null, firstOk = null;
  for (let i = 0; i < 80 && !firstOk; i++) {
    const l = await latest();
    const ts = Number(l.closeTime);
    const { s } = await simulate(pk('stress_cool'), new S.Contract(pool).call('withdraw', ...spec('nectar_pool').funcArgsToScVals('withdraw', { owner: pk('stress_cool'), assets: 1n * U })));
    const after = await latest();
    if (after.sequence !== l.sequence) continue; // ledger closed mid-simulation: ambiguous, retry
    if (S.rpc.Api.isSimulationError(s)) lastFail = { ts, ledger: l.sequence, code: errCode(s.error) };
    else firstOk = { ts, ledger: l.sequence };
    if (!firstOk) await sleep(1500);
  }
  check(scn, 'withdraw refused (#9) while ledger time < last_deposit + cooldown', lastFail && lastFail.code === 9 && lastFail.ts < until,
    lastFail ? `ledger ${lastFail.ledger} ts ${lastFail.ts} = anchor + ${lastFail.ts - last_deposit}s` : 'no refusal observed');
  check(scn, 'withdraw allowed from the first ledger with time ≥ last_deposit + cooldown', firstOk && firstOk.ts >= until,
    firstOk ? `ledger ${firstOk.ledger} ts ${firstOk.ts} = anchor + ${firstOk.ts - last_deposit}s` : 'never allowed');
  const w = must(await poolCall(scn, 'withdraw 1 USDC right after the cooldown', K.stress_cool, 'withdraw', { owner: pk('stress_cool'), assets: 1n * U }));
  return { anchor: last_deposit, until, lastFail, firstOk, tx: w.tx };
});

await step('withdrawals_concurrent', async () => {
  const n = st.steps.deposits_50 ? 50 : 20;
  const scn = `concurrent withdrawals (N=${n})`;
  await waitUntilTs(Math.max(...st.ops.filter((o) => /concurrent deposits/.test(o.scn) && o.close_time).map((o) => o.close_time)) + 3_601, 'cooldown of the last batch deposit');
  const who = STRESS.slice(0, n);
  const t0 = Date.now();
  const recs = await Promise.all(who.map(async (nm, i) => {
    if (i % 2 === 0) {
      const sh = BigInt(await P('balance', { owner: pk(nm) }));
      if (sh === 0n) return null;
      return i % 4 === 0
        ? poolCall(scn, 'senior redeem all shares', K[nm], 'redeem', { owner: pk(nm), shares: sh })
        : poolCall(scn, 'senior withdraw half', K[nm], 'withdraw', { owner: pk(nm), assets: BigInt(await P('convert_to_assets', { shares: sh })) / 2n });
    }
    const sh = BigInt(await P('junior_balance', { owner: pk(nm) }));
    if (sh === 0n) return null;
    return poolCall(scn, 'junior redeem all shares', K[nm], 'junior_redeem', { owner: pk(nm), shares: sh });
  }));
  const wall = Date.now() - t0;
  const done = recs.filter(Boolean);
  const ok = done.filter((r) => r.pass).length;
  check(scn, `${ok}/${done.length} parallel withdrawals confirmed`, ok === done.length, `wall ${wall} ms`);
  return { ok, n: done.length, wall_ms: wall, after: await consistency(scn) };
});

await step('liquidations', () => fillAuctions(BORROWERS2, auctions2));

await step('senior_cap', async () => {
  const scn = 'senior_cap';
  const cap = BigInt((await P('config')).senior_cap);
  const lim = BigInt((await P('config')).senior_daily_limit);
  const accts = ['stress_cap_1', 'stress_cap_2', 'stress_cap_3', 'stress_cap_4'];
  let i = 0;
  for (;;) {
    const room = cap - BigInt(await P('total_assets'));
    if (room <= lim || i >= accts.length - 1) break;
    must(await poolCall(scn, `fill toward the cap: deposit ${usd(lim)}`, K[accts[i]], 'deposit', { from: pk(accts[i]), assets: lim }));
    i++;
  }
  const last = accts[i];
  const room = cap - BigInt(await P('total_assets'));
  const over = await poolCall(scn, `deposit(room + 1 stroop = ${usd(room + 1n)}) → TrancheCapExceeded`, K[last], 'deposit', { from: pk(last), assets: room + 1n }, 6);
  const exact = must(await poolCall(scn, `deposit(room = ${usd(room)}) fills senior_cap exactly`, K[last], 'deposit', { from: pk(last), assets: room }));
  check(scn, 'senior total_assets = senior_cap', BigInt(await P('total_assets')) === cap);
  const more = await poolCall(scn, 'any further senior deposit (2 USDC) → TrancheCapExceeded', K.stress_cap_5, 'deposit', { from: pk('stress_cap_5'), assets: 2n * U }, 6);
  return { cap, room, over: over.code, tx: exact.tx, more: more.code, used: accts.slice(0, i + 1) };
});

await step('junior_cap', async () => {
  const scn = 'junior_cap';
  const cap = BigInt((await P('config')).junior_cap);
  const room = cap - BigInt(await P('junior_total_assets'));
  await setupAccounts(['stress_jbig'], () => room);
  const j = K.stress_jbig;
  const over = await poolCall(scn, `junior_deposit(room + 1 stroop = ${usd(room + 1n)}) → TrancheCapExceeded`, j, 'junior_deposit', { from: j.publicKey(), assets: room + 1n }, 6);
  const exact = must(await poolCall(scn, `junior_deposit(room = ${usd(room)}) fills junior_cap exactly`, j, 'junior_deposit', { from: j.publicKey(), assets: room }));
  check(scn, 'junior total_assets = junior_cap', BigInt(await P('junior_total_assets')) === cap);
  const more = await poolCall(scn, 'any further junior deposit (2 USDC) → TrancheCapExceeded', K.stress_01, 'junior_deposit', { from: pk('stress_01'), assets: 2n * U }, 6);
  return { cap, room, over: over.code, tx: exact.tx, more: more.code, at: Number((await position(1, 'stress_jbig')).last_deposit) };
});

await step('phase2_state', () => consistency('after phase 2'));
if (ONLY === 'phase2') { save(); process.exit(0); }

// =================================================================== PHASE 3 (unwind; coverage-bound refusals)

await step('unwind_junior_cap', async () => {
  await waitUntilTs(st.steps.junior_cap.at + 3_601, 'cooldown of the junior-cap deposit');
  const jsh = BigInt(await P('junior_balance', { owner: pk('stress_jbig') }));
  return { tx: must(await poolCall('unwind', 'junior-cap depositor redeems everything', K.stress_jbig, 'junior_redeem', { owner: pk('stress_jbig'), shares: jsh })).tx };
});

await step('junior_ratio_boundary', async () => {
  // Runs in phase 3, after the junior-cap depositor has left and before seniors unwind (the seed
  // junior's cooldown from its phase 1 re-deposit has long passed by then).
  // With senior at its cap, junior exits are bounded by min_junior_ratio_bps × A_s (and
  // min_coverage_bps × committed). The seed junior withdraws exactly down to the bound.
  const scn = 'junior coverage';
  const cfg = await P('config');
  const As = BigInt(await P('total_assets')), Aj = BigInt(await P('junior_total_assets'));
  const ceil = (x, b) => (x * BigInt(b) + 9_999n) / 10_000n;
  const needRatio = ceil(As, cfg.min_junior_ratio_bps), needCov = ceil(BigInt(await P('committed_total')), cfg.min_coverage_bps);
  const need = needRatio > needCov ? needRatio : needCov;
  const excess = Aj - need;
  const sj = K.seed_junior;
  const mine = BigInt(await P('junior_convert_to_assets', { shares: BigInt(await P('junior_balance', { owner: sj.publicKey() })) }));
  if (excess <= 0n || excess >= mine) return { skipped: `excess ${usd(excess)} vs seed junior ${usd(mine)}` };
  const binding = needRatio >= needCov ? 'min_junior_ratio_bps' : 'min_coverage_bps';
  const over = await poolCall(scn, `junior withdraw ${usd(excess + 1n)} (1 stroop past the ${binding} bound) → JuniorCoverageBreached`, sj, 'junior_withdraw', { owner: sj.publicKey(), assets: excess + 1n }, 12);
  const ok = must(await poolCall(scn, `junior withdraw ${usd(excess)} to exactly the ${binding} bound`, sj, 'junior_withdraw', { owner: sj.publicKey(), assets: excess }));
  check(scn, `junior assets = ${binding} bound`, BigInt(await P('junior_total_assets')) === need, usd(need));
  return { binding, need, excess, over: over.code, tx: ok.tx };
});

await step('unwind', async () => {
  const scn = 'unwind';
  const r = {};
  const recs = await Promise.all([...st.steps.senior_cap.used, 'stress_daily_1', 'stress_daily_2', 'stress_cool', ...STRESS].map(async (nm) => {
    const sh = BigInt(await P('balance', { owner: pk(nm) }));
    return sh > 0n ? poolCall(scn, `senior redeem all (${nm})`, K[nm], 'redeem', { owner: pk(nm), shares: sh }) : null;
  }));
  r.redeemed = recs.filter(Boolean).filter((x) => x.pass).length;
  r.failed = recs.filter(Boolean).filter((x) => !x.pass).length;
  return r;
});

await step('coverage_boundary', async () => {
  // Senior back near its seed level, so the committed-capital bound (min_coverage_bps ×
  // committed_total) is the one that binds for junior exits; then the senior entry ratio.
  const scn = 'junior coverage';
  const cfg = await P('config');
  const ceil = (x, b) => (x * BigInt(b) + 9_999n) / 10_000n;
  const As = BigInt(await P('total_assets')), Aj = BigInt(await P('junior_total_assets'));
  const needRatio = ceil(As, cfg.min_junior_ratio_bps), needCov = ceil(BigInt(await P('committed_total')), cfg.min_coverage_bps);
  const need = needRatio > needCov ? needRatio : needCov;
  const binding = needRatio >= needCov ? 'min_junior_ratio_bps' : 'min_coverage_bps';
  const sj = K.seed_junior;
  const excess = Aj - need;
  const r = { binding, need, excess };
  if (excess > 0n) {
    r.over = (await poolCall(scn, `junior withdraw ${usd(excess + 1n)} (1 stroop past the ${binding} bound) → JuniorCoverageBreached`, sj, 'junior_withdraw', { owner: sj.publicKey(), assets: excess + 1n }, 12)).code;
    r.tx = must(await poolCall(scn, `junior withdraw ${usd(excess)} to exactly the ${binding} bound`, sj, 'junior_withdraw', { owner: sj.publicKey(), assets: excess })).tx;
  }
  // Senior entry: A_j ≥ ceil(ratio × (A_s + x)) ⇔ x ≤ A_j·10000/ratio − A_s.
  const Aj2 = BigInt(await P('junior_total_assets')), As2 = BigInt(await P('total_assets'));
  const xmax = (Aj2 * 10_000n) / BigInt(cfg.min_junior_ratio_bps) - As2;
  r.xmax = xmax;
  const f = K.stress_cap_5;
  if (xmax + 1n <= BigInt(cfg.senior_daily_limit) && xmax > 0n) {
    r.entry_over = (await poolCall(scn, `senior deposit ${usd(xmax + 1n)} (1 stroop past junior cover) → InsufficientJuniorCover`, f, 'deposit', { from: f.publicKey(), assets: xmax + 1n }, 8)).code;
    const { s } = await simulate(f.publicKey(), new S.Contract(pool).call('deposit', ...spec('nectar_pool').funcArgsToScVals('deposit', { from: f.publicKey(), assets: xmax })));
    r.entry_exact_ok = !S.rpc.Api.isSimulationError(s);
    check(scn, `senior deposit of exactly ${usd(xmax)} passes the cover check (simulated)`, r.entry_exact_ok, S.rpc.Api.isSimulationError(s) ? s.error.slice(0, 80) : '');
  }
  return r;
});

await step('restore_seed', async () => {
  const scn = 'unwind';
  const taken = [st.steps.junior_ratio_boundary?.excess, st.steps.coverage_boundary?.excess].filter((x) => x && BigInt(x) > 0n).reduce((a, b) => a + BigInt(b), 0n);
  if (taken === 0n) return { taken: 0n };
  return { taken, tx: must(await poolCall(scn, `seed junior re-deposits ${usd(taken)}`, K.seed_junior, 'junior_deposit', { from: pk('seed_junior'), assets: taken })).tx };
});

await step('daily_window_reset', async () => {
  const { window_start } = st.steps.daily_limit;
  const now = Number((await latest()).closeTime);
  if (now < window_start + 86_400) return undefined; // not yet; leaves the step open for a later run
  const r = await poolCall('senior_daily_limit', 'first deposit after the 24h window → allowed again', K.stress_daily_1, 'deposit', { from: pk('stress_daily_1'), assets: 1n * U });
  return { tx: r.tx, ok: r.pass };
}).then((v) => { if (v === true) delete st.steps.daily_window_reset; });

await step('final_state', () => consistency('final'));
st.finished = new Date().toISOString();
save();
log(`done: ${st.ops.length} ops, ${st.ops.filter((o) => o.pass).length} as expected; ${st.checks.filter((c) => c.ok).length}/${st.checks.length} checks`);
for (const [k, v] of Object.entries(st.steps.liquidations ?? {})) if (v?.tx) log(`liquidation ${k}: ${explorer(v.tx)}`);
