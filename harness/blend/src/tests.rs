//! Scenarios against the real Blend v2.0.0 pool.

use crate::blend::{self, pool};
use aquarius_router_shim::{AquariusRouterShim, AquariusRouterShimClient};
use blend_liquidation_executor::{
    BlendLiquidationExecutor, BlendLiquidationExecutorClient, Config as ExConfig, FillParams,
    OracleAsset as ExAsset, Route,
};
use blend_supply_adapter::{BlendSupplyAdapter, BlendSupplyAdapterClient, Config as AdConfig};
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
    Address, Env, String, Vec,
};

const U: i128 = 10_000_000;

mod mocks {
    use soroban_sdk::{contract, contractimpl, symbol_short, token, Address, Env, Vec};

    /// SEP-40 price feed (7 decimals) used by Blend, the Nectar breaker and the executor.
    #[contract]
    pub struct Oracle;
    #[contractimpl]
    impl Oracle {
        pub fn set(env: Env, asset: nectar_pool::OracleAsset, price: i128) {
            let ts = env.ledger().timestamp();
            env.storage().persistent().set(
                &asset,
                &nectar_pool::PriceData {
                    price,
                    timestamp: ts,
                },
            );
        }
        pub fn lastprice(
            env: Env,
            asset: nectar_pool::OracleAsset,
        ) -> Option<nectar_pool::PriceData> {
            env.storage().persistent().get(&asset)
        }
        pub fn decimals(_env: Env) -> u32 {
            7
        }
    }

    /// Aquarius pool with the mainnet call pattern: `user.require_auth()`, then
    /// `token_in.transfer(user, pool, in)`, then the output transfer. Rate num/den.
    #[contract]
    pub struct Aquarius;
    #[contractimpl]
    impl Aquarius {
        pub fn init(env: Env, tokens: Vec<Address>, num: i128, den: i128) {
            env.storage().instance().set(&symbol_short!("tok"), &tokens);
            env.storage()
                .instance()
                .set(&symbol_short!("rate"), &(num, den));
        }
        pub fn get_tokens(env: Env) -> Vec<Address> {
            env.storage().instance().get(&symbol_short!("tok")).unwrap()
        }
        pub fn estimate_swap(env: Env, _i: u32, _o: u32, in_amount: u128) -> u128 {
            let (n, d): (i128, i128) = env
                .storage()
                .instance()
                .get(&symbol_short!("rate"))
                .unwrap();
            (in_amount as i128 * n / d) as u128
        }
        pub fn swap(
            env: Env,
            user: Address,
            in_idx: u32,
            out_idx: u32,
            in_amount: u128,
            out_min: u128,
        ) -> u128 {
            user.require_auth();
            let t = Self::get_tokens(env.clone());
            let me = env.current_contract_address();
            token::TokenClient::new(&env, &t.get(in_idx).unwrap()).transfer(
                &user,
                &me,
                &(in_amount as i128),
            );
            let out = Self::estimate_swap(env.clone(), in_idx, out_idx, in_amount);
            assert!(out >= out_min, "out_min");
            token::TokenClient::new(&env, &t.get(out_idx).unwrap()).transfer(
                &me,
                &user,
                &(out as i128),
            );
            out
        }
    }

    /// Soroswap-like router (also its own pair): `to.require_auth()` then
    /// `token.transfer(to, pair, amount_in)` from inside the call, like soroswap/core @6eade00.
    #[contract]
    pub struct Router;
    #[contractimpl]
    impl Router {
        pub fn set_rate(env: Env, num: i128, den: i128) {
            env.storage()
                .instance()
                .set(&symbol_short!("rate"), &(num, den));
        }
        pub fn router_pair_for(env: Env, _a: Address, _b: Address) -> Address {
            env.current_contract_address()
        }
        pub fn swap_exact_tokens_for_tokens(
            env: Env,
            amount_in: i128,
            amount_out_min: i128,
            path: Vec<Address>,
            to: Address,
            _deadline: u64,
        ) -> Vec<i128> {
            to.require_auth();
            let (n, d): (i128, i128) = env
                .storage()
                .instance()
                .get(&symbol_short!("rate"))
                .unwrap();
            let out = amount_in * n / d;
            assert!(out >= amount_out_min, "InsufficientOutputAmount");
            let me = env.current_contract_address();
            token::TokenClient::new(&env, &path.get(0).unwrap()).transfer(&to, &me, &amount_in);
            token::TokenClient::new(&env, &path.get(1).unwrap()).transfer(&me, &to, &out);
            Vec::from_array(&env, [amount_in, out])
        }
    }
}

struct World<'a> {
    env: Env,
    usdc: Address,
    xlm: Address,
    usdc_admin: StellarAssetClient<'a>,
    xlm_admin: StellarAssetClient<'a>,
    oracle: mocks::OracleClient<'a>,
    blend: pool::Client<'a>,
}

