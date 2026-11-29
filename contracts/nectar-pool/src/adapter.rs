//! Yield adapter interface (spec §4.2, §6). Adapters are **untrusted** modules (principle 1):
//! the pool never believes their return values, only its own USDC balance delta.

use soroban_sdk::{contractclient, Address, Env};

use crate::errors::Error;
use crate::storage::{self, Key};

#[allow(dead_code)]
#[contractclient(name = "YieldAdapterClient")]
pub trait YieldAdapter {
    /// Supply `amount` of USDC that the pool has just sent to the adapter.
    fn supply(env: Env, amount: i128) -> i128;
    /// Send up to `amount` USDC to `to` from immediately withdrawable funds. Returns the amount sent.
    fn withdraw_liquid(env: Env, to: Address, amount: i128) -> i128;
    /// Total USDC value the adapter manages for the pool (read at checkpoints, #8).
    fn total_managed_assets(env: Env) -> i128;
    /// USDC the adapter could return right now (e.g. bounded by Blend pool utilization).
    fn liquid_assets(env: Env) -> i128;
}

/// Best-effort read of the adapter's liquid capacity. A failing adapter reports 0.
pub fn liquid_capacity(env: &Env) -> i128 {
    match storage::adapter(env) {
        Some(a) => match YieldAdapterClient::new(env, &a).try_liquid_assets() {
            Ok(Ok(v)) if v > 0 => v,
            _ => 0,
        },
        None => 0,
    }
}

/// Make sure the pool holds at least `need` USDC in cash, pulling any shortfall from the adapter.
/// Verified by the balance delta. Any adapter failure or short payment becomes `Illiquid`.
pub fn ensure_cash(env: &Env, need: i128) -> Result<(), Error> {
    let token = soroban_sdk::token::TokenClient::new(env, &storage::config(env).usdc);
    let me = env.current_contract_address();
    let before = token.balance(&me);
    if before >= need {
        return Ok(());
    }
    let adapter = storage::adapter(env).ok_or(Error::Illiquid)?;
    let shortfall = need - before;
    // try_ so that a reverting or malformed adapter can't brick withdrawals with a panic.
    let _claimed = YieldAdapterClient::new(env, &adapter).try_withdraw_liquid(&me, &shortfall);
    let after = token.balance(&me);
    if after < need {
        return Err(Error::Illiquid);
    }
    record_return(env, after - before);
    crate::events::AdapterPulled {
        adapter,
        requested: shortfall,
        received: after - before,
    }
    .publish(env);
    Ok(())
}

fn get(env: &Env, k: &Key) -> i128 {
    env.storage().instance().get(k).unwrap_or(0)
}

fn put(env: &Env, k: &Key, v: i128) {
    env.storage().instance().set(k, &v);
}

pub fn principal(env: &Env) -> i128 {
    get(env, &Key::AdapterPrincipal)
}

pub fn yield_cash(env: &Env) -> i128 {
    get(env, &Key::AdapterYieldCash)
}

/// Cash came back from the adapter: it repays principal first; anything above is yield.
fn record_return(env: &Env, received: i128) {
    let p = principal(env);
    let repaid = received.min(p);
    put(env, &Key::AdapterPrincipal, p - repaid);
    if received > repaid {
        put(
            env,
            &Key::AdapterYieldCash,
            yield_cash(env) + received - repaid,
        );
    }
}

/// Obligations the pool must always be able to cover from cash + adapter principal.
pub fn book(env: &Env) -> Result<i128, Error> {
    let s = storage::tranche(env, storage::Tranche::Senior).assets;
    let j = storage::tranche(env, storage::Tranche::Junior).assets;
    s.checked_add(j)
        .and_then(|x| x.checked_add(storage::fees_accrued(env)))
        .and_then(|x| x.checked_add(crate::lines::prepaid_total(env)))
        .ok_or(Error::MathOverflow)
}

