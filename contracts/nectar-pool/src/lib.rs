#![no_std]
//! NectarPool: Nectar Protocol v2 core vault (spec §4).
//!
//! Implemented: tranche ledgers and deposits/withdrawals (§4.1, §4.5); the income
//! waterfall, loss allocation, Launch Boost and protocol fees (§4.3, §4.4).
//! Commitment lines, execution and the circuit breaker come in later issues.
//!
//! Interface notes:
//! - Senior uses SEP-56 names (`deposit`, `mint`, `withdraw`, `redeem`, `total_assets`,
//!   `convert_to_*`, `preview_*`, `max_withdraw`). Junior uses `junior_*`.
//! - Shares are non-transferable, so the receiver is always the caller. This also stops
//!   third parties from resetting someone else's cooldown with dust deposits.
//! - Assets are tracked in internal ledgers, never read from the token balance, so
//!   direct USDC donations can't move the share price.

mod adapter;
mod errors;
mod events;
mod income;
mod lines;
mod math;
mod oracle;
mod storage;

#[cfg(test)]
mod props;
#[cfg(test)]
mod test;

pub use adapter::{YieldAdapter, YieldAdapterClient};
pub use errors::Error;
pub use income::{IncomeKind, LossSplit, Split};
pub use lines::{Executor, ExecutorClient, Line, LineParams, Mode, Registry, RegistryClient};
pub use oracle::{
    CollateralConfig, DexFeed, OracleAsset, Oracles, PriceData, Reflector, ReflectorClient,
};
pub use storage::{Config, Position, Tranche, TrancheState};

use soroban_sdk::{
    contract, contractimpl, symbol_short, token, Address, Bytes, BytesN, ContractExecutable, Env,
};

use math::{assets_for_mint, assets_for_redeem, bps_ceil, shares_for_deposit, shares_for_withdraw};
use storage::DAY_SECS;

#[contract]
pub struct NectarPool;

/// What the caller specified: an exact asset amount or an exact share amount.
#[derive(Copy, Clone)]
enum Amount {
    Assets(i128),
    Shares(i128),
}

fn token_client(env: &Env) -> token::TokenClient<'_> {
    token::TokenClient::new(env, &storage::config(env).usdc)
}

fn cash(env: &Env) -> i128 {
    token_client(env).balance(&env.current_contract_address())
}

fn enter(env: &Env, t: Tranche, from: &Address, amt: Amount) -> Result<(i128, i128), Error> {
    if storage::paused(env) {
        return Err(Error::Paused);
    }
    let cfg = storage::config(env);
    let mut ts = storage::tranche(env, t);
    let (assets, shares) = match amt {
        Amount::Assets(a) => {
            if a <= 0 {
                return Err(Error::InvalidAmount);
            }
            (a, shares_for_deposit(a, ts.assets, ts.shares)?)
        }
        Amount::Shares(s) => {
            if s <= 0 {
                return Err(Error::InvalidAmount);
            }
            (assets_for_mint(s, ts.assets, ts.shares)?, s)
        }
    };
    if shares <= 0 || assets <= 0 {
        return Err(Error::ZeroShares);
    }

    let new_assets = ts.assets.checked_add(assets).ok_or(Error::MathOverflow)?;
    let now = env.ledger().timestamp();
    let mut pos = storage::position(env, t, from);

    match t {
        Tranche::Senior => {
            if new_assets > cfg.senior_cap {
                return Err(Error::TrancheCapExceeded);
            }
            // Senior is only sold while junior first-loss capital stands in front of it.
            let junior = storage::tranche(env, Tranche::Junior);
            if junior.assets < bps_ceil(new_assets, cfg.min_junior_ratio_bps)? {
                return Err(Error::InsufficientJuniorCover);
            }
            if now >= pos.window_start.saturating_add(DAY_SECS) {
                pos.window_start = now;
                pos.window_amount = 0;
            }
            let used = pos
                .window_amount
                .checked_add(assets)
                .ok_or(Error::MathOverflow)?;
            if used > cfg.senior_daily_limit {
                return Err(Error::DailyLimitExceeded);
            }
            pos.window_amount = used;
        }
        Tranche::Junior => {
            if new_assets > cfg.junior_cap {
                return Err(Error::TrancheCapExceeded);
            }
        }
    }

    // Pull funds first; the SAC transfer can't re-enter this contract.
    token_client(env).transfer(from, env.current_contract_address(), &assets);

    ts.assets = new_assets;
    ts.shares = ts.shares.checked_add(shares).ok_or(Error::MathOverflow)?;
    pos.shares = pos.shares.checked_add(shares).ok_or(Error::MathOverflow)?;
    pos.last_deposit = now;
    storage::set_tranche(env, t, &ts);
    storage::set_position(env, t, from, &pos);

    events::Deposit {
        tranche: t as u32,
        owner: from.clone(),
        assets,
        shares,
    }
    .publish(env);
    Ok((assets, shares))
}

