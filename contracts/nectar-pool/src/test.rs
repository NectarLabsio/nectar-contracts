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
        fee_base_bps: 0,
        fee_premium_bps: 1_500,
        fee_discount_bps: 1_000,
        keeper_bps: 1_000,
        junior_weight: 3,
        capacity_bps: 10_000,
        premium_grace_secs: 86_400,
        adapter_buffer_bps: 5_000,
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

// ------------------------------------------------------------------ income, losses, moving share price

impl T<'_> {
    /// Invariant: the pool's cash always covers both tranche ledgers plus accrued fees
    /// (no adapter yet, so cash is the only asset).
    fn assert_solvent(&self) {
        let cash = self.usdc.balance(&self.pool.address);
        let owed =
            self.pool.total_assets() + self.pool.junior_total_assets() + self.pool.fees_accrued();
        assert!(cash >= owed, "cash {cash} < owed {owed}");
    }
    /// Simulate income arriving as cash (e.g. a premium or liquidation profit) and credit it.
    fn income(&self, kind: IncomeKind, gross: i128) -> Split {
        self.usdc_admin.mint(&self.pool.address, &gross);
        self.env.as_contract(&self.pool.address, || {
            crate::income::apply_income(&self.env, kind, gross).unwrap()
        })
    }
    /// Simulate a realized loss: cash leaves the pool and the shortfall is written down.
    fn loss(&self, amount: i128) -> LossSplit {
        let sink = Address::generate(&self.env);
        self.env.as_contract(&self.pool.address, || {
            self.usdc.transfer(&self.pool.address, &sink, &amount);
            crate::income::apply_loss(&self.env, 0, amount).unwrap()
        })
    }
}

#[test]
fn boost_raises_senior_price_and_rounding_favours_pool() {
    let t = setup();
    t.seed_junior(5_000);
    let a = t.user(1_000);
    let b = t.user(1_000);
    t.pool.deposit(&a, &(1_000 * USDC));
    let funder = t.user(1_000);
    // Odd amount so the price is no longer a clean ratio.
    t.pool.add_profit(&funder, &3_333_333_333);
    assert_eq!(t.pool.total_assets(), 1_000 * USDC + 3_333_333_333);
    assert_eq!(
        t.pool.junior_total_assets(),
        5_000 * USDC,
        "boost is senior only"
    );
    assert_eq!(t.pool.fees_accrued(), 0, "boost is fee free");

    // B deposits at the higher price: fewer shares, floored.
    let deposit = 777 * USDC + 1;
    let preview = t.pool.preview_deposit(&deposit);
    let b_shares = t.pool.deposit(&b, &deposit);
    assert_eq!(b_shares, preview);
    assert!(
        b_shares < deposit,
        "price above 1 → fewer shares than assets"
    );
    t.assert_solvent();

    t.wait(3_600);
    // B can never get back more than deposited (no new income since).
    let b_back = t.pool.redeem(&b, &b_shares);
    assert!(b_back <= deposit, "b_back {b_back} > deposit {deposit}");
    assert!(
        deposit - b_back <= 2,
        "consistent entry/exit: B loses only rounding, got {}",
        deposit - b_back
    );
    // A captures the whole boost, minus at most rounding dust.
    let a_back = t.pool.redeem(&a, &t.pool.balance(&a));
    assert!(a_back <= 1_000 * USDC + 3_333_333_333);
    // The virtual shares absorb at most offset·(p−1) of the gain (here ~0.033 USDC): dust, documented in math.rs.
    let dust = 1_000 * USDC + 3_333_333_333 - a_back;
    assert!(dust <= crate::math::VIRTUAL_OFFSET, "dust {dust}");
    t.assert_solvent();
}

#[test]
fn mint_and_withdraw_round_up_at_non_unit_price() {
    let t = setup();
    t.seed_junior(5_000);
    let a = t.user(1_000);
    t.pool.deposit(&a, &(1_000 * USDC));
    let funder = t.user(10);
    t.pool.add_profit(&funder, &(3 * USDC + 7)); // price ≈ 1.003
    let b = t.user(1_000);
    let before = t.usdc.balance(&b);
    let shares = 1_000_003;
    let cost = t.pool.mint(&b, &shares);
    let floor_value = t.pool.convert_to_assets(&shares);
    assert!(
        cost > floor_value,
        "mint pays the rounded-up price ({cost} vs {floor_value})"
    );
    t.wait(3_600);
    // Withdrawing exactly what the shares are worth (floor) burns at most the shares held.
    let worth = t.pool.convert_to_assets(&t.pool.balance(&b));
    let burned = t.pool.withdraw(&b, &worth);
    assert!(burned <= shares);
    assert!(t.usdc.balance(&b) <= before, "round trip never profits");
    t.assert_solvent();
}

#[test]
fn premium_waterfall_weights_junior_and_accrues_fee() {
    let t = setup();
    t.seed_junior(1_000);
    let s = t.user(9_000);
    t.pool.deposit(&s, &(9_000 * USDC));
    let sp = t.income(IncomeKind::Premium, 1_000 * USDC);
    // fee 15% = 150; net 850; junior weight 3·1000 / (9000 + 3000) = 25% → 212.5 → 212.5 USDC floored in stroops.
    assert_eq!(sp.fee, 150 * USDC);
    assert_eq!(sp.junior, 2_125_000_000);
    assert_eq!(sp.senior, 6_375_000_000);
    assert_eq!(t.pool.fees_accrued(), 150 * USDC);
    assert_eq!(t.pool.junior_total_assets(), 1_000 * USDC + sp.junior);
    t.assert_solvent();

    // Fee claim is admin-only and moves exactly the accrued amount.
    let treasury = Address::generate(&t.env);
    assert_eq!(t.pool.claim_fees(&treasury), 150 * USDC);
    assert_eq!(t.env.auths()[0].0, t.pool.config().admin);
    assert_eq!(t.usdc.balance(&treasury), 150 * USDC);
    assert_eq!(
        t.pool.try_claim_fees(&treasury),
        Err(Ok(Error::NothingToClaim))
    );
    t.assert_solvent();
}

#[test]
fn discount_income_returns_keeper_share() {
    let t = setup();
    t.seed_junior(1_000);
    let sp = t.income(IncomeKind::Discount, 100 * USDC);
    assert_eq!(sp.keeper, 10 * USDC);
    assert_eq!(sp.fee, 10 * USDC);
    assert_eq!(sp.junior, 80 * USDC, "junior-only pool takes all net");
    // Keeper share is not credited to any ledger: the caller (execute, #4) pays it out.
    let cash = t.usdc.balance(&t.pool.address);
    assert_eq!(
        cash - t.pool.junior_total_assets() - t.pool.fees_accrued(),
        10 * USDC
    );
}

#[test]
fn losses_hit_junior_first_then_senior() {
    let t = setup();
    let j = t.seed_junior(1_000);
    let s = t.user(5_000);
    t.pool.deposit(&s, &(5_000 * USDC));
    let ls = t.loss(300 * USDC);
    assert_eq!((ls.junior_hit, ls.senior_hit), (300 * USDC, 0));
    assert_eq!(t.pool.total_assets(), 5_000 * USDC, "senior untouched");
    // Junior share price fell 30%: redeeming all junior shares would now be worth 700.
    assert_eq!(
        t.pool.junior_convert_to_assets(&t.pool.junior_balance(&j)),
        700 * USDC
    );
    t.assert_solvent();

    let ls2 = t.loss(1_000 * USDC);
    assert_eq!((ls2.junior_hit, ls2.senior_hit), (700 * USDC, 300 * USDC));
    assert_eq!(t.pool.junior_total_assets(), 0);
    assert_eq!(t.pool.total_assets(), 4_700 * USDC);
    t.assert_solvent();

    // Senior holder exits at the impaired price, never more.
    t.wait(3_600);
    let back = t.pool.redeem(&s, &t.pool.balance(&s));
    assert!(back <= 4_700 * USDC && 4_700 * USDC - back <= 1);
    // The wiped-out junior epoch was voided: the old holder has no shares left to redeem.
    assert_eq!(t.pool.junior_balance(&j), 0);
    assert_eq!(t.pool.position(&Tranche::Junior, &j).epoch, 1);
    assert_eq!(t.pool.junior_total_supply(), 0);
    assert_eq!(
        t.pool.try_junior_redeem(&j, &1),
        Err(Ok(Error::InsufficientShares))
    );
    t.assert_solvent();
}

