extern crate std;

use super::*;
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, MockAuth, MockAuthInvoke},
    token::StellarAssetClient,
    IntoVal, String,
};

/// Share token + vault in one contract, earnUSDC-shaped: 13-decimal shares, `redeem` needs the
/// operator's auth and pays `shares × num / den` of the asset (minus `short` to model a vault
/// that pays less than it previews).
#[contract]
pub struct MockVault;
#[contractimpl]
impl MockVault {
    pub fn init(env: Env, asset: Address, num: i128, den: i128) {
        let s = env.storage().instance();
        s.set(&symbol_short!("asset"), &asset);
        s.set(&symbol_short!("rate"), &(num, den));
        s.set(&symbol_short!("short"), &0i128);
    }
    pub fn set_short(env: Env, short: i128) {
        env.storage()
            .instance()
            .set(&symbol_short!("short"), &short);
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
        assert_eq!(operator, owner, "allowance path not modelled");
        let ob = Self::balance(env.clone(), owner.clone());
        assert!(ob >= shares, "shares");
        env.storage().persistent().set(&owner, &(ob - shares));
        let short: i128 = env
            .storage()
            .instance()
            .get(&symbol_short!("short"))
            .unwrap();
        let out = Self::preview_redeem(env.clone(), shares) - short;
        token::TokenClient::new(&env, &Self::query_asset(env.clone())).transfer(
            &env.current_contract_address(),
            &receiver,
            &out,
        );
        out
    }
}

const U: i128 = 10_000_000; // 7-decimal asset
const SH: i128 = 10_000_000_000_000; // 13-decimal share

struct T<'a> {
    env: Env,
    usdc: Address,
    vault: MockVaultClient<'a>,
    pool: VaultRedeemPoolClient<'a>,
    user: Address,
}

fn setup<'a>() -> T<'a> {
    let env = Env::default();
    env.mock_all_auths();
    let usdc = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let vault_id = env.register(MockVault, ());
    let vault = MockVaultClient::new(&env, &vault_id);
    // 1 share (1e13) → 1.023 USDC (1.023e7): num/den = 1.023e7 / 1e13.
    vault.init(&usdc, &10_230, &10_000_000_000);
    StellarAssetClient::new(&env, &usdc).mint(&vault_id, &(1_000_000 * U));
    let pool_id = env.register(VaultRedeemPool, (vault_id.clone(),));
    let pool = VaultRedeemPoolClient::new(&env, &pool_id);
    let user = Address::generate(&env);
    vault.mint(&user, &(1_000 * SH));
    T {
        env,
        usdc,
        vault,
        pool,
        user,
    }
}

fn usdc_bal(t: &T, who: &Address) -> i128 {
    token::TokenClient::new(&t.env, &t.usdc).balance(who)
}

#[test]
fn tokens_and_estimate() {
    let t = setup();
    assert_eq!(
        t.pool.get_tokens(),
        vec![&t.env, t.vault.address.clone(), t.usdc.clone()]
    );
    assert_eq!(t.pool.vault(), t.vault.address);
    assert_eq!(
        t.pool.estimate_swap(&0, &1, &((1_000 * SH) as u128)),
        (1_023 * U) as u128
    );
    assert!(
        t.pool.try_estimate_swap(&1, &0, &1).is_err(),
        "one way only"
    );
    assert!(t.pool.try_estimate_swap(&0, &1, &0).is_err(), "zero amount");
}

#[test]
fn swap_redeems_to_user_with_exact_auth() {
    let t = setup();
    let pool = t.pool.address.clone();
    let shares = 1_000 * SH;
    // Only the user's own authorization: swap, and the share transfer inside it.
    t.env.mock_auths(&[MockAuth {
        address: &t.user,
        invoke: &MockAuthInvoke {
            contract: &pool,
            fn_name: "swap",
            args: (
                t.user.clone(),
                0u32,
                1u32,
                shares as u128,
                (1_023 * U) as u128,
            )
                .into_val(&t.env),
            sub_invokes: &[MockAuthInvoke {
                contract: &t.vault.address,
                fn_name: "transfer",
                args: (t.user.clone(), pool.clone(), shares).into_val(&t.env),
                sub_invokes: &[],
            }],
        },
    }]);
    let out = t
        .pool
        .swap(&t.user, &0, &1, &(shares as u128), &((1_023 * U) as u128));
    assert_eq!(out, (1_023 * U) as u128);
    assert_eq!(usdc_bal(&t, &t.user), 1_023 * U);
    assert_eq!(t.vault.balance(&t.user), 0);
    assert_eq!(t.vault.balance(&pool), 0, "adapter keeps no shares");
    assert_eq!(usdc_bal(&t, &pool), 0, "adapter keeps no asset");
}

#[test]
fn short_paying_vault_reverts_on_out_min() {
    let t = setup();
    t.vault.set_short(&1);
    let r = t.pool.try_swap(
        &t.user,
        &0,
        &1,
        &((1_000 * SH) as u128),
        &((1_023 * U) as u128),
    );
    assert_eq!(r, Err(Ok(Error::InsufficientOutput.into())));
    assert_eq!(t.vault.balance(&t.user), 1_000 * SH, "nothing moved");
    // With a lower minimum it goes through and reports what actually arrived.
    let out = t.pool.swap(&t.user, &0, &1, &((1_000 * SH) as u128), &0);
    assert_eq!(out, (1_023 * U - 1) as u128);
}

#[test]
fn rejects_reverse_zero_and_oversized() {
    let t = setup();
    assert_eq!(
        t.pool.try_swap(&t.user, &1, &0, &1, &0),
        Err(Ok(Error::OneWayOnly.into()))
    );
    assert_eq!(
        t.pool.try_swap(&t.user, &0, &1, &0, &0),
        Err(Ok(Error::InvalidAmount.into()))
    );
    assert_eq!(
        t.pool.try_swap(&t.user, &0, &1, &u128::MAX, &0),
        Err(Ok(Error::InvalidAmount.into()))
    );
}

#[test]
fn cannot_redeem_someone_elses_shares() {
    let t = setup();
    t.env.set_auths(&[]);
    assert!(t.pool.try_swap(&t.user, &0, &1, &(SH as u128), &0).is_err());
    assert_eq!(t.vault.balance(&t.user), 1_000 * SH);
}
