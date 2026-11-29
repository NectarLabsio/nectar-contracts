//! Share math (spec §4.1). Every conversion rounds in the pool's favour:
//! - assets → shares when the user deposits: floor (user gets fewer shares)
//! - shares → assets when the user redeems: floor (user gets fewer assets)
//! - shares → assets when the user mints: ceil (user pays more)
//! - assets → shares when the user withdraws: ceil (user burns more shares)
//!
//! The virtual offset (10^6 virtual shares and 10^6 virtual assets per tranche)
//! makes first-depositor inflation attacks uneconomic. NectarPool also tracks
//! assets in internal ledgers rather than the token balance, so direct token
//! donations do not move the share price at all.
//!
//! Below a price of 1 the offset formula alone would let real holders' combined claim
//! exceed `A` (by < offset). So the exit side (redeem/withdraw) takes the pool-favourable
//! result of the offset formula and the exact pro-rata formula (`sh·A/S`, `x·S/A`,
//! defined when `A > 0 && S > 0`). Real claims therefore never exceed `A` (solvency).
//! Entry (deposit/mint) stays on the offset model, so no round trip can profit. Above a
//! price of 1 the virtual shares absorb at most `offset·(p−1)` units per tranche: dust.

use crate::errors::Error;

pub const VIRTUAL_OFFSET: i128 = 1_000_000;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Rounding {
    Floor,
    Ceil,
}

/// `a * b / d` with explicit rounding. All inputs must be non-negative and `d > 0`.
pub fn mul_div(a: i128, b: i128, d: i128, rounding: Rounding) -> Result<i128, Error> {
    if a < 0 || b < 0 || d <= 0 {
        return Err(Error::MathOverflow);
    }
    let p = a.checked_mul(b).ok_or(Error::MathOverflow)?;
    let q = p / d;
    match rounding {
        Rounding::Floor => Ok(q),
        Rounding::Ceil => {
            if p % d == 0 {
                Ok(q)
            } else {
                q.checked_add(1).ok_or(Error::MathOverflow)
            }
        }
    }
}

/// shares = assets · (S + offset) / (A + offset)
pub fn to_shares(
    assets: i128,
    total_assets: i128,
    total_shares: i128,
    r: Rounding,
) -> Result<i128, Error> {
    let s = total_shares
        .checked_add(VIRTUAL_OFFSET)
        .ok_or(Error::MathOverflow)?;
    let a = total_assets
        .checked_add(VIRTUAL_OFFSET)
        .ok_or(Error::MathOverflow)?;
    mul_div(assets, s, a, r)
}

/// assets = shares · (A + offset) / (S + offset)
pub fn to_assets(
    shares: i128,
    total_assets: i128,
    total_shares: i128,
    r: Rounding,
) -> Result<i128, Error> {
    let s = total_shares
        .checked_add(VIRTUAL_OFFSET)
        .ok_or(Error::MathOverflow)?;
    let a = total_assets
        .checked_add(VIRTUAL_OFFSET)
        .ok_or(Error::MathOverflow)?;
    mul_div(shares, a, s, r)
}

fn pro_rata_defined(a: i128, s: i128) -> bool {
    a > 0 && s > 0
}

/// Shares minted for a deposit of `x` assets: offset formula, floored.
/// Entry stays on the offset model so deposit→redeem is a consistent round trip.
pub fn shares_for_deposit(x: i128, a: i128, s: i128) -> Result<i128, Error> {
    to_shares(x, a, s, Rounding::Floor)
}

/// Assets charged to mint `sh` shares: offset formula, rounded up.
pub fn assets_for_mint(sh: i128, a: i128, s: i128) -> Result<i128, Error> {
    to_assets(sh, a, s, Rounding::Ceil)
}

/// Assets paid for redeeming `sh` shares: min(offset, pro-rata), floored. Also used for valuation.
pub fn assets_for_redeem(sh: i128, a: i128, s: i128) -> Result<i128, Error> {
    let v = to_assets(sh, a, s, Rounding::Floor)?;
    if pro_rata_defined(a, s) {
        Ok(v.min(mul_div(sh, a, s, Rounding::Floor)?))
    } else if s > 0 {
        // A == 0 with shares outstanding: the shares are worth nothing (normally epoch-reset away).
        Ok(0)
    } else {
        Ok(v)
    }
}

/// Shares burned to withdraw exactly `x` assets: max(offset, pro-rata), rounded up.
pub fn shares_for_withdraw(x: i128, a: i128, s: i128) -> Result<i128, Error> {
    let v = to_shares(x, a, s, Rounding::Ceil)?;
    if pro_rata_defined(a, s) {
        Ok(v.max(mul_div(x, s, a, Rounding::Ceil)?))
    } else {
        Ok(v)
    }
}

