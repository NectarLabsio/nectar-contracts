//! House-line liquidation through the unchanged BlendLiquidationExecutor against Blend v2
//! forks running their mainnet pool WASM (contracts #48, #49): Templar Precept and BLNT V3.
//!
//! Each fork pool is registered directly with its constructor (not through a factory) and run
//! with admin status. The scenario is the same as `house_line_liquidation_end_to_end_on_real_blend`:
//! XLM falls 0.12 → 0.09, the borrower is put up for auction, and the pool funds the executor,
//! which fills, repays, withdraws, swaps and returns principal plus profit in one transaction.

use super::{mocks, U};
use blend_liquidation_executor::{
    BlendLiquidationExecutor, Config as ExConfig, FillParams, OracleAsset as ExAsset, Route,
};
use nectar_pool::{
    CollateralConfig, Config as PoolConfig, DexFeed, LineParams, Mode, NectarPool,
    NectarPoolClient, OracleAsset, Oracles,
};
use operator_registry::{Config as RegConfig, OperatorRegistry, OperatorRegistryClient};
use soroban_sdk::{
    testutils::{Address as _, Ledger, LedgerInfo},
    token::{StellarAssetClient, TokenClient},
    vec,
    xdr::ToXdr,
    Address, Env, String,
};

pub mod precept {
    soroban_sdk::contractimport!(file = "./wasm/precept_pool.wasm");
}
pub mod blnt {
    soroban_sdk::contractimport!(file = "./wasm/blnt_v3_pool.wasm");
}

/// Backstop stand-ins. User liquidations never touch the backstop; the forks read it only when
/// the admin activates the pool (threshold and queued-withdrawal checks).
mod backstops {
    use soroban_sdk::{contract, contractimpl, contracttype, Address, Env, Vec};

    /// Precept/Blend v2 shape: threshold met, nothing queued.
    #[contracttype]
    pub struct PreceptPoolBackstopData {
        pub tokens: i128,
        pub shares: i128,
        pub q4w_pct: i128,
        pub blnd: i128,
        pub usdc: i128,
        pub token_spot_price: i128,
    }
    #[contract]
    pub struct PreceptBackstop;
    #[contractimpl]
    impl PreceptBackstop {
        pub fn pool_data(_e: Env, _pool: Address) -> PreceptPoolBackstopData {
            let big = 1_000_000_000_0000000i128;
            PreceptPoolBackstopData {
                tokens: big,
                shares: big,
                q4w_pct: 0,
                blnd: big,
                usdc: big,
                token_spot_price: 1_0000000,
            }
        }
    }

    /// BLNT V3 shape: nothing queued, no tiers configured.
    #[contracttype]
    pub struct BlntPoolBackstopData {
        pub active_value: i128,
        pub q4w_pct: i128,
        pub tiers: Vec<u32>,
    }
    #[contract]
    pub struct BlntBackstop;
    #[contractimpl]
    impl BlntBackstop {
        pub fn pool_data(e: Env, _pool: Address) -> BlntPoolBackstopData {
            BlntPoolBackstopData {
                active_value: 1_000_000_0000000,
                q4w_pct: 0,
                tiers: Vec::new(&e),
            }
        }
    }
}

fn env() -> Env {
    let env = Env::default();
    // Fork constructors call admin.require_auth() during registration (not a root invocation).
    env.mock_all_auths_allowing_non_root_auth();
    env.ledger().set(LedgerInfo {
        timestamp: 1_800_000_000,
        protocol_version: 30,
        sequence_number: 1_000,
        network_id: [0; 32],
        base_reserve: 10,
        min_temp_entry_ttl: 17_280,
        min_persistent_entry_ttl: 518_400,
        max_entry_ttl: 3_110_400,
    });
    env
}

fn advance(
    env: &Env,
    oracle: &mocks::OracleClient,
    usdc: &Address,
    xlm: &Address,
    n: u32,
    px: i128,
) {
    let l = env.ledger().get();
    env.ledger().set(LedgerInfo {
        timestamp: l.timestamp + 5 * n as u64,
        sequence_number: l.sequence_number + n,
        ..l
    });
    oracle.set(&OracleAsset::Stellar(usdc.clone()), &1_0000000);
    oracle.set(&OracleAsset::Stellar(xlm.clone()), &px);
}

