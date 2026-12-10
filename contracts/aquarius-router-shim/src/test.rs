extern crate std;

use super::*;
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
};

/// Aquarius pool stand-in with the call pattern recorded on mainnet: `user.require_auth()`,
/// then `token_in.transfer(user, pool, in_amount)` as the only sub-invocation, then the output
/// transfer. Output = in × num / den (or less, to simulate a short-changing pool).
#[contract]
pub struct MockAquarius;
#[contractimpl]
impl MockAquarius {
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
        let t: Vec<Address> = Self::get_tokens(env.clone());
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
    /// Variant that ignores out_min and pays less than promised, to test the shim's own check.
    pub fn set_rate(env: Env, num: i128, den: i128) {
        env.storage()
            .instance()
            .set(&symbol_short!("rate"), &(num, den));
    }
}

/// Copies BlendLiquidationExecutor's sell step exactly: authorize one
/// `collateral.transfer(me, pair, qty)` sub-invocation, then call the router.
#[contract]
pub struct ExecutorLike;
#[contractimpl]
impl ExecutorLike {
    pub fn sell(
        env: Env,
        router: Address,
        coll: Address,
        usdc: Address,
        qty: i128,
        floor: i128,
        deadline: u64,
    ) -> Vec<i128> {
        let me = env.current_contract_address();
        let r = AquariusRouterShimClient::new(&env, &router);
        let pair = r.router_pair_for(&coll, &usdc);
        env.authorize_as_current_contract(vec![
            &env,
            InvokerContractAuthEntry::Contract(SubContractInvocation {
                context: ContractContext {
                    contract: coll.clone(),
                    fn_name: Symbol::new(&env, "transfer"),
                    args: (me.clone(), pair, qty).into_val(&env),
                },
                sub_invocations: Vec::new(&env),
            }),
        ]);
        r.swap_exact_tokens_for_tokens(&qty, &floor, &vec![&env, coll, usdc], &me, &deadline)
    }
}

const U: i128 = 10_000_000;

struct T<'a> {
    env: Env,
    xlm: Address,
    usdc: Address,
    pool: Address,
    shim: AquariusRouterShimClient<'a>,
    ex: ExecutorLikeClient<'a>,
    admin: Address,
}

fn setup<'a>() -> T<'a> {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_800_000_000);
    let issuer = Address::generate(&env);
    let xlm = env
        .register_stellar_asset_contract_v2(issuer.clone())
        .address();
    let usdc = env
        .register_stellar_asset_contract_v2(issuer.clone())
        .address();
    let pool = env.register(MockAquarius, ());
    // Aquarius orders tokens by address; the shim must read indices, not assume them.
    let mut toks = vec![&env, xlm.clone(), usdc.clone()];
    if xlm > usdc {
        toks = vec![&env, usdc.clone(), xlm.clone()];
    }
    MockAquariusClient::new(&env, &pool).init(&toks, &12, &100); // 0.12 USDC per XLM
    StellarAssetClient::new(&env, &usdc).mint(&pool, &(1_000_000 * U));
    let admin = Address::generate(&env);
    let shim_id = env.register(AquariusRouterShim, (admin.clone(),));
    let shim = AquariusRouterShimClient::new(&env, &shim_id);
    shim.set_venue(&xlm, &usdc, &pool);
    let ex_id = env.register(ExecutorLike, ());
    StellarAssetClient::new(&env, &xlm).mint(&ex_id, &(10_000 * U));
    let ex = ExecutorLikeClient::new(&env, &ex_id);
    T {
        env,
        xlm,
        usdc,
        pool,
        shim,
        ex,
        admin,
    }
}

fn bal(env: &Env, t: &Address, who: &Address) -> i128 {
    token::TokenClient::new(env, t).balance(who)
}

#[test]
fn sells_with_real_auth_and_keeps_nothing() {
    let t = setup();
    // Enforce real authorization from here on: no mocks.
    t.env.set_auths(&[]);
    let r = t.ex.sell(
        &t.shim.address,
        &t.xlm,
        &t.usdc,
        &(10_000 * U),
        &(1_176 * U),
        &1_800_000_060,
    );
    assert_eq!(r, vec![&t.env, 10_000 * U, 1_200 * U]);
    assert_eq!(bal(&t.env, &t.usdc, &t.ex.address), 1_200 * U);
    assert_eq!(bal(&t.env, &t.xlm, &t.ex.address), 0);
    assert_eq!(
        bal(&t.env, &t.xlm, &t.shim.address),
        0,
        "shim holds no input"
    );
    assert_eq!(
        bal(&t.env, &t.usdc, &t.shim.address),
        0,
        "shim holds no output"
    );
    assert_eq!(bal(&t.env, &t.xlm, &t.pool), 10_000 * U);
}

