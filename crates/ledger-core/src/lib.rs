//! Pure domain engine for the financial ledger and debt simplification.
//!
//! This crate intentionally has zero database, HTTP, or async runtime
//! dependencies so it compiles identically for server, mobile FFI, and WASM.

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]
