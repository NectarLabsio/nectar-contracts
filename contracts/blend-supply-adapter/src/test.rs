#![cfg(test)]
extern crate std;

use super::*;
use soroban_sdk::{
    testutils::Address as _,
    token::{StellarAssetClient, TokenClient},
    Address, Env, Map,
};

const USDC: i128 = 10_000_000;

mod mock_blend {
    use crate::{Positions, Request, Reserve, ReserveConfig, ReserveData, SCALAR_12};
    use soroban_sdk::{contract, contractimpl, token, Address, Env, Map, Vec};

    /// Blend-like accounting for one reserve at index 3: b-tokens at `b_rate`, supply via
    /// transfer_from, withdrawals capped at the position and refused at 100% utilization.
    #[contract]
    pub struct MockBlend;

    fn get<T: soroban_sdk::TryFromVal<Env, soroban_sdk::Val>>(env: &Env, k: &str) -> T {
        env.storage()
            .instance()
            .get(&soroban_sdk::Symbol::new(env, k))
            .unwrap()
    }
    fn put<T: soroban_sdk::IntoVal<Env, soroban_sdk::Val>>(env: &Env, k: &str, v: T) {
        env.storage()
            .instance()
            .set(&soroban_sdk::Symbol::new(env, k), &v.into_val(env));
    }

    #[contractimpl]
    impl MockBlend {
        pub fn __constructor(env: Env, usdc: Address) {
            put(&env, "usdc", usdc);
            put(&env, "b_rate", SCALAR_12);
            put(&env, "b_supply", 0i128);
            put(&env, "d_supply", 0i128);
            put(&env, "enabled", true);
        }
        pub fn set_b_rate(env: Env, r: i128) {
            put(&env, "b_rate", r);
        }
        pub fn set_enabled(env: Env, e: bool) {
            put(&env, "enabled", e);
        }
        /// A third party supplies `amount` (b-tokens not tracked per user).
        pub fn external_supply(env: Env, amount: i128) {
            let r: i128 = get(&env, "b_rate");
            let b: i128 = get(&env, "b_supply");
            put(&env, "b_supply", b + amount * SCALAR_12 / r);
        }
        /// A borrower takes `amount` of cash out (d_rate 1.0).
        pub fn borrow(env: Env, to: Address, amount: i128) {
            let d: i128 = get(&env, "d_supply");
            put(&env, "d_supply", d + amount);
            let usdc: Address = get(&env, "usdc");
            token::TokenClient::new(&env, &usdc).transfer(
                &env.current_contract_address(),
                &to,
                &amount,
            );
        }
        pub fn get_reserve(env: Env, asset: Address) -> Reserve {
            Reserve {
                asset,
                config: ReserveConfig {
                    index: 3,
                    decimals: 7,
                    c_factor: 0,
                    l_factor: 0,
                    util: 0,
                    max_util: 9_500_000,
                    r_base: 0,
                    r_one: 0,
                    r_two: 0,
                    r_three: 0,
                    reactivity: 0,
                    supply_cap: i128::MAX,
                    enabled: get(&env, "enabled"),
                },
                data: ReserveData {
                    d_rate: SCALAR_12,
                    b_rate: get(&env, "b_rate"),
                    ir_mod: 0,
                    b_supply: get(&env, "b_supply"),
                    d_supply: get(&env, "d_supply"),
                    backstop_credit: 0,
                    last_time: 0,
                },
                scalar: 10_000_000,
            }
        }
        pub fn get_positions(env: Env, address: Address) -> Positions {
            let supply: Map<u32, i128> = env
                .storage()
                .persistent()
                .get(&address)
                .unwrap_or(Map::new(&env));
            Positions {
                liabilities: Map::new(&env),
                collateral: Map::new(&env),
                supply,
            }
        }
        pub fn submit_with_allowance(
            env: Env,
            from: Address,
            spender: Address,
            to: Address,
            requests: Vec<Request>,
        ) -> Positions {
            spender.require_auth();
            let usdc: Address = get(&env, "usdc");
            let tok = token::TokenClient::new(&env, &usdc);
            let me = env.current_contract_address();
            let rate: i128 = get(&env, "b_rate");
            let mut pos = Self::get_positions(env.clone(), from.clone()).supply;
            let mut cur = pos.get(3).unwrap_or(0);
            for r in requests.iter() {
                let mut b_supply: i128 = get(&env, "b_supply");
                match r.request_type {
                    0 => {
                        tok.transfer_from(&me, &spender, &me, &r.amount);
                        let b = r.amount * SCALAR_12 / rate;
                        cur += b;
                        b_supply += b;
                    }
                    1 => {
                        let mut burn = (r.amount * SCALAR_12 + rate - 1) / rate;
                        let mut out = r.amount;
                        if burn > cur {
                            burn = cur;
                            out = cur * rate / SCALAR_12;
                        }
                        cur -= burn;
                        b_supply -= burn;
                        let d: i128 = get(&env, "d_supply");
                        assert!(d < b_supply * rate / SCALAR_12, "InvalidUtilRate");
                        tok.transfer(&me, &to, &out);
                    }
                    _ => panic!("unsupported"),
                }
                put(&env, "b_supply", b_supply);
            }
            pos.set(3, cur);
            env.storage().persistent().set(&from, &pos);
            Self::get_positions(env, from)
        }
    }
}

