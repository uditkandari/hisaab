# DOC-02: Reference Teardown (Splitwise) — Competitive Analysis, BRD & PRD
*Applying Document 1 Verbatim: Functional Specifications, Quantitative NFRs, CAP Consistency Model & Verified 5-Year Capacity Estimations*

## 1. Executive Teardown & Competitive Positioning (BRD)

Applying Stages 1–3 of Document 1 verbatim, this document reverse-engineers Splitwise—the category-leading social expense-sharing ledger—into an implementation-ready Business Requirements Document (BRD) and Product Requirements Document (PRD). Splitwise solves a deceptively difficult socio-financial coordination problem: allowing arbitrary, overlapping social graphs (roommates, trips, couples, coworkers) to record multi-payer, multi-currency shared expenses offline or online while maintaining an auditable, zero-discrepancy ledger and minimizing the number of real-world settlement transfers.

### 1.1 Competitive Landscape & Clean-Room Differentiation

| Capability Dimension | Splitwise (Incumbent) | Tricount / Settle Up | Venmo / UPI Split | Our Clean-Room Rust Replica |
| --- | --- | --- | --- | --- |
| Multi-Payer & Complex Splits | Full (Equal, Exact, %, Shares, Adjustment) | Basic equal & weighted | Single-payer request only | Full + deterministic Hamilton remainder allocation |
| Debt Simplification | Graph simplification toggle per group | Basic greedy netting | None (pairwise only) | Hybrid Exact Bitmask DP (N<=20) + Two-Heap Greedy (N>20) + Optional Strict Edge-Preserving Mode |
| Multi-Currency & FX | Pro-tier conversion + multi-currency balances | Auto-convert to 1 base | Single domestic currency | Native multi-currency ledger buckets + immutable FX rate snapshots (zero retro-drift) |
| Offline-First Sync | Supported (occasional sync conflicts) | Good offline-first | Online only | SQLite WAL mutation queue + Idempotency-Key + OCC 409 diff merge |
| Auditability & Immutability | Activity feed + undelete | Limited history | Payment log only | Append-only double-entry ledger + compensating revision deltas + PG RLS |
| Monetization Friction | Strict free daily expense caps & paywalls | Ad-supported / Pro | Payment rails fees | Open-source self-hostable core; optional SaaS Pro (OCR, FX sync, exports) |

### 1.2 Business Objectives & Unit Economics (BRD)

- **Primary Value Metric (North Star)**: Weekly Active Settling Groups (WASG) — groups recording >= 2 expenses or >= 1 settlement per week with 0.00% balance discrepancy.
- **Zero-Cost Core Infrastructure Efficiency**: By running a memory-safe Rust modular monolith over open-source PostgreSQL 17, Valkey 8, and Kafka, compute cost per 1M monthly active users targets < $0.004/MAU/month (~60–75% lower CPU/RAM footprint than equivalent JVM/Node.js fleets).
- **Clean-Room Legal Boundary**: Zero proprietary code, zero trademarked names/logos, and independently designed UX flows, API schemas, and Rust algorithms.

## 2. Functional Requirements Specification (PRD)

![Figure 2.1: Splitwise Bounded Context Map & Verified Quantitative Latency/Capacity SLOs](diagrams/fig2_1_splitwise_domain_and_capacity.png)
*Figure 2.1: Splitwise Bounded Context Map & Verified Quantitative Latency/Capacity SLOs*

### 2.1 Bounded Context Functional Matrix