/// Runs the scenario against `$m` (a contractimport module). `$extra` builds the full
/// constructor tuple from (env, admin, oracle, backstop, blnd), and `$cfg` builds the fork's ReserveConfig for an index.
macro_rules! venue_e2e {
    ($m:ident, $backstop:path, $extra:expr, $cfg:expr) => {{
        let env = env();
        let deployer = Address::generate(&env);
        let usdc = env
            .register_stellar_asset_contract_v2(deployer.clone())
            .address();
        let xlm = env
            .register_stellar_asset_contract_v2(deployer.clone())
            .address();
        let blnd = env
            .register_stellar_asset_contract_v2(deployer.clone())
            .address();
        let usdc_admin = StellarAssetClient::new(&env, &usdc);
        let xlm_admin = StellarAssetClient::new(&env, &xlm);
        let oracle_id = env.register(mocks::Oracle, ());
        let oracle = mocks::OracleClient::new(&env, &oracle_id);
        oracle.set(&OracleAsset::Stellar(usdc.clone()), &1_0000000);
        oracle.set(&OracleAsset::Stellar(xlm.clone()), &0_1200000);

        // --- Fork pool: admin-run, no backstop deposit.
        env.cost_estimate().budget().reset_unlimited();
        let backstop = env.register($backstop, ());
        let market_id = env.register(
            $m::WASM,
            $extra(&env, &deployer, &oracle_id, &backstop, &blnd),
        );
        let market = $m::Client::new(&env, &market_id);
        for (i, a) in [usdc.clone(), xlm.clone()].iter().enumerate() {
            market.queue_set_reserve(a, &$cfg(i as u32));
            market.set_reserve(a);
        }
        market.set_status(&0);
        let submit = |who: &Address, kind: u32, asset: &Address, amount: i128| {
            env.cost_estimate().budget().reset_unlimited();
            market.submit(
                who,
                who,
                who,
                &vec![
                    &env,
                    $m::Request {
                        request_type: kind,
                        address: asset.clone(),
                        amount,
                    },
                ],
            );
        };
        let lender = Address::generate(&env);
        usdc_admin.mint(&lender, &(20_000 * U));
        submit(&lender, 0, &usdc, 20_000 * U);
        let user = Address::generate(&env);
        xlm_admin.mint(&user, &(10_000 * U));
        submit(&user, 2, &xlm, 10_000 * U);
        submit(&user, 4, &usdc, 600 * U);
        env.cost_estimate().budget().reset_default();

        // --- Nectar core (beta-shaped caps)
        let admin = Address::generate(&env);
        let guardian = Address::generate(&env);
        let pool_id = env.register(
            NectarPool,
            (PoolConfig {
                usdc: usdc.clone(),
                admin: admin.clone(),
                guardian: guardian.clone(),
                senior_cap: 20_000 * U,
                junior_cap: 5_000 * U,
                senior_daily_limit: 20_000 * U,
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
                adapter_buffer_bps: 10_000,
            },),
        );
        let nectar = NectarPoolClient::new(&env, &pool_id);
        let reg_id = env.register(
            OperatorRegistry,
            (RegConfig {
                admin: admin.clone(),
                guardian: guardian.clone(),
                usdc: usdc.clone(),
                min_bond: 1_000 * U,
                unbonding_secs: 7 * 86_400,
            },),
        );
        let reg = OperatorRegistryClient::new(&env, &reg_id);
        reg.set_pool(&pool_id);
        nectar.set_registry(&reg_id);
        let router_id = env.register(mocks::Router, ());
        let router = mocks::RouterClient::new(&env, &router_id);
        usdc_admin.mint(&router_id, &(100_000 * U));
        let ex_id = env.register(
            BlendLiquidationExecutor,
            (ExConfig {
                pool: pool_id.clone(),
                usdc: usdc.clone(),
                admin: admin.clone(),
                reflector: oracle_id.clone(),
                blend_pools: vec![&env, market_id.clone()],
            },),
        );
        blend_liquidation_executor::BlendLiquidationExecutorClient::new(&env, &ex_id).set_route(
            &xlm,
            &Route {
                router: router_id.clone(),
                oracle_asset: ExAsset::Stellar(xlm.clone()),
                max_slippage_bps: 200,
                max_staleness_secs: 600,
            },
        );
        nectar.set_oracles(&Oracles {
            external: oracle_id.clone(),
            dex: oracle_id.clone(),
        });
        nectar.set_collateral(
            &xlm,
            &CollateralConfig {
                external_asset: OracleAsset::Stellar(xlm.clone()),
                dex_feed: DexFeed::Disabled,
                max_deviation_bps: 500,
                max_staleness_secs: 600,
            },
        );
        nectar.set_collateral_cap(&xlm, &(25_000 * U));
        let junior = Address::generate(&env);
        usdc_admin.mint(&junior, &(5_000 * U));
        nectar.junior_deposit(&junior, &(5_000 * U));
        let senior = Address::generate(&env);
        usdc_admin.mint(&senior, &(20_000 * U));
        nectar.deposit(&senior, &(20_000 * U));
        let op = Address::generate(&env);
        usdc_admin.mint(&op, &(1_000 * U));
        reg.register(&op, &String::from_str(&env, "keeper-1"), &(1_000 * U));
        let line = nectar.create_line(&LineParams {
            market: market_id.clone(),
            collateral: xlm.clone(),
            executor: ex_id.clone(),
            mode: Mode::Atomic,
            notional_cap: 5_000 * U,
            per_exec_cap: 1_000 * U,
            haircut_bps: 1_000,
            discount_floor_bps: 200,
            premium_bps_per_year: 0,
            payer: None,
            expiry: env.ledger().timestamp() + 365 * 86_400,
        });

        // --- Underwater, auction, fill through Nectar.
        advance(&env, &oracle, &usdc, &xlm, 10, 0_0900000);
        env.cost_estimate().budget().reset_unlimited();
        let mut pct = 100u32;
        let auction = loop {
            match market.try_new_auction(
                &0,
                &user,
                &vec![&env, usdc.clone()],
                &vec![&env, xlm.clone()],
                &pct,
            ) {
                Ok(Ok(a)) => break a,
                _ if pct > 1 => pct -= 1,
                _ => panic!("no valid liquidation size"),
            }
        };
        advance(&env, &oracle, &usdc, &xlm, 200, 0_0900000);
        let bid_d = auction.bid.get(usdc.clone()).unwrap();
        let repay = bid_d * 102 / 100;
        router.set_rate(&895, &10_000);
        let tok = TokenClient::new(&env, &usdc);
        let cash0 = tok.balance(&pool_id);
        let liab0 = market.get_positions(&user).liabilities.get(0).unwrap();
        let params = FillParams {
            blend_pool: market_id.clone(),
            user: user.clone(),
            fill_pct: 100,
            collateral: xlm.clone(),
            repay,
            deadline: env.ledger().timestamp() + 60,
        }
        .to_xdr(&env);
        env.cost_estimate().budget().reset_unlimited();
        let profit = nectar.execute(&line, &op, &repay, &params);
        std::println!(
            "{}: pct {pct}, bid {bid_d}, profit {profit}",
            stringify!($m)
        );

        assert!(profit > 0, "profit {profit}");
        let keeper = tok.balance(&op);
        assert!(keeper > 0);
        assert_eq!(tok.balance(&pool_id), cash0 + profit - keeper);
        assert_eq!(tok.balance(&ex_id), 0, "executor holds no USDC");
        assert_eq!(
            TokenClient::new(&env, &xlm).balance(&ex_id),
            0,
            "executor holds no XLM"
        );
        let liab1 = market.get_positions(&user).liabilities.get(0).unwrap_or(0);
        assert!(liab1 < liab0, "debt {liab0} -> {liab1}");
        let exp = market.get_positions(&ex_id);
        assert!(exp.liabilities.is_empty() && exp.collateral.values().iter().all(|v| v == 0));
        assert!(tok.balance(&pool_id) >= nectar.obligations());
    }};
}

