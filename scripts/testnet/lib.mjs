// Shared helpers for the testnet scripts. Testnet only: the network passphrase is fixed.
//
// Keys: generated on first use and kept in ~/.nectar/testnet-keys.json (mode 0600, directory
// 0700). Secrets are never printed or written anywhere else. Every account is funded by
// friendbot.
//
// Auth model: every transaction's source account is the only signer it needs. Calls that
// require an address's auth are sent with that address as the source, so Soroban uses
// source-account credentials and no auth entries need separate signatures. Multisig accounts
// (admin 3-of-5, guardian 2-of-3) sign the envelope with enough signer keys to meet the
// account's thresholds.

import * as S from '@stellar/stellar-sdk';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

export const RPC_URL = process.env.NECTAR_RPC ?? 'https://soroban-testnet.stellar.org';
export const PASSPHRASE = S.Networks.TESTNET;
export const FRIENDBOT = 'https://friendbot.stellar.org';
export const server = new S.rpc.Server(RPC_URL);
export const ROOT = path.resolve(import.meta.dirname, '..', '..');
export const U = 10_000_000n; // 7 decimals

const KEY_DIR = path.join(os.homedir(), '.nectar');
const KEY_FILE = path.join(KEY_DIR, 'testnet-keys.json');

export function log(...a) {
  console.log(new Date().toISOString().slice(11, 19), ...a);
}

// ------------------------------------------------------------------ keys

/** Load (or create) named keypairs. Returns { name: Keypair }. */
export function keys(names) {
  fs.mkdirSync(KEY_DIR, { recursive: true, mode: 0o700 });
  let store = {};
  if (fs.existsSync(KEY_FILE)) {
    const st = fs.statSync(KEY_FILE);
    if ((st.mode & 0o077) !== 0) throw new Error(`${KEY_FILE} must be mode 0600`);
    store = JSON.parse(fs.readFileSync(KEY_FILE, 'utf8'));
  }
  let changed = false;
  for (const n of names) {
    if (!store[n]) {
      store[n] = S.Keypair.random().secret();
      changed = true;
    }
  }
  if (changed) {
    fs.writeFileSync(KEY_FILE, JSON.stringify(store, null, 2), { mode: 0o600 });
    fs.chmodSync(KEY_FILE, 0o600);
  }
  return Object.fromEntries(names.map((n) => [n, S.Keypair.fromSecret(store[n])]));
}

export async function exists(pub) {
  try {
    await server.getAccount(pub);
    return true;
  } catch {
    return false;
  }
}

export async function fund(pub) {
  if (await exists(pub)) return false;
  const r = await fetch(`${FRIENDBOT}/?addr=${encodeURIComponent(pub)}`);
  if (!r.ok && !(await exists(pub))) throw new Error(`friendbot failed for ${pub}: ${r.status}`);
  return true;
}

// ------------------------------------------------------------------ specs and wasm

const specCache = new Map();
export function wasmPath(name) {
  const blend = ['backstop', 'comet', 'emitter', 'pool_factory', 'pool'];
  return blend.includes(name)
    ? path.join(ROOT, 'harness/blend/wasm', `${name}.wasm`)
    : path.join(ROOT, 'target/wasm32v1-none/release', `${name}.wasm`);
}
export function spec(name) {
  if (!specCache.has(name)) specCache.set(name, S.contract.Spec.fromWasm(fs.readFileSync(wasmPath(name))));
  return specCache.get(name);
}
export function sha256(buf) {
  return crypto.createHash('sha256').update(buf).digest();
}

// ------------------------------------------------------------------ transactions

function xdrText(x) {
  try {
    return JSON.stringify(x, (_, v) => (typeof v === 'bigint' ? v.toString() : v)).slice(0, 300);
  } catch {
    return String(x);
  }
}

async function submit(tx, signers) {
  for (const k of signers) tx.sign(k);
  const sent = await server.sendTransaction(tx);
  if (sent.status === 'ERROR') {
    throw new Error(`send failed: ${xdrText(sent.errorResult)}`);
  }
  for (let i = 0; i < 60; i++) {
    const r = await server.getTransaction(sent.hash);
    if (r.status === 'SUCCESS') return { hash: sent.hash, result: r };
    if (r.status === 'FAILED') {
      throw new Error(`tx ${sent.hash} failed: ${xdrText(r.resultXdr)}`);
    }
    await new Promise((res) => setTimeout(res, 2000));
  }
  throw new Error(`tx ${sent.hash} not confirmed`);
}

