#![no_std]
//! Testnet-only settable SEP-40 oracle. **Never deployed to mainnet; out of audit scope.**
//!
//! A testnet liquidation needs prices we can move. Blend's own testnet oracle is admin-owned,
//! so the testnet deployment runs its own Blend v2.0.0 instance (the vendored WASM in
//! `harness/blend/wasm`) against these:
//!
//! - [`MockOracle`]: SEP-40 `lastprice` / `decimals`, read by Blend, the Nectar circuit breaker
//!   and the executor. Only the admin can set prices; each price is stamped with the ledger time.
//! - [`MockRouter`]: Soroswap-compatible `router_pair_for` / `swap_exact_tokens_for_tokens`
//!   at an admin-set rate, paid from its own balance. As in soroswap/core, it calls
//!   `to.require_auth()` and pulls `amount_in` from `to` inside the call.

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, symbol_short, Address, Env, Symbol,
};

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Asset {
    Stellar(Address),
    Other(Symbol),
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PriceData {
    pub price: i128,
    pub timestamp: u64,
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    BadInput = 1,
}

const ADMIN: Symbol = symbol_short!("admin");
const TTL_THRESHOLD: u32 = 17_280 * 7;
const TTL_BUMP: u32 = 17_280 * 30;

fn admin(env: &Env) -> Address {
    env.storage().instance().get(&ADMIN).unwrap()
}

fn bump(env: &Env) {
    env.storage().instance().extend_ttl(TTL_THRESHOLD, TTL_BUMP);
}

#[contract]
pub struct MockOracle;

#[contractimpl]
impl MockOracle {
    pub fn __constructor(env: Env, admin: Address) {
        env.storage().instance().set(&ADMIN, &admin);
    }

    /// Admin: set `asset`'s price (7 decimals), stamped with the current ledger time.
    pub fn set_price(env: Env, asset: Asset, price: i128) -> Result<(), Error> {
        admin(&env).require_auth();
        if price <= 0 {
            return Err(Error::BadInput);
        }
        bump(&env);
        let pd = PriceData {
            price,
            timestamp: env.ledger().timestamp(),
        };
        env.storage().persistent().set(&asset, &pd);
        env.storage()
            .persistent()
            .extend_ttl(&asset, TTL_THRESHOLD, TTL_BUMP);
        Ok(())
    }

    pub fn lastprice(env: Env, asset: Asset) -> Option<PriceData> {
        env.storage().persistent().get(&asset)
    }

    pub fn decimals(_env: Env) -> u32 {
        7
    }

    pub fn resolution(_env: Env) -> u32 {
        300
    }
}

#[cfg(test)]
mod test {
    extern crate std;
    use super::*;
    use soroban_sdk::testutils::Address as _;

    #[test]
    fn prices_are_admin_set() {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let o = MockOracleClient::new(&env, &env.register(MockOracle, (admin.clone(),)));
        let a = Asset::Other(symbol_short!("XLM"));
        assert_eq!(o.lastprice(&a), None);
        o.set_price(&a, &1_200_000);
        assert_eq!(env.auths()[0].0, admin);
        assert_eq!(o.lastprice(&a).unwrap().price, 1_200_000);
        assert_eq!(o.try_set_price(&a, &0), Err(Ok(Error::BadInput)));
        env.set_auths(&[]);
        assert!(o.try_set_price(&a, &1).is_err());
    }
}
