//! Pre-deploy audit regression: the adapter drain path must wait the 7-day upgrade delay,
//! long enough for every depositor to exit first.
use super::*;
use soroban_sdk::{vec, IntoVal, Symbol};
use timelock::{
    Config as TlConfig, Timelock, TimelockClient, MIN_STANDARD_DELAY, MIN_UPGRADE_DELAY,
};

/// Beta wiring: pool admin = Timelock, no adapter, adapter_buffer_bps = 10000. A compromised
/// admin queues `set_config(adapter_buffer_bps = 0)` and `set_adapter(evil)`. Before the fix both
/// executed after 48h and drained 100% of cash. Now both wait 7 days, and depositors who see
/// the public queue can withdraw in full before then.
#[test]
fn adapter_drain_path_waits_the_upgrade_delay_and_depositors_exit_first() {
    let env = Env::default();
    env.ledger().set_timestamp(1_800_000_000);
    let multisig = Address::generate(&env);
    let tl_id = env.register(
        Timelock,
        (TlConfig {
            admin: multisig.clone(),
            standard_delay: MIN_STANDARD_DELAY,
            upgrade_delay: MIN_UPGRADE_DELAY,
        },),
    );
    let tl = TimelockClient::new(&env, &tl_id);
    let sac = env.register_stellar_asset_contract_v2(Address::generate(&env));
    let usdc = TokenClient::new(&env, &sac.address());
    let mint = StellarAssetClient::new(&env, &sac.address());
    let mut c = cfg(&env, &sac.address(), &Address::generate(&env));
    c.admin = tl_id.clone();
    c.senior_cap = 20_000 * USDC;
    c.junior_cap = 5_000 * USDC;
    c.adapter_buffer_bps = 10_000;
    let pool_id = env.register(NectarPool, (c.clone(),));
    let pool = NectarPoolClient::new(&env, &pool_id);

    env.mock_all_auths();
    let j = Address::generate(&env);
    mint.mint(&j, &(5_000 * USDC));
    pool.junior_deposit(&j, &(5_000 * USDC));
    let mut seniors = std::vec::Vec::new();
    for _ in 0..2 {
        let s = Address::generate(&env);
        mint.mint(&s, &(10_000 * USDC));
        pool.deposit(&s, &(10_000 * USDC));
        seniors.push(s);
    }
    assert_eq!(usdc.balance(&pool_id), 25_000 * USDC);
    assert_eq!(
        pool.try_supply_to_adapter(&USDC),
        Err(Ok(Error::NotConfigured))
    );

    // Adapter that keeps everything (mode 3: pays nothing back).
    let evil = env.register(super::mock_adapter::MockAdapter, (sac.address(), 3u32));
    let mut c2 = c.clone();
    c2.adapter_buffer_bps = 0;
    let t0 = env.ledger().timestamp();
    let id1 = tl.queue(
        &pool_id,
        &Symbol::new(&env, "set_config"),
        &vec![&env, c2.into_val(&env)],
    );
    let id2 = tl.queue(
        &pool_id,
        &Symbol::new(&env, "set_adapter"),
        &vec![&env, Some(evil.clone()).into_val(&env)],
    );
    assert_eq!(tl.operation(&id1).eta, t0 + MIN_UPGRADE_DELAY);
    assert_eq!(tl.operation(&id2).eta, t0 + MIN_UPGRADE_DELAY);

    env.set_auths(&[]);
    env.ledger().set_timestamp(t0 + MIN_STANDARD_DELAY);
    assert!(tl.try_execute(&id1).is_err(), "not executable after 48h");
    assert!(tl.try_execute(&id2).is_err(), "not executable after 48h");

    // Depositors exit during the window (cooldown is long past).
    env.mock_all_auths();
    for s in seniors.iter() {
        let sh = pool.balance(s);
        pool.redeem(s, &sh);
    }
    let jsh = pool.junior_balance(&j);
    pool.junior_redeem(&j, &jsh);
    assert!(
        usdc.balance(&pool_id) <= 2,
        "everything left except rounding dust"
    );
    assert_eq!(usdc.balance(&evil), 0);
}
