//! Pre-beta hardening tests (docs/PREBETA-REVIEW.md).
//!
//! - `pb*` tests marked `#[ignore]` demonstrate a review finding: each asserts the behaviour the
//!   spec or invariant promises and currently fails. The ignore reason names the finding id.
//! - Everything else must pass: error-code edge cases, stress tests, a full-system stateful fuzz
//!   that includes commitment lines, execution, premiums, breaker trips and adapter losses, and
//!   proptests for the offset share math.
//!
//! Lives under `test.rs` so it can reuse that module's fixtures (`setup`, `lines_setup`, mocks).

use super::*;
use soroban_sdk::testutils::storage::Persistent as _;

const V: i128 = crate::math::VIRTUAL_OFFSET;

// ================================================================== findings (ignored, failing)

/// PB-01. An adapter loss is recognised only when the admin calls `write_down_adapter`, and the
/// admin is the Timelock (48h). Until then the share price ignores the loss, so junior holders
/// can exit first-loss capital at the pre-loss price (down to the coverage floor) and the
/// eventual write-down lands on senior. INV-L1 ("losses hit junior first") only holds for
/// the tranche balances at write-down time, not at loss time.
#[test]
#[ignore = "PB-01 (medium): adapter loss recognition lag lets junior exit ahead of the write-down"]
fn pb01_junior_exits_ahead_of_adapter_write_down_and_senior_takes_the_loss() {
    let t = setup();
    let mut c = t.pool.config();
    c.adapter_buffer_bps = 2_000; // launch value (SPEC §8)
    t.pool.set_config(&c);
    let j = t.seed_junior(5_000);
    for _ in 0..2 {
        let s = t.user(10_000);
        t.pool.deposit(&s, &(10_000 * USDC));
    }
    let a = t.with_adapter(0, 0);
    // Keeps 20% of 25,000 in cash.
    t.pool.supply_to_adapter(&(20_000 * USDC));
    // Blend bad debt: the adapter loses 6,000. Junior (5,000) should absorb 5,000 of it.
    t.usdc.burn(&a, &(6_000 * USDC));
    // Before the Timelock write-down executes, junior withdraws to the 10%-of-senior floor.
    t.wait(3_600);
    let out = t.pool.junior_max_withdraw(&j);
    assert_eq!(out, 3_000 * USDC);
    t.pool.junior_withdraw(&j, &out);
    let s0 = t.pool.total_assets();
    t.pool.write_down_adapter(&(6_000 * USDC));
    let senior_loss = s0 - t.pool.total_assets();
    // At the time of the loss junior held 5,000, so senior should lose at most 1,000.
    assert!(
        senior_loss <= 1_000 * USDC,
        "senior lost {senior_loss} because junior exited before the write-down"
    );
}

/// PB-03. Premium grace is measured from the first `accrue` after the prepaid balance ran out,
/// not from when it actually ran out, and unpaid accrual is forgiven. A line whose prepaid
/// premium ran dry long ago therefore executes again (the execute call itself accrues and
/// starts a fresh grace window), and re-funding a dust amount resets it indefinitely.
#[test]
#[ignore = "PB-03 (low): premium grace restarts at accrual time; unpaid premium is forgiven"]
fn pb03_line_whose_premium_ran_out_long_ago_still_executes() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    // 10,000 notional at 10%/yr = ~31.7 units of premium per second.
    let id = l
        .t()
        .pool
        .create_line(&l.params(&ex, 10_000 * USDC, 1_000 * USDC, 1_000));
    l.t().pool.fund_premium(&l.payer, &id, &1); // exhausted after the first second
    l.t().wait(30 * 86_400); // 30 days with nobody calling accrue_premium
    l.b.prices(100_000, 100_000);
    // Premium ran out ~30 days ago and grace is 1 day: the line should be refused.
    assert_eq!(l.exec(id, USDC), Err(Error::PremiumExhausted));
}

/// Companion to PB-03 (passes): documents how cheaply a payer keeps a premium line alive.
#[test]
fn pb03_companion_dust_funding_keeps_a_premium_line_executing() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    let id = l
        .t()
        .pool
        .create_line(&l.params(&ex, 10_000 * USDC, 1_000 * USDC, 1_000));
    let mut paid = 0i128;
    for _ in 0..12 {
        l.t().pool.fund_premium(&l.payer, &id, &1);
        paid += 1;
        l.t().wait(30 * 86_400);
        l.b.prices(100_000, 100_000);
        assert_eq!(l.exec(id, USDC), Ok(0));
    }
    // ~360 days of a 1,000 USDC/yr line for 12 base units.
    assert_eq!(paid, 12);
    assert_eq!(l.t().pool.line(&id).prepaid_premium, 0);
}

/// PB-04. Withdrawals are paid from any cash the pool holds, including cash reserved for
/// prepaid premiums and fees, while `close_line` and `claim_fees` never pull from the adapter.
/// After supplying to the adapter and a large withdrawal, closing a funded line reverts (the
/// refund transfer fails) even though the pool is solvent (cash + adapter principal ≥
/// obligations). The guardian can recall, so this is availability only.
#[test]
#[ignore = "PB-04 (low): close_line/claim_fees revert when withdrawals consumed reserved cash"]
fn pb04_close_line_reverts_while_solvent_after_withdrawals_use_reserved_cash() {
    let l = lines_setup(); // senior 20k, junior 5k
    let t = l.t();
    let mut c = t.pool.config();
    c.adapter_buffer_bps = 2_000;
    t.pool.set_config(&c);
    let s = t.user(10_000);
    t.pool.deposit(&s, &(10_000 * USDC));
    let ex = l.executor(2, 0);
    let id = t
        .pool
        .create_line(&l.params(&ex, 10_000 * USDC, 1_000 * USDC, 1_000));
    t.pool.fund_premium(&l.payer, &id, &(100 * USDC));
    let a = t.with_adapter(0, 0);
    let cash = t.usdc.balance(&t.pool.address);
    let keep = 7_000 * USDC + 100 * USDC; // 20% of 35,000 + prepaid
    t.pool.supply_to_adapter(&(cash - keep));
    t.wait(3_600);
    t.pool.withdraw(&s, &(7_050 * USDC)); // paid from cash, eats into the prepaid reserve
    let principal = t.pool.adapter_position().0;
    assert!(
        t.usdc.balance(&t.pool.address) + principal >= t.pool.obligations(),
        "pool is solvent"
    );
    assert_eq!(t.usdc.balance(&a), principal);
    let admin = t.pool.config().admin;
    assert!(
        t.pool.try_close_line(&admin, &id).is_ok(),
        "closing a funded line should refund the payer while the pool is solvent"
    );
}

/// PB-05. SPEC §2.4 says `senior_cap` 0 means "no cap"; the code treats 0 as a hard cap of
/// zero, so every senior deposit fails. Fail-safe direction, but a spec/code mismatch.
#[test]
#[ignore = "PB-05 (info): SPEC says senior_cap 0 = none; code refuses every deposit"]
fn pb05_senior_cap_zero_means_no_cap_per_spec() {
    let t = setup();
    t.seed_junior(1_000);
    let mut c = t.pool.config();
    c.senior_cap = 0;
    t.pool.set_config(&c);
    let s = t.user(100);
    assert_eq!(t.pool.try_deposit(&s, &(100 * USDC)), Ok(Ok(100 * USDC)));
}