fn exit(env: &Env, t: Tranche, owner: &Address, amt: Amount) -> Result<(i128, i128), Error> {
    let cfg = storage::config(env);
    let mut ts = storage::tranche(env, t);
    let (assets, shares) = match amt {
        Amount::Assets(a) => {
            if a <= 0 {
                return Err(Error::InvalidAmount);
            }
            (a, shares_for_withdraw(a, ts.assets, ts.shares)?)
        }
        Amount::Shares(s) => {
            if s <= 0 {
                return Err(Error::InvalidAmount);
            }
            (assets_for_redeem(s, ts.assets, ts.shares)?, s)
        }
    };
    if shares <= 0 || assets <= 0 {
        return Err(Error::ZeroShares);
    }

    let mut pos = storage::position(env, t, owner);
    if shares > pos.shares {
        return Err(Error::InsufficientShares);
    }
    let now = env.ledger().timestamp();
    if now < pos.last_deposit.saturating_add(cfg.cooldown_secs) {
        return Err(Error::CooldownActive);
    }
    // Withdrawals are deliberately NOT gated on `paused` (spec §2.6, §4.5).
    // Cash first, then the adapter's liquid funds (verified by balance delta).
    adapter::ensure_cash(env, assets)?;

    ts.assets = ts.assets.checked_sub(assets).ok_or(Error::MathOverflow)?;
    ts.shares = ts.shares.checked_sub(shares).ok_or(Error::MathOverflow)?;
    if ts.assets < 0 || ts.shares < 0 {
        return Err(Error::MathOverflow);
    }

    if t == Tranche::Junior {
        let senior = storage::tranche(env, Tranche::Senior);
        let need_cov = bps_ceil(storage::committed_total(env), cfg.min_coverage_bps)?;
        // Rounding dust left in the senior ledger after every senior has exited has no owner
        // and needs no junior cover; requiring it would stop the last junior from leaving.
        let need_ratio = if senior.shares == 0 {
            0
        } else {
            bps_ceil(senior.assets, cfg.min_junior_ratio_bps)?
        };
        if ts.assets < need_cov || ts.assets < need_ratio {
            return Err(Error::JuniorCoverageBreached);
        }
    }

    pos.shares -= shares;
    storage::set_tranche(env, t, &ts);
    storage::set_position(env, t, owner, &pos);

    token_client(env).transfer(&env.current_contract_address(), owner, &assets);

    events::Withdraw {
        tranche: t as u32,
        owner: owner.clone(),
        assets,
        shares,
    }
    .publish(env);
    Ok((assets, shares))
}

/// Which user-facing conversion a view mirrors.
#[derive(Copy, Clone)]
enum Conv {
    Deposit,
    Mint,
    Withdraw,
    Redeem,
}

fn convert(env: &Env, t: Tranche, v: i128, c: Conv) -> Result<i128, Error> {
    if v < 0 {
        return Err(Error::InvalidAmount);
    }
    let ts = storage::tranche(env, t);
    match c {
        Conv::Deposit => shares_for_deposit(v, ts.assets, ts.shares),
        Conv::Mint => assets_for_mint(v, ts.assets, ts.shares),
        Conv::Withdraw => shares_for_withdraw(v, ts.assets, ts.shares),
        Conv::Redeem => assets_for_redeem(v, ts.assets, ts.shares),
    }
}

