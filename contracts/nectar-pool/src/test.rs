#![cfg(test)]
extern crate std;

use super::*;
use soroban_sdk::{
    testutils::{Address as _, Events as _, Ledger},
    token::{StellarAssetClient, TokenClient},
    Address, Env,
};

const USDC: i128 = 10_000_000; // 7 decimals

struct T<'a> {
    env: Env,
    pool: NectarPoolClient<'a>,
    usdc: TokenClient<'a>,
    usdc_admin: StellarAssetClient<'a>,
    guardian: Address,
}

fn cfg(env: &Env, usdc: &Address, guardian: &Address) -> Config {
    Config {
        usdc: usdc.clone(),
        admin: Address::generate(env),
        guardian: guardian.clone(),
        senior_cap: 50_000 * USDC,
        junior_cap: 1_000_000 * USDC,
        senior_daily_limit: 10_000 * USDC,
        cooldown_secs: 3_600,
        min_coverage_bps: 1_000,
        min_junior_ratio_bps: 1_000,
    }
}

fn setup<'a>() -> T<'a> {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_800_000_000);
    let issuer = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(issuer);
    let guardian = Address::generate(&env);
    let c = cfg(&env, &sac.address(), &guardian);
    let id = env.register(NectarPool, (c,));
    T {
        pool: NectarPoolClient::new(&env, &id),
        usdc: TokenClient::new(&env, &sac.address()),
        usdc_admin: StellarAssetClient::new(&env, &sac.address()),
        guardian,
        env,
    }
}

impl T<'_> {
    fn user(&self, usdc: i128) -> Address {
        let u = Address::generate(&self.env);
        self.usdc_admin.mint(&u, &(usdc * USDC));
        u
    }
    fn wait(&self, secs: u64) {
        let now = self.env.ledger().timestamp();
        self.env.ledger().set_timestamp(now + secs);
    }
    /// Seed junior so senior deposits are allowed (10% ratio → junior J covers 10·J senior).
    fn seed_junior(&self, usdc: i128) -> Address {
        let j = self.user(usdc);
        self.pool.junior_deposit(&j, &(usdc * USDC));
        j
    }
}

#[test]
fn version() {
    let t = setup();
    assert_eq!(t.pool.version(), 2);
}

#[test]
fn rejects_invalid_config() {
    let env = Env::default();
    let sac = env.register_stellar_asset_contract_v2(Address::generate(&env));
    let mut c = cfg(&env, &sac.address(), &Address::generate(&env));
    c.min_junior_ratio_bps = 10_001;
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        env.register(NectarPool, (c,));
    }));
    assert!(r.is_err());
}

#[test]
fn first_deposits_are_one_to_one() {
    let t = setup();
    let j = t.seed_junior(5_000);
    assert_eq!(t.pool.junior_balance(&j), 5_000 * USDC);
    let s = t.user(1_000);
    assert_eq!(t.pool.deposit(&s, &(1_000 * USDC)), 1_000 * USDC);
    assert_eq!(t.pool.total_assets(), 1_000 * USDC);
    assert_eq!(t.pool.junior_total_assets(), 5_000 * USDC);
    assert_eq!(t.usdc.balance(&t.pool.address), 6_000 * USDC);
}

#[test]
fn senior_requires_junior_cover() {
    let t = setup();
    let s = t.user(100);
    assert_eq!(
        t.pool.try_deposit(&s, &USDC),
        Err(Ok(Error::InsufficientJuniorCover))
    );
    t.seed_junior(100); // covers 1,000 senior
    let s2 = t.user(2_000);
    t.pool.deposit(&s2, &(1_000 * USDC));
    assert_eq!(
        t.pool.try_deposit(&s2, &1),
        Err(Ok(Error::InsufficientJuniorCover))
    );
}

#[test]
fn senior_cap_enforced() {
    let t = setup();
    t.seed_junior(10_000);
    // Six users × 9,000 = 54,000 > 50,000 cap. The daily limit is per address, so spread it.
    let mut total = 0;
    for _ in 0..5 {
        let u = t.user(10_000);
        t.pool.deposit(&u, &(10_000 * USDC));
        total += 10_000;
    }
    assert_eq!(total, 50_000);
    let u = t.user(1);
    assert_eq!(
        t.pool.try_deposit(&u, &1),
        Err(Ok(Error::TrancheCapExceeded))
    );
}