| FR ID | Bounded Context | Requirement Specification | Acceptance Criteria & Edge Cases |
| --- | --- | --- | --- |
| FR-01 | Identity & Ghost Users | Users register via OIDC/email/phone. Any user can add an unregistered friend ('Ghost User') to an expense using email/phone; when that person later signs up and verifies that identifier, their Ghost account atomically merges into the real user ID. | Ghost users cannot log in; merge re-points FKs or links identity without mutating historical ledger_entries; duplicate invites deduplicate by normalized CITEXT email / E.164 phone hash. |
| FR-02 | Social Graph & Groups | Support both 1:1 non-group expenses (`group_id IS NULL`) and N-member Groups (Trip, Home, Couple, Other) with per-group `simplify_debts` boolean toggle and default ISO-4217 currency. | Members with non-zero balance in a group CANNOT leave or be removed until their net balance across all currencies in that group equals 0. |
| FR-03 | Multi-Payer, Multi-Mode Expenses | Record an expense paid by 1..K payers and split across 1..M participants using 5 modes: EQUAL, EXACT, PERCENTAGE (basis points, sum=10,000), SHARES (integer weights), and ADJUSTMENT (+/- fixed offsets before equal remainder). | All amounts in integer minor units. Sum of payer credits MUST equal `total_minor`; sum of participant shares MUST equal `total_minor`; Hamilton Largest Remainder distributes leftover pennies deterministically. |
| FR-04 | Multi-Currency Isolation | Users may log expenses in any ISO-4217 currency (including 0-decimal JPY/KRW, 2-decimal USD/EUR/INR, 3-decimal KWD/BHD). Optional 'Convert to Group Currency' freezes an immutable FX rate snapshot (`fx_rate_micros`) at transaction time. | Balances are strictly isolated per currency bucket unless explicitly converted; daily FX market fluctuations NEVER silently rewrite historical debts. |
| FR-05 | Immutable Edits & Soft Deletes | Authorized group/expense participants can edit or delete an expense. Deletions are soft (`deleted_at`); edits increment `version` (OCC) and preserve full before/after diffs. | Underlying `ledger_entries` are NEVER updated or deleted; edits append compensating reversal + new entries; soft-delete appends exact negating entries and supports 'Undelete'. |
| FR-06 | Settlements ('Settle Up') | Record a payment from Debtor -> Creditor (within a group or across all shared balances) via Cash/Manual record or deep-link to external rails (UPI/Venmo/SEPA/PayPal). | Modeled as a first-class zero-sum `SETTLEMENT` ledger transaction (`+amount` to debtor, `-amount` to creditor). Partial settlements and overpayments (flipping debt direction) are supported cleanly. |
| FR-07 | Graph Debt Simplification | When `group.simplify_debts = true`, compute minimum-transfer settlement plan per currency preserving exact net balances for every member. | Runs asynchronously via Kafka worker (< 500ms p99) and synchronously on fallback; uses Exact Bitmask DP for N<=20 non-zero participants and Two-Heap Greedy for N>20. |
| FR-08 | Audit Feed & Receipt OCR | Chronological, filterable activity log of all creates, edits, comments, deletes, and settlements; optional receipt photo attachment uploaded directly to S3/MinIO via pre-signed URL with async OCR line-item extraction. | Receipt bytes never traverse the API server; pre-signed PUT URL expires in 300s with strict MIME (`image/jpeg,png,webp`) and `Content-Length <= 10MB` enforcement. |

## 3. Quantitative Non-Functional Requirements (NFRs)

> **CS Architecture Lesson: Applying CAP & PACELC to a Financial Social App**: Naive designs treat an entire app as either 'CP' or 'AP'. Enterprise architects apply CAP per bounded context: (1) The Financial Ledger & Pairwise Balances MUST be CP/PC-EC (Strong ACID Consistency via PostgreSQL Serializable/Read-Committed + row locks + synchronous standby) because losing an expense or violating zero-sum destroys user trust. (2) Simplified Debt Graphs, Activity Feeds, OCR, and Push Notifications are AP/PA-EL (Eventually Consistent via Transactional Outbox + Kafka + Valkey) because a 200ms recomputation lag is invisible to humans and decouples heavy graph computation from the write critical path.

| NFR Category | Target Metric / Requirement | Enforcement Mechanism |
| --- | --- | --- |
| Consistency (Ledger Writes) | Strict ACID, Zero-Sum Conservation, Read-Your-Own-Writes for actor | PostgreSQL 17 Primary, `DEFERRABLE` zero-sum trigger, Rust type-state domain validation, canonical lock order |
| Consistency (Debt Graph / Feed) | Eventual Consistency <= 500 ms p99; monotonically versioned (`ledger_version`) | Transactional Outbox -> Kafka (partitioned by `group_id`) -> Idempotent Worker -> Versioned Valkey write |
| Monetary Arithmetic Precision | Zero floating-point error (100% exact minor-unit integer math) | Rust `i64` + SQL `BIGINT` minor units + ISO-4217 `minor_unit_exponent` (0/2/3); `f32`/`f64` banned via Clippy lint |
| Availability SLO | 99.95% monthly uptime (max 21.60 min unplanned downtime / 30 days) | Multi-AZ K8s pods (min 4 replicas), PgBouncer + HA Patroni/CloudNativePG sync standby, Envoy circuit breakers |
| Durability & Disaster Recovery | RPO = 0 (zero committed ledger loss), RTO <= 5 minutes | PostgreSQL `synchronous_commit = on` to AZ-2 standby + continuous WAL archiving to S3 (PITR 35 days) |
| Latency Budgets (SLOs) | Write p50 <= 45ms, p99 <= 200ms; Read p50 <= 15ms (Valkey), p99 <= 80ms (PG Replica) | Compiled native Rust (zero GC pauses), composite covering indexes, Valkey cache-aside + Singleflight coalescing |
| Idempotency & Offline Safety | 100% safe client retries for >= 24 hours on flaky mobile networks | Mandatory `Idempotency-Key` (UUIDv4/v7) stored in `idempotency_keys` with SHA-256 request body hash check |
| Security & Isolation | Zero cross-group data leaks (BOLA/IDOR immune), zero critical CVEs | Dual authorization: Rust `GroupMembershipGuard` + PostgreSQL `FORCE ROW LEVEL SECURITY` + `cargo-audit` |

