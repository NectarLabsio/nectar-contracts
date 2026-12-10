#![cfg(test)]
extern crate std;

use super::*;
use operator_registry::{
    Config as RegConfig, Error as RegError, OperatorRegistry, OperatorRegistryClient,
};
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    vec, Address, Env, IntoVal, Symbol,
};

const USDC: i128 = 10_000_000;

struct T<'a> {
    env: Env,
    tl: TimelockClient<'a>,
    reg: OperatorRegistryClient<'a>,
    admin: Address,
}

/// Registry whose admin is the Timelock, as in production.
fn setup<'a>() -> T<'a> {
    let env = Env::default();
    env.ledger().set_timestamp(1_800_000_000);
    let admin = Address::generate(&env);
    let tl_id = env.register(
        Timelock,
        (Config {
            admin: admin.clone(),
            standard_delay: MIN_STANDARD_DELAY,
            upgrade_delay: MIN_UPGRADE_DELAY,
        },),
    );
    let sac = env.register_stellar_asset_contract_v2(Address::generate(&env));
    let reg_id = env.register(
        OperatorRegistry,
        (RegConfig {
            admin: tl_id.clone(),
            guardian: Address::generate(&env),
            usdc: sac.address(),
            min_bond: 1_000 * USDC,
            unbonding_secs: 7 * DAY,
        },),
    );
    T {
        tl: TimelockClient::new(&env, &tl_id),
        reg: OperatorRegistryClient::new(&env, &reg_id),
        admin,
        env,
    }
}

impl T<'_> {
    fn wait(&self, s: u64) {
        let n = self.env.ledger().timestamp();
        self.env.ledger().set_timestamp(n + s);
    }
    fn queue_set_params(&self, min_bond: i128) -> u64 {
        self.env.mock_all_auths();
        let id = self.tl.queue(
            &self.reg.address,
            &Symbol::new(&self.env, "set_params"),
            &vec![
                &self.env,
                min_bond.into_val(&self.env),
                (3 * DAY).into_val(&self.env),
            ],
        );
        self.env.set_auths(&[]);
        id
    }
}

#[test]
fn queued_call_executes_after_delay_without_any_signature() {
    let t = setup();
    let id = t.queue_set_params(2_000 * USDC);
    assert_eq!(t.tl.try_execute(&id).err(), Some(Ok(Error::NotReady)));
    t.wait(MIN_STANDARD_DELAY - 1);
    assert_eq!(t.tl.try_execute(&id).err(), Some(Ok(Error::NotReady)));
    t.wait(1);
    // No mocked auths: the registry's admin check is met by the Timelock as direct invoker.
    t.tl.execute(&id);
    assert_eq!(t.reg.config().min_bond, 2_000 * USDC);
    assert_eq!(t.reg.config().unbonding_secs, 3 * DAY);
    assert_eq!(
        t.tl.try_execute(&id).err(),
        Some(Ok(Error::NotFound)),
        "runs once"
    );
}

#[test]
fn admin_cannot_bypass_the_timelock() {
    let t = setup();
    t.env.mock_all_auths();
    // The registry's admin is the Timelock, so the multisig calling directly is refused.
    t.env.set_auths(&[]);
    assert!(t.reg.try_set_params(&USDC, &DAY).is_err());
}

#[test]
fn queue_and_cancel_are_admin_only() {
    let t = setup();
    let args = vec![&t.env, 1i128.into_val(&t.env), DAY.into_val(&t.env)];
    assert!(t
        .tl
        .try_queue(&t.reg.address, &Symbol::new(&t.env, "set_params"), &args)
        .is_err());
    let id = t.queue_set_params(USDC);
    assert!(t.tl.try_cancel(&id).is_err());
    t.env.mock_all_auths();
    t.tl.cancel(&id);
    assert_eq!(t.env.auths()[0].0, t.admin);
    t.wait(MIN_STANDARD_DELAY);
    assert_eq!(t.tl.try_execute(&id).err(), Some(Ok(Error::NotFound)));
}

