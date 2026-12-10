#![no_std]
//! Timelock v2 (spec §7).
//!
//! The admin (a native 3-of-5 multisig account) queues calls to core contracts whose `admin`
//! is this Timelock. Anyone can execute a call once its delay has passed, within a grace
//! window. The admin can cancel any queued call.
//!
//! The delay depends only on the function name. Calls that can move or freeze depositor funds,
//! or weaken the Timelock itself, wait `upgrade_delay` (floor 7 days): `upgrade`, `set_admin`,
//! `set_delays`, `set_adapter`, `set_config` and `write_down_adapter` (see `SLOW`). Everything
//! else waits `standard_delay` (floor 48 hours). The floors are immutable.
//!
//! Why `set_config` and `set_adapter` are slow: queued together, `set_config(adapter_buffer_bps
//! = 0)` and `set_adapter(evil)` would let anyone push all pool cash into a malicious adapter,
//! and `set_config` alone can freeze exits through the coverage ratios or the cooldown.
//! `set_delays` is slow so a raised upgrade delay can't be cut back in less than itself.
//!
//! Self-administration (`set_delays`, `set_admin`, `upgrade` on the Timelock) is queued with
//! the Timelock as target and applied internally by `execute`: Soroban forbids a contract from
//! calling itself, and this keeps those changes behind the same delays. They have no public
//! entrypoints.
//!
//! The Timelock invokes the target directly, so the target's `admin.require_auth()` is met
//! by the invoking contract. No signature is needed at execution time.

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, symbol_short, Address,
    BytesN, ContractExecutable, Env, IntoVal, Symbol, TryFromVal, Val, Vec,
};

#[cfg(test)]
mod test;

pub const HOUR: u64 = 3_600;
pub const DAY: u64 = 86_400;
pub const MIN_STANDARD_DELAY: u64 = 48 * HOUR;
pub const MIN_UPGRADE_DELAY: u64 = 7 * DAY;
pub const MAX_DELAY: u64 = 30 * DAY;
/// A ready call can be executed for this long after its ETA, then it expires.
pub const GRACE_PERIOD: u64 = 14 * DAY;
/// Function names that wait `upgrade_delay` on any target (pre-deploy audit, finding 1).
pub const SLOW: [&str; 6] = [
    "upgrade",
    "set_admin",
    "set_delays",
    "set_adapter",
    "set_config",
    "write_down_adapter",
];
pub const MAX_ARGS: u32 = 16;

const INSTANCE_BUMP: u32 = 518_400;
const INSTANCE_THRESHOLD: u32 = INSTANCE_BUMP - 17_280;
const OP_BUMP: u32 = 1_036_800; // ~60 days: longer than the max delay plus grace
const OP_THRESHOLD: u32 = OP_BUMP - 17_280;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    InvalidConfig = 1,
    NotFound = 2,
    NotReady = 3,
    Expired = 4,
    TooManyArgs = 5,
    /// Self-call with an unknown function or malformed arguments.
    BadSelfCall = 6,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub admin: Address,
    pub standard_delay: u64,
    pub upgrade_delay: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Operation {
    pub target: Address,
    pub func: Symbol,
    pub args: Vec<Val>,
    pub eta: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
enum Key {
    Config,
    NextId,
    Op(u64),
}

#[contractevent(topics = ["tl_queued"])]
pub struct Queued {
    #[topic]
    pub id: u64,
    #[topic]
    pub target: Address,
    pub func: Symbol,
    pub eta: u64,
}
#[contractevent(topics = ["tl_executed"])]
pub struct Executed {
    #[topic]
    pub id: u64,
    #[topic]
    pub target: Address,
    pub func: Symbol,
}
#[contractevent(topics = ["tl_cancelled"])]
pub struct Cancelled {
    #[topic]
    pub id: u64,
}

#[contract]
pub struct Timelock;

fn bump(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_THRESHOLD, INSTANCE_BUMP);
}

fn cfg(env: &Env) -> Config {
    env.storage().instance().get(&Key::Config).unwrap()
}