fn max_withdraw_of(env: &Env, t: Tranche, owner: &Address) -> Result<i128, Error> {
    let cfg = storage::config(env);
    let pos = storage::position(env, t, owner);
    if env.ledger().timestamp() < pos.last_deposit.saturating_add(cfg.cooldown_secs) {
        return Ok(0);
    }
    let owned = convert(env, t, pos.shares, Conv::Redeem)?;
    let liquid = cash(env).saturating_add(adapter::liquid_capacity(env));
    let mut max = owned.min(liquid);
    if t == Tranche::Junior {
        let ts = storage::tranche(env, Tranche::Junior);
        let senior = storage::tranche(env, Tranche::Senior);
        let need = bps_ceil(storage::committed_total(env), cfg.min_coverage_bps)?
            .max(bps_ceil(senior.assets, cfg.min_junior_ratio_bps)?);
        max = max.min((ts.assets - need).max(0));
    }
    Ok(max)
}

#[contractimpl]
impl NectarPool {
    pub fn __constructor(env: Env, config: Config) -> Result<(), Error> {
        config.validate()?;
        storage::set_config(&env, &config);
        storage::set_tranche(&env, Tranche::Senior, &TrancheState::default());
        storage::set_tranche(&env, Tranche::Junior, &TrancheState::default());
        storage::set_paused(&env, false);
        storage::bump_instance(&env);
        Ok(())
    }

    // ---------------------------------------------------------------- senior (SEP-56 names)

    /// Deposit exactly `assets` USDC into Senior. Returns shares minted (rounded down).
    pub fn deposit(env: Env, from: Address, assets: i128) -> Result<i128, Error> {
        from.require_auth();
        storage::bump_instance(&env);
        enter(&env, Tranche::Senior, &from, Amount::Assets(assets)).map(|r| r.1)
    }

    /// Mint exactly `shares` Senior shares. Returns assets pulled (rounded up).
    pub fn mint(env: Env, from: Address, shares: i128) -> Result<i128, Error> {
        from.require_auth();
        storage::bump_instance(&env);
        enter(&env, Tranche::Senior, &from, Amount::Shares(shares)).map(|r| r.0)
    }

    /// Withdraw exactly `assets` USDC from Senior. Returns shares burned (rounded up).
    pub fn withdraw(env: Env, owner: Address, assets: i128) -> Result<i128, Error> {
        owner.require_auth();
        storage::bump_instance(&env);
        exit(&env, Tranche::Senior, &owner, Amount::Assets(assets)).map(|r| r.1)
    }

    /// Redeem exactly `shares` Senior shares. Returns assets paid (rounded down).
    pub fn redeem(env: Env, owner: Address, shares: i128) -> Result<i128, Error> {
        owner.require_auth();
        storage::bump_instance(&env);
        exit(&env, Tranche::Senior, &owner, Amount::Shares(shares)).map(|r| r.0)
    }

    pub fn total_assets(env: Env) -> i128 {
        storage::tranche(&env, Tranche::Senior).assets
    }

    pub fn total_supply(env: Env) -> i128 {
        storage::tranche(&env, Tranche::Senior).shares
    }

    pub fn balance(env: Env, owner: Address) -> i128 {
        storage::position(&env, Tranche::Senior, &owner).shares
    }

    pub fn convert_to_shares(env: Env, assets: i128) -> Result<i128, Error> {
        convert(&env, Tranche::Senior, assets, Conv::Deposit)
    }

    pub fn convert_to_assets(env: Env, shares: i128) -> Result<i128, Error> {
        convert(&env, Tranche::Senior, shares, Conv::Redeem)
    }

    pub fn preview_deposit(env: Env, assets: i128) -> Result<i128, Error> {
        convert(&env, Tranche::Senior, assets, Conv::Deposit)
    }

    pub fn preview_mint(env: Env, shares: i128) -> Result<i128, Error> {
        convert(&env, Tranche::Senior, shares, Conv::Mint)
    }

    pub fn preview_withdraw(env: Env, assets: i128) -> Result<i128, Error> {
        convert(&env, Tranche::Senior, assets, Conv::Withdraw)
    }

    pub fn preview_redeem(env: Env, shares: i128) -> Result<i128, Error> {
        convert(&env, Tranche::Senior, shares, Conv::Redeem)
    }

