#![cfg(test)]
extern crate std;

use super::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::{StellarAssetClient, TokenClient},
    xdr::ToXdr,
    Address, Env, Symbol,
};

const U: i128 = 10_000_000; // 1 unit at 7 decimals

mod mocks {
    use crate::{OracleAsset, Positions, PriceData, Request};
    use soroban_sdk::{contract, contractimpl, symbol_short, token, Address, Bytes, Env, Map, Vec};

    /// Stands in for NectarPool: funds the executor and calls run, so the pool's auth is real
    /// (direct invoker), with no mocked signatures.
    #[contract]
    pub struct MockPool;
    #[contractimpl]
    impl MockPool {
        pub fn call(env: Env, usdc: Address, executor: Address, amount: i128, params: Bytes) {
            let me = env.current_contract_address();
            token::TokenClient::new(&env, &usdc).transfer(&me, &executor, &amount);
            crate::BlendLiquidationExecutorClient::new(&env, &executor)
                .run(&me, &1, &amount, &params);
        }
    }

    /// Blend-like user-liquidation: an auction gives the filler `pct`% of `lot` collateral and
    /// `bid` USDC liability; repay is pulled with transfer_from and over-repay refunded; the
    /// collateral withdrawal is capped at the position; liabilities must be zero at the end.
    #[contract]
    pub struct MockBlend;
    #[contractimpl]
    impl MockBlend {
        pub fn __constructor(env: Env, usdc: Address) {
            env.storage().instance().set(&symbol_short!("usdc"), &usdc);
        }
        pub fn set_auction(env: Env, user: Address, collateral: Address, lot: i128, bid: i128) {
            env.storage()
                .persistent()
                .set(&user, &(collateral, lot, bid));
        }
        pub fn submit_with_allowance(
            env: Env,
            from: Address,
            spender: Address,
            to: Address,
            requests: Vec<Request>,
        ) -> Positions {
            spender.require_auth();
            let usdc: Address = env
                .storage()
                .instance()
                .get(&symbol_short!("usdc"))
                .unwrap();
            let me = env.current_contract_address();
            let mut coll: Map<Address, i128> = Map::new(&env);
            let mut liab: i128 = 0;
            for r in requests.iter() {
                match r.request_type {
                    6 => {
                        let (c, lot, bid): (Address, i128, i128) = env
                            .storage()
                            .persistent()
                            .get(&r.address)
                            .expect("no auction");
                        coll.set(c.clone(), coll.get(c).unwrap_or(0) + lot * r.amount / 100);
                        liab += bid * r.amount / 100;
                    }
                    5 => {
                        assert_eq!(r.address, usdc);
                        token::TokenClient::new(&env, &usdc)
                            .transfer_from(&me, &spender, &me, &r.amount);
                        if r.amount > liab {
                            token::TokenClient::new(&env, &usdc).transfer(
                                &me,
                                &to,
                                &(r.amount - liab),
                            );
                            liab = 0;
                        } else {
                            liab -= r.amount;
                        }
                    }
                    3 => {
                        let have = coll.get(r.address.clone()).unwrap_or(0);
                        let out = r.amount.min(have);
                        coll.set(r.address.clone(), have - out);
                        token::TokenClient::new(&env, &r.address).transfer(&me, &to, &out);
                    }
                    _ => panic!("unsupported"),
                }
            }
            assert!(liab == 0, "health check: unpaid liability");
            let _ = from;
            Positions {
                liabilities: Map::new(&env),
                collateral: Map::new(&env),
                supply: Map::new(&env),
            }
        }
    }

    /// Soroswap-like router that is also its own pair: `to.require_auth()`, then moves the
    /// input with `token.transfer(to, pair, amount_in)` from inside its call, like the real one.
    #[contract]
    pub struct MockRouter;
    #[contractimpl]
    impl MockRouter {
        /// Output per input unit = num / den.
        pub fn set_rate(env: Env, num: i128, den: i128) {
            env.storage()
                .instance()
                .set(&symbol_short!("rate"), &(num, den));
        }
        pub fn router_pair_for(env: Env, _a: Address, _b: Address) -> Address {
            env.current_contract_address()
        }
        pub fn swap_exact_tokens_for_tokens(
            env: Env,
            amount_in: i128,
            amount_out_min: i128,
            path: Vec<Address>,
            to: Address,
            deadline: u64,
        ) -> Vec<i128> {
            to.require_auth();
            assert!(env.ledger().timestamp() <= deadline, "expired");
            let (num, den): (i128, i128) = env
                .storage()
                .instance()
                .get(&symbol_short!("rate"))
                .unwrap();
            let out = amount_in * num / den;
            assert!(out >= amount_out_min, "InsufficientOutputAmount");
            let me = env.current_contract_address();
            token::TokenClient::new(&env, &path.get(0).unwrap()).transfer(&to, &me, &amount_in);
            token::TokenClient::new(&env, &path.get(1).unwrap()).transfer(&me, &to, &out);
            Vec::from_array(&env, [amount_in, out])
        }
    }

