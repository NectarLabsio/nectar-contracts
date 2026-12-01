use soroban_sdk::{contractevent, Address, Symbol};

/// `tranche`: 0 = senior, 1 = junior.
#[contractevent(topics = ["deposit"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Deposit {
    #[topic]
    pub tranche: u32,
    #[topic]
    pub owner: Address,
    pub assets: i128,
    pub shares: i128,
}

#[contractevent(topics = ["withdraw"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Withdraw {
    #[topic]
    pub tranche: u32,
    #[topic]
    pub owner: Address,
    pub assets: i128,
    pub shares: i128,
}

#[contractevent(topics = ["paused"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PausedSet {
    pub paused: bool,
}

/// `kind`: 0 base, 1 premium, 2 discount, 3 boost. `fee + keeper + senior + junior == gross`.
#[contractevent(topics = ["income"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Income {
    #[topic]
    pub kind: u32,
    pub gross: i128,
    pub fee: i128,
    pub keeper: i128,
    pub senior: i128,
    pub junior: i128,
}

/// `source`: 0 execution, 1 escrow sale, 2 adapter impairment.
#[contractevent(topics = ["loss_realized"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LossRealized {
    #[topic]
    pub source: u32,
    pub amount: i128,
    pub junior_hit: i128,
    pub senior_hit: i128,
    pub uncovered: i128,
}

#[contractevent(topics = ["fees_claimed"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeesClaimed {
    #[topic]
    pub to: Address,
    pub amount: i128,
}

/// A tranche was wiped out; shares from epochs before `epoch` are void.
#[contractevent(topics = ["tranche_reset"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrancheReset {
    #[topic]
    pub tranche: u32,
    pub epoch: u32,
}

#[contractevent(topics = ["adapter_pulled"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdapterPulled {
    #[topic]
    pub adapter: Address,
    pub requested: i128,
    /// Verified by balance delta, not by the adapter's return value.
    pub received: i128,
}

#[contractevent(topics = ["adapter_set"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdapterSet {
    pub adapter: Option<Address>,
}

/// `reason`: 0 stale/invalid price, 1 feed deviation.
#[contractevent(topics = ["breaker_tripped"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BreakerTripped {
    #[topic]
    pub collateral: Address,
    pub reason: u32,
    pub by: Option<Address>,
}

#[contractevent(topics = ["breaker_cleared"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BreakerCleared {
    #[topic]
    pub collateral: Address,
    pub by: Address,
}

#[contractevent(topics = ["collateral_set"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CollateralSet {
    #[topic]
    pub collateral: Address,
    pub max_deviation_bps: u32,
    pub max_staleness_secs: u64,
}

#[contractevent(topics = ["line_set"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineSet {
    #[topic]
    pub id: u64,
    pub notional_cap: i128,
    pub active: bool,
}

#[contractevent(topics = ["executed"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Executed {
    #[topic]
    pub line: u64,
    #[topic]
    pub operator: Address,
    pub amount: i128,
    pub profit: i128,
    pub keeper: i128,
}

#[contractevent(topics = ["adapter_supplied"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdapterSupplied {
    #[topic]
    pub adapter: Address,
    pub amount: i128,
    pub principal: i128,
}

#[contractevent(topics = ["harvested"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Harvested {
    #[topic]
    pub adapter: Address,
    pub gross: i128,
}

#[contractevent(topics = ["config_set"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigSet {
    pub config: crate::storage::Config,
}

#[contractevent(topics = ["role_set"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoleSet {
    #[topic]
    pub role: Symbol,
    pub account: Address,
}
