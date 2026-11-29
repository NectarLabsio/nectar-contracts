//! Income waterfall and loss allocation (spec §4.3, §4.4).
//!
//! Every split conserves value exactly: `fee + keeper + senior + junior == gross`.
//! The protocol fee and keeper share are floored, and the junior slice is floored,
//! so senior absorbs rounding dust. Senior always gets at least its pro-rata share.
//! Losses hit junior to zero before senior is touched.

use soroban_sdk::{contracttype, Env};

use crate::errors::Error;
use crate::math::{mul_div, Rounding};
use crate::storage::{self, Config, Tranche};

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum IncomeKind {
    /// Adapter growth. Split pro rata to `A_s : A_j`.
    Base = 0,
    /// Commitment-line premiums. Junior weighted by `w_j`.
    Premium = 1,
    /// Realized liquidation discount. Keeper share first, then weighted by `w_j`.
    Discount = 2,
    /// Launch Boost (`add_profit`): senior only, no fee.
    Boost = 3,
}

#[contracttype]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Split {
    pub fee: i128,
    pub keeper: i128,
    pub senior: i128,
    pub junior: i128,
}

#[contracttype]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LossSplit {
    pub junior_hit: i128,
    pub senior_hit: i128,
    /// Shortfall larger than both tranches (should be impossible under the capacity rules).
    pub uncovered: i128,
}

fn bps_floor(v: i128, bps: u32) -> Result<i128, Error> {
    mul_div(v, bps as i128, 10_000, Rounding::Floor)
}

/// Pure split of `gross` income given the tranche sizes. No storage access.
pub fn split(
    cfg: &Config,
    kind: IncomeKind,
    gross: i128,
    a_s: i128,
    a_j: i128,
) -> Result<Split, Error> {
    if gross < 0 || a_s < 0 || a_j < 0 {
        return Err(Error::InvalidAmount);
    }
    let (fee_bps, keeper_bps, junior_weight) = match kind {
        IncomeKind::Base => (cfg.fee_base_bps, 0, 1),
        IncomeKind::Premium => (cfg.fee_premium_bps, 0, cfg.junior_weight),
        IncomeKind::Discount => (cfg.fee_discount_bps, cfg.keeper_bps, cfg.junior_weight),
        IncomeKind::Boost => (0, 0, 0),
    };
    let fee = bps_floor(gross, fee_bps)?;
    let keeper = bps_floor(gross, keeper_bps)?;
    let net = gross - fee - keeper;

    let w_j = (a_j)
        .checked_mul(junior_weight as i128)
        .ok_or(Error::MathOverflow)?;
    let denom = a_s.checked_add(w_j).ok_or(Error::MathOverflow)?;
    let (senior, junior) = if denom == 0 {
        // No eligible depositors: the protocol keeps the income rather than stranding it.
        return Ok(Split {
            fee: fee + net,
            keeper,
            senior: 0,
            junior: 0,
        });
    } else {
        let junior = mul_div(net, w_j, denom, Rounding::Floor)?;
        (net - junior, junior)
    };
    Ok(Split {
        fee,
        keeper,
        senior,
        junior,
    })
}

/// Pure loss allocation: junior first, then senior.
pub fn allocate_loss(amount: i128, a_s: i128, a_j: i128) -> Result<LossSplit, Error> {
    if amount < 0 || a_s < 0 || a_j < 0 {
        return Err(Error::InvalidAmount);
    }
    let junior_hit = amount.min(a_j);
    let senior_hit = (amount - junior_hit).min(a_s);
    Ok(LossSplit {
        junior_hit,
        senior_hit,
        uncovered: amount - junior_hit - senior_hit,
    })
}

/// Credit `gross` income that the pool already holds as cash. Returns the split, so the
/// caller can pay `split.keeper` to the operator. Fees stay in the pool as `fees_accrued`.
pub fn apply_income(env: &Env, kind: IncomeKind, gross: i128) -> Result<Split, Error> {
    let cfg = storage::config(env);
    let mut s = storage::tranche(env, Tranche::Senior);
    let mut j = storage::tranche(env, Tranche::Junior);
    let sp = split(&cfg, kind, gross, s.assets, j.assets)?;
    s.assets = s.assets.checked_add(sp.senior).ok_or(Error::MathOverflow)?;
    j.assets = j.assets.checked_add(sp.junior).ok_or(Error::MathOverflow)?;
    let fees = storage::fees_accrued(env)
        .checked_add(sp.fee)
        .ok_or(Error::MathOverflow)?;
    storage::set_tranche(env, Tranche::Senior, &s);
    storage::set_tranche(env, Tranche::Junior, &j);
    storage::set_fees_accrued(env, fees);
    crate::events::Income {
        kind: kind as u32,
        gross,
        fee: sp.fee,
        keeper: sp.keeper,
        senior: sp.senior,
        junior: sp.junior,
    }
    .publish(env);
    Ok(sp)
}

