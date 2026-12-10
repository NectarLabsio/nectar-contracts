// Nectar v2 PRIVATE BETA deployment to Stellar mainnet.
//
//   cd scripts/mainnet && npm ci
//   NECTAR_MAINNET_RPC=https://… node deploy-beta.mjs                       # dry run (default)
//   NECTAR_MAINNET_RPC=… NECTAR_MAINNET_CONFIG=./beta.json \
//     NECTAR_MAINNET_KEYS=/secure/path/deployer.json \
//     node deploy-beta.mjs --submit --i-have-confirmation                    # real submission
//   node deploy-beta.mjs --emit-house-line                                    # print the Timelock queue call
//   node deploy-beta.mjs --verify                                             # on-chain checks of deployments/mainnet-beta.json
//
// Safety rails, in order:
//   1. Every WASM in target/wasm32v1-none/release must match the SHA-256 in FREEZE-NOTE.md, or
//      nothing else runs.
//   2. Every external address (Circle USDC SAC, Reflector feeds, Blend v2 pool, Soroswap router)
//      is checked on mainnet before use: the SAC id is derived from the Circle issuer with the
//      SDK; Reflector must answer decimals() = 14 with a fresh XLM price; the Blend pool must be
//      registered by the Blend v2 pool factory and list USDC and XLM reserves; the Soroswap
//      router must quote an XLM→USDC path. Any unset or unverifiable address stops the run.
//   3. The default is a dry run: it builds and simulates against the mainnet RPC, signs nothing
//      and submits nothing. Real submission needs both --submit and --i-have-confirmation.
//   4. Keys are read from the file named by NECTAR_MAINNET_KEYS (JSON {"deployer": "S…"}). The
//      script never generates, prints or copies a mainnet key. The dry run needs no key at all.
//   5. No commitment line is created here. Per ADR 0005 the house line is proposed through the
//      Timelock once deposits cover it; --emit-house-line prints that queue call, unsigned.
//      --emit-venues prints every venue proposal (contracts #53): EURC collateral and route,
//      BLNT Fixed on the executor, and the three lines of VENUE_LINES, unsigned.
//   6. No Blend supply exposure in the beta (PB-01: juniors can exit ahead of an adapter
//      write-down; this also removes PB-04 and PB-09). BlendSupplyAdapter is not deployed,
//      set_adapter is never called (adapter() stays None, so supply_to_adapter returns
//      NotConfigured #15), and adapter_buffer_bps = 10000 as a second layer. The plan is
//      asserted before anything runs, and checked on chain after deployment (--verify).
//
// Output (real submission only): deployments/mainnet-beta.json. Dry run: deployments/mainnet-beta.dryrun.json.

import * as S from '@stellar/stellar-sdk';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

const ROOT = path.resolve(import.meta.dirname, '..', '..');
const ARGS = new Set(process.argv.slice(2));
const SUBMIT = ARGS.has('--submit');
const CONFIRMED = ARGS.has('--i-have-confirmation');
// --emit-line N prints the unsigned Timelock proposal for VENUE_LINES[N-1]; --emit-house-line = line 1.
const argv = process.argv.slice(2);
const EMIT_N = ARGS.has('--emit-house-line') ? 1 : argv.includes('--emit-line') ? Number(argv[argv.indexOf('--emit-line') + 1]) : 0;
const VERIFY = ARGS.has('--verify');
const DRY = !SUBMIT;
const PASSPHRASE = S.Networks.PUBLIC;
const RPC_URL = process.env.NECTAR_MAINNET_RPC;
const HORIZON = process.env.NECTAR_MAINNET_HORIZON ?? 'https://horizon.stellar.org';
const U = 10_000_000n;
const DAY = 86_400n;

if (SUBMIT && !CONFIRMED) {
  console.error('refusing: --submit needs --i-have-confirmation (Kunal\'s explicit go-ahead for this deployment)');
  process.exit(2);
}
if (!RPC_URL) {
  console.error('set NECTAR_MAINNET_RPC to a mainnet Soroban RPC URL (e.g. https://mainnet.sorobanrpc.com)');
  process.exit(2);
}
const server = new S.rpc.Server(RPC_URL);
const log = (...a) => console.log(new Date().toISOString().slice(11, 19), ...a);

// ------------------------------------------------------------------ external addresses
// Each value was checked against the source named next to it; the script re-verifies every one
// on chain before use (verifyExternal). Leave a value as null to make the script refuse to run.

const CIRCLE_USDC_ISSUER = 'GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN';
// Circle EURC (developers.stellar.org asset list; the SAC id derived from it is the EURC reserve
// of BLNT Fixed).
const CIRCLE_EURC_ISSUER = 'GDHU6WRG4IEQXM5NZ4BMPKOXHW76MZM4Y2IEMFDVXBSDP6SJY4ITNPP2';
const EXTERNAL = {
  // developers.stellar.org/docs/data/oracles/oracle-providers ("External CEXs & DEXs", base USD, 14 decimals)
  reflector_external: 'CAFJZQWSED6YAWZU3GWRTOCNPPCGBN32L7QV43XX5LZLFTK6JLN34DLN',
  // same page ("Stellar Mainnet DEX", base USDC, 14 decimals)
  reflector_dex: 'CALI2BYU2JE6WVRUFYTS6MSBNEHGJ35P4AVCZYF3B6QOE3QKOB2PLE6M',
  // github.com/blend-capital/blend-utils mainnet.contracts.json: poolFactoryV2 and FixedV2
  blend_pool_factory_v2: 'CDSYOAVXFY7SM5S64IZPPPYB4GVGGLMQVFREPSQQEZVIWXX5R23G4QSU',
  blend_pool: process.env.NECTAR_BLEND_POOL ?? 'CAJJZSGMMM3PD7N33TAPHGBUGTB43OC73HVIK2L2G6BNGGGYOSSYBXBD',
  // github.com/soroswap/core public/mainnet.contracts.json: router. Reported for comparison only:
  // its XLM/USDC pair is too thin to sell liquidation collateral (contracts #51).
  soroswap_router: 'CAG5LRYQ5JVEUI5TEID72EYOVX44TTUJT5BQR2J6J77FH65PCCFAJDDH',
  // Aquarius XLM/USDC concentrated pool (router CBQDHNBF… get_pools([XLM, USDC])). The executor
  // sells XLM here through AquariusRouterShim. The script re-checks tokens and depth on chain.
  aquarius_xlm_usdc_pool: process.env.NECTAR_AQUARIUS_POOL ?? 'CBBMQBNHB2FYVZYV7VNHOJHUMTFJLR4PUMRVQYNW6RHIKZO2NQMIBUCV',
};
// AquariusRouterShim is not part of audit-freeze-v2 (contracts #51). Its build is pinned here instead.
// Post-deploy venues (contracts #48, #53). Checked by verifyVenues, proposed by --emit-venues.
const VENUES = {
  // BLNT V3 Fixed pool (BLNT-Protocol): open (no access controller), XLM/USDC/EURC reserves.
  blnt_fixed_pool: process.env.NECTAR_BLNT_POOL ?? 'CACSQWCMKG45TUHCQ3LXHOB7YEEJH4W376ZHQPXH2IZ3TE4NJHFZMCY7',
  // Aquarius EURC/USDC concentrated pool (router get_pools([EURC, USDC])).
  aquarius_eurc_usdc_pool: process.env.NECTAR_AQUARIUS_EURC_POOL ?? 'CDTSE6RLRI7ZO25JSER6E4SQR4PHJJNONEGS5HDJ3Y6LAKECRZKYN5CA',
};
const SHIM = 'aquarius_router_shim';
const SHIM_SHA256 = '58290dc1c1aa7611404c50d651af1571d2c4383494d0992a7e28519b3670c1fb';
// Price impact allowed for selling one per-execution cap of XLM on the Aquarius pool.
const MAX_ROUTE_IMPACT_BPS = 50n;