    #[contract]
    pub struct MockReflector;
    #[contractimpl]
    impl MockReflector {
        pub fn set(env: Env, asset: OracleAsset, price: i128, timestamp: u64) {
            env.storage()
                .persistent()
                .set(&asset, &PriceData { price, timestamp });
        }
        pub fn lastprice(env: Env, asset: OracleAsset) -> Option<PriceData> {
            env.storage().persistent().get(&asset)
        }
        pub fn decimals(_env: Env) -> u32 {
            14
        }
    }
}

struct T<'a> {
    env: Env,
    ex: BlendLiquidationExecutorClient<'a>,
    pool: mocks::MockPoolClient<'a>,
    blend: mocks::MockBlendClient<'a>,
    router: mocks::MockRouterClient<'a>,
    oracle: mocks::MockReflectorClient<'a>,
    usdc: TokenClient<'a>,
    xlm: TokenClient<'a>,
    xlm_asset: OracleAsset,
    user: Address,
}

fn setup<'a>() -> T<'a> {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_800_000_000);
    let usdc = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let xlm = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let pool = env.register(mocks::MockPool, ());
    let blend = env.register(mocks::MockBlend, (usdc.clone(),));
    let router = env.register(mocks::MockRouter, ());
    let oracle = env.register(mocks::MockReflector, ());
    let ex = env.register(
        BlendLiquidationExecutor,
        (Config {
            pool: pool.clone(),
            usdc: usdc.clone(),
            admin: Address::generate(&env),
            reflector: oracle.clone(),
            blend_pools: vec![&env, blend.clone()],
        },),
    );
    let t = T {
        ex: BlendLiquidationExecutorClient::new(&env, &ex),
        pool: mocks::MockPoolClient::new(&env, &pool),
        blend: mocks::MockBlendClient::new(&env, &blend),
        router: mocks::MockRouterClient::new(&env, &router),
        oracle: mocks::MockReflectorClient::new(&env, &oracle),
        usdc: TokenClient::new(&env, &usdc),
        xlm: TokenClient::new(&env, &xlm),
        xlm_asset: OracleAsset::Other(Symbol::new(&env, "XLM")),
        user: Address::generate(&env),
        env,
    };
    StellarAssetClient::new(&t.env, &usdc).mint(&t.pool.address, &(100_000 * U));
    StellarAssetClient::new(&t.env, &usdc).mint(&t.router.address, &(100_000 * U));
    StellarAssetClient::new(&t.env, &xlm).mint(&t.blend.address, &(1_000_000 * U));
    // Liquidatee: 10,000 XLM lot for a 1,000 USDC bid.
    t.blend
        .set_auction(&t.user, &xlm, &(10_000 * U), &(1_000 * U));
    // XLM = 0.12 USD (14 decimals), router pays 0.119.
    t.oracle.set(
        &t.xlm_asset,
        &12_000_000_000_000,
        &t.env.ledger().timestamp(),
    );
    t.router.set_rate(&119, &1_000);
    t.ex.set_route(
        &xlm,
        &Route {
            router: router.clone(),
            oracle_asset: t.xlm_asset.clone(),
            max_slippage_bps: 200,
            max_staleness_secs: 600,
        },
    );
    t
}

impl T<'_> {
    fn params(&self, pct: u32, repay: i128) -> Bytes {
        FillParams {
            blend_pool: self.blend.address.clone(),
            user: self.user.clone(),
            fill_pct: pct,
            collateral: self.xlm.address.clone(),
            repay,
            deadline: self.env.ledger().timestamp() + 60,
        }
        .to_xdr(&self.env)
    }
    fn run(&self, amount: i128, params: &Bytes) -> bool {
        self.pool
            .try_call(&self.usdc.address, &self.ex.address, &amount, params)
            .is_ok()
    }
}