/// Write down a realized shortfall. `source` identifies the origin for indexers
/// (0 = execution, 1 = escrow sale, 2 = adapter impairment).
// Wired into execute (#4) and adapter checkpoints (#8); exercised by tests until then.
#[cfg_attr(not(test), allow(dead_code))]
pub fn apply_loss(env: &Env, source: u32, amount: i128) -> Result<LossSplit, Error> {
    let mut s = storage::tranche(env, Tranche::Senior);
    let mut j = storage::tranche(env, Tranche::Junior);
    let ls = allocate_loss(amount, s.assets, j.assets)?;
    j.assets -= ls.junior_hit;
    s.assets -= ls.senior_hit;
    storage::set_tranche(env, Tranche::Senior, &s);
    storage::set_tranche(env, Tranche::Junior, &j);
    crate::events::LossRealized {
        source,
        amount,
        junior_hit: ls.junior_hit,
        senior_hit: ls.senior_hit,
        uncovered: ls.uncovered,
    }
    .publish(env);
    Ok(ls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::{testutils::Address as _, Address, Env};

    fn cfg() -> Config {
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

    fn sum(s: &Split) -> i128 {
        s.fee + s.keeper + s.senior + s.junior
    }

    #[test]
    fn base_yield_is_pro_rata() {
        let s = split(&cfg(), IncomeKind::Base, 1_000, 900, 100).unwrap();
        assert_eq!(
            s,
            Split {
                fee: 0,
                keeper: 0,
                senior: 900,
                junior: 100
            }
        );
    }

    #[test]
    fn premium_weights_junior_three_to_one() {
        // net 850; junior weight 3·100=300 of 900+300 → 212 (floored), senior 638.
        let s = split(&cfg(), IncomeKind::Premium, 1_000, 900, 100).unwrap();
        assert_eq!(s.fee, 150);
        assert_eq!(s.junior, 212);
        assert_eq!(s.senior, 638);
        assert_eq!(sum(&s), 1_000);
    }

    #[test]
    fn discount_pays_keeper_and_fee_off_gross() {
        let s = split(&cfg(), IncomeKind::Discount, 1_000, 900, 100).unwrap();
        assert_eq!((s.fee, s.keeper), (100, 100));
        assert_eq!(s.junior, 200); // 800·300/1200
        assert_eq!(s.senior, 600);
    }

    #[test]
    fn boost_is_senior_only_and_fee_free() {
        let s = split(&cfg(), IncomeKind::Boost, 1_000, 900, 100).unwrap();
        assert_eq!(
            s,
            Split {
                fee: 0,
                keeper: 0,
                senior: 1_000,
                junior: 0
            }
        );
    }

    #[test]
    fn empty_pool_routes_income_to_protocol() {
        let s = split(&cfg(), IncomeKind::Premium, 1_000, 0, 0).unwrap();
        assert_eq!(s.fee, 1_000);
        assert_eq!(sum(&s), 1_000);
    }

    #[test]
    fn junior_only_pool_gets_all_net() {
        let s = split(&cfg(), IncomeKind::Discount, 1_000, 0, 50).unwrap();
        assert_eq!(s.junior, 800);
        assert_eq!(s.senior, 0);
    }

    #[test]
    fn conserves_value_across_grid() {
        let c = cfg();
        let grosses = [0i128, 1, 2, 3, 7, 999, 1_000_001, 123_456_789_012];
        let states = [
            (0i128, 0i128),
            (1, 0),
            (0, 1),
            (1, 1),
            (9, 1),
            (1_000_000, 7),
            (3, 50_000_000),
        ];
        for kind in [
            IncomeKind::Base,
            IncomeKind::Premium,
            IncomeKind::Discount,
            IncomeKind::Boost,
        ] {
            for g in grosses {
                for (a_s, a_j) in states {
                    let s = split(&c, kind, g, a_s, a_j).unwrap();
                    assert_eq!(sum(&s), g, "{kind:?} g={g} s={a_s} j={a_j}");
                    assert!(s.fee >= 0 && s.keeper >= 0 && s.senior >= 0 && s.junior >= 0);
                    // Senior never gets less than its pro-rata share of net (junior weight ≥ 1 only shifts toward junior
                    // proportionally to w_j; check junior never exceeds its weighted share).
                    let net = g - s.fee - s.keeper;
                    if a_s + a_j > 0 && kind != IncomeKind::Boost && a_s > 0 {
                        let w = if kind == IncomeKind::Base {
                            1
                        } else {
                            c.junior_weight as i128
                        };
                        assert!(s.junior * (a_s + w * a_j) <= net * w * a_j);
                    }
                }
            }
        }
    }

    #[test]
    fn negative_inputs_rejected() {
        assert_eq!(
            split(&cfg(), IncomeKind::Base, -1, 1, 1),
            Err(Error::InvalidAmount)
        );
        assert_eq!(allocate_loss(-1, 1, 1), Err(Error::InvalidAmount));
    }

    #[test]
    fn losses_hit_junior_first() {
        assert_eq!(
            allocate_loss(30, 100, 50).unwrap(),
            LossSplit {
                junior_hit: 30,
                senior_hit: 0,
                uncovered: 0
            }
        );
        assert_eq!(
            allocate_loss(80, 100, 50).unwrap(),
            LossSplit {
                junior_hit: 50,
                senior_hit: 30,
                uncovered: 0
            }
        );
        assert_eq!(
            allocate_loss(200, 100, 50).unwrap(),
            LossSplit {
                junior_hit: 50,
                senior_hit: 100,
                uncovered: 50
            }
        );
    }
}
