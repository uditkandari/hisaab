//! Pure domain engine for the financial ledger and debt simplification.
//!
//! This crate intentionally has zero database, HTTP, or async runtime
//! dependencies so it compiles identically for server, mobile FFI, and WASM.

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

pub mod ledger;
pub mod simplify;

pub use ledger::{
    CurrencyCode, LedgerError, LedgerPosting, UserId, ValidatedLedgerTx,
    allocate_hamilton_weighted, build_expense_tx,
};
pub use simplify::{
    EXACT_DP_THRESHOLD, SimplificationResult, SolverAlgorithm, Transfer, simplify_debts,
};