    /// Assets `owner` can withdraw right now: 0 inside the cooldown, otherwise capped by liquid cash.
    pub fn max_withdraw(env: Env, owner: Address) -> Result<i128, Error> {
        max_withdraw_of(&env, Tranche::Senior, &owner)
    }

    // ---------------------------------------------------------------- junior

    pub fn junior_deposit(env: Env, from: Address, assets: i128) -> Result<i128, Error> {
        from.require_auth();
        storage::bump_instance(&env);
        enter(&env, Tranche::Junior, &from, Amount::Assets(assets)).map(|r| r.1)
    }

    pub fn junior_mint(env: Env, from: Address, shares: i128) -> Result<i128, Error> {
        from.require_auth();
        storage::bump_instance(&env);
        enter(&env, Tranche::Junior, &from, Amount::Shares(shares)).map(|r| r.0)
    }

    pub fn junior_withdraw(env: Env, owner: Address, assets: i128) -> Result<i128, Error> {
        owner.require_auth();
        storage::bump_instance(&env);
        exit(&env, Tranche::Junior, &owner, Amount::Assets(assets)).map(|r| r.1)
    }

    pub fn junior_redeem(env: Env, owner: Address, shares: i128) -> Result<i128, Error> {
        owner.require_auth();
        storage::bump_instance(&env);
        exit(&env, Tranche::Junior, &owner, Amount::Shares(shares)).map(|r| r.0)
    }

    pub fn junior_total_assets(env: Env) -> i128 {
        storage::tranche(&env, Tranche::Junior).assets
    }

    pub fn junior_total_supply(env: Env) -> i128 {
        storage::tranche(&env, Tranche::Junior).shares
    }

    pub fn junior_balance(env: Env, owner: Address) -> i128 {
        storage::position(&env, Tranche::Junior, &owner).shares
    }

    pub fn junior_convert_to_shares(env: Env, assets: i128) -> Result<i128, Error> {
        convert(&env, Tranche::Junior, assets, Conv::Deposit)
    }

    pub fn junior_convert_to_assets(env: Env, shares: i128) -> Result<i128, Error> {
        convert(&env, Tranche::Junior, shares, Conv::Redeem)
    }

    pub fn junior_max_withdraw(env: Env, owner: Address) -> Result<i128, Error> {
        max_withdraw_of(&env, Tranche::Junior, &owner)
    }

    // ---------------------------------------------------------------- views / guardian

    pub fn position(env: Env, tranche: Tranche, owner: Address) -> Position {
        storage::position(&env, tranche, &owner)
    }

    pub fn config(env: Env) -> Config {
        storage::config(&env)
    }

    pub fn paused(env: Env) -> bool {
        storage::paused(&env)
    }

    pub fn committed_total(env: Env) -> i128 {
        storage::committed_total(&env)
    }

    /// Protocol fees held by the pool outside the tranche ledgers.
    pub fn fees_accrued(env: Env) -> i128 {
        storage::fees_accrued(&env)
    }

    pub fn adapter(env: Env) -> Option<Address> {
        storage::adapter(&env)
    }

    /// Admin-only for now; moves behind the Timelock (48h) in #7.
    pub fn set_adapter(env: Env, adapter: Option<Address>) -> Result<(), Error> {
        storage::config(&env).admin.require_auth();
        storage::bump_instance(&env);
        if adapter::principal(&env) > 0 || adapter::yield_cash(&env) > 0 {
            return Err(Error::AdapterInUse);
        }
        storage::set_adapter(&env, &adapter);
        events::AdapterSet { adapter }.publish(&env);
        Ok(())
    }

    /// Anyone: supply idle cash to the adapter, keeping `adapter_buffer_bps` of tranche assets
    /// plus fees, prepaid premiums and unbooked yield in cash. Returns adapter principal.
    pub fn supply_to_adapter(env: Env, amount: i128) -> Result<i128, Error> {
        storage::bump_instance(&env);
        adapter::supply_to(&env, amount)
    }

    /// Anyone: book adapter yield as Base income (only what actually arrives).
    pub fn harvest(env: Env) -> Result<i128, Error> {
        storage::bump_instance(&env);
        adapter::harvest(&env)
    }