#[test]
fn full_fill_sells_collateral_and_returns_everything_with_real_auth() {
    let t = setup();
    let before = t.usdc.balance(&t.pool.address);
    t.env.set_auths(&[]); // no mocked signatures from here on
                          // Draw 1,010 and over-repay by 10: Blend refunds the excess.
    t.pool.call(
        &t.usdc.address,
        &t.ex.address,
        &(1_010 * U),
        &t.params(100, 1_010 * U),
    );
    // 10,000 XLM × 0.119 = 1,190 from the swap, + 10 refund − 1,010 drawn.
    assert_eq!(t.usdc.balance(&t.pool.address), before + 190 * U);
    assert_eq!(t.usdc.balance(&t.ex.address), 0, "executor keeps nothing");
    assert_eq!(t.xlm.balance(&t.ex.address), 0);
}

#[test]
fn partial_fill_scales_lot_and_bid() {
    let t = setup();
    let before = t.usdc.balance(&t.pool.address);
    assert!(t.run(500 * U, &t.params(50, 500 * U)));
    assert_eq!(t.usdc.balance(&t.pool.address), before + 95 * U);
}

#[test]
fn swap_below_oracle_floor_reverts() {
    let t = setup();
    // Floor = 10,000 × 0.12 × 98% = 1,176. Router paying 0.1175 → 1,175: too low.
    t.router.set_rate(&1_175, &10_000);
    let before = t.usdc.balance(&t.pool.address);
    assert!(!t.run(1_000 * U, &t.params(100, 1_000 * U)));
    assert_eq!(t.usdc.balance(&t.pool.address), before);
    // At exactly the floor it goes through.
    t.router.set_rate(&1_176, &10_000);
    assert!(t.run(1_000 * U, &t.params(100, 1_000 * U)));
}

#[test]
fn stale_or_missing_oracle_reverts() {
    let t = setup();
    t.env
        .ledger()
        .set_timestamp(t.env.ledger().timestamp() + 601);
    assert!(!t.run(1_000 * U, &t.params(100, 1_000 * U)));
    t.oracle.set(&t.xlm_asset, &0, &t.env.ledger().timestamp());
    assert!(!t.run(1_000 * U, &t.params(100, 1_000 * U)));
}

#[test]
fn unpaid_liability_reverts_in_blend() {
    let t = setup();
    // Repaying less than the inherited 1,000 liability fails Blend's health check.
    assert!(!t.run(1_000 * U, &t.params(100, 999 * U)));
}

#[test]
fn only_allow_listed_pools_and_routed_collateral() {
    let t = setup();
    let mut p = FillParams {
        blend_pool: Address::generate(&t.env),
        user: t.user.clone(),
        fill_pct: 100,
        collateral: t.xlm.address.clone(),
        repay: 1_000 * U,
        deadline: t.env.ledger().timestamp() + 60,
    };
    assert!(!t.run(1_000 * U, &p.clone().to_xdr(&t.env)));
    p.blend_pool = t.blend.address.clone();
    p.collateral = Address::generate(&t.env);
    assert!(!t.run(1_000 * U, &p.to_xdr(&t.env)));
}

#[test]
fn bad_params_rejected() {
    let t = setup();
    assert!(!t.run(1_000 * U, &t.params(0, 1_000 * U)));
    assert!(!t.run(1_000 * U, &t.params(101, 1_000 * U)));
    assert!(
        !t.run(1_000 * U, &t.params(100, 1_001 * U)),
        "repay above draw"
    );
    assert!(
        !t.run(1_000 * U, &Bytes::from_array(&t.env, &[1, 2, 3])),
        "garbage params"
    );
    let ex = FillParams {
        blend_pool: t.blend.address.clone(),
        user: t.user.clone(),
        fill_pct: 100,
        collateral: t.xlm.address.clone(),
        repay: 1_000 * U,
        deadline: t.env.ledger().timestamp() - 1,
    };
    assert!(!t.run(1_000 * U, &ex.to_xdr(&t.env)), "expired deadline");
}

#[test]
fn only_the_pool_can_run() {
    let t = setup();
    let p = t.params(100, 1_000 * U);
    let impostor = Address::generate(&t.env);
    assert_eq!(
        t.ex.try_run(&impostor, &1, &(1_000 * U), &p),
        Err(Ok(Error::InvalidConfig))
    );
    t.env.set_auths(&[]);
    assert!(
        t.ex.try_run(&t.pool.address, &1, &(1_000 * U), &p).is_err(),
        "no pool auth"
    );
}