#[test]
fn indices_follow_pool_token_order() {
    let t = setup();
    let v = t.shim.venue(&t.xlm, &t.usdc).unwrap();
    let toks = MockAquariusClient::new(&t.env, &t.pool).get_tokens();
    assert_eq!(toks.get(v.in_idx).unwrap(), t.xlm);
    assert_eq!(toks.get(v.out_idx).unwrap(), t.usdc);
    assert_eq!(t.shim.router_pair_for(&t.xlm, &t.usdc), t.shim.address);
    assert_eq!(
        t.shim
            .router_get_amounts_out(&(10_000 * U), &vec![&t.env, t.xlm.clone(), t.usdc.clone()]),
        vec![&t.env, 10_000 * U, 1_200 * U]
    );
}

#[test]
fn floor_above_pool_output_reverts_everything() {
    let t = setup();
    t.env.set_auths(&[]);
    let r = t.ex.try_sell(
        &t.shim.address,
        &t.xlm,
        &t.usdc,
        &(10_000 * U),
        &(1_201 * U),
        &1_800_000_060,
    );
    assert!(r.is_err());
    assert_eq!(
        bal(&t.env, &t.xlm, &t.ex.address),
        10_000 * U,
        "nothing moved"
    );
}

#[test]
fn rejects_expired_bad_path_bad_amounts_and_unknown_pairs() {
    let t = setup();
    let to = t.ex.address.clone();
    let p = vec![&t.env, t.xlm.clone(), t.usdc.clone()];
    let e = &t.env;
    assert_eq!(
        t.shim
            .try_swap_exact_tokens_for_tokens(&U, &0, &p, &to, &1_799_999_999),
        Err(Ok(Error::Expired))
    );
    assert_eq!(
        t.shim
            .try_swap_exact_tokens_for_tokens(&0, &0, &p, &to, &1_800_000_060),
        Err(Ok(Error::InvalidAmount))
    );
    assert_eq!(
        t.shim
            .try_swap_exact_tokens_for_tokens(&U, &-1, &p, &to, &1_800_000_060),
        Err(Ok(Error::InvalidAmount))
    );
    let three = vec![e, t.xlm.clone(), t.usdc.clone(), t.xlm.clone()];
    assert_eq!(
        t.shim
            .try_swap_exact_tokens_for_tokens(&U, &0, &three, &to, &1_800_000_060),
        Err(Ok(Error::InvalidPath))
    );
    let same = vec![e, t.xlm.clone(), t.xlm.clone()];
    assert_eq!(
        t.shim
            .try_swap_exact_tokens_for_tokens(&U, &0, &same, &to, &1_800_000_060),
        Err(Ok(Error::InvalidPath))
    );
    let rev = vec![e, t.usdc.clone(), t.xlm.clone()];
    assert_eq!(
        t.shim
            .try_swap_exact_tokens_for_tokens(&U, &0, &rev, &to, &1_800_000_060),
        Err(Ok(Error::NoVenue))
    );
    assert_eq!(
        t.shim.try_router_pair_for(&t.usdc, &t.xlm),
        Err(Ok(Error::NoVenue))
    );
}

#[test]
fn cannot_pull_tokens_from_someone_who_did_not_authorize() {
    let t = setup();
    t.env.set_auths(&[]);
    // A third party names the executor-like contract as `to`; it never authorized anything.
    let r = t.shim.try_swap_exact_tokens_for_tokens(
        &U,
        &0,
        &vec![&t.env, t.xlm.clone(), t.usdc.clone()],
        &t.ex.address,
        &1_800_000_060,
    );
    assert!(r.is_err());
    assert_eq!(bal(&t.env, &t.xlm, &t.ex.address), 10_000 * U);
}

#[test]
fn venue_admin_is_enforced_and_checked() {
    let t = setup();
    let other = t
        .env
        .register_stellar_asset_contract_v2(Address::generate(&t.env))
        .address();
    assert_eq!(
        t.shim.try_set_venue(&other, &t.usdc, &t.pool),
        Err(Ok(Error::TokenNotInPool))
    );
    assert_eq!(
        t.shim.try_set_venue(&t.usdc, &t.usdc, &t.pool),
        Err(Ok(Error::InvalidPath))
    );
    // Without the admin's signature, set_venue / remove_venue / set_admin fail.
    t.env.set_auths(&[]);
    assert!(t.shim.try_set_venue(&t.usdc, &t.xlm, &t.pool).is_err());
    assert!(t.shim.try_remove_venue(&t.xlm, &t.usdc).is_err());
    assert!(t.shim.try_set_admin(&Address::generate(&t.env)).is_err());
    assert_eq!(t.shim.admin(), t.admin);
    // With it, removal disables the route.
    t.env.mock_all_auths();
    t.shim.remove_venue(&t.xlm, &t.usdc);
    assert_eq!(t.shim.venue(&t.xlm, &t.usdc), None);
    assert_eq!(
        t.shim.try_router_pair_for(&t.xlm, &t.usdc),
        Err(Ok(Error::NoVenue))
    );
}