fn world<'a>() -> World<'a> {
    let env = Env::default();
    env.mock_all_auths();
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
    let deployer = Address::generate(&env);
    let blnd = env
        .register_stellar_asset_contract_v2(deployer.clone())
        .address();
    let usdc = env
        .register_stellar_asset_contract_v2(deployer.clone())
        .address();
    let xlm = env
        .register_stellar_asset_contract_v2(deployer.clone())
        .address();
    let oracle_id = env.register(mocks::Oracle, ());
    let oracle = mocks::OracleClient::new(&env, &oracle_id);
    oracle.set(&OracleAsset::Stellar(usdc.clone()), &1_0000000);
    oracle.set(&OracleAsset::Stellar(xlm.clone()), &0_1200000);
    let b = blend::deploy(&env, &deployer, &blnd, &usdc);
    let p = blend::active_pool(
        &env,
        &b,
        &deployer,
        &oracle_id,
        &[usdc.clone(), xlm.clone()],
    );
    let w = World {
        usdc_admin: StellarAssetClient::new(&env, &usdc),
        xlm_admin: StellarAssetClient::new(&env, &xlm),
        oracle,
        blend: p,
        usdc,
        xlm,
        env,
    };
    // Other lenders: 20,000 USDC.
    let lender = Address::generate(&w.env);
    w.usdc_admin.mint(&lender, &(20_000 * U));
    w.submit(&lender, 0, &w.usdc.clone(), 20_000 * U);
    w
}

impl World<'_> {
    fn submit(&self, who: &Address, kind: u32, asset: &Address, amount: i128) {
        self.env.cost_estimate().budget().reset_unlimited();
        self.blend.submit(
            who,
            who,
            who,
            &vec![
                &self.env,
                pool::Request {
                    request_type: kind,
                    address: asset.clone(),
                    amount,
                },
            ],
        );
    }
    /// Advance ledgers (5 s each) and refresh oracle timestamps at the given XLM price.
    fn advance(&self, ledgers: u32, xlm_price: i128) {
        let l = self.env.ledger().get();
        self.env.ledger().set(LedgerInfo {
            timestamp: l.timestamp + 5 * ledgers as u64,
            sequence_number: l.sequence_number + ledgers,
            ..l
        });
        self.oracle
            .set(&OracleAsset::Stellar(self.usdc.clone()), &1_0000000);
        self.oracle
            .set(&OracleAsset::Stellar(self.xlm.clone()), &xlm_price);
    }
    /// A borrower posts 10,000 XLM ($1,200 at 0.12; 75% c-factor) and borrows 600 USDC.
    fn borrower(&self) -> Address {
        let b = Address::generate(&self.env);
        self.xlm_admin.mint(&b, &(10_000 * U));
        self.submit(&b, 2, &self.xlm.clone(), 10_000 * U);
        self.submit(&b, 4, &self.usdc.clone(), 600 * U);
        b
    }
}

#[test]
fn supply_adapter_earns_and_exits_on_real_blend() {
    let w = world();
    let nectar = Address::generate(&w.env);
    let ad_id = w.env.register(
        BlendSupplyAdapter,
        (AdConfig {
            pool: nectar.clone(),
            blend_pool: w.blend.address.clone(),
            usdc: w.usdc.clone(),
            admin: Address::generate(&w.env),
            cap: 10_000 * U,
            max_util_bps: 9_500,
        },),
    );
    let ad = BlendSupplyAdapterClient::new(&w.env, &ad_id);
    let usdc = TokenClient::new(&w.env, &w.usdc);
    w.usdc_admin.mint(&ad_id, &(5_000 * U));
    w.env.cost_estimate().budget().reset_unlimited();
    let managed = ad.supply(&(5_000 * U));
    assert!((5_000 * U - managed).abs() <= 1, "managed {managed}");
    assert_eq!(usdc.balance(&ad_id), 0);

    // Borrowing creates interest; 30 days later the position is worth more.
    let b = Address::generate(&w.env);
    w.xlm_admin.mint(&b, &(100_000 * U));
    w.submit(&b, 2, &w.xlm.clone(), 100_000 * U);
    w.submit(&b, 4, &w.usdc.clone(), 6_500 * U); // 6,500 / 0.75 = 8,667 < 9,000 capacity
    w.advance(30 * 17_280, 0_1200000);
    let grown = ad.total_managed_assets();
    assert!(grown > managed, "interest accrued: {grown} vs {managed}");
    let util = ad.utilization_bps();
    assert!(util > 2_500 && util < 4_000, "util {util}");

    // Full exit returns principal plus interest to the pool, nothing more.
    let liquid = ad.liquid_assets();
    assert!(liquid >= grown - 2, "plenty of free liquidity");
    let sent = ad.withdraw_liquid(&nectar, &(1_000_000 * U));
    assert_eq!(usdc.balance(&nectar), sent);
    assert!(
        sent >= grown - 2 && sent <= grown,
        "sent {sent} grown {grown}"
    );
    assert!(ad.total_managed_assets() <= 1);
}

#[test]
fn house_line_liquidation_end_to_end_on_real_blend() {
    house_line_e2e(false, false);
}

/// Same liquidation, selling through AquariusRouterShim into an Aquarius-style pool (contracts #51).
#[test]
fn house_line_liquidation_through_aquarius_shim() {
    house_line_e2e(true, false);
}

