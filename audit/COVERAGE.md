# Test coverage

Measured with `cargo llvm-cov` (llvm-tools from Rust 1.97.1) over the whole test suite: unit tests, 7 property tests, the stateful fuzz (12 seeds × 120 steps), and the real-Blend harness. Test files (`test.rs`, `props.rs`) and the harness crate are excluded from the denominators.

**Total: 95.4% of lines, 93.8% of regions.**

| File | Regions | Region coverage | Lines | Line coverage |
|---|---|---|---|---|
| nectar-pool/src/adapter.rs | 311 | 97.1% | 145 | 98.6% |
| nectar-pool/src/math.rs | 327 | 96.6% | 156 | 98.7% |
| nectar-pool/src/income.rs | 321 | 96.0% | 198 | 98.5% |
| nectar-pool/src/lines.rs | 545 | 93.0% | 331 | 97.0% |
| nectar-pool/src/lib.rs | 1,021 | 94.8% | 549 | 96.7% |
| nectar-pool/src/storage.rs | 148 | 96.6% | 110 | 95.5% |
| nectar-pool/src/oracle.rs | 170 | 92.9% | 98 | 93.9% |
| operator-registry/src/lib.rs | 427 | 94.2% | 280 | 95.4% |
| timelock/src/lib.rs | 231 | 90.5% | 129 | 92.3% |
| blend-supply-adapter/src/lib.rs | 309 | 92.2% | 187 | 92.5% |
| blend-supply-adapter/src/blend.rs | 27 | 74.1% | 19 | 73.7% |
| blend-liquidation-executor/src/lib.rs | 366 | 90.2% | 220 | 90.9% |
| blend-liquidation-executor/src/ext.rs | 4 | 0.0% | 4 | 0.0% |
| **Total** | **4,207** | **93.8%** | **2,426** | **95.4%** |

## What the uncovered parts are

- **`ext.rs` (0%) and most of `blend.rs`:** `#[contractclient]` interface declarations and `#[contracttype]` mirrors of Blend, Soroswap and Reflector types. These are client stubs generated for cross-contract calls. The real calls are covered through the mocks and the real-Blend harness. They contain no logic of ours.
- **The 50 "missed functions" in total:** mostly generated `Debug` / `Clone` / spec functions from `#[contracttype]` and `#[contracterror]`, plus `version()` getters.
- **Remaining uncovered regions in the logic files:** error arms for `MathOverflow` on values that can't be reached with realistic token supplies (checked arithmetic returning an error), and the `None` arms of storage reads for keys the constructor always writes.

## Reproducing

```bash
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov --locked
cargo llvm-cov --workspace --ignore-filename-regex '(test|props)\.rs$|harness/' --summary-only
cargo llvm-cov --workspace --ignore-filename-regex '(test|props)\.rs$|harness/' --html   # browsable report in target/llvm-cov/html
```
