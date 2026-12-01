#![no_std]
//! BlendSupplyAdapter v2 (spec §6): supplies idle NectarPool USDC to one Blend v2 pool
//! (launch: v2.1 Fixed `CBAKAZUEJBAFA2DCGBRS2WKJT3FNIMJBHTFL76AY7XMAVEINQNNIQWAO`) as
//! non-collateral supply, and returns it on demand.
//!
//! - Only the NectarPool can move funds (`supply`, `withdraw_liquid`); funds only ever go back to it.
//! - Supply is refused when Blend utilization is at or above `max_util_bps` (launch 95%),
//!   when the reserve is disabled, or when managed assets would exceed `cap` (launch $10K).
//! - `liquid_assets` is bounded by what Blend can pay out (its utilization must stay below 100%).
//! - The pool treats every return value here as untrusted and checks its own balance.

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, symbol_short, token, vec,
    Address, BytesN, ContractExecutable, Env, Symbol,
};

mod blend;
pub use blend::{
    BlendPool, BlendPoolClient, Positions, Request, Reserve, ReserveConfig, ReserveData,
    REQ_SUPPLY, REQ_WITHDRAW, SCALAR_12,
};

#[cfg(test)]
mod test;

const INSTANCE_BUMP: u32 = 518_400;
const INSTANCE_THRESHOLD: u32 = INSTANCE_BUMP - 17_280;
pub const MAX_BPS: u32 = 10_000;
/// Margin kept so a withdrawal never trips Blend's `utilization < 100%` check on rounding.
pub const WITHDRAW_MARGIN: i128 = 2;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    InvalidConfig = 1,
    InvalidAmount = 2,
    InsufficientBalance = 3,
    ReserveDisabled = 4,
    UtilizationTooHigh = 5,
    CapExceeded = 6,
    MathOverflow = 7,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    /// NectarPool: the only caller allowed to move funds, and the only recipient.
    pub pool: Address,
    pub blend_pool: Address,
    pub usdc: Address,
    /// Timelock in production.
    pub admin: Address,
    /// Maximum managed assets (USDC, 7 decimals). Launch: 10,000 USDC.
    pub cap: i128,
    /// Refuse new supply at or above this Blend utilization. Launch: 9500.
    pub max_util_bps: u32,
}

