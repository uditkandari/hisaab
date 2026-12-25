# DOC-06: Reliability, Security, Failure-Handling & SRE Operations Runbook
*Failure-Mode Engineering, Canonical Lock Ordering, STRIDE Threat Model, PostgreSQL RLS, Supply-Chain Hardening, Expand-Contract Migrations & SLO Burn Alerts*

## 1. Distributed Failure-Mode Matrix & Engineering Trade-Offs

Enterprise systems are defined not by how they behave on the happy path, but by how gracefully they survive concurrent writes, network partitions, stale caches, and regional failovers. Table 1.1 catalogs the six highest-severity production failure modes in a Splitwise-class financial platform and their exact engineering mitigations.

| Failure Mode | Root Cause Mechanism | Deterministic Mitigation Strategy | Verification Test |
| --- | --- | --- | --- |
| PostgreSQL Deadlock (`40P01`) | Two concurrent group expenses lock overlapping `pairwise_balances` rows in opposite order (Coffman circular wait). | Canonical Lock Ordering: sort every transaction's target pair keys lexicographically by `(group_id, LEAST(u1,u2), GREATEST(u1,u2), ccy)` BEFORE any `SELECT ... FOR UPDATE` / `UPSERT`. | Concurrent 50-thread Tokio stress test on same 4-user group -> 0 deadlocks. |
| Cache Stampede (Thundering Herd) | Popular 30-person trip group cache key expires or invalidates; 30 clients simultaneously open app and hammer PG primary. | 1) Versioned cache keys (`group:bal:{id}:v{ver}`) warmed asynchronously by Kafka worker; 2) In-process Rust Singleflight coalescer (`tokio::sync::watch`) limits concurrent DB misses per key to 1. | k6 spike test (1,000 concurrent GETs on cold key) -> <= 1 DB query per pod. |
| Out-of-Order Cache Overwrite | Kafka worker A (processing `ledger_version=41`) stalls and overwrites Valkey AFTER worker B already wrote `ledger_version=42`. | Valkey Lua compare-and-swap (CAS) script: update `group:bal:{id}` ONLY IF `new_version > current_cached_version`. | Unit test simulating reversed event delivery -> higher version wins. |
| Multi-Currency FX Retro-Drift | Converting balances dynamically using live spot FX rates causes a $100 dinner from last month to mysteriously become $103.40 today. | Isolate balances strictly in original ISO-4217 currency buckets. Optional conversion freezes an immutable `fx_rate_micros` snapshot at transaction time in `ledger_transactions`. | FX update cron test -> historical balances remain bit-for-bit invariant. |
| Offline Mobile Sync Conflict | Alice edits expense offline (`v1 -> $120`); Bob edits online (`v1 -> $115`). Alice reconnects 3 hours later and replays stale mutation. | Offline mutation queue sends `Idempotency-Key` + `If-Match: "1"`. Server returns `409 Conflict` with latest `v2` snapshot; client displays side-by-side diff UI for explicit user resolution (never silent LWW overwrite). | Playwright / Flutter integration test simulating offline edit race. |
| Outbox / Kafka Poison Pill | Corrupt or schema-incompatible outbox event blocks Kafka consumer partition indefinitely, halting debt simplification for all groups on that partition. | Typed Rust deserialization + bounded exponential backoff (3 retries) -> route failing message to `ledger.events.dlq.v1` with trace context + page SRE immediately. | Chaos test injecting malformed JSON -> DLQ populated, healthy events flow. |

### 1.1 Concurrency Proof: Eliminating Deadlocks via Canonical Lock Ordering

By Coffman's Deadlock Theorem, a deadlock requires four simultaneous conditions: Mutual Exclusion, Hold-and-Wait, No Preemption, and Circular Wait. PostgreSQL row locks satisfy the first three by design. Enforcing a strict total mathematical order across all acquired row keys destroys Circular Wait—making deadlocks mathematically impossible regardless of concurrency.

![Figure 6.1: Unsafe Unordered Row Locking (PG 40P01 Deadlock) vs. Canonical Lexical Lock Ordering (Deadlock-Free)](diagrams/fig6_1_deadlock_lock_ordering.png)
*Figure 6.1: Unsafe Unordered Row Locking (PG 40P01 Deadlock) vs. Canonical Lexical Lock Ordering (Deadlock-Free)*

## 2. Defense-in-Depth Security Architecture & STRIDE Threat Model

