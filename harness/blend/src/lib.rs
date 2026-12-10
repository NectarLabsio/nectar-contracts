//! Test-only crate: NectarPool, BlendSupplyAdapter and BlendLiquidationExecutor against the
//! real Blend v2.0.0 WASM and two Blend v2 forks running their mainnet pool WASM, Templar Precept
//! and BLNT V3 (see `wasm/PROVENANCE.md`).
#![no_std]
// Blend writes 7-decimal fixed-point values as `0_7500000` (= 0.75); kept to match its fixture.
#![allow(clippy::zero_prefixed_literal, clippy::inconsistent_digit_grouping)]
// `contractimport!` generates clients for Blend's 8-argument entrypoints (e.g. pool_factory.deploy).
#![allow(clippy::too_many_arguments)]

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod blend;
#[cfg(test)]
mod tests;
