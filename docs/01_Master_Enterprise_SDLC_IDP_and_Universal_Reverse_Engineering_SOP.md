# DOC-01: The Master Enterprise SDLC, Multi-Product Studio & Universal Reverse-Engineering SOP
*12-Stage Lifecycle, Shared Internal Developer Platform (IDP), Cross-Domain Open-Source Rust Stack Matrix & Clean-Room Teardown Protocol*

## 1. Executive Purpose & How to Use This Canonical Playbook

This document is the Master Standard Operating Procedure (SOP) and Architectural Constitution for an enterprise-grade, multi-product software studio. It establishes a repeatable, domain-agnostic engineering methodology capable of conceiving, reverse-engineering (via clean-room functional analysis), designing, building, securing, and operating any modern software product—whether a high-throughput Web Application, an Offline-First Mobile App, or a Real-Time Multiplayer Game.

> **First-Principles Engineering Mandate: Memory Safety + Zero-Cost Abstraction + 100% Open Source**: Modern enterprise failures overwhelmingly stem from two avoidable root causes: (1) memory-safety/concurrency vulnerabilities (~70% of critical CVEs in C/C++ codebases per Microsoft/Google security telemetry) and (2) proprietary vendor lock-in that erodes margins at scale. This playbook standardizes core backend services, financial engines, sync kernels, and simulation loops on Rust—delivering compile-time ownership guarantees, fearless concurrency, predictable tail latency (no GC stop-the-world pauses), and permissive MIT/Apache-2.0 licensing—paired with a 100% free, battle-tested open-source infrastructure stack (PostgreSQL, Valkey, Apache Kafka, OpenTelemetry, Linux/Kubernetes).

## 2. The 12-Stage Enterprise Engineering Lifecycle (SDLC)

Enterprise engineering eliminates heroic improvisation by structuring delivery into 12 deterministic stages governed by four formal Quality & Architecture Review Board (ARB) Exit Gates. No product advances past a gate until quantitative exit criteria and signed artifacts are archived in version control.

![Figure 1.1: 12-Stage Enterprise SDLC, Four Mandatory ARB Exit Gates, and Continuous Feedback Loop](diagrams/fig1_1_sdlc_lifecycle.png)
*Figure 1.1: 12-Stage Enterprise SDLC, Four Mandatory ARB Exit Gates, and Continuous Feedback Loop*

| Stage | Phase Name | Core Engineering Activities | Mandatory Artifacts | Exit Gate & Owner |
| --- | --- | --- | --- | --- |
| 01 | Product Ideation & Discovery | Problem decomposition, user interviews, opportunity sizing, North Star metric definition. | Opportunity Brief, Hypothesis Tree, Target Personas | Product Lead (Sponsor Sign-Off) |
| 02 | Market Validation & Clean-Room Teardown | Competitive feature audit, black-box protocol/UX teardown, legal clean-room boundary separation. | Teardown Dossier, Capability Matrix, Differentiation Thesis | PM + Principal Architect |
| 03 | BRD & PRD Authoring | Business ROI/unit economics, exact Functional Requirements (FR), quantitative NFRs, SLOs, capacity math. | Approved BRD, PRD, Capacity & Cost Model | GATE G1: Scope & NFR Lock |
| 04 | UI/UX & Design System | Information architecture, state transitions (empty/error/offline), W3C design tokens, WCAG 2.1 AA audit. | Interactive Flows, Token JSON, Component Specs | Design Lead + FE Lead |
| 05 | HLD, RFCs & ADRs | Bounded contexts, CAP/consistency choices, service topology, open-source stack selection, ADR trade-offs. | HLD Diagrams, Data-Flow Maps, Signed ADRs | GATE G2: ARB HLD Sign-Off |
| 06 | LLD, Data Schema & API Contracts | Relational/ECS schemas, exact DDL/indexes, OpenAPI/Protobuf contracts, sequence diagrams, STRIDE threat model. | ERD, SQL DDL, OpenAPI Spec, Threat Model, Concurrency Spec | GATE G2b: ARB LLD Freeze |
| 07 | Agile Execution & Rust Core Build | Vertical-slice sprints, domain-first Rust workspace, strict type-state invariants, CI trunk-based merges. | Compiling Workspace, Code Reviews, Migration Scripts | Eng Manager + Staff Eng |
| 08 | Testing Pyramid & QA | Unit, property-based (proptest), SQLx integration, contract, k6 load/soak, and fault-injection chaos tests. | Coverage Report, k6 p99 Report, Chaos Test Matrix | QA Lead + Staff Eng |
| 09 | DevSecOps & Supply-Chain Hardening | SAST (clippy), cargo-audit/deny, container scanning (Trivy), CycloneDX SBOM, BOLA/RLS penetration verification. | Zero-Critical Sec Report, Signed SBOM, RLS Test Proof | GATE G3: Security Release |
| 10 | CI/CD & Safe Rollout | GitOps (ArgoCD), expand-and-contract DB migrations, automated canary (1%->10%->50%->100%) with auto-rollback. | Release Manifest, Rollback Runbook, Migration Proof | Release Eng + SRE |
| 11 | Observability & SRE Operations | OpenTelemetry traces/metrics/logs, RED/USE dashboards, multi-window SLO burn-rate alerts, on-call playbooks. | Grafana Dashboards, PagerDuty/Alertmanager Rules, Runbooks | GATE G4: Prod Readiness |
| 12 | Maintenance, Postmortems & Evolution | Blameless 5-Whys postmortems, tech-debt budgeting (20% sprint cap), API deprecation, platform extraction. | Postmortem Archive, Quarterly Tech-Debt Ledger | VP Eng + Principal Arch |

