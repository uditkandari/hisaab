---
trigger: glob
globs: "crates/ledger-core/**/*.rs, **/*ledger*.rs, **/*simplify*.rs"
description: "Enforce compile-time memory safety, zero-float arithmetic, overflow-checked math, Hamilton rounding, and hybrid debt simplification invariants."
---
# Rust Financial Ledger & Algorithm Guardrails

1. **Compiler Lints**: Crate root MUST declare:
   `#![forbid(unsafe_code)]`
   `#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]`
2. **Overflow-Checked Arithmetic**: Every monetary addition, subtraction, multiplication, or negation MUST use `checked_add`, `checked_sub`, `checked_mul`, or `checked_neg` (with `i128`/`u128` intermediates in Hamilton division). Never use unchecked `+`/`-`/`*` on money.
3. **Deterministic Penny Allocation**: Use Hamilton's Largest Remainder Method with ascending `UserId` lexical tie-breaking. Write a property-based test (`proptest`) verifying `SUM(allocated_shares) == total_minor` across 10,000 random inputs.
4. **Hybrid Debt Simplifier**:
   - Dispatch to Exact `O(N * 2^N)` Element-Removal Bitmask DP when `N_nonzero <= 20`.
   - Dispatch to `O(N log N)` Two-Heap Greedy when `N_nonzero > 20` (prevents exponential CPU DoS).
   - Every solver test MUST assert exact net-balance conservation for every participant AND verify the 6-user counterexample (`[-10000, -6000, -5000, +7000, +3000, +11000]` -> Exact DP = 4 transfers vs. Greedy = 5 transfers).
