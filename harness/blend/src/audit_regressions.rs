//! Pre-deploy audit regressions (liquidation path).
use super::*;

struct Setup<'a> {
    nectar: NectarPoolClient<'a>,
    pool_id: Address,
    ex_id: Address,
    line: u64,
    op: Address,
    soroswap: mocks::RouterClient<'a>,
}

fn setup<'a>(w: &World<'a>) -> Setup<'a> {
    let env = &w.env;
    let admin = Address::generate(env);
    let guardian = Address::generate(env);
    let pool_id = env.register(
        NectarPool,
        (PoolConfig {
            usdc: w.usdc.clone(),
            admin: admin.clone(),
            guardian: guardian.clone(),
            senior_cap: 50_000 * U,
            junior_cap: 1_000_000 * U,
            senior_daily_limit: 50_000 * U,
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
            adapter_buffer_bps: 5_000,
        },),
    );
    let nectar = NectarPoolClient::new(env, &pool_id);
    let reg_id = env.register(
        OperatorRegistry,
        (RegConfig {
            admin: admin.clone(),
            guardian: guardian.clone(),
            usdc: w.usdc.clone(),
            min_bond: 1_000 * U,
            unbonding_secs: 7 * 86_400,
        },),
    );
    let reg = OperatorRegistryClient::new(env, &reg_id);
    reg.set_pool(&pool_id);
    nectar.set_registry(&reg_id);
    let soroswap_id = env.register(mocks::Router, ());
    let soroswap = mocks::RouterClient::new(env, &soroswap_id);
    w.usdc_admin.mint(&soroswap_id, &(100_000 * U));
    let ex_id = env.register(
        BlendLiquidationExecutor,
        (ExConfig {
            pool: pool_id.clone(),
            usdc: w.usdc.clone(),
            admin: admin.clone(),
            reflector: w.oracle.address.clone(),
            blend_pools: vec![env, w.blend.address.clone()],
        },),
    );
    let ex = BlendLiquidationExecutorClient::new(env, &ex_id);
    ex.set_route(
        &w.xlm,
        &Route {
            router: soroswap_id.clone(),
            oracle_asset: ExAsset::Stellar(w.xlm.clone()),
            max_slippage_bps: 200,
            max_staleness_secs: 600,
        },
    );
    nectar.set_oracles(&Oracles {
        external: w.oracle.address.clone(),
        dex: w.oracle.address.clone(),
    });
    nectar.set_collateral(
        &w.xlm,
        &CollateralConfig {
            external_asset: OracleAsset::Stellar(w.xlm.clone()),
            dex_feed: DexFeed::Disabled,
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    nectar.set_collateral_cap(&w.xlm, &(25_000 * U));
    let junior = Address::generate(env);
    w.usdc_admin.mint(&junior, &(5_000 * U));
    nectar.junior_deposit(&junior, &(5_000 * U));
    let senior = Address::generate(env);
    w.usdc_admin.mint(&senior, &(20_000 * U));
    nectar.deposit(&senior, &(20_000 * U));
    let op = Address::generate(env);
    w.usdc_admin.mint(&op, &(1_000 * U));
    reg.register(&op, &String::from_str(env, "keeper-1"), &(1_000 * U));
    let line = nectar.create_line(&LineParams {
        market: w.blend.address.clone(),
        collateral: w.xlm.clone(),
        executor: ex_id.clone(),
        mode: Mode::Atomic,
        notional_cap: 10_000 * U,
        per_exec_cap: 5_000 * U,
        haircut_bps: 1_000,
        discount_floor_bps: 200,
        premium_bps_per_year: 0,
        payer: None,
        expiry: env.ledger().timestamp() + 365 * 86_400,
    });
    Setup {
        nectar,
        pool_id,
        ex_id,
        line,
        op,
        soroswap,
    }
}

/// Borrower with XLM *and* USDC collateral; the auction lot holds both. Before the fix an
/// operator could withdraw only XLM and repay part of the debt, leaving the executor holding a
/// Blend position (~126 USDC of value) after a run the pool booked as profitable.
#[test]
fn executor_refuses_to_keep_a_blend_position() {
    let w = world();
    let env = &w.env;
    let s = setup(&w);
    let usdc = TokenClient::new(env, &w.usdc);

    // 10,000 XLM ($1,200) + 300 USDC collateral, 840 USDC debt.
    let user = Address::generate(env);
    w.xlm_admin.mint(&user, &(10_000 * U));
    w.usdc_admin.mint(&user, &(300 * U));
    w.submit(&user, 2, &w.xlm.clone(), 10_000 * U);
    w.submit(&user, 2, &w.usdc.clone(), 300 * U);
    w.submit(&user, 4, &w.usdc.clone(), 840 * U);
    w.advance(10, 0_0900000);
    env.cost_estimate().budget().reset_unlimited();
    let mut pct = 100u32;
    let auction = loop {
        match w.blend.try_new_auction(
            &0,
            &user,
            &vec![env, w.usdc.clone()],
            &vec![env, w.usdc.clone(), w.xlm.clone()],
            &pct,
        ) {
            Ok(Ok(a)) => break a,
            _ if pct > 1 => pct -= 1,
            _ => panic!("no valid liquidation size"),
        }
    };
    w.advance(200, 0_0900000);
    let bid = auction.bid.get(w.usdc.clone()).unwrap();
    let lot_usdc = auction.lot.get(w.usdc.clone()).unwrap();
    let lot_xlm = auction.lot.get(w.xlm.clone()).unwrap();
    s.soroswap.set_rate(&895, &10_000);
    // Operator repays only what the XLM sale covers; the rest of the inherited debt stays
    // on the executor, backed by the USDC lot it never withdraws.
    let xlm_proceeds = lot_xlm * 895 / 10_000;
    let repay = xlm_proceeds * 99 / 100;
    std::println!("pct {pct} bid {bid} lot_usdc {lot_usdc} lot_xlm {lot_xlm} repay {repay}");

    let cash0 = usdc.balance(&s.pool_id);
    let params = FillParams {
        blend_pool: w.blend.address.clone(),
        user: user.clone(),
        fill_pct: 100,
        collateral: w.xlm.clone(),
        repay,
        deadline: env.ledger().timestamp() + 60,
    }
    .to_xdr(env);
    env.cost_estimate().budget().reset_unlimited();
    // The executor now refuses to end a run holding a Blend position (PositionLeft).
    assert!(s
        .nectar
        .try_execute(&s.line, &s.op, &repay, &params)
        .is_err());
    assert_eq!(usdc.balance(&s.pool_id), cash0, "nothing moved");
    let exp = w.blend.get_positions(&s.ex_id);
    assert!(
        exp.collateral.is_empty() && exp.liabilities.is_empty(),
        "executor stays flat"
    );
}

/// The executor ignores `_line_id`, so with one shared executor an operator could sell XLM
/// through the EUR line while the XLM breaker is tripped. The beta therefore deploys one
/// executor per line, each with only its own market and route: the same attempt fails.
#[test]
fn per_line_executor_blocks_breaker_bypass() {
    let w = world();
    let env = &w.env;
    let s = setup(&w);
    // A second collateral the pool lists (stands in for EURC), healthy on its own feed.
    let eur = env
        .register_stellar_asset_contract_v2(Address::generate(env))
        .address();
    w.oracle.set(&OracleAsset::Stellar(eur.clone()), &1_0800000);
    s.nectar.set_collateral(
        &eur,
        &CollateralConfig {
            external_asset: OracleAsset::Stellar(eur.clone()),
            dex_feed: DexFeed::Disabled,
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    s.nectar.set_collateral_cap(&eur, &(25_000 * U));
    // The EUR line's own executor: only this market, only an EUR route.
    let eur_ex = env.register(
        BlendLiquidationExecutor,
        (ExConfig {
            pool: s.pool_id.clone(),
            usdc: w.usdc.clone(),
            admin: Address::generate(env),
            reflector: w.oracle.address.clone(),
            blend_pools: vec![env, w.blend.address.clone()],
        },),
    );
    BlendLiquidationExecutorClient::new(env, &eur_ex).set_route(
        &eur,
        &Route {
            router: s.soroswap.address.clone(),
            oracle_asset: ExAsset::Stellar(eur.clone()),
            max_slippage_bps: 200,
            max_staleness_secs: 600,
        },
    );
    let eur_line = s.nectar.create_line(&LineParams {
        market: w.blend.address.clone(),
        collateral: eur.clone(),
        executor: eur_ex.clone(),
        mode: Mode::Atomic,
        notional_cap: 5_000 * U,
        per_exec_cap: 5_000 * U,
        haircut_bps: 1_000,
        discount_floor_bps: 200,
        premium_bps_per_year: 0,
        payer: None,
        expiry: env.ledger().timestamp() + 365 * 86_400,
    });

    let user = w.borrower();
    w.advance(10, 0_0900000);
    env.cost_estimate().budget().reset_unlimited();
    let mut pct = 100u32;
    let auction = loop {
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
    // XLM feed goes stale for > 600 s; anyone trips the XLM breaker.
    let l = env.ledger().get();
    env.ledger().set(LedgerInfo {
        timestamp: l.timestamp + 700,
        sequence_number: l.sequence_number + 140,
        ..l
    });
    w.oracle
        .set(&OracleAsset::Stellar(w.usdc.clone()), &1_0000000);
    w.oracle.set(&OracleAsset::Stellar(eur.clone()), &1_0800000);
    s.nectar.trip_stale(&w.xlm);
    assert!(s.nectar.collateral_paused(&w.xlm));
    // Feed returns (breaker stays tripped until guardian/admin clears it).
    w.oracle
        .set(&OracleAsset::Stellar(w.xlm.clone()), &0_0900000);
    s.soroswap.set_rate(&895, &10_000);

    let bid = auction.bid.get(w.usdc.clone()).unwrap();
    let repay = bid * 102 / 100;
    let params = FillParams {
        blend_pool: w.blend.address.clone(),
        user: user.clone(),
        fill_pct: 100,
        collateral: w.xlm.clone(),
        repay,
        deadline: env.ledger().timestamp() + 60,
    }
    .to_xdr(env);
    env.cost_estimate().budget().reset_unlimited();
    // The XLM line is refused...
    assert!(s
        .nectar
        .try_execute(&s.line, &s.op, &repay, &params)
        .is_err());
    // ...and so is the same XLM liquidation through the EUR line (its executor has no XLM route).
    assert!(s
        .nectar
        .try_execute(&eur_line, &s.op, &repay, &params)
        .is_err());
    assert!(s.nectar.collateral_paused(&w.xlm));
}