/// PB-06. INV-E4 lists "committed notional ≤ capacity_bps × (A_s + A_j)" as an invariant, but
/// it is only checked when a line is created or increased. Senior withdrawals (and losses)
/// can leave committed notional above capacity indefinitely.
#[test]
#[ignore = "PB-06 (info): INV-E4 capacity is checked on line creation only, not maintained"]
fn pb06_capacity_invariant_survives_senior_exits() {
    let l = lines_setup(); // 25,000 of capacity at 1×
    let t = l.t();
    let s = t.user(10_000);
    t.pool.deposit(&s, &(5_000 * USDC)); // capacity 30,000
    let ex = l.executor(2, 0);
    t.pool
        .create_line(&l.params(&ex, 30_000 * USDC, 5_000 * USDC, 0));
    t.wait(3_600);
    t.pool.redeem(&s, &t.pool.balance(&s));
    let cap = (t.pool.total_assets() + t.pool.junior_total_assets())
        * t.pool.config().capacity_bps as i128
        / 10_000;
    assert!(
        t.pool.committed_total() <= cap,
        "committed {} > capacity {cap}",
        t.pool.committed_total()
    );
}

/// PB-07. `junior_max_withdraw` always applies the senior-ratio floor, but `junior_withdraw`
/// skips it once no senior shares exist (fix #11). With orphaned senior dust the view
/// under-reports what the junior can actually take out.
#[test]
#[ignore = "PB-07 (info): junior_max_withdraw disagrees with the exit rule when senior shares are 0"]
fn pb07_junior_max_withdraw_matches_exit_rule_with_orphan_senior_dust() {
    let t = setup();
    let j = t.seed_junior(5_000);
    t.env.as_contract(&t.pool.address, || {
        let mut st = crate::storage::tranche(&t.env, Tranche::Senior);
        st.assets += 100_000 * USDC; // large orphan (no shares) to make the gap visible
        crate::storage::set_tranche(&t.env, Tranche::Senior, &st);
    });
    t.usdc_admin.mint(&t.pool.address, &(100_000 * USDC));
    t.wait(3_600);
    let view = t.pool.junior_max_withdraw(&j);
    let all = t.pool.junior_convert_to_assets(&t.pool.junior_balance(&j));
    assert!(
        t.pool.try_junior_withdraw(&j, &all).is_ok(),
        "the exit rule allows all"
    );
    assert_eq!(view, all, "view reports {view}, exit allowed {all}");
}

/// PB-08. Several state changes emit no event, so an indexer can't follow them from events
/// alone: `fund_premium` (moves `PrepaidTotal`), `set_registry`, `set_oracles`,
/// `set_collateral_cap`, `upgrade`. (Executor `set_route`/`remove_route`/`set_blend_pools`,
/// adapter `set_limits`, registry `set_pool`/`set_params` likewise; see the review.)
#[test]
#[ignore = "PB-08 (info): fund_premium and several admin setters emit no event"]
fn pb08_fund_premium_emits_an_event() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    let id = l
        .t()
        .pool
        .create_line(&l.params(&ex, 10_000 * USDC, 1_000 * USDC, 1_000));
    l.t().pool.fund_premium(&l.payer, &id, &(10 * USDC));
    let n = l
        .t()
        .env
        .events()
        .all()
        .filter_by_contract(&l.t().pool.address)
        .events()
        .len();
    assert!(n >= 1, "fund_premium published {n} pool events");
}

/// PB-10. Premium accrual floors per call and always advances `last_accrual`, so calling
/// `accrue_premium` every ledger on a small line earns nothing. Rounding favours the payer.
#[test]
#[ignore = "PB-10 (info): per-call floor lets frequent accrue calls zero out small premiums"]
fn pb10_frequent_accrual_does_not_erase_premium() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    // 1,000 notional at 1 bps/yr: 0.0317 units per second.
    let id = l
        .t()
        .pool
        .create_line(&l.params(&ex, 1_000 * USDC, 100 * USDC, 1));
    l.t().pool.fund_premium(&l.payer, &id, &(10 * USDC));
    let mut earned = 0;
    for _ in 0..2_000 {
        l.t().wait(5);
        earned += l.t().pool.accrue_premium(&id);
    }
    // 10,000 s at 0.0317/s ≈ 317 units owed.
    assert!(earned >= 300, "earned {earned} over 10,000 s");
}

/// PB-11. Persistent entries that hot paths read without extending their TTL: the collateral
/// breaker config (read by `execute`, `trip_*`, `clear_breaker`, `oracle_price`), the
/// collateral cap and the breaker flag. Only their setters extend them. After ~180 days
/// without an admin `set_collateral` they archive and need a restore (auto-restore on
/// Protocol 23+, so the failure mode is extra fees/a failed un-simulated tx, not loss).
#[test]
#[ignore = "PB-11 (low): Collateral config TTL is never extended on read"]
fn pb11_collateral_config_ttl_is_extended_by_use() {
    let b = breaker_setup(14);
    let t = &b.t;
    let key = crate::storage::Key::Collateral(b.xlm.clone());
    let ttl = || {
        t.env.as_contract(&t.pool.address, || {
            t.env.storage().persistent().get_ttl(&key)
        })
    };
    let start = ttl();
    // Two ~29-day hops, using the collateral each time (instance stays alive).
    for _ in 0..2 {
        let seq = t.env.ledger().sequence();
        t.env.ledger().set_sequence_number(seq + 500_000);
        t.pool.set_paused(&false); // any entrypoint: bumps the instance
        let _ = t.pool.collateral_config(&b.xlm);
    }
    assert!(
        ttl() >= crate::storage::POSITION_THRESHOLD,
        "collateral config TTL fell from {start} to {} despite being read",
        ttl()
    );
}

/// PB-12. Epochs reset a tranche only when its assets reach exactly 0. A loss that leaves a
/// few units (≤ the 10^6 virtual offset) keeps the old shares alive, and the next deposit
/// mints roughly `x · S_old / 10^6` shares. Two such near-wipeouts inflate the share count
/// enough that `sh · (A + V)` overflows i128: within the configured caps, the third depositor's
/// deposit is accepted but every redeem/withdraw then fails with `MathOverflow` (funds stuck
/// until an upgrade). Needs two losses that each land within ~0.1 USDC of the whole junior
/// tranche, so likelihood is low; impact is a permanent lock. Found by the
/// `near_wipeout_dilution_is_bounded_by_the_offset` proptest.
#[test]
#[ignore = "PB-12 (low): near-wipeout share inflation makes later deposits unredeemable (MathOverflow)"]
fn pb12_deposit_after_two_near_wipeouts_can_still_be_redeemed() {
    let t = setup(); // junior_cap 1,000,000 USDC
    t.seed_junior(50_000);
    t.loss(50_000 * USDC - 1); // leaves 1 unit, no epoch reset
    let j2 = t.user(1_000_000);
    t.pool.junior_deposit(&j2, &(999_000 * USDC));
    t.loss(t.pool.junior_total_assets() - 1);
    let j3 = t.user(1_000_000);
    let sh = t.pool.junior_deposit(&j3, &(999_000 * USDC)); // accepted
    assert!(sh > 10i128.pow(25), "shares {sh}");
    t.wait(3_600);
    assert_eq!(
        t.pool.try_junior_redeem(&j3, &sh).map(|r| r.is_ok()),
        Ok(true),
        "the depositor can't get their 999,000 USDC back"
    );
}

