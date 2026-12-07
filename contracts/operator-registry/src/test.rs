#![cfg(test)]
extern crate std;

use super::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::{StellarAssetClient, TokenClient},
    Address, Env, String,
};

const USDC: i128 = 10_000_000;
const WEEK: u64 = 7 * 86_400;

struct T<'a> {
    env: Env,
    reg: OperatorRegistryClient<'a>,
    usdc: TokenClient<'a>,
    mint: StellarAssetClient<'a>,
    admin: Address,
    guardian: Address,
}

fn setup<'a>() -> T<'a> {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_800_000_000);
    let sac = env.register_stellar_asset_contract_v2(Address::generate(&env));
    let admin = Address::generate(&env);
    let guardian = Address::generate(&env);
    let c = Config {
        admin: admin.clone(),
        guardian: guardian.clone(),
        usdc: sac.address(),
        min_bond: 1_000 * USDC,
        unbonding_secs: WEEK,
    };
    let id = env.register(OperatorRegistry, (c,));
    T {
        reg: OperatorRegistryClient::new(&env, &id),
        usdc: TokenClient::new(&env, &sac.address()),
        mint: StellarAssetClient::new(&env, &sac.address()),
        admin,
        guardian,
        env,
    }
}

impl T<'_> {
    fn op(&self, funds: i128) -> Address {
        let a = Address::generate(&self.env);
        self.mint.mint(&a, &(funds * USDC));
        a
    }
    fn name(&self) -> String {
        String::from_str(&self.env, "keeper-1")
    }
    fn wait(&self, s: u64) {
        let n = self.env.ledger().timestamp();
        self.env.ledger().set_timestamp(n + s);
    }
}

#[test]
fn register_and_full_bond_lifecycle() {
    let t = setup();
    let o = t.op(1_500);
    t.reg.register(&o, &t.name(), &(1_000 * USDC));
    assert!(t.reg.is_active(&o));
    assert_eq!(t.usdc.balance(&t.reg.address), 1_000 * USDC);
    assert_eq!(t.reg.operators().len(), 1);

    let unlock = t.reg.request_exit(&o);
    assert_eq!(unlock, t.env.ledger().timestamp() + WEEK);
    assert!(!t.reg.is_active(&o), "unbonding operators can't execute");
    assert_eq!(t.reg.try_withdraw_bond(&o), Err(Ok(Error::UnbondingActive)));
    t.wait(WEEK - 1);
    assert_eq!(t.reg.try_withdraw_bond(&o), Err(Ok(Error::UnbondingActive)));
    t.wait(1);
    assert_eq!(t.reg.withdraw_bond(&o), 1_000 * USDC);
    assert_eq!(t.usdc.balance(&o), 1_500 * USDC, "full bond refunded");
    assert_eq!(t.reg.operators().len(), 0);
    assert_eq!(t.reg.try_operator(&o), Err(Ok(Error::NotRegistered)));
    // Can register again after exiting.
    t.reg.register(&o, &t.name(), &(1_000 * USDC));
}

#[test]
fn bond_below_minimum_rejected() {
    let t = setup();
    let o = t.op(2_000);
    assert_eq!(
        t.reg.try_register(&o, &t.name(), &(1_000 * USDC - 1)),
        Err(Ok(Error::BondTooLow))
    );
}

#[test]
fn double_registration_rejected() {
    let t = setup();
    let o = t.op(3_000);
    t.reg.register(&o, &t.name(), &(1_000 * USDC));
    assert_eq!(
        t.reg.try_register(&o, &t.name(), &(1_000 * USDC)),
        Err(Ok(Error::AlreadyRegistered))
    );
}

#[test]
fn guardian_deactivation_blocks_execution_but_never_traps_bond() {
    let t = setup();
    let o = t.op(1_000);
    t.reg.register(&o, &t.name(), &(1_000 * USDC));
    t.reg.deactivate(&o);
    assert_eq!(t.env.auths()[0].0, t.guardian);
    assert!(!t.reg.is_active(&o));
    t.reg.reactivate(&o);
    assert!(t.reg.is_active(&o));
    t.reg.deactivate(&o);
    t.reg.request_exit(&o);
    t.wait(WEEK);
    assert_eq!(t.reg.withdraw_bond(&o), 1_000 * USDC);
}