#[test]
fn new_junior_after_wipeout_is_not_diluted_by_dead_shares() {
    let t = setup();
    let old = t.seed_junior(1_000);
    t.loss(1_000 * USDC);
    let fresh = t.user(500);
    let sh = t.pool.junior_deposit(&fresh, &(500 * USDC));
    t.wait(3_600);
    let back = t.pool.junior_redeem(&fresh, &sh);
    assert!(
        500 * USDC - back <= 1,
        "fresh junior recovers its deposit, got {back}"
    );
    assert!(
        t.pool
            .junior_convert_to_assets(&t.pool.junior_balance(&old))
            <= 1
    );
    t.assert_solvent();
}

#[test]
fn add_profit_needs_senior_and_positive_amount() {
    let t = setup();
    let f = t.user(10);
    assert_eq!(
        t.pool.try_add_profit(&f, &USDC),
        Err(Ok(Error::NoSeniorDepositors))
    );
    t.seed_junior(100);
    let s = t.user(10);
    t.pool.deposit(&s, &(10 * USDC));
    assert_eq!(t.pool.try_add_profit(&f, &0), Err(Ok(Error::InvalidAmount)));
    // Allowed while paused: it only adds value.
    t.pool.set_paused(&true);
    t.pool.add_profit(&f, &USDC);
}

#[test]
fn income_into_empty_pool_goes_to_protocol() {
    let t = setup();
    let sp = t.income(IncomeKind::Premium, 50 * USDC);
    assert_eq!(sp.fee, 50 * USDC);
    assert_eq!(t.pool.fees_accrued(), 50 * USDC);
    t.assert_solvent();
}

#[test]
fn fee_config_ceilings_enforced() {
    let env = Env::default();
    let sac = env.register_stellar_asset_contract_v2(Address::generate(&env));
    for bad in 0..4 {
        let mut c = cfg(&env, &sac.address(), &Address::generate(&env));
        match bad {
            0 => c.fee_premium_bps = 2_501,
            1 => c.fee_discount_bps = 2_001,
            2 => c.keeper_bps = 2_501,
            _ => c.junior_weight = 6,
        }
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            env.register(NectarPool, (c,));
        }));
        assert!(r.is_err(), "case {bad} accepted");
    }
}

// ------------------------------------------------------------------ adapter liquidity fallback

mod mock_adapter {
    use soroban_sdk::{contract, contractimpl, symbol_short, token, Address, Env};

    /// mode: 0 honest, 1 pays half but claims full, 2 reverts, 3 pays nothing but claims full.
    #[contract]
    pub struct MockAdapter;

    #[contractimpl]
    impl MockAdapter {
        pub fn __constructor(env: Env, usdc: Address, mode: u32) {
            env.storage().instance().set(&symbol_short!("usdc"), &usdc);
            env.storage().instance().set(&symbol_short!("mode"), &mode);
        }
        fn tok(env: &Env) -> token::TokenClient<'_> {
            let a: Address = env
                .storage()
                .instance()
                .get(&symbol_short!("usdc"))
                .unwrap();
            token::TokenClient::new(env, &a)
        }
        fn mode(env: &Env) -> u32 {
            env.storage()
                .instance()
                .get(&symbol_short!("mode"))
                .unwrap()
        }
        pub fn supply(env: Env, _amount: i128) -> i128 {
            Self::tok(&env).balance(&env.current_contract_address())
        }
        pub fn withdraw_liquid(env: Env, to: Address, amount: i128) -> i128 {
            let t = Self::tok(&env);
            let bal = t.balance(&env.current_contract_address());
            match Self::mode(&env) {
                0 => {
                    let send = amount.min(bal);
                    t.transfer(&env.current_contract_address(), &to, &send);
                    send
                }
                1 => {
                    t.transfer(&env.current_contract_address(), &to, &(amount / 2).min(bal));
                    amount
                }
                2 => panic!("adapter exploded"),
                _ => amount,
            }
        }
        pub fn total_managed_assets(env: Env) -> i128 {
            Self::tok(&env).balance(&env.current_contract_address())
        }
        pub fn liquid_assets(env: Env) -> i128 {
            if Self::mode(&env) == 2 {
                panic!("adapter exploded");
            }
            Self::tok(&env).balance(&env.current_contract_address())
        }
    }
}

impl T<'_> {
    /// Install a mock adapter and move `supplied` USDC of pool cash into it
    /// (simulating the supply path that lands with #8).
    fn with_adapter(&self, mode: u32, supplied: i128) -> Address {
        let a = self
            .env
            .register(mock_adapter::MockAdapter, (self.usdc.address.clone(), mode));
        self.pool.set_adapter(&Some(a.clone()));
        self.env.as_contract(&self.pool.address, || {
            self.usdc.transfer(&self.pool.address, &a, &supplied);
            self.env
                .storage()
                .instance()
                .set(&crate::storage::Key::AdapterPrincipal, &supplied);
        });
        a
    }
    fn assert_solvent_with(&self, adapter: &Address) {
        let held = self.usdc.balance(&self.pool.address) + self.usdc.balance(adapter);
        let owed =
            self.pool.total_assets() + self.pool.junior_total_assets() + self.pool.fees_accrued();
        assert!(held >= owed, "held {held} < owed {owed}");
    }
}

#[test]
fn withdraw_pulls_shortfall_from_honest_adapter() {
    let t = setup();
    t.seed_junior(1_000);
    let s = t.user(5_000);
    t.pool.deposit(&s, &(5_000 * USDC));
    let a = t.with_adapter(0, 4_500 * USDC); // pool keeps 1,500 cash
    t.wait(3_600);
    assert_eq!(
        t.pool.max_withdraw(&s),
        5_000 * USDC,
        "includes adapter liquidity"
    );
    t.pool.withdraw(&s, &(3_000 * USDC));
    assert_eq!(t.usdc.balance(&s), 3_000 * USDC);
    assert_eq!(
        t.usdc.balance(&t.pool.address),
        0,
        "pulled exactly the shortfall"
    );
    assert_eq!(t.usdc.balance(&a), 3_000 * USDC);
    t.assert_solvent_with(&a);
}

#[test]
fn short_paying_adapter_cannot_make_pool_pay_from_nothing() {
    let t = setup();
    t.seed_junior(1_000);
    let s = t.user(5_000);
    t.pool.deposit(&s, &(5_000 * USDC));
    let a = t.with_adapter(1, 4_500 * USDC);
    t.wait(3_600);
    // Shortfall 1,500, the adapter sends 750 but claims 1,500 → the pool must refuse.
    assert_eq!(
        t.pool.try_withdraw(&s, &(3_000 * USDC)),
        Err(Ok(Error::Illiquid))
    );
    // A failed call rolls back entirely: ledgers and balances unchanged.
    assert_eq!(t.pool.total_assets(), 5_000 * USDC);
    assert_eq!(t.pool.balance(&s), 5_000 * USDC);
    assert_eq!(t.usdc.balance(&t.pool.address), 1_500 * USDC);
    // Within cash, withdrawals still work.
    t.pool.withdraw(&s, &(1_500 * USDC));
    t.assert_solvent_with(&a);
}

