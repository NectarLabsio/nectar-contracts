//! Pre-beta hardening on the real Blend v2 WASM (docs/PREBETA-REVIEW.md):
//! - resource/budget measurements of the hot paths, using the optimized Nectar WASM when
//!   `stellar contract build` has been run (falls back to native contracts, which undercount);
//! - PB-02: the pool's breaker gates the line's collateral, but the executor sells whatever
//!   collateral the operator names.

use super::*;
use soroban_sdk::testutils::cost_estimate::{
    InvocationResourceLimits, InvocationResources, NetworkInvocationResourceLimits,
};

/// Mainnet per-transaction instruction limit (SDK snapshot of network settings).
const MAINNET_INSNS: i64 = 400_000_000;

fn wasm(name: &str) -> Option<std::vec::Vec<u8>> {
    let p = std::format!(
        "{}/../../target/wasm32v1-none/release/{name}.wasm",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(p).ok()
}

struct Nectar<'a> {
    pool: NectarPoolClient<'a>,
    reg: OperatorRegistryClient<'a>,
    ex: Address,
    adapter: Address,
    op: Address,
    guardian: Address,
    junior: Address,
    seniors: std::vec::Vec<Address>,
    line: u64,
    wasm: bool,
}

/// Pool + registry + executor + adapter wired to the real Blend pool, launch-like parameters.
fn nectar<'a>(w: &World<'a>, use_wasm: bool) -> Nectar<'a> {
    let env = &w.env;
    let admin = Address::generate(env);
    let guardian = Address::generate(env);
    let pool_cfg = PoolConfig {
        usdc: w.usdc.clone(),
        admin: admin.clone(),
        guardian: guardian.clone(),
        senior_cap: 50_000 * U,
        junior_cap: 1_000_000 * U,
        senior_daily_limit: 10_000 * U,
        cooldown_secs: 3_600,
        min_coverage_bps: 1_000,
        min_junior_ratio_bps: 1_000,
        fee_base_bps: 0,
        fee_premium_bps: 1_500,
        fee_discount_bps: 1_000,
        keeper_bps: 1_000,
        junior_weight: 3,
        capacity_bps: 10_000,
        premium_grace_secs: 86_400,
        adapter_buffer_bps: 2_000,
    };
    let reg_cfg = RegConfig {
        admin: admin.clone(),
        guardian: guardian.clone(),
        usdc: w.usdc.clone(),
        min_bond: 1_000 * U,
        unbonding_secs: 7 * 86_400,
    };
    let bins = if use_wasm {
        match (
            wasm("nectar_pool"),
            wasm("operator_registry"),
            wasm("blend_liquidation_executor"),
            wasm("blend_supply_adapter"),
        ) {
            (Some(a), Some(b), Some(c), Some(d)) => Some((a, b, c, d)),
            _ => None,
        }
    } else {
        None
    };
    let pool_id = match &bins {
        Some(b) => env.register(b.0.as_slice(), (pool_cfg,)),
        None => env.register(NectarPool, (pool_cfg,)),
    };
    let reg_id = match &bins {
        Some(b) => env.register(b.1.as_slice(), (reg_cfg,)),
        None => env.register(OperatorRegistry, (reg_cfg,)),
    };
    let ex_cfg = ExConfig {
        pool: pool_id.clone(),
        usdc: w.usdc.clone(),
        admin: admin.clone(),
        reflector: w.oracle.address.clone(),
        blend_pools: vec![env, w.blend.address.clone()],
    };
    let ex_id = match &bins {
        Some(b) => env.register(b.2.as_slice(), (ex_cfg,)),
        None => env.register(BlendLiquidationExecutor, (ex_cfg,)),
    };
    let ad_cfg = AdConfig {
        pool: pool_id.clone(),
        blend_pool: w.blend.address.clone(),
        usdc: w.usdc.clone(),
        admin: admin.clone(),
        cap: 25_000 * U,
        max_util_bps: 9_500,
    };
    let ad_id = match &bins {
        Some(b) => env.register(b.3.as_slice(), (ad_cfg,)),
        None => env.register(BlendSupplyAdapter, (ad_cfg,)),
    };
    let pool = NectarPoolClient::new(env, &pool_id);
    let reg = OperatorRegistryClient::new(env, &reg_id);
    reg.set_pool(&pool_id);
    pool.set_registry(&reg_id);
    pool.set_adapter(&Some(ad_id.clone()));
    let router_id = env.register(mocks::Router, ());
    w.usdc_admin.mint(&router_id, &(1_000_000 * U));
    mocks::RouterClient::new(env, &router_id).set_rate(&895, &10_000);
    let ex = BlendLiquidationExecutorClient::new(env, &ex_id);
    ex.set_route(
        &w.xlm,
        &Route {
            router: router_id.clone(),
            oracle_asset: ExAsset::Stellar(w.xlm.clone()),
            max_slippage_bps: 200,
            max_staleness_secs: 600,
        },
    );
    pool.set_oracles(&Oracles {
        external: w.oracle.address.clone(),
        dex: w.oracle.address.clone(),
    });
    pool.set_collateral(
        &w.xlm,
        &CollateralConfig {
            external_asset: OracleAsset::Stellar(w.xlm.clone()),
            dex_feed: DexFeed::Disabled,
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    pool.set_collateral_cap(&w.xlm, &(25_000 * U));
    let junior = Address::generate(env);
    w.usdc_admin.mint(&junior, &(5_000 * U));
    pool.junior_deposit(&junior, &(5_000 * U));
    let mut seniors = std::vec::Vec::new();
    for _ in 0..2 {
        let s = Address::generate(env);
        w.usdc_admin.mint(&s, &(10_000 * U));
        pool.deposit(&s, &(10_000 * U));
        seniors.push(s);
    }
    let op = Address::generate(env);
    w.usdc_admin.mint(&op, &(1_000 * U));
    reg.register(&op, &String::from_str(env, "keeper-1"), &(1_000 * U));
    let line = pool.create_line(&LineParams {
        market: w.blend.address.clone(),
        collateral: w.xlm.clone(),
        executor: ex_id.clone(),
        mode: Mode::Atomic,
        notional_cap: 25_000 * U,
        per_exec_cap: 5_000 * U,
        haircut_bps: 1_000,
        discount_floor_bps: 200,
        premium_bps_per_year: 0,
        payer: None,
        expiry: env.ledger().timestamp() + 365 * 86_400,
    });
    Nectar {
        pool,
        reg,
        ex: ex_id,
        adapter: ad_id,
        op,
        guardian,
        junior,
        seniors,
        line,
        wasm: bins.is_some(),
    }
}

/// An underwater Blend borrower with a live auction: returns the fill params and repay amount.
fn auction(w: &World, ex_pool: &Address) -> (Address, i128) {
    let env = &w.env;
    let user = w.borrower();
    w.advance(10, 0_0900000);
    env.cost_estimate().budget().reset_unlimited();
    let mut pct = 100u32;
    let a = loop {
        match w.blend.try_new_auction(
            &0,
            &user,
            &vec![env, w.usdc.clone()],
            &vec![env, w.xlm.clone()],
            &pct,
        ) {
            Ok(Ok(a)) => break a,
            _ if pct > 1 => pct -= 1,
            _ => panic!("no valid liquidation size"),
        }
    };
    w.advance(200, 0_0900000);
    let _ = ex_pool;
    let bid = a.bid.get(w.usdc.clone()).unwrap();
    (user, bid * 102 / 100)
}

fn row(name: &str, r: &InvocationResources, fee: i64) -> std::string::String {
    std::format!(
        "| {name} | {} | {} | {} | {} | {} | {} | {} |",
        r.instructions,
        r.mem_bytes,
        r.memory_read_entries + r.disk_read_entries,
        r.write_entries,
        r.write_bytes,
        r.persistent_entry_rent_bumps,
        fee
    )
}

/// Measures each hot path as one top-level invocation, with the SDK's mainnet resource limits
/// enforced (an invocation over any limit panics). Prints a table for docs/PREBETA-REVIEW.md.
#[test]
fn budget_hot_paths_within_mainnet_limits() {
    let w = world();
    let env = &w.env;
    let n = nectar(&w, true);
    // Host budget unlimited; the SDK's mainnet per-invocation limits are what we enforce.
    env.cost_estimate().budget().reset_unlimited();
    env.cost_estimate()
        .enforce_resource_limits(InvocationResourceLimits::mainnet());
    let usdc = TokenClient::new(env, &w.usdc);
    let mut rows = std::vec::Vec::new();
    let mut measure = |name: &str| {
        let r = env.cost_estimate().resources();
        let fee = env.cost_estimate().fee().total;
        assert!(
            r.instructions < MAINNET_INSNS / 4,
            "{name}: {} instructions is over 25% of the mainnet limit",
            r.instructions
        );
        rows.push(row(name, &r, fee));
        r
    };

    let s = Address::generate(env);
    w.usdc_admin.mint(&s, &(5_000 * U));
    n.pool.deposit(&s, &(5_000 * U));
    measure("deposit (senior)");
    let j = Address::generate(env);
    w.usdc_admin.mint(&j, &(1_000 * U));
    n.pool.junior_deposit(&j, &(1_000 * U));
    measure("junior_deposit");

    n.pool.supply_to_adapter(&(24_000 * U));
    measure("supply_to_adapter (Blend supply)");

    let (user, repay) = auction(&w, &w.blend.address);
    let params = FillParams {
        blend_pool: w.blend.address.clone(),
        user: user.clone(),
        fill_pct: 100,
        collateral: w.xlm.clone(),
        repay,
        deadline: env.ledger().timestamp() + 60,
    }
    .to_xdr(env);
    let profit = n.pool.execute(&n.line, &n.op, &repay, &params);
    let ex_r = measure("execute (Blend fill+repay+withdraw, swap)");
    assert!(profit > 0);
    assert_eq!(usdc.balance(&n.ex), 0);

    // A large borrower creates interest on the adapter's Blend position; harvest books it.
    let b = Address::generate(env);
    w.xlm_admin.mint(&b, &(100_000 * U));
    w.submit(&b, 2, &w.xlm.clone(), 100_000 * U);
    w.submit(&b, 4, &w.usdc.clone(), 5_000 * U);
    w.advance(30 * 17_280, 0_0900000);
    n.pool.harvest();
    measure("harvest (Blend withdraw of yield)");

    // A withdrawal larger than pool cash pulls from the adapter (Blend withdraw).
    let cash = usdc.balance(&n.pool.address);
    let big = n.seniors[0].clone();
    let want = (cash + 1_000 * U).min(n.pool.max_withdraw(&big));
    assert!(
        want > cash,
        "withdrawal must need the adapter: cash {cash} want {want}"
    );
    n.pool.withdraw(&big, &want);
    measure("withdraw (pulls from adapter)");

    n.pool.recall_from_adapter(&n.guardian, &(1_000_000 * U));
    measure("recall_from_adapter (all)");

    n.pool.junior_redeem(&n.junior, &(1_000 * U));
    measure("junior_redeem");

    std::println!(
        "\nNectar contracts: {}\n| path | instructions | mem bytes | read entries | write entries | write bytes | rent bumps | fee estimate (stroops) |\n|---|---|---|---|---|---|---|---|",
        if n.wasm { "optimized WASM (target/wasm32v1-none/release)" } else { "NATIVE (run `stellar contract build` for WASM numbers)" }
    );
    for r in &rows {
        std::println!("{r}");
    }
    std::println!(
        "execute uses {:.1}% of the mainnet instruction limit",
        ex_r.instructions as f64 * 100.0 / MAINNET_INSNS as f64
    );
    let _ = (&n.reg, &n.adapter);
}

/// PB-02. `execute` checks the breaker and price of the LINE's collateral, but the executor
/// liquidates and sells `FillParams.collateral`, chosen by the operator; `line_id`, `market`
/// and `discount_floor_bps` are never consulted. With XLM's breaker tripped, a line on another
/// (healthy) collateral still sells XLM. Principal stays protected by the balance check; what
/// is bypassed is the breaker and the per-collateral capacity cap for that collateral.
#[test]
#[ignore = "PB-02 (low): breaker/caps apply to the line's collateral, executor sells any routed collateral"]
fn pb02_tripped_breaker_cannot_be_bypassed_through_another_line() {
    let w = world();
    let env = &w.env;
    let n = nectar(&w, false);
    // A second collateral Y with healthy feeds and its own line on the same executor.
    let y = env
        .register_stellar_asset_contract_v2(Address::generate(env))
        .address();
    w.oracle.set(&OracleAsset::Stellar(y.clone()), &1_0000000);
    n.pool.set_collateral(
        &y,
        &CollateralConfig {
            external_asset: OracleAsset::Stellar(y.clone()),
            dex_feed: DexFeed::Disabled,
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    n.pool.set_collateral_cap(&y, &(25_000 * U));
    let admin = n.pool.config().admin;
    n.pool.close_line(&admin, &n.line); // free capacity
    let line_y = n.pool.create_line(&LineParams {
        market: w.blend.address.clone(),
        collateral: y.clone(),
        executor: n.ex.clone(),
        mode: Mode::Atomic,
        notional_cap: 25_000 * U,
        per_exec_cap: 5_000 * U,
        haircut_bps: 1_000,
        discount_floor_bps: 200,
        premium_bps_per_year: 0,
        payer: None,
        expiry: env.ledger().timestamp() + 365 * 86_400,
    });
    let (user, repay) = auction(&w, &w.blend.address);
    // XLM gets a DEX feed; it deviates, anyone trips XLM's breaker, the feeds agree again,
    // but the guardian has not cleared it yet.
    let dex = OracleAsset::Other(soroban_sdk::Symbol::new(env, "XLMDEX"));
    n.pool.set_collateral(
        &w.xlm,
        &CollateralConfig {
            external_asset: OracleAsset::Stellar(w.xlm.clone()),
            dex_feed: DexFeed::Asset(dex.clone()),
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    w.oracle.set(&dex, &0_1000000);
    n.pool.trip_deviation(&w.xlm);
    w.oracle.set(&dex, &0_0900000);
    w.oracle.set(&OracleAsset::Stellar(y.clone()), &1_0000000); // Y feed fresh
    assert!(n.pool.collateral_paused(&w.xlm));
    let params = FillParams {
        blend_pool: w.blend.address.clone(),
        user,
        fill_pct: 100,
        collateral: w.xlm.clone(),
        repay,
        deadline: env.ledger().timestamp() + 60,
    }
    .to_xdr(env);
    env.cost_estimate().budget().reset_unlimited();
    let r = n.pool.try_execute(&line_y, &n.op, &repay, &params);
    std::println!("PB-02 execute result: {r:?}");
    assert!(
        r.is_err(),
        "XLM was liquidated and sold through the Y line while XLM's breaker is tripped: {r:?}"
    );
}