    /// Guardian or admin: pull funds back from the adapter.
    pub fn recall_from_adapter(env: Env, caller: Address, amount: i128) -> Result<i128, Error> {
        let cfg = storage::config(&env);
        if caller != cfg.guardian && caller != cfg.admin {
            return Err(Error::Unauthorized);
        }
        caller.require_auth();
        storage::bump_instance(&env);
        adapter::recall(&env, amount)
    }

    /// Admin (Timelock): recognise a loss on adapter principal. Junior absorbs it first.
    pub fn write_down_adapter(env: Env, amount: i128) -> Result<(), Error> {
        storage::config(&env).admin.require_auth();
        storage::bump_instance(&env);
        adapter::write_down(&env, amount)
    }

    /// Everything the pool owes: A_s + A_j + fees + prepaid premiums. Invariant:
    /// cash + adapter principal ≥ obligations.
    pub fn obligations(env: Env) -> Result<i128, Error> {
        adapter::book(&env)
    }

    /// (principal, yield received but not yet harvested)
    pub fn adapter_position(env: Env) -> (i128, i128) {
        (adapter::principal(&env), adapter::yield_cash(&env))
    }

    // ---------------------------------------------------------------- circuit breaker (§4.8)

    /// Admin (moves behind the Timelock in #7).
    pub fn set_oracles(env: Env, oracles: Oracles) {
        storage::config(&env).admin.require_auth();
        storage::bump_instance(&env);
        env.storage()
            .instance()
            .set(&storage::Key::Oracles, &oracles);
    }

    /// Admin (moves behind the Timelock in #7).
    pub fn set_collateral(
        env: Env,
        collateral: Address,
        cfg: CollateralConfig,
    ) -> Result<(), Error> {
        storage::config(&env).admin.require_auth();
        storage::bump_instance(&env);
        cfg.validate()?;
        let k = storage::Key::Collateral(collateral.clone());
        env.storage().persistent().set(&k, &cfg);
        env.storage().persistent().extend_ttl(
            &k,
            storage::POSITION_THRESHOLD,
            storage::POSITION_BUMP,
        );
        events::CollateralSet {
            collateral,
            max_deviation_bps: cfg.max_deviation_bps,
            max_staleness_secs: cfg.max_staleness_secs,
        }
        .publish(&env);
        Ok(())
    }

    /// Anyone: trip the breaker if the external price is stale, missing or invalid,
    /// or if the DEX feed needed to confirm it is unavailable.
    pub fn trip_stale(env: Env, collateral: Address) -> Result<(), Error> {
        storage::bump_instance(&env);
        match oracle::condition(&env, &collateral)?.0 {
            oracle::Condition::Stale => {
                oracle::set_paused(&env, &collateral, true);
                events::BreakerTripped {
                    collateral,
                    reason: 0,
                    by: None,
                }
                .publish(&env);
                Ok(())
            }
            _ => Err(Error::ConditionNotMet),
        }
    }

    /// Anyone: trip the breaker if the external and Stellar DEX feeds disagree by more than
    /// `max_deviation_bps`. Objective and on-chain; targets a manipulated DEX price.
    pub fn trip_deviation(env: Env, collateral: Address) -> Result<(), Error> {
        storage::bump_instance(&env);
        if oracle::collateral(&env, &collateral)?.dex_feed == oracle::DexFeed::Disabled {
            return Err(Error::NoDexFeed);
        }
        match oracle::condition(&env, &collateral)?.0 {
            oracle::Condition::Deviated => {
                oracle::set_paused(&env, &collateral, true);
                events::BreakerTripped {
                    collateral,
                    reason: 1,
                    by: None,
                }
                .publish(&env);
                Ok(())
            }
            _ => Err(Error::ConditionNotMet),
        }
    }

    /// Guardian or admin, and only once the price is fresh and the feeds agree again.
    pub fn clear_breaker(env: Env, caller: Address, collateral: Address) -> Result<(), Error> {
        let cfg = storage::config(&env);
        if caller != cfg.guardian && caller != cfg.admin {
            return Err(Error::Unauthorized);
        }
        caller.require_auth();
        storage::bump_instance(&env);
        if oracle::condition(&env, &collateral)?.0 != oracle::Condition::Healthy {
            return Err(Error::ConditionNotMet);
        }
        oracle::set_paused(&env, &collateral, false);
        events::BreakerCleared {
            collateral,
            by: caller,
        }
        .publish(&env);
        Ok(())
    }