#[test]
fn lying_adapter_that_pays_nothing_is_illiquid() {
    let t = setup();
    t.seed_junior(1_000);
    let s = t.user(5_000);
    t.pool.deposit(&s, &(5_000 * USDC));
    let a = t.with_adapter(3, 4_500 * USDC);
    t.wait(3_600);
    assert_eq!(
        t.pool.try_withdraw(&s, &(2_000 * USDC)),
        Err(Ok(Error::Illiquid))
    );
    t.assert_solvent_with(&a);
}

#[test]
fn reverting_adapter_becomes_illiquid_not_a_panic() {
    let t = setup();
    t.seed_junior(1_000);
    let s = t.user(5_000);
    t.pool.deposit(&s, &(5_000 * USDC));
    let a = t.with_adapter(2, 4_500 * USDC);
    t.wait(3_600);
    assert_eq!(
        t.pool.max_withdraw(&s),
        1_500 * USDC,
        "failing adapter reports 0 liquidity"
    );
    assert_eq!(
        t.pool.try_withdraw(&s, &(2_000 * USDC)),
        Err(Ok(Error::Illiquid))
    );
    t.pool.withdraw(&s, &(1_500 * USDC));
    t.assert_solvent_with(&a);
}

#[test]
fn no_adapter_shortfall_is_illiquid() {
    let t = setup();
    t.seed_junior(1_000);
    let s = t.user(5_000);
    t.pool.deposit(&s, &(5_000 * USDC));
    // Remove cash without an adapter (simulates funds deployed elsewhere).
    let sink = Address::generate(&t.env);
    t.env.as_contract(&t.pool.address, || {
        t.usdc.transfer(&t.pool.address, &sink, &(5_500 * USDC));
    });
    t.wait(3_600);
    assert_eq!(
        t.pool.try_withdraw(&s, &(501 * USDC)),
        Err(Ok(Error::Illiquid))
    );
    assert_eq!(t.pool.max_withdraw(&s), 500 * USDC);
}

#[test]
fn set_adapter_is_admin_only_and_removable() {
    let t = setup();
    let a = Address::generate(&t.env);
    t.pool.set_adapter(&Some(a.clone()));
    assert_eq!(t.env.auths()[0].0, t.pool.config().admin);
    assert_eq!(t.pool.adapter(), Some(a));
    t.pool.set_adapter(&None);
    assert_eq!(t.pool.adapter(), None);
}

// ------------------------------------------------------------------ circuit breaker

mod mock_reflector {
    use crate::{OracleAsset, PriceData};
    use soroban_sdk::{contract, contractimpl, symbol_short, Env};

    #[contract]
    pub struct MockReflector;

    #[contractimpl]
    impl MockReflector {
        pub fn __constructor(env: Env, decimals: u32) {
            env.storage()
                .instance()
                .set(&symbol_short!("dec"), &decimals);
        }
        pub fn set(env: Env, asset: OracleAsset, price: i128, timestamp: u64) {
            env.storage()
                .persistent()
                .set(&asset, &PriceData { price, timestamp });
        }
        pub fn lastprice(env: Env, asset: OracleAsset) -> Option<PriceData> {
            env.storage().persistent().get(&asset)
        }
        pub fn decimals(env: Env) -> u32 {
            env.storage().instance().get(&symbol_short!("dec")).unwrap()
        }
    }
}

use soroban_sdk::Symbol;

struct B<'a> {
    t: T<'a>,
    ext: mock_reflector::MockReflectorClient<'a>,
    dex: mock_reflector::MockReflectorClient<'a>,
    xlm: Address,
    ext_asset: OracleAsset,
    dex_asset: OracleAsset,
}

