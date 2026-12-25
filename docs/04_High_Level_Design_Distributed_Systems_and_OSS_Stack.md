# DOC-04: High-Level Design (HLD), Distributed Systems & Open-Source Stack Architecture
*End-to-End Distributed Topology, CQRS Write/Read Flows, Modular Monolith Evolution Strategy & Formal Architecture Decision Records (ADRs)*

## 1. End-to-End High-Level Distributed Architecture

Grounded directly in Document 2's verified capacity math (175 peak writes/sec, 3,500 peak reads/sec, 10.2 TB 5-year hot DB, 383 TB receipts), our High-Level Design avoids premature microservices sprawl while guaranteeing horizontal scale, zero data loss (RPO = 0), and strict fault isolation between the synchronous financial write path and asynchronous background compute.

![Figure 4.1: End-to-End 100% Open-Source Rust Distributed Systems Architecture](diagrams/fig4_1_hld_architecture.png)
*Figure 4.1: End-to-End 100% Open-Source Rust Distributed Systems Architecture*

### 1.1 Architectural Layers & Component Responsibilities

| Layer | Open-Source Component | Primary Responsibility | Scaling & HA Strategy |
| --- | --- | --- | --- |
| Clients (Offline-First) | Flutter + Rust FFI (`flutter_rust_bridge`) & TS/React + Rust WASM | Local SQLite WAL mirror, offline mutation outbox queue, shared Rust Hamilton split preview so client & server math never diverge. | Edge-cached static assets; zero-latency local UI reads |
| Edge & API Gateway | Cloud-agnostic CDN/WAF + Envoy Gateway | TLS 1.3 termination, OWASP CRS WAF, JWT signature verification via Keycloak JWKS cache, per-user/IP rate limiting, HTTP/2 & HTTP/3. | Stateless Anycast / multi-AZ Envoy replicas |
| Identity Plane (IDP) | Keycloak (OIDC / OAuth2 / Passkeys) | User auth, MFA, social federation, short-lived 15-min RS256 access tokens, rotating refresh tokens. | Clustered active-active with Infinispan/PostgreSQL |
| Core Application Tier | Rust Axum Modular Monolith (Tokio + Tower + SQLx) | Strict crate-enforced bounded contexts (`ledger-core`, `social`, `groups`, `fx-media`, `sync-read`). Zero GC pauses, deterministic tail latency. | Kubernetes HPA (4 -> 40 pods) on CPU/p95 latency; multi-AZ PDB |
| Primary Ledger Store | PostgreSQL 17 + PgBouncer (Transaction Pooling) | Single source of truth for expenses, immutable `ledger_entries`, `pairwise_balances`, `idempotency_keys`, and `outbox_events`. | Primary + Synchronous Standby (RPO=0) + 2 Read Replicas; yearly range partitioning |
| Low-Latency Cache | Valkey 8 Cluster (BSD-3 Open-Source Redis Fork) | Stores pre-computed group net balances & simplified debt graphs (`group:bal:{id}:v{ver}`), rate-limit counters, and distributed locks. | 3-shard primary + replica cluster (~16 GB RAM); >= 95% hit ratio |
| Event Streaming Bus | Apache Kafka (KRaft Mode — Zero ZooKeeper) | Reliable pub/sub backbone fed by Transactional Outbox (`ledger.events.v1`), partitioned by `group_id` for strict per-group causal ordering. | 3+ brokers across 3 AZs; `acks=all`, `min.insync.replicas=2` |
| Async Rust Workers | Dedicated Rust Kafka Consumer Deployments | 1) Debt Simplifier Worker (Bitmask DP / Greedy -> PG + Valkey); 2) Notification & Receipt OCR Worker (Tesseract/VLM). | Independent KEDA autoscaling on Kafka consumer group lag |
| Object Storage | MinIO / Ceph S3-Compatible Store | Receipt images uploaded directly from mobile/web via 300s pre-signed PUT URLs (keeps 210 GB/day binary traffic off API pods!). | Erasure-coded multi-zone buckets + 180-day cold archive lifecycle |

## 2. CQRS Write-Path vs. Read-Path Data Flow

Financial social apps are intensely read-heavy (20:1 read:write ratio) yet demand uncompromising transactional integrity on writes. We separate command writes and query reads using Lightweight CQRS over the same PostgreSQL cluster paired with Valkey and Kafka.

![Figure 4.2: Strongly Consistent ACID Write Path (Transactional Outbox) vs. Sub-20ms Valkey Read Path (Singleflight)](diagrams/fig4_2_data_flow_cqrs.png)
*Figure 4.2: Strongly Consistent ACID Write Path (Transactional Outbox) vs. Sub-20ms Valkey Read Path (Singleflight)*

