#![no_std]
//! Testnet-only fixed-rate router. **Never deployed to mainnet; out of audit scope.**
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
    contract, contracterror, contractimpl, symbol_short, token, Address, Env, Symbol, Vec,
};

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    BadInput = 1,
    InsufficientOutputAmount = 2,
    NoRate = 3,
}

const ADMIN: Symbol = symbol_short!("admin");
const RATE: Symbol = symbol_short!("rate");
const TTL_THRESHOLD: u32 = 17_280 * 7;
const TTL_BUMP: u32 = 17_280 * 30;

fn admin(env: &Env) -> Address {
    env.storage().instance().get(&ADMIN).unwrap()
}

fn bump(env: &Env) {
    env.storage().instance().extend_ttl(TTL_THRESHOLD, TTL_BUMP);
}

#[contract]
pub struct MockRouter;

#[contractimpl]
impl MockRouter {
    pub fn __constructor(env: Env, admin: Address) {
        env.storage().instance().set(&ADMIN, &admin);
    }

    /// Admin: `out = amount_in · num / den` for every swap.
    pub fn set_rate(env: Env, num: i128, den: i128) -> Result<(), Error> {
        admin(&env).require_auth();
        if num <= 0 || den <= 0 {
            return Err(Error::BadInput);
        }
        bump(&env);
        env.storage().instance().set(&RATE, &(num, den));
        Ok(())
    }

    /// The router is its own pair.
    pub fn router_pair_for(env: Env, _token_a: Address, _token_b: Address) -> Address {
        env.current_contract_address()
    }

    pub fn swap_exact_tokens_for_tokens(
        env: Env,
        amount_in: i128,
        amount_out_min: i128,
        path: Vec<Address>,
        to: Address,
        _deadline: u64,
    ) -> Result<Vec<i128>, Error> {
        to.require_auth();
        if amount_in <= 0 || path.len() != 2 {
            return Err(Error::BadInput);
        }
        let (n, d): (i128, i128) = env.storage().instance().get(&RATE).ok_or(Error::NoRate)?;
        let out = amount_in
            .checked_mul(n)
            .map(|x| x / d)
            .ok_or(Error::BadInput)?;
        if out < amount_out_min {
            return Err(Error::InsufficientOutputAmount);
        }
        let me = env.current_contract_address();
        token::TokenClient::new(&env, &path.get_unchecked(0)).transfer(&to, &me, &amount_in);
        token::TokenClient::new(&env, &path.get_unchecked(1)).transfer(&me, &to, &out);
        Ok(Vec::from_array(&env, [amount_in, out]))
    }
}

#[cfg(test)]
mod test {
    extern crate std;
    use super::*;
    use soroban_sdk::{testutils::Address as _, token::StellarAssetClient, vec};

    #[test]
    fn swaps_at_the_admin_rate() {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let x = env
            .register_stellar_asset_contract_v2(admin.clone())
            .address();
        let u = env
            .register_stellar_asset_contract_v2(admin.clone())
            .address();
        let r = MockRouterClient::new(&env, &env.register(MockRouter, (admin.clone(),)));
        r.set_rate(&12, &100);
        StellarAssetClient::new(&env, &u).mint(&r.address, &1_000);
        let user = Address::generate(&env);
        StellarAssetClient::new(&env, &x).mint(&user, &1_000);
        let path = vec![&env, x.clone(), u.clone()];
        assert_eq!(
            r.try_swap_exact_tokens_for_tokens(&1_000, &121, &path, &user, &0),
            Err(Ok(Error::InsufficientOutputAmount))
        );
        r.swap_exact_tokens_for_tokens(&1_000, &120, &path, &user, &0);
        assert_eq!(token::TokenClient::new(&env, &u).balance(&user), 120);
        env.set_auths(&[]);
        assert!(r.try_set_rate(&1, &1).is_err());
    }
}