fn breaker_setup<'a>(dex_decimals: u32) -> B<'a> {
    let t = setup();
    let ext_id = t.env.register(mock_reflector::MockReflector, (14u32,));
    let dex_id = t
        .env
        .register(mock_reflector::MockReflector, (dex_decimals,));
    t.pool.set_oracles(&Oracles {
        external: ext_id.clone(),
        dex: dex_id.clone(),
    });
    let xlm = Address::generate(&t.env);
    let ext_asset = OracleAsset::Other(Symbol::new(&t.env, "XLM"));
    let dex_asset = OracleAsset::Stellar(xlm.clone());
    t.pool.set_collateral(
        &xlm,
        &CollateralConfig {
            external_asset: ext_asset.clone(),
            dex_feed: DexFeed::Asset(dex_asset.clone()),
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    let b = B {
        ext: mock_reflector::MockReflectorClient::new(&t.env, &ext_id),
        dex: mock_reflector::MockReflectorClient::new(&t.env, &dex_id),
        t,
        xlm,
        ext_asset,
        dex_asset,
    };
    b.prices(
        12_361_714_174_630,
        12_353_366_408_161 * 10i128.pow(dex_decimals) / 10i128.pow(14),
    );
    b
}

impl B<'_> {
    fn now(&self) -> u64 {
        self.t.env.ledger().timestamp()
    }
    /// Set both feeds at the current time. `dex` is in the DEX feed's own decimals.
    fn prices(&self, ext: i128, dex: i128) {
        self.ext.set(&self.ext_asset, &ext, &self.now());
        self.dex.set(&self.dex_asset, &dex, &self.now());
    }
}

#[test]
fn healthy_feeds_cannot_be_tripped_and_price_is_usable() {
    let b = breaker_setup(14);
    assert_eq!(
        b.t.pool.try_trip_stale(&b.xlm),
        Err(Ok(Error::ConditionNotMet))
    );
    assert_eq!(
        b.t.pool.try_trip_deviation(&b.xlm),
        Err(Ok(Error::ConditionNotMet))
    );
    let (p, d, _) = b.t.pool.oracle_price(&b.xlm);
    assert_eq!((p, d), (12_361_714_174_630, 14));
}

#[test]
fn stale_price_trips_by_anyone_at_the_boundary() {
    let b = breaker_setup(14);
    b.t.wait(600);
    assert_eq!(
        b.t.pool.try_trip_stale(&b.xlm),
        Err(Ok(Error::ConditionNotMet)),
        "600 s is still fresh"
    );
    b.t.wait(1);
    b.t.env.set_auths(&[]); // no auth needed: anyone can trip
    b.t.pool.trip_stale(&b.xlm);
    assert!(b.t.pool.collateral_paused(&b.xlm));
    assert_eq!(
        b.t.pool.try_oracle_price(&b.xlm),
        Err(Ok(Error::CollateralPaused))
    );
}

#[test]
fn missing_or_non_positive_price_counts_as_stale() {
    let b = breaker_setup(14);
    b.ext.set(&b.ext_asset, &0, &b.now());
    b.t.pool.trip_stale(&b.xlm);
    assert!(b.t.pool.collateral_paused(&b.xlm));

    let b2 = breaker_setup(14);
    let other = Address::generate(&b2.t.env);
    b2.t.pool.set_collateral(
        &other,
        &CollateralConfig {
            external_asset: OracleAsset::Other(Symbol::new(&b2.t.env, "NOPE")),
            dex_feed: DexFeed::Disabled,
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    b2.t.pool.trip_stale(&other);
    assert!(b2.t.pool.collateral_paused(&other));
}

#[test]
fn deviation_trips_above_threshold_only() {
    let b = breaker_setup(14);
    // Exactly 5.00%: allowed.
    b.prices(105_000, 100_000);
    assert_eq!(
        b.t.pool.try_trip_deviation(&b.xlm),
        Err(Ok(Error::ConditionNotMet))
    );
    // 5.001%: trips. Works in either direction (manipulated DEX price high or low).
    b.prices(100_000, 105_001);
    b.t.pool.trip_deviation(&b.xlm);
    assert!(b.t.pool.collateral_paused(&b.xlm));
}

#[test]
fn deviation_normalises_feed_decimals() {
    let b = breaker_setup(7); // DEX feed with 7 decimals
                              // Same price expressed in 14 vs 7 decimals: no deviation.
    b.prices(12_000_000_000_000, 1_200_000);
    assert_eq!(
        b.t.pool.try_trip_deviation(&b.xlm),
        Err(Ok(Error::ConditionNotMet))
    );
    b.prices(12_000_000_000_000, 1_300_000); // +8.3%
    b.t.pool.trip_deviation(&b.xlm);
    assert!(b.t.pool.collateral_paused(&b.xlm));
}

#[test]
fn stale_dex_feed_blocks_settlement_price() {
    let b = breaker_setup(14);
    b.t.wait(700);
    b.ext.set(&b.ext_asset, &12_000_000_000_000, &b.now()); // external fresh, DEX stale
    assert_eq!(
        b.t.pool.try_oracle_price(&b.xlm),
        Err(Ok(Error::OracleUnavailable))
    );
    b.t.pool.trip_stale(&b.xlm);
}

#[test]
fn clear_requires_guardian_or_admin_and_healthy_condition() {
    let b = breaker_setup(14);
    b.prices(100_000, 120_000);
    b.t.pool.trip_deviation(&b.xlm);
    let rando = Address::generate(&b.t.env);
    assert_eq!(
        b.t.pool.try_clear_breaker(&rando, &b.xlm),
        Err(Ok(Error::Unauthorized))
    );
    // Still deviated: even the guardian can't clear.
    assert_eq!(
        b.t.pool.try_clear_breaker(&b.t.guardian, &b.xlm),
        Err(Ok(Error::ConditionNotMet))
    );
    b.prices(100_000, 100_100);
    b.t.pool.clear_breaker(&b.t.guardian, &b.xlm);
    assert_eq!(b.t.env.auths()[0].0, b.t.guardian);
    assert!(!b.t.pool.collateral_paused(&b.xlm));
    // Admin may clear too.
    b.prices(100_000, 120_000);
    b.t.pool.trip_deviation(&b.xlm);
    b.prices(100_000, 100_000);
    let admin = b.t.pool.config().admin;
    b.t.pool.clear_breaker(&admin, &b.xlm);
}

#[test]
fn breaker_does_not_block_withdrawals() {
    let b = breaker_setup(14);
    b.t.seed_junior(1_000);
    let s = b.t.user(1_000);
    b.t.pool.deposit(&s, &(1_000 * USDC));
    b.prices(100_000, 200_000);
    b.t.pool.trip_deviation(&b.xlm);
    b.t.wait(3_600);
    b.t.pool.redeem(&s, &(1_000 * USDC));
}

#[test]
fn unconfigured_and_dexless_collateral() {
    let b = breaker_setup(14);
    let unknown = Address::generate(&b.t.env);
    assert_eq!(
        b.t.pool.try_trip_stale(&unknown),
        Err(Ok(Error::NotConfigured))
    );
    let dexless = Address::generate(&b.t.env);
    b.t.pool.set_collateral(
        &dexless,
        &CollateralConfig {
            external_asset: b.ext_asset.clone(),
            dex_feed: DexFeed::Disabled,
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    assert_eq!(
        b.t.pool.try_trip_deviation(&dexless),
        Err(Ok(Error::NoDexFeed))
    );
    // Without a DEX feed the external price alone is usable.
    assert!(b.t.pool.try_oracle_price(&dexless).is_ok());
}

#[test]
fn collateral_config_bounds_and_admin_auth() {
    let b = breaker_setup(14);
    let c = Address::generate(&b.t.env);
    let mut cfg = CollateralConfig {
        external_asset: b.ext_asset.clone(),
        dex_feed: DexFeed::Disabled,
        max_deviation_bps: 9,
        max_staleness_secs: 600,
    };
    assert_eq!(
        b.t.pool.try_set_collateral(&c, &cfg),
        Err(Ok(Error::InvalidConfig))
    );
    cfg.max_deviation_bps = 500;
    cfg.max_staleness_secs = 59;
    assert_eq!(
        b.t.pool.try_set_collateral(&c, &cfg),
        Err(Ok(Error::InvalidConfig))
    );
    cfg.max_staleness_secs = 600;
    b.t.pool.set_collateral(&c, &cfg);
    assert_eq!(b.t.env.auths()[0].0, b.t.pool.config().admin);
}

// ------------------------------------------------------------------ commitment lines and execute

mod mock_exec {
    use soroban_sdk::{contract, contractimpl, symbol_short, token, Address, Bytes, Env};

    /// mode: 0 return principal + `profit` (pre-funded), 1 return principal − 1,
    /// 2 return exactly principal, 3 try to re-enter the pool.
    #[contract]
    pub struct MockExecutor;

    #[contractimpl]
    impl MockExecutor {
        pub fn __constructor(env: Env, usdc: Address, mode: u32, profit: i128) {
            env.storage().instance().set(&symbol_short!("usdc"), &usdc);
            env.storage().instance().set(&symbol_short!("mode"), &mode);
            env.storage()
                .instance()
                .set(&symbol_short!("profit"), &profit);
        }
        pub fn run(env: Env, pool: Address, _line_id: u64, amount: i128, _params: Bytes) {
            let usdc: Address = env
                .storage()
                .instance()
                .get(&symbol_short!("usdc"))
                .unwrap();
            let mode: u32 = env
                .storage()
                .instance()
                .get(&symbol_short!("mode"))
                .unwrap();
            let profit: i128 = env
                .storage()
                .instance()
                .get(&symbol_short!("profit"))
                .unwrap();
            let t = token::TokenClient::new(&env, &usdc);
            let me = env.current_contract_address();
            match mode {
                0 => t.transfer(&me, &pool, &(amount + profit)),
                1 => t.transfer(&me, &pool, &(amount - 1)),
                2 => t.transfer(&me, &pool, &amount),
                _ => {
                    crate::NectarPoolClient::new(&env, &pool).junior_deposit(&me, &1);
                    t.transfer(&me, &pool, &amount);
                }
            }
        }
    }
}

mod mock_registry {
    use soroban_sdk::{contract, contractimpl, symbol_short, Address, Env};

    #[contract]
    pub struct MockRegistry;

    #[contractimpl]
    impl MockRegistry {
        pub fn set_active(env: Env, op: Address, active: bool) {
            env.storage().persistent().set(&op, &active);
        }
        pub fn is_active(env: Env, operator: Address) -> bool {
            env.storage().persistent().get(&operator).unwrap_or(false)
        }
        pub fn record_execution(env: Env, _op: Address, _ok: bool, profit: i128, _lat: u32) {
            let n: u32 = env
                .storage()
                .instance()
                .get(&symbol_short!("n"))
                .unwrap_or(0);
            env.storage().instance().set(&symbol_short!("n"), &(n + 1));
            env.storage().instance().set(&symbol_short!("p"), &profit);
        }
        pub fn count(env: Env) -> u32 {
            env.storage()
                .instance()
                .get(&symbol_short!("n"))
                .unwrap_or(0)
        }
    }
}

use soroban_sdk::Bytes;

struct L<'a> {
    b: B<'a>,
    reg: mock_registry::MockRegistryClient<'a>,
    op: Address,
    payer: Address,
    junior: Address,
}

fn lines_setup<'a>() -> L<'a> {
    let b = breaker_setup(14);
    let reg_id = b.t.env.register(mock_registry::MockRegistry, ());
    let reg = mock_registry::MockRegistryClient::new(&b.t.env, &reg_id);
    b.t.pool.set_registry(&reg_id);
    b.t.pool.set_collateral_cap(&b.xlm, &(30_000 * USDC));
    let junior = b.t.seed_junior(5_000);
    for _ in 0..2 {
        let s = b.t.user(10_000);
        b.t.pool.deposit(&s, &(10_000 * USDC));
    }
    let op = Address::generate(&b.t.env);
    reg.set_active(&op, &true);
    let payer = b.t.user(10_000);
    L {
        b,
        reg,
        op,
        payer,
        junior,
    }
}

impl L<'_> {
    fn t(&self) -> &T<'_> {
        &self.b.t
    }
    fn executor(&self, mode: u32, profit: i128) -> Address {
        let e = self.t().env.register(
            mock_exec::MockExecutor,
            (self.t().usdc.address.clone(), mode, profit),
        );
        self.t().usdc_admin.mint(&e, &profit.max(0));
        e
    }
    fn params(
        &self,
        executor: &Address,
        notional: i128,
        per: i128,
        premium_bps: u32,
    ) -> LineParams {
        LineParams {
            market: Address::generate(&self.t().env),
            collateral: self.b.xlm.clone(),
            executor: executor.clone(),
            mode: Mode::Atomic,
            notional_cap: notional,
            per_exec_cap: per,
            haircut_bps: 1_000,
            discount_floor_bps: 200,
            premium_bps_per_year: premium_bps,
            payer: if premium_bps > 0 {
                Some(self.payer.clone())
            } else {
                None
            },
            expiry: self.t().env.ledger().timestamp() + 365 * 86_400,
        }
    }
    fn house_line(&self, executor: &Address) -> u64 {
        self.t()
            .pool
            .create_line(&self.params(executor, 25_000 * USDC, 5_000 * USDC, 0))
    }
    fn exec(&self, id: u64, amount: i128) -> Result<i128, Error> {
        match self
            .t()
            .pool
            .try_execute(&id, &self.op, &amount, &Bytes::new(&self.t().env))
        {
            Ok(Ok(p)) => Ok(p),
            Err(Ok(e)) => Err(e),
            other => panic!("unexpected {other:?}"),
        }
    }
    fn assert_solvent(&self) {
        let t = self.t();
        let cash = t.usdc.balance(&t.pool.address);
        let owed = t.pool.total_assets()
            + t.pool.junior_total_assets()
            + t.pool.fees_accrued()
            + t.pool.prepaid_total();
        assert!(cash >= owed, "cash {cash} < owed {owed}");
    }
}

#[test]
fn profitable_execution_runs_waterfall_and_pays_keeper() {
    let l = lines_setup();
    let ex = l.executor(0, 100 * USDC);
    let id = l.house_line(&ex);
    let (s0, j0) = (l.t().pool.total_assets(), l.t().pool.junior_total_assets());
    assert_eq!(l.exec(id, 5_000 * USDC), Ok(100 * USDC));
    // Discount waterfall: keeper 10, fee 10, net 80 split senior 20k : junior 3·5k → 80·15/35.
    assert_eq!(l.t().usdc.balance(&l.op), 10 * USDC, "keeper share paid");
    assert_eq!(l.t().pool.fees_accrued(), 10 * USDC);
    let dj = l.t().pool.junior_total_assets() - j0;
    let ds = l.t().pool.total_assets() - s0;
    assert_eq!(dj + ds, 80 * USDC);
    assert_eq!(dj, 342_857_142); // floor(800000000 · 15000 / 35000)
    let line = l.t().pool.line(&id);
    assert_eq!(
        (line.used, line.executions, line.total_profit),
        (0, 1, 100 * USDC)
    );
    assert_eq!(l.reg.count(), 1, "telemetry recorded");
    l.assert_solvent();
}

#[test]
fn break_even_execution_is_allowed() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    let id = l.house_line(&ex);
    assert_eq!(l.exec(id, 1_000 * USDC), Ok(0));
    assert_eq!(l.t().pool.fees_accrued(), 0);
    l.assert_solvent();
}

#[test]
fn executor_returning_less_reverts_everything() {
    let l = lines_setup();
    let ex = l.executor(1, 0);
    let id = l.house_line(&ex);
    let cash = l.t().usdc.balance(&l.t().pool.address);
    assert_eq!(l.exec(id, 1_000 * USDC), Err(Error::NotProfitable));
    assert_eq!(
        l.t().usdc.balance(&l.t().pool.address),
        cash,
        "no funds left the pool"
    );
    assert_eq!(l.t().pool.line(&id).used, 0);
    assert_eq!(l.reg.count(), 0);
}

#[test]
fn executor_cannot_reenter_the_pool() {
    let l = lines_setup();
    let ex = l.executor(3, 0);
    l.t().usdc_admin.mint(&ex, &10);
    let id = l.house_line(&ex);
    let cash = l.t().usdc.balance(&l.t().pool.address);
    let r = l
        .t()
        .pool
        .try_execute(&id, &l.op, &(1_000 * USDC), &Bytes::new(&l.t().env));
    assert!(r.is_err(), "re-entry must fail");
    assert_eq!(l.t().usdc.balance(&l.t().pool.address), cash);
}

#[test]
fn execution_guards() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    let id = l.house_line(&ex);
    assert_eq!(l.exec(id, 5_000 * USDC + 1), Err(Error::LineCapExceeded));
    assert_eq!(l.exec(id, 0), Err(Error::InvalidAmount));
    assert_eq!(l.exec(99, USDC), Err(Error::LineNotFound));
    // Inactive operator.
    l.reg.set_active(&l.op, &false);
    assert_eq!(l.exec(id, USDC), Err(Error::OperatorInactive));
    l.reg.set_active(&l.op, &true);
    // Guardian pause blocks executions.
    l.t().pool.set_paused(&true);
    assert_eq!(l.exec(id, USDC), Err(Error::Paused));
    l.t().pool.set_paused(&false);
    // Tripped breaker.
    l.b.prices(100_000, 200_000);
    l.t().pool.trip_deviation(&l.b.xlm);
    assert_eq!(l.exec(id, USDC), Err(Error::CollateralPaused));
    l.b.prices(100_000, 100_000);
    l.t().pool.clear_breaker(&l.t().guardian, &l.b.xlm);
    // Stale price without anyone tripping: still refused.
    l.t().wait(601);
    assert_eq!(l.exec(id, USDC), Err(Error::OracleUnavailable));
    l.b.prices(100_000, 100_000);
    assert_eq!(l.exec(id, USDC), Ok(0));
    // Deactivated line.
    l.t().pool.update_line(
        &id,
        &(25_000 * USDC),
        &(5_000 * USDC),
        &(l.t().env.ledger().timestamp() + 1_000),
        &false,
    );
    assert_eq!(l.exec(id, USDC), Err(Error::LineInactive));
}