#[test]
fn junior_cap_enforced() {
    let t = setup();
    let u = t.user(1_000_001);
    t.pool.junior_deposit(&u, &(1_000_000 * USDC));
    assert_eq!(
        t.pool.try_junior_deposit(&u, &1),
        Err(Ok(Error::TrancheCapExceeded))
    );
}

#[test]
fn daily_limit_rolls_after_24h() {
    let t = setup();
    t.seed_junior(5_000);
    let u = t.user(30_000);
    t.pool.deposit(&u, &(6_000 * USDC));
    t.pool.deposit(&u, &(4_000 * USDC));
    assert_eq!(
        t.pool.try_deposit(&u, &1),
        Err(Ok(Error::DailyLimitExceeded))
    );
    t.wait(86_399);
    assert_eq!(
        t.pool.try_deposit(&u, &1),
        Err(Ok(Error::DailyLimitExceeded))
    );
    t.wait(1);
    t.pool.deposit(&u, &(10_000 * USDC));
}

#[test]
fn cooldown_blocks_then_allows_withdraw() {
    let t = setup();
    t.seed_junior(5_000);
    let u = t.user(1_000);
    t.pool.deposit(&u, &(1_000 * USDC));
    assert_eq!(t.pool.max_withdraw(&u), 0);
    assert_eq!(
        t.pool.try_withdraw(&u, &USDC),
        Err(Ok(Error::CooldownActive))
    );
    t.wait(3_599);
    assert_eq!(t.pool.try_redeem(&u, &USDC), Err(Ok(Error::CooldownActive)));
    t.wait(1);
    assert_eq!(t.pool.max_withdraw(&u), 1_000 * USDC);
    assert_eq!(t.pool.redeem(&u, &(1_000 * USDC)), 1_000 * USDC);
    assert_eq!(t.usdc.balance(&u), 1_000 * USDC);
    assert_eq!(t.pool.total_assets(), 0);
    assert_eq!(t.pool.total_supply(), 0);
}

#[test]
fn cannot_redeem_more_than_owned() {
    let t = setup();
    t.seed_junior(5_000);
    let a = t.user(100);
    let b = t.user(100);
    t.pool.deposit(&a, &(100 * USDC));
    t.pool.deposit(&b, &(100 * USDC));
    t.wait(3_600);
    assert_eq!(
        t.pool.try_redeem(&a, &(100 * USDC + 1)),
        Err(Ok(Error::InsufficientShares))
    );
}

#[test]
fn junior_withdraw_respects_senior_ratio() {
    let t = setup();
    let j = t.seed_junior(1_000);
    let s = t.user(5_000);
    t.pool.deposit(&s, &(5_000 * USDC)); // junior must keep ≥ 500
    t.wait(3_600);
    assert_eq!(t.pool.junior_max_withdraw(&j), 500 * USDC);
    assert_eq!(
        t.pool.try_junior_withdraw(&j, &(500 * USDC + 1)),
        Err(Ok(Error::JuniorCoverageBreached))
    );
    t.pool.junior_withdraw(&j, &(500 * USDC));
    assert_eq!(t.pool.junior_total_assets(), 500 * USDC);
    // Once senior exits, junior is free to leave entirely.
    t.pool.redeem(&s, &t.pool.balance(&s));
    t.pool.junior_redeem(&j, &t.pool.junior_balance(&j));
    assert_eq!(t.pool.junior_total_assets(), 0);
    assert_eq!(t.usdc.balance(&t.pool.address), 0);
}

#[test]
fn pause_blocks_deposits_but_never_withdrawals() {
    let t = setup();
    let j = t.seed_junior(5_000);
    let s = t.user(1_000);
    t.pool.deposit(&s, &(1_000 * USDC));
    t.pool.set_paused(&true);
    assert!(t.pool.paused());
    assert_eq!(t.pool.try_deposit(&s, &1), Err(Ok(Error::Paused)));
    assert_eq!(t.pool.try_junior_deposit(&j, &1), Err(Ok(Error::Paused)));
    t.wait(3_600);
    t.pool.redeem(&s, &(1_000 * USDC));
    t.pool.junior_redeem(&j, &(5_000 * USDC));
    assert_eq!(t.usdc.balance(&t.pool.address), 0);
}