### 2.1 Enterprise RACI & Architecture Review Board (ARB) Governance Matrix

Clear accountability prevents diffusion of responsibility across multi-team studios. Every stage assigns exactly one Accountable (A) decision-maker, Responsible (R) builders, Consulted (C) domain experts, and Informed (I) stakeholders.

| Deliverable / Gate | Product (PM) | Principal Arch / ARB | Eng Lead (Rust/FE) | SecEng / AppSec | SRE / Platform | Design / UX |
| --- | --- | --- | --- | --- | --- | --- |
| BRD & PRD (Gate G1) | A / R | C | C | C | I | C |
| UI/UX & Design Tokens | C | I | C | I | I | A / R |
| HLD, ADRs & Stack (Gate G2) | C | A / R | R | C | C | I |
| LLD, DDL, OpenAPI & Threat Model | I | A | R | R (STRIDE) | C | I |
| Core Implementation & Testing | I | C | A / R | C | I | C |
| DevSecOps & PenTest (Gate G3) | I | C | R | A / R | C | I |
| CI/CD, Observability & SRE (G4) | I | C | C | C | A / R | I |

## 3. Multi-Product Studio Architecture: Internal Developer Platform (IDP)

When an organization operates multiple apps (e.g., a fintech ledger, a consumer mobile app, and a real-time game), rebuilding authentication, billing, observability, and cloud networking per product destroys engineering velocity. Enterprises solve this by extracting undifferentiated heavy lifting into a shared Internal Developer Platform (IDP) consumed via self-service Golden Paths.

![Figure 1.2: Multi-Product Studio Internal Developer Platform (IDP) & Cross-Domain Clean-Room Blueprint](diagrams/fig1_2_idp_and_teardown.png)
*Figure 1.2: Multi-Product Studio Internal Developer Platform (IDP) & Cross-Domain Clean-Room Blueprint*

- **Centralized Identity, SSO & Access Control (Keycloak / Ory Kratos)**: Single OIDC/OAuth2/WebAuthn Passkey identity plane issuing short-lived asymmetric RS256/EdDSA JWTs (15-min TTL) with rotating refresh tokens. Product teams never store passwords or roll custom cryptography.
- **Unified Billing, Subscriptions & Entitlements (Lago / Kill Bill)**: Open-source usage metering, subscription tier state machines, invoice generation, and webhook-driven entitlement flags decoupled from core domain services.
- **Shared Cross-Platform Design System**: Platform-agnostic W3C Design Tokens (color, spacing, elevation, typography JSON) compiled via Style Dictionary into CSS variables (Web), Dart ThemeData (Flutter), and UI themes (Godot/Bevy).
- **Telemetry, Analytics & Feature Flags (OpenTelemetry + PostHog + Unleash)**: Zero-vendor-lock-in instrumentation: OTel Collector routes traces to Tempo, metrics to Prometheus, logs to Loki. Progressive rollouts and kill-switches run through self-hosted Unleash/Flipt.
- **Open-Source Cloud-Agnostic IaC Foundation**: OpenTofu (Terraform fork) modules provision Kubernetes clusters, CloudNativePG operators, Strimzi Kafka, Valkey, and MinIO; ArgoCD enforces GitOps declarative reconciliation.
- **Backstage Golden Paths & Antigravity Workspace Templates**: One-command repo scaffolding that pre-installs workspace Cargo.toml, CI pipelines, cargo-deny policies, AGENTS.md, and scoped Antigravity rules so Day-1 code is production-compliant.