#[test]
fn expired_line_refuses_and_anyone_can_close_it() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    let mut p = l.params(&ex, 10_000 * USDC, 1_000 * USDC, 0);
    p.expiry = l.t().env.ledger().timestamp() + 1_000;
    let id = l.t().pool.create_line(&p);
    let rando = Address::generate(&l.t().env);
    assert_eq!(
        l.t().pool.try_close_line(&rando, &id),
        Err(Ok(Error::Unauthorized))
    );
    l.t().wait(1_000);
    l.b.prices(100_000, 100_000);
    assert_eq!(l.exec(id, USDC), Err(Error::LineInactive));
    l.t().pool.close_line(&rando, &id);
    assert_eq!(l.t().pool.committed_total(), 0, "capacity released");
}

#[test]
fn execute_requires_operator_auth() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    let id = l.house_line(&ex);
    l.exec(id, USDC).unwrap();
    assert_eq!(l.t().env.auths()[0].0, l.op);
}

#[test]
fn capacity_rules_on_line_creation() {
    let l = lines_setup(); // A_s 20k + A_j 5k = 25k capacity at 1×; collateral cap 30k
    let ex = l.executor(2, 0);
    assert_eq!(
        l.t()
            .pool
            .try_create_line(&l.params(&ex, 25_000 * USDC + 1, USDC, 0)),
        Err(Ok(Error::CapacityExceeded))
    );
    l.t()
        .pool
        .create_line(&l.params(&ex, 20_000 * USDC, USDC, 0));
    // Collateral cap: 20k used of 30k, but pool capacity has only 5k left.
    assert_eq!(
        l.t()
            .pool
            .try_create_line(&l.params(&ex, 6_000 * USDC, USDC, 0)),
        Err(Ok(Error::CapacityExceeded))
    );
    assert_eq!(
        l.t().pool.collateral_exposure(&l.b.xlm),
        (20_000 * USDC, 30_000 * USDC)
    );
    // A collateral with no cap set can't take any line.
    let other = Address::generate(&l.t().env);
    let mut p = l.params(&ex, USDC, USDC, 0);
    p.collateral = other;
    assert_eq!(
        l.t().pool.try_create_line(&p),
        Err(Ok(Error::CapacityExceeded))
    );
}