fn validate(c: &Config) -> Result<(), Error> {
    if c.standard_delay < MIN_STANDARD_DELAY
        || c.standard_delay > MAX_DELAY
        || c.upgrade_delay < MIN_UPGRADE_DELAY
        || c.upgrade_delay > MAX_DELAY
        || c.upgrade_delay < c.standard_delay
    {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

fn arg<T: TryFromVal<Env, Val>>(env: &Env, args: &Vec<Val>, i: u32) -> Result<T, Error> {
    let v = args.get(i).ok_or(Error::BadSelfCall)?;
    T::try_from_val(env, &v).map_err(|_| Error::BadSelfCall)
}

/// Apply a queued call whose target is the Timelock itself.
fn apply_self(env: &Env, func: &Symbol, args: &Vec<Val>) -> Result<Val, Error> {
    let mut c = cfg(env);
    if *func == Symbol::new(env, "set_delays") && args.len() == 2 {
        c.standard_delay = arg(env, args, 0)?;
        c.upgrade_delay = arg(env, args, 1)?;
        validate(&c)?;
        env.storage().instance().set(&Key::Config, &c);
    } else if *func == Symbol::new(env, "set_admin") && args.len() == 1 {
        c.admin = arg(env, args, 0)?;
        env.storage().instance().set(&Key::Config, &c);
    } else if *func == symbol_short!("upgrade") && args.len() == 1 {
        let hash: BytesN<32> = arg(env, args, 0)?;
        env.deployer()
            .update_current_contract(ContractExecutable::Wasm(hash));
    } else {
        return Err(Error::BadSelfCall);
    }
    Ok(().into_val(env))
}

fn load(env: &Env, id: u64) -> Result<Operation, Error> {
    env.storage()
        .persistent()
        .get(&Key::Op(id))
        .ok_or(Error::NotFound)
}

#[contractimpl]
impl Timelock {
    pub fn __constructor(env: Env, config: Config) -> Result<(), Error> {
        validate(&config)?;
        env.storage().instance().set(&Key::Config, &config);
        bump(&env);
        Ok(())
    }

    /// Delay for a function name: names in `SLOW` → upgrade delay, anything else → standard.
    pub fn delay_for(env: Env, func: Symbol) -> u64 {
        let c = cfg(&env);
        if SLOW.iter().any(|n| func == Symbol::new(&env, n)) {
            c.upgrade_delay
        } else {
            c.standard_delay
        }
    }

    /// Admin: queue `target.func(args)`. Returns the operation id.
    pub fn queue(env: Env, target: Address, func: Symbol, args: Vec<Val>) -> Result<u64, Error> {
        cfg(&env).admin.require_auth();
        bump(&env);
        if args.len() > MAX_ARGS {
            return Err(Error::TooManyArgs);
        }
        let eta = env.ledger().timestamp() + Self::delay_for(env.clone(), func.clone());
        let id: u64 = env.storage().instance().get(&Key::NextId).unwrap_or(1);
        env.storage().instance().set(&Key::NextId, &(id + 1));
        let k = Key::Op(id);
        env.storage().persistent().set(
            &k,
            &Operation {
                target: target.clone(),
                func: func.clone(),
                args,
                eta,
            },
        );
        env.storage()
            .persistent()
            .extend_ttl(&k, OP_THRESHOLD, OP_BUMP);
        Queued {
            id,
            target,
            func,
            eta,
        }
        .publish(&env);
        Ok(id)
    }

    /// Anyone: run a ready operation. It is removed before the call, so it runs at most once.
    pub fn execute(env: Env, id: u64) -> Result<Val, Error> {
        bump(&env);
        let op = load(&env, id)?;
        let now = env.ledger().timestamp();
        if now < op.eta {
            return Err(Error::NotReady);
        }
        if now > op.eta + GRACE_PERIOD {
            return Err(Error::Expired);
        }
        env.storage().persistent().remove(&Key::Op(id));
        let out: Val = if op.target == env.current_contract_address() {
            apply_self(&env, &op.func, &op.args)?
        } else {
            env.invoke_contract(&op.target, &op.func, op.args)
        };
        Executed {
            id,
            target: op.target,
            func: op.func,
        }
        .publish(&env);
        Ok(out)
    }

    /// Admin: cancel a queued operation (including an expired one, to clean it up).
    pub fn cancel(env: Env, id: u64) -> Result<(), Error> {
        cfg(&env).admin.require_auth();
        bump(&env);
        load(&env, id)?;
        env.storage().persistent().remove(&Key::Op(id));
        Cancelled { id }.publish(&env);
        Ok(())
    }

    pub fn operation(env: Env, id: u64) -> Result<Operation, Error> {
        load(&env, id)
    }

    pub fn config(env: Env) -> Config {
        cfg(&env)
    }

    pub fn version(_env: Env) -> u32 {
        2
    }
}
