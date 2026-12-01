#![no_std]
//! OperatorRegistry v2 (spec §5).
//!
//! Operators (keepers) post a refundable USDC bond. Under v2 they never custody pool funds
//! (executions settle atomically), so v1's principal slashing is gone. The bond is a Sybil
//! and liveness bond: the guardian can deactivate an operator, and leaving starts an
//! unbonding delay. No forfeiture path exists in the launch scope.
//!
//! Only the configured pool may record execution telemetry.

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, symbol_short, token,
    Address, BytesN, ContractExecutable, Env, String, Symbol, Vec,
};

#[cfg(test)]
mod test;

const INSTANCE_BUMP: u32 = 518_400; // ~30 days
const INSTANCE_THRESHOLD: u32 = INSTANCE_BUMP - 17_280;
const PERSIST_BUMP: u32 = 3_110_400; // ~180 days
const PERSIST_THRESHOLD: u32 = PERSIST_BUMP - 518_400;

/// Immutable ceilings.
pub const MAX_UNBONDING_SECS: u64 = 30 * 86_400;
pub const MAX_OPERATORS: u32 = 256;
pub const MAX_NAME_LEN: u32 = 64;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    InvalidConfig = 1,
    InvalidAmount = 2,
    AlreadyRegistered = 3,
    NotRegistered = 4,
    BondTooLow = 5,
    NotUnbonding = 6,
    UnbondingActive = 7,
    AlreadyUnbonding = 8,
    TooManyOperators = 9,
    PoolNotSet = 10,
    NameTooLong = 11,
}

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Status {
    Active = 0,
    /// Deactivated by the guardian: can't execute, but can still exit and recover the bond.
    Deactivated = 1,
    /// Exit requested: can't execute, and the bond unlocks at `unlock_at`.
    Unbonding = 2,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub admin: Address,
    pub guardian: Address,
    pub usdc: Address,
    /// Minimum bond to be active. Default 1,000 USDC.
    pub min_bond: i128,
    /// Default 7 days; ceiling 30 days.
    pub unbonding_secs: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Operator {
    pub name: String,
    pub bond: i128,
    pub status: Status,
    pub registered_at: u64,
    pub unlock_at: u64,
    pub executions: u64,
    pub successes: u64,
    pub total_profit: i128,
    pub total_latency_ledgers: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
enum Key {
    Config,
    Pool,
    List,
    Op(Address),
}

#[contractevent(topics = ["role_set"])]
pub struct RoleSet {
    #[topic]
    pub role: Symbol,
    pub account: Address,
}

#[contractevent(topics = ["op_registered"])]
pub struct Registered {
    #[topic]
    pub operator: Address,
    pub bond: i128,
}
#[contractevent(topics = ["op_bonded"])]
pub struct BondAdded {
    #[topic]
    pub operator: Address,
    pub amount: i128,
    pub bond: i128,
}
#[contractevent(topics = ["op_status"])]
pub struct StatusChanged {
    #[topic]
    pub operator: Address,
    pub status: Status,
    pub unlock_at: u64,
}
#[contractevent(topics = ["op_exited"])]
pub struct Exited {
    #[topic]
    pub operator: Address,
    pub refunded: i128,
}
#[contractevent(topics = ["op_execution"])]
pub struct ExecutionRecorded {
    #[topic]
    pub operator: Address,
    pub success: bool,
    pub profit: i128,
    pub latency_ledgers: u32,
}

#[contract]
pub struct OperatorRegistry;

fn bump(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_THRESHOLD, INSTANCE_BUMP);
}

fn cfg(env: &Env) -> Config {
    env.storage().instance().get(&Key::Config).unwrap()
}

fn validate(c: &Config) -> Result<(), Error> {
    if c.min_bond <= 0 || c.unbonding_secs > MAX_UNBONDING_SECS {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

fn load(env: &Env, op: &Address) -> Result<Operator, Error> {
    let k = Key::Op(op.clone());
    let o: Operator = env
        .storage()
        .persistent()
        .get(&k)
        .ok_or(Error::NotRegistered)?;
    env.storage()
        .persistent()
        .extend_ttl(&k, PERSIST_THRESHOLD, PERSIST_BUMP);
    Ok(o)
}

fn save(env: &Env, op: &Address, o: &Operator) {
    let k = Key::Op(op.clone());
    env.storage().persistent().set(&k, o);
    env.storage()
        .persistent()
        .extend_ttl(&k, PERSIST_THRESHOLD, PERSIST_BUMP);
}

fn list(env: &Env) -> Vec<Address> {
    env.storage()
        .persistent()
        .get(&Key::List)
        .unwrap_or_else(|| Vec::new(env))
}

fn set_list(env: &Env, l: &Vec<Address>) {
    env.storage().persistent().set(&Key::List, l);
    env.storage()
        .persistent()
        .extend_ttl(&Key::List, PERSIST_THRESHOLD, PERSIST_BUMP);
}

fn token(env: &Env) -> token::TokenClient<'_> {
    token::TokenClient::new(env, &cfg(env).usdc)
}

fn set_status(env: &Env, op: &Address, o: &mut Operator, s: Status) {
    o.status = s;
    save(env, op, o);
    StatusChanged {
        operator: op.clone(),
        status: s,
        unlock_at: o.unlock_at,
    }
    .publish(env);
}

#[contractimpl]
impl OperatorRegistry {
    pub fn __constructor(env: Env, config: Config) -> Result<(), Error> {
        validate(&config)?;
        env.storage().instance().set(&Key::Config, &config);
        bump(&env);
        Ok(())
    }

    // ------------------------------------------------------------ operators

    /// Register with a bond of at least `min_bond` USDC.
    pub fn register(env: Env, operator: Address, name: String, bond: i128) -> Result<(), Error> {
        operator.require_auth();
        bump(&env);
        let c = cfg(&env);
        if name.len() > MAX_NAME_LEN {
            return Err(Error::NameTooLong);
        }
        if bond < c.min_bond {
            return Err(Error::BondTooLow);
        }
        if env.storage().persistent().has(&Key::Op(operator.clone())) {
            return Err(Error::AlreadyRegistered);
        }
        let mut l = list(&env);
        if l.len() >= MAX_OPERATORS {
            return Err(Error::TooManyOperators);
        }
        token(&env).transfer(&operator, env.current_contract_address(), &bond);
        let o = Operator {
            name,
            bond,
            status: Status::Active,
            registered_at: env.ledger().timestamp(),
            unlock_at: 0,
            executions: 0,
            successes: 0,
            total_profit: 0,
            total_latency_ledgers: 0,
        };
        save(&env, &operator, &o);
        l.push_back(operator.clone());
        set_list(&env, &l);
        Registered { operator, bond }.publish(&env);
        Ok(())
    }

    /// Add to the bond (e.g. after `min_bond` is raised).
    pub fn add_bond(env: Env, operator: Address, amount: i128) -> Result<i128, Error> {
        operator.require_auth();
        bump(&env);
        if amount <= 0 {
            return Err(Error::InvalidAmount);
        }
        let mut o = load(&env, &operator)?;
        if o.status == Status::Unbonding {
            return Err(Error::AlreadyUnbonding);
        }
        token(&env).transfer(&operator, env.current_contract_address(), &amount);
        o.bond = o.bond.checked_add(amount).ok_or(Error::InvalidAmount)?;
        save(&env, &operator, &o);
        BondAdded {
            operator,
            amount,
            bond: o.bond,
        }
        .publish(&env);
        Ok(o.bond)
    }

    /// Start unbonding. Works from Active or Deactivated: deactivation never traps a bond.
    pub fn request_exit(env: Env, operator: Address) -> Result<u64, Error> {
        operator.require_auth();
        bump(&env);
        let mut o = load(&env, &operator)?;
        if o.status == Status::Unbonding {
            return Err(Error::AlreadyUnbonding);
        }
        o.unlock_at = env
            .ledger()
            .timestamp()
            .saturating_add(cfg(&env).unbonding_secs);
        set_status(&env, &operator, &mut o, Status::Unbonding);
        Ok(o.unlock_at)
    }

    /// After the unbonding delay, refund the whole bond and remove the operator.
    pub fn withdraw_bond(env: Env, operator: Address) -> Result<i128, Error> {
        operator.require_auth();
        bump(&env);
        let o = load(&env, &operator)?;
        if o.status != Status::Unbonding {
            return Err(Error::NotUnbonding);
        }
        if env.ledger().timestamp() < o.unlock_at {
            return Err(Error::UnbondingActive);
        }
        env.storage()
            .persistent()
            .remove(&Key::Op(operator.clone()));
        let mut l = list(&env);
        if let Some(i) = l.first_index_of(&operator) {
            l.remove(i);
        }
        set_list(&env, &l);
        token(&env).transfer(&env.current_contract_address(), &operator, &o.bond);
        Exited {
            operator,
            refunded: o.bond,
        }
        .publish(&env);
        Ok(o.bond)
    }

    // ------------------------------------------------------------ pool hooks

    /// Active and bonded at the current `min_bond`. Called by NectarPool before `execute`.
    pub fn is_active(env: Env, operator: Address) -> bool {
        match load(&env, &operator) {
            Ok(o) => o.status == Status::Active && o.bond >= cfg(&env).min_bond,
            Err(_) => false,
        }
    }

    /// Pool-only telemetry (spec §5).
    pub fn record_execution(
        env: Env,
        operator: Address,
        success: bool,
        profit: i128,
        latency_ledgers: u32,
    ) -> Result<(), Error> {
        let pool: Address = env
            .storage()
            .instance()
            .get(&Key::Pool)
            .ok_or(Error::PoolNotSet)?;
        pool.require_auth();
        bump(&env);
        let mut o = load(&env, &operator)?;
        o.executions += 1;
        if success {
            o.successes += 1;
        }
        o.total_profit = o.total_profit.saturating_add(profit);
        o.total_latency_ledgers = o
            .total_latency_ledgers
            .saturating_add(latency_ledgers as u64);
        save(&env, &operator, &o);
        ExecutionRecorded {
            operator,
            success,
            profit,
            latency_ledgers,
        }
        .publish(&env);
        Ok(())
    }

    // ------------------------------------------------------------ guardian / admin

    /// Guardian: stop an operator from executing. The bond stays refundable.
    pub fn deactivate(env: Env, operator: Address) -> Result<(), Error> {
        cfg(&env).guardian.require_auth();
        bump(&env);
        let mut o = load(&env, &operator)?;
        if o.status == Status::Active {
            set_status(&env, &operator, &mut o, Status::Deactivated);
        }
        Ok(())
    }

    pub fn reactivate(env: Env, operator: Address) -> Result<(), Error> {
        cfg(&env).guardian.require_auth();
        bump(&env);
        let mut o = load(&env, &operator)?;
        if o.status == Status::Deactivated {
            set_status(&env, &operator, &mut o, Status::Active);
        }
        Ok(())
    }

    /// Admin (moves behind the Timelock in #7).
    pub fn set_pool(env: Env, pool: Address) {
        cfg(&env).admin.require_auth();
        bump(&env);
        env.storage().instance().set(&Key::Pool, &pool);
    }

    /// Admin (moves behind the Timelock in #7). `usdc`, `admin` and `guardian` can't be swapped
    /// out from under bonded funds through this setter.
    pub fn set_params(env: Env, min_bond: i128, unbonding_secs: u64) -> Result<(), Error> {
        let mut c = cfg(&env);
        c.admin.require_auth();
        bump(&env);
        c.min_bond = min_bond;
        c.unbonding_secs = unbonding_secs;
        validate(&c)?;
        env.storage().instance().set(&Key::Config, &c);
        Ok(())
    }

    /// Admin (Timelock, 48h): rotate the guardian.
    pub fn set_guardian(env: Env, guardian: Address) {
        let mut c = cfg(&env);
        c.admin.require_auth();
        bump(&env);
        c.guardian = guardian.clone();
        env.storage().instance().set(&Key::Config, &c);
        RoleSet {
            role: symbol_short!("guardian"),
            account: guardian,
        }
        .publish(&env);
    }

    /// Admin (Timelock, 7-day upgrade delay): hand admin to a new account.
    pub fn set_admin(env: Env, admin: Address) {
        let mut c = cfg(&env);
        c.admin.require_auth();
        bump(&env);
        c.admin = admin.clone();
        env.storage().instance().set(&Key::Config, &c);
        RoleSet {
            role: symbol_short!("admin"),
            account: admin,
        }
        .publish(&env);
    }

    // ------------------------------------------------------------ views

    pub fn operator(env: Env, operator: Address) -> Result<Operator, Error> {
        load(&env, &operator)
    }

    pub fn operators(env: Env) -> Vec<Address> {
        list(&env)
    }

    pub fn config(env: Env) -> Config {
        cfg(&env)
    }

    pub fn pool(env: Env) -> Option<Address> {
        env.storage().instance().get(&Key::Pool)
    }

    /// Admin = Timelock in production, so an upgrade always waits the 7-day upgrade delay.
    pub fn upgrade(env: Env, wasm_hash: BytesN<32>) {
        cfg(&env).admin.require_auth();
        env.deployer()
            .update_current_contract(ContractExecutable::Wasm(wasm_hash));
    }

    pub fn version(_env: Env) -> u32 {
        2
    }
}
