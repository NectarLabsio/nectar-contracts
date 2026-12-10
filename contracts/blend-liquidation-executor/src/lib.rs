#![no_std]
//! BlendLiquidationExecutor v2 (spec §4.7, §6). Untrusted module called by NectarPool `execute`.
//!
//! One `run`:
//! 1. One Blend `submit_with_allowance`: fill the user-liquidation auction, repay the
//!    inherited USDC liability (over-repay is refunded by Blend), withdraw all received collateral.
//! 2. Swap the collateral to USDC through Soroswap with a Reflector-anchored minimum output.
//! 3. Send every USDC unit back to the pool. The executor ends each run holding nothing.
//!
//! The pool checks its own balance afterwards. This contract's checks protect the swap
//! (oracle floor) and restrict which Blend pools and collaterals it touches.
//!
//! The pool is on the call stack during `run`, so the executor can't call back into it
//! (Soroban forbids re-entry). It reads Reflector directly.

use soroban_sdk::{
    auth::{ContractContext, InvokerContractAuthEntry, SubContractInvocation},
    contract, contracterror, contractevent, contractimpl, contracttype, symbol_short, token, vec,
    xdr::FromXdr,
    Address, Bytes, BytesN, ContractExecutable, Env, IntoVal, Symbol, Vec,
};

mod ext;
pub use ext::{
    BlendPool, BlendPoolClient, OracleAsset, Positions, PriceData, Reflector, ReflectorClient,
    Request, SoroswapRouter, SoroswapRouterClient, REQ_FILL_USER_LIQUIDATION, REQ_REPAY,
    REQ_WITHDRAW_COLLATERAL,
};

#[cfg(test)]
mod test;

const INSTANCE_BUMP: u32 = 518_400;
const INSTANCE_THRESHOLD: u32 = INSTANCE_BUMP - 17_280;
const PERSIST_BUMP: u32 = 3_110_400;
const PERSIST_THRESHOLD: u32 = PERSIST_BUMP - 518_400;
/// "Withdraw all": Blend caps a collateral withdrawal at the position. Small enough that
/// Blend's `amount × 1e12` can't overflow i128.
pub const WITHDRAW_ALL: i128 = 10_i128.pow(25);
pub const MAX_SLIPPAGE_BPS: u32 = 1_000;
pub const MAX_STALENESS_SECS: u64 = 3_600;
pub const MAX_BLEND_POOLS: u32 = 8;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    InvalidConfig = 1,
    InvalidParams = 2,
    PoolNotAllowed = 3,
    NoRoute = 4,
    OracleUnavailable = 5,
    MathOverflow = 6,
    /// The submit left the executor with a Blend position (debt or collateral). Every run must
    /// end flat: otherwise value is stranded in an unmanaged position (pre-deploy audit).
    PositionLeft = 7,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    /// NectarPool: the only caller, and the only recipient of proceeds.
    pub pool: Address,
    pub usdc: Address,
    /// Timelock in production.
    pub admin: Address,
    /// Reflector external CEX/DEX feed (USD base).
    pub reflector: Address,
    /// Allow-listed Blend pools. Launch: v2 Fixed `CAJJZSGM…`.
    pub blend_pools: Vec<Address>,
}

/// How a collateral is sold.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Route {
    pub router: Address,
    pub oracle_asset: OracleAsset,
    /// Minimum output = oracle value × (1 − max_slippage_bps). Ceiling 10%.
    pub max_slippage_bps: u32,
    pub max_staleness_secs: u64,
}

/// Keeper-supplied, XDR-encoded in `run(params)`. Untrusted: it can only make its own run fail.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FillParams {
    pub blend_pool: Address,
    /// Liquidatee whose auction is filled.
    pub user: Address,
    /// Share of the auction to fill, 1–100.
    pub fill_pct: u32,
    pub collateral: Address,
    /// USDC to repay (≤ the drawn amount); any excess is refunded by Blend.
    pub repay: i128,
    pub deadline: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
enum Key {
    Config,
    Route(Address),
}

#[contractevent(topics = ["role_set"])]
pub struct RoleSet {
    #[topic]
    pub role: Symbol,
    pub account: Address,
}

#[contractevent(topics = ["liq_filled"])]
pub struct Filled {
    #[topic]
    pub user: Address,
    pub collateral: Address,
    pub collateral_qty: i128,
    pub usdc_returned: i128,
}