// ------------------------------------------------------------------ beta parameters ("tight")

const BETA = {
  senior_cap: 20_000n * U,
  junior_cap: 5_000n * U,
  senior_daily_limit: 10_000n * U, // SPEC §8
  cooldown_secs: 3_600n,
  min_coverage_bps: 1_000,
  min_junior_ratio_bps: 1_000,
  fee_base_bps: 0,
  fee_premium_bps: 1_500,
  fee_discount_bps: 1_000,
  keeper_bps: 1_000,
  junior_weight: 3,
  capacity_bps: 10_000,
  premium_grace_secs: DAY,
  // Beta only: 10000 (no lending at all) instead of the 2000 launch value (ADR 0004). With no
  // adapter set this is a second layer: even if set_adapter were later queued by mistake,
  // supply_to_adapter could not move cash out while it stays 10000.
  adapter_buffer_bps: 10_000,
};
const BREAKER = { max_deviation_bps: 500, max_staleness_secs: 600n };
const ROUTE = { max_slippage_bps: 200, max_staleness_secs: 600n };
const REGISTRY = { min_bond: 1_000n * U, unbonding_secs: 7n * DAY };
const TIMELOCK = { standard_delay: 48n * 3_600n, upgrade_delay: 7n * DAY };
const HOUSE_LINE = {
  notional_cap: 5_000n * U, per_exec_cap: 1_000n * U, haircut_bps: 1_000, discount_floor_bps: 200,
  premium_bps_per_year: 0, expiry_days: 365n,
};
// One executor per line (pre-deploy audit): the executor does not see the line id, so a shared
// executor would let an operator liquidate any routed collateral through any line, bypassing that
// collateral's breaker and caps. Each executor allows only its line's market and collateral.
const EXECUTORS = [
  { key: 'blend_xlm', label: 'executor-blend-xlm', market: 'blend_pool', collateral: 'xlm' },
  { key: 'blnt_xlm', label: 'executor-blnt-xlm', market: 'blnt_fixed_pool', collateral: 'xlm' },
  { key: 'blnt_eurc', label: 'executor-blnt-eurc', market: 'blnt_fixed_pool', collateral: 'eurc' },
];
const marketAddr = (m) => (m === 'blend_pool' ? EXTERNAL.blend_pool : VENUES[m]);
// Lines (contracts #53, ADR 0007). Notional sums to the beta's 5,000 total. Proposed one at a
// time through the Timelock with --emit-line N (line 1 = the Blend house line).
const VENUE_LINES = [
  { label: 'blend-fixed-v2/XLM', executor: 'blend_xlm', notional_cap: 2_500n * U },
  { label: 'blnt-fixed/XLM', executor: 'blnt_xlm', notional_cap: 1_500n * U },
  { label: 'blnt-fixed/EURC', executor: 'blnt_eurc', notional_cap: 1_000n * U },
];
const lineExec = (l) => EXECUTORS.find((e) => e.key === l.executor);
const VENUE_CAPS = { xlm: 4_000n * U, eurc: 1_000n * U };
{
  const total = VENUE_LINES.reduce((a, l) => a + l.notional_cap, 0n);
  const capTotal = VENUE_CAPS.xlm + VENUE_CAPS.eurc;
  if (total !== HOUSE_LINE.notional_cap || capTotal !== HOUSE_LINE.notional_cap) {
    console.error(`refusing: venue lines (${total / U}) and caps (${capTotal / U}) must each total the beta's ${HOUSE_LINE.notional_cap / U}`);
    process.exit(5);
  }
  for (const c of ['xlm', 'eurc']) {
    const sum = VENUE_LINES.filter((l) => lineExec(l).collateral === c).reduce((a, l) => a + l.notional_cap, 0n);
    if (sum !== VENUE_CAPS[c]) { console.error(`refusing: ${c} lines ${sum / U} ≠ cap ${VENUE_CAPS[c] / U}`); process.exit(5); }
  }
}

// ------------------------------------------------------------------ 1. WASM freeze check

// The freeze check covers all five audited contracts; the beta deploys four (no BlendSupplyAdapter).
const CORE = ['nectar_pool', 'operator_registry', 'timelock', 'blend_supply_adapter', 'blend_liquidation_executor'];
const BETA_CORE = ['nectar_pool', 'operator_registry', 'timelock', 'blend_liquidation_executor'];
const wasmPath = (n) => path.join(ROOT, 'target/wasm32v1-none/release', `${n}.wasm`);
const sha256 = (b) => crypto.createHash('sha256').update(b).digest();

function verifyFreeze() {
  const note = fs.readFileSync(path.join(ROOT, 'FREEZE-NOTE.md'), 'utf8');
  const want = {};
  for (const m of note.matchAll(/`([a-z_]+)\.wasm`\s*\|[^|]*\|\s*`([0-9a-f]{64})`/g)) want[m[1]] = m[2];
  const bad = [];
  for (const n of CORE) {
    if (!want[n]) { bad.push(`${n}: no hash in FREEZE-NOTE.md`); continue; }
    if (!fs.existsSync(wasmPath(n))) { bad.push(`${n}: ${path.relative(ROOT, wasmPath(n))} missing (run stellar contract build)`); continue; }
    const got = sha256(fs.readFileSync(wasmPath(n))).toString('hex');
    if (got !== want[n]) bad.push(`${n}: sha256 ${got} ≠ FREEZE-NOTE ${want[n]}`);
  }
  if (bad.length) {
    console.error('refusing: WASM does not match FREEZE-NOTE.md\n  ' + bad.join('\n  '));
    process.exit(3);
  }
  log(`WASM freeze check: ${CORE.length}/${CORE.length} match FREEZE-NOTE.md`);
  const shimGot = fs.existsSync(wasmPath(SHIM)) ? sha256(fs.readFileSync(wasmPath(SHIM))).toString('hex') : 'missing';
  if (shimGot !== SHIM_SHA256) {
    console.error(`refusing: ${SHIM}.wasm sha256 ${shimGot} ≠ pinned ${SHIM_SHA256}`);
    process.exit(3);
  }
  log(`${SHIM}.wasm matches the pinned hash (not audited; contracts #51)`);
  want[SHIM] = SHIM_SHA256;
  return want;
}

