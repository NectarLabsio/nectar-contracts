#![no_std]
//! Timelock — Nectar Protocol v2. See docs/SPEC.md.
use soroban_sdk::{contract, contractimpl, Env};

#[contract]
pub struct Timelock;

#[contractimpl]
impl Timelock {
    /// Interface version, bumped on every audited release.
    pub fn version(_env: Env) -> u32 {
        2
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn reports_version() {
        let env = Env::default();
        let id = env.register(Timelock, ());
        let client = TimelockClient::new(&env, &id);
        assert_eq!(client.version(), 2);
    }
}
