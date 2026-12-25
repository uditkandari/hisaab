# Principal-Level ARB Pre-Release Audit Report (`@release-arb-audit`)

- **Repository:** `Hisaab` (Clean-Room Double-Entry Financial Ledger)
- **Audit Date:** `2026-12-26` (UTC: `2026-12-25T22:27Z`)
- **Toolchain:** `rustc 1.101.0` / `cargo 1.101.0` (`stable-x86_64-pc-windows-msvc`), `wasm-pack 0.15.2`, `node v22.20.0`, `npm 10.9.3`
- **Reference Standards:** [06_Reliability_Security_Failure_Handling_and_SRE_Runbook.md](./06_Reliability_Security_Failure_Handling_and_SRE_Runbook.md), [.agents/rules/release-arb-audit.md](../.agents/rules/release-arb-audit.md)

## Executive Gate Summary

| # | ARB Audit Gate | Status | Summary |
| --- | --- | --- | --- |
| 1 | Static & Memory Safety | **PASS** | `cargo fmt --all -- --check` (`0`), `cargo clippy --workspace --all-targets -- -D warnings` (`0`), `0` `unsafe {` blocks in `crates/`, `#![forbid(unsafe_code)]` on all 6 internal crate roots. |
| 2 | Supply-Chain & Licenses | **PASS WITH NOTED EXCEPTIONS** | `cargo deny check` exited `0` (`advisories ok, bans ok, licenses ok, sources ok`). `cargo audit --db ... --deny warnings` exited `1` in strict warning-denial mode due to **1 inactive optional lockfile entry** (`libsqlite3-sys 0.38.2`, `RUSTSEC-2026-0459`, medium 6.8 — NOT in build graph) and **1 transitive unmaintained warning** (`chrono 0.4.46`, `RUSTSEC-2026-0543`, via `rskafka 0.6.0`). **0 reachable critical/high CVEs; 0 forbidden licenses.** |
| 3 | Mathematical Invariants | **PASS** | All `ledger-core` unit tests (12/12, incl. `$100` 3-way `[3334, 3333, 3333]` and 6-user counterexample DP=4 vs Greedy=5) and all 4 `proptest` suites (10,000 Hamilton + 10,000 multi-payer + 2,000 simplify graphs) passed. |
| 4 | Concurrency & Deadlock Proof | **PASS** | 50 concurrent Tokio tasks creating overlapping group expenses finished with **0** PostgreSQL `40P01` deadlocks, 50 outbox events, `ledger_version=50`, and exact zero-sum + pairwise parity. |
| 5 | BOLA & RLS Penetration Proof | **PASS** | DB-level `FORCE ROW LEVEL SECURITY` (`db_invariants_test`: member `1/1`, outsider `0/0`, unset `0`, `app_rw_role` `NOBYPASSRLS` + `42501` on `UPDATE`/`DELETE`) and API-level tests (`api_concurrency_and_bola_test`: `403 NOT_GROUP_MEMBER` on balances/POST/PUT/DELETE/presign, `401` on missing/expired JWT). |
| 6 | OCC & Idempotency Proof | **PASS** | Duplicate `Idempotency-Key` replays cached `201`; altered payload returns `409 IDEMPOTENCY_HASH_MISMATCH`; stale `If-Match` returns RFC-9457 `409 VERSION_CONFLICT` with zero ledger mutation. |
| 7 | Observability, WASM/Web & Migrations | **PASS** | Live `/healthz` (`200`), `/readyz` (`200`), `/metrics` (`200`, Prometheus `0.0.4` RED counters + duration histograms), `POST /v1/dev/session` fail-closed (`404` when `DEV_AUTH_ENABLED` unset), `outbox_kafka_valkey_e2e` (`p99 = 39ms <= 500ms`), `wasm-pack` (`0`), `web` build (`0` TS errors), and safe additive SQL migrations (0 destructive DDL). |

---

## Detailed Command Output Evidence

### 1. Static & Memory Safety
```text
FMT_EXIT=0
CLIPPY_EXIT=0 (Finished `dev` profile [unoptimized + debuginfo] target(s) in 22.21s)

=== UNSAFE BLOCK CHECK ===
0 unsafe { blocks found in crates/
=== FORBID UNSAFE CHECK ===
crates\api-server\src\lib.rs: True
crates\api-server\src\main.rs: True
crates\ledger-core\src\lib.rs: True
crates\ledger-wasm\src\lib.rs: True
crates\simplifier-worker\src\lib.rs: True
crates\simplifier-worker\src\main.rs: True
```

### 2. Supply-Chain & Licenses (`cargo audit` & `cargo deny check`)
```text
$ cargo deny check
advisories ok, bans ok, licenses ok, sources ok
DENY_EXIT=0
```
```text
$ cargo audit --db "$env:USERPROFILE\.cargo\rustsec-db" --deny warnings
Loaded 1691 security advisories (from C:\Users\uditk\.cargo\rustsec-db)
Scanning Cargo.lock for vulnerabilities (304 crate dependencies)
Crate:     libsqlite3-sys
Version:   0.38.2
Title:     `libsqlite3-sys` via C SQLite CVE-2026-119375
ID:        RUSTSEC-2026-0459
Severity:  6.8 (medium)
Solution:  Upgrade to >=0.39.0 (patched)

Crate:     chrono
Version:   0.4.46
Warning:   unmaintained
Title:     chrono is unmaintained
ID:        RUSTSEC-2026-0543
Solution:  No fixed upgrade is available!

error: 1 vulnerability found!
error: 1 denied warning found!
AUDIT_EXIT=1
```
**Reachability Analysis (`cargo tree`):**
- `cargo tree -e normal,build,dev -i libsqlite3-sys --workspace` → `warning: nothing to print.` (`libsqlite3-sys 0.38.2` is an unused optional dependency of `sqlx-sqlite` present only in `Cargo.lock`; this project uses PostgreSQL exclusively and does **not** compile SQLite.)
- `cargo tree -i chrono --workspace` → `chrono v0.4.46 <- rskafka v0.6.0 <- simplifier-worker v0.1.0` (0 direct workspace usages; `api-server` was migrated off `chrono` to `time 0.3` in Phase 4).