/// Companion to PB-12 (passes): one near-wipeout stays redeemable within caps, and the loss to
/// the new depositor is bounded by the virtual offset.
#[test]
fn pb12_companion_single_near_wipeout_is_redeemable() {
    let t = setup();
    t.seed_junior(50_000);
    t.loss(50_000 * USDC - 1);
    let j2 = t.user(1_000_000);
    let sh = t.pool.junior_deposit(&j2, &(999_000 * USDC));
    t.wait(3_600);
    let back = t.pool.junior_redeem(&j2, &sh);
    assert!(999_000 * USDC - back <= V + 2);
}

// ================================================================== error-code edge cases

#[test]
fn zero_shares_on_dust_deposit_and_dust_redeem() {
    let t = setup();
    let j = t.seed_junior(1);
    // Junior-only pool: Base income goes to junior, price rises above 1.
    t.income(IncomeKind::Base, USDC);
    let u = t.user(1);
    assert_eq!(
        t.pool.try_junior_deposit(&u, &1),
        Err(Ok(Error::ZeroShares))
    );
    assert_eq!(
        t.pool.try_junior_mint(&u, &0),
        Err(Ok(Error::InvalidAmount))
    );
    // Below a price of 1 a 1-share redeem pays 0 and is refused.
    let t2 = setup();
    let j2 = t2.seed_junior(1);
    t2.loss(USDC / 2);
    t2.wait(3_600);
    assert_eq!(
        t2.pool.try_junior_redeem(&j2, &1),
        Err(Ok(Error::ZeroShares))
    );
    let _ = j;
}

#[test]
fn math_overflow_is_an_error_at_i128_scale() {
    let t = setup();
    let mut c = t.pool.config();
    c.junior_cap = i128::MAX;
    t.pool.set_config(&c);
    let whale = Address::generate(&t.env);
    let huge: i128 = 10i128.pow(33); // × (S + 10^6) overflows i128
    t.usdc_admin.mint(&whale, &huge);
    assert_eq!(
        t.pool.try_junior_deposit(&whale, &huge),
        Err(Ok(Error::MathOverflow))
    );
    assert_eq!(t.usdc.balance(&whale), huge, "nothing moved");
    assert_eq!(
        t.pool.try_convert_to_shares(&i128::MAX),
        Err(Ok(Error::MathOverflow))
    );
    assert_eq!(
        t.pool.try_preview_mint(&i128::MAX),
        Err(Ok(Error::MathOverflow))
    );
    assert_eq!(
        t.pool.try_convert_to_assets(&-1),
        Err(Ok(Error::InvalidAmount))
    );
    // A deposit larger than all USDC in existence (~10^18 units) still works and round-trips.
    let big: i128 = 10i128.pow(18);
    let shares = t.pool.junior_deposit(&whale, &big);
    assert_eq!(shares, big);
    t.wait(3_600);
    assert!(t.pool.junior_redeem(&whale, &shares) <= big);
}

#[test]
fn reentrancy_lock_refuses_execution() {
    let l = lines_setup();
    let ex = l.executor(2, 0);
    let id = l.house_line(&ex);
    l.t().env.as_contract(&l.t().pool.address, || {
        l.t()
            .env
            .storage()
            .instance()
            .set(&crate::storage::Key::Lock, &true);
    });
    assert_eq!(l.exec(id, USDC), Err(Error::Reentrant));
}

#[test]
fn execute_without_registry_is_not_configured() {
    let b = breaker_setup(14);
    let t = &b.t;
    t.pool.set_collateral_cap(&b.xlm, &(30_000 * USDC));
    t.seed_junior(5_000);
    let ex = t.env.register(
        mock_exec::MockExecutor,
        (t.usdc.address.clone(), 2u32, 0i128),
    );
    let id = t.pool.create_line(&LineParams {
        market: Address::generate(&t.env),
        collateral: b.xlm.clone(),
        executor: ex,
        mode: Mode::Atomic,
        notional_cap: 1_000 * USDC,
        per_exec_cap: 100 * USDC,
        haircut_bps: 0,
        discount_floor_bps: 0,
        premium_bps_per_year: 0,
        payer: None,
        expiry: t.env.ledger().timestamp() + 1_000,
    });
    let op = Address::generate(&t.env);
    assert_eq!(
        t.pool.try_execute(&id, &op, &USDC, &Bytes::new(&t.env)),
        Err(Ok(Error::NotConfigured))
    );
}

#[test]
fn adapter_entrypoints_reject_bad_input() {
    let t = setup();
    assert_eq!(t.pool.try_harvest(), Err(Ok(Error::NotConfigured)));
    assert_eq!(
        t.pool.try_supply_to_adapter(&USDC),
        Err(Ok(Error::NotConfigured))
    );
    assert_eq!(
        t.pool.try_recall_from_adapter(&t.guardian, &USDC),
        Err(Ok(Error::NotConfigured))
    );
    t.funded_with_adapter(0);
    assert_eq!(
        t.pool.try_supply_to_adapter(&0),
        Err(Ok(Error::InvalidAmount))
    );
    assert_eq!(
        t.pool.try_write_down_adapter(&0),
        Err(Ok(Error::InvalidAmount))
    );
    assert_eq!(
        t.pool.try_write_down_adapter(&1),
        Err(Ok(Error::InvalidAmount)),
        "no principal"
    );
}

#[test]
fn line_entrypoints_reject_bad_input() {
    let l = lines_setup();
    let t = l.t();
    let ex = l.executor(2, 0);
    assert_eq!(t.pool.try_accrue_premium(&7), Err(Ok(Error::LineNotFound)));
    assert_eq!(
        t.pool.try_fund_premium(&l.payer, &7, &1),
        Err(Ok(Error::LineNotFound))
    );
    let house = l.house_line(&ex);
    // A premium-free line can't be funded; amounts must be positive.
    assert_eq!(
        t.pool.try_fund_premium(&l.payer, &house, &USDC),
        Err(Ok(Error::InvalidConfig))
    );
    assert_eq!(
        t.pool.try_fund_premium(&l.payer, &house, &0),
        Err(Ok(Error::InvalidAmount))
    );
    // update_line: per-exec above notional, past expiry, unknown id.
    let now = t.env.ledger().timestamp();
    assert_eq!(
        t.pool
            .try_update_line(&house, &(100 * USDC), &(200 * USDC), &(now + 10), &true),
        Err(Ok(Error::InvalidConfig))
    );
    assert_eq!(
        t.pool
            .try_update_line(&house, &(100 * USDC), &(50 * USDC), &now, &true),
        Err(Ok(Error::InvalidConfig))
    );
    assert_eq!(
        t.pool
            .try_update_line(&99, &(100 * USDC), &(50 * USDC), &(now + 10), &true),
        Err(Ok(Error::LineNotFound))
    );
    // Increasing notional re-checks capacity.
    assert_eq!(
        t.pool.try_update_line(
            &house,
            &(25_000 * USDC + 1),
            &(5_000 * USDC),
            &(now + 10),
            &true
        ),
        Err(Ok(Error::CapacityExceeded))
    );
    // Deactivate, then reactivate: capacity released and re-taken exactly once.
    t.pool.update_line(
        &house,
        &(25_000 * USDC),
        &(5_000 * USDC),
        &(now + 10),
        &false,
    );
    assert_eq!(t.pool.committed_total(), 0);
    t.pool.update_line(
        &house,
        &(25_000 * USDC),
        &(5_000 * USDC),
        &(now + 10),
        &true,
    );
    assert_eq!(t.pool.committed_total(), 25_000 * USDC);
    let admin = t.pool.config().admin;
    t.pool.close_line(&admin, &house);
    t.pool.close_line(&admin, &house); // idempotent: no double release
    assert_eq!(t.pool.committed_total(), 0);
    assert_eq!(t.pool.collateral_exposure(&l.b.xlm).0, 0);
}