struct T<'a> {
    env: Env,
    ad: BlendSupplyAdapterClient<'a>,
    blend: mock_blend::MockBlendClient<'a>,
    usdc: TokenClient<'a>,
    mint: StellarAssetClient<'a>,
    pool: Address,
}

fn setup<'a>() -> T<'a> {
    let env = Env::default();
    env.mock_all_auths();
    let sac = env.register_stellar_asset_contract_v2(Address::generate(&env));
    let blend_id = env.register(mock_blend::MockBlend, (sac.address(),));
    let pool = Address::generate(&env);
    let id = env.register(
        BlendSupplyAdapter,
        (Config {
            pool: pool.clone(),
            blend_pool: blend_id.clone(),
            usdc: sac.address(),
            admin: Address::generate(&env),
            cap: 10_000 * USDC,
            max_util_bps: 9_500,
        },),
    );
    let t = T {
        ad: BlendSupplyAdapterClient::new(&env, &id),
        blend: mock_blend::MockBlendClient::new(&env, &blend_id),
        usdc: TokenClient::new(&env, &sac.address()),
        mint: StellarAssetClient::new(&env, &sac.address()),
        pool,
        env,
    };
    // Other suppliers: 50,000 USDC of existing liquidity.
    t.mint.mint(&t.blend.address, &(50_000 * USDC));
    t.blend.external_supply(&(50_000 * USDC));
    t.mint.mint(&t.pool, &(100_000 * USDC));
    t
}

impl T<'_> {
    /// Pool sends USDC to the adapter, then calls supply (as NectarPool does).
    fn supply(&self, amount: i128) -> Result<i128, Error> {
        self.usdc.transfer(&self.pool, &self.ad.address, &amount);
        match self.ad.try_supply(&amount) {
            Ok(Ok(v)) => Ok(v),
            Err(Ok(e)) => Err(e),
            o => panic!("{o:?}"),
        }
    }
}

#[test]
fn supply_and_full_withdraw_round_trip() {
    let t = setup();
    assert_eq!(t.supply(4_000 * USDC), Ok(4_000 * USDC));
    assert_eq!(t.usdc.balance(&t.ad.address), 0, "all idle USDC supplied");
    assert_eq!(t.ad.total_managed_assets(), 4_000 * USDC);
    let before = t.usdc.balance(&t.pool);
    assert_eq!(t.ad.withdraw_liquid(&t.pool, &(4_000 * USDC)), 4_000 * USDC);
    assert_eq!(t.usdc.balance(&t.pool), before + 4_000 * USDC);
    assert_eq!(t.ad.total_managed_assets(), 0);
}