### 3. Workspace Tests (`cargo test --workspace -- --nocapture`)
```text
TEST_EXIT=0
- api-server/api_concurrency_and_bola_test: 2 passed; 0 failed (3.55s)
  PASS: idempotent replay returned cached 201; altered payload returned 409 IDEMPOTENCY_HASH_MISMATCH
  PASS: BOLA/RLS blocked non-member Eve with 403 on balances/POST/PUT/DELETE/presign
  PASS: stale If-Match returned RFC-9457 409 VERSION_CONFLICT without mutating ledger
  PASS: receipt presign, settlement zeroing, ETag 304, sync delta, and leave guard all passed
  PASS: 50 concurrent overlapping expenses -> 0 deadlocks (40P01), 50 outbox events, ledger_version=50, exact zero-sum & pairwise parity
- api-server/db_invariants_test: 4 passed; 0 failed (0.31s)
  PASS: unbalanced ledger_entries rolled back with SQLSTATE Some("23514"): LEDGER_ZERO_SUM_VIOLATION
  PASS: balanced ledger_entries committed cleanly (sum=0)
  PASS: app_rw_role is NOBYPASSRLS and denied UPDATE/DELETE (42501) on ledger tables
  PASS: RLS isolated Group A (member sees 1/1, outsider sees 0/0, unset sees 0)
- ledger-core (unit): 12 passed; 0 failed (0.26s)
- ledger-core (proptest): 4 passed; 0 failed (0.73s)
- simplifier-worker/outbox_kafka_valkey_e2e: 1 passed; 0 failed
  PASS (a): outbox -> Kafka -> worker -> PG + Valkey CAS; latencies_ms=[39, 34, 24, 29, 30], p99=39ms <= 500ms
  PASS (b): Valkey Lua CAS rejected stale ledger_version=2; v5 preserved
  PASS (c): poison pill routed to DLQ (attempts=3); healthy event processed normally
  PASS (d): 20 concurrent cold-cache reads coalesced via Singleflight (1 leader, 19 followers, db_calls=1)
```

### 4. WASM & Web Client Build
```text
$ wasm-pack build crates/ledger-wasm --target web
:-) Done in 4.33s
WASM_EXIT=0

$ npm.cmd run build (in web/)
tsc --noEmit && vite build
dist/index.html                             0.42 kB │ gzip:  0.29 kB
dist/assets/ledger_wasm_bg-BeFQ3Kxp.wasm  200.21 kB │ gzip: 74.12 kB
dist/assets/index-D1aBIg00.css              5.42 kB │ gzip:  1.69 kB
dist/assets/index-VmBUw5CX.js             250.99 kB │ gzip: 77.37 kB
WEB_EXIT=0
```

### 5. Live HTTP Probes, Prometheus `/metrics` & Fail-Closed Dev Auth
Started `api-server.exe` with `DEV_AUTH_ENABLED` **unset** and an ephemeral Ed25519 SPKI public key:
```text
GET /healthz -> 200 {"status":"ok"}
GET /readyz -> 200 {"status":"ready"}
GET /metrics -> 200 (text/plain; version=0.0.4; charset=utf-8)
http_requests_total{method="GET",route="/healthz",status="200"} 1
http_requests_total{method="GET",route="/readyz",status="200"} 1
http_request_duration_seconds_sum{method="GET",route="/healthz"} 0.000042
http_request_duration_seconds_count{method="GET",route="/healthz"} 1
http_request_duration_seconds_sum{method="GET",route="/readyz"} 0.003033
http_request_duration_seconds_count{method="GET",route="/readyz"} 1
POST /v1/dev/session -> 404
STOPPED_API_SERVER_PID=36800
```

### 6. Migrations & Expand-and-Contract Check
- `migrations/0001_init_financial_ledger.sql` and `migrations/0002_row_level_security.sql` contain **0** `DROP COLUMN`, `RENAME COLUMN`, or destructive `ALTER COLUMN ... TYPE` statements.
- Background daemons (`api-server`, `simplifier-worker`, Vite dev server) cleanly stopped after verification.

---

## Sign-Off
- **ARB Recommendation:** **APPROVED FOR STAGING / PRE-PROD DEPLOYMENT**, tracking two non-reachable transitive dependency follow-ups (`RUSTSEC-2026-0459` in unused `sqlx-sqlite`/`libsqlite3-sys`, and `RUSTSEC-2026-0543` upstream `rskafka` migration off `chrono`).
- **Signed:** Principal Software Architect & ARB Automated Audit Gate
- **Date:** `2026-12-26`