// ------------------------------------------------------------------ RPC helpers

const specCache = new Map();
const spec = (n) => {
  if (!specCache.has(n)) specCache.set(n, S.contract.Spec.fromWasm(fs.readFileSync(wasmPath(n))));
  return specCache.get(n);
};
const addrV = (a) => S.nativeToScVal(a, { type: 'address' });
const A = (a) => ({ tag: 'Stellar', values: [a] });
const OTHER = (sym) => ({ tag: 'Other', values: [sym] });

async function sim(source, op, timeout = 300) {
  const acct = await server.getAccount(source);
  const tx = new S.TransactionBuilder(acct, { fee: '1000', networkPassphrase: PASSPHRASE }).addOperation(op).setTimeout(timeout).build();
  return { tx, s: await server.simulateTransaction(tx) };
}
async function rawCall(source, contract, fn, ...args) {
  const { s } = await sim(source, new S.Contract(contract).call(fn, ...args));
  if (S.rpc.Api.isSimulationError(s)) throw new Error(`${fn}: ${s.error.split('\n')[0]}`);
  return S.scValToNative(s.result.retval);
}
async function contractExists(id) {
  return (await server.getLedgerEntries(new S.Contract(id).getFootprint())).entries.length > 0;
}
function contractIdFor(deployer, salt) {
  const preimage = S.xdr.HashIdPreimage.envelopeTypeContractId(new S.xdr.HashIdPreimageContractId({
    networkId: sha256(Buffer.from(PASSPHRASE)),
    contractIdPreimage: S.xdr.ContractIdPreimage.contractIdPreimageFromAddress(new S.xdr.ContractIdPreimageFromAddress({
      address: new S.Address(deployer).toScAddress(), salt,
    })),
  }));
  return S.StrKey.encodeContract(sha256(preimage.toXDR()));
}
const saltFor = (label) => sha256(Buffer.from(`nectar-v2-mainnet-beta/${label}`));

// ------------------------------------------------------------------ 2. external verification

async function verifyExternal(probe) {
  const fail = [];
  const out = {};
  for (const [k, v] of Object.entries(EXTERNAL)) if (!v) fail.push(`${k} is not set (TODO)`);
  if (fail.length) return { fail, out };

  // Circle USDC: derive the SAC id from the issuer; the SAC must exist and report USDC.
  const usdcAsset = new S.Asset('USDC', CIRCLE_USDC_ISSUER);
  out.usdc = usdcAsset.contractId(PASSPHRASE);
  out.xlm = S.Asset.native().contractId(PASSPHRASE);
  if (!(await contractExists(out.usdc))) fail.push(`USDC SAC ${out.usdc} not deployed`);
  else {
    const name = await rawCall(probe, out.usdc, 'name').catch((e) => e.message);
    const dec = await rawCall(probe, out.usdc, 'decimals').catch(() => null);
    if (name !== `USDC:${CIRCLE_USDC_ISSUER}` || dec !== 7) fail.push(`USDC SAC name/decimals unexpected: ${name} / ${dec}`);
  }

  // Reflector feeds: 14 decimals, 300 s resolution, a fresh XLM price on each.
  const now = BigInt(Math.floor(Date.now() / 1000));
  const feed = async (id, asset, label) => {
    const dec = await rawCall(probe, id, 'decimals').catch((e) => e.message);
    const res = await rawCall(probe, id, 'resolution').catch((e) => e.message);
    const lp = await rawCall(probe, id, 'lastprice', S.xdr.ScVal.scvVec([
      S.xdr.ScVal.scvSymbol(asset.tag), asset.tag === 'Stellar' ? addrV(asset.values[0]) : S.xdr.ScVal.scvSymbol(asset.values[0]),
    ])).catch((e) => e.message);
    const age = lp && typeof lp === 'object' ? now - BigInt(lp.timestamp) : null;
    out[label] = { decimals: dec, resolution: res, xlm_price: lp?.price?.toString?.(), age_secs: age?.toString() };
    if (dec !== 14) fail.push(`${label}: decimals ${dec} ≠ 14`);
    if (res !== 300) fail.push(`${label}: resolution ${res} ≠ 300`);
    if (age === null || age > 900n) fail.push(`${label}: no fresh XLM price (${typeof lp === 'string' ? lp : `age ${age}s`})`);
  };
  await feed(EXTERNAL.reflector_external, OTHER('XLM'), 'reflector_external');
  await feed(EXTERNAL.reflector_dex, A(out.xlm), 'reflector_dex');

  // Blend v2 pool: registered by the v2 factory, with USDC and XLM reserves enabled.
  const isPool = await rawCall(probe, EXTERNAL.blend_pool_factory_v2, 'is_pool', addrV(EXTERNAL.blend_pool)).catch((e) => e.message);
  if (isPool !== true) fail.push(`Blend pool ${EXTERNAL.blend_pool} is not registered by pool factory v2 (${isPool})`);
  for (const [sym, id] of [['USDC', out.usdc], ['XLM', out.xlm]]) {
    const r = await rawCall(probe, EXTERNAL.blend_pool, 'get_reserve', addrV(id)).catch((e) => e.message);
    if (typeof r !== 'object' || !r?.config?.enabled) fail.push(`Blend pool: ${sym} reserve missing or disabled (${typeof r === 'string' ? r : 'disabled'})`);
    else out[`blend_${sym.toLowerCase()}_reserve_index`] = r.config.index;
  }
  const pcfg = await rawCall(probe, EXTERNAL.blend_pool, 'get_config').catch((e) => e.message);
  out.blend_pool_oracle = pcfg?.oracle;
  out.blend_pool_status = pcfg?.status;

  // Soroswap router: a quote for 1 XLM → USDC must exist (proves the pair and the interface).
  const quote = await rawCall(probe, EXTERNAL.soroswap_router, 'router_get_amounts_out',
    S.nativeToScVal(1n * U, { type: 'i128' }), S.xdr.ScVal.scvVec([addrV(out.xlm), addrV(out.usdc)])).catch((e) => e.message);
  if (!Array.isArray(quote)) fail.push(`Soroswap router: no XLM→USDC quote (${quote})`);
  else out.soroswap_quote_1_xlm = quote[1].toString();
  const pair = await rawCall(probe, EXTERNAL.soroswap_router, 'router_pair_for', addrV(out.xlm), addrV(out.usdc)).catch((e) => e.message);
  out.soroswap_xlm_usdc_pair = pair;

  // Aquarius pool: holds XLM and USDC, and selling one per-execution cap of XLM moves the price
  // by at most MAX_ROUTE_IMPACT_BPS versus a 1 XLM quote.
  const aq = EXTERNAL.aquarius_xlm_usdc_pool;
  const toks = await rawCall(probe, aq, 'get_tokens').catch((e) => e.message);
  if (!Array.isArray(toks) || !toks.includes(out.xlm) || !toks.includes(out.usdc)) fail.push(`Aquarius pool ${aq}: tokens ${JSON.stringify(toks)} lack XLM/USDC`);
  else {
    const iX = toks.indexOf(out.xlm), iU = toks.indexOf(out.usdc);
    const q = (n) => rawCall(probe, aq, 'estimate_swap', S.nativeToScVal(iX, { type: 'u32' }), S.nativeToScVal(iU, { type: 'u32' }), S.nativeToScVal(n, { type: 'u128' }));
    const one = BigInt(await q(1n * U).catch(() => 0n));
    const sell = one > 0n ? (HOUSE_LINE.per_exec_cap * U) / one : 0n; // XLM stroops worth one per-exec cap
    const big = sell > 0n ? BigInt(await q(sell).catch(() => 0n)) : 0n;
    const ideal = (one * sell) / U;
    const impact = ideal > 0n ? ((ideal - big) * 10_000n) / ideal : 10_000n;
    out.aquarius_quote_1_xlm = one.toString();
    out.aquarius_sell_xlm = (sell / U).toString();
    out.aquarius_impact_bps = impact.toString();
    if (impact > MAX_ROUTE_IMPACT_BPS) fail.push(`Aquarius pool: selling ${sell / U} XLM costs ${impact} bps > ${MAX_ROUTE_IMPACT_BPS}`);
    // Same size on Soroswap, for the record.
    const ss = await rawCall(probe, EXTERNAL.soroswap_router, 'router_get_amounts_out',
      S.nativeToScVal(sell, { type: 'i128' }), S.xdr.ScVal.scvVec([addrV(out.xlm), addrV(out.usdc)])).catch(() => null);
    if (Array.isArray(ss) && ideal > 0n) out.soroswap_impact_bps = (((ideal - BigInt(ss[1])) * 10_000n) / ideal).toString();
  }
  return { fail, out };
}