![Figure 6.2: Five-Layer Defense-in-Depth Security Architecture (WAF -> OIDC -> Rust AuthZ -> PG RLS -> Supply Chain)](diagrams/fig6_2_security_defense_in_depth.png)
*Figure 6.2: Five-Layer Defense-in-Depth Security Architecture (WAF -> OIDC -> Rust AuthZ -> PG RLS -> Supply Chain)*

### 2.1 Formal STRIDE Threat Model

| STRIDE Threat | Concrete Attack Vector | Control & Architectural Enforcement |
| --- | --- | --- |
| Spoofing | Stolen session token or forged JWT attempting to post fake settlements. | Short-lived 15-min RS256/EdDSA JWTs from Keycloak, rotating refresh tokens with reuse detection, WebAuthn Passkeys, strict `aud`/`iss`/`exp` validation. |
| Tampering | Malicious client sends mismatched payer/share totals, negative amounts, or reuses an Idempotency-Key with a modified payload. | Rust `ValidatedLedgerTx` zero-sum check + PostgreSQL `DEFERRABLE` trigger + SHA-256 `request_hash` verification on `idempotency_keys` (`409` on mismatch). |
| Repudiation | User denies editing or deleting a $500 group expense. | Append-only `ledger_transactions` with immutable `actor_user_id`, UUIDv7 timestamp, OpenTelemetry `trace_id`, and `REVOKE UPDATE, DELETE` on application DB role. |
| Information Disclosure (BOLA / IDOR) | Authenticated attacker guesses or enumerates another group's UUID and calls `GET /v1/groups/{victim_gid}/balances`. | Dual-layer authorization: (1) Rust `GroupMembershipGuard` verifies active membership; (2) PostgreSQL `FORCE ROW LEVEL SECURITY` silently blocks any cross-tenant row read even if an engineer forgets a `WHERE` clause! |
| Denial of Service (DoS) | Attacker submits a 25-user group to trigger exponential Bitmask DP CPU exhaustion, or uploads 500MB fake receipts. | Strict `EXACT_DP_THRESHOLD = 20` fallback to O(N log N) Greedy; Envoy 1 MB JSON body limit; Valkey token-bucket rate limiter; S3 pre-signed URLs with signed `content-length-range <= 10MB`. |
| Elevation of Privilege | SQL injection or compromised worker attempting to modify schema or bypass RLS. | SQLx compile-time parameterized queries only (zero string concatenation); least-privilege DB role (`NOSUPERUSER NOBYPASSRLS`); non-root distroless scratch/Chainguard container. |

### 2.2 PostgreSQL Row-Level Security (RLS) Exact Policy DDL

> **AppSec Architecture Lesson: Why PostgreSQL RLS Defeats BOLA Permanently**: Broken Object Level Authorization (BOLA / OWASP API1:2023) is the #1 vulnerability in modern APIs because a single missing `AND group_id IN (...)` clause in any endpoint leaks another customer's financial data. By binding `SET LOCAL app.current_user_id = $1` inside every SQLx transaction and enabling `FORCE ROW LEVEL SECURITY`, PostgreSQL's query planner enforces tenant isolation at the storage engine boundary.

**migrations/0002_row_level_security.sql — PostgreSQL FORCE RLS Policies**
```sql
-- Migration: 0002_row_level_security.sql (Defense-in-Depth BOLA Protection)
ALTER TABLE expenses ENABLE ROW LEVEL SECURITY;
ALTER TABLE expenses FORCE ROW LEVEL SECURITY;

CREATE POLICY pol_expenses_member_access ON expenses
USING (
    (group_id IS NOT NULL AND EXISTS (
        SELECT 1 FROM group_members gm
        WHERE gm.group_id = expenses.group_id
          AND gm.user_id = NULLIF(current_setting('app.current_user_id', true), '')::UUID
          AND gm.left_at IS NULL
    ))
    OR
    (group_id IS NULL AND EXISTS (
        SELECT 1 FROM ledger_transactions lt
        JOIN ledger_entries le ON le.tx_id = lt.id
        WHERE lt.expense_id = expenses.id
          AND le.user_id = NULLIF(current_setting('app.current_user_id', true), '')::UUID
    ))
);

ALTER TABLE pairwise_balances ENABLE ROW LEVEL SECURITY;
ALTER TABLE pairwise_balances FORCE ROW LEVEL SECURITY;

CREATE POLICY pol_pairwise_participant_only ON pairwise_balances
USING (
    user_a = NULLIF(current_setting('app.current_user_id', true), '')::UUID
    OR user_b = NULLIF(current_setting('app.current_user_id', true), '')::UUID
    OR EXISTS (
        SELECT 1 FROM group_members gm
        WHERE gm.group_id = pairwise_balances.group_id
          AND gm.user_id = NULLIF(current_setting('app.current_user_id', true), '')::UUID
          AND gm.left_at IS NULL
    )
);
```