## 4. Cross-Domain Open-Source Technology Selection Matrix

Use this canonical decision matrix whenever kicking off a new clean-room replica. Every entry is 100% free, open-source (permissive MIT/Apache-2.0/BSD/PostgreSQL licenses preferred; zero proprietary runtime royalties), memory-safe at the core, and engineered for top-decile performance.

| Layer / Concern | Domain A: Web Applications | Domain B: Offline-First Mobile Apps | Domain C: Real-Time Games |
| --- | --- | --- | --- |
| Core Engine / Domain Logic | Rust (shared workspace crate compiled to native + WASM) | Rust core crate bridged via flutter_rust_bridge or UniFFI | Rust (Bevy ECS engine) or Godot 4 + godot-rust (GDExtension) |
| UI / Rendering Layer | TypeScript + React/Next.js (or 100% Rust Leptos/Dioxus + WASM) | Flutter (Impeller GPU renderer) or Kotlin Multiplatform (KMP) | Bevy wgpu (Vulkan/Metal/DX12) or Godot Forward+ Renderer |
| Backend / Authoritative Server | Rust (Axum + Tokio + Tower + SQLx) | Rust (Axum + Sync Delta API + gRPC/HTTP3) | Rust Dedicated Server (Tokio + Renet/Quinn QUIC/UDP netcode) |
| Primary Transactional Store | PostgreSQL 17 (ACID + RLS + Partitioning) | Client: SQLite (WAL mode) | Server: PostgreSQL 17 | Hot World State: In-Memory Rust ECS | Persistence: PostgreSQL 17 |
| Caching & Ephemeral State | Valkey 8 (BSD-3 Redis fork) + Singleflight | Local SQLite + Server Valkey 8 Cluster | Valkey 8 (Matchmaking, Leaderboards, Session Presence) |
| Event Streaming & Async | Apache Kafka (KRaft mode) + Transactional Outbox | Kafka + Push Gateway (FCM/APNs) + Outbox | NATS JetStream / Kafka (Telemetry, Anti-Cheat, Economy Audit) |
| Object & Asset Storage | MinIO / Ceph S3-compatible + Pre-signed URLs | MinIO / S3 + CDN Edge (WebP/AVIF) | MinIO / S3 + Content-Addressed Asset Bundles (zstd) |
| Security & Supply Chain | Keycloak OIDC, cargo-audit, cargo-deny, OWASP ZAP | OS Keychain/Keystore, Cert Pinning, SQLCipher | Server-Authoritative Physics, Deterministic Replays, TLS/DTLS |

## 5. Universal Clean-Room Reverse-Engineering & Teardown Protocol

Reverse-engineering an existing product to build an independent clean-room replica requires strict legal and engineering hygiene: you analyze observable external behavior, public documentation, UX flows, and data invariants (black-box specification), NEVER copying proprietary source code, trademarks, or copyrighted assets. Execute these 7 sequential steps on ANY target product:

### 5.1 The 7-Step Domain-Agnostic Teardown Algorithm

- **Step 1 — Black-Box Behavioral Inventory**: Exercise every user journey end-to-end. Map all screens, modals, error states, edge inputs, offline behaviors, and role permissions into a structured Capability Matrix.
- **Step 2 — Domain Model & Invariant Extraction**: Identify core nouns (entities), verbs (commands), state machines, and non-negotiable mathematical/business invariants (e.g., zero-sum money conservation, conservation of game inventory, monotonic sequence numbers).
- **Step 3 — Protocol, API & State-Transition Mapping**: Observe client-server interactions (HTTP/GraphQL/WebSocket/UDP cadence, payload shapes, idempotency behavior, caching headers, optimistic UI updates) to derive clean-room API contracts.
- **Step 4 — Scale, Consistency & Latency Modeling**: Estimate DAU/MAU, read:write ratio, burst factor (5x–10x), payload sizes, 5-year storage growth, and classify each subsystem under CAP/PACELC (Strong CP vs. Eventual AP).
- **Step 5 — Core Algorithmic Deconstruction**: Isolate the 'hard computer science kernel'—the 10% of the product that drives 90% of engineering complexity (e.g., Splitwise debt graph optimization, Figma CRDT/OT text sync, fighting-game rollback netcode).
- **Step 6 — Clean-Room HLD/LLD & Threat Modeling**: Translate requirements into an independent Rust + Open-Source architecture (Docs 4 & 5), write ADRs justifying every trade-off, and run a full STRIDE threat model (Doc 6).
- **Step 7 — Agentic Phased Execution & Verification**: Encode invariants into Google Antigravity AGENTS.md, scoped rules, and vertical-slice build prompts (Doc 7) with automated pass/fail verification gates.