#[test]
fn claim_fees_needs_admin_and_cash() {
    let t = setup();
    let admin = t.pool.config().admin;
    let to = Address::generate(&t.env);
    assert_eq!(t.pool.try_claim_fees(&to), Err(Ok(Error::NothingToClaim)));
    t.seed_junior(1_000);
    t.income(IncomeKind::Premium, 100 * USDC);
    let fees = t.pool.fees_accrued();
    assert_eq!(t.pool.claim_fees(&to), fees);
    assert_eq!(t.env.auths()[0].0, admin);
    assert_eq!(t.usdc.balance(&to), fees);
    t.income(IncomeKind::Premium, 100 * USDC);
    t.env.set_auths(&[]);
    assert!(t.pool.try_claim_fees(&to).is_err(), "admin only");
}

#[test]
fn config_validation_edges() {
    let t = setup();
    let base = t.pool.config();
    let cases: [fn(&mut Config); 9] = [
        |c| c.senior_cap = -1,
        |c| c.senior_daily_limit = -1,
        |c| c.cooldown_secs = 7 * 86_400 + 1,
        |c| c.fee_base_bps = 1_001,
        |c| c.capacity_bps = 10_001,
        |c| c.premium_grace_secs = 30 * 86_400 + 1,
        |c| c.adapter_buffer_bps = 10_001,
        |c| c.junior_weight = 0,
        |_| {}, // usdc swap, set below
    ];
    for (i, f) in cases.iter().enumerate() {
        let mut c = base.clone();
        if i == 8 {
            // usdc swap: build the foreign address in this env
            c.usdc = Address::generate(&t.env);
        } else {
            f(&mut c);
        }
        assert_eq!(
            t.pool.try_set_config(&c),
            Err(Ok(Error::InvalidConfig)),
            "case {i}"
        );
    }
    // Ceilings themselves are accepted.
    let mut c = base.clone();
    c.cooldown_secs = 7 * 86_400;
    c.fee_base_bps = 1_000;
    c.fee_premium_bps = 2_500;
    c.fee_discount_bps = 2_000;
    c.keeper_bps = 2_500;
    c.junior_weight = 5;
    c.premium_grace_secs = 30 * 86_400;
    t.pool.set_config(&c);
}

#[test]
fn collateral_cap_must_be_non_negative() {
    let t = setup();
    let c = Address::generate(&t.env);
    assert_eq!(
        t.pool.try_set_collateral_cap(&c, &-1),
        Err(Ok(Error::InvalidConfig))
    );
    t.pool.set_collateral_cap(&c, &0);
    assert_eq!(t.pool.collateral_exposure(&c), (0, 0));
}

#[test]
fn breaker_trip_and_clear_need_configuration() {
    let t = setup();
    let c = Address::generate(&t.env);
    assert_eq!(t.pool.try_trip_stale(&c), Err(Ok(Error::NotConfigured)));
    assert_eq!(t.pool.try_trip_deviation(&c), Err(Ok(Error::NotConfigured)));
    assert_eq!(
        t.pool.try_clear_breaker(&t.guardian, &c),
        Err(Ok(Error::NotConfigured))
    );
    assert_eq!(t.pool.try_oracle_price(&c), Err(Ok(Error::NotConfigured)));
}

#[test]
fn deviation_check_rejects_absurd_prices_instead_of_tripping() {
    // A feed reporting an absurd price overflows the deviation math: trips and settlement both
    // fail closed (executions stay blocked), nothing panics.
    let b = breaker_setup(14);
    b.ext.set(&b.ext_asset, &(i128::MAX / 10), &b.now());
    assert_eq!(
        b.t.pool.try_trip_deviation(&b.xlm),
        Err(Ok(Error::MathOverflow))
    );
    assert!(b.t.pool.try_oracle_price(&b.xlm).is_err());
}

#[test]
fn guardian_cannot_trip_without_condition_and_trip_is_idempotent() {
    let b = breaker_setup(14);
    let t = &b.t;
    t.wait(601);
    t.env.set_auths(&[]); // trips are permissionless
    t.pool.trip_stale(&b.xlm);
    t.pool.trip_stale(&b.xlm); // still stale: tripping again is harmless
    assert!(t.pool.collateral_paused(&b.xlm));
    assert_eq!(
        t.pool.try_oracle_price(&b.xlm),
        Err(Ok(Error::CollateralPaused))
    );
    t.env.mock_all_auths();
    // Still stale: guardian can't clear.
    assert_eq!(
        t.pool.try_clear_breaker(&t.guardian, &b.xlm),
        Err(Ok(Error::ConditionNotMet))
    );
}

// ================================================================== cross-contract auth / reentrancy

mod sneaky_exec {
    use soroban_sdk::{contract, contractimpl, symbol_short, token, Address, Bytes, Env};

    /// Executor that, while holding the drawn funds, tries every pool-privileged call it can
    /// reach: the adapter's `withdraw_liquid` (needs pool auth) and the registry telemetry.
    #[contract]
    pub struct SneakyExecutor;

    #[contractimpl]
    impl SneakyExecutor {
        pub fn __constructor(env: Env, usdc: Address, adapter: Address, mode: u32) {
            env.storage().instance().set(&symbol_short!("usdc"), &usdc);
            env.storage().instance().set(&symbol_short!("ad"), &adapter);
            env.storage().instance().set(&symbol_short!("mode"), &mode);
        }
        pub fn run(env: Env, pool: Address, _line_id: u64, amount: i128, _params: Bytes) {
            let usdc: Address = env
                .storage()
                .instance()
                .get(&symbol_short!("usdc"))
                .unwrap();
            let ad: Address = env.storage().instance().get(&symbol_short!("ad")).unwrap();
            let mode: u32 = env
                .storage()
                .instance()
                .get(&symbol_short!("mode"))
                .unwrap();
            if mode == 1 {
                // Pull adapter funds "for the pool": would count as execution profit.
                crate::YieldAdapterClient::new(&env, &ad).withdraw_liquid(&pool, &amount);
            }
            token::TokenClient::new(&env, &usdc).transfer(
                &env.current_contract_address(),
                &pool,
                &amount,
            );
        }
    }

    /// Adapter that, like the real BlendSupplyAdapter, requires the pool's auth to pay out.
    #[contract]
    pub struct AuthAdapter;

    #[contractimpl]
    impl AuthAdapter {
        pub fn __constructor(env: Env, usdc: Address, pool: Address) {
            env.storage().instance().set(&symbol_short!("usdc"), &usdc);
            env.storage().instance().set(&symbol_short!("pool"), &pool);
        }
        pub fn supply(env: Env, _amount: i128) -> i128 {
            let pool: Address = env
                .storage()
                .instance()
                .get(&symbol_short!("pool"))
                .unwrap();
            pool.require_auth();
            0
        }
        pub fn withdraw_liquid(env: Env, to: Address, amount: i128) -> i128 {
            let pool: Address = env
                .storage()
                .instance()
                .get(&symbol_short!("pool"))
                .unwrap();
            pool.require_auth();
            let usdc: Address = env
                .storage()
                .instance()
                .get(&symbol_short!("usdc"))
                .unwrap();
            let t = token::TokenClient::new(&env, &usdc);
            let send = amount.min(t.balance(&env.current_contract_address()));
            t.transfer(&env.current_contract_address(), &to, &send);
            send
        }
        pub fn total_managed_assets(env: Env) -> i128 {
            let usdc: Address = env
                .storage()
                .instance()
                .get(&symbol_short!("usdc"))
                .unwrap();
            token::TokenClient::new(&env, &usdc).balance(&env.current_contract_address())
        }
        pub fn liquid_assets(env: Env) -> i128 {
            Self::total_managed_assets(env)
        }
    }
}