#[test]
fn interest_accrues_through_b_rate() {
    let t = setup();
    t.supply(10_000 * USDC).unwrap();
    // +3.9% (one year at the observed APR).
    t.blend.set_b_rate(&1_039_000_000_000);
    t.mint.mint(&t.blend.address, &(60_000 * USDC * 39 / 1_000));
    assert_eq!(t.ad.total_managed_assets(), 10_390 * USDC);
    // Over-asking returns the whole position, not more.
    assert_eq!(
        t.ad.withdraw_liquid(&t.pool, &(20_000 * USDC)),
        10_390 * USDC
    );
}

#[test]
fn cap_enforced_on_supply() {
    let t = setup();
    t.supply(9_000 * USDC).unwrap();
    assert_eq!(t.supply(1_000 * USDC + 1), Err(Error::CapExceeded));
}

#[test]
fn utilization_guard_blocks_supply_at_95_percent() {
    let t = setup();
    let borrower = Address::generate(&t.env);
    t.blend.borrow(&borrower, &(47_499 * USDC)); // 94.998%
    assert_eq!(t.ad.utilization_bps(), 9_500, "rounded up");
    assert_eq!(t.supply(USDC), Err(Error::UtilizationTooHigh));
    t.blend.set_b_rate(&1_000_100_000_000);
    // Repayment brings it back under: model with fresh external supply.
    t.mint.mint(&t.blend.address, &(10_000 * USDC));
    t.blend.external_supply(&(10_000 * USDC));
    assert!(t.ad.utilization_bps() < 9_500);
    assert!(t.supply(USDC).is_ok());
}

#[test]
fn withdrawals_bounded_by_blend_liquidity() {
    let t = setup();
    t.supply(10_000 * USDC).unwrap();
    let borrower = Address::generate(&t.env);
    t.blend.borrow(&borrower, &(59_000 * USDC)); // only 1,000 free
    let liquid = t.ad.liquid_assets();
    assert_eq!(liquid, 1_000 * USDC - WITHDRAW_MARGIN);
    // A large request returns what Blend can pay instead of reverting.
    assert_eq!(t.ad.withdraw_liquid(&t.pool, &(10_000 * USDC)), liquid);
    assert_eq!(t.ad.liquid_assets(), 0);
    assert_eq!(t.ad.withdraw_liquid(&t.pool, &USDC), 0);
}

#[test]
fn idle_balance_returned_first() {
    let t = setup();
    t.supply(1_000 * USDC).unwrap();
    t.mint.mint(&t.ad.address, &(5 * USDC)); // stray idle funds
    let before = t.usdc.balance(&t.pool);
    assert_eq!(t.ad.withdraw_liquid(&t.pool, &(3 * USDC)), 3 * USDC);
    assert_eq!(t.usdc.balance(&t.pool), before + 3 * USDC);
    assert_eq!(t.usdc.balance(&t.ad.address), 2 * USDC);
}

#[test]
fn funds_only_go_to_the_pool() {
    let t = setup();
    t.supply(1_000 * USDC).unwrap();
    let thief = Address::generate(&t.env);
    assert_eq!(
        t.ad.try_withdraw_liquid(&thief, &USDC),
        Err(Ok(Error::InvalidConfig))
    );
}

#[test]
fn pool_auth_required() {
    let t = setup();
    t.usdc.transfer(&t.pool, &t.ad.address, &USDC);
    t.env.set_auths(&[]);
    assert!(t.ad.try_supply(&USDC).is_err());
    assert!(t.ad.try_withdraw_liquid(&t.pool, &USDC).is_err());
}

