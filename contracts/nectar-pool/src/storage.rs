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

// Immutable fee ceilings (spec §4.3). Governance can tune fees only below these.
pub const MAX_FEE_BASE_BPS: u32 = 1_000;
pub const MAX_FEE_PREMIUM_BPS: u32 = 2_500;
pub const MAX_FEE_DISCOUNT_BPS: u32 = 2_000;
pub const MAX_KEEPER_BPS: u32 = 2_500;
pub const MAX_PREMIUM_GRACE_SECS: u64 = 30 * DAY_SECS;
pub const MIN_JUNIOR_WEIGHT: u32 = 1;
pub const MAX_JUNIOR_WEIGHT: u32 = 5;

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
    /// Protocol fee on base yield (adapter growth). Default 0, ceiling 10%.
    pub fee_base_bps: u32,
    /// Protocol fee on commitment premiums. Default 15%, ceiling 25%.
    pub fee_premium_bps: u32,
    /// Protocol fee on realized liquidation discount. Default 10%, ceiling 20%.
    pub fee_discount_bps: u32,
    /// Operator (keeper) share of realized liquidation discount. Default 10%, ceiling 25%.
    pub keeper_bps: u32,
    /// Junior weight per dollar for premiums and discounts (`w_j`). Default 3, range 1–5.
    pub junior_weight: u32,
    /// Committed notional ≤ capacity_bps × (A_s + A_j). Default 10000 (1×); ceiling 10000.
    pub capacity_bps: u32,
    /// How long a line keeps executing after its prepaid premium runs out. Ceiling 30 days.
    pub premium_grace_secs: u64,
    /// Cash kept in the pool when supplying to the adapter, as bps of A_s + A_j. Launch 5000.
    pub adapter_buffer_bps: u32,
}

impl Config {
    pub fn validate(&self) -> Result<(), Error> {
        if self.senior_cap < 0
            || self.junior_cap < 0
            || self.senior_daily_limit < 0
            || self.cooldown_secs > MAX_COOLDOWN_SECS
            || self.min_coverage_bps > MAX_BPS
            || self.min_junior_ratio_bps > MAX_BPS
            || self.fee_base_bps > MAX_FEE_BASE_BPS
            || self.fee_premium_bps > MAX_FEE_PREMIUM_BPS
            || self.fee_discount_bps > MAX_FEE_DISCOUNT_BPS
            || self.keeper_bps > MAX_KEEPER_BPS
            || self.fee_discount_bps + self.keeper_bps > MAX_BPS
            || self.junior_weight < MIN_JUNIOR_WEIGHT
            || self.junior_weight > MAX_JUNIOR_WEIGHT
            || self.capacity_bps > MAX_BPS
            || self.premium_grace_secs > MAX_PREMIUM_GRACE_SECS
            || self.adapter_buffer_bps > MAX_BPS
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
    /// Bumped when the tranche is wiped out (`assets == 0` with shares outstanding).
    /// Positions from an older epoch hold zero shares, so new depositors aren't diluted.
    pub epoch: u32,
}

#[contracttype]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Position {
    /// Tranche epoch these shares belong to (see `TrancheState::epoch`).
    pub epoch: u32,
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
    /// Protocol fees accrued and not yet claimed (cash the pool holds outside tranche ledgers).
    FeesAccrued,
    /// Yield adapter (untrusted module). None = no adapter.
    Adapter,
    /// Reflector feeds (external CEX/DEX and Stellar DEX).
    Oracles,
    /// Per-collateral breaker config (persistent).
    Collateral(Address),
    /// Per-collateral breaker flag (persistent; absent = not paused).
    CollateralPaused(Address),
    /// OperatorRegistry contract.
    Registry,
    NextLineId,
    Line(u64),
    /// Prefunded, not-yet-earned premiums held by the pool (outside the tranche ledgers).
    PrepaidTotal,
    /// Per-collateral cap on committed notional, and current commitment (persistent).
    CollateralCap(Address),
    CollateralCommitted(Address),
    /// USDC supplied to the adapter and not yet returned (principal, not yield).
    AdapterPrincipal,
    /// Adapter payouts received above principal, waiting for `harvest` to book them as income.
    AdapterYieldCash,
    /// Execution reentrancy flag (Soroban already forbids re-entry; defence in depth).
    Lock,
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

/// Persist a tranche. If it has been wiped out, void the remaining shares by starting a new epoch.
pub fn set_tranche(env: &Env, t: Tranche, s: &TrancheState) {
    let mut s = s.clone();
    if s.assets == 0 && s.shares > 0 {
        s.shares = 0;
        s.epoch = s.epoch.saturating_add(1);
        crate::events::TrancheReset {
            tranche: t as u32,
            epoch: s.epoch,
        }
        .publish(env);
    }
    env.storage().instance().set(&Key::Tranche(t), &s);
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

pub fn fees_accrued(env: &Env) -> i128 {
    env.storage().instance().get(&Key::FeesAccrued).unwrap_or(0)
}

pub fn set_fees_accrued(env: &Env, v: i128) {
    env.storage().instance().set(&Key::FeesAccrued, &v);
}

pub fn adapter(env: &Env) -> Option<Address> {
    env.storage().instance().get(&Key::Adapter)
}

pub fn set_adapter(env: &Env, a: &Option<Address>) {
    match a {
        Some(a) => env.storage().instance().set(&Key::Adapter, a),
        None => env.storage().instance().remove(&Key::Adapter),
    }
}

pub fn position(env: &Env, t: Tranche, owner: &Address) -> Position {
    let key = Key::Position(t, owner.clone());
    let p: Option<Position> = env.storage().persistent().get(&key);
    if p.is_some() {
        env.storage()
            .persistent()
            .extend_ttl(&key, POSITION_THRESHOLD, POSITION_BUMP);
    }
    let epoch = tranche(env, t).epoch;
    match p {
        Some(p) if p.epoch == epoch => p,
        // Shares from a wiped-out epoch are void. Cooldown and limit windows carry over.
        Some(p) => Position {
            epoch,
            shares: 0,
            ..p
        },
        None => Position {
            epoch,
            ..Position::default()
        },
    }
}

pub fn set_position(env: &Env, t: Tranche, owner: &Address, p: &Position) {
    let key = Key::Position(t, owner.clone());
    env.storage().persistent().set(&key, p);
    env.storage()
        .persistent()
        .extend_ttl(&key, POSITION_THRESHOLD, POSITION_BUMP);
}