#[test]
fn operations_expire_after_grace() {
    let t = setup();
    let id = t.queue_set_params(USDC);
    t.wait(MIN_STANDARD_DELAY + GRACE_PERIOD + 1);
    assert_eq!(t.tl.try_execute(&id).err(), Some(Ok(Error::Expired)));
}

#[test]
fn failing_target_call_reverts_and_keeps_the_operation() {
    let t = setup();
    let id = t.queue_set_params(0); // invalid: registry rejects min_bond 0
    t.wait(MIN_STANDARD_DELAY);
    assert!(t.tl.try_execute(&id).is_err());
    assert!(
        t.tl.try_operation(&id).is_ok(),
        "removal rolled back with the call"
    );
}

#[test]
fn upgrade_calls_wait_seven_days() {
    let t = setup();
    assert_eq!(
        t.tl.delay_for(&Symbol::new(&t.env, "upgrade")),
        MIN_UPGRADE_DELAY
    );
    assert_eq!(
        t.tl.delay_for(&Symbol::new(&t.env, "set_params")),
        MIN_STANDARD_DELAY
    );
    t.env.mock_all_auths();
    let hash = soroban_sdk::BytesN::from_array(&t.env, &[7; 32]);
    let id = t.tl.queue(
        &t.reg.address,
        &Symbol::new(&t.env, "upgrade"),
        &vec![&t.env, hash.into_val(&t.env)],
    );
    assert_eq!(
        t.tl.operation(&id).eta,
        t.env.ledger().timestamp() + MIN_UPGRADE_DELAY
    );
}

#[test]
fn delays_change_only_through_the_timelock_and_respect_floors() {
    let t = setup();
    t.env.mock_all_auths();
    let set = Symbol::new(&t.env, "set_delays");
    let low = t.tl.queue(
        &t.tl.address,
        &set,
        &vec![&t.env, HOUR.into_val(&t.env), (10 * DAY).into_val(&t.env)],
    );
    let ok = t.tl.queue(
        &t.tl.address,
        &set,
        &vec![
            &t.env,
            (3 * DAY).into_val(&t.env),
            (10 * DAY).into_val(&t.env),
        ],
    );
    t.env.set_auths(&[]);
    // set_delays waits the upgrade delay (pre-deploy audit): not executable after 48h.
    t.wait(MIN_STANDARD_DELAY);
    assert!(
        t.tl.try_execute(&ok).is_err(),
        "set_delays is not a 48h call"
    );
    t.wait(MIN_UPGRADE_DELAY - MIN_STANDARD_DELAY);
    assert_eq!(
        t.tl.try_execute(&low).err(),
        Some(Ok(Error::InvalidConfig)),
        "below the 48h floor"
    );
    t.tl.execute(&ok);
    assert_eq!(t.tl.config().standard_delay, 3 * DAY);
    assert_eq!(t.tl.config().upgrade_delay, 10 * DAY);
}

#[test]
fn constructor_rejects_short_delays() {
    let env = Env::default();
    let bad = Config {
        admin: Address::generate(&env),
        standard_delay: MIN_STANDARD_DELAY,
        upgrade_delay: MIN_UPGRADE_DELAY - 1,
    };
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        env.register(Timelock, (bad,));
    }))
    .is_err());
}

#[test]
fn guardian_powers_stay_direct() {
    // The registry guardian is not behind the Timelock: deactivation is immediate.
    let t = setup();
    t.env.mock_all_auths();
    let o = Address::generate(&t.env);
    assert_eq!(t.reg.try_deactivate(&o), Err(Ok(RegError::NotRegistered)));
}