    pub fn collateral_paused(env: Env, collateral: Address) -> bool {
        oracle::is_paused(&env, &collateral)
    }

    pub fn collateral_config(env: Env, collateral: Address) -> Result<CollateralConfig, Error> {
        oracle::collateral(&env, &collateral)
    }

    /// External-feed price usable for settlement: (price, decimals, timestamp).
    /// Errors if the breaker is tripped, or the price is stale or deviated.
    pub fn oracle_price(env: Env, collateral: Address) -> Result<(i128, u32, u64), Error> {
        let q = oracle::checked_price(&env, &collateral)?;
        Ok((q.price, q.decimals, q.timestamp))
    }

    // ---------------------------------------------------------------- commitment book (§4.6, §4.7)

    /// Admin (moves behind the Timelock in #7).
    pub fn set_registry(env: Env, registry: Address) {
        storage::config(&env).admin.require_auth();
        storage::bump_instance(&env);
        env.storage()
            .instance()
            .set(&storage::Key::Registry, &registry);
    }

    /// Admin (Timelock in #7): cap on total committed notional for one collateral.
    pub fn set_collateral_cap(env: Env, collateral: Address, cap: i128) -> Result<(), Error> {
        storage::config(&env).admin.require_auth();
        storage::bump_instance(&env);
        if cap < 0 {
            return Err(Error::InvalidConfig);
        }
        let k = storage::Key::CollateralCap(collateral);
        env.storage().persistent().set(&k, &cap);
        env.storage().persistent().extend_ttl(
            &k,
            storage::POSITION_THRESHOLD,
            storage::POSITION_BUMP,
        );
        Ok(())
    }

    /// Admin (Timelock in #7). Underwriting is permissioned at launch.
    pub fn create_line(env: Env, params: LineParams) -> Result<u64, Error> {
        storage::config(&env).admin.require_auth();
        storage::bump_instance(&env);
        lines::create(&env, params)
    }

    /// Admin (Timelock in #7).
    pub fn update_line(
        env: Env,
        id: u64,
        notional_cap: i128,
        per_exec_cap: i128,
        expiry: u64,
        active: bool,
    ) -> Result<(), Error> {
        storage::config(&env).admin.require_auth();
        storage::bump_instance(&env);
        lines::update(&env, id, notional_cap, per_exec_cap, expiry, active)
    }

    /// Admin at any time; anyone once the line has expired. Refunds unearned premium to the payer.
    pub fn close_line(env: Env, caller: Address, id: u64) -> Result<i128, Error> {
        caller.require_auth();
        storage::bump_instance(&env);
        let l = lines::load(&env, id)?;
        if caller != storage::config(&env).admin && env.ledger().timestamp() < l.params.expiry {
            return Err(Error::Unauthorized);
        }
        lines::close(&env, id)
    }

    /// Prefund a line's premium. New executions need a funded line (or one within grace).
    pub fn fund_premium(env: Env, from: Address, id: u64, amount: i128) -> Result<i128, Error> {
        from.require_auth();
        storage::bump_instance(&env);
        lines::fund(&env, &from, id, amount)
    }

    /// Anyone: stream a line's earned premium into income.
    pub fn accrue_premium(env: Env, id: u64) -> Result<i128, Error> {
        storage::bump_instance(&env);
        let mut l = lines::load(&env, id)?;
        let paid = lines::accrue(&env, &mut l)?;
        lines::save(&env, &l);
        Ok(paid)
    }

    /// Operator-triggered atomic execution of a line (spec §4.7). Returns realized profit.
    pub fn execute(
        env: Env,
        id: u64,
        operator: Address,
        amount: i128,
        params: Bytes,
    ) -> Result<i128, Error> {
        operator.require_auth();
        storage::bump_instance(&env);
        lines::execute(&env, id, &operator, amount, &params)
    }

    pub fn line(env: Env, id: u64) -> Result<Line, Error> {
        lines::load(&env, id)
    }

    pub fn prepaid_total(env: Env) -> i128 {
        lines::prepaid_total(&env)
    }

