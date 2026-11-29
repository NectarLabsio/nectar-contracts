//! Yield adapter interface (spec §4.2, §6). Adapters are **untrusted** modules (principle 1):
//! the pool never believes their return values, only its own USDC balance delta.

use soroban_sdk::{contractclient, Address, Env};

use crate::errors::Error;
use crate::storage;

#[allow(dead_code)]
#[contractclient(name = "YieldAdapterClient")]
pub trait YieldAdapter {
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
    crate::events::AdapterPulled {
        adapter,
        requested: shortfall,
        received: after - before,
    }
    .publish(env);
    Ok(())
}