/**
 * Venue facts for the post-deploy proposals: Circle EURC, a fresh Reflector EURC price, Aquarius
 * EURC depth, and BLNT Fixed open with the needed reserves. Reported in every run. They block
 * only --emit-venues, not the deploy.
 */
async function verifyVenues(probe, ext) {
  const fail = [];
  const out = {};
  out.eurc = new S.Asset('EURC', CIRCLE_EURC_ISSUER).contractId(PASSPHRASE);
  const name = await rawCall(probe, out.eurc, 'name').catch((e) => e.message);
  if (name !== `EURC:${CIRCLE_EURC_ISSUER}`) fail.push(`EURC SAC name unexpected: ${name}`);

  const now = BigInt(Math.floor(Date.now() / 1000));
  const lp = await rawCall(probe, EXTERNAL.reflector_external, 'lastprice',
    S.xdr.ScVal.scvVec([S.xdr.ScVal.scvSymbol('Other'), S.xdr.ScVal.scvSymbol('EURC')])).catch((e) => e.message);
  const eurPrice = lp && typeof lp === 'object' ? BigInt(lp.price) : 0n; // 14 decimals, USD
  out.reflector_eurc = eurPrice.toString();
  out.reflector_eurc_age = lp && typeof lp === 'object' ? String(now - BigInt(lp.timestamp)) : null;
  if (eurPrice === 0n || now - BigInt(lp.timestamp) > ROUTE.max_staleness_secs) fail.push(`Reflector Other("EURC") missing or stale (${JSON.stringify(out.reflector_eurc_age)} s)`);

  // Aquarius EURC/USDC: 1 EURC quote within 200 bps of the oracle (the executor's floor), and one
  // per-execution cap of EURC moves the price by at most MAX_ROUTE_IMPACT_BPS.
  const aq = VENUES.aquarius_eurc_usdc_pool;
  const toks = await rawCall(probe, aq, 'get_tokens').catch((e) => e.message);
  if (!Array.isArray(toks) || !toks.includes(out.eurc) || !toks.includes(ext.usdc)) fail.push(`Aquarius EURC pool ${aq}: tokens lack EURC/USDC`);
  else if (eurPrice > 0n) {
    const iE = toks.indexOf(out.eurc), iU = toks.indexOf(ext.usdc);
    const q = (n) => rawCall(probe, aq, 'estimate_swap', S.nativeToScVal(iE, { type: 'u32' }), S.nativeToScVal(iU, { type: 'u32' }), S.nativeToScVal(n, { type: 'u128' })).then(BigInt).catch(() => 0n);
    const one = await q(1n * U);
    const oracleOne = eurPrice / 10_000_000n; // 14 → 7 decimals
    const off = oracleOne > 0n ? ((oracleOne - one) * 10_000n) / oracleOne : 10_000n;
    const sell = one > 0n ? (HOUSE_LINE.per_exec_cap * U) / one : 0n;
    const big = sell > 0n ? await q(sell) : 0n;
    const ideal = (one * sell) / U;
    const impact = ideal > 0n ? ((ideal - big) * 10_000n) / ideal : 10_000n;
    Object.assign(out, { aquarius_eurc_quote_1: one.toString(), aquarius_eurc_vs_oracle_bps: off.toString(), aquarius_eurc_impact_bps: impact.toString() });
    if (off > BigInt(ROUTE.max_slippage_bps)) fail.push(`Aquarius EURC quote is ${off} bps under the oracle (floor allows ${ROUTE.max_slippage_bps})`);
    if (impact > MAX_ROUTE_IMPACT_BPS) fail.push(`Aquarius EURC: one per-exec cap costs ${impact} bps > ${MAX_ROUTE_IMPACT_BPS}`);
  }

  // BLNT Fixed: open pool (AccessCtrl void), XLM/USDC/EURC reserves, not frozen or in setup.
  const bp = VENUES.blnt_fixed_pool;
  const res = await rawCall(probe, bp, 'get_reserve_list').catch((e) => e.message);
  for (const [k, a] of [['XLM', ext.xlm], ['USDC', ext.usdc], ['EURC', out.eurc]]) if (!Array.isArray(res) || !res.includes(a)) fail.push(`BLNT Fixed: no ${k} reserve`);
  const bcfg = await rawCall(probe, bp, 'get_config').catch((e) => e.message);
  out.blnt_status = bcfg?.status;
  if (!(Number(bcfg?.status) <= 3)) fail.push(`BLNT Fixed status ${bcfg?.status} (frozen or setup)`);
  const inst = await server.getLedgerEntries(new S.Contract(bp).getFootprint()).catch(() => null);
  const raw = inst?.entries?.[0] ? JSON.stringify(inst.entries[0].val, (k, v) => (typeof v === 'bigint' ? v.toString() : v)) : '';
  out.blnt_open = /"AccessCtrl"\},"val":"void"/.test(raw);
  if (!out.blnt_open) fail.push('BLNT Fixed: access controller set or unreadable (the executor would need permissions)');
  return { fail, out };
}

// ------------------------------------------------------------------ 3. accounts