/// Mainnet Blend v2 Fixed reports status 3 (on ice). Status > 1 blocks borrows and auction
/// deletion only; fill, repay and collateral withdrawal still work. Admin on-ice (2) obeys the
/// same rule and is the status an admin can set in the harness.
#[test]
fn house_line_liquidation_with_blend_on_ice() {
    house_line_e2e(true, true);
}

fn house_line_e2e(aquarius: bool, on_ice: bool) {
    let w = world();
    let env = &w.env;
    let usdc = TokenClient::new(env, &w.usdc);
    let xlm = TokenClient::new(env, &w.xlm);

    // --- Nectar core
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
    let aqua_id = env.register(mocks::Aquarius, ());
    let aqua = mocks::AquariusClient::new(env, &aqua_id);
    // Aquarius orders tokens by address.
    let toks = if w.xlm < w.usdc {
        vec![env, w.xlm.clone(), w.usdc.clone()]
    } else {
        vec![env, w.usdc.clone(), w.xlm.clone()]
    };
    aqua.init(&toks, &1, &1);
    w.usdc_admin.mint(&aqua_id, &(100_000 * U));
    let shim_id = env.register(AquariusRouterShim, (admin.clone(),));
    AquariusRouterShimClient::new(env, &shim_id).set_venue(&w.xlm, &w.usdc, &aqua_id);
    let router_id = if aquarius {
        shim_id.clone()
    } else {
        soroswap_id.clone()
    };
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
            router: router_id.clone(),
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

    // --- Depositors and an operator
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
        notional_cap: 25_000 * U,
        per_exec_cap: 5_000 * U,
        haircut_bps: 1_000,
        discount_floor_bps: 200,
        premium_bps_per_year: 0,
        payer: None,
        expiry: env.ledger().timestamp() + 365 * 86_400,
    });

    // --- A Blend borrower goes underwater: XLM 0.12 → 0.09.
    let user = w.borrower();
    w.advance(10, 0_0900000);
    if on_ice {
        env.cost_estimate().budget().reset_unlimited();
        w.blend.set_status(&2);
        assert_eq!(w.blend.get_config().status, 2);
    }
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
    // Full lot and full bid at +200 ledgers.
    w.advance(200, 0_0900000);
    let bid_d = auction.bid.get(w.usdc.clone()).unwrap();
    let lot_b = auction.lot.get(w.xlm.clone()).unwrap();
    let repay = bid_d * 102 / 100; // d_rate ≈ 1; Blend refunds the excess
                                   // market 0.0895 vs oracle 0.09 (floor 0.0882)
    soroswap.set_rate(&895, &10_000);
    aqua.init(&toks, &895, &10_000);

    let cash0 = usdc.balance(&pool_id);
    let (s0, j0) = (nectar.total_assets(), nectar.junior_total_assets());
    let liab0 = w.blend.get_positions(&user).liabilities.get(0).unwrap();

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
    let profit = nectar.execute(&line, &op, &repay, &params);
    let cpu = env.cost_estimate().budget().cpu_instruction_cost();
    std::println!(
        "liquidation pct {pct}, bid {bid_d} d, lot {lot_b} b, profit {profit}, cpu {cpu}"
    );

    // Proceeds ≈ lot × 0.0895 − bid; the pool got every unit back plus profit.
    assert!(profit > 0, "profit {profit}");
    let keeper = usdc.balance(&op);
    assert!(keeper > 0, "keeper paid");
    assert_eq!(usdc.balance(&pool_id), cash0 + profit - keeper);
    assert_eq!(usdc.balance(&ex_id), 0, "executor holds no USDC");
    assert_eq!(xlm.balance(&ex_id), 0, "executor holds no XLM");
    assert_eq!(xlm.balance(&shim_id), 0, "shim holds no XLM");
    assert_eq!(usdc.balance(&shim_id), 0, "shim holds no USDC");
    if aquarius {
        assert!(xlm.balance(&aqua_id) > 0, "collateral was sold on Aquarius");
    }
    // Waterfall: senior + junior + fee + keeper = profit.
    let ds = nectar.total_assets() - s0;
    let dj = nectar.junior_total_assets() - j0;
    assert_eq!(ds + dj + nectar.fees_accrued() + keeper, profit);
    assert!(dj > 0 && ds > 0);
    // Blend: the borrower's debt shrank; the executor kept no Blend position.
    let liab1 = w.blend.get_positions(&user).liabilities.get(0).unwrap_or(0);
    assert!(liab1 < liab0, "debt {liab0} -> {liab1}");
    let exp = w.blend.get_positions(&ex_id);
    assert!(exp.liabilities.is_empty() && exp.collateral.values().iter().all(|v| v == 0));
    // Telemetry and solvency.
    assert_eq!(reg.operator(&op).executions, 1);
    assert!(usdc.balance(&pool_id) >= nectar.obligations());
    let _: Vec<Address> = reg.operators();
}

#[path = "budget.rs"]
mod budget;
#[path = "venues.rs"]
mod venues;

#[path = "audit_regressions.rs"]
mod audit_regressions;