### 2.3 Rust Memory Safety & Open-Source Supply-Chain Hardening

- **Zero Unsafe Code Policy**: Workspace root enforces `#![forbid(unsafe_code)]` across all internal crates (`ledger-core`, `api-server`, `simplifier-worker`).
- **Automated Vulnerability & License Gates**: CI blocks every PR on `cargo audit --deny warnings` (RustSec CVE database) and `cargo deny check` (forbids GPL/AGPL copyleft contamination and unmaintained crates; allows MIT, Apache-2.0, BSD-2/3, ISC, Unicode-3.0).
- **Reproducible Builds & Signed Containers**: `Cargo.lock` committed and built with `--locked`; CycloneDX SBOM generated via `cargo cyclonedx`; distroless container images signed via Sigstore Cosign.

## 3. Zero-Downtime Expand-and-Contract Database Migrations

During rolling Kubernetes deployments, version `N` and version `N+1` pods run simultaneously. Dropping or renaming a column in a single migration immediately crashes running `N` pods and takes exclusive `ACCESS EXCLUSIVE` locks that stall live financial writes. Every schema evolution MUST follow the 4-step Expand-and-Contract protocol:

| Phase | Schema Action | Application Deployment | Lock & Rollback Safety |
| --- | --- | --- | --- |
| 1. Expand | Add new nullable column or table; create indexes strictly with `CREATE INDEX CONCURRENTLY` (outside tx block). | Deploy code that dual-writes old + new columns, reads old column. | Zero table lock; 100% instant rollback safe. |
| 2. Backfill | Throttled batched worker backfills historical rows (5,000 rows/batch, 100ms sleep) to avoid WAL replication lag. | Verify row parity (`COUNT(*) WHERE new_col IS NULL == 0`). | Zero production latency impact. |
| 3. Switch Read | Add `CHECK (new_col IS NOT NULL) NOT VALID`, then `VALIDATE CONSTRAINT` (takes only `SHARE UPDATE EXCLUSIVE` lock). | Deploy code reading new column; keep writing old column for 1 release. | Instant rollback by reverting read flag. |
| 4. Contract | After 1 full release cycle with zero errors, drop old column/triggers in clean final migration. | Remove legacy dual-write code paths. | Clean schema; zero downtime achieved. |

## 4. SRE Observability: SLIs, SLOs & Multi-Window Burn-Rate Alerts

Following Google SRE Workbook best practices, alert ONLY on symptoms that consume user-facing error budgets (multi-window, multi-burn-rate alerts) rather than noisy static CPU thresholds.

| SLI / Metric | Target SLO | Alert Trigger (Fast / Slow Burn) | Immediate On-Call Runbook Action |
| --- | --- | --- | --- |
| API Availability (`2xx/3xx/4xx` vs `5xx`) | 99.95% / 30d (Error Budget = 21.6 min/mo) | Page (P1): 14.4× burn over 1h & 5m (2% budget burned in 1h). | Check Envoy 5xx split -> verify PG primary health & PgBouncer pool saturation -> auto-rollback canary if triggered within 15m of deploy. |
| Write Latency (`POST /v1/expenses`) | p50 <= 45ms, p99 <= 200ms | Page (P1): p99 > 350ms for 10m; Ticket (P2): p99 > 200ms for 1h. | Inspect `pg_stat_activity` for lock waits (`wait_event_type='Lock'`), check WAL sync standby RTT, verify no missing index scan. |
| Read Latency (`GET /balances`) | p50 <= 15ms, p99 <= 80ms | Ticket (P2): Valkey hit ratio < 90% for 15m OR p99 > 120ms. | Check Valkey memory eviction (`evicted_keys`), inspect Singleflight collapse metrics, verify read replica lag < 100ms. |
| Zero-Sum Ledger Integrity | 100.000% (0 violations ever) | Immediate P0 Page on ANY `LEDGER_ZERO_SUM_VIOLATION` log or nightly reconciliation residual != 0. | Halt write traffic via maintenance flag, preserve WAL/audit snapshot, execute forensic ledger audit query. |
| Kafka Consumer / Outbox Lag | Debt recompute p99 <= 500ms | Page (P1): Outbox unpublished age > 30s OR Kafka lag > 10,000 msgs. | Scale `simplifier-worker` pods via KEDA, inspect DLQ for poison pills, verify Outbox Relay heartbeat. |