### 5.2 Domain Adaptation Blueprints (Web vs. Offline Mobile vs. Real-Time Games)

| Architectural Axis | Blueprint A: Web Applications | Blueprint B: Offline-First Mobile Apps | Blueprint C: Real-Time Games |
| --- | --- | --- | --- |
| Primary Runtime Loop | Stateless async Request/Response (Tokio/Axum) | Local-first UI + Background Sync Worker + Mutation Outbox | Fixed-Timestep Simulation Loop (e.g., 60Hz tick = 16.67ms) decoupled from variable render FPS |
| Data Architecture | Normalized Relational (PostgreSQL) + CQRS Read Cache | Client SQLite Mirror + Monotonic Server Cursor (`sync_seq`) + Idempotent Mutation Queue | Entity Component System (ECS): Structure-of-Arrays (SoA) cache-friendly archetypes for zero-GC iteration |
| Concurrency & Conflict | Optimistic Locking (`version`), Canonical DB Lock Order, Idempotency Keys | Offline Write Queues, Optimistic UI with Pending Badges, Field-Level Merge / OCC 409 Resolution | Client-Side Prediction + Server Reconciliation (FPS/MOBA) or GGPO Rollback Netcode (Fighting/Action) |
| Network Transport | HTTP/2 + TLS 1.3 + SSE / WebSockets for live updates | HTTP/3 (QUIC) for lossy cellular handoffs + Delta Compression (zstd/Protobuf) | Unreliable UDP / QUIC Datagrams (16–64Hz snapshots) + Delta Bitpacking + Lag Compensation |
| Hardest CS Kernel | Distributed ACID consistency, indexing, search/ranking, cache invalidation | Bi-directional sync causality, clock skew immunity, battery-safe background sync | Deterministic fixed-point physics, spatial partitioning (Quadtree/BVH), interest management |
| Key Perf Target | API p99 <= 200ms; Core Web Vitals LCP < 2.5s, INP < 200ms | Cold start < 1.2s; 60/120fps frame budget (<=8.3ms); zero main-thread I/O | Zero frame drops (16.6ms / 8.3ms budget); server tick jitter < 2ms; RTT hiding up to 150ms |

## 6. Reusable Clean-Room Project Intake Template

Copy this blank intake block into any new repository (`docs/00_INTAKE.md`) before invoking Documents 2–7 or the Antigravity `/clean-room-teardown` skill:

**Reusable Clean-Room Project Intake Template (docs/00_INTAKE.md)**
```yaml
# CLEAN-ROOM TEARDOWN INTAKE SHEET
target_product_name: "<e.g., Splitwise | Notion | Valorant-Lite>"
domain_archetype: "<WEB_APP | OFFLINE_MOBILE | REALTIME_GAME | HYBRID>"
primary_stack:
  core_engine: "Rust (edition 2024, #![forbid(unsafe_code)])"
  client_ui: "<TypeScript/React | Flutter+FRB | Bevy/Godot>"
  datastore: "PostgreSQL 17 + Valkey 8 + Apache Kafka"
non_negotiable_invariants:
  - "Invariant 1: <e.g., Conservation of money: SUM(entries) == 0>"
  - "Invariant 2: <e.g., Deterministic physics / fixed-point integer arithmetic>"
  - "Invariant 3: <e.g., Dual-layer BOLA enforcement (Rust guard + PG RLS)>"
scale_targets:
  mau: 0
  dau: 0
  read_write_ratio: "20:1"
  peak_burst_multiplier: 5
  availability_slo: "99.95%"
  write_p99_ms: 200
  read_p99_ms: 80
exit_gates_required: ["G1_PRD", "G2_ARB_HLD_LLD", "G3_DEVSECOPS", "G4_SRE_PROD"]
```
