//! Blend v2.0.0 deployment for tests. Port of `blend-contract-sdk` 2.22.0 `testutils`
//! (that crate targets soroban-sdk 22, so it can't be linked against our SDK 30 contracts).

use soroban_sdk::{
    testutils::{Address as _, BytesN as _},
    token::StellarAssetClient,
    vec, Address, BytesN, Env, String, Vec,
};

pub mod backstop {
    soroban_sdk::contractimport!(file = "./wasm/backstop.wasm");
}
pub mod emitter {
    soroban_sdk::contractimport!(file = "./wasm/emitter.wasm");
}
pub mod pool_factory {
    soroban_sdk::contractimport!(file = "./wasm/pool_factory.wasm");
}
pub mod pool {
    soroban_sdk::contractimport!(file = "./wasm/pool.wasm");
}
pub mod comet {
    soroban_sdk::contractimport!(file = "./wasm/comet.wasm");
}

pub fn reserve_config(index: u32) -> pool::ReserveConfig {
    pool::ReserveConfig {
        decimals: 7,
        c_factor: 0_7500000,
        l_factor: 0_7500000,
        util: 0_7500000,
        max_util: 0_9500000,
        r_base: 0_0100000,
        r_one: 0_0500000,
        r_two: 0_5000000,
        r_three: 1_5000000,
        reactivity: 0_0000020,
        index,
        supply_cap: 100_000_000_0000000,
        enabled: true,
    }
}

pub struct Blend<'a> {
    pub backstop: backstop::Client<'a>,
    pub pool_factory: pool_factory::Client<'a>,
}

/// Deploys emitter, Comet BLND:USDC LP, backstop and pool factory (as the SDK fixture does).
pub fn deploy<'a>(env: &Env, deployer: &Address, blnd: &Address, usdc: &Address) -> Blend<'a> {
    env.cost_estimate().budget().reset_unlimited();
    let emitter = env.register(emitter::WASM, ());
    let backstop = Address::generate(env);
    let pool_factory = Address::generate(env);
    let comet = env.register(comet::WASM, ());
    let blnd_c = StellarAssetClient::new(env, blnd);
    let usdc_c = StellarAssetClient::new(env, usdc);
    blnd_c.mint(deployer, &(1_000_0000000 * 2001));
    usdc_c.mint(deployer, &(25_0000000 * 2001));
    let comet_c = comet::Client::new(env, &comet);
    comet_c.init(
        deployer,
        &vec![env, blnd.clone(), usdc.clone()],
        &vec![env, 0_8000000, 0_2000000],
        &vec![env, 1_000_0000000, 25_0000000],
        &0_0030000,
    );
    comet_c.join_pool(
        &199_900_0000000,
        &vec![env, 1_000_0000000 * 2000, 25_0000000 * 2000],
        deployer,
    );
    blnd_c.set_admin(&emitter);
    emitter::Client::new(env, &emitter).initialize(blnd, &backstop, &comet);
    env.register_at(
        &backstop,
        backstop::WASM,
        (
            comet.clone(),
            emitter,
            blnd.clone(),
            usdc.clone(),
            pool_factory.clone(),
            Vec::<(Address, i128)>::new(env),
        ),
    );
    let pool_hash = env.deployer().upload_contract_wasm(pool::WASM);
    env.register_at(
        &pool_factory,
        pool_factory::WASM,
        (pool_factory::PoolInitMeta {
            backstop: backstop.clone(),
            blnd_id: blnd.clone(),
            pool_hash,
        },),
    );
    env.cost_estimate().budget().reset_default();
    Blend {
        backstop: backstop::Client::new(env, &backstop),
        pool_factory: pool_factory::Client::new(env, &pool_factory),
    }
}

/// Deploys an active pool with the given reserves (index = position in `assets`).
pub fn active_pool<'a>(
    env: &Env,
    b: &Blend,
    deployer: &Address,
    oracle: &Address,
    assets: &[Address],
) -> pool::Client<'a> {
    env.cost_estimate().budget().reset_unlimited();
    let addr = b.pool_factory.deploy(
        deployer,
        &String::from_str(env, "nectar-harness"),
        &BytesN::<32>::random(env),
        oracle,
        &0_1000000,
        &4,
        &1_0000000,
    );
    let p = pool::Client::new(env, &addr);
    for (i, a) in assets.iter().enumerate() {
        p.queue_set_reserve(a, &reserve_config(i as u32));
        p.set_reserve(a);
    }
    b.backstop.deposit(deployer, &addr, &50_000_0000000);
    p.set_status(&3);
    p.update_status();
    env.cost_estimate().budget().reset_default();
    p
}
