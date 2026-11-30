//! Property tests (proptest) for the pure share math, income waterfall and loss allocation.
//! Each property is listed in docs/INVARIANTS.md.
extern crate std;

use crate::income::{allocate_loss, split, IncomeKind};
use crate::math::*;
use crate::storage::Config;
use proptest::prelude::*;
use soroban_sdk::{testutils::Address as _, Address, Env};

const MAX: i128 = 1_000_000_000_000_000; // 1e15 = 100M USDC at 7 decimals

fn cfg(fee_base: u32, fee_premium: u32, fee_discount: u32, keeper: u32, w: u32) -> Config {
    let env = Env::default();
    Config {
        usdc: Address::generate(&env),
        admin: Address::generate(&env),
        guardian: Address::generate(&env),
        senior_cap: 0,
        junior_cap: 0,
        senior_daily_limit: 0,
        cooldown_secs: 0,
        min_coverage_bps: 1_000,
        min_junior_ratio_bps: 1_000,
        fee_base_bps: fee_base,
        fee_premium_bps: fee_premium,
        fee_discount_bps: fee_discount,
        keeper_bps: keeper,
        junior_weight: w,
        capacity_bps: 10_000,
        premium_grace_secs: 0,
        adapter_buffer_bps: 5_000,
    }
}

fn kind(k: u32) -> IncomeKind {
    match k % 4 {
        0 => IncomeKind::Base,
        1 => IncomeKind::Premium,
        2 => IncomeKind::Discount,
        _ => IncomeKind::Boost,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    /// INV-S1: depositing then redeeming the minted shares never returns more than was paid.
    #[test]
    fn deposit_redeem_never_profits(a in 0..MAX, s in 0..MAX, x in 1..MAX / 10) {
        let sh = shares_for_deposit(x, a, s).unwrap();
        prop_assume!(sh > 0);
        let back = assets_for_redeem(sh, a + x, s + sh).unwrap();
        prop_assert!(back <= x, "back {} > paid {}", back, x);
    }

    /// INV-S2: minting then withdrawing the paid amount burns at least the minted shares.
    #[test]
    fn mint_withdraw_never_profits(a in 0..MAX, s in 0..MAX, sh in 1..MAX / 10) {
        let cost = assets_for_mint(sh, a, s).unwrap();
        prop_assume!(cost > 0);
        let burn = shares_for_withdraw(cost, a + cost, s + sh).unwrap();
        prop_assert!(burn >= sh, "burn {} < minted {}", burn, sh);
    }

    /// INV-S3: holders' combined redeemable claim never exceeds tranche assets.
    #[test]
    fn combined_claims_are_solvent(a in 0..MAX, parts in prop::collection::vec(1..MAX / 100, 1..12)) {
        let s: i128 = parts.iter().sum();
        let total: i128 = parts.iter().map(|p| assets_for_redeem(*p, a, s).unwrap()).sum();
        prop_assert!(total <= a, "claims {} > assets {}", total, a);
    }

    /// INV-S4: redeeming holders one after another never drives assets or shares negative.
    #[test]
    fn sequential_exits_stay_non_negative(a in 0..MAX, parts in prop::collection::vec(1..MAX / 100, 1..12)) {
        let (mut aa, mut ss): (i128, i128) = (a, parts.iter().sum());
        for p in parts {
            let out = assets_for_redeem(p, aa, ss).unwrap();
            aa -= out;
            ss -= p;
            prop_assert!(aa >= 0 && ss >= 0);
        }
    }

    /// INV-S5: mul_div matches exact arithmetic for both roundings.
    #[test]
    fn mul_div_exact(a in 0..MAX, b in 0..MAX, d in 1..MAX) {
        let p = (a as u128) * (b as u128);
        let floor = (p / d as u128) as i128;
        let ceil = p.div_ceil(d as u128) as i128;
        prop_assert_eq!(mul_div(a, b, d, Rounding::Floor).unwrap(), floor);
        prop_assert_eq!(mul_div(a, b, d, Rounding::Ceil).unwrap(), ceil);
    }

    /// INV-W1: the waterfall distributes exactly the gross amount, nothing negative.
    /// INV-W2: fee and keeper never exceed their configured share while someone is eligible;
    ///         with no eligible depositor the net goes to the protocol (never stranded).
    /// INV-W3: junior earns at least senior's per-dollar return (±1 unit) for weighted kinds
    ///         (Base w=1, Premium/Discount w≥1); a Boost pays senior only.
    #[test]
    fn waterfall_conserves_and_weights(
        k in 0u32..4, gross in 0..MAX, a_s in 0..MAX, a_j in 0..MAX,
        fb in 0u32..=1_000, fp in 0u32..=2_500, fd in 0u32..=2_000, kb in 0u32..=2_500, w in 1u32..=5,
    ) {
        let c = cfg(fb, fp, fd, kb, w);
        let kd = kind(k);
        let sp = split(&c, kd, gross, a_s, a_j).unwrap();
        prop_assert!(sp.fee >= 0 && sp.keeper >= 0 && sp.senior >= 0 && sp.junior >= 0);
        prop_assert_eq!(sp.fee + sp.keeper + sp.senior + sp.junior, gross);
        let (fee_bps, keeper_bps, w_eff) = match kd {
            IncomeKind::Base => (fb, 0, 1),
            IncomeKind::Premium => (fp, 0, w),
            IncomeKind::Discount => (fd, kb, w),
            IncomeKind::Boost => (0, 0, 0),
        };
        let eligible = a_s + a_j * w_eff as i128 > 0;
        prop_assert_eq!(sp.keeper, mul_div(gross, keeper_bps as i128, 10_000, Rounding::Floor).unwrap());
        if eligible {
            prop_assert_eq!(sp.fee, mul_div(gross, fee_bps as i128, 10_000, Rounding::Floor).unwrap());
        } else {
            prop_assert_eq!(sp.fee, gross - sp.keeper);
        }
        if a_s > 0 && a_j > 0 && w_eff > 0 {
            prop_assert!((sp.junior + 1) * a_s >= (sp.senior - 1) * a_j,
                "junior/$ below senior/$: j {} a_j {} s {} a_s {}", sp.junior, a_j, sp.senior, a_s);
        }
        if w_eff == 0 || a_j == 0 { prop_assert_eq!(sp.junior, 0); }
        if a_s == 0 { prop_assert_eq!(sp.senior, 0); }
    }

    /// INV-L1: losses are fully accounted, junior first, then senior, then uncovered.
    #[test]
    fn loss_is_junior_first(amount in 0..MAX, a_s in 0..MAX, a_j in 0..MAX) {
        let l = allocate_loss(amount, a_s, a_j).unwrap();
        prop_assert_eq!(l.junior_hit + l.senior_hit + l.uncovered, amount);
        prop_assert_eq!(l.junior_hit, amount.min(a_j));
        prop_assert_eq!(l.senior_hit, (amount - l.junior_hit).min(a_s));
        prop_assert!(l.uncovered == 0 || (l.junior_hit == a_j && l.senior_hit == a_s));
    }
}
