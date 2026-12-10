#![no_std]
//! AquariusRouterShim: the Soroswap router interface that BlendLiquidationExecutor speaks,
//! backed by an Aquarius pool (contracts #51).
//!
//! The frozen executor sells collateral like this:
//! 1. `pair = router.router_pair_for(collateral, usdc)`
//! 2. it authorizes exactly one `collateral.transfer(executor, pair, qty)`
//! 3. `router.swap_exact_tokens_for_tokens(qty, floor, [collateral, usdc], executor, deadline)`
//!
//! This contract answers `router_pair_for` with its own address, so the authorized transfer
//! moves the collateral here. `swap_exact_tokens_for_tokens` then swaps it on the configured
//! Aquarius pool with `out_min = floor` and sends the full output to `to`. Mainnet XLM/USDC
//! liquidity is on Aquarius, not Soroswap.
//!
//! Trust: the executor's oracle floor bounds every swap, and the pool's own cash check reverts
//! any shortfall. The shim holds nothing between transactions. The only privileged action is
//! choosing which Aquarius pool serves a token pair (admin = Timelock). Not upgradeable.

use soroban_sdk::{
    auth::{ContractContext, InvokerContractAuthEntry, SubContractInvocation},
    contract, contractclient, contracterror, contractevent, contractimpl, contracttype, token, vec,
    Address, Env, IntoVal, Symbol, Vec,
};

#[cfg(test)]
mod test;

const DAY_LEDGERS: u32 = 17_280;
const INSTANCE_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const INSTANCE_BUMP: u32 = 120 * DAY_LEDGERS;
const PERSIST_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const PERSIST_BUMP: u32 = 120 * DAY_LEDGERS;

/// Aquarius pool interface (constant-product and concentrated pools share it). `swap` requires
/// `user` auth and calls `token_in.transfer(user, pool, in_amount)` as its only sub-invocation
/// (verified by recording-mode simulation on mainnet for both pool types).
#[allow(dead_code)]
#[contractclient(name = "AquariusPoolClient")]
pub trait AquariusPool {
    fn get_tokens(env: Env) -> Vec<Address>;
    fn swap(
        env: Env,
        user: Address,
        in_idx: u32,
        out_idx: u32,
        in_amount: u128,
        out_min: u128,
    ) -> u128;
    fn estimate_swap(env: Env, in_idx: u32, out_idx: u32, in_amount: u128) -> u128;
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    /// No Aquarius pool configured for this token pair.
    NoVenue = 1,
    /// Path is not exactly [token_in, token_out], or token_in == token_out.
    InvalidPath = 2,
    /// amount_in <= 0 or amount_out_min < 0.
    InvalidAmount = 3,
    /// Deadline in the past.
    Expired = 4,
    /// The pool returned less than amount_out_min.
    InsufficientOutput = 5,
    /// The pool does not hold both tokens.
    TokenNotInPool = 6,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Venue {
    pub pool: Address,
    pub in_idx: u32,
    pub out_idx: u32,
}

#[contracttype]
#[derive(Clone)]
enum Key {
    Admin,
    Venue(Address, Address),
}

#[contractevent]
pub struct VenueSet {
    #[topic]
    pub token_in: Address,
    #[topic]
    pub token_out: Address,
    pub pool: Option<Address>,
}

#[contractevent]
pub struct Swapped {
    #[topic]
    pub to: Address,
    pub token_in: Address,
    pub token_out: Address,
    pub amount_in: i128,
    pub amount_out: i128,
}

fn bump(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_THRESHOLD, INSTANCE_BUMP);
}

fn admin(env: &Env) -> Address {
    env.storage().instance().get(&Key::Admin).unwrap()
}

fn load_venue(env: &Env, token_in: &Address, token_out: &Address) -> Result<Venue, Error> {
    let k = Key::Venue(token_in.clone(), token_out.clone());
    let v: Venue = env.storage().persistent().get(&k).ok_or(Error::NoVenue)?;
    env.storage()
        .persistent()
        .extend_ttl(&k, PERSIST_THRESHOLD, PERSIST_BUMP);
    Ok(v)
}

#[contract]
pub struct AquariusRouterShim;

#[contractimpl]
impl AquariusRouterShim {
    pub fn __constructor(env: Env, admin: Address) {
        env.storage().instance().set(&Key::Admin, &admin);
        bump(&env);
    }

    /// Admin (Timelock): serve `token_in → token_out` from `pool`. Indices are read from the pool.
    pub fn set_venue(
        env: Env,
        token_in: Address,
        token_out: Address,
        pool: Address,
    ) -> Result<Venue, Error> {
        admin(&env).require_auth();
        bump(&env);
        if token_in == token_out {
            return Err(Error::InvalidPath);
        }
        let tokens = AquariusPoolClient::new(&env, &pool).get_tokens();
        let in_idx = tokens
            .first_index_of(&token_in)
            .ok_or(Error::TokenNotInPool)?;
        let out_idx = tokens
            .first_index_of(&token_out)
            .ok_or(Error::TokenNotInPool)?;
        let v = Venue {
            pool: pool.clone(),
            in_idx,
            out_idx,
        };
        let k = Key::Venue(token_in.clone(), token_out.clone());
        env.storage().persistent().set(&k, &v);
        env.storage()
            .persistent()
            .extend_ttl(&k, PERSIST_THRESHOLD, PERSIST_BUMP);
        VenueSet {
            token_in,
            token_out,
            pool: Some(pool),
        }
        .publish(&env);
        Ok(v)
    }