#[test]
fn executor_cannot_use_pool_auth_to_drain_the_adapter_into_profit() {
    use soroban_sdk::testutils::{MockAuth, MockAuthInvoke};
    use soroban_sdk::IntoVal;
    let l = lines_setup();
    let t = l.t();
    let ad = t.env.register(
        sneaky_exec::AuthAdapter,
        (t.usdc.address.clone(), t.pool.address.clone()),
    );
    t.pool.set_adapter(&Some(ad.clone()));
    t.pool.supply_to_adapter(&(5_000 * USDC));
    let honest = t.env.register(
        sneaky_exec::SneakyExecutor,
        (t.usdc.address.clone(), ad.clone(), 0u32),
    );
    let sneaky = t.env.register(
        sneaky_exec::SneakyExecutor,
        (t.usdc.address.clone(), ad.clone(), 1u32),
    );
    let h = t
        .pool
        .create_line(&l.params(&honest, 5_000 * USDC, 1_000 * USDC, 0));
    let s = t
        .pool
        .create_line(&l.params(&sneaky, 5_000 * USDC, 1_000 * USDC, 0));
    let run = |id: u64| {
        let params = Bytes::new(&t.env);
        let amount = 1_000 * USDC;
        t.env.mock_auths(&[MockAuth {
            address: &l.op,
            invoke: &MockAuthInvoke {
                contract: &t.pool.address,
                fn_name: "execute",
                args: (id, l.op.clone(), amount, params.clone()).into_val(&t.env),
                sub_invokes: &[],
            },
        }]);
        t.pool.try_execute(&id, &l.op, &amount, &params)
    };
    // Only the operator signs. The honest executor works with real (non-mocked) contract auth.
    assert_eq!(run(h), Ok(Ok(0)));
    let adapter_before = t.usdc.balance(&ad);
    let cash = t.usdc.balance(&t.pool.address);
    assert!(run(s).is_err(), "adapter must refuse a non-pool invoker");
    assert_eq!(t.usdc.balance(&ad), adapter_before);
    assert_eq!(t.usdc.balance(&t.pool.address), cash);
    assert_eq!(t.pool.adapter_position().0, 5_000 * USDC);
}

// ================================================================== stress

#[test]
fn stress_200_depositors_income_and_full_exit() {
    let t = setup();
    t.env.cost_estimate().budget().reset_unlimited();
    let j = t.seed_junior(5_000);
    let users: std::vec::Vec<Address> = (0..200).map(|_| t.user(250)).collect();
    let mut first = None;
    let mut last = None;
    for (i, u) in users.iter().enumerate() {
        // Uneven amounts so rounding differs per holder.
        let amt = 200 * USDC + (i as i128) * 12_345;
        t.pool.deposit(u, &amt);
        let res = t.env.cost_estimate().resources();
        if i == 0 {
            first = Some(res.clone());
        }
        last = Some(res);
    }
    let (first, last) = (first.unwrap(), last.unwrap());
    // The footprint of a deposit does not grow with the number of depositors (O(1) storage).
    assert_eq!(first.memory_read_entries, last.memory_read_entries);
    assert_eq!(first.write_entries, last.write_entries);
    assert_eq!(first.write_bytes, last.write_bytes);
    // Modelled instructions do grow in the test host, linearly with the number of ledger
    // entries in the whole test environment (not with anything the pool reads). Control:
    // 200 unrelated SAC balances make a fresh pool's deposit grow the same way.
    let c = setup();
    c.env.cost_estimate().budget().reset_unlimited();
    c.seed_junior(5_000);
    let a = c.user(250);
    c.pool.deposit(&a, &(200 * USDC));
    let base = c.env.cost_estimate().resources().instructions;
    for _ in 0..200 {
        c.user(1);
    }
    let b = c.user(250);
    c.pool.deposit(&b, &(200 * USDC));
    let noisy = c.env.cost_estimate().resources().instructions;
    assert!(noisy > base, "control shows the test-host effect");
    std::println!(
        "deposit: #1 {} insns, #200 {} insns (footprint {} reads / {} writes / {} bytes); control: {} -> {} insns after 200 unrelated entries",
        first.instructions, last.instructions, last.memory_read_entries, last.write_entries,
        last.write_bytes, base, noisy
    );
    let ds = t.income(IncomeKind::Discount, 1_234 * USDC + 5_678);
    assert!(ds.senior > 0 && ds.junior > 0);
    t.loss(37 * USDC); // junior absorbs it
    t.assert_solvent();
    let supply: i128 = users.iter().map(|u| t.pool.balance(u)).sum();
    assert_eq!(supply, t.pool.total_supply());
    t.wait(3_600);
    let assets = t.pool.total_assets();
    let mut paid = 0;
    for u in &users {
        paid += t.pool.redeem(u, &t.pool.balance(u));
    }
    assert!(paid <= assets);
    let dust = t.pool.total_assets();
    assert_eq!(dust, assets - paid);
    // Leftover is bounded by the virtual offset (price ≈ 1.0x here).
    assert!(dust < V, "senior dust {dust}");
    assert_eq!(t.pool.total_supply(), 0);
    t.pool.junior_redeem(&j, &t.pool.junior_balance(&j));
    assert_eq!(t.pool.junior_total_supply(), 0);
    t.assert_solvent();
}

#[test]
fn stress_many_lines_execute_cost_is_independent_of_line_count() {
    let l = lines_setup();
    let t = l.t();
    t.env.cost_estimate().budget().reset_unlimited();
    let ex = l.executor(0, 0);
    t.usdc_admin.mint(&ex, &(1_000_000 * USDC));
    let id1 = t
        .pool
        .create_line(&l.params(&ex, 200 * USDC, 100 * USDC, 0));
    l.exec(id1, 100 * USDC).unwrap();
    let c1 = t.env.cost_estimate().resources();
    let mut ids = std::vec![id1];
    for _ in 0..99 {
        ids.push(
            t.pool
                .create_line(&l.params(&ex, 200 * USDC, 100 * USDC, 0)),
        );
    }
    assert_eq!(t.pool.committed_total(), 100 * 200 * USDC);
    assert_eq!(
        t.pool
            .try_create_line(&l.params(&ex, 5_001 * USDC, 100 * USDC, 0)),
        Err(Ok(Error::CapacityExceeded))
    );
    let last = *ids.last().unwrap();
    l.exec(last, 100 * USDC).unwrap();
    let c100 = t.env.cost_estimate().resources();
    // Same footprint whatever the number of lines (instructions grow only with the test host's
    // total entry count, see the 200-depositor test).
    assert_eq!(c100.write_entries, c1.write_entries);
    assert_eq!(c100.memory_read_entries, c1.memory_read_entries);
    assert_eq!(c100.write_bytes, c1.write_bytes);
    let admin = t.pool.config().admin;
    for id in ids {
        t.pool.close_line(&admin, &id);
    }
    assert_eq!(t.pool.committed_total(), 0);
    assert_eq!(t.pool.collateral_exposure(&l.b.xlm).0, 0);
    l.assert_solvent();
    std::println!(
        "execute (native, mock executor): 1 line {} insns / {} writes; 100 lines {} insns / {} writes",
        c1.instructions,
        c1.write_entries,
        c100.instructions,
        c100.write_entries
    );
}