/** Build, simulate, assemble, sign and send one operation. */
export async function sendOp(source, signers, op, { sim = true } = {}) {
  const acct = await server.getAccount(source);
  let tx = new S.TransactionBuilder(acct, { fee: '2000000', networkPassphrase: PASSPHRASE })
    .addOperation(op)
    .setTimeout(180)
    .build();
  if (sim) {
    const s = await server.simulateTransaction(tx);
    if (S.rpc.Api.isSimulationError(s)) throw new Error(s.error);
    for (const a of s.result?.auth ?? []) {
      // SDK 17 XDR objects serialise to readable JSON; source-account credentials show as "source_account".
      const cred = JSON.stringify(a.credentials, (_, v) => (typeof v === 'bigint' ? v.toString() : v));
      if (!cred.includes('source_account')) {
        throw new Error(`needs a separate auth signature (${cred.slice(0, 120)}); send it with that account as source`);
      }
    }
    tx = S.rpc.assembleTransaction(tx, s).build();
  }
  return submit(tx, signers);
}

/** Classic operations (account setup, trustlines). */
export async function sendClassic(source, signers, ops) {
  const acct = await server.getAccount(source);
  const b = new S.TransactionBuilder(acct, { fee: '10000', networkPassphrase: PASSPHRASE }).setTimeout(180);
  for (const op of ops) b.addOperation(op);
  return submit(b.build(), signers);
}

/** Invoke `fn` on `contract` (spec `specName`), signed by `signers`, with `source` as the tx source. */
/** Contract `Result<T, E>` returns decode to an Ok/Err wrapper; return T or throw. */
function unwrapResult(v) {
  return v && typeof v === 'object' && typeof v.unwrap === 'function' ? v.unwrap() : v;
}

export async function invoke(source, signers, contract, specName, fn, args = {}) {
  const sp = spec(specName);
  const op = new S.Contract(contract).call(fn, ...sp.funcArgsToScVals(fn, args));
  let r;
  try {
    r = await sendOp(source, signers, op);
  } catch (e) {
    throw new Error(`${specName}.${fn}: ${e.message}`);
  }
  const rv = r.result.returnValue;
  return { hash: r.hash, value: rv ? unwrapResult(sp.funcResToNative(fn, rv)) : undefined };
}

/** Read-only call via simulation. */
export async function view(source, contract, specName, fn, args = {}) {
  const sp = spec(specName);
  const acct = await server.getAccount(source);
  const tx = new S.TransactionBuilder(acct, { fee: '100', networkPassphrase: PASSPHRASE })
    .addOperation(new S.Contract(contract).call(fn, ...sp.funcArgsToScVals(fn, args)))
    .setTimeout(60)
    .build();
  const s = await server.simulateTransaction(tx);
  if (S.rpc.Api.isSimulationError(s)) throw new Error(`${specName}.${fn}: ${s.error}`);
  return unwrapResult(sp.funcResToNative(fn, s.result.retval));
}

/** Simulate only; returns { ok, error } (used for expected-failure checks). */
export async function trySim(source, contract, specName, fn, args = {}) {
  const sp = spec(specName);
  const acct = await server.getAccount(source);
  const tx = new S.TransactionBuilder(acct, { fee: '100', networkPassphrase: PASSPHRASE })
    .addOperation(new S.Contract(contract).call(fn, ...sp.funcArgsToScVals(fn, args)))
    .setTimeout(60)
    .build();
  const s = await server.simulateTransaction(tx);
  return S.rpc.Api.isSimulationError(s) ? { ok: false, error: s.error } : { ok: true };
}

// ------------------------------------------------------------------ deployment