#[test]
fn raising_min_bond_requires_top_up() {
    let t = setup();
    let o = t.op(2_000);
    t.reg.register(&o, &t.name(), &(1_000 * USDC));
    t.reg.set_params(&(1_500 * USDC), &WEEK);
    assert_eq!(t.env.auths()[0].0, t.admin);
    assert!(!t.reg.is_active(&o));
    assert_eq!(t.reg.add_bond(&o, &(500 * USDC)), 1_500 * USDC);
    assert!(t.reg.is_active(&o));
}

#[test]
fn params_ceilings_enforced() {
    let t = setup();
    assert_eq!(
        t.reg.try_set_params(&0, &WEEK),
        Err(Ok(Error::InvalidConfig))
    );
    assert_eq!(
        t.reg.try_set_params(&USDC, &(MAX_UNBONDING_SECS + 1)),
        Err(Ok(Error::InvalidConfig))
    );
}

#[test]
fn telemetry_is_pool_only() {
    let t = setup();
    let o = t.op(1_000);
    t.reg.register(&o, &t.name(), &(1_000 * USDC));
    assert_eq!(
        t.reg.try_record_execution(&o, &true, &5, &3),
        Err(Ok(Error::PoolNotSet))
    );
    let pool = Address::generate(&t.env);
    t.reg.set_pool(&pool);
    t.reg.record_execution(&o, &true, &(12 * USDC), &4);
    assert_eq!(t.env.auths()[0].0, pool);
    t.reg.record_execution(&o, &false, &0, &9);
    let info = t.reg.operator(&o);
    assert_eq!(
        (
            info.executions,
            info.successes,
            info.total_profit,
            info.total_latency_ledgers
        ),
        (2, 1, 12 * USDC, 13)
    );
}

#[test]
#[should_panic]
fn telemetry_without_pool_auth_fails() {
    let env = Env::default();
    let sac = env.register_stellar_asset_contract_v2(Address::generate(&env));
    let c = Config {
        admin: Address::generate(&env),
        guardian: Address::generate(&env),
        usdc: sac.address(),
        min_bond: USDC,
        unbonding_secs: 0,
    };
    let id = env.register(OperatorRegistry, (c,));
    let reg = OperatorRegistryClient::new(&env, &id);
    env.mock_all_auths();
    let o = Address::generate(&env);
    StellarAssetClient::new(&env, &sac.address()).mint(&o, &USDC);
    reg.register(&o, &String::from_str(&env, "x"), &USDC);
    reg.set_pool(&Address::generate(&env));
    env.set_auths(&[]);
    reg.record_execution(&o, &true, &1, &1);
}

#[test]
fn unbonding_operator_cannot_add_bond_or_re_request() {
    let t = setup();
    let o = t.op(2_000);
    t.reg.register(&o, &t.name(), &(1_000 * USDC));
    t.reg.request_exit(&o);
    assert_eq!(
        t.reg.try_add_bond(&o, &USDC),
        Err(Ok(Error::AlreadyUnbonding))
    );
    assert_eq!(t.reg.try_request_exit(&o), Err(Ok(Error::AlreadyUnbonding)));
    assert_eq!(
        t.reg.try_withdraw_bond(&Address::generate(&t.env)),
        Err(Ok(Error::NotRegistered))
    );
}

#[test]
fn name_length_capped() {
    let t = setup();
    let o = t.op(1_000);
    let long = String::from_str(&t.env, &"k".repeat(65));
    assert_eq!(
        t.reg.try_register(&o, &long, &(1_000 * USDC)),
        Err(Ok(Error::NameTooLong))
    );
}

#[test]
fn unknown_operator_is_inactive() {
    let t = setup();
    assert!(!t.reg.is_active(&Address::generate(&t.env)));
}

#[test]
fn upgrade_requires_admin() {
    let t = setup();
    t.env.set_auths(&[]);
    let h = soroban_sdk::BytesN::from_array(&t.env, &[1; 32]);
    assert!(t.reg.try_upgrade(&h).is_err());
}

#[test]
fn role_rotation_is_admin_only() {
    let t = setup();
    let g = Address::generate(&t.env);
    let a = Address::generate(&t.env);
    t.reg.set_guardian(&g);
    assert_eq!(t.env.auths()[0].0, t.admin);
    t.reg.set_admin(&a);
    assert_eq!(t.env.auths()[0].0, t.admin);
    let c = t.reg.config();
    assert_eq!((c.admin, c.guardian), (a.clone(), g));
    t.reg.set_params(&(2_000 * USDC), &WEEK);
    assert_eq!(t.env.auths()[0].0, a);
    t.env.set_auths(&[]);
    assert!(t.reg.try_set_admin(&t.admin).is_err());
    assert!(t.reg.try_set_guardian(&t.guardian).is_err());
}