#[test]
fn disabled_reserve_and_bad_amounts() {
    let t = setup();
    assert_eq!(t.supply(0), Err(Error::InvalidAmount));
    t.blend.set_enabled(&false);
    assert_eq!(t.supply(USDC), Err(Error::ReserveDisabled));
    // Asking to supply more than was sent.
    t.blend.set_enabled(&true);
    assert_eq!(
        t.ad.try_supply(&(1_000_000 * USDC)),
        Err(Ok(Error::InsufficientBalance))
    );
}

#[test]
fn limits_admin_only_and_bounded() {
    let t = setup();
    assert_eq!(
        t.ad.try_set_limits(&USDC, &0),
        Err(Ok(Error::InvalidConfig))
    );
    assert_eq!(
        t.ad.try_set_limits(&-1, &9_000),
        Err(Ok(Error::InvalidConfig))
    );
    t.ad.set_limits(&(50_000 * USDC), &9_000);
    assert_eq!(t.env.auths()[0].0, t.ad.config().admin);
    t.env.set_auths(&[]);
    assert!(t.ad.try_set_limits(&USDC, &9_000).is_err());
}

#[test]
fn positions_map_is_keyed_by_reserve_index() {
    let t = setup();
    t.supply(100 * USDC).unwrap();
    let p = t.blend.get_positions(&t.ad.address);
    let want: Map<u32, i128> = Map::from_array(&t.env, [(3, 100 * USDC)]);
    assert_eq!(p.supply, want);
}

#[test]
fn admin_rotation_is_admin_only() {
    let t = setup();
    let old = t.ad.config().admin;
    let a = Address::generate(&t.env);
    t.ad.set_admin(&a);
    assert_eq!(t.env.auths()[0].0, old);
    t.ad.set_limits(&USDC, &9_000);
    assert_eq!(t.env.auths()[0].0, a);
    t.env.set_auths(&[]);
    assert!(t.ad.try_set_admin(&old).is_err());
}

// ------------------------------------------------------------------ pre-beta hardening (docs/PREBETA-REVIEW.md)

#[test]
fn absurd_b_rate_is_an_error_not_a_panic() {
    let t = setup();
    t.supply(1_000 * USDC).unwrap();
    t.blend.set_b_rate(&(i128::MAX / 1_000));
    // Supply and withdraw report MathOverflow; the pool's try-calls turn that into Illiquid.
    t.usdc.transfer(&t.pool, &t.ad.address, &USDC);
    assert_eq!(t.ad.try_supply(&USDC), Err(Ok(Error::MathOverflow)));
    assert_eq!(
        t.ad.try_withdraw_liquid(&t.pool, &USDC),
        Err(Ok(Error::MathOverflow))
    );
    // Views degrade to 0 instead of reverting.
    assert_eq!(t.ad.total_managed_assets(), 0);
    assert_eq!(t.ad.liquid_assets(), 0);
}

#[test]
fn non_positive_withdraw_sends_nothing() {
    let t = setup();
    t.supply(1_000 * USDC).unwrap();
    let before = t.usdc.balance(&t.pool);
    assert_eq!(t.ad.withdraw_liquid(&t.pool, &0), 0);
    assert_eq!(t.ad.withdraw_liquid(&t.pool, &-5), 0);
    assert_eq!(t.usdc.balance(&t.pool), before);
}

#[test]
fn donations_count_toward_the_cap_and_come_back_to_the_pool() {
    // Idle USDC sent to the adapter by anyone counts toward `cap` (a donor can fill the cap,
    // which only blocks further supply) and is returned to the pool first on withdrawal.
    let t = setup();
    let donor = Address::generate(&t.env);
    t.mint.mint(&donor, &(9_500 * USDC));
    t.usdc.transfer(&donor, &t.ad.address, &(9_500 * USDC));
    assert_eq!(t.supply(501 * USDC), Err(Error::CapExceeded));
    let before = t.usdc.balance(&t.pool);
    assert_eq!(
        t.ad.withdraw_liquid(&t.pool, &(20_000 * USDC)),
        10_001 * USDC
    );
    assert_eq!(t.usdc.balance(&t.pool), before + 10_001 * USDC);
}