#[test]
fn committed_lines_hold_junior_coverage() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    l.t()
        .pool
        .create_line(&l.params(&ex, 25_000 * USDC, USDC, 0));
    // Junior 5,000 must keep >= 10% x 25,000 committed = 2,500.
    l.t().wait(7 * 86_400);
    assert_eq!(
        l.t().pool.try_junior_withdraw(&l.junior, &(2_501 * USDC)),
        Err(Ok(Error::JuniorCoverageBreached))
    );
    l.t().pool.junior_withdraw(&l.junior, &(2_500 * USDC));
    // With junior at the floor, no new line fits.
    assert_eq!(
        l.t().pool.try_create_line(&l.params(&ex, USDC, USDC, 0)),
        Err(Ok(Error::CapacityExceeded))
    );
}

#[test]
fn invalid_line_params_rejected() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    let mut p = l.params(&ex, 1_000 * USDC, 100 * USDC, 0);
    p.mode = Mode::Hold;
    assert_eq!(
        l.t().pool.try_create_line(&p),
        Err(Ok(Error::ModeNotSupported))
    );
    let mut p = l.params(&ex, 1_000 * USDC, 2_000 * USDC, 0);
    assert_eq!(
        l.t().pool.try_create_line(&p),
        Err(Ok(Error::InvalidConfig))
    );
    p = l.params(&ex, 1_000 * USDC, 100 * USDC, 500);
    p.payer = None;
    assert_eq!(
        l.t().pool.try_create_line(&p),
        Err(Ok(Error::InvalidConfig))
    );
    p = l.params(&ex, 1_000 * USDC, 100 * USDC, 0);
    p.expiry = l.t().env.ledger().timestamp();
    assert_eq!(
        l.t().pool.try_create_line(&p),
        Err(Ok(Error::InvalidConfig))
    );
}

#[test]
fn premiums_stream_into_income_with_grace() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    // 10,000 notional at 10%/yr → 1,000/yr. Prefund 100 (~36.5 days).
    let id = l
        .t()
        .pool
        .create_line(&l.params(&ex, 10_000 * USDC, 1_000 * USDC, 1_000));
    assert_eq!(
        l.exec(id, USDC),
        Err(Error::PremiumExhausted),
        "never funded"
    );
    l.t().pool.fund_premium(&l.payer, &id, &(100 * USDC));
    assert_eq!(l.t().pool.prepaid_total(), 100 * USDC);
    l.assert_solvent();

    l.t().wait(73 * 86_400 / 10); // 7.3 days → 20 USDC earned
    let j0 = l.t().pool.junior_total_assets();
    assert_eq!(l.t().pool.accrue_premium(&id), 20 * USDC);
    assert_eq!(l.t().pool.fees_accrued(), 3 * USDC, "15% premium fee");
    assert!(l.t().pool.junior_total_assets() > j0);
    assert_eq!(l.t().pool.prepaid_total(), 80 * USDC);
    l.assert_solvent();

    // Run out the prepaid balance, then the grace period.
    l.t().wait(60 * 86_400);
    l.b.prices(100_000, 100_000);
    l.t().pool.accrue_premium(&id);
    assert_eq!(l.t().pool.line(&id).prepaid_premium, 0);
    assert_eq!(l.exec(id, USDC), Ok(0), "within grace");
    l.t().wait(86_401);
    l.b.prices(100_000, 100_000);
    assert_eq!(l.exec(id, USDC), Err(Error::PremiumExhausted));
    // Refunding the line restores it.
    l.t().pool.fund_premium(&l.payer, &id, &(10 * USDC));
    assert_eq!(l.exec(id, USDC), Ok(0));
    l.assert_solvent();
}

#[test]
fn closing_refunds_unearned_premium_to_payer() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    let id = l
        .t()
        .pool
        .create_line(&l.params(&ex, 10_000 * USDC, 1_000 * USDC, 1_000));
    l.t().pool.fund_premium(&l.payer, &id, &(100 * USDC));
    l.t().wait(73 * 86_400 / 10);
    let before = l.t().usdc.balance(&l.payer);
    let admin = l.t().pool.config().admin;
    assert_eq!(l.t().pool.close_line(&admin, &id), 80 * USDC);
    assert_eq!(l.t().usdc.balance(&l.payer), before + 80 * USDC);
    assert_eq!(l.t().pool.prepaid_total(), 0);
    assert_eq!(l.t().pool.committed_total(), 0);
    l.assert_solvent();
}

#[test]
fn execution_pulls_cash_from_adapter_when_short() {
    let l = lines_setup();
    let ex = l.executor(0, 50 * USDC);
    let id = l.house_line(&ex);
    let a = l.t().with_adapter(0, 24_000 * USDC); // pool keeps 1,000 cash
    assert_eq!(l.exec(id, 5_000 * USDC), Ok(50 * USDC));
    l.t().assert_solvent_with(&a);
}

#[test]
fn set_config_is_admin_only_and_bounded() {
    let t = setup();
    let mut c = t.pool.config();
    let admin = c.admin.clone();
    c.senior_cap = 10 * USDC;
    c.adapter_buffer_bps = 2_000;
    t.pool.set_config(&c);
    assert_eq!(t.env.auths()[0].0, admin);
    assert_eq!(t.pool.config(), c);
    // Ceilings still apply.
    let mut bad = c.clone();
    bad.fee_premium_bps = 2_501;
    assert_eq!(t.pool.try_set_config(&bad), Err(Ok(Error::InvalidConfig)));
    // usdc, admin and guardian can't change through set_config.
    for i in 0..3 {
        let mut b = c.clone();
        match i {
            0 => b.usdc = Address::generate(&t.env),
            1 => b.admin = Address::generate(&t.env),
            _ => b.guardian = Address::generate(&t.env),
        }
        assert_eq!(t.pool.try_set_config(&b), Err(Ok(Error::InvalidConfig)));
    }
    // The new cap is enforced.
    t.seed_junior(1_000);
    let s = t.user(100);
    assert!(t.pool.try_deposit(&s, &(11 * USDC)).is_err());
    t.env.set_auths(&[]);
    assert!(t.pool.try_set_config(&c).is_err());
}

#[test]
fn role_rotation_moves_power() {
    let t = setup();
    let old_admin = t.pool.config().admin;
    let g = Address::generate(&t.env);
    t.pool.set_guardian(&g);
    assert_eq!(t.env.auths()[0].0, old_admin);
    t.pool.set_paused(&true);
    assert_eq!(t.env.auths()[0].0, g);
    let a = Address::generate(&t.env);
    t.pool.set_admin(&a);
    assert_eq!(t.env.auths()[0].0, old_admin);
    let c = t.pool.config();
    assert_eq!((c.admin.clone(), c.guardian.clone()), (a.clone(), g));
    t.pool.set_config(&c);
    assert_eq!(t.env.auths()[0].0, a);
    t.env.set_auths(&[]);
    assert!(t.pool.try_set_admin(&old_admin).is_err());
    assert!(t.pool.try_set_guardian(&old_admin).is_err());
}

