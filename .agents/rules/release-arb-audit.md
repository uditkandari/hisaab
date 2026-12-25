---
trigger: manual
description: "Principal-Level Architecture Review Board (ARB) pre-release security, consistency, and operational readiness audit checklist. Invoke explicitly via @release-arb-audit."
---
# Manual ARB Pre-Release Audit Gate (@release-arb-audit)

Execute and report PASS/FAIL with command output evidence for EVERY item below:
1. **Static & Memory Safety**: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass with 0 warnings; grep confirms zero `unsafe {` blocks in `crates/`.
2. **Supply-Chain & Licenses**: `cargo audit --deny warnings` and `cargo deny check` report 0 critical/high CVEs and 0 forbidden licenses.
3. **Mathematical Invariants**: All `proptest` financial conservation tests and Exact Bitmask DP vs. Greedy unit tests pass (`cargo test --workspace`).
4. **Concurrency & Deadlock Proof**: Concurrent 50-task group expense integration test finishes with 0 PostgreSQL `40P01` deadlock errors.
5. **BOLA & RLS Penetration Proof**: Automated integration test proves User B (non-member) receives `403` / 0 rows when querying User A's group expenses and `pairwise_balances`.
6. **OCC & Idempotency Proof**: Duplicate `Idempotency-Key` returns cached `201`; stale `If-Match` version returns `409 Conflict` without modifying `ledger_entries`.
7. **Observability & Migrations**: `/healthz` and `/readyz` endpoints return `200`, Prometheus `/metrics` exposes RED latency histograms, and all SQL migrations follow Expand-and-Contract.