    pub fn collateral_exposure(env: Env, collateral: Address) -> (i128, i128) {
        (
            lines::collateral_committed(&env, &collateral),
            lines::collateral_cap(&env, &collateral),
        )
    }

    pub fn registry(env: Env) -> Option<Address> {
        env.storage().instance().get(&storage::Key::Registry)
    }

    // ---------------------------------------------------------------- income

    /// Launch Boost: anyone may gift USDC to Senior holders (spec §4.3). Senior only, no
    /// protocol fee, own event (`income` kind 3) so the UI shows it as a separate APY line.
    /// Allowed while paused: it only adds value.
    pub fn add_profit(env: Env, from: Address, amount: i128) -> Result<i128, Error> {
        from.require_auth();
        storage::bump_instance(&env);
        if amount <= 0 {
            return Err(Error::InvalidAmount);
        }
        if storage::tranche(&env, Tranche::Senior).shares == 0 {
            return Err(Error::NoSeniorDepositors);
        }
        token_client(&env).transfer(&from, env.current_contract_address(), &amount);
        income::apply_income(&env, IncomeKind::Boost, amount)?;
        Ok(amount)
    }

    /// Admin-only: sweep accrued protocol fees to `to`.
    pub fn claim_fees(env: Env, to: Address) -> Result<i128, Error> {
        storage::config(&env).admin.require_auth();
        storage::bump_instance(&env);
        let amount = storage::fees_accrued(&env);
        if amount <= 0 {
            return Err(Error::NothingToClaim);
        }
        if amount > cash(&env) {
            return Err(Error::Illiquid);
        }
        storage::set_fees_accrued(&env, 0);
        token_client(&env).transfer(&env.current_contract_address(), &to, &amount);
        events::FeesClaimed { to, amount }.publish(&env);
        Ok(amount)
    }

    /// Guardian-only. Blocks deposits (and later executions/new lines). Never blocks withdrawals.
    pub fn set_paused(env: Env, paused: bool) {
        storage::config(&env).guardian.require_auth();
        storage::bump_instance(&env);
        storage::set_paused(&env, paused);
        events::PausedSet { paused }.publish(&env);
    }

    /// Admin (Timelock, 48h): replace the economic parameters. Every value is re-checked
    /// against the immutable ceilings. `usdc` can never change; `admin` and `guardian` change
    /// only through `set_admin` / `set_guardian`.
    pub fn set_config(env: Env, config: Config) -> Result<(), Error> {
        let cur = storage::config(&env);
        cur.admin.require_auth();
        if config.usdc != cur.usdc || config.admin != cur.admin || config.guardian != cur.guardian {
            return Err(Error::InvalidConfig);
        }
        config.validate()?;
        storage::bump_instance(&env);
        storage::set_config(&env, &config);
        events::ConfigSet { config }.publish(&env);
        Ok(())
    }

    /// Admin (Timelock, 48h): rotate the guardian.
    pub fn set_guardian(env: Env, guardian: Address) {
        let mut c = storage::config(&env);
        c.admin.require_auth();
        storage::bump_instance(&env);
        c.guardian = guardian.clone();
        storage::set_config(&env, &c);
        events::RoleSet {
            role: symbol_short!("guardian"),
            account: guardian,
        }
        .publish(&env);
    }

    /// Admin (Timelock, 7-day upgrade delay): hand admin to a new account. Used once at deploy
    /// to move admin from the deployer to the Timelock.
    pub fn set_admin(env: Env, admin: Address) {
        let mut c = storage::config(&env);
        c.admin.require_auth();
        storage::bump_instance(&env);
        c.admin = admin.clone();
        storage::set_config(&env, &c);
        events::RoleSet {
            role: symbol_short!("admin"),
            account: admin,
        }
        .publish(&env);
    }

    /// Admin = Timelock in production, so an upgrade always waits the 7-day upgrade delay.
    pub fn upgrade(env: Env, wasm_hash: BytesN<32>) {
        storage::config(&env).admin.require_auth();
        env.deployer()
            .update_current_contract(ContractExecutable::Wasm(wasm_hash));
    }

    pub fn version(_env: Env) -> u32 {
        2
    }
}