#[contract]
pub struct BlendLiquidationExecutor;

fn bump(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_THRESHOLD, INSTANCE_BUMP);
}

fn cfg(env: &Env) -> Config {
    env.storage().instance().get(&Key::Config).unwrap()
}

fn validate_config(c: &Config) -> Result<(), Error> {
    if c.blend_pools.len() > MAX_BLEND_POOLS {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

fn validate_route(r: &Route) -> Result<(), Error> {
    if r.max_slippage_bps > MAX_SLIPPAGE_BPS
        || r.max_staleness_secs == 0
        || r.max_staleness_secs > MAX_STALENESS_SECS
    {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

fn route(env: &Env, collateral: &Address) -> Result<Route, Error> {
    let k = Key::Route(collateral.clone());
    let r = env.storage().persistent().get(&k).ok_or(Error::NoRoute)?;
    env.storage()
        .persistent()
        .extend_ttl(&k, PERSIST_THRESHOLD, PERSIST_BUMP);
    Ok(r)
}

/// USDC value of `qty` collateral at the Reflector price, minus the route's slippage allowance.
fn min_out(
    env: &Env,
    c: &Config,
    r: &Route,
    collateral: &Address,
    qty: i128,
) -> Result<i128, Error> {
    let oracle = ReflectorClient::new(env, &c.reflector);
    let p = match oracle.try_lastprice(&r.oracle_asset) {
        Ok(Ok(Some(p))) if p.price > 0 => p,
        _ => return Err(Error::OracleUnavailable),
    };
    if env.ledger().timestamp() > p.timestamp.saturating_add(r.max_staleness_secs) {
        return Err(Error::OracleUnavailable);
    }
    let odec = match oracle.try_decimals() {
        Ok(Ok(d)) if d <= 18 => d,
        _ => return Err(Error::OracleUnavailable),
    };
    let cdec = token::TokenClient::new(env, collateral).decimals();
    let udec = token::TokenClient::new(env, &c.usdc).decimals();
    // min_out = qty · price · 10^udec · (10_000 − slippage) / (10^odec · 10^cdec · 10_000)
    // Multiply everything first and divide once at the end, so rounding loses at most one unit.
    // Exponents use checked arithmetic: unusual token decimals fail with an error, not a panic.
    let pow10 = |e: u32| 10_i128.checked_pow(e).ok_or(Error::MathOverflow);
    let den_exp = odec.checked_add(cdec).ok_or(Error::MathOverflow)?;
    let keep = (10_000 - r.max_slippage_bps) as i128; // max_slippage_bps ≤ 1_000 (validated)
    let mut num = qty
        .checked_mul(p.price)
        .and_then(|v| v.checked_mul(keep))
        .ok_or(Error::MathOverflow)?;
    let mut den: i128 = 10_000;
    if udec >= den_exp {
        num = num
            .checked_mul(pow10(udec - den_exp)?)
            .ok_or(Error::MathOverflow)?;
    } else {
        den = den
            .checked_mul(pow10(den_exp - udec)?)
            .ok_or(Error::MathOverflow)?;
    }
    Ok(num / den)
}

#[contractimpl]
impl BlendLiquidationExecutor {
    pub fn __constructor(env: Env, config: Config) -> Result<(), Error> {
        validate_config(&config)?;
        env.storage().instance().set(&Key::Config, &config);
        bump(&env);
        Ok(())
    }

    /// Pool-only. The pool has already sent `amount` USDC here.
    pub fn run(
        env: Env,
        pool: Address,
        _line_id: u64,
        amount: i128,
        params: Bytes,
    ) -> Result<(), Error> {
        let c = cfg(&env);
        if pool != c.pool {
            return Err(Error::InvalidConfig);
        }
        pool.require_auth();
        bump(&env);
        let p = FillParams::from_xdr(&env, &params).map_err(|_| Error::InvalidParams)?;
        if p.fill_pct == 0 || p.fill_pct > 100 || p.repay <= 0 || p.repay > amount {
            return Err(Error::InvalidParams);
        }
        if p.deadline < env.ledger().timestamp() {
            return Err(Error::InvalidParams);
        }
        if !c.blend_pools.contains(&p.blend_pool) {
            return Err(Error::PoolNotAllowed);
        }
        let swap = p.collateral != c.usdc;
        let r = if swap {
            Some(route(&env, &p.collateral)?)
        } else {
            None
        };

        let me = env.current_contract_address();
        let usdc = token::TokenClient::new(&env, &c.usdc);
        let coll = token::TokenClient::new(&env, &p.collateral);
        let coll_before = coll.balance(&me);

        // 1. Fill + repay + withdraw in one submit. Blend pulls the repayment via transfer_from.
        usdc.approve(&me, &p.blend_pool, &p.repay, &env.ledger().sequence());
        let pos = BlendPoolClient::new(&env, &p.blend_pool).submit_with_allowance(
            &me,
            &me,
            &me,
            &vec![
                &env,
                Request {
                    request_type: REQ_FILL_USER_LIQUIDATION,
                    address: p.user.clone(),
                    amount: p.fill_pct as i128,
                },
                Request {
                    request_type: REQ_REPAY,
                    address: c.usdc.clone(),
                    amount: p.repay,
                },
                Request {
                    request_type: REQ_WITHDRAW_COLLATERAL,
                    address: p.collateral.clone(),
                    amount: WITHDRAW_ALL,
                },
            ],
        );
        // A multi-asset lot or a partial repay would leave a position here. Refuse it.
        for v in pos
            .liabilities
            .values()
            .iter()
            .chain(pos.collateral.values().iter())
            .chain(pos.supply.values().iter())
        {
            if v != 0 {
                return Err(Error::PositionLeft);
            }
        }
        let qty = coll.balance(&me) - coll_before;

        // 2. Sell the collateral with an oracle floor.
        if let (true, Some(r)) = (swap, r) {
            if qty > 0 {
                let floor = min_out(&env, &c, &r, &p.collateral, qty)?;
                let router = SoroswapRouterClient::new(&env, &r.router);
                let pair = router.router_pair_for(&p.collateral, &c.usdc);
                // The router moves our tokens from inside its own call: authorize exactly that.
                env.authorize_as_current_contract(vec![
                    &env,
                    InvokerContractAuthEntry::Contract(SubContractInvocation {
                        context: ContractContext {
                            contract: p.collateral.clone(),
                            fn_name: Symbol::new(&env, "transfer"),
                            args: (me.clone(), pair, qty).into_val(&env),
                        },
                        sub_invocations: Vec::new(&env),
                    }),
                ]);
                router.swap_exact_tokens_for_tokens(
                    &qty,
                    &floor,
                    &vec![&env, p.collateral.clone(), c.usdc.clone()],
                    &me,
                    &p.deadline,
                );
            }
        }

        // 3. Everything back to the pool.
        let out = usdc.balance(&me);
        if out > 0 {
            usdc.transfer(&me, &c.pool, &out);
        }
        Filled {
            user: p.user,
            collateral: p.collateral,
            collateral_qty: qty,
            usdc_returned: out,
        }
        .publish(&env);
        Ok(())
    }

    /// Admin (Timelock): set or replace how a collateral is sold.
    pub fn set_route(env: Env, collateral: Address, route: Route) -> Result<(), Error> {
        cfg(&env).admin.require_auth();
        bump(&env);
        validate_route(&route)?;
        let k = Key::Route(collateral);
        env.storage().persistent().set(&k, &route);
        env.storage()
            .persistent()
            .extend_ttl(&k, PERSIST_THRESHOLD, PERSIST_BUMP);
        Ok(())
    }

    pub fn remove_route(env: Env, collateral: Address) {
        cfg(&env).admin.require_auth();
        bump(&env);
        env.storage().persistent().remove(&Key::Route(collateral));
    }

    /// Admin (Timelock).
    pub fn set_blend_pools(env: Env, pools: Vec<Address>) -> Result<(), Error> {
        let mut c = cfg(&env);
        c.admin.require_auth();
        bump(&env);
        c.blend_pools = pools;
        validate_config(&c)?;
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

    pub fn upgrade(env: Env, wasm_hash: BytesN<32>) {
        cfg(&env).admin.require_auth();
        env.deployer()
            .update_current_contract(ContractExecutable::Wasm(wasm_hash));
    }

    pub fn route(env: Env, collateral: Address) -> Result<Route, Error> {
        route(&env, &collateral)
    }

    pub fn config(env: Env) -> Config {
        cfg(&env)
    }

    pub fn version(_env: Env) -> u32 {
        2
    }
}