## 4. Verified Back-of-the-Envelope Capacity Estimations

Every storage, bandwidth, and compute dimension below is mathematically verified from first principles to drive HLD infrastructure sizing (Document 4) and PostgreSQL partitioning choices (Document 5).

### 4.1 Traffic & QPS Assumptions and Verified Derivations

| Parameter / Metric | Formula / Basis | Verified Value | Design Headroom Target |
| --- | --- | --- | --- |
| Total Registered Users | Mature global Splitwise scale | 50,000,000 (50M) | 100M (UUIDv7 128-bit space) |
| Monthly Active Users (MAU) | 30% of registered base | 15,000,000 (15M) | 30M |
| Daily Active Users (DAU) | 16.67% DAU/MAU stickiness | 2,500,000 (2.5M) | 5M |
| New Expenses / Day | 2.5M DAU × 1.2 expenses/DAU/day | 3,000,000 / day | 10M / day |
| Ledger Entries / Day | 3M expenses × 4 avg participants | 12,000,000 / day | 40M / day |
| Read Requests / Day | 20:1 Read:Write ratio (balances/feed) | 60,000,000 / day | 200M / day |
| Average Write QPS | 3,000,000 / 86,400 sec | 34.72 writes/sec (~35) | 1,000 writes/sec |
| Peak Write QPS (5× Surge) | 34.72 × 5 (Fri/Sat dinner & holidays) | 173.61 writes/sec (~175) | 1,000 writes/sec (5.7× safety) |
| Average Read QPS | 60,000,000 / 86,400 sec | 694.44 reads/sec (~695) | 15,000 reads/sec |
| Peak Read QPS (5× Surge) | 694.44 × 5 | 3,472.22 reads/sec (~3,500) | 15,000 reads/sec (>=95% Valkey hit) |

### 4.2 Five-Year Storage, Cache RAM & Network Bandwidth Model

| Storage / Resource Tier | Row / Object Sizing Formula | Daily Growth | 5-Year Total (1,825 Days) |
| --- | --- | --- | --- |
| `expenses` Table (+ B-Tree Indexes) | 3M rows/day × 600 B (320B tuple + 280B idx) | 1.80 GB / day | 3.285 TB |
| `ledger_entries` (+ Composite Indexes) | 12M rows/day × 160 B (append-only) | 1.92 GB / day | 3.504 TB |
| `audit_logs` (+ Metadata) | 3M events/day × 250 B | 0.75 GB / day | 1.369 TB |
| Hot Relational Subtotal (Raw) | Sum of primary relational tables | 4.47 GB / day | 8.158 TB |
| PostgreSQL Total (+25% MVCC/WAL) | 8.158 TB × 1.25 operational headroom | 5.59 GB / day | 10.197 TB (~10.2 TB) |
| Receipt Images (S3 / MinIO) | 20% attach rate = 600k/day × 350 KB WebP | 210.00 GB / day | 383.25 TB (180d cold tier) |
| Valkey Working Set (Hot Groups) | 2.5M active groups × 2 KB balance+graph JSON | In-Memory Hot Set | ~5.0 GB raw (~16 GB w/ HA replicas) |
| Peak API Ingress / Egress | 3,500 req/s × 4 KB avg JSON (receipts bypass API via S3 pre-sign) | N/A (Transient) | ~14 MB/s (~112 Mbps) — trivial NIC load |

> **Architectural Implication Proven by Capacity Math (Gate G1 Insight)**: Look closely at the verified math: Peak write load is only ~175 writes/sec (1,000 writes/sec design headroom) and 5-year hot relational storage is ~10.2 TB. A single well-tuned PostgreSQL 17 primary on NVMe SSDs (with declarative range partitioning on `created_at` + 2 read replicas + Valkey absorbing 95% of reads) handles 10× this load comfortably! Prematurely sharding PostgreSQL or introducing distributed NoSQL for a financial ledger at this scale would sacrifice ACID zero-sum guarantees for zero benefit. That is why Enterprises ALWAYS do capacity math BEFORE drawing microservices.