#[test]
fn route_and_pool_admin_bounds() {
    let t = setup();
    let r = Route {
        router: t.router.address.clone(),
        oracle_asset: t.xlm_asset.clone(),
        max_slippage_bps: 1_001,
        max_staleness_secs: 600,
    };
    assert_eq!(
        t.ex.try_set_route(&t.xlm.address, &r),
        Err(Ok(Error::InvalidConfig))
    );
    let mut many = Vec::new(&t.env);
    for _ in 0..9 {
        many.push_back(Address::generate(&t.env));
    }
    assert_eq!(
        t.ex.try_set_blend_pools(&many),
        Err(Ok(Error::InvalidConfig))
    );
    t.ex.remove_route(&t.xlm.address);
    assert_eq!(t.ex.try_route(&t.xlm.address), Err(Ok(Error::NoRoute)));
    t.env.set_auths(&[]);
    assert!(t.ex.try_remove_route(&t.xlm.address).is_err(), "admin only");
}

#[test]
fn admin_rotation_is_admin_only() {
    let t = setup();
    let old = t.ex.config().admin;
    let a = Address::generate(&t.env);
    t.ex.set_admin(&a);
    assert_eq!(t.env.auths()[0].0, old);
    t.ex.remove_route(&t.xlm.address);
    assert_eq!(t.env.auths()[0].0, a);
    t.env.set_auths(&[]);
    assert!(t.ex.try_set_admin(&old).is_err());
}

// ------------------------------------------------------------------ pre-beta hardening (docs/PREBETA-REVIEW.md)

impl T<'_> {
    /// Call `run` directly as the pool (auth mocked) after funding the executor, so the exact
    /// error code is visible (the MockPool path only reports success/failure).
    fn run_direct(&self, amount: i128, p: &FillParams) -> Result<(), Error> {
        StellarAssetClient::new(&self.env, &self.usdc.address).mint(&self.ex.address, &amount);
        match self.ex.try_run(
            &self.pool.address,
            &1,
            &amount,
            &p.clone().to_xdr(&self.env),
        ) {
            Ok(Ok(())) => Ok(()),
            Err(Ok(e)) => Err(e),
            o => panic!("{o:?}"),
        }
    }
    fn fill(&self) -> FillParams {
        FillParams {
            blend_pool: self.blend.address.clone(),
            user: self.user.clone(),
            fill_pct: 100,
            collateral: self.xlm.address.clone(),
            repay: 1_000 * U,
            deadline: self.env.ledger().timestamp() + 60,
        }
    }
}

#[test]
fn run_error_codes_are_exact() {
    let t = setup();
    let mut p = t.fill();
    p.fill_pct = 0;
    assert_eq!(t.run_direct(1_000 * U, &p), Err(Error::InvalidParams));
    p.fill_pct = 101;
    assert_eq!(t.run_direct(1_000 * U, &p), Err(Error::InvalidParams));
    let mut p = t.fill();
    p.repay = 0;
    assert_eq!(t.run_direct(1_000 * U, &p), Err(Error::InvalidParams));
    p.repay = 1_000 * U + 1;
    assert_eq!(t.run_direct(1_000 * U, &p), Err(Error::InvalidParams));
    let mut p = t.fill();
    p.deadline = t.env.ledger().timestamp() - 1;
    assert_eq!(t.run_direct(1_000 * U, &p), Err(Error::InvalidParams));
    let garbage = soroban_sdk::Bytes::from_array(&t.env, &[0, 1, 2]);
    // Malformed XDR traps in the host before `map_err` can turn it into InvalidParams; the run
    // still reverts, only the error code differs from the one the code intends.
    assert!(matches!(
        t.ex.try_run(&t.pool.address, &1, &U, &garbage),
        Err(Err(_))
    ));
    let mut p = t.fill();
    p.blend_pool = Address::generate(&t.env);
    assert_eq!(t.run_direct(1_000 * U, &p), Err(Error::PoolNotAllowed));
    let mut p = t.fill();
    p.collateral = Address::generate(&t.env);
    assert_eq!(t.run_direct(1_000 * U, &p), Err(Error::NoRoute));
}