    /// Admin (Timelock).
    pub fn remove_venue(env: Env, token_in: Address, token_out: Address) {
        admin(&env).require_auth();
        bump(&env);
        env.storage()
            .persistent()
            .remove(&Key::Venue(token_in.clone(), token_out.clone()));
        VenueSet {
            token_in,
            token_out,
            pool: None,
        }
        .publish(&env);
    }

    /// Admin (Timelock): hand admin to a new account.
    pub fn set_admin(env: Env, new_admin: Address) {
        admin(&env).require_auth();
        env.storage().instance().set(&Key::Admin, &new_admin);
        bump(&env);
    }

    pub fn admin(env: Env) -> Address {
        admin(&env)
    }

    pub fn venue(env: Env, token_in: Address, token_out: Address) -> Option<Venue> {
        load_venue(&env, &token_in, &token_out).ok()
    }

    /// Soroswap interface. The "pair" the executor transfers collateral to is this contract.
    pub fn router_pair_for(env: Env, token_a: Address, token_b: Address) -> Result<Address, Error> {
        load_venue(&env, &token_a, &token_b)?;
        Ok(env.current_contract_address())
    }

    /// Soroswap interface: Aquarius quote for `amount_in` along `[token_in, token_out]`.
    pub fn router_get_amounts_out(
        env: Env,
        amount_in: i128,
        path: Vec<Address>,
    ) -> Result<Vec<i128>, Error> {
        let (token_in, token_out) = pair_of(&path)?;
        if amount_in <= 0 {
            return Err(Error::InvalidAmount);
        }
        let v = load_venue(&env, &token_in, &token_out)?;
        let out = AquariusPoolClient::new(&env, &v.pool).estimate_swap(
            &v.in_idx,
            &v.out_idx,
            &(amount_in as u128),
        );
        let out = i128::try_from(out).map_err(|_| Error::InvalidAmount)?;
        Ok(vec![&env, amount_in, out])
    }

    /// Soroswap interface. Pulls `amount_in` of `path[0]` from `to` (which must authorize it),
    /// swaps on Aquarius and sends every unit of `path[1]` received to `to`.
    pub fn swap_exact_tokens_for_tokens(
        env: Env,
        amount_in: i128,
        amount_out_min: i128,
        path: Vec<Address>,
        to: Address,
        deadline: u64,
    ) -> Result<Vec<i128>, Error> {
        to.require_auth();
        bump(&env);
        let (token_in, token_out) = pair_of(&path)?;
        if amount_in <= 0 || amount_out_min < 0 {
            return Err(Error::InvalidAmount);
        }
        if deadline < env.ledger().timestamp() {
            return Err(Error::Expired);
        }
        let v = load_venue(&env, &token_in, &token_out)?;
        let me = env.current_contract_address();
        let tin = token::TokenClient::new(&env, &token_in);
        let tout = token::TokenClient::new(&env, &token_out);

        tin.transfer(&to, &me, &amount_in);
        let out_before = tout.balance(&me);

        // Aquarius pulls the input from inside its own call: authorize exactly that transfer.
        env.authorize_as_current_contract(vec![
            &env,
            InvokerContractAuthEntry::Contract(SubContractInvocation {
                context: ContractContext {
                    contract: token_in.clone(),
                    fn_name: Symbol::new(&env, "transfer"),
                    args: (me.clone(), v.pool.clone(), amount_in).into_val(&env),
                },
                sub_invocations: Vec::new(&env),
            }),
        ]);
        AquariusPoolClient::new(&env, &v.pool).swap(
            &me,
            &v.in_idx,
            &v.out_idx,
            &(amount_in as u128),
            &(amount_out_min as u128),
        );

        // Trust the balance, not the return value.
        let out = tout.balance(&me) - out_before;
        if out < amount_out_min {
            return Err(Error::InsufficientOutput);
        }
        if out > 0 {
            tout.transfer(&me, &to, &out);
        }
        Swapped {
            to,
            token_in,
            token_out,
            amount_in,
            amount_out: out,
        }
        .publish(&env);
        Ok(vec![&env, amount_in, out])
    }
}

fn pair_of(path: &Vec<Address>) -> Result<(Address, Address), Error> {
    if path.len() != 2 {
        return Err(Error::InvalidPath);
    }
    let a = path.get_unchecked(0);
    let b = path.get_unchecked(1);
    if a == b {
        return Err(Error::InvalidPath);
    }
    Ok((a, b))
}