> **Distributed Systems Lesson: Why the Transactional Outbox Pattern Is Mandatory**: Never perform a 'dual write' (commit to PostgreSQL, then call `kafka.send()` in application code). If the Rust pod crashes or the network blips between `COMMIT` and `kafka.send()`, the financial ledger updates while the Debt Simplifier and Notification services NEVER hear about it—causing permanently stale balances! By inserting the event into `outbox_events` inside the SAME PostgreSQL ACID transaction, atomicity is mathematically guaranteed: either both ledger and outbox commit, or neither does. A separate outbox relay (Debezium WAL logical decoding or `SELECT ... FOR UPDATE SKIP LOCKED` Rust poller) reliably publishes to Kafka with at-least-once delivery, and consumers deduplicate via `(event_id)` / monotonic `ledger_version`.

## 3. Modular Monolith to Microservices Evolution Roadmap

Following Martin Fowler's MonolithFirst principle and our verified capacity math, Day 1 deploys a **Rust Cargo Workspace Modular Monolith** where Cargo crate boundaries enforce strict domain encapsulation (no cross-module SQL table access—modules communicate strictly via typed Rust traits). Extract standalone microservices ONLY when a quantitative trigger fires:

| Module / Candidate Service | Day-1 Packaging | Quantitative Extraction Trigger | Target Isolated Architecture |
| --- | --- | --- | --- |
| Ledger & Expense Core | Core Monolith Crate (`ledger-mod`) | Write QPS > 2,500 sustained OR hot DB > 15 TB | Dedicated service + Citus/Hash sharding by `group_id` (non-group expenses sharded by `LEAST(u1,u2)`) |
| Debt Simplifier Worker | Separate K8s Deployment (same repo) | Already decoupled Day 1 via Kafka! | Independent CPU-optimized K8s pool autoscaled by Kafka lag |
| Receipt OCR Pipeline | Separate K8s Deployment (same repo) | OCR queue depth > 5,000 or GPU/VLM workload added | Dedicated GPU/ONNX worker pool consuming `receipt.uploaded.v1` |
| FX Rate Aggregator | CronJob / Lightweight Module | Real-time intraday streaming FX required | Isolated FX caching microservice with multi-provider quorum |

## 4. Formal Architecture Decision Records (ADRs)

Every major technology selection is recorded as an immutable ADR reviewed at ARB Gate G2:

| ADR ID | Decision | Rationale & Verified Trade-Offs | Rejected Alternatives & Why |
| --- | --- | --- | --- |
| ADR-001 | Standardize Core Backend & Shared Domain Logic on Rust (Axum + SQLx + Tokio) | Compile-time memory safety (zero null/data-race/use-after-free CVEs), zero GC tail-latency spikes (p99 <= 45ms easily met), 60–75% lower cloud compute cost, compiles identically to server native binary, mobile FFI, and browser WASM. 100% MIT/Apache-2.0. | Go (GC pauses, lacks sum-types/type-state zero-sum compile-time proofs); Node/TS (single-threaded CPU bottleneck on Bitmask DP, float-only `number` hazard); Java (high RAM overhead, GC tuning burden). |
| ADR-002 | Use PostgreSQL 17 (ACID + RLS) as Primary Financial Ledger Store | Native ACID transactions, `DEFERRABLE` constraint triggers for zero-sum proofs, native `FORCE ROW LEVEL SECURITY` for BOLA defense-in-depth, declarative range partitioning, synchronous standby (RPO=0), 100% open-source PostgreSQL license. | MongoDB / DynamoDB (cross-document multi-user ledger invariants require costly distributed 2PC/sagas; weaker relational constraint guarantees). |
| ADR-003 | Adopt Valkey 8 Instead of Proprietary-Licensed Redis | Valkey is the Linux Foundation-backed, 100% BSD-3 open-source continuation of Redis 7.2+ with full RESP3 protocol compatibility and multi-threaded I/O improvements, eliminating RSALv2/SSPL license risk. | Redis 7.4+ (source-available dual license incompatible with strict 100% free open-source mandate). |
| ADR-004 | Transactional Outbox + Apache Kafka (KRaft) Partitioned by `group_id` | Eliminates dual-write inconsistency; partitioning by `group_id` guarantees all events for a group are processed in strict causal sequence by Debt Simplifier workers. | RabbitMQ (lacks durable log replay for rebuilding materialized views); direct HTTP calls (couples write availability to downstream worker uptime). |
| ADR-005 | Pre-Signed Direct-to-S3/MinIO Uploads for Receipt Media | 210 GB/day of receipt binaries bypasses Envoy and Rust Axum pods completely, keeping API memory flat and preventing slow-loris upload DoS attacks. | Proxying multipart uploads through API server (wastes bandwidth, doubles memory/ingress cost, risks OOM). |
| ADR-006 | UUIDv7 Primary Keys Across All Ledger & Expense Tables | Time-ordered 128-bit UUIDs combine global offline-client generation (no central ID bottleneck) with sequential B-Tree index insertion (eliminating UUIDv4 random page splits and write amplification). | Auto-increment BIGINT (leaks business volume, impossible for offline mobile pre-generation); UUIDv4 (severe PostgreSQL B-Tree fragmentation at 12M rows/day). |
