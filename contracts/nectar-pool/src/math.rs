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

    #[test]
    fn bps_ceil_is_strict() {
        assert_eq!(bps_ceil(1, 1000), Ok(1));
        assert_eq!(bps_ceil(10, 1000), Ok(1));
        assert_eq!(bps_ceil(11, 1000), Ok(2));
        assert_eq!(bps_ceil(0, 1000), Ok(0));
    }
}