/// `value * bps / 10_000`, rounded up. Used for minimum-requirement checks, so
/// that rounding makes the requirement stricter, never looser.
pub fn bps_ceil(value: i128, bps: u32) -> Result<i128, Error> {
    mul_div(value, bps as i128, 10_000, Rounding::Ceil)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_tranche_is_one_to_one() {
        assert_eq!(to_shares(1_234_567, 0, 0, Rounding::Floor), Ok(1_234_567));
        assert_eq!(to_assets(1_234_567, 0, 0, Rounding::Floor), Ok(1_234_567));
    }

    #[test]
    fn ceil_and_floor_differ_only_on_remainder() {
        assert_eq!(mul_div(10, 1, 3, Rounding::Floor), Ok(3));
        assert_eq!(mul_div(10, 1, 3, Rounding::Ceil), Ok(4));
        assert_eq!(mul_div(9, 1, 3, Rounding::Ceil), Ok(3));
    }

    #[test]
    fn rejects_negative_and_zero_divisor() {
        assert_eq!(mul_div(-1, 1, 1, Rounding::Floor), Err(Error::MathOverflow));
        assert_eq!(mul_div(1, 1, 0, Rounding::Floor), Err(Error::MathOverflow));
    }

    #[test]
    fn overflow_is_an_error_not_a_wrap() {
        assert_eq!(
            mul_div(i128::MAX, 2, 1, Rounding::Floor),
            Err(Error::MathOverflow)
        );
    }

    /// Depositing then redeeming never returns more than was deposited, across
    /// a grid of pool states (including heavily appreciated and impaired ones).
    #[test]
    fn round_trip_never_profits() {
        const U: i128 = 10_000_000;
        let states: [(i128, i128); 7] = [
            (0, 0),
            (1, 1),
            (1_000 * U, 1_000 * U),
            (1_337 * U, 1_000 * U),
            (999 * U, 1_000 * U),
            (1, 1_000 * U),
            (50_000 * U, 3),
        ];
        let amounts: [i128; 6] = [1, 7, 999_999, 1_000_001, 12_345 * U + 6_789_012, 50_000 * U];
        for (a, s) in states {
            for x in amounts {
                let sh = to_shares(x, a, s, Rounding::Floor).unwrap();
                let back = to_assets(sh, a + x, s + sh, Rounding::Floor).unwrap();
                assert!(back <= x, "state=({a},{s}) x={x} sh={sh} back={back}");
                // Mint path: pay ceil for `x` shares, then redeem them at the new state.
                let cost = to_assets(x, a, s, Rounding::Ceil).unwrap();
                let back2 = to_assets(x, a + cost, s + x, Rounding::Floor).unwrap();
                assert!(
                    back2 <= cost,
                    "mint state=({a},{s}) x={x} cost={cost} back={back2}"
                );
                // Withdraw path: burning ceil shares for `y` assets never burns fewer than redeem would need.
                let y = back.min(a);
                if y > 0 {
                    let burn = to_shares(y, a, s, Rounding::Ceil).unwrap();
                    assert!(to_assets(burn, a, s, Rounding::Floor).unwrap() >= y || s == 0);
                }
            }
        }
    }

    /// Holders' combined claim never exceeds the ledger, at any price, and no
    /// deposit→redeem or mint→redeem round trip profits.
    #[test]
    fn user_conversions_are_solvent_and_non_profitable() {
        const U: i128 = 10_000_000;
        let states: [(i128, i128); 9] = [
            (0, 0),
            (1, 1),
            (1_000 * U, 1_000 * U),
            (1_337 * U, 1_000 * U),
            (700 * U, 1_000 * U),
            (1, 1_000 * U),
            (50_000 * U, 3),
            (7_000_000_001, 9_999_999_999),
            (123, 456_789),
        ];
        let amounts: [i128; 7] = [
            1,
            2,
            7,
            999_999,
            1_000_001,
            12_345 * U + 6_789_012,
            50_000 * U,
        ];
        for (a, s) in states {
            // Solvency: all outstanding shares redeem for at most A.
            assert!(assets_for_redeem(s, a, s).unwrap() <= a, "state ({a},{s})");
            for x in amounts {
                let sh = shares_for_deposit(x, a, s).unwrap();
                if sh > 0 {
                    let back = assets_for_redeem(sh, a + x, s + sh).unwrap();
                    assert!(back <= x, "deposit ({a},{s}) x={x} back={back}");
                    assert!(assets_for_redeem(s + sh, a + x, s + sh).unwrap() <= a + x);
                }
                let cost = assets_for_mint(x, a, s).unwrap();
                let back = assets_for_redeem(x, a + cost, s + x).unwrap();
                assert!(back <= cost, "mint ({a},{s}) x={x} cost={cost} back={back}");
                // Withdrawing the floor value of a holding never burns more than the holding.
                if s > 0 && a > 0 {
                    let hold = x.min(s);
                    let worth = assets_for_redeem(hold, a, s).unwrap();
                    if worth > 0 {
                        assert!(shares_for_withdraw(worth, a, s).unwrap() <= hold);
                    }
                }
            }
        }
    }

    #[test]
    fn bps_ceil_is_strict() {
        assert_eq!(bps_ceil(1, 1000), Ok(1));
        assert_eq!(bps_ceil(10, 1000), Ok(1));
        assert_eq!(bps_ceil(11, 1000), Ok(2));
        assert_eq!(bps_ceil(0, 1000), Ok(0));
    }
}