#[test]
fn house_line_liquidation_on_precept_pool() {
    venue_e2e!(
        precept,
        backstops::PreceptBackstop,
        |e: &Env, a: &Address, o: &Address, b: &Address, blnd: &Address| {
            (
                a.clone(),
                String::from_str(e, "venue"),
                o.clone(),
                0u32,
                4u32,
                1_0000000i128,
                b.clone(),
                blnd.clone(),
            )
        },
        |i: u32| precept::ReserveConfig {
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
            index: i,
            supply_cap: 100_000_000_0000000,
            enabled: true,
            min_position: 0,
        }
    );
}

#[test]
fn house_line_liquidation_on_blnt_v3_pool() {
    venue_e2e!(
        blnt,
        backstops::BlntBackstop,
        |e: &Env, a: &Address, o: &Address, b: &Address, blnd: &Address| {
            (
                a.clone(),
                String::from_str(e, "venue"),
                o.clone(),
                0_1000000u32,
                4u32,
                1_0000000i128,
                b.clone(),
                blnd.clone(),
                Option::<Address>::None,
            )
        },
        |i: u32| blnt::ReserveConfig {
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
            index: i,
            supply_cap: 100_000_000_0000000,
            enabled: true,
        }
    );
}

/// The post-deploy venue proposals (contracts #53), applied in order as the Timelock would:
/// EURC collateral with the external feed only, the Aquarius EURC route, BLNT Fixed allowlisted
/// next to Blend Fixed V2, and three lines whose notional sums to the beta's 5,000. Then an
/// EURC-collateral borrower on the BLNT V3 pool is liquidated through the EURC line.
#[test]
fn venue_proposals_then_eurc_liquidation_on_blnt_v3() {
    use aquarius_router_shim::{AquariusRouterShim, AquariusRouterShimClient};
    use soroban_sdk::Symbol;

    let env = env();
    let deployer = Address::generate(&env);
    let usdc = env
        .register_stellar_asset_contract_v2(deployer.clone())
        .address();
    let xlm = env
        .register_stellar_asset_contract_v2(deployer.clone())
        .address();
    let eurc = env
        .register_stellar_asset_contract_v2(deployer.clone())
        .address();
    let blnt_tkn = env
        .register_stellar_asset_contract_v2(deployer.clone())
        .address();
    let usdc_admin = StellarAssetClient::new(&env, &usdc);
    let eurc_admin = StellarAssetClient::new(&env, &eurc);
    let oracle_id = env.register(mocks::Oracle, ());
    let oracle = mocks::OracleClient::new(&env, &oracle_id);
    let eur_sym = OracleAsset::Other(Symbol::new(&env, "EURC"));
    let set_prices = |eur: i128| {
        oracle.set(&OracleAsset::Stellar(usdc.clone()), &1_0000000);
        oracle.set(&OracleAsset::Stellar(xlm.clone()), &0_1200000);
        oracle.set(&OracleAsset::Stellar(eurc.clone()), &eur); // BLNT pool's own oracle
        oracle.set(&eur_sym, &eur); // Reflector external: Other("EURC")
    };
    set_prices(1_0800000);

    // --- BLNT V3 pool with USDC, XLM and EURC reserves.
    env.cost_estimate().budget().reset_unlimited();
    let backstop = env.register(backstops::BlntBackstop, ());
    let market_id = env.register(
        blnt::WASM,
        (
            deployer.clone(),
            String::from_str(&env, "blnt-fixed"),
            oracle_id.clone(),
            0_1000000u32,
            4u32,
            1_0000000i128,
            backstop,
            blnt_tkn,
            Option::<Address>::None,
        ),
    );
    let market = blnt::Client::new(&env, &market_id);
    for (i, a) in [usdc.clone(), xlm.clone(), eurc.clone()].iter().enumerate() {
        market.queue_set_reserve(
            a,
            &blnt::ReserveConfig {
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
                index: i as u32,
                supply_cap: 100_000_000_0000000,
                enabled: true,
            },
        );
        market.set_reserve(a);
    }
    market.set_status(&0);
    let submit = |who: &Address, kind: u32, asset: &Address, amount: i128| {
        env.cost_estimate().budget().reset_unlimited();
        market.submit(
            who,
            who,
            who,
            &vec![
                &env,
                blnt::Request {
                    request_type: kind,
                    address: asset.clone(),
                    amount,
                },
            ],
        );
    };
    let lender = Address::generate(&env);
    usdc_admin.mint(&lender, &(20_000 * U));
    submit(&lender, 0, &usdc, 20_000 * U);
    // 1,000 EURC at 1.08 × 0.75 = 810 of collateral value; 550 USDC owed ÷ 0.75 = 733 (HF 1.10).
    let user = Address::generate(&env);
    eurc_admin.mint(&user, &(1_000 * U));
    submit(&user, 2, &eurc, 1_000 * U);
    submit(&user, 4, &usdc, 550 * U);
    env.cost_estimate().budget().reset_default();

    // --- Nectar core as deployed for the beta (admin stands in for the Timelock).
    let admin = Address::generate(&env);
    let guardian = Address::generate(&env);
    let pool_id = env.register(
        NectarPool,
        (PoolConfig {
            usdc: usdc.clone(),
            admin: admin.clone(),
            guardian: guardian.clone(),
            senior_cap: 20_000 * U,
            junior_cap: 5_000 * U,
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
            adapter_buffer_bps: 10_000,
        },),
    );
    let nectar = NectarPoolClient::new(&env, &pool_id);
    let reg_id = env.register(
        OperatorRegistry,
        (RegConfig {
            admin: admin.clone(),
            guardian: guardian.clone(),
            usdc: usdc.clone(),
            min_bond: 1_000 * U,
            unbonding_secs: 7 * 86_400,
        },),
    );
    let reg = OperatorRegistryClient::new(&env, &reg_id);
    reg.set_pool(&pool_id);
    nectar.set_registry(&reg_id);
    nectar.set_oracles(&Oracles {
        external: oracle_id.clone(),
        dex: oracle_id.clone(),
    });
    let blend_fixed_v2 = Address::generate(&env); // stand-in: only its allowlist entry matters here
    let ex_id = env.register(
        BlendLiquidationExecutor,
        (ExConfig {
            pool: pool_id.clone(),
            usdc: usdc.clone(),
            admin: admin.clone(),
            reflector: oracle_id.clone(),
            blend_pools: vec![&env, blend_fixed_v2.clone()],
        },),
    );
    let ex = blend_liquidation_executor::BlendLiquidationExecutorClient::new(&env, &ex_id);
    let shim_id = env.register(AquariusRouterShim, (admin.clone(),));
    let shim = AquariusRouterShimClient::new(&env, &shim_id);
    // Deploy-time XLM config (deploy-beta): collateral, cap, route through the shim.
    nectar.set_collateral(
        &xlm,
        &CollateralConfig {
            external_asset: OracleAsset::Stellar(xlm.clone()),
            dex_feed: DexFeed::Disabled,
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    nectar.set_collateral_cap(&xlm, &(5_000 * U));
    let junior = Address::generate(&env);
    usdc_admin.mint(&junior, &(5_000 * U));
    nectar.junior_deposit(&junior, &(5_000 * U));
    let senior = Address::generate(&env);
    usdc_admin.mint(&senior, &(10_000 * U));
    nectar.deposit(&senior, &(10_000 * U));
    let op = Address::generate(&env);
    usdc_admin.mint(&op, &(1_000 * U));
    reg.register(&op, &String::from_str(&env, "keeper-1"), &(1_000 * U));

    // --- The venue proposals, in queue order.
    let aq_id = env.register(mocks::Aquarius, ());
    let aq = mocks::AquariusClient::new(&env, &aq_id);
    let toks = if eurc < usdc {
        vec![&env, eurc.clone(), usdc.clone()]
    } else {
        vec![&env, usdc.clone(), eurc.clone()]
    };
    aq.init(&toks, &1, &1);
    usdc_admin.mint(&aq_id, &(100_000 * U));
    // 1. EURC collateral: external feed only (the Reflector DEX feed has no EURC).
    nectar.set_collateral(
        &eurc,
        &CollateralConfig {
            external_asset: eur_sym.clone(),
            dex_feed: DexFeed::Disabled,
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    // 2. Caps: XLM 4,000, EURC 1,000 (5,000 in total).
    nectar.set_collateral_cap(&xlm, &(4_000 * U));
    nectar.set_collateral_cap(&eurc, &(1_000 * U));
    // 3. Aquarius EURC venue on the shim; 4. EURC route on the executor.
    shim.set_venue(&eurc, &usdc, &aq_id);
    ex.set_route(
        &eurc,
        &Route {
            router: shim_id.clone(),
            oracle_asset: ExAsset::Other(Symbol::new(&env, "EURC")),
            max_slippage_bps: 200,
            max_staleness_secs: 600,
        },
    );
    // 5. BLNT Fixed next to Blend Fixed V2.
    ex.set_blend_pools(&vec![&env, blend_fixed_v2.clone(), market_id.clone()]);
    // 6-8. Lines.
    let line = |market: &Address, coll: &Address, cap: i128| LineParams {
        market: market.clone(),
        collateral: coll.clone(),
        executor: ex_id.clone(),
        mode: Mode::Atomic,
        notional_cap: cap,
        per_exec_cap: 1_000 * U,
        haircut_bps: 1_000,
        discount_floor_bps: 200,
        premium_bps_per_year: 0,
        payer: None,
        expiry: env.ledger().timestamp() + 365 * 86_400,
    };
    let l_blend_xlm = nectar.create_line(&line(&blend_fixed_v2, &xlm, 2_500 * U));
    let l_blnt_xlm = nectar.create_line(&line(&market_id, &xlm, 1_500 * U));
    let l_blnt_eurc = nectar.create_line(&line(&market_id, &eurc, 1_000 * U));
    assert_eq!((l_blend_xlm, l_blnt_xlm, l_blnt_eurc), (1, 2, 3));
    // Collateral caps bind: no more XLM or EURC notional fits.
    assert!(
        nectar.try_create_line(&line(&market_id, &xlm, 1)).is_err(),
        "XLM cap 4,000 is full"
    );
    assert!(
        nectar.try_create_line(&line(&market_id, &eurc, 1)).is_err(),
        "EURC cap 1,000 is full"
    );

    // --- EUR falls 1.08 → 0.95: collateral value 712 against 733 (HF 0.97).
    let l = env.ledger().get();
    env.ledger().set(LedgerInfo {
        timestamp: l.timestamp + 50,
        sequence_number: l.sequence_number + 10,
        ..l
    });
    set_prices(0_9500000);
    env.cost_estimate().budget().reset_unlimited();
    let mut pct = 100u32;
    let auction = loop {
        match market.try_new_auction(
            &0,
            &user,
            &vec![&env, usdc.clone()],
            &vec![&env, eurc.clone()],
            &pct,
        ) {
            Ok(Ok(a)) => break a,
            _ if pct > 1 => pct -= 1,
            _ => panic!("no valid liquidation size"),
        }
    };
    let l = env.ledger().get();
    env.ledger().set(LedgerInfo {
        timestamp: l.timestamp + 1_000,
        sequence_number: l.sequence_number + 200,
        ..l
    });
    set_prices(0_9500000);
    let bid = auction.bid.get(usdc.clone()).unwrap();
    let repay = bid * 102 / 100;
    aq.init(&toks, &9_450, &10_000); // market 0.945 vs oracle 0.95 (floor 0.931)
    let tok = TokenClient::new(&env, &usdc);
    let cash0 = tok.balance(&pool_id);
    let liab0 = market.get_positions(&user).liabilities.get(0).unwrap();
    let params = FillParams {
        blend_pool: market_id.clone(),
        user: user.clone(),
        fill_pct: 100,
        collateral: eurc.clone(),
        repay,
        deadline: env.ledger().timestamp() + 60,
    }
    .to_xdr(&env);
    env.cost_estimate().budget().reset_unlimited();
    let profit = nectar.execute(&l_blnt_eurc, &op, &repay, &params);
    std::println!("blnt eurc: pct {pct}, bid {bid}, profit {profit}");

    assert!(profit > 0, "profit {profit}");
    let keeper = tok.balance(&op);
    assert_eq!(tok.balance(&pool_id), cash0 + profit - keeper);
    for (who, name) in [(&ex_id, "executor"), (&shim_id, "shim")] {
        assert_eq!(tok.balance(who), 0, "{name} holds no USDC");
        assert_eq!(
            TokenClient::new(&env, &eurc).balance(who),
            0,
            "{name} holds no EURC"
        );
    }
    assert!(
        TokenClient::new(&env, &eurc).balance(&aq_id) > 0,
        "EURC was sold on Aquarius"
    );
    assert!(market.get_positions(&user).liabilities.get(0).unwrap_or(0) < liab0);
    assert!(tok.balance(&pool_id) >= nectar.obligations());
}

/// earnUSDC-shaped vault for the Precept test: SEP-41 share token (13 decimals) plus `redeem`.
mod vault {
    use soroban_sdk::{contract, contractimpl, symbol_short, token, Address, Env, String};
    #[contract]
    pub struct MockVault;
    #[contractimpl]
    impl MockVault {
        pub fn init(env: Env, asset: Address, num: i128, den: i128) {
            env.storage()
                .instance()
                .set(&symbol_short!("asset"), &asset);
            env.storage()
                .instance()
                .set(&symbol_short!("rate"), &(num, den));
        }
        pub fn set_rate(env: Env, num: i128, den: i128) {
            env.storage()
                .instance()
                .set(&symbol_short!("rate"), &(num, den));
        }
        pub fn mint(env: Env, to: Address, amount: i128) {
            let b = Self::balance(env.clone(), to.clone());
            env.storage().persistent().set(&to, &(b + amount));
        }
        pub fn balance(env: Env, id: Address) -> i128 {
            env.storage().persistent().get(&id).unwrap_or(0)
        }
        pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
            from.require_auth();
            let fb = Self::balance(env.clone(), from.clone());
            assert!(fb >= amount, "balance");
            env.storage().persistent().set(&from, &(fb - amount));
            Self::mint(env, to, amount);
        }
        pub fn decimals(_env: Env) -> u32 {
            13
        }
        pub fn name(env: Env) -> String {
            String::from_str(&env, "earnUSDC")
        }
        pub fn symbol(env: Env) -> String {
            String::from_str(&env, "earnUSDC")
        }
        pub fn query_asset(env: Env) -> Address {
            env.storage()
                .instance()
                .get(&symbol_short!("asset"))
                .unwrap()
        }
        pub fn preview_redeem(env: Env, shares: i128) -> i128 {
            let (n, d): (i128, i128) = env
                .storage()
                .instance()
                .get(&symbol_short!("rate"))
                .unwrap();
            shares * n / d
        }
        pub fn redeem(
            env: Env,
            shares: i128,
            receiver: Address,
            owner: Address,
            operator: Address,
        ) -> i128 {
            operator.require_auth();
            assert_eq!(operator, owner);
            let ob = Self::balance(env.clone(), owner.clone());
            assert!(ob >= shares, "shares");
            env.storage().persistent().set(&owner, &(ob - shares));
            let out = Self::preview_redeem(env.clone(), shares);
            token::TokenClient::new(&env, &Self::query_asset(env.clone())).transfer(
                &env.current_contract_address(),
                &receiver,
                &out,
            );
            out
        }
    }
}

/// Precept venue (contracts #57): an earnUSDC-collateralized borrower on the Precept pool WASM is
/// liquidated through the unchanged executor and shim, with the seized shares redeemed for USDC
/// by VaultRedeemPool. The executor's floor uses Reflector `Other("USDC")` as a proxy price.
#[test]
fn precept_earnusdc_liquidation_through_vault_redeem() {
    use aquarius_router_shim::{AquariusRouterShim, AquariusRouterShimClient};
    use soroban_sdk::Symbol;
    use vault_redeem_pool::VaultRedeemPool;
    const SH: i128 = 10_000_000_000_000; // 13-decimal share

    let env = env();
    let deployer = Address::generate(&env);
    let usdc = env
        .register_stellar_asset_contract_v2(deployer.clone())
        .address();
    let blnd = env
        .register_stellar_asset_contract_v2(deployer.clone())
        .address();
    let usdc_admin = StellarAssetClient::new(&env, &usdc);
    let earn_id = env.register(vault::MockVault, ());
    let earn = vault::MockVaultClient::new(&env, &earn_id);
    earn.init(&usdc, &10_230, &10_000_000_000); // 1 share → 1.023 USDC
    usdc_admin.mint(&earn_id, &(1_000_000 * U));
    let oracle_id = env.register(mocks::Oracle, ());
    let oracle = mocks::OracleClient::new(&env, &oracle_id);
    let usdc_sym = OracleAsset::Other(Symbol::new(&env, "USDC"));
    let set_prices = |earn_px: i128| {
        oracle.set(&OracleAsset::Stellar(usdc.clone()), &1_0000000);
        oracle.set(&OracleAsset::Stellar(earn_id.clone()), &earn_px); // Precept's own oracle
        oracle.set(&usdc_sym, &1_0000000); // Reflector external Other("USDC")
    };
    set_prices(1_0230000);

    // --- Precept pool with USDC (7 decimals) and earnUSDC (13 decimals).
    env.cost_estimate().budget().reset_unlimited();
    let backstop = env.register(backstops::PreceptBackstop, ());
    let market_id = env.register(
        precept::WASM,
        (
            deployer.clone(),
            String::from_str(&env, "earnusdc"),
            oracle_id.clone(),
            0u32,
            4u32,
            1_0000000i128,
            backstop,
            blnd,
        ),
    );
    let market = precept::Client::new(&env, &market_id);
    for (i, (a, dec)) in [(usdc.clone(), 7u32), (earn_id.clone(), 13u32)]
        .iter()
        .enumerate()
    {
        market.queue_set_reserve(
            a,
            &precept::ReserveConfig {
                decimals: *dec,
                c_factor: 0_7500000,
                l_factor: 0_7500000,
                util: 0_7500000,
                max_util: 0_9500000,
                r_base: 0_0100000,
                r_one: 0_0500000,
                r_two: 0_5000000,
                r_three: 1_5000000,
                reactivity: 0_0000020,
                index: i as u32,
                supply_cap: i128::MAX / 4,
                enabled: true,
                min_position: 0,
            },
        );
        market.set_reserve(a);
    }
    market.set_status(&0);
    let submit = |who: &Address, kind: u32, asset: &Address, amount: i128| {
        env.cost_estimate().budget().reset_unlimited();
        market.submit(
            who,
            who,
            who,
            &vec![
                &env,
                precept::Request {
                    request_type: kind,
                    address: asset.clone(),
                    amount,
                },
            ],
        );
    };
    let lender = Address::generate(&env);
    usdc_admin.mint(&lender, &(20_000 * U));
    submit(&lender, 0, &usdc, 20_000 * U);
    // 1,000 shares at 1.023 × 0.75 = 767 of collateral value; 560 owed ÷ 0.75 = 747 (HF 1.03).
    let user = Address::generate(&env);
    earn.mint(&user, &(1_000 * SH));
    submit(&user, 2, &earn_id, 1_000 * SH);
    submit(&user, 4, &usdc, 560 * U);
    env.cost_estimate().budget().reset_default();

    // --- Nectar core, beta-shaped.
    let admin = Address::generate(&env);
    let guardian = Address::generate(&env);
    let pool_id = env.register(
        NectarPool,
        (PoolConfig {
            usdc: usdc.clone(),
            admin: admin.clone(),
            guardian: guardian.clone(),
            senior_cap: 20_000 * U,
            junior_cap: 5_000 * U,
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
            adapter_buffer_bps: 10_000,
        },),
    );
    let nectar = NectarPoolClient::new(&env, &pool_id);
    let reg_id = env.register(
        OperatorRegistry,
        (RegConfig {
            admin: admin.clone(),
            guardian: guardian.clone(),
            usdc: usdc.clone(),
            min_bond: 1_000 * U,
            unbonding_secs: 7 * 86_400,
        },),
    );
    let reg = OperatorRegistryClient::new(&env, &reg_id);
    reg.set_pool(&pool_id);
    nectar.set_registry(&reg_id);
    nectar.set_oracles(&Oracles {
        external: oracle_id.clone(),
        dex: oracle_id.clone(),
    });
    let ex_id = env.register(
        BlendLiquidationExecutor,
        (ExConfig {
            pool: pool_id.clone(),
            usdc: usdc.clone(),
            admin: admin.clone(),
            reflector: oracle_id.clone(),
            blend_pools: vec![&env, market_id.clone()],
        },),
    );
    let ex = blend_liquidation_executor::BlendLiquidationExecutorClient::new(&env, &ex_id);
    let shim_id = env.register(AquariusRouterShim, (admin.clone(),));
    let shim = AquariusRouterShimClient::new(&env, &shim_id);
    let vrp_id = env.register(VaultRedeemPool, (earn_id.clone(),));
    // Venue wiring as Timelock proposals would do it.
    nectar.set_collateral(
        &earn_id,
        &CollateralConfig {
            external_asset: usdc_sym.clone(),
            dex_feed: DexFeed::Disabled,
            max_deviation_bps: 500,
            max_staleness_secs: 600,
        },
    );
    nectar.set_collateral_cap(&earn_id, &(1_000 * U));
    shim.set_venue(&earn_id, &usdc, &vrp_id);
    ex.set_route(
        &earn_id,
        &Route {
            router: shim_id.clone(),
            oracle_asset: ExAsset::Other(Symbol::new(&env, "USDC")),
            max_slippage_bps: 200,
            max_staleness_secs: 600,
        },
    );
    let junior = Address::generate(&env);
    usdc_admin.mint(&junior, &(5_000 * U));
    nectar.junior_deposit(&junior, &(5_000 * U));
    let op = Address::generate(&env);
    usdc_admin.mint(&op, &(1_000 * U));
    reg.register(&op, &String::from_str(&env, "keeper-1"), &(1_000 * U));
    let line = nectar.create_line(&LineParams {
        market: market_id.clone(),
        collateral: earn_id.clone(),
        executor: ex_id.clone(),
        mode: Mode::Atomic,
        notional_cap: 1_000 * U,
        per_exec_cap: 1_000 * U,
        haircut_bps: 1_000,
        discount_floor_bps: 200,
        premium_bps_per_year: 0,
        payer: None,
        expiry: env.ledger().timestamp() + 365 * 86_400,
    });

    // --- The vault marks down to 0.99 (still above the 0.98 floor): HF 742 / 747 = 0.99.
    let l = env.ledger().get();
    env.ledger().set(LedgerInfo {
        timestamp: l.timestamp + 50,
        sequence_number: l.sequence_number + 10,
        ..l
    });
    earn.set_rate(&9_900, &10_000_000_000);
    set_prices(0_9900000);
    env.cost_estimate().budget().reset_unlimited();
    let mut pct = 100u32;
    let auction = loop {
        match market.try_new_auction(
            &0,
            &user,
            &vec![&env, usdc.clone()],
            &vec![&env, earn_id.clone()],
            &pct,
        ) {
            Ok(Ok(a)) => break a,
            _ if pct > 1 => pct -= 1,
            _ => panic!("no valid liquidation size"),
        }
    };
    let l = env.ledger().get();
    env.ledger().set(LedgerInfo {
        timestamp: l.timestamp + 1_000,
        sequence_number: l.sequence_number + 200,
        ..l
    });
    set_prices(0_9900000);
    let bid = auction.bid.get(usdc.clone()).unwrap();
    let repay = bid * 102 / 100;
    let tok = TokenClient::new(&env, &usdc);
    let cash0 = tok.balance(&pool_id);
    let liab0 = market.get_positions(&user).liabilities.get(0).unwrap();
    let params = FillParams {
        blend_pool: market_id.clone(),
        user: user.clone(),
        fill_pct: 100,
        collateral: earn_id.clone(),
        repay,
        deadline: env.ledger().timestamp() + 60,
    }
    .to_xdr(&env);
    // A vault paying under the 0.98 floor: the whole execution reverts and nothing moves.
    earn.set_rate(&9_700, &10_000_000_000);
    env.cost_estimate().budget().reset_unlimited();
    assert!(nectar.try_execute(&line, &op, &repay, &params).is_err());
    assert_eq!(tok.balance(&pool_id), cash0);
    earn.set_rate(&9_900, &10_000_000_000);
    env.cost_estimate().budget().reset_unlimited();
    let profit = nectar.execute(&line, &op, &repay, &params);
    std::println!("precept earnUSDC: pct {pct}, bid {bid}, profit {profit}");

    assert!(profit > 0, "profit {profit}");
    assert_eq!(tok.balance(&pool_id), cash0 + profit - tok.balance(&op));
    for (who, name) in [
        (&ex_id, "executor"),
        (&shim_id, "shim"),
        (&vrp_id, "vault adapter"),
    ] {
        assert_eq!(tok.balance(who), 0, "{name} holds no USDC");
        assert_eq!(earn.balance(who), 0, "{name} holds no shares");
    }
    assert!(market.get_positions(&user).liabilities.get(0).unwrap_or(0) < liab0);
    assert!(tok.balance(&pool_id) >= nectar.obligations());
}
