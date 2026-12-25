---
name: clean-room-teardown
description: Reverse-engineers any target software product (Web App, Offline-First Mobile App, or Real-Time Game) into a complete 7-document clean-room engineering specification and Rust + open-source scaffold following the Master Enterprise SOP. Use when starting a clean-room replica or architectural teardown of a new app or game; do NOT use for minor bug fixes or single-file edits.
---
# Clean-Room Architectural Teardown & Scaffold Skill

Follow this deterministic protocol whenever the user provides a target product (Web App, Offline-First Mobile App, or Real-Time Game) to reverse-engineer and replicate cleanly.

## Step 1: Classify Domain Archetype & Load Reference SOP
1. Read `@docs/01_Master_Enterprise_SDLC_IDP_and_Universal_Reverse_Engineering_SOP.md` to load the 12-stage SDLC, Cross-Domain Open-Source Rust Stack Matrix, and 7-step Clean-Room Teardown Protocol.
2. Classify the target product into one primary archetype (or hybrid):
   - **Domain A (Web App)**: TypeScript/React (or Leptos/WASM) + Rust Axum + PostgreSQL 17 + Valkey 8 + Kafka.
   - **Domain B (Offline-First Mobile App)**: Flutter + `flutter_rust_bridge` (Rust core) + local SQLite WAL + Sync Delta API + PostgreSQL 17.
   - **Domain C (Real-Time Game)**: Bevy (100% Rust ECS) or Godot 4 + `godot-rust` + Fixed-Timestep Loop + Authoritative Rust Server (QUIC/UDP netcode).
3. Enforce clean-room legal boundaries: derive specifications strictly from observable black-box UX/behavior and public docs; never copy proprietary code, trademarks, or copyrighted assets.

## Step 2: Author Project Intake & Full Specification Pack (Docs 2–6)
Generate the following product-specific artifacts under `docs/` before writing implementation code:
1. `docs/00_INTAKE.md`: Populate the reusable intake template with target product, archetype, non-negotiable mathematical invariants, and scale SLOs.
2. `docs/02_BRD_PRD.md`: Competitive matrix, Functional Requirements (`FR-01..N`), CAP/PACELC classification, and verified back-of-the-envelope QPS/storage/RAM math.
3. `docs/03_CORE_CS_ALGORITHMS.md`: Isolate the hardest 10% CS kernel (e.g., double-entry ledger + graph optimization for fintech; CRDT/OT for collaborative editors; deterministic fixed-point physics + rollback/reconciliation netcode for games) with Rust type-state invariants and complexity proofs.
4. `docs/04_HLD_ARCHITECTURE.md`: End-to-end open-source topology, write/read or tick/render data-flow diagrams, and formal ADRs.
5. `docs/05_LLD_CONTRACTS.md`: Exact PostgreSQL DDL / SQLite schema / ECS component tables, API/protocol contracts, and critical sequence diagrams.
6. `docs/06_SRE_SECURITY_RUNBOOK.md`: Failure-mode matrix, STRIDE threat model, RLS/anti-cheat isolation, and SLO burn-rate alerts.

## Step 3: Tailor Antigravity Guardrails & Phased Build Plan
1. Update root `AGENTS.md` (keep < 12 KB) and scoped `.agents/rules/*.md` files with the new product's domain invariants.
2. Propose a numbered, vertical-slice build plan using `/plan` with explicit pass/fail verification commands (`cargo clippy`, `cargo test`, `cargo audit`, and `/browser` or simulator checks) for every phase.
3. Pause for user sign-off on Gate G1/G2 before scaffolding production code.