#[test]
fn stress_extreme_share_price_stays_solvent() {
    // Price driven to ~1e6× and back down to ~1e-6× around the virtual offset.
    let t = setup();
    let mut c = t.pool.config();
    c.junior_cap = i128::MAX;
    t.pool.set_config(&c);
    let a = t.user(10);
    t.pool.junior_deposit(&a, &1_000);
    t.income(IncomeKind::Base, 1_000_000 * USDC); // junior-only: all to junior
    let b = t.user(2_000_000);
    let sb = t.pool.junior_deposit(&b, &(1_000_000 * USDC));
    assert!(sb > 0);
    t.loss(t.pool.junior_total_assets() - 3); // near wipeout, no epoch reset
    assert_eq!(t.pool.junior_total_assets(), 3);
    let c2 = t.user(1_000);
    let sc = t.pool.junior_deposit(&c2, &(1_000 * USDC));
    t.wait(3_600);
    let back = t.pool.junior_redeem(&c2, &sc);
    // New depositor after a near-wipeout loses at most ~V to the near-dead shares.
    assert!(1_000 * USDC - back <= V + 2, "lost {}", 1_000 * USDC - back);
    for u in [&a, &b] {
        let s = t.pool.junior_balance(u);
        if s > 0 {
            let _ = t.pool.try_junior_redeem(u, &s);
        }
    }
    t.assert_solvent();
}

// ================================================================== full-system stateful fuzz

struct Sys<'a> {
    l: L<'a>,
    seniors: std::vec::Vec<Address>,
    juniors: std::vec::Vec<Address>,
    adapter: Address,
    execs: std::vec::Vec<(Address, i128)>,
    lines: std::vec::Vec<u64>,
    /// model: last deposit time per (tranche, user index)
    last_dep: std::collections::BTreeMap<(u32, usize), u64>,
    /// model: senior deposits (time, amount) per user index
    deps: std::collections::BTreeMap<usize, std::vec::Vec<(u64, i128)>>,
}

const PRICE: i128 = 12_361_714_174_630;

fn sys_setup<'a>(seed: u64) -> Sys<'a> {
    let b = breaker_setup(14);
    let t = &b.t;
    t.env.cost_estimate().budget().reset_unlimited();
    let mut c = t.pool.config();
    c.adapter_buffer_bps = 2_000;
    c.premium_grace_secs = 3_600 * (1 + seed % 3);
    t.pool.set_config(&c);
    let reg_id = t.env.register(mock_registry::MockRegistry, ());
    let reg = mock_registry::MockRegistryClient::new(&t.env, &reg_id);
    t.pool.set_registry(&reg_id);
    t.pool.set_collateral_cap(&b.xlm, &(1_000_000 * USDC));
    let op = Address::generate(&t.env);
    reg.set_active(&op, &true);
    let payer = t.user(1_000_000);
    let seniors: std::vec::Vec<Address> = (0..4).map(|_| t.user(1_000_000)).collect();
    let juniors: std::vec::Vec<Address> = (0..3).map(|_| t.user(1_000_000)).collect();
    let adapter = t.with_adapter(0, 0);
    let usdc = t.usdc.address.clone();
    let mut execs = std::vec::Vec::new();
    for (mode, profit) in [
        (0u32, 0i128),
        (0, 1),
        (0, 3 * USDC),
        (0, 250 * USDC + 4_321),
        (1, 0),
    ] {
        let e = t
            .env
            .register(mock_exec::MockExecutor, (usdc.clone(), mode, profit));
        t.usdc_admin.mint(&e, &(10_000_000 * USDC));
        execs.push((e, if mode == 1 { -1 } else { profit }));
    }
    let junior = Address::generate(&b.t.env);
    let l = L {
        b,
        reg,
        op,
        payer,
        junior,
    };
    Sys {
        l,
        seniors,
        juniors,
        adapter,
        execs,
        lines: std::vec::Vec::new(),
        last_dep: Default::default(),
        deps: Default::default(),
    }
}

/// (A + V)/(S + V) never decreases: compare cross products.
fn price_not_down(prev: (i128, i128), now: (i128, i128)) -> bool {
    (now.0 + V) * (prev.1 + V) >= (prev.0 + V) * (now.1 + V)
}

fn sys_check(s: &Sys, ctx: &str) {
    let t = s.l.t();
    check_invariants(t, &s.seniors, &s.juniors, &s.adapter, ctx);
    // Lines: atomic mode leaves nothing in flight; book totals match the lines.
    let mut committed = 0;
    let mut prepaid = 0;
    for id in &s.lines {
        let ln = t.pool.line(id);
        assert_eq!(ln.used, 0, "{ctx}: line {id} used");
        if ln.active {
            committed += ln.params.notional_cap;
        }
        prepaid += ln.prepaid_premium;
    }
    assert_eq!(t.pool.committed_total(), committed, "{ctx}: committed");
    assert_eq!(t.pool.prepaid_total(), prepaid, "{ctx}: prepaid");
    let (coll_committed, coll_cap) = t.pool.collateral_exposure(&s.l.b.xlm);
    assert_eq!(coll_committed, committed, "{ctx}: per-collateral committed");
    assert!(coll_committed <= coll_cap, "{ctx}: collateral cap");
}