#[test]
fn admin_rotation_goes_through_the_timelock() {
    let t = setup();
    let new_admin = Address::generate(&t.env);
    t.env.mock_all_auths();
    let id = t.tl.queue(
        &t.tl.address,
        &Symbol::new(&t.env, "set_admin"),
        &vec![&t.env, new_admin.into_val(&t.env)],
    );
    let bad =
        t.tl.queue(&t.tl.address, &Symbol::new(&t.env, "nope"), &vec![&t.env]);
    t.env.set_auths(&[]);
    t.wait(MIN_STANDARD_DELAY);
    // Handing over admin waits the upgrade delay, not the standard one.
    assert_eq!(t.tl.try_execute(&id).err(), Some(Ok(Error::NotReady)));
    t.wait(MIN_UPGRADE_DELAY - MIN_STANDARD_DELAY);
    t.tl.execute(&id);
    assert_eq!(t.tl.config().admin, new_admin);
    assert_eq!(t.tl.try_execute(&bad).err(), Some(Ok(Error::BadSelfCall)));
}

#[test]
fn target_role_rotation_through_the_timelock() {
    let t = setup();
    assert_eq!(
        t.tl.delay_for(&Symbol::new(&t.env, "set_admin")),
        MIN_UPGRADE_DELAY
    );
    assert_eq!(
        t.tl.delay_for(&Symbol::new(&t.env, "set_guardian")),
        MIN_STANDARD_DELAY
    );
    let g = Address::generate(&t.env);
    let a = Address::generate(&t.env);
    t.env.mock_all_auths();
    let gid = t.tl.queue(
        &t.reg.address,
        &Symbol::new(&t.env, "set_guardian"),
        &vec![&t.env, g.into_val(&t.env)],
    );
    let aid = t.tl.queue(
        &t.reg.address,
        &Symbol::new(&t.env, "set_admin"),
        &vec![&t.env, a.into_val(&t.env)],
    );
    t.env.set_auths(&[]);
    t.wait(MIN_STANDARD_DELAY);
    t.tl.execute(&gid);
    assert_eq!(t.reg.config().guardian, g);
    assert_eq!(t.tl.try_execute(&aid).err(), Some(Ok(Error::NotReady)));
    t.wait(MIN_UPGRADE_DELAY - MIN_STANDARD_DELAY);
    t.tl.execute(&aid);
    assert_eq!(t.reg.config().admin, a);
    // The Timelock no longer controls the registry.
    t.env.mock_all_auths();
    let late = t.queue_set_params(3_000 * USDC);
    t.env.set_auths(&[]);
    t.wait(MIN_STANDARD_DELAY);
    assert!(t.tl.try_execute(&late).is_err());
}

// ------------------------------------------------------------------ pre-beta hardening (docs/PREBETA-REVIEW.md)

#[test]
fn queue_rejects_more_than_sixteen_args() {
    let t = setup();
    t.env.mock_all_auths();
    let mut args = soroban_sdk::Vec::new(&t.env);
    for i in 0..MAX_ARGS {
        args.push_back(i.into_val(&t.env));
    }
    let f = Symbol::new(&t.env, "set_params");
    t.tl.queue(&t.reg.address, &f, &args); // exactly 16 is fine
    args.push_back(0u32.into_val(&t.env));
    assert_eq!(
        t.tl.try_queue(&t.reg.address, &f, &args).err(),
        Some(Ok(Error::TooManyArgs))
    );
}

#[test]
fn grace_window_boundaries_are_inclusive() {
    let t = setup();
    let id = t.queue_set_params(2_000 * USDC);
    t.wait(MIN_STANDARD_DELAY + GRACE_PERIOD);
    t.tl.execute(&id); // eta + grace is still executable
    let id2 = t.queue_set_params(3_000 * USDC);
    t.wait(MIN_STANDARD_DELAY + GRACE_PERIOD + 1);
    assert_eq!(t.tl.try_execute(&id2).err(), Some(Ok(Error::Expired)));
    t.env.mock_all_auths();
    t.tl.cancel(&id2); // expired ops can be cleaned up
    assert_eq!(t.tl.try_operation(&id2).err(), Some(Ok(Error::NotFound)));
    assert_eq!(t.tl.try_cancel(&id2).err(), Some(Ok(Error::NotFound)));
}

