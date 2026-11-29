//! Mirrors of the Blend v2 pool interface (blend-contracts-v2 @0bf9b74, same pool code as
//! v2.0.0). Field names, order and types must match for XDR compatibility.

use soroban_sdk::{contractclient, contracttype, Address, Env, Map, Vec};

pub const REQ_SUPPLY: u32 = 0;
pub const REQ_WITHDRAW: u32 = 1;
/// Blend rates (`b_rate`, `d_rate`) have 12 decimals.
pub const SCALAR_12: i128 = 1_000_000_000_000;

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Request {
    pub request_type: u32,
    pub address: Address,
    pub amount: i128,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Positions {
    pub liabilities: Map<u32, i128>,
    pub collateral: Map<u32, i128>,
    pub supply: Map<u32, i128>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReserveConfig {
    pub index: u32,
    pub decimals: u32,
    pub c_factor: u32,
    pub l_factor: u32,
    pub util: u32,
    pub max_util: u32,
    pub r_base: u32,
    pub r_one: u32,
    pub r_two: u32,
    pub r_three: u32,
    pub reactivity: u32,
    pub supply_cap: i128,
    pub enabled: bool,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReserveData {
    pub d_rate: i128,
    pub b_rate: i128,
    pub ir_mod: i128,
    pub b_supply: i128,
    pub d_supply: i128,
    pub backstop_credit: i128,
    pub last_time: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Reserve {
    pub asset: Address,
    pub config: ReserveConfig,
    pub data: ReserveData,
    pub scalar: i128,
}

#[allow(dead_code)]
#[contractclient(name = "BlendPoolClient")]
pub trait BlendPool {
    fn get_reserve(env: Env, asset: Address) -> Reserve;
    fn get_positions(env: Env, address: Address) -> Positions;
    fn submit_with_allowance(
        env: Env,
        from: Address,
        spender: Address,
        to: Address,
        requests: Vec<Request>,
    ) -> Positions;
}

/// floor(b · rate / 1e12), as Blend's `to_asset_from_b_token`.
pub fn b_to_asset(b: i128, rate: i128) -> Option<i128> {
    b.checked_mul(rate).map(|x| x / SCALAR_12)
}

/// Total supplied and total borrowed, in underlying.
pub fn totals(r: &Reserve) -> Option<(i128, i128)> {
    let supply = b_to_asset(r.data.b_supply, r.data.b_rate)?;
    // to_asset_from_d_token rounds up; the difference is at most one unit.
    let liabilities = r
        .data
        .d_supply
        .checked_mul(r.data.d_rate)
        .map(|x| (x + SCALAR_12 - 1) / SCALAR_12)?;
    Some((supply, liabilities))
}