fn fuzz_sys(seed: u64, steps: usize) {
    let mut s = sys_setup(seed);
    let mut r = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
    let cfg = s.l.t().pool.config();
    let admin = cfg.admin.clone();
    let mut stats = [0u32; 20];
    for step in 0..steps {
        let t = s.l.t();
        let op = r.below(20) as usize;
        let ctx = std::format!("seed {seed} step {step} op {op}");
        let si = r.below(s.seniors.len() as u64) as usize;
        let ji = r.below(s.juniors.len() as u64) as usize;
        let sen = s.seniors[si].clone();
        let jun = s.juniors[ji].clone();
        let now = t.env.ledger().timestamp();
        let st0 = (t.pool.total_assets(), t.pool.total_supply());
        let jt0 = (t.pool.junior_total_assets(), t.pool.junior_total_supply());
        let mut is_loss = false;
        let mut ok = false;
        match op {
            0 | 1 => {
                let amt = r.amount(12_000);
                if let Ok(Ok(_)) = if op == 0 {
                    t.pool.try_deposit(&sen, &amt).map(|x| x.map(|_| ()))
                } else {
                    t.pool.try_mint(&sen, &amt).map(|x| x.map(|_| ()))
                } {
                    ok = true;
                    // Assets actually pulled (mint charges ≥ amt shares' worth).
                    let paid = t.pool.total_assets() - st0.0;
                    assert!(t.pool.total_assets() <= cfg.senior_cap, "{ctx}: senior cap");
                    let a_j = t.pool.junior_total_assets();
                    assert!(
                        a_j * 10_000 >= t.pool.total_assets() * cfg.min_junior_ratio_bps as i128,
                        "{ctx}: entry cover"
                    );
                    s.last_dep.insert((0, si), now);
                    let pos = t.pool.position(&Tranche::Senior, &sen);
                    s.deps.entry(si).or_default().push((now, paid));
                    let in_window: i128 = s.deps[&si]
                        .iter()
                        .filter(|(ts, _)| *ts >= pos.window_start)
                        .map(|(_, a)| *a)
                        .sum();
                    assert_eq!(pos.window_amount, in_window, "{ctx}: window model");
                    assert!(pos.window_amount <= cfg.senior_daily_limit, "{ctx}: daily");
                }
            }
            2 | 3 => {
                let b = t.pool.balance(&sen);
                if b > 0 {
                    let res = if op == 2 {
                        t.pool
                            .try_redeem(&sen, &(1 + r.below(b as u64) as i128))
                            .map(|x| x.map(|_| ()))
                    } else {
                        let mx = t.pool.max_withdraw(&sen);
                        t.pool
                            .try_withdraw(&sen, &(1 + r.below(mx.max(1) as u64) as i128))
                            .map(|x| x.map(|_| ()))
                    };
                    match res {
                        Ok(Ok(())) => {
                            ok = true;
                            let ld = s.last_dep.get(&(0, si)).copied().unwrap_or(0);
                            assert!(now >= ld + cfg.cooldown_secs, "{ctx}: cooldown");
                        }
                        Err(Ok(e)) => assert!(
                            matches!(
                                e,
                                Error::CooldownActive
                                    | Error::Illiquid
                                    | Error::ZeroShares
                                    | Error::InsufficientShares
                                    | Error::InvalidAmount
                            ),
                            "{ctx}: senior exit {e:?}"
                        ),
                        other => panic!("{ctx}: senior exit host error {other:?}"),
                    }
                }
            }
            4 => {
                if let Ok(Ok(_)) = t.pool.try_junior_deposit(&jun, &r.amount(8_000)) {
                    ok = true;
                    s.last_dep.insert((1, ji), now);
                }
            }
            5 | 6 => {
                let b = t.pool.junior_balance(&jun);
                if b > 0 {
                    let res = if op == 5 {
                        t.pool
                            .try_junior_redeem(&jun, &(1 + r.below(b as u64) as i128))
                            .map(|x| x.map(|_| ()))
                    } else {
                        let mx = t.pool.junior_max_withdraw(&jun);
                        t.pool
                            .try_junior_withdraw(&jun, &(1 + r.below(mx.max(1) as u64) as i128))
                            .map(|x| x.map(|_| ()))
                    };
                    match res {
                        Ok(Ok(())) => {
                            ok = true;
                            let ld = s.last_dep.get(&(1, ji)).copied().unwrap_or(0);
                            assert!(now >= ld + cfg.cooldown_secs, "{ctx}: junior cooldown");
                            let a_j = t.pool.junior_total_assets();
                            let need_cov = crate::math::bps_ceil(
                                t.pool.committed_total(),
                                cfg.min_coverage_bps,
                            )
                            .unwrap();
                            assert!(a_j >= need_cov, "{ctx}: junior coverage");
                            if t.pool.total_supply() > 0 {
                                let need = crate::math::bps_ceil(
                                    t.pool.total_assets(),
                                    cfg.min_junior_ratio_bps,
                                )
                                .unwrap();
                                assert!(a_j >= need, "{ctx}: junior ratio");
                            }
                        }
                        Err(Ok(e)) => assert!(
                            matches!(
                                e,
                                Error::CooldownActive
                                    | Error::Illiquid
                                    | Error::ZeroShares
                                    | Error::InsufficientShares
                                    | Error::JuniorCoverageBreached
                                    | Error::InvalidAmount
                            ),
                            "{ctx}: junior exit {e:?}"
                        ),
                        other => panic!("{ctx}: junior exit host error {other:?}"),
                    }
                }
            }
            7 | 8 => {
                if !s.lines.is_empty() {
                    let id = s.lines[r.below(s.lines.len() as u64) as usize];
                    let ln = t.pool.line(&id);
                    s.l.b.prices(PRICE, PRICE);
                    let amt = 1 + r.below((ln.params.per_exec_cap * 6 / 5) as u64) as i128;
                    let cash0 = t.usdc.balance(&t.pool.address);
                    let opbal0 = t.usdc.balance(&s.l.op);
                    let (st, jt) = (t.pool.total_assets(), t.pool.junior_total_assets());
                    let fees0 = t.pool.fees_accrued();
                    match s.l.exec(id, amt) {
                        Ok(profit) => {
                            ok = true;
                            let keeper = t.usdc.balance(&s.l.op) - opbal0;
                            let exp = s
                                .execs
                                .iter()
                                .find(|(a, _)| *a == ln.params.executor)
                                .unwrap()
                                .1;
                            assert_eq!(profit, exp, "{ctx}: profit = executor surplus");
                            assert!(profit >= 0, "{ctx}: profit");
                            assert_eq!(keeper, profit * cfg.keeper_bps as i128 / 10_000);
                            // Premium may have accrued inside execute; cash never drops.
                            assert!(
                                t.usdc.balance(&t.pool.address) >= cash0 + profit - keeper,
                                "{ctx}: cash delta"
                            );
                            let booked = (t.pool.total_assets() - st)
                                + (t.pool.junior_total_assets() - jt)
                                + (t.pool.fees_accrued() - fees0);
                            assert!(booked >= profit - keeper, "{ctx}: waterfall");
                        }
                        Err(e) => {
                            assert!(
                                matches!(
                                    e,
                                    Error::NotProfitable
                                        | Error::LineCapExceeded
                                        | Error::LineInactive
                                        | Error::PremiumExhausted
                                        | Error::Illiquid
                                        | Error::CollateralPaused
                                        | Error::Paused
                                ),
                                "{ctx}: execute {e:?}"
                            );
                            assert_eq!(t.usdc.balance(&t.pool.address), cash0, "{ctx}: revert");
                        }
                    }
                }
            }
            9 => {
                let (e, _) = s.execs[r.below(s.execs.len() as u64) as usize].clone();
                let premium = if r.below(2) == 0 { 0 } else { 500 };
                let notional = (1 + r.below(15_000) as i128) * USDC;
                let per = (1 + r.below((notional / USDC) as u64) as i128) * USDC;
                let mut p = s.l.params(&e, notional, per, premium);
                p.expiry = now + 3_600 + r.below(30 * 86_400);
                if let Ok(Ok(id)) = t.pool.try_create_line(&p) {
                    ok = true;
                    s.lines.push(id);
                }
            }
            10 => {
                if !s.lines.is_empty() {
                    let id = s.lines[r.below(s.lines.len() as u64) as usize];
                    let ln = t.pool.line(&id);
                    let who = if now >= ln.params.expiry && r.below(2) == 0 {
                        Address::generate(&t.env)
                    } else {
                        admin.clone()
                    };
                    let payer0 = t.usdc.balance(&s.l.payer);
                    // PB-04: may revert if withdrawals consumed the prepaid cash.
                    if let Ok(Ok(refund)) = t.pool.try_close_line(&who, &id) {
                        ok = true;
                        assert_eq!(t.usdc.balance(&s.l.payer) - payer0, refund);
                    }
                }
            }
            11 => {
                if !s.lines.is_empty() {
                    let id = s.lines[r.below(s.lines.len() as u64) as usize];
                    if t.pool.line(&id).params.premium_bps_per_year > 0 {
                        let _ = t.pool.try_fund_premium(&s.l.payer, &id, &r.amount(200));
                    }
                    let _ = t.pool.try_accrue_premium(&id);
                    ok = true;
                }
            }
            12 => {
                ok = t.pool.try_supply_to_adapter(&r.amount(15_000)).is_ok();
            }
            13 => {
                t.usdc_admin.mint(&s.adapter, &r.amount(80));
                t.pool.harvest();
                ok = true;
            }
            14 => {
                // Adapter impairment, written down in the same step.
                let principal = t.pool.adapter_position().0;
                if principal > 0 {
                    let x = 1 + r.below(principal as u64) as i128;
                    let x = x.min(t.usdc.balance(&s.adapter));
                    if x > 0 {
                        t.usdc.burn(&s.adapter, &x);
                        let (sa, ja) = (t.pool.total_assets(), t.pool.junior_total_assets());
                        t.pool.write_down_adapter(&x);
                        let jh = ja - t.pool.junior_total_assets();
                        let sh = sa - t.pool.total_assets();
                        assert_eq!(jh, x.min(ja), "{ctx}: junior first");
                        assert_eq!(sh, (x - jh).min(sa), "{ctx}: then senior");
                        if sh > 0 {
                            assert_eq!(t.pool.junior_total_assets(), 0, "{ctx}: junior wiped");
                        }
                        is_loss = true;
                        ok = true;
                    }
                }
            }
            15 => {
                ok = t
                    .pool
                    .try_recall_from_adapter(&s.l.t().guardian, &r.amount(15_000))
                    .is_ok();
            }
            16 => {
                let w = match r.below(4) {
                    0 => 86_400 + r.below(86_400),
                    _ => r.below(7_200),
                };
                t.wait(w);
                ok = true;
            }
            17 => {
                ok = t.pool.try_add_profit(&sen, &r.amount(100)).is_ok();
            }
            18 => {
                // Breaker round trip: deviated feeds trip, executions refuse, guardian clears.
                s.l.b.prices(PRICE, PRICE * 11 / 10);
                t.env.set_auths(&[]);
                t.pool.trip_deviation(&s.l.b.xlm);
                t.env.mock_all_auths();
                if let Some(id) = s.lines.first() {
                    let e = s.l.exec(*id, 1);
                    assert!(
                        matches!(
                            e,
                            Err(Error::CollateralPaused)
                                | Err(Error::Paused)
                                | Err(Error::LineInactive)
                                | Err(Error::PremiumExhausted)
                        ),
                        "{ctx}: tripped breaker let execute through: {e:?}"
                    );
                }
                assert!(t
                    .pool
                    .try_clear_breaker(&s.l.t().guardian, &s.l.b.xlm)
                    .is_err());
                s.l.b.prices(PRICE, PRICE);
                t.pool.clear_breaker(&s.l.t().guardian, &s.l.b.xlm);
                ok = true;
            }
            _ => {
                // Guardian pause toggles; withdrawals must keep working (checked by ops 2/3/5/6).
                t.pool.set_paused(&(r.below(3) == 0));
                ok = true;
            }
        }
        if ok {
            stats[op] += 1;
        }
        let st1 = (t.pool.total_assets(), t.pool.total_supply());
        let jt1 = (t.pool.junior_total_assets(), t.pool.junior_total_supply());
        if !is_loss {
            assert!(
                price_not_down(st0, st1),
                "{ctx}: senior price fell {st0:?} -> {st1:?}"
            );
            assert!(
                price_not_down(jt0, jt1),
                "{ctx}: junior price fell {jt0:?} -> {jt1:?}"
            );
        }
        sys_check(&s, &ctx);
    }
    // Wind down: close every line, recall, harvest; then every holder exits in full.
    let t = s.l.t();
    t.pool.set_paused(&false);
    t.wait(3_600);
    let _ = t.pool.try_recall_from_adapter(&t.guardian, &i128::MAX);
    t.pool.harvest();
    for id in s.lines.clone() {
        t.pool.close_line(&admin, &id);
    }
    assert_eq!(t.pool.committed_total(), 0);
    assert_eq!(t.pool.prepaid_total(), 0);
    // Exits never fail except for positions worth 0 at the current price (ZeroShares).
    let mut worthless = 0;
    for u in &s.seniors {
        let b = t.pool.balance(u);
        if b > 0 {
            match t.pool.try_redeem(u, &b) {
                Ok(Ok(_)) => {}
                Err(Ok(Error::ZeroShares)) => worthless += b,
                e => panic!("seed {seed}: final senior exit {e:?}"),
            }
        }
    }
    for u in &s.juniors {
        let b = t.pool.junior_balance(u);
        if b > 0 {
            match t.pool.try_junior_redeem(u, &b) {
                Ok(Ok(_)) => {}
                Err(Ok(Error::ZeroShares)) => worthless += b,
                e => panic!("seed {seed}: final junior exit {e:?}"),
            }
        }
    }
    sys_check(&s, &std::format!("seed {seed} final"));
    assert_eq!(
        t.pool.total_supply() + t.pool.junior_total_supply(),
        worthless
    );
    if std::env::var("NECTAR_FUZZ_VERBOSE").is_ok() {
        std::println!("seed {seed}: successful ops per kind {stats:?}");
    }
}