async function horizonAccount(pub) {
  const r = await fetch(`${HORIZON}/accounts/${pub}`);
  return r.ok ? r.json() : null;
}
async function verifyMultisig(label, pub, threshold, signers) {
  const a = await horizonAccount(pub);
  if (!a) return [`${label} ${pub} does not exist on mainnet`];
  const bad = [];
  const others = a.signers.filter((s) => s.key !== pub && s.weight > 0);
  if (others.some((s) => s.type !== 'ed25519_public_key')) bad.push(`${label}: every signer must be an ed25519 key (no hash-x / pre-auth signers)`);
  const master = a.signers.find((s) => s.key === pub)?.weight ?? 0;
  if (master !== 0) bad.push(`${label}: master key weight ${master}, must be 0`);
  if (others.length !== signers) bad.push(`${label}: ${others.length} signers, expected ${signers}`);
  const t = a.thresholds;
  if (t.low_threshold !== threshold || t.med_threshold !== threshold || t.high_threshold !== threshold) {
    bad.push(`${label}: thresholds ${t.low_threshold}/${t.med_threshold}/${t.high_threshold}, expected ${threshold} each`);
  }
  if (others.some((s) => s.weight !== 1)) bad.push(`${label}: every signer must have weight 1`);
  return { bad, keys: others.map((s) => s.key) };
}

function loadConfig() {
  const p = process.env.NECTAR_MAINNET_CONFIG;
  if (!p) return null;
  const c = JSON.parse(fs.readFileSync(p, 'utf8'));
  for (const k of ['deployer', 'admin_multisig', 'guardian_multisig']) {
    if (!c[k] || !S.StrKey.isValidEd25519PublicKey(c[k])) throw new Error(`config ${k} must be a G… public key`);
  }
  return c;
}
function loadDeployerKey(expectPub) {
  const p = process.env.NECTAR_MAINNET_KEYS;
  if (!p) throw new Error('set NECTAR_MAINNET_KEYS to the deployer key file (JSON {"deployer":"S…"})');
  const st = fs.statSync(p);
  if ((st.mode & 0o077) !== 0) throw new Error(`${p} must be mode 0600`);
  let kp;
  try {
    kp = S.Keypair.fromSecret(JSON.parse(fs.readFileSync(p, 'utf8')).deployer);
  } catch {
    // Never echo the file: a JSON parse error would print the secret's source line.
    throw new Error(`${p} is not valid JSON of the form {"deployer":"S…"} (content not shown)`);
  }
  if (kp.publicKey() !== expectPub) throw new Error('key file deployer does not match NECTAR_MAINNET_CONFIG.deployer');
  return kp;
}

// ------------------------------------------------------------------ 4. the plan

function contractCall(id, specName, fn, args) {
  const sp = spec(specName);
  return new S.Contract(id).call(fn, ...sp.funcArgsToScVals(fn, args));
}

function buildPlan(deployer, cfg, ext, hashes) {
  const id = (label) => contractIdFor(deployer, saltFor(label));
  const ex = Object.fromEntries(EXECUTORS.map((e) => [e.key, id(e.label)]));
  const c = {
    timelock: id('timelock'), operator_registry: id('operator-registry'), pool: id('nectar-pool'),
    executors: ex, aquarius_router_shim: id('aquarius-router-shim'),
  };
  const deploy = (label, name, ctor) => ({
    kind: 'deploy', label, name, id: id(label),
    op: () => S.Operation.createCustomContract({
      address: new S.Address(deployer), wasmHash: Buffer.from(hashes[name], 'hex'), salt: saltFor(label),
      constructorArgs: spec(name).funcArgsToScVals('__constructor', ctor),
    }),
  });
  const call = (label, cid, name, fn, args) => ({ kind: 'call', label, id: cid, name, op: () => contractCall(cid, name, fn, args) });
  const POOL_CONFIG = { usdc: ext.usdc, admin: deployer, guardian: cfg.guardian_multisig, ...BETA };
  const EXEC = 'blend_liquidation_executor';
  const coll = { xlm: ext.xlm, eurc: ext.eurc };
  const oracleOf = { xlm: OTHER('XLM'), eurc: OTHER('EURC') };
  return {
    contracts: c,
    pool_config: POOL_CONFIG,
    steps: [
      ...[...BETA_CORE, SHIM].map((n) => ({ kind: 'upload', label: `upload ${n}`, name: n, op: () => S.Operation.uploadContractWasm({ wasm: fs.readFileSync(wasmPath(n)) }) })),
      deploy('timelock', 'timelock', { config: { admin: cfg.admin_multisig, ...TIMELOCK } }),
      deploy('operator-registry', 'operator_registry', { config: { admin: deployer, guardian: cfg.guardian_multisig, usdc: ext.usdc, ...REGISTRY } }),
      deploy('nectar-pool', 'nectar_pool', { config: POOL_CONFIG }),
      ...EXECUTORS.map((e) => deploy(e.label, EXEC, { config: { pool: c.pool, usdc: ext.usdc, admin: deployer, reflector: EXTERNAL.reflector_external, blend_pools: [marketAddr(e.market)] } })),
      deploy('aquarius-router-shim', SHIM, { admin: deployer }),
      call('shim.set_venue(XLM→USDC)', c.aquarius_router_shim, SHIM, 'set_venue', { token_in: ext.xlm, token_out: ext.usdc, pool: EXTERNAL.aquarius_xlm_usdc_pool }),
      call('shim.set_venue(EURC→USDC)', c.aquarius_router_shim, SHIM, 'set_venue', { token_in: ext.eurc, token_out: ext.usdc, pool: VENUES.aquarius_eurc_usdc_pool }),
      call('registry.set_pool', c.operator_registry, 'operator_registry', 'set_pool', { pool: c.pool }),
      call('pool.set_registry', c.pool, 'nectar_pool', 'set_registry', { registry: c.operator_registry }),
      call('pool.set_oracles', c.pool, 'nectar_pool', 'set_oracles', { oracles: { external: EXTERNAL.reflector_external, dex: EXTERNAL.reflector_dex } }),
      call('pool.set_collateral(XLM)', c.pool, 'nectar_pool', 'set_collateral', {
        collateral: ext.xlm, cfg: { external_asset: OTHER('XLM'), dex_feed: { tag: 'Asset', values: [A(ext.xlm)] }, ...BREAKER },
      }),
      // EURC: external feed only (the Reflector DEX feed has no EURC).
      call('pool.set_collateral(EURC)', c.pool, 'nectar_pool', 'set_collateral', {
        collateral: ext.eurc, cfg: { external_asset: OTHER('EURC'), dex_feed: { tag: 'Disabled', values: undefined }, ...BREAKER },
      }),
      call('pool.set_collateral_cap(XLM)', c.pool, 'nectar_pool', 'set_collateral_cap', { collateral: ext.xlm, cap: VENUE_CAPS.xlm }),
      call('pool.set_collateral_cap(EURC)', c.pool, 'nectar_pool', 'set_collateral_cap', { collateral: ext.eurc, cap: VENUE_CAPS.eurc }),
      ...EXECUTORS.map((e) => call(`${e.label}.set_route(${e.collateral.toUpperCase()})`, ex[e.key], EXEC, 'set_route', {
        collateral: coll[e.collateral], route: { router: c.aquarius_router_shim, oracle_asset: oracleOf[e.collateral], ...ROUTE },
      })),
      // No create_line: ADR 0005 (lines go through the Timelock after deposits).
      // No BlendSupplyAdapter and no set_adapter: the beta has no Blend supply exposure (PB-01).
      // Handover last: every wiring step precedes every set_admin, which makes resume safe.
      ...[['nectar_pool', c.pool], ['operator_registry', c.operator_registry],
        ...EXECUTORS.map((e) => [EXEC, ex[e.key]])].map(([n, cid]) => ({ ...call(`${n}${n === EXEC ? ` ${cid.slice(0, 6)}` : ''}.set_admin(Timelock)`, cid, n, 'set_admin', { admin: c.timelock }), handover: true })),
      { ...call(`${SHIM}.set_admin(Timelock)`, c.aquarius_router_shim, SHIM, 'set_admin', { new_admin: c.timelock }), handover: true },
    ],
  };
}