/// Permissionless: move idle cash to the adapter while keeping the buffer.
pub fn supply_to(env: &Env, amount: i128) -> Result<i128, Error> {
    if storage::paused(env) {
        return Err(Error::Paused);
    }
    if amount <= 0 {
        return Err(Error::InvalidAmount);
    }
    let adapter = storage::adapter(env).ok_or(Error::NotConfigured)?;
    let cfg = storage::config(env);
    let token = soroban_sdk::token::TokenClient::new(env, &cfg.usdc);
    let me = env.current_contract_address();
    let cash_after = token
        .balance(&me)
        .checked_sub(amount)
        .ok_or(Error::MathOverflow)?;
    let s = storage::tranche(env, storage::Tranche::Senior).assets;
    let j = storage::tranche(env, storage::Tranche::Junior).assets;
    let buffer = crate::math::bps_ceil(s + j, cfg.adapter_buffer_bps)?;
    // Fees, prepaid premiums and unbooked yield are owed in cash; never lend them out.
    let reserved = storage::fees_accrued(env) + crate::lines::prepaid_total(env) + yield_cash(env);
    if cash_after < buffer + reserved {
        return Err(Error::BufferBreached);
    }
    token.transfer(&me, &adapter, &amount);
    YieldAdapterClient::new(env, &adapter).supply(&amount);
    let p = principal(env) + amount;
    put(env, &Key::AdapterPrincipal, p);
    crate::events::AdapterSupplied {
        adapter,
        amount,
        principal: p,
    }
    .publish(env);
    Ok(p)
}

/// Permissionless: realize adapter yield as Base income. Pulls the gain the adapter reports
/// and books only what actually arrives (balance delta), plus any yield received earlier.
pub fn harvest(env: &Env) -> Result<i128, Error> {
    let adapter = storage::adapter(env).ok_or(Error::NotConfigured)?;
    let client = YieldAdapterClient::new(env, &adapter);
    let managed = match client.try_total_managed_assets() {
        Ok(Ok(v)) => v,
        _ => 0,
    };
    let gain = managed - principal(env);
    let token = soroban_sdk::token::TokenClient::new(env, &storage::config(env).usdc);
    let me = env.current_contract_address();
    let mut received = 0;
    if gain > 0 {
        let before = token.balance(&me);
        let _ = client.try_withdraw_liquid(&me, &gain);
        received = (token.balance(&me) - before).max(0);
    }
    let gross = received + yield_cash(env);
    put(env, &Key::AdapterYieldCash, 0);
    if gross > 0 {
        crate::income::apply_income(env, crate::income::IncomeKind::Base, gross)?;
    }
    crate::events::Harvested { adapter, gross }.publish(env);
    Ok(gross)
}

/// Guardian or admin: pull up to `amount` back to the pool (e.g. before switching adapters).
pub fn recall(env: &Env, amount: i128) -> Result<i128, Error> {
    let adapter = storage::adapter(env).ok_or(Error::NotConfigured)?;
    let token = soroban_sdk::token::TokenClient::new(env, &storage::config(env).usdc);
    let me = env.current_contract_address();
    let before = token.balance(&me);
    let _ = YieldAdapterClient::new(env, &adapter).try_withdraw_liquid(&me, &amount);
    let received = (token.balance(&me) - before).max(0);
    record_return(env, received);
    crate::events::AdapterPulled {
        adapter,
        requested: amount,
        received,
    }
    .publish(env);
    Ok(received)
}

/// Admin (Timelock): recognise a loss on adapter principal (e.g. Blend bad debt).
pub fn write_down(env: &Env, amount: i128) -> Result<(), Error> {
    if amount <= 0 || amount > principal(env) {
        return Err(Error::InvalidAmount);
    }
    put(env, &Key::AdapterPrincipal, principal(env) - amount);
    crate::income::apply_loss(env, LOSS_SOURCE_ADAPTER, amount)?;
    Ok(())
}

/// `LossRealized.source` for adapter write-downs.
pub const LOSS_SOURCE_ADAPTER: u32 = 1;
