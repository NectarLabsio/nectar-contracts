use soroban_sdk::{contractevent, Address};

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