/** Beta invariants that hold for the plan itself, before anything is simulated or signed. */
function assertBetaPlan(plan) {
  const bad = [];
  const pc = plan.pool_config;
  if (pc.adapter_buffer_bps !== 10_000) bad.push(`adapter_buffer_bps ${pc.adapter_buffer_bps} ≠ 10000`);
  if (pc.senior_cap !== 20_000n * U) bad.push(`senior_cap ${pc.senior_cap} ≠ 20,000 USDC`);
  if (pc.junior_cap !== 5_000n * U) bad.push(`junior_cap ${pc.junior_cap} ≠ 5,000 USDC`);
  if (HOUSE_LINE.notional_cap !== 5_000n * U || HOUSE_LINE.per_exec_cap !== 1_000n * U) bad.push('house line caps ≠ 5,000 / 1,000');
  if (new Set(EXECUTORS.map((e) => plan.contracts.executors[e.key])).size !== EXECUTORS.length) bad.push('executors are not distinct');
  for (const st of plan.steps) {
    if (/set_adapter|create_line/.test(st.label) || st.name === 'blend_supply_adapter' || /supply-adapter/.test(st.label)) bad.push(`forbidden step in the beta plan: ${st.label}`);
  }
  if (bad.length) {
    console.error('refusing: beta plan violates the no-Blend-exposure / cap rules\n  ' + bad.join('\n  '));
    process.exit(5);
  }
  log('beta plan: no adapter, no set_adapter, no create_line; adapter_buffer_bps 10000; caps 20,000 / 5,000; lines 2,500 + 1,500 + 1,000 / 1,000 each; one executor per line');
}

/** WASM hash of a deployed contract instance, read from its ledger entry. */
async function wasmHashOf(cid) {
  const r = await server.getLedgerEntries(new S.Contract(cid).getFootprint());
  const d = r.entries[0]?.val;
  if (!d) return null;
  // SDK 17 returns a plain object; its JSON form carries the hex hash.
  return JSON.parse(JSON.stringify(d))?.contract_data?.val?.contract_instance?.executable?.wasm ?? null;
}

const same = (a, b) => JSON.stringify(a, (_, x) => (typeof x === 'bigint' ? x.toString() : x)) === JSON.stringify(b, (_, x) => (typeof x === 'bigint' ? x.toString() : x));

