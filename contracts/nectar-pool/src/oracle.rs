//! Oracle reads and the circuit breaker (spec §4.8).
//!
//! Two Reflector feeds (verified on mainnet 2026-11-29: both 14 decimals, 300 s resolution,
//! timestamps in seconds):
//! - external CEX/DEX `CAFJZQWSED6YAWZU3GWRTOCNPPCGBN32L7QV43XX5LZLFTK6JLN34DLN` (base USD)
//! - Stellar DEX `CALI2BYU2JE6WVRUFYTS6MSBNEHGJ35P4AVCZYF3B6QOE3QKOB2PLE6M` (base USDC)
//!
//! Anyone may trip a collateral's breaker when its external price is stale or invalid, or
//! when the two feeds disagree by more than `max_deviation_bps`. Only the guardian or admin
//! can clear it, and only once the condition has cleared. A tripped breaker pauses
//! executions for that collateral. It never touches deposits' withdrawals.

use soroban_sdk::{contractclient, contracttype, Address, Env, Symbol};

use crate::errors::Error;
use crate::storage::{self, Key};

/// Mirrors Reflector's `Asset` (SEP-40). Variant names must match for XDR compatibility.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OracleAsset {
    Stellar(Address),
    Other(Symbol),
}

/// Optional Stellar DEX feed asset for the deviation check.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DexFeed {
    /// No DEX feed: deviation trips are unavailable for this collateral.
    Disabled,
    Asset(OracleAsset),
}

/// Mirrors Reflector's `PriceData`. Field names must match.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PriceData {
    pub price: i128,
    pub timestamp: u64,
}

#[allow(dead_code)]
#[contractclient(name = "ReflectorClient")]
pub trait Reflector {
    fn lastprice(env: Env, asset: OracleAsset) -> Option<PriceData>;
    fn decimals(env: Env) -> u32;
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Oracles {
    pub external: Address,
    pub dex: Address,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CollateralConfig {
    /// Asset id on the external feed, e.g. `Other("XLM")`.
    pub external_asset: OracleAsset,
    /// Asset id on the Stellar DEX feed, e.g. `Asset(Stellar(<native SAC>))`.
    pub dex_feed: DexFeed,
    /// Default 500.
    pub max_deviation_bps: u32,
    /// Default 2 × feed resolution (600 s).
    pub max_staleness_secs: u64,
}

pub const MIN_DEVIATION_BPS: u32 = 10;
pub const MAX_DEVIATION_BPS: u32 = 5_000;
pub const MIN_STALENESS_SECS: u64 = 60;
pub const MAX_STALENESS_SECS: u64 = 86_400;
const MAX_DECIMALS: u32 = 18;

impl CollateralConfig {
    pub fn validate(&self) -> Result<(), Error> {
        if self.max_deviation_bps < MIN_DEVIATION_BPS
            || self.max_deviation_bps > MAX_DEVIATION_BPS
            || self.max_staleness_secs < MIN_STALENESS_SECS
            || self.max_staleness_secs > MAX_STALENESS_SECS
        {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Quote {
    pub price: i128,
    pub decimals: u32,
    pub timestamp: u64,
}

pub fn oracles(env: &Env) -> Result<Oracles, Error> {
    env.storage()
        .instance()
        .get(&Key::Oracles)
        .ok_or(Error::NotConfigured)
}

pub fn collateral(env: &Env, c: &Address) -> Result<CollateralConfig, Error> {
    env.storage()
        .persistent()
        .get(&Key::Collateral(c.clone()))
        .ok_or(Error::NotConfigured)
}

pub fn is_paused(env: &Env, c: &Address) -> bool {
    env.storage()
        .persistent()
        .get(&Key::CollateralPaused(c.clone()))
        .unwrap_or(false)
}

pub fn set_paused(env: &Env, c: &Address, p: bool) {
    let k = Key::CollateralPaused(c.clone());
    if p {
        env.storage().persistent().set(&k, &true);
        env.storage().persistent().extend_ttl(
            &k,
            storage::POSITION_THRESHOLD,
            storage::POSITION_BUMP,
        );
    } else {
        env.storage().persistent().remove(&k);
    }
}

/// Read one feed. `None` = no usable price (missing, non-positive, or a failing oracle).
fn read(env: &Env, feed: &Address, asset: &OracleAsset) -> Option<Quote> {
    let client = ReflectorClient::new(env, feed);
    let decimals = match client.try_decimals() {
        Ok(Ok(d)) if d <= MAX_DECIMALS => d,
        _ => return None,
    };
    match client.try_lastprice(asset) {
        Ok(Ok(Some(p))) if p.price > 0 => Some(Quote {
            price: p.price,
            decimals,
            timestamp: p.timestamp,
        }),
        _ => None,
    }
}

fn is_fresh(env: &Env, q: &Quote, max_age: u64) -> bool {
    // A timestamp in the future is treated as fresh: Reflector rounds to its resolution.
    env.ledger().timestamp() <= q.timestamp.saturating_add(max_age)
}

/// Deviation in bps between two quotes, relative to the smaller price (rounded up).
pub fn deviation_bps(a: &Quote, b: &Quote) -> Result<u32, Error> {
    let d = a.decimals.max(b.decimals);
    let scale = |q: &Quote| -> Result<i128, Error> {
        q.price
            .checked_mul(10i128.pow(d - q.decimals))
            .ok_or(Error::MathOverflow)
    };
    let (x, y) = (scale(a)?, scale(b)?);
    let (hi, lo) = if x >= y { (x, y) } else { (y, x) };
    let bps = crate::math::mul_div(hi - lo, 10_000, lo, crate::math::Rounding::Ceil)?;
    Ok(bps.min(u32::MAX as i128) as u32)
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Condition {
    Healthy,
    Stale,
    Deviated,
}

/// Evaluate the breaker condition for a collateral.
pub fn condition(env: &Env, c: &Address) -> Result<(Condition, Option<Quote>), Error> {
    let o = oracles(env)?;
    let cfg = collateral(env, c)?;
    let ext = match read(env, &o.external, &cfg.external_asset) {
        Some(q) if is_fresh(env, &q, cfg.max_staleness_secs) => q,
        _ => return Ok((Condition::Stale, None)),
    };
    if let DexFeed::Asset(dex_asset) = &cfg.dex_feed {
        match read(env, &o.dex, dex_asset) {
            Some(q) if is_fresh(env, &q, cfg.max_staleness_secs) => {
                if deviation_bps(&ext, &q)? > cfg.max_deviation_bps {
                    return Ok((Condition::Deviated, Some(ext)));
                }
            }
            // A stale or missing DEX feed can't confirm the external price.
            _ => return Ok((Condition::Stale, Some(ext))),
        }
    }
    Ok((Condition::Healthy, Some(ext)))
}

/// Price for settlement (executions, escrow marks): not paused, fresh and within deviation.
pub fn checked_price(env: &Env, c: &Address) -> Result<Quote, Error> {
    if is_paused(env, c) {
        return Err(Error::CollateralPaused);
    }
    match condition(env, c)? {
        (Condition::Healthy, Some(q)) => Ok(q),
        _ => Err(Error::OracleUnavailable),
    }
}
