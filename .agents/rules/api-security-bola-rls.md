---
trigger: model_decision
description: "Apply whenever authoring, modifying, or reviewing HTTP handlers, Axum routes, authentication extractors, idempotency logic, S3 pre-signed URLs, or authorization guards."
---
# API Security, BOLA/IDOR & Idempotency Rules

1. **Dual-Layer Authorization (BOLA Defense)**: Every route touching a group or expense MUST:
   - Extract verified `AuthenticatedUser` from RS256/EdDSA JWT (never trust user IDs from JSON request bodies as the actor).
   - Verify active `group_members` membership in Rust (`left_at IS NULL`) AND set `SET LOCAL app.current_user_id` inside the SQLx transaction to activate PostgreSQL RLS.
2. **Mandatory Idempotency on Mutations**: All `POST`, `PUT`, and `DELETE` expense/settlement routes MUST require `Idempotency-Key` (UUID), compute SHA-256 of the raw request body, and return `409 IDEMPOTENCY_HASH_MISMATCH` if the key is reused with a different payload.
3. **Optimistic Concurrency Control (OCC)**: `PUT` and `DELETE` on `/v1/expenses/{id}` MUST require `If-Match: "<version>"` and execute `WHERE id = $1 AND version = $2`, returning RFC-9457 `409 Conflict` with latest state on 0 rows affected.
4. **Receipt Upload Isolation**: Never stream receipt image bytes through Axum. Generate 300-second pre-signed S3/MinIO PUT URLs constrained to `image/jpeg|png|webp` and `size <= 10 MB`.
5. **No Secret or PII Leakage**: Never log raw JWTs, passwords, emails, or full receipt URLs in structured `tracing` spans.