/** On-chain checks of a deployed beta (also run automatically right after submission). */
async function verifyDeployed(state, source, hashes) {
  const v = [];
  const n = state.nectar;
  const EXEC = 'blend_liquidation_executor';
  // Code: every instance runs exactly the frozen / pinned WASM (catches a swap during the deploy window).
  const code = [['timelock', n.timelock], ['operator_registry', n.operator_registry], ['nectar_pool', n.pool],
    ...Object.values(n.executors).map((cid) => [EXEC, cid]), [SHIM, n.aquarius_router_shim]];
  for (const [name, cid] of code) v.push([`${name} ${cid.slice(0, 6)} runs pinned WASM`, (await wasmHashOf(cid)) === hashes[name]]);
  // Pool: exact config (admin = Timelock), no adapter, collaterals and caps.
  const pc = await rawCall(source, n.pool, 'config');
  const wantPool = { usdc: state.assets.usdc, admin: n.timelock, guardian: state.accounts.guardian_multisig, ...BETA };
  v.push(['pool.config() == beta config, admin Timelock', Object.entries(wantPool).every(([k, x]) => String(pc[k]) === String(x))]);
  v.push(['pool.adapter() == None', (await rawCall(source, n.pool, 'adapter')) == null]);
  const sup = await sim(source, new S.Contract(n.pool).call('supply_to_adapter', S.nativeToScVal(1n * U, { type: 'i128' })));
  v.push(['supply_to_adapter refused with NotConfigured (#15)', S.rpc.Api.isSimulationError(sup.s) && /Error\(Contract, #15\)/.test(sup.s.error)]);
  v.push(['pool.registry() == registry', (await rawCall(source, n.pool, 'registry')) === n.operator_registry]);
  for (const [c, cap] of [['xlm', VENUE_CAPS.xlm], ['eurc', VENUE_CAPS.eurc]]) {
    const cc = await rawCall(source, n.pool, 'collateral_config', addrV(state.assets[c])).catch(() => null);
    v.push([`pool collateral ${c.toUpperCase()} configured`, cc != null]);
    const ex = await rawCall(source, n.pool, 'collateral_exposure', addrV(state.assets[c])).catch(() => null);
    v.push([`pool ${c.toUpperCase()} cap == ${cap / U}`, Array.isArray(ex) ? BigInt(ex[1]) === cap : JSON.stringify(ex ?? '').includes(String(cap))]);
  }
  // Registry and Timelock.
  const rc = await rawCall(source, n.operator_registry, 'config');
  v.push(['registry config (admin Timelock, guardian, usdc, bond, unbonding)', rc.admin === n.timelock && rc.guardian === state.accounts.guardian_multisig
    && rc.usdc === state.assets.usdc && BigInt(rc.min_bond) === REGISTRY.min_bond && BigInt(rc.unbonding_secs) === REGISTRY.unbonding_secs]);
  v.push(['registry.pool() == pool', (await rawCall(source, n.operator_registry, 'pool')) === n.pool]);
  const tc = await rawCall(source, n.timelock, 'config');
  v.push(['Timelock admin == admin multisig, delays 48h / 7d', tc.admin === state.accounts.admin_multisig
    && BigInt(tc.standard_delay) === TIMELOCK.standard_delay && BigInt(tc.upgrade_delay) === TIMELOCK.upgrade_delay]);
  v.push(['Timelock delay_for(set_config) == 7d', BigInt(await rawCall(source, n.timelock, 'delay_for', S.xdr.ScVal.scvSymbol('set_config'))) === TIMELOCK.upgrade_delay]);
  // Executors: one market, one route each, admin Timelock.
  for (const e of EXECUTORS) {
    const cid = n.executors[e.key];
    const ec = await rawCall(source, cid, 'config');
    v.push([`${e.label}: admin Timelock, pool, usdc, reflector, blend_pools == [${e.market}]`, ec.admin === n.timelock && ec.pool === n.pool
      && ec.usdc === state.assets.usdc && ec.reflector === EXTERNAL.reflector_external && same(ec.blend_pools, [marketAddr(e.market)])]);
    const r = await rawCall(source, cid, 'route', addrV(state.assets[e.collateral])).catch(() => null);
    v.push([`${e.label}: route(${e.collateral.toUpperCase()}).router == shim`, r?.router === n.aquarius_router_shim]);
    const other = e.collateral === 'xlm' ? 'eurc' : 'xlm';
    const r2 = await rawCall(source, cid, 'route', addrV(state.assets[other])).catch(() => null);
    v.push([`${e.label}: no ${other.toUpperCase()} route`, r2 == null]);
  }
  // Shim.
  const shim = n.aquarius_router_shim;
  v.push(['shim admin == Timelock', (await rawCall(source, shim, 'admin')) === n.timelock]);
  v.push(['shim venue XLM→USDC == Aquarius pool', (await rawCall(source, shim, 'venue', addrV(state.assets.xlm), addrV(state.assets.usdc)))?.pool === EXTERNAL.aquarius_xlm_usdc_pool]);
  v.push(['shim venue EURC→USDC == Aquarius pool', (await rawCall(source, shim, 'venue', addrV(state.assets.eurc), addrV(state.assets.usdc)))?.pool === VENUES.aquarius_eurc_usdc_pool]);
  for (const [k, ok] of v) log(`${ok ? 'ok  ' : 'FAIL'} ${k}`);
  return Object.fromEntries(v);
}

/** Pending Timelock operations (executed ones are removed). Ids are scanned up to `max`. */
async function pendingOps(source, timelock, max = 64) {
  const out = [];
  for (let b = 1; b <= max; b += 8) {
    const ids = Array.from({ length: 8 }, (_, k) => BigInt(b + k));
    const got = await Promise.all(ids.map((id) => rawCall(source, timelock, 'operation', S.nativeToScVal(id, { type: 'u64' })).catch(() => null)));
    got.forEach((op, k) => op && out.push({ id: ids[k], ...op }));
  }
  return out;
}

/**
 * One line proposal as an unsigned Timelock `queue` transaction (admin multisig source). One at a
 * time: each queue writes the next operation id, so transactions simulated against the same state
 * cannot all land. Refuses if the line already exists or the same proposal is pending.
 */
async function emitLine(state, n) {
  const l = VENUE_LINES[n - 1];
  if (!l) throw new Error(`--emit-line takes 1..${VENUE_LINES.length}`);
  const e = lineExec(l);
  const src = state.accounts.admin_multisig;
  const executor = state.nectar.executors[e.key];
  const market = marketAddr(e.market), collateral = state.assets[e.collateral];
  for (let id = 1n; id <= 16n; id++) {
    const ln = await rawCall(src, state.nectar.pool, 'line', S.nativeToScVal(id, { type: 'u64' })).catch(() => null);
    if (ln && ln.params.executor === executor) throw new Error(`line ${id} already uses ${executor} (${l.label}); not proposing it twice`);
  }
  for (const op of await pendingOps(src, state.nectar.timelock)) {
    if (op.func === 'create_line' && JSON.stringify(op.args ?? op).includes(executor)) throw new Error(`Timelock op ${op.id} already proposes a line for ${executor}`);
  }
  const now = BigInt(Math.floor(Date.now() / 1000));
  const params = {
    market, collateral, executor, mode: 0,
    notional_cap: l.notional_cap, per_exec_cap: HOUSE_LINE.per_exec_cap, haircut_bps: HOUSE_LINE.haircut_bps,
    discount_floor_bps: HOUSE_LINE.discount_floor_bps, premium_bps_per_year: HOUSE_LINE.premium_bps_per_year, payer: undefined,
    // Outlives the 48h delay plus the 14-day execution window by far.
    expiry: now + HOUSE_LINE.expiry_days * DAY,
  };
  const lineArg = spec('nectar_pool').funcArgsToScVals('create_line', { params })[0];
  const op = new S.Contract(state.nectar.timelock).call('queue', ...spec('timelock').funcArgsToScVals('queue', {
    target: state.nectar.pool, func: 'create_line', args: [lineArg],
  }));
  // 72h validity: long enough to collect 3 signatures on separate devices, short enough that a
  // stale signed XDR can't be submitted much later.
  const { tx, s } = await sim(src, op, 72 * 3600);
  if (S.rpc.Api.isSimulationError(s)) throw new Error(`queue simulation failed: ${s.error.split('\n')[0]}`);
  const ready = S.rpc.assembleTransaction(tx, s).build();
  return { line: n, label: l.label, params, xdr: ready.toXDR(), min_resource_fee: s.minResourceFee, valid_until: String(now + 72n * 3600n) };
}

// ------------------------------------------------------------------ main

const hashes = verifyFreeze();
const cfg = loadConfig();
const stateFile = path.join(ROOT, 'deployments', DRY ? 'mainnet-beta.dryrun.json' : 'mainnet-beta.json');

if (VERIFY) {
  const state = JSON.parse(fs.readFileSync(path.join(ROOT, 'deployments', 'mainnet-beta.json'), 'utf8'));
  const r = await verifyDeployed(state, state.accounts.deployer, hashes);
  process.exit(Object.values(r).every(Boolean) ? 0 : 6);
}

if (EMIT_N) {
  const state = JSON.parse(fs.readFileSync(path.join(ROOT, 'deployments', 'mainnet-beta.json'), 'utf8'));
  const r = await emitLine(state, EMIT_N);
  console.log(JSON.stringify(r, (_, x) => (typeof x === 'bigint' ? x.toString() : x), 2));
  console.log(`\nSign with 3 of the 5 admin signers and submit within 72h. Emit the next line only after this one is on chain. After the 48h eta anyone calls timelock.execute(id).`);
  process.exit(0);
}

const net = await server.getNetwork();
if (net.passphrase !== PASSPHRASE) { console.error(`refusing: RPC is not mainnet (${net.passphrase})`); process.exit(2); }
log(`mainnet RPC ${RPC_URL} (protocol ${net.protocolVersion}); mode: ${DRY ? 'DRY RUN (simulate only, nothing signed)' : 'SUBMIT'}`);

// A dry run without a config simulates from a stand-in source: the Circle USDC issuer account,
// which exists on mainnet. Contract ids derived from it are illustrative only.
const deployer = cfg?.deployer ?? CIRCLE_USDC_ISSUER;
const report = { mode: DRY ? 'dry-run' : 'submit', at: new Date().toISOString(), rpc: RPC_URL, deployer, stand_in_deployer: !cfg, problems: [], steps: [] };

const { fail, out: ext } = await verifyExternal(deployer);
report.external = { addresses: EXTERNAL, usdc_sac: ext.usdc, xlm_sac: ext.xlm, checks: ext };
for (const f of fail) report.problems.push(f);
log(`external checks: ${fail.length ? `${fail.length} problem(s)` : 'all verified'}`);
for (const f of fail) log(`  ✗ ${f}`);
// EURC, the Aquarius EURC pool and BLNT Fixed are wired at deploy time: their checks block --submit.
const ven = await verifyVenues(deployer, ext);
ext.eurc = ven.out.eurc;
report.venues = ven.out;
for (const f of ven.fail) { report.problems.push(f); fail.push(f); log(`  ✗ ${f}`); }
log(`venue checks: ${ven.fail.length ? `${ven.fail.length} problem(s)` : 'all verified'}`);

if (cfg) {
  report.accounts = { deployer: cfg.deployer, admin_multisig: cfg.admin_multisig, guardian_multisig: cfg.guardian_multisig };
  const am = await verifyMultisig('admin multisig', cfg.admin_multisig, 3, 5);
  const gm = await verifyMultisig('guardian multisig', cfg.guardian_multisig, 2, 3);
  for (const p of [...(am.bad ?? am), ...(gm.bad ?? gm)]) report.problems.push(p);
  const ak = am.keys ?? [], gk = gm.keys ?? [];
  if (ak.some((k) => gk.includes(k)) || [...ak, ...gk].includes(cfg.deployer)) report.problems.push('admin, guardian and deployer signer sets must be disjoint');
  const d = await horizonAccount(cfg.deployer);
  if (!d) report.problems.push('deployer account does not exist on mainnet');
  else report.deployer_xlm = d.balances.find((b) => b.asset_type === 'native')?.balance;
} else {
  report.problems.push('NECTAR_MAINNET_CONFIG not set: deployer / admin multisig / guardian multisig unknown (dry run uses a stand-in source)');
}

if (fail.length && !DRY) { console.error('refusing: external addresses did not verify'); process.exit(4); }

const plan = buildPlan(deployer, cfg ?? { admin_multisig: deployer, guardian_multisig: deployer }, ext.usdc ? ext : {
  usdc: new S.Asset('USDC', CIRCLE_USDC_ISSUER).contractId(PASSPHRASE), xlm: S.Asset.native().contractId(PASSPHRASE),
  eurc: new S.Asset('EURC', CIRCLE_EURC_ISSUER).contractId(PASSPHRASE),
}, hashes);
assertBetaPlan(plan);
report.beta_invariants = { adapter: 'none (not deployed, set_adapter never called)', adapter_buffer_bps: 10_000, senior_cap: '20000 USDC', junior_cap: '5000 USDC',
  lines: '2500 + 1500 + 1000, 1000 per execution, via Timelock one at a time (ADR 0005, 0007)', executors: 'one per line' };
report.contracts = plan.contracts;
report.pool_config = Object.fromEntries(Object.entries(plan.pool_config).map(([k, v]) => [k, String(v)]));

if (!DRY && report.problems.length) {
  console.error('refusing to submit:\n  ' + report.problems.join('\n  '));
  process.exit(4);
}
const kp = DRY ? null : loadDeployerKey(cfg.deployer);

let totalFee = 0n;
for (const st of plan.steps) {
  const rec = { label: st.label, kind: st.kind };
  report.steps.push(rec);
  let op;
  try {
    op = st.op(); // also validates every argument against the contract spec
  } catch (e) {
    rec.status = 'encode-error'; rec.error = e.message; report.problems.push(`${st.label}: ${e.message}`); continue;
  }
  if (st.kind === 'upload') {
    const key = S.xdr.LedgerKey.contractCode(new S.xdr.LedgerKeyContractCode({ hash: Buffer.from(hashes[st.name], 'hex') }));
    if ((await server.getLedgerEntries(key)).entries.length) { rec.status = 'already on mainnet'; continue; }
  }
  if (st.kind === 'deploy' && (await contractExists(st.id))) { rec.status = 'already deployed'; continue; }
  // Resume: every wiring step precedes every handover, so a contract whose admin is already the
  // Timelock had all its steps applied. Re-running them would fail (deployer is no longer admin).
  if (st.kind === 'call' && (await contractExists(st.id))) {
    const adm = st.name === SHIM ? await rawCall(deployer, st.id, 'admin').catch(() => null)
      : (await rawCall(deployer, st.id, 'config').catch(() => null))?.admin;
    if (adm === plan.contracts.timelock) { rec.status = 'already applied (handed over)'; continue; }
  }
  const { tx, s } = await sim(deployer, op);
  if (S.rpc.Api.isSimulationError(s)) {
    rec.status = 'not simulatable yet';
    rec.error = s.error.split('\n')[0].slice(0, 200);
    // Expected in a dry run: deploys need their WASM on chain, wiring needs the contracts.
    if (!DRY) { console.error(`refusing: ${st.label} failed simulation: ${rec.error}`); break; }
    continue;
  }
  rec.status = 'simulated';
  rec.min_resource_fee = s.minResourceFee;
  totalFee += BigInt(s.minResourceFee);
  if (DRY) continue;
  const ready = S.rpc.assembleTransaction(tx, s).build();
  ready.sign(kp);
  const sent = await server.sendTransaction(ready);
  if (sent.status === 'ERROR') { rec.status = 'send-error'; console.error(`${st.label}: send error`); break; }
  for (let i = 0; i < 60; i++) {
    const r = await server.getTransaction(sent.hash);
    if (r.status === 'SUCCESS') { rec.status = 'confirmed'; rec.tx = sent.hash; break; }
    if (r.status === 'FAILED') { rec.status = 'failed'; rec.tx = sent.hash; break; }
    await new Promise((res) => setTimeout(res, 2000));
  }
  log(`${rec.status} ${st.label} ${rec.tx ?? ''}`);
  if (rec.status !== 'confirmed') break;
}
report.simulated_resource_fee_stroops = totalFee.toString();

if (!DRY) {
  report.nectar = { pool: plan.contracts.pool, operator_registry: plan.contracts.operator_registry, timelock: plan.contracts.timelock,
    executors: plan.contracts.executors, aquarius_router_shim: plan.contracts.aquarius_router_shim };
  report.assets = { usdc: ext.usdc, xlm: ext.xlm, eurc: ext.eurc };
  if (report.steps.every((r) => ['confirmed', 'already on mainnet', 'already deployed', 'already applied (handed over)'].includes(r.status))) {
    report.verification = await verifyDeployed(report, cfg.deployer, hashes);
  }
}

fs.mkdirSync(path.dirname(stateFile), { recursive: true });
fs.writeFileSync(stateFile, JSON.stringify(report, (_, x) => (typeof x === 'bigint' ? x.toString() : x), 2) + '\n');
log(`wrote ${path.relative(ROOT, stateFile)}`);
const counts = report.steps.reduce((m, r) => ((m[r.status] = (m[r.status] ?? 0) + 1), m), {});
log(`steps: ${Object.entries(counts).map(([k, n]) => `${n} ${k}`).join(', ')}`);
if (report.problems.length) { log('problems:'); for (const p of report.problems) log(`  - ${p}`); }
