# Project Constitution — Clean-Room Financial Ledger (Rust + Open-Source Stack)

## 1. Architecture & Stack Mandate
- **Core Backend & Domain Engine**: Rust (Edition 2024), Axum, Tokio, SQLx (compile-time checked queries), Tower, Tracing/OpenTelemetry.
- **100% Free Open-Source Infrastructure**: PostgreSQL 17 (Primary + RLS), Valkey 8 (Cache), Apache Kafka (KRaft), MinIO (S3 receipts), Keycloak (OIDC).
- **Modular Monolith Boundaries**: Strictly respect Cargo workspace crate boundaries (`crates/ledger-core`, `crates/api-server`, `crates/simplifier-worker`). `ledger-core` MUST remain pure domain logic with zero database/HTTP/async dependencies.

## 2. Non-Negotiable Financial & Concurrency Invariants
1. **ZERO FLOATING-POINT MONEY**: Never use `f32`, `f64`, SQL `FLOAT`, or `DOUBLE PRECISION` for monetary values or FX rates. Always store money as `i64` / `BIGINT` minor units (`*_minor`) with ISO-4217 `currency_code CHAR(3)` and `minor_exponent SMALLINT` (0, 2, or 3).
2. **ZERO-SUM CONSERVATION**: Every ledger transaction MUST satisfy `SUM(amount_minor) == 0`. Construct transactions exclusively via `ledger_core::ValidatedLedgerTx::try_new(...)`.
3. **APPEND-ONLY IMMUTABILITY**: Never `UPDATE` or `DELETE` rows in `ledger_transactions` or `ledger_entries`. Edits append compensating reversal + new entries; deletes set `expenses.deleted_at` and append negating entries.
4. **CANONICAL LOCK ORDERING**: Before updating multiple rows in `pairwise_balances`, ALWAYS sort lock keys lexicographically by `(group_id, LEAST(user_a, user_b), GREATEST(user_a, user_b), currency_code)` to prevent PostgreSQL deadlocks (`40P01`).
5. **NO DUAL WRITES**: Never publish to Kafka directly from an HTTP handler. Always insert into `outbox_events` inside the SAME PostgreSQL ACID transaction as the ledger mutation.
6. **DUAL-LAYER BOLA PROTECTION**: Every database transaction handling user data MUST execute `SELECT set_config('app.current_user_id', $1, true)` immediately after `BEGIN` in addition to explicit Rust membership checks.
7. **MEMORY & PANIC SAFETY**: `#![forbid(unsafe_code)]` across all internal crates. Never use `.unwrap()` or `.expect()` in production library/handler code—propagate typed errors via `thiserror`.

## 3. Mandatory Verification Discipline
Before declaring ANY phase or task complete, you MUST run and pass:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`
4. When touching migrations: `sqlx migrate run` against local PostgreSQL 17 and verify zero-sum trigger + RLS tests pass.
5. When touching dependencies or before release: `cargo audit --deny warnings && cargo deny check`.

## 4. Authoritative Reference Specifications
Consult `@docs/01_Master_Enterprise_SDLC_IDP_and_Universal_Reverse_Engineering_SOP.md` through `@docs/06_Reliability_Security_Failure_Handling_and_SRE_Runbook.md` as the Single Source of Truth. Do not invent ad-hoc schema columns or break API contracts defined in `@docs/05_Low_Level_Design_PG_Schema_REST_API_and_Sequences.md`.