// ------------------------------------------------------------------ pre-beta hardening (docs/PREBETA-REVIEW.md)

#[test]
fn add_bond_rejects_non_positive_and_withdraw_needs_unbonding() {
    let t = setup();
    let o = t.op(2_000);
    t.reg.register(&o, &t.name(), &(1_000 * USDC));
    assert_eq!(t.reg.try_add_bond(&o, &0), Err(Ok(Error::InvalidAmount)));
    assert_eq!(t.reg.try_add_bond(&o, &-1), Err(Ok(Error::InvalidAmount)));
    assert_eq!(t.reg.try_withdraw_bond(&o), Err(Ok(Error::NotUnbonding)));
    t.reg.deactivate(&o);
    assert_eq!(t.reg.try_withdraw_bond(&o), Err(Ok(Error::NotUnbonding)));
    let stranger = Address::generate(&t.env);
    assert_eq!(
        t.reg.try_add_bond(&stranger, &USDC),
        Err(Ok(Error::NotRegistered))
    );
    assert_eq!(
        t.reg.try_request_exit(&stranger),
        Err(Ok(Error::NotRegistered))
    );
    assert_eq!(
        t.reg.try_deactivate(&stranger),
        Err(Ok(Error::NotRegistered))
    );
}

#[test]
fn unbonding_operator_cannot_be_reactivated_by_the_guardian() {
    let t = setup();
    let o = t.op(1_000);
    t.reg.register(&o, &t.name(), &(1_000 * USDC));
    t.reg.deactivate(&o);
    t.reg.request_exit(&o);
    t.reg.reactivate(&o); // no-op: status stays Unbonding
    assert_eq!(t.reg.operator(&o).status, Status::Unbonding);
    assert!(!t.reg.is_active(&o));
    t.wait(WEEK);
    assert_eq!(t.reg.withdraw_bond(&o), 1_000 * USDC);
    // Can register again after a full exit.
    t.mint.mint(&o, &(1_000 * USDC));
    t.reg.register(&o, &t.name(), &(1_000 * USDC));
    assert!(t.reg.is_active(&o));
}

#[test]
fn telemetry_for_unknown_operator_fails() {
    // The pool calls record_execution after a successful run; an unregistered operator makes
    // the whole execute revert (is_active is checked first in the same transaction).
    let t = setup();
    let pool = Address::generate(&t.env);
    t.reg.set_pool(&pool);
    let ghost = Address::generate(&t.env);
    assert_eq!(
        t.reg.try_record_execution(&ghost, &true, &1, &0),
        Err(Ok(Error::NotRegistered))
    );
}

/// Stress: the operator list is one persistent `Vec<Address>`. At the 256 cap, registering or
/// exiting rewrites the whole list; check it stays far inside mainnet write limits.
/// Note (PB-13, info): registration is permissionless, so 256 bonded Sybils (256 × min_bond,
/// refundable) can lock out new operators until they exit.
#[test]
fn stress_operator_list_at_cap() {
    let t = setup();
    t.env.cost_estimate().budget().reset_unlimited();
    let mut ops = std::vec::Vec::new();
    for _ in 0..MAX_OPERATORS {
        let o = t.op(1_000);
        t.reg.register(&o, &t.name(), &(1_000 * USDC));
        ops.push(o);
    }
    let reg_last = t.env.cost_estimate().resources();
    let late = t.op(1_000);
    assert_eq!(
        t.reg.try_register(&late, &t.name(), &(1_000 * USDC)),
        Err(Ok(Error::TooManyOperators))
    );
    assert_eq!(t.reg.operators().len(), MAX_OPERATORS);
    // Exit the first operator: the full list is rewritten.
    t.reg.request_exit(&ops[0]);
    t.wait(WEEK);
    t.reg.withdraw_bond(&ops[0]);
    let exit = t.env.cost_estimate().resources();
    assert_eq!(t.reg.operators().len(), MAX_OPERATORS - 1);
    t.reg.register(&late, &t.name(), &(1_000 * USDC));
    // Mainnet: 132,096 write bytes, 400M instructions per transaction.
    assert!(reg_last.write_bytes < 32_000, "{reg_last:?}");
    assert!(exit.write_bytes < 32_000, "{exit:?}");
    std::println!(
        "register #256: {} insns, {} write bytes; withdraw_bond at 256: {} insns, {} write bytes",
        reg_last.instructions,
        reg_last.write_bytes,
        exit.instructions,
        exit.write_bytes
    );
}