#[test]
fn oracle_failures_are_exact_after_the_fill() {
    let t = setup();
    t.env
        .ledger()
        .set_timestamp(t.env.ledger().timestamp() + 601);
    let p = t.fill();
    assert_eq!(t.run_direct(1_000 * U, &p), Err(Error::OracleUnavailable));
    t.oracle.set(&t.xlm_asset, &-1, &t.env.ledger().timestamp());
    assert_eq!(
        t.run_direct(1_000 * U, &t.fill()),
        Err(Error::OracleUnavailable)
    );
    // A price large enough to overflow qty × price × (1 − slippage) fails closed.
    t.oracle
        .set(&t.xlm_asset, &10i128.pow(28), &t.env.ledger().timestamp());
    assert_eq!(t.run_direct(1_000 * U, &t.fill()), Err(Error::MathOverflow));
}

#[test]
fn route_staleness_bounds() {
    let t = setup();
    let mut r = Route {
        router: t.router.address.clone(),
        oracle_asset: t.xlm_asset.clone(),
        max_slippage_bps: 1_000,
        max_staleness_secs: 0,
    };
    assert_eq!(
        t.ex.try_set_route(&t.xlm.address, &r),
        Err(Ok(Error::InvalidConfig))
    );
    r.max_staleness_secs = 3_601;
    assert_eq!(
        t.ex.try_set_route(&t.xlm.address, &r),
        Err(Ok(Error::InvalidConfig))
    );
    r.max_staleness_secs = 3_600;
    t.ex.set_route(&t.xlm.address, &r); // ceilings accepted
    let mut eight = Vec::new(&t.env);
    for _ in 0..8 {
        eight.push_back(Address::generate(&t.env));
    }
    t.ex.set_blend_pools(&eight);
}

#[test]
fn donated_usdc_is_swept_to_the_pool_as_profit() {
    // The executor returns its whole USDC balance, so USDC sent to it between runs shows up in
    // the next run as execution profit (operator earns keeper_bps of it). Gift only; documented.
    let t = setup();
    let donor = Address::generate(&t.env);
    StellarAssetClient::new(&t.env, &t.usdc.address).mint(&donor, &(5 * U));
    t.usdc.transfer(&donor, &t.ex.address, &(5 * U));
    let before = t.usdc.balance(&t.pool.address);
    assert!(t.run(1_000 * U, &t.params(100, 1_000 * U)));
    assert_eq!(t.usdc.balance(&t.pool.address), before + 190 * U + 5 * U);
}

/// PB-02 (executor side). `run` ignores `line_id`: nothing binds `FillParams.collateral` or
/// `FillParams.blend_pool` to the line's `collateral`/`market`. With `collateral = USDC` the
/// route and the Reflector floor are skipped entirely, and the auction lot's real collateral
/// is left in the executor's Blend position. Here the oracle is stale (a routed collateral
/// would revert) yet the run succeeds.
#[test]
#[ignore = "PB-02 (low): executor does not bind FillParams to the line; collateral=USDC skips the oracle floor"]
fn pb02_run_refuses_collateral_without_a_route() {
    let t = setup();
    // XLM price stale.
    t.env
        .ledger()
        .set_timestamp(t.env.ledger().timestamp() + 3_601);
    // A USDC-collateral auction (lot 1,010 USDC for a 1,000 USDC bid).
    let u2 = Address::generate(&t.env);
    StellarAssetClient::new(&t.env, &t.usdc.address).mint(&t.blend.address, &(2_000 * U));
    t.blend
        .set_auction(&u2, &t.usdc.address, &(1_010 * U), &(1_000 * U));
    let mut p = t.fill();
    p.user = u2;
    p.collateral = t.usdc.address.clone();
    assert_eq!(
        t.run_direct(1_000 * U, &p),
        Err(Error::NoRoute),
        "no route and no oracle check for collateral = USDC"
    );
}

/// PB-08 (executor side): route and pool-list changes publish no event.
#[test]
#[ignore = "PB-08 (info): executor set_route/remove_route/set_blend_pools emit no event"]
fn pb08_set_route_emits_an_event() {
    use soroban_sdk::testutils::Events as _;
    let t = setup();
    t.ex.set_route(
        &t.xlm.address,
        &Route {
            router: t.router.address.clone(),
            oracle_asset: t.xlm_asset.clone(),
            max_slippage_bps: 100,
            max_staleness_secs: 600,
        },
    );
    let n = t
        .env
        .events()
        .all()
        .filter_by_contract(&t.ex.address)
        .events()
        .len();
    assert!(n >= 1, "set_route published {n} events");
}