#[test]
fn upgrade_requires_admin() {
    let t = setup();
    t.env.set_auths(&[]);
    let h = soroban_sdk::BytesN::from_array(&t.env, &[1; 32]);
    assert!(t.pool.try_upgrade(&h).is_err());
}

// ------------------------------------------------------------------ adapter supply / harvest

impl T<'_> {
    /// Senior 20k, junior 5k, honest mock adapter (mode) with no funds yet.
    fn funded_with_adapter(&self, mode: u32) -> Address {
        self.seed_junior(5_000);
        for _ in 0..2 {
            let s = self.user(10_000);
            self.pool.deposit(&s, &(10_000 * USDC));
        }
        self.with_adapter(mode, 0)
    }
    fn assert_book(&self, adapter: &Address) {
        let cash = self.usdc.balance(&self.pool.address);
        let (principal, _) = self.pool.adapter_position();
        let owed = self.pool.obligations();
        assert!(
            cash + principal >= owed,
            "cash {cash} + principal {principal} < owed {owed}"
        );
        assert!(
            self.usdc.balance(adapter) >= principal,
            "adapter holds its principal"
        );
    }
}

#[test]
fn supply_to_adapter_keeps_the_buffer() {
    let t = setup();
    let a = t.funded_with_adapter(0);
    // 50% of 25,000 must stay in cash.
    assert_eq!(
        t.pool.try_supply_to_adapter(&(12_500 * USDC + 1)),
        Err(Ok(Error::BufferBreached))
    );
    t.env.set_auths(&[]); // permissionless
    assert_eq!(t.pool.supply_to_adapter(&(12_500 * USDC)), 12_500 * USDC);
    assert_eq!(t.usdc.balance(&a), 12_500 * USDC);
    assert_eq!(t.pool.adapter_position(), (12_500 * USDC, 0));
    t.assert_book(&a);
}

#[test]
fn harvest_books_only_what_arrives() {
    let t = setup();
    let a = t.funded_with_adapter(0);
    t.pool.supply_to_adapter(&(10_000 * USDC));
    t.usdc_admin.mint(&a, &(100 * USDC)); // Blend interest
    let before = t.pool.total_assets() + t.pool.junior_total_assets();
    assert_eq!(t.pool.harvest(), 100 * USDC);
    assert_eq!(
        t.pool.total_assets() + t.pool.junior_total_assets() + t.pool.fees_accrued(),
        before + 100 * USDC
    );
    assert_eq!(
        t.usdc.balance(&a),
        10_000 * USDC,
        "principal stays deployed"
    );
    assert_eq!(t.pool.harvest(), 0, "nothing new");
    t.assert_book(&a);
}

#[test]
fn harvest_ignores_an_adapter_that_claims_but_does_not_pay() {
    let t = setup();
    let a = t.funded_with_adapter(3);
    t.pool.supply_to_adapter(&(10_000 * USDC));
    t.usdc_admin.mint(&a, &(100 * USDC));
    let before = t.pool.total_assets();
    assert_eq!(t.pool.harvest(), 0);
    assert_eq!(t.pool.total_assets(), before);
}

#[test]
fn withdrawal_pulls_repay_principal_first_and_excess_waits_for_harvest() {
    let t = setup();
    let a = t.funded_with_adapter(0);
    t.pool.supply_to_adapter(&(12_500 * USDC));
    t.usdc_admin.mint(&a, &(50 * USDC));
    // Ask for more cash than the pool holds, forcing a pull from the adapter.
    let (p0, _) = t.pool.adapter_position();
    t.env.as_contract(&t.pool.address, || {
        crate::adapter::ensure_cash(&t.env, 12_500 * USDC + 1_000 * USDC).unwrap();
    });
    let (p1, y1) = t.pool.adapter_position();
    assert_eq!(p0 - p1, 1_000 * USDC, "principal repaid by what came back");
    assert_eq!(y1, 0);
    // Pull everything: the 50 above principal lands in yield cash, then harvest books it.
    t.env.as_contract(&t.pool.address, || {
        crate::adapter::ensure_cash(&t.env, 25_000 * USDC + 50 * USDC).unwrap();
    });
    assert_eq!(t.pool.adapter_position(), (0, 50 * USDC));
    assert_eq!(t.pool.harvest(), 50 * USDC);
    assert_eq!(t.pool.adapter_position(), (0, 0));
    t.assert_book(&a);
}

#[test]
fn recall_and_adapter_switch() {
    let t = setup();
    let a = t.funded_with_adapter(0);
    t.pool.supply_to_adapter(&(5_000 * USDC));
    let other = Address::generate(&t.env);
    assert_eq!(
        t.pool.try_set_adapter(&Some(other.clone())),
        Err(Ok(Error::AdapterInUse))
    );
    let rando = Address::generate(&t.env);
    assert_eq!(
        t.pool.try_recall_from_adapter(&rando, &(5_000 * USDC)),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        t.pool.recall_from_adapter(&t.guardian, &(5_000 * USDC)),
        5_000 * USDC
    );
    assert_eq!(t.env.auths()[0].0, t.guardian);
    assert_eq!(t.usdc.balance(&a), 0);
    t.pool.set_adapter(&Some(other));
}

#[test]
fn adapter_loss_write_down_hits_junior_first() {
    let t = setup();
    let a = t.funded_with_adapter(0);
    t.pool.supply_to_adapter(&(10_000 * USDC));
    assert_eq!(
        t.pool.try_write_down_adapter(&(10_000 * USDC + 1)),
        Err(Ok(Error::InvalidAmount))
    );
    // Blend bad debt: the adapter lost 1,000.
    t.env.as_contract(&a, || {
        t.usdc
            .transfer(&a, Address::generate(&t.env), &(1_000 * USDC));
    });
    let (s0, j0) = (t.pool.total_assets(), t.pool.junior_total_assets());
    t.pool.write_down_adapter(&(1_000 * USDC));
    assert_eq!(t.env.auths()[0].0, t.pool.config().admin);
    assert_eq!(t.pool.junior_total_assets(), j0 - 1_000 * USDC);
    assert_eq!(t.pool.total_assets(), s0);
    assert_eq!(t.pool.adapter_position().0, 9_000 * USDC);
    t.assert_book(&a);
}

#[test]
fn fees_and_prepaid_are_never_lent_out() {
    let t = setup();
    let a = t.funded_with_adapter(0);
    // Premium income creates 150 of fees owed in cash.
    t.income(IncomeKind::Premium, 1_000 * USDC);
    let fees = t.pool.fees_accrued();
    assert!(fees > 0);
    let tranche = t.pool.total_assets() + t.pool.junior_total_assets();
    let cash = t.usdc.balance(&t.pool.address);
    let max = cash - (tranche + 1) / 2 - fees;
    assert_eq!(
        t.pool.try_supply_to_adapter(&(max + 1)),
        Err(Ok(Error::BufferBreached))
    );
    t.pool.supply_to_adapter(&max);
    t.assert_book(&a);
}

#[test]
fn supply_blocked_while_paused_but_recall_is_not() {
    let t = setup();
    t.funded_with_adapter(0);
    t.pool.supply_to_adapter(&USDC);
    t.pool.set_paused(&true);
    assert_eq!(t.pool.try_supply_to_adapter(&USDC), Err(Ok(Error::Paused)));
    assert_eq!(t.pool.recall_from_adapter(&t.guardian, &USDC), USDC);
}

// ------------------------------------------------------------------ stateful fuzz (docs/INVARIANTS.md)

/// Deterministic xorshift64* so failures reproduce from the printed seed.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn amount(&mut self, max_usdc: i128) -> i128 {
        // Mix of dust, round and large amounts.
        match self.below(4) {
            0 => 1 + self.below(1_000) as i128,
            1 => (1 + self.below(max_usdc as u64) as i128) * USDC,
            _ => 1 + self.below((max_usdc * USDC) as u64) as i128,
        }
    }
}