impl Config {
    fn validate(&self) -> Result<(), Error> {
        if self.cap < 0 || self.max_util_bps == 0 || self.max_util_bps > MAX_BPS {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
enum Key {
    Config,
}

#[contractevent(topics = ["role_set"])]
pub struct RoleSet {
    #[topic]
    pub role: Symbol,
    pub account: Address,
}

#[contractevent(topics = ["adapter_supply"])]
pub struct Supplied {
    pub amount: i128,
    pub managed: i128,
}
#[contractevent(topics = ["adapter_withdraw"])]
pub struct Withdrawn {
    pub requested: i128,
    pub sent: i128,
}

#[contract]
pub struct BlendSupplyAdapter;

fn bump(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_THRESHOLD, INSTANCE_BUMP);
}

fn cfg(env: &Env) -> Config {
    env.storage().instance().get(&Key::Config).unwrap()
}

struct View {
    reserve: Reserve,
    /// Our position in underlying (floor).
    position: i128,
    /// Idle USDC held by the adapter.
    idle: i128,
}

fn view(env: &Env, c: &Config) -> Result<View, Error> {
    let blend = BlendPoolClient::new(env, &c.blend_pool);
    let reserve = blend.get_reserve(&c.usdc);
    let me = env.current_contract_address();
    let b = blend
        .get_positions(&me)
        .supply
        .get(reserve.config.index)
        .unwrap_or(0);
    let position = blend::b_to_asset(b, reserve.data.b_rate).ok_or(Error::MathOverflow)?;
    let idle = token::TokenClient::new(env, &c.usdc).balance(&me);
    Ok(View {
        reserve,
        position,
        idle,
    })
}

/// Blend utilization in bps (rounded up), 10000 when fully borrowed.
fn util_bps(r: &Reserve) -> Result<u32, Error> {
    let (supply, liabilities) = blend::totals(r).ok_or(Error::MathOverflow)?;
    if liabilities == 0 {
        return Ok(0);
    }
    if liabilities >= supply {
        return Ok(MAX_BPS);
    }
    let bps = (liabilities * MAX_BPS as i128 + supply - 1) / supply;
    Ok(bps as u32)
}

/// What Blend can pay out of our position right now.
fn withdrawable(v: &View) -> Result<i128, Error> {
    let (supply, liabilities) = blend::totals(&v.reserve).ok_or(Error::MathOverflow)?;
    let free = (supply - liabilities - WITHDRAW_MARGIN).max(0);
    Ok(v.position.min(free))
}

#[contractimpl]
impl BlendSupplyAdapter {
    pub fn __constructor(env: Env, config: Config) -> Result<(), Error> {
        config.validate()?;
        env.storage().instance().set(&Key::Config, &config);
        bump(&env);
        Ok(())
    }

    /// Pool-only. Supplies `amount` of the adapter's idle USDC (sent by the pool just before)
    /// to Blend. Returns managed assets afterwards.
    pub fn supply(env: Env, amount: i128) -> Result<i128, Error> {
        let c = cfg(&env);
        c.pool.require_auth();
        bump(&env);
        if amount <= 0 {
            return Err(Error::InvalidAmount);
        }
        let v = view(&env, &c)?;
        if v.idle < amount {
            return Err(Error::InsufficientBalance);
        }
        if !v.reserve.config.enabled {
            return Err(Error::ReserveDisabled);
        }
        if util_bps(&v.reserve)? >= c.max_util_bps {
            return Err(Error::UtilizationTooHigh);
        }
        let managed_after = v.position + v.idle;
        if managed_after > c.cap {
            return Err(Error::CapExceeded);
        }
        let me = env.current_contract_address();
        token::TokenClient::new(&env, &c.usdc).approve(
            &me,
            &c.blend_pool,
            &amount,
            &env.ledger().sequence(),
        );
        BlendPoolClient::new(&env, &c.blend_pool).submit_with_allowance(
            &me,
            &me,
            &me,
            &vec![
                &env,
                Request {
                    request_type: REQ_SUPPLY,
                    address: c.usdc.clone(),
                    amount,
                },
            ],
        );
        let managed = Self::total_managed_assets(env.clone());
        Supplied { amount, managed }.publish(&env);
        Ok(managed)
    }

    /// Pool-only. Sends up to `amount` USDC to the pool: idle balance first, then a Blend
    /// withdrawal bounded by Blend's free liquidity. Returns the amount sent. `to` must be
    /// the pool (kept for the generic adapter interface).
    pub fn withdraw_liquid(env: Env, to: Address, amount: i128) -> Result<i128, Error> {
        let c = cfg(&env);
        c.pool.require_auth();
        bump(&env);
        if to != c.pool {
            return Err(Error::InvalidConfig);
        }
        if amount <= 0 {
            return Ok(0);
        }
        let usdc = token::TokenClient::new(&env, &c.usdc);
        let me = env.current_contract_address();
        let before = usdc.balance(&c.pool);
        let v = view(&env, &c)?;
        let from_idle = v.idle.min(amount);
        if from_idle > 0 {
            usdc.transfer(&me, &c.pool, &from_idle);
        }
        let from_blend = (amount - from_idle).min(withdrawable(&v)?);
        if from_blend > 0 {
            BlendPoolClient::new(&env, &c.blend_pool).submit_with_allowance(
                &me,
                &me,
                &c.pool,
                &vec![
                    &env,
                    Request {
                        request_type: REQ_WITHDRAW,
                        address: c.usdc.clone(),
                        amount: from_blend,
                    },
                ],
            );
        }
        let sent = usdc.balance(&c.pool) - before;
        Withdrawn {
            requested: amount,
            sent,
        }
        .publish(&env);
        Ok(sent)
    }

    /// Position value at Blend's current b_rate plus idle USDC.
    pub fn total_managed_assets(env: Env) -> i128 {
        match view(&env, &cfg(&env)) {
            Ok(v) => v.position.saturating_add(v.idle),
            Err(_) => 0,
        }
    }

    /// What could be returned right now: idle plus Blend-withdrawable.
    pub fn liquid_assets(env: Env) -> i128 {
        match view(&env, &cfg(&env)) {
            Ok(v) => v.idle.saturating_add(withdrawable(&v).unwrap_or(0)),
            Err(_) => 0,
        }
    }

    pub fn utilization_bps(env: Env) -> Result<u32, Error> {
        let c = cfg(&env);
        util_bps(&BlendPoolClient::new(&env, &c.blend_pool).get_reserve(&c.usdc))
    }

    /// Admin (Timelock): cap and utilization guard. Lowering the cap never forces a withdrawal.
    pub fn set_limits(env: Env, cap: i128, max_util_bps: u32) -> Result<(), Error> {
        let mut c = cfg(&env);
        c.admin.require_auth();
        bump(&env);
        c.cap = cap;
        c.max_util_bps = max_util_bps;
        c.validate()?;
        env.storage().instance().set(&Key::Config, &c);
        Ok(())
    }

    /// Admin (Timelock, 7-day upgrade delay): hand admin to a new account.
    pub fn set_admin(env: Env, admin: Address) {
        let mut c = cfg(&env);
        c.admin.require_auth();
        bump(&env);
        c.admin = admin.clone();
        env.storage().instance().set(&Key::Config, &c);
        RoleSet {
            role: symbol_short!("admin"),
            account: admin,
        }
        .publish(&env);
    }

    /// Admin = Timelock, so upgrades wait the 7-day delay.
    pub fn upgrade(env: Env, wasm_hash: BytesN<32>) {
        cfg(&env).admin.require_auth();
        env.deployer()
            .update_current_contract(ContractExecutable::Wasm(wasm_hash));
    }

    pub fn config(env: Env) -> Config {
        cfg(&env)
    }

    pub fn version(_env: Env) -> u32 {
        2
    }
}