#[test]
fn fuzz_full_system_with_lines_execute_and_losses() {
    let seeds: u64 = std::env::var("NECTAR_FUZZ_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(6);
    let steps: usize = std::env::var("NECTAR_FUZZ_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    for seed in 0..seeds {
        fuzz_sys(1_000 + seed, steps);
    }
}

// ================================================================== proptests (pure share math)

mod props_offset {
    use crate::math::*;
    use proptest::prelude::*;

    const V: i128 = VIRTUAL_OFFSET;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 2_000, .. ProptestConfig::default() })]

        /// The offset price (A+V)/(S+V) never falls on deposit, mint, redeem or withdraw.
        #[test]
        fn offset_price_never_falls_on_user_flows(
            a in 0i128..1_000_000_000_000_000,
            s in 0i128..1_000_000_000_000_000,
            x in 1i128..100_000_000_000_000,
            kind in 0u8..4,
        ) {
            prop_assume!(!(a == 0 && s > 0)); // epoch-reset state
            let (a1, s1) = match kind {
                0 => { let sh = shares_for_deposit(x, a, s).unwrap(); (a + x, s + sh) }
                1 => { let c = assets_for_mint(x, a, s).unwrap(); (a + c, s + x) }
                2 => {
                    let sh = x.min(s);
                    if sh == 0 { return Ok(()); }
                    let out = assets_for_redeem(sh, a, s).unwrap();
                    (a - out, s - sh)
                }
                _ => {
                    let out = x.min(a);
                    if out == 0 { return Ok(()); }
                    let burn = shares_for_withdraw(out, a, s).unwrap();
                    if burn > s { return Ok(()); } // would be InsufficientShares
                    (a - out, s - burn)
                }
            };
            prop_assert!(a1 >= 0 && s1 >= 0);
            prop_assert!((a1 + V) * (s + V) >= (a + V) * (s1 + V),
                "price fell: ({a},{s}) -> ({a1},{s1})");
        }

        /// After a near-wipeout (A tiny, S large, no epoch reset) a new depositor loses at most
        /// about V units to the near-dead shares, however large the deposit.
        #[test]
        fn near_wipeout_dilution_is_bounded_by_the_offset(
            a in 1i128..1_000,
            s in 1_000_000i128..1_000_000_000_000,     // ≤ 100K USDC of old shares
            x in 1_000i128..10_000_000_000_000,        // ≤ 1M USDC (junior cap)
        ) {
            let sh = shares_for_deposit(x, a, s).unwrap();
            prop_assume!(sh > 0);
            let back = assets_for_redeem(sh, a + x, s + sh).unwrap();
            prop_assert!(back <= x);
            prop_assert!(x - back <= V + 2, "lost {} of {x}", x - back);
        }
    }
}