fn check_invariants(t: &T, seniors: &[Address], juniors: &[Address], adapter: &Address, ctx: &str) {
    let cash = t.usdc.balance(&t.pool.address);
    let (principal, yield_cash) = t.pool.adapter_position();
    let owed = t.pool.obligations();
    // INV-1 solvency: cash + adapter principal ≥ everything owed.
    assert!(
        cash + principal >= owed,
        "{ctx}: INV-1 cash {cash} + principal {principal} < owed {owed}"
    );
    // INV-2 unbooked adapter yield is held in cash.
    assert!(
        cash >= yield_cash,
        "{ctx}: INV-2 yield cash {yield_cash} not in cash {cash}"
    );
    for (tranche, users, supply, assets) in [
        (
            "senior",
            seniors,
            t.pool.total_supply(),
            t.pool.total_assets(),
        ),
        (
            "junior",
            juniors,
            t.pool.junior_total_supply(),
            t.pool.junior_total_assets(),
        ),
    ] {
        // INV-3 non-negative ledgers.
        assert!(
            supply >= 0 && assets >= 0,
            "{ctx}: INV-3 {tranche} supply {supply} assets {assets}"
        );
        let bal = |u: &Address| {
            if tranche == "senior" {
                t.pool.balance(u)
            } else {
                t.pool.junior_balance(u)
            }
        };
        // INV-4 share conservation: holders' shares sum to tranche supply.
        let sum: i128 = users.iter().map(bal).sum();
        assert_eq!(sum, supply, "{ctx}: INV-4 {tranche} shares");
        // INV-5 claims ≤ assets: everyone redeeming at once is covered.
        let claims: i128 = users
            .iter()
            .map(|u| {
                let s = bal(u);
                if s == 0 {
                    0
                } else if tranche == "senior" {
                    t.pool.preview_redeem(&s)
                } else {
                    t.pool.junior_convert_to_assets(&s)
                }
            })
            .sum();
        assert!(
            claims <= assets,
            "{ctx}: INV-5 {tranche} claims {claims} > assets {assets}"
        );
    }
    // INV-6 the (honest) adapter holds at least the principal it owes.
    assert!(
        t.usdc.balance(adapter) >= principal,
        "{ctx}: INV-6 adapter short"
    );
    assert!(
        t.pool.fees_accrued() >= 0 && t.pool.prepaid_total() >= 0,
        "{ctx}: INV-3 buckets"
    );
}

fn fuzz_run(seed: u64, steps: usize) {
    let t = setup();
    t.env.cost_estimate().budget().reset_unlimited();
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let seniors: std::vec::Vec<Address> = (0..3).map(|_| t.user(1_000_000)).collect();
    let juniors: std::vec::Vec<Address> = (0..3).map(|_| t.user(1_000_000)).collect();
    let adapter = t.with_adapter(0, 0);
    for step in 0..steps {
        let op = r.below(11);
        let s = &seniors[r.below(3) as usize];
        let j = &juniors[r.below(3) as usize];
        match op {
            0 => {
                let _ = t.pool.try_deposit(s, &r.amount(12_000));
            }
            1 => {
                let b = t.pool.balance(s);
                if b > 0 {
                    let _ = t.pool.try_redeem(s, &(1 + r.below(b as u64) as i128));
                }
            }
            2 => {
                let _ = t.pool.try_junior_deposit(j, &r.amount(8_000));
            }
            3 => {
                let b = t.pool.junior_balance(j);
                if b > 0 {
                    let _ = t
                        .pool
                        .try_junior_redeem(j, &(1 + r.below(b as u64) as i128));
                }
            }
            4 => {
                let k = [IncomeKind::Base, IncomeKind::Premium, IncomeKind::Discount]
                    [r.below(3) as usize];
                if t.pool.total_assets() + t.pool.junior_total_assets() > 0 {
                    t.income(k, r.amount(500));
                }
            }
            5 => {
                // Realized loss up to 30% of tranche assets, paid out of cash.
                let book = t.pool.total_assets() + t.pool.junior_total_assets();
                let cash = t.usdc.balance(&t.pool.address)
                    - t.pool.fees_accrued()
                    - t.pool.adapter_position().1;
                let cap = (book * 3 / 10).min(cash);
                if cap > 0 {
                    t.loss(1 + r.below(cap as u64) as i128);
                }
            }
            6 => t.wait(r.below(7_200)),
            7 => {
                let _ = t.pool.try_supply_to_adapter(&r.amount(10_000));
            }
            8 => {
                t.usdc_admin.mint(&adapter, &r.amount(50));
                t.pool.harvest();
            }
            9 => {
                let _ = t
                    .pool
                    .try_recall_from_adapter(&t.guardian, &r.amount(10_000));
            }
            _ => {
                let _ = t.pool.try_add_profit(s, &r.amount(100));
            }
        }
        check_invariants(
            &t,
            &seniors,
            &juniors,
            &adapter,
            &std::format!("seed {seed} step {step} op {op}"),
        );
    }
    // Everyone can leave: after the cooldown, every holder redeems in full without error,
    // and the pool is left owing nothing but fees (and dust from rounding).
    t.wait(3_600);
    let _ = t.pool.try_recall_from_adapter(&t.guardian, &i128::MAX);
    t.pool.harvest();
    for s in &seniors {
        let b = t.pool.balance(s);
        if b > 0 {
            t.pool.redeem(s, &b);
        }
    }
    for j in &juniors {
        let b = t.pool.junior_balance(j);
        if b > 0 {
            if let Err(e) = t.pool.try_junior_redeem(j, &b) {
                panic!(
                    "seed {seed}: final junior exit failed {e:?}; senior assets {} shares {}, junior assets {} shares {}, committed {}",
                    t.pool.total_assets(), t.pool.total_supply(),
                    t.pool.junior_total_assets(), t.pool.junior_total_supply(), t.pool.committed_total()
                );
            }
        }
    }
    check_invariants(
        &t,
        &seniors,
        &juniors,
        &adapter,
        &std::format!("seed {seed} final"),
    );
    assert_eq!(
        t.pool.total_supply() + t.pool.junior_total_supply(),
        0,
        "seed {seed}: all shares burned"
    );
}

#[test]
fn fuzz_stateful_invariants() {
    let seeds: u64 = std::env::var("NECTAR_FUZZ_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let steps: usize = std::env::var("NECTAR_FUZZ_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120);
    for seed in 0..seeds {
        fuzz_run(seed, steps);
    }
}

#[test]
fn last_junior_can_exit_past_orphaned_senior_dust() {
    // Regression for a liveness bug found by the stateful fuzz (seed 0): rounding left
    // 128,749 units of senior assets with zero senior shares, and the junior ratio check then
    // blocked the final junior exit forever.
    let t = setup();
    let j = t.seed_junior(5_000);
    let s = t.user(1_000);
    t.pool.deposit(&s, &(1_000 * USDC));
    t.wait(3_600);
    t.pool.redeem(&s, &t.pool.balance(&s));
    // Put dust in the senior ledger with no owner (as rounding does over many operations).
    t.env.as_contract(&t.pool.address, || {
        let mut st = crate::storage::tranche(&t.env, Tranche::Senior);
        st.assets += 128_749;
        crate::storage::set_tranche(&t.env, Tranche::Senior, &st);
    });
    t.usdc_admin.mint(&t.pool.address, &128_749);
    assert_eq!(t.pool.total_supply(), 0);
    assert!(t.pool.total_assets() > 0);
    t.pool.junior_redeem(&j, &t.pool.junior_balance(&j));
    assert_eq!(t.pool.junior_total_supply(), 0);
}

#[path = "test_prebeta.rs"]
mod prebeta;

#[path = "test_audit_gov.rs"]
mod audit_gov;