#[test]
fn set_paused_requires_guardian_auth() {
    let t = setup();
    t.pool.set_paused(&true);
    let auths = t.env.auths();
    assert_eq!(auths.len(), 1);
    assert_eq!(auths[0].0, t.guardian);
}

#[test]
fn deposit_and_withdraw_require_owner_auth() {
    let t = setup();
    let j = t.user(10);
    t.pool.junior_deposit(&j, &(10 * USDC));
    assert_eq!(t.env.auths()[0].0, j);
    t.wait(3_600);
    t.pool.junior_withdraw(&j, &USDC);
    assert_eq!(t.env.auths()[0].0, j);
}

#[test]
#[should_panic]
fn deposit_without_auth_fails() {
    let env = Env::default();
    let sac = env.register_stellar_asset_contract_v2(Address::generate(&env));
    let c = cfg(&env, &sac.address(), &Address::generate(&env));
    let id = env.register(NectarPool, (c,));
    let pool = NectarPoolClient::new(&env, &id);
    pool.junior_deposit(&Address::generate(&env), &USDC);
}

#[test]
fn donation_does_not_move_share_price() {
    // Classic ERC-4626 inflation attack: deposit dust, donate a lot, front-run the victim.
    let t = setup();
    let attacker = t.user(1_000_001);
    t.pool.junior_deposit(&attacker, &1);
    t.usdc
        .transfer(&attacker, &t.pool.address, &(1_000_000 * USDC));
    let victim = t.user(1_000);
    let shares = t.pool.junior_deposit(&victim, &(1_000 * USDC));
    assert_eq!(shares, 1_000 * USDC, "victim is unaffected by the donation");
    t.wait(3_600);
    assert_eq!(t.pool.junior_redeem(&victim, &shares), 1_000 * USDC);
    // The attacker can only reclaim their 1 stroop; the donation is stranded, not stolen.
    assert_eq!(t.pool.junior_redeem(&attacker, &1), 1);
}

#[test]
fn zero_and_negative_amounts_rejected() {
    let t = setup();
    let u = t.user(10);
    assert_eq!(
        t.pool.try_junior_deposit(&u, &0),
        Err(Ok(Error::InvalidAmount))
    );
    assert_eq!(
        t.pool.try_junior_deposit(&u, &-5),
        Err(Ok(Error::InvalidAmount))
    );
    assert_eq!(
        t.pool.try_junior_mint(&u, &0),
        Err(Ok(Error::InvalidAmount))
    );
    assert_eq!(
        t.pool.try_junior_redeem(&u, &0),
        Err(Ok(Error::InvalidAmount))
    );
}

#[test]
fn mint_withdraw_round_trip_never_profits() {
    // Price is 1:1 until income lands (#3); rounding on non-1:1 states is covered by
    // math::tests::round_trip_never_profits. Here: contract-level round trip is lossless or lossy, never profitable.
    let t = setup();
    let b = t.user(1_000);
    let paid = t.pool.junior_mint(&b, &7);
    assert_eq!(paid, 7);
    t.wait(3_600);
    let burned = t.pool.junior_withdraw(&b, &paid);
    assert_eq!(burned, 7);
    assert_eq!(t.usdc.balance(&b), 1_000 * USDC);
    assert_eq!(t.pool.junior_balance(&b), 0);
}

#[test]
fn senior_previews_match_execution() {
    let t = setup();
    t.seed_junior(5_000);
    let u = t.user(1_000);
    let p = t.pool.preview_deposit(&(123 * USDC));
    assert_eq!(t.pool.deposit(&u, &(123 * USDC)), p);
    let pm = t.pool.preview_mint(&(7 * USDC));
    assert_eq!(t.pool.mint(&u, &(7 * USDC)), pm);
    t.wait(3_600);
    let pw = t.pool.preview_withdraw(&(5 * USDC));
    assert_eq!(t.pool.withdraw(&u, &(5 * USDC)), pw);
    let pr = t.pool.preview_redeem(&(5 * USDC));
    assert_eq!(t.pool.redeem(&u, &(5 * USDC)), pr);
}

#[test]
fn events_emitted() {
    let t = setup();
    let j = t.user(10);
    t.pool.junior_deposit(&j, &(10 * USDC));
    // One Deposit event from the pool (the SAC emits its own transfer event).
    let n = t
        .env
        .events()
        .all()
        .filter_by_contract(&t.pool.address)
        .events()
        .len();
    assert_eq!(n, 1);
}
