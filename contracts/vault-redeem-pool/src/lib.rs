#![no_std]
//! VaultRedeemPool: the Aquarius pool interface over a SEP-56-style vault's `redeem`
//! (contracts #57).
//!
//! AquariusRouterShim swaps through anything that speaks the Aquarius pool interface. This
//! contract makes "redeem vault shares for the underlying asset" look like a one-way pool
//! `[shares, asset]`, so the frozen executor can exit vault-share collateral (Templar Precept's
//! earnUSDC) through the shim with no change to either contract:
//!
//! `swap(user, 0, 1, shares, out_min)`: pull `shares` from `user` (the shim, which
//! pre-authorizes exactly that transfer), call `vault.redeem(shares, user, me, me)` so the asset
//! goes straight to `user`, and require that `user`'s asset balance rose by at least `out_min`.
//!
//! Stateless apart from the two immutable addresses. No admin, not upgradeable. It holds shares
//! only inside one call.

use soroban_sdk::{
    contract, contractclient, contracterror, contractimpl, contracttype, panic_with_error, token,
    vec, Address, Env, Vec,
};

#[cfg(test)]
mod test;

const DAY_LEDGERS: u32 = 17_280;
const INSTANCE_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const INSTANCE_BUMP: u32 = 120 * DAY_LEDGERS;

/// The vault calls this contract makes (SEP-56 / OpenZeppelin fungible vault shape, as deployed
/// for earnUSDC: `redeem` needs only the operator's auth when operator == owner).
#[allow(dead_code)]
#[contractclient(name = "VaultClient")]
pub trait Vault {
    fn query_asset(env: Env) -> Address;
    fn preview_redeem(env: Env, shares: i128) -> i128;
    fn redeem(env: Env, shares: i128, receiver: Address, owner: Address, operator: Address)
        -> i128;
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    /// Only shares → asset (indices 0 → 1) is supported.
    OneWayOnly = 1,
    /// Amount is zero or does not fit in i128.
    InvalidAmount = 2,
    /// The receiver got less than out_min.
    InsufficientOutput = 3,
}

#[contracttype]
#[derive(Clone)]
enum Key {
    Vault,
    Asset,
}

fn get(env: &Env, k: Key) -> Address {
    env.storage().instance().get(&k).unwrap()
}

fn amount(env: &Env, a: u128) -> i128 {
    match i128::try_from(a) {
        Ok(v) if v > 0 => v,
        _ => panic_with_error!(env, Error::InvalidAmount),
    }
}

fn one_way(env: &Env, in_idx: u32, out_idx: u32) {
    if in_idx != 0 || out_idx != 1 {
        panic_with_error!(env, Error::OneWayOnly);
    }
}

#[contract]
pub struct VaultRedeemPool;

#[contractimpl]
impl VaultRedeemPool {
    /// `vault` is the share token; its `query_asset()` is read once and stored.
    pub fn __constructor(env: Env, vault: Address) {
        let asset = VaultClient::new(&env, &vault).query_asset();
        env.storage().instance().set(&Key::Vault, &vault);
        env.storage().instance().set(&Key::Asset, &asset);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_THRESHOLD, INSTANCE_BUMP);
    }

    /// `[shares, asset]`, the order AquariusRouterShim reads indices from.
    pub fn get_tokens(env: Env) -> Vec<Address> {
        vec![&env, get(&env, Key::Vault), get(&env, Key::Asset)]
    }

    pub fn estimate_swap(env: Env, in_idx: u32, out_idx: u32, in_amount: u128) -> u128 {
        one_way(&env, in_idx, out_idx);
        let out =
            VaultClient::new(&env, &get(&env, Key::Vault)).preview_redeem(&amount(&env, in_amount));
        out.max(0) as u128
    }

    pub fn swap(
        env: Env,
        user: Address,
        in_idx: u32,
        out_idx: u32,
        in_amount: u128,
        out_min: u128,
    ) -> u128 {
        user.require_auth();
        one_way(&env, in_idx, out_idx);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_THRESHOLD, INSTANCE_BUMP);
        let shares = amount(&env, in_amount);
        let min = i128::try_from(out_min)
            .unwrap_or_else(|_| panic_with_error!(&env, Error::InvalidAmount));
        let vault = get(&env, Key::Vault);
        let asset = token::TokenClient::new(&env, &get(&env, Key::Asset));
        let me = env.current_contract_address();

        token::TokenClient::new(&env, &vault).transfer(&user, &me, &shares);
        let before = asset.balance(&user);
        VaultClient::new(&env, &vault).redeem(&shares, &user, &me, &me);
        // Trust the balance, not the vault's return value.
        let out = asset.balance(&user) - before;
        if out < min {
            panic_with_error!(&env, Error::InsufficientOutput);
        }
        out as u128
    }

    pub fn vault(env: Env) -> Address {
        get(&env, Key::Vault)
    }
}
