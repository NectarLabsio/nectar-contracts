//! Commitment book and execution (spec §4.6, §4.7).
//!
//! A line is capacity the pool commits to absorbing liquidations of one collateral through
//! one allow-listed executor. Execution is atomic: the pool funds the executor, the executor
//! runs (fill, repay, withdraw and swap in one transaction), and the pool then checks its own
//! cash. Principal must be back, plus any profit. The executor is untrusted (principle 1).

use soroban_sdk::{contractclient, contracttype, token, Address, Bytes, Env};

use crate::errors::Error;
use crate::income::{self, IncomeKind};
use crate::math::{mul_div, Rounding};
use crate::storage::{self, Key, Tranche};
use crate::{adapter, events, oracle};

pub const YEAR_SECS: u64 = 365 * 86_400;
pub const MAX_PREMIUM_BPS_PER_YEAR: u32 = 5_000;

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Mode {
    /// Principal and profit return in the same transaction.
    Atomic = 0,
    /// Illiquid lot goes to RedemptionEscrow. Phase 2; rejected until audited.
    Hold = 1,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineParams {
    /// Lending market whose liquidations this line serves (e.g. a Blend pool).
    pub market: Address,
    pub collateral: Address,
    /// Allow-listed executor module.
    pub executor: Address,
    pub mode: Mode,
    pub notional_cap: i128,
    pub per_exec_cap: i128,
    /// Haircut on collateral marks (Hold mode, escrow). Max 100%.
    pub haircut_bps: u32,
    /// Minimum discount the executor must capture vs the oracle (executor-enforced). Max 100%.
    pub discount_floor_bps: u32,
    /// 0 for the house line.
    pub premium_bps_per_year: u32,
    /// Who prefunds premiums and receives refunds. None for the house line.
    pub payer: Option<Address>,
    pub expiry: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Line {
    pub id: u64,
    pub params: LineParams,
    pub active: bool,
    /// In-flight or escrowed notional. Always 0 between transactions in Atomic mode.
    pub used: i128,
    pub total_drawn: i128,
    pub total_profit: i128,
    pub executions: u64,
    pub prepaid_premium: i128,
    pub last_accrual: u64,
    /// When the prepaid premium ran out (0 = funded). The line stops after the grace period.
    pub exhausted_at: u64,
}

#[allow(dead_code)]
#[contractclient(name = "ExecutorClient")]
pub trait Executor {
    /// Called after the pool has transferred `amount` USDC to the executor. The executor must
    /// return principal plus proceeds to `pool` before it returns.
    fn run(env: Env, pool: Address, line_id: u64, amount: i128, params: Bytes);
}

#[allow(dead_code)]
#[contractclient(name = "RegistryClient")]
pub trait Registry {
    fn is_active(env: Env, operator: Address) -> bool;
    fn record_execution(
        env: Env,
        operator: Address,
        success: bool,
        profit: i128,
        latency_ledgers: u32,
    );
}

fn validate(p: &LineParams, now: u64) -> Result<(), Error> {
    if p.mode != Mode::Atomic {
        return Err(Error::ModeNotSupported);
    }
    if p.notional_cap <= 0
        || p.per_exec_cap <= 0
        || p.per_exec_cap > p.notional_cap
        || p.haircut_bps > storage::MAX_BPS
        || p.discount_floor_bps > storage::MAX_BPS
        || p.premium_bps_per_year > MAX_PREMIUM_BPS_PER_YEAR
        || p.expiry <= now
        || (p.premium_bps_per_year > 0 && p.payer.is_none())
    {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

pub fn load(env: &Env, id: u64) -> Result<Line, Error> {
    let k = Key::Line(id);
    let l: Line = env
        .storage()
        .persistent()
        .get(&k)
        .ok_or(Error::LineNotFound)?;
    env.storage()
        .persistent()
        .extend_ttl(&k, storage::POSITION_THRESHOLD, storage::POSITION_BUMP);
    Ok(l)
}

pub fn save(env: &Env, l: &Line) {
    let k = Key::Line(l.id);
    env.storage().persistent().set(&k, l);
    env.storage()
        .persistent()
        .extend_ttl(&k, storage::POSITION_THRESHOLD, storage::POSITION_BUMP);
}

fn get_i128(env: &Env, k: &Key) -> i128 {
    env.storage().instance().get(k).unwrap_or(0)
}

fn set_i128(env: &Env, k: &Key, v: i128) {
    env.storage().instance().set(k, &v);
}

pub fn collateral_cap(env: &Env, c: &Address) -> i128 {
    env.storage()
        .persistent()
        .get(&Key::CollateralCap(c.clone()))
        .unwrap_or(0)
}

pub fn collateral_committed(env: &Env, c: &Address) -> i128 {
    env.storage()
        .persistent()
        .get(&Key::CollateralCommitted(c.clone()))
        .unwrap_or(0)
}

fn set_collateral_committed(env: &Env, c: &Address, v: i128) {
    let k = Key::CollateralCommitted(c.clone());
    env.storage().persistent().set(&k, &v);
    env.storage()
        .persistent()
        .extend_ttl(&k, storage::POSITION_THRESHOLD, storage::POSITION_BUMP);
}

pub fn prepaid_total(env: &Env) -> i128 {
    get_i128(env, &Key::PrepaidTotal)
}

/// Capacity rules (spec §4.6): applied when committing `delta` more notional to `collateral`.
fn check_capacity(env: &Env, collateral: &Address, delta: i128) -> Result<(), Error> {
    let cfg = storage::config(env);
    let new_total = storage::committed_total(env)
        .checked_add(delta)
        .ok_or(Error::MathOverflow)?;
    let s = storage::tranche(env, Tranche::Senior).assets;
    let j = storage::tranche(env, Tranche::Junior).assets;
    let pool_assets = s.checked_add(j).ok_or(Error::MathOverflow)?;
    if new_total
        > mul_div(
            pool_assets,
            cfg.capacity_bps as i128,
            10_000,
            Rounding::Floor,
        )?
    {
        return Err(Error::CapacityExceeded);
    }
    if j < crate::math::bps_ceil(new_total, cfg.min_coverage_bps)? {
        return Err(Error::CapacityExceeded);
    }
    let per = collateral_committed(env, collateral)
        .checked_add(delta)
        .ok_or(Error::MathOverflow)?;
    if per > collateral_cap(env, collateral) {
        return Err(Error::CapacityExceeded);
    }
    Ok(())
}

fn commit(env: &Env, collateral: &Address, delta: i128) {
    set_i128(
        env,
        &Key::CommittedTotal,
        storage::committed_total(env) + delta,
    );
    set_collateral_committed(
        env,
        collateral,
        collateral_committed(env, collateral) + delta,
    );
}

/// Stream premium into income up to now (capped at expiry). Returns the amount earned.
pub fn accrue(env: &Env, l: &mut Line) -> Result<i128, Error> {
    let now = env.ledger().timestamp().min(l.params.expiry);
    if now <= l.last_accrual {
        return Ok(0);
    }
    if l.params.premium_bps_per_year == 0 || !l.active {
        l.last_accrual = now;
        return Ok(0);
    }
    let elapsed = (now - l.last_accrual) as i128;
    let owed = mul_div(
        l.params
            .notional_cap
            .checked_mul(l.params.premium_bps_per_year as i128)
            .ok_or(Error::MathOverflow)?,
        elapsed,
        10_000 * YEAR_SECS as i128,
        Rounding::Floor,
    )?;
    let paid = owed.min(l.prepaid_premium);
    l.last_accrual = now;
    if paid > 0 {
        l.prepaid_premium -= paid;
        set_i128(env, &Key::PrepaidTotal, prepaid_total(env) - paid);
        income::apply_income(env, IncomeKind::Premium, paid)?;
    }
    // Out of prepaid premium (shortfall, or balance exactly used up): start the grace clock.
    if l.prepaid_premium == 0 && l.exhausted_at == 0 {
        l.exhausted_at = now;
    }
    Ok(paid)
}

/// A premium line executes while it holds prepaid premium, or within the grace period after
/// running out. A line that was never funded can't execute (`exhausted_at` stays 0).
fn premium_ok(env: &Env, l: &Line) -> bool {
    l.params.premium_bps_per_year == 0
        || l.prepaid_premium > 0
        || (l.exhausted_at != 0
            && env.ledger().timestamp()
                <= l.exhausted_at
                    .saturating_add(storage::config(env).premium_grace_secs))
}

pub fn create(env: &Env, p: LineParams) -> Result<u64, Error> {
    let now = env.ledger().timestamp();
    validate(&p, now)?;
    check_capacity(env, &p.collateral, p.notional_cap)?;
    let id: u64 = env.storage().instance().get(&Key::NextLineId).unwrap_or(1);
    env.storage().instance().set(&Key::NextLineId, &(id + 1));
    commit(env, &p.collateral, p.notional_cap);
    let l = Line {
        id,
        params: p,
        active: true,
        used: 0,
        total_drawn: 0,
        total_profit: 0,
        executions: 0,
        prepaid_premium: 0,
        last_accrual: now,
        exhausted_at: 0,
    };
    save(env, &l);
    events::LineSet {
        id,
        notional_cap: l.params.notional_cap,
        active: true,
    }
    .publish(env);
    Ok(id)
}

/// Change caps, expiry or the active flag. Increases re-check capacity.
pub fn update(
    env: &Env,
    id: u64,
    notional_cap: i128,
    per_exec_cap: i128,
    expiry: u64,
    active: bool,
) -> Result<(), Error> {
    let mut l = load(env, id)?;
    accrue(env, &mut l)?;
    let old = if l.active { l.params.notional_cap } else { 0 };
    let new = if active { notional_cap } else { 0 };
    let mut p = l.params.clone();
    p.notional_cap = notional_cap;
    p.per_exec_cap = per_exec_cap;
    p.expiry = expiry;
    validate(&p, env.ledger().timestamp())?;
    if new > old {
        check_capacity(env, &p.collateral, new - old)?;
    }
    commit(env, &p.collateral, new - old);
    l.params = p;
    l.active = active;
    save(env, &l);
    events::LineSet {
        id,
        notional_cap,
        active,
    }
    .publish(env);
    Ok(())
}

/// Prefund premium. Anyone may pay; refunds go to `params.payer`.
pub fn fund(env: &Env, from: &Address, id: u64, amount: i128) -> Result<i128, Error> {
    if amount <= 0 {
        return Err(Error::InvalidAmount);
    }
    let mut l = load(env, id)?;
    if l.params.premium_bps_per_year == 0 {
        return Err(Error::InvalidConfig);
    }
    accrue(env, &mut l)?;
    token::TokenClient::new(env, &storage::config(env).usdc).transfer(
        from,
        env.current_contract_address(),
        &amount,
    );
    l.prepaid_premium = l
        .prepaid_premium
        .checked_add(amount)
        .ok_or(Error::MathOverflow)?;
    l.exhausted_at = 0;
    set_i128(env, &Key::PrepaidTotal, prepaid_total(env) + amount);
    save(env, &l);
    Ok(l.prepaid_premium)
}

/// Close a line: release its capacity and refund unearned premium to the payer.
pub fn close(env: &Env, id: u64) -> Result<i128, Error> {
    let mut l = load(env, id)?;
    accrue(env, &mut l)?;
    if l.active {
        commit(env, &l.params.collateral, -l.params.notional_cap);
    }
    l.active = false;
    let refund = l.prepaid_premium;
    if refund > 0 {
        l.prepaid_premium = 0;
        set_i128(env, &Key::PrepaidTotal, prepaid_total(env) - refund);
        if let Some(payer) = &l.params.payer {
            token::TokenClient::new(env, &storage::config(env).usdc).transfer(
                &env.current_contract_address(),
                payer,
                &refund,
            );
        }
    }
    save(env, &l);
    events::LineSet {
        id,
        notional_cap: l.params.notional_cap,
        active: false,
    }
    .publish(env);
    Ok(refund)
}

pub fn registry(env: &Env) -> Result<Address, Error> {
    env.storage()
        .instance()
        .get(&Key::Registry)
        .ok_or(Error::NotConfigured)
}

/// spec §4.7. Returns the realized profit.
pub fn execute(
    env: &Env,
    id: u64,
    operator: &Address,
    amount: i128,
    params: &Bytes,
) -> Result<i128, Error> {
    // 1. Checks.
    if storage::paused(env) {
        return Err(Error::Paused);
    }
    if env.storage().instance().has(&Key::Lock) {
        return Err(Error::Reentrant);
    }
    if amount <= 0 {
        return Err(Error::InvalidAmount);
    }
    let mut l = load(env, id)?;
    accrue(env, &mut l)?;
    let now = env.ledger().timestamp();
    if !l.active || now >= l.params.expiry {
        return Err(Error::LineInactive);
    }
    if !premium_ok(env, &l) {
        return Err(Error::PremiumExhausted);
    }
    if amount > l.params.per_exec_cap
        || l.used.checked_add(amount).ok_or(Error::MathOverflow)? > l.params.notional_cap
    {
        return Err(Error::LineCapExceeded);
    }
    // Breaker tripped, stale or deviated price → no executions for this collateral.
    oracle::checked_price(env, &l.params.collateral)?;
    let reg = RegistryClient::new(env, &registry(env)?);
    if !reg.is_active(operator) {
        return Err(Error::OperatorInactive);
    }

    // 2. Cash for the draw (pull from the adapter if needed), then snapshot.
    adapter::ensure_cash(env, amount)?;
    let usdc = token::TokenClient::new(env, &storage::config(env).usdc);
    let me = env.current_contract_address();
    let cash_before = usdc.balance(&me);

    // 3. Fund the executor and run it.
    env.storage().instance().set(&Key::Lock, &true);
    l.used += amount;
    save(env, &l);
    usdc.transfer(&me, &l.params.executor, &amount);
    ExecutorClient::new(env, &l.params.executor).run(&me, &id, &amount, params);
    env.storage().instance().remove(&Key::Lock);

    // 4. Atomic settlement: principal back, profit on top. Verified by balance delta only.
    let cash_after = usdc.balance(&me);
    if cash_after < cash_before {
        return Err(Error::NotProfitable);
    }
    let profit = cash_after - cash_before;
    l.used -= amount;

    // 5. Waterfall, keeper share, telemetry.
    let mut keeper = 0;
    if profit > 0 {
        let sp = income::apply_income(env, IncomeKind::Discount, profit)?;
        keeper = sp.keeper;
        if keeper > 0 {
            usdc.transfer(&me, operator, &keeper);
        }
    }
    l.total_drawn = l.total_drawn.saturating_add(amount);
    l.total_profit = l.total_profit.saturating_add(profit);
    l.executions += 1;
    save(env, &l);
    reg.record_execution(operator, &true, &profit, &0);
    events::Executed {
        line: id,
        operator: operator.clone(),
        amount,
        profit,
        keeper,
    }
    .publish(env);
    Ok(profit)
}