#[test]
fn self_calls_with_bad_arguments_revert_and_stay_queued() {
    let t = setup();
    t.env.mock_all_auths();
    let me = t.tl.address.clone();
    // Wrong arity: BadSelfCall.
    let id = t.tl.queue(
        &me,
        &Symbol::new(&t.env, "set_delays"),
        &vec![&t.env, (3 * DAY).into_val(&t.env)],
    );
    // Wrong type for set_admin.
    let id2 = t.tl.queue(
        &me,
        &Symbol::new(&t.env, "set_admin"),
        &vec![&t.env, 5u32.into_val(&t.env)],
    );
    // Upgrade delay applies to set_admin even on itself.
    assert_eq!(
        t.tl.operation(&id2).eta,
        t.env.ledger().timestamp() + MIN_UPGRADE_DELAY
    );
    t.env.set_auths(&[]);
    t.wait(MIN_UPGRADE_DELAY);
    assert_eq!(t.tl.try_execute(&id).err(), Some(Ok(Error::BadSelfCall)));
    assert_eq!(t.tl.try_execute(&id2).err(), Some(Ok(Error::BadSelfCall)));
    assert!(
        t.tl.try_operation(&id).is_ok(),
        "still queued after the revert"
    );
    assert_eq!(t.tl.config().admin, t.admin);
}

/// PB-09. The delay is chosen by function name only: `upgrade` and `set_admin` wait the
/// upgrade delay, everything else 48h. `NectarPool.set_adapter` is as powerful as an upgrade
/// for up to (1 − adapter_buffer_bps) of pool cash, because `supply_to_adapter` is
/// permissionless and sends cash to whatever adapter is set. It waits only 48h.
#[test]
#[ignore = "PB-09 (low): fund-routing setters such as pool.set_adapter get the 48h delay, not the upgrade delay"]
fn pb09_set_adapter_waits_the_upgrade_delay() {
    let t = setup();
    t.env.mock_all_auths();
    let pool = Address::generate(&t.env);
    let id = t.tl.queue(
        &pool,
        &Symbol::new(&t.env, "set_adapter"),
        &vec![&t.env, Some(Address::generate(&t.env)).into_val(&t.env)],
    );
    assert!(
        t.tl.operation(&id).eta >= t.env.ledger().timestamp() + t.tl.config().upgrade_delay,
        "set_adapter waits only {}s",
        t.tl.operation(&id).eta - t.env.ledger().timestamp()
    );
}

/// Pre-deploy audit, finding 1: calls that can move or freeze funds wait the upgrade delay.
#[test]
fn fund_moving_config_calls_wait_the_upgrade_delay() {
    let t = setup();
    for n in [
        "upgrade",
        "set_admin",
        "set_delays",
        "set_adapter",
        "set_config",
        "write_down_adapter",
    ] {
        assert_eq!(
            t.tl.delay_for(&Symbol::new(&t.env, n)),
            MIN_UPGRADE_DELAY,
            "{n}"
        );
    }
    for n in [
        "create_line",
        "set_route",
        "set_collateral_cap",
        "set_oracles",
        "set_venue",
    ] {
        assert_eq!(
            t.tl.delay_for(&Symbol::new(&t.env, n)),
            MIN_STANDARD_DELAY,
            "{n}"
        );
    }
}

/// Pre-deploy audit, finding 5: a raised upgrade delay can't be cut back faster than itself.
#[test]
fn raised_upgrade_delay_cannot_be_shortcut() {
    let t = setup();
    t.env.mock_all_auths();
    let set = Symbol::new(&t.env, "set_delays");
    let raise = t.tl.queue(
        &t.tl.address,
        &set,
        &vec![
            &t.env,
            MIN_STANDARD_DELAY.into_val(&t.env),
            (14 * DAY).into_val(&t.env),
        ],
    );
    t.wait(MIN_UPGRADE_DELAY);
    t.tl.execute(&raise);
    let cut = t.tl.queue(
        &t.tl.address,
        &set,
        &vec![
            &t.env,
            MIN_STANDARD_DELAY.into_val(&t.env),
            MIN_UPGRADE_DELAY.into_val(&t.env),
        ],
    );
    assert_eq!(
        t.tl.operation(&cut).eta,
        t.env.ledger().timestamp() + 14 * DAY
    );
}
