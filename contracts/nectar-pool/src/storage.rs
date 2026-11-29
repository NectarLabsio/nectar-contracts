use soroban_sdk::{contracttype, Address, Env};

use crate::errors::Error;

/// ~30 days at 5s ledgers. Every public entrypoint bumps instance TTL to this.
pub const INSTANCE_BUMP: u32 = 518_400;
pub const INSTANCE_THRESHOLD: u32 = INSTANCE_BUMP - 17_280;
/// User positions live longer, so an idle depositor never loses their record.
pub const POSITION_BUMP: u32 = 3_110_400; // ~180 days
pub const POSITION_THRESHOLD: u32 = POSITION_BUMP - 518_400;

pub const DAY_SECS: u64 = 86_400;
pub const MAX_BPS: u32 = 10_000;
/// Hard ceiling for the post-deposit cooldown (spec §7: every cap has an immutable ceiling).
pub const MAX_COOLDOWN_SECS: u64 = 7 * DAY_SECS;

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Tranche {
    Senior = 0,
    Junior = 1,
}

/// Deposit/withdraw parameters (spec §4.5, §8).
/// The governance setters arrive with the Timelock (#7). Until then they are fixed at construction.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    /// USDC Stellar Asset Contract.
    pub usdc: Address,
    pub admin: Address,
    /// Can pause deposits/executions/new lines; can never block withdrawals.
    pub guardian: Address,
    pub senior_cap: i128,
    pub junior_cap: i128,
    /// Per-address rolling 24h senior deposit limit.
    pub senior_daily_limit: i128,
    /// Seconds after a deposit before that address may withdraw from the same tranche.
    pub cooldown_secs: u64,
    pub min_coverage_bps: u32,
    pub min_junior_ratio_bps: u32,
}

impl Config {
    pub fn validate(&self) -> Result<(), Error> {
        if self.senior_cap < 0
            || self.junior_cap < 0
            || self.senior_daily_limit < 0
            || self.cooldown_secs > MAX_COOLDOWN_SECS
            || self.min_coverage_bps > MAX_BPS
            || self.min_junior_ratio_bps > MAX_BPS
        {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }
}

/// Per-tranche asset ledger (A) and share supply (S).
#[contracttype]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TrancheState {
    pub assets: i128,
    pub shares: i128,
}

#[contracttype]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Position {
    pub shares: i128,
    /// Ledger timestamp of the last deposit into this tranche (cooldown anchor).
    pub last_deposit: u64,
    /// Start of the current fixed 24h deposit-limit window.
    pub window_start: u64,
    pub window_amount: i128,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Key {
    Config,
    Tranche(Tranche),
    Paused,
    /// Sum of active commitment-line notional (written by the commitment book, #4).
    CommittedTotal,
    Position(Tranche, Address),
}

pub fn bump_instance(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_THRESHOLD, INSTANCE_BUMP);
}

pub fn config(env: &Env) -> Config {
    env.storage().instance().get(&Key::Config).unwrap()
}

pub fn set_config(env: &Env, c: &Config) {
    env.storage().instance().set(&Key::Config, c);
}

pub fn tranche(env: &Env, t: Tranche) -> TrancheState {
    env.storage()
        .instance()
        .get(&Key::Tranche(t))
        .unwrap_or_default()
}

pub fn set_tranche(env: &Env, t: Tranche, s: &TrancheState) {
    env.storage().instance().set(&Key::Tranche(t), s);
}

pub fn paused(env: &Env) -> bool {
    env.storage().instance().get(&Key::Paused).unwrap_or(false)
}

pub fn set_paused(env: &Env, p: bool) {
    env.storage().instance().set(&Key::Paused, &p);
}

pub fn committed_total(env: &Env) -> i128 {
    env.storage()
        .instance()
        .get(&Key::CommittedTotal)
        .unwrap_or(0)
}

pub fn position(env: &Env, t: Tranche, owner: &Address) -> Position {
    let key = Key::Position(t, owner.clone());
    let p: Option<Position> = env.storage().persistent().get(&key);
    if p.is_some() {
        env.storage()
            .persistent()
            .extend_ttl(&key, POSITION_THRESHOLD, POSITION_BUMP);
    }
    p.unwrap_or_default()
}

pub fn set_position(env: &Env, t: Tranche, owner: &Address, p: &Position) {
    let key = Key::Position(t, owner.clone());
    env.storage().persistent().set(&key, p);
    env.storage()
        .persistent()
        .extend_ttl(&key, POSITION_THRESHOLD, POSITION_BUMP);
}