/** Upload a WASM if the network doesn't have it yet. Returns its hash (hex). */
export async function upload(source, signer, name) {
  const wasm = fs.readFileSync(wasmPath(name));
  const hash = sha256(wasm);
  const key = S.xdr.LedgerKey.contractCode(new S.xdr.LedgerKeyContractCode({ hash }));
  const have = await server.getLedgerEntries(key);
  if (have.entries.length === 0) {
    await sendOp(source, [signer], S.Operation.uploadContractWasm({ wasm }));
    log(`uploaded ${name} ${hash.toString('hex').slice(0, 12)}…`);
  }
  return hash.toString('hex');
}

export function saltFor(label) {
  return sha256(Buffer.from(`nectar-v2-testnet/${label}`));
}

/** Contract address deployed by `deployer` with `salt` (deterministic). */
export function contractIdFor(deployer, salt) {
  const preimage = S.xdr.HashIdPreimage.envelopeTypeContractId(
    new S.xdr.HashIdPreimageContractId({
      networkId: sha256(Buffer.from(PASSPHRASE)),
      contractIdPreimage: S.xdr.ContractIdPreimage.contractIdPreimageFromAddress(
        new S.xdr.ContractIdPreimageFromAddress({
          address: new S.Address(deployer).toScAddress(),
          salt,
        }),
      ),
    }),
  );
  return S.StrKey.encodeContract(sha256(preimage.toXDR()));
}

export async function contractExists(id) {
  const key = new S.Contract(id).getFootprint();
  return (await server.getLedgerEntries(key)).entries.length > 0;
}

/** Deploy `name` with constructor `args` at the deterministic address for `label`. Idempotent. */
export async function deploy(deployer, label, name, args = {}) {
  const salt = saltFor(label);
  const id = contractIdFor(deployer.publicKey(), salt);
  if (await contractExists(id)) return id;
  const hash = await upload(deployer.publicKey(), deployer, name);
  const sp = spec(name);
  const hasCtor = sp.funcs().some((f) => f.name.toString() === '__constructor');
  const op = S.Operation.createCustomContract({
    address: new S.Address(deployer.publicKey()),
    wasmHash: Buffer.from(hash, 'hex'),
    salt,
    constructorArgs: hasCtor ? sp.funcArgsToScVals('__constructor', args) : [],
  });
  await sendOp(deployer.publicKey(), [deployer], op);
  log(`deployed ${label} (${name}) ${id}`);
  return id;
}

/** Stellar Asset Contract for a classic asset; deploys it if missing. */
export async function sac(source, signer, asset) {
  const id = asset.contractId(PASSPHRASE);
  if (!(await contractExists(id))) {
    await sendOp(source, [signer], S.Operation.createStellarAssetContract({ asset }));
    log(`deployed SAC ${asset.getCode()} ${id}`);
  }
  return id;
}

/** Fund `kp`, add a trustline to the test USDC, and mint it `amount` (base units) via the SAC. */
export async function usdcHolder(issuer, kp, usdcSac, amount) {
  await fund(kp.publicKey());
  const usdc = new S.Asset('USDC', issuer.publicKey());
  const info = await (await fetch(`https://horizon-testnet.stellar.org/accounts/${kp.publicKey()}`)).json();
  const has = (info.balances ?? []).some((b) => b.asset_code === 'USDC' && b.asset_issuer === issuer.publicKey());
  if (!has) await sendClassic(kp.publicKey(), [kp], [S.Operation.changeTrust({ asset: usdc })]);
  if (amount > 0n) {
    await sendOp(issuer.publicKey(), [issuer], new S.Contract(usdcSac).call('mint',
      S.nativeToScVal(kp.publicKey(), { type: 'address' }), S.nativeToScVal(amount, { type: 'i128' })));
  }
  return kp.publicKey();
}

export function explorer(hashOrId) {
  return hashOrId.startsWith('C')
    ? `https://stellar.expert/explorer/testnet/contract/${hashOrId}`
    : `https://stellar.expert/explorer/testnet/tx/${hashOrId}`;
}

export function readJson(p, dflt = {}) {
  return fs.existsSync(p) ? JSON.parse(fs.readFileSync(p, 'utf8')) : dflt;
}
export function writeJson(p, v) {
  fs.mkdirSync(path.dirname(p), { recursive: true });
  fs.writeFileSync(p, JSON.stringify(v, (_, x) => (typeof x === 'bigint' ? x.toString() : x), 2) + '\n');
}

export { S };
