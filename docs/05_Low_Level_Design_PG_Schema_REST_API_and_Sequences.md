# DOC-05: Low-Level Design (LLD) — Database Schema, API Contracts & Sequence Flows
*Production PostgreSQL 17 DDL, Composite Indexes, Deferred Zero-Sum Triggers, Complete REST API Spec, Axum/SQLx Patterns & Critical Sequence Diagrams*

## 1. Production Relational Entity-Relationship Diagram (ERD)

The relational schema below translates our financial invariants directly into PostgreSQL 17 storage structures. Notice four enterprise patterns baked into the schema itself: (1) `UUIDv7` primary keys for offline generation + B-Tree locality, (2) `CHECK (user_a < user_b)` canonical ordering on `pairwise_balances`, (3) `DEFERRABLE INITIALLY DEFERRED` zero-sum constraint trigger on `ledger_entries`, and (4) `outbox_events` co-located for ACID event emission.

![Figure 5.1: Production PostgreSQL 17 Entity-Relationship Diagram (ERD) — Ledger, Pairwise Balances, Idempotency & Outbox](diagrams/fig5_1_postgresql_erd.png)
*Figure 5.1: Production PostgreSQL 17 Entity-Relationship Diagram (ERD) — Ledger, Pairwise Balances, Idempotency & Outbox*

## 2. Exact Production PostgreSQL 17 DDL

**migrations/0001_init_financial_ledger.sql — Production PostgreSQL 17 DDL**
```sql
-- Migration: 0001_init_financial_ledger.sql (PostgreSQL 17+)
CREATE EXTENSION IF NOT EXISTS citext;

-- 1. USERS (Supports active & unregistered Ghost Users)
CREATE TABLE users (
    id              UUID PRIMARY KEY, -- UUIDv7 generated in Rust
    email           CITEXT UNIQUE,
    phone_e164      TEXT UNIQUE,
    display_name    TEXT NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 120),
    is_ghost        BOOLEAN NOT NULL DEFAULT FALSE,
    default_ccy     CHAR(3) NOT NULL DEFAULT 'USD' CHECK (default_ccy ~ '^[A-Z]{3}$'),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    merged_into_id  UUID REFERENCES users(id),
    CONSTRAINT chk_user_contact CHECK (email IS NOT NULL OR phone_e164 IS NOT NULL)
);

-- 2. GROUPS & MEMBERSHIPS
CREATE TABLE groups (
    id              UUID PRIMARY KEY,
    name            TEXT NOT NULL CHECK (char_length(name) BETWEEN 1 AND 120),
    simplify_debts  BOOLEAN NOT NULL DEFAULT TRUE,
    default_ccy     CHAR(3) NOT NULL DEFAULT 'USD' CHECK (default_ccy ~ '^[A-Z]{3}$'),
    ledger_version  BIGINT NOT NULL DEFAULT 0, -- Monotonic counter for cache/sync ordering
    created_by      UUID NOT NULL REFERENCES users(id),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    archived_at     TIMESTAMPTZ
);

CREATE TABLE group_members (
    group_id        UUID NOT NULL REFERENCES groups(id),
    user_id         UUID NOT NULL REFERENCES users(id),
    role            TEXT NOT NULL DEFAULT 'MEMBER' CHECK (role IN ('ADMIN', 'MEMBER')),
    joined_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    left_at         TIMESTAMPTZ,
    PRIMARY KEY (group_id, user_id)
);
CREATE INDEX idx_group_members_user_active ON group_members (user_id, group_id) WHERE left_at IS NULL;

-- 3. EXPENSES (Metadata + Optimistic Concurrency Control + Soft Delete)
CREATE TABLE expenses (
    id              UUID PRIMARY KEY,
    group_id        UUID REFERENCES groups(id), -- NULL denotes 1:1 non-group friendship expense
    description     TEXT NOT NULL CHECK (char_length(description) BETWEEN 1 AND 255),
    total_minor     BIGINT NOT NULL CHECK (total_minor > 0),
    currency_code   CHAR(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
    minor_exponent  SMALLINT NOT NULL DEFAULT 2 CHECK (minor_exponent IN (0, 2, 3)),
    split_type      TEXT NOT NULL CHECK (split_type IN ('EQUAL','EXACT','PERCENTAGE','SHARES','ADJUSTMENT','SETTLEMENT')),
    version         INTEGER NOT NULL DEFAULT 1 CHECK (version >= 1), -- OCC version token
    created_by      UUID NOT NULL REFERENCES users(id),
    incurred_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at      TIMESTAMPTZ
);
CREATE INDEX idx_expenses_group_active ON expenses (group_id, incurred_at DESC, id DESC) WHERE deleted_at IS NULL;

-- 4. IMMUTABLE DOUBLE-ENTRY LEDGER TRANSACTIONS & ENTRIES (APPEND-ONLY)
CREATE TABLE ledger_transactions (
    id              UUID PRIMARY KEY,
    expense_id      UUID REFERENCES expenses(id),
    group_id        UUID REFERENCES groups(id),
    tx_type         TEXT NOT NULL CHECK (tx_type IN ('EXPENSE_CREATE','EXPENSE_REVERSAL','EXPENSE_REVISION','SETTLEMENT')),
    currency_code   CHAR(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
    reverses_tx_id  UUID REFERENCES ledger_transactions(id),
    fx_source_ccy   CHAR(3),
    fx_rate_micros  BIGINT CHECK (fx_rate_micros IS NULL OR fx_rate_micros > 0), -- 1e6 fixed-point scale
    actor_user_id   UUID NOT NULL REFERENCES users(id),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_ledger_tx_group_time ON ledger_transactions (group_id, created_at DESC);

CREATE TABLE ledger_entries (
    id              UUID PRIMARY KEY,
    tx_id           UUID NOT NULL REFERENCES ledger_transactions(id),
    user_id         UUID NOT NULL REFERENCES users(id),
    currency_code   CHAR(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
    amount_minor    BIGINT NOT NULL CHECK (amount_minor <> 0), -- + credit (owed), - debit (owes)
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_ledger_entries_tx ON ledger_entries (tx_id);
CREATE INDEX idx_ledger_entries_user_ccy ON ledger_entries (user_id, currency_code, created_at DESC);

-- DATABASE-LEVEL ZERO-SUM CONSERVATION PROOF (DEFERRABLE CONSTRAINT TRIGGER)
CREATE OR REPLACE FUNCTION fn_verify_zero_sum_tx() RETURNS TRIGGER AS $$
DECLARE
    v_sum BIGINT;
BEGIN
    SELECT COALESCE(SUM(amount_minor), 0) INTO v_sum
    FROM ledger_entries WHERE tx_id = NEW.tx_id;
    IF v_sum <> 0 THEN
        RAISE EXCEPTION 'LEDGER_ZERO_SUM_VIOLATION: tx_id=% residual=%', NEW.tx_id, v_sum
            USING ERRCODE = '23514';
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

CREATE CONSTRAINT TRIGGER trg_enforce_zero_sum
AFTER INSERT ON ledger_entries
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION fn_verify_zero_sum_tx();

-- 5. MATERIALIZED PAIRWISE BALANCES (CANONICAL LEXICAL ORDER PREVENTS DEADLOCKS)
-- Sentinel UUID 00000000-0000-0000-0000-000000000000 used for non-group 1:1 balances
CREATE TABLE pairwise_balances (
    group_id        UUID NOT NULL,
    user_a          UUID NOT NULL REFERENCES users(id),
    user_b          UUID NOT NULL REFERENCES users(id),
    currency_code   CHAR(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
    net_minor       BIGINT NOT NULL DEFAULT 0, -- >0: user_b owes user_a; <0: user_a owes user_b
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (group_id, user_a, user_b, currency_code),
    CONSTRAINT chk_canonical_pair CHECK (user_a < user_b)
);
CREATE INDEX idx_pairwise_user_a ON pairwise_balances (user_a, currency_code) WHERE net_minor <> 0;
CREATE INDEX idx_pairwise_user_b ON pairwise_balances (user_b, currency_code) WHERE net_minor <> 0;

-- 6. MATERIALIZED SIMPLIFIED DEBTS (WRITTEN BY ASYNC KAFKA WORKER)
CREATE TABLE simplified_debts (
    group_id        UUID NOT NULL REFERENCES groups(id),
    currency_code   CHAR(3) NOT NULL,
    from_user_id    UUID NOT NULL REFERENCES users(id),
    to_user_id      UUID NOT NULL REFERENCES users(id),
    amount_minor    BIGINT NOT NULL CHECK (amount_minor > 0),
    algorithm_used  TEXT NOT NULL CHECK (algorithm_used IN ('EXACT_BITMASK_DP','TWO_HEAP_GREEDY')),
    ledger_version  BIGINT NOT NULL,
    computed_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (group_id, currency_code, from_user_id, to_user_id),
    CONSTRAINT chk_distinct_users CHECK (from_user_id <> to_user_id)
);

-- 7. IDEMPOTENCY KEYS & TRANSACTIONAL OUTBOX & RECEIPTS
CREATE TABLE idempotency_keys (
    user_id         UUID NOT NULL REFERENCES users(id),
    idem_key        UUID NOT NULL,
    request_hash    BYTEA NOT NULL, -- SHA-256 of canonical request body
    response_status SMALLINT NOT NULL,
    response_body   JSONB NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at      TIMESTAMPTZ NOT NULL DEFAULT (NOW() + INTERVAL '24 hours'),
    PRIMARY KEY (user_id, idem_key)
);
CREATE INDEX idx_idempotency_expires ON idempotency_keys (expires_at);

CREATE TABLE outbox_events (
    id              BIGSERIAL PRIMARY KEY,
    aggregate_id    UUID NOT NULL, -- Kafka partition key (group_id or sentinel)
    event_type      TEXT NOT NULL,
    payload         JSONB NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    published_at    TIMESTAMPTZ
);
CREATE INDEX idx_outbox_unpublished ON outbox_events (id) WHERE published_at IS NULL;

CREATE TABLE receipts (
    id              UUID PRIMARY KEY,
    expense_id      UUID NOT NULL REFERENCES expenses(id),
    s3_object_key   TEXT NOT NULL UNIQUE,
    mime_type       TEXT NOT NULL CHECK (mime_type IN ('image/jpeg','image/png','image/webp')),
    size_bytes      INTEGER NOT NULL CHECK (size_bytes BETWEEN 1 AND 10485760),
    ocr_status      TEXT NOT NULL DEFAULT 'PENDING' CHECK (ocr_status IN ('PENDING','DONE','FAILED')),
    ocr_json        JSONB,
    uploaded_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- LEAST-PRIVILEGE APPEND-ONLY PROTECTION (App role cannot mutate historical ledger!)
-- REVOKE UPDATE, DELETE ON ledger_transactions, ledger_entries FROM app_rw_role;
```

## 3. Complete REST API Contract Specification (OpenAPI v3.1)

All mutating endpoints strictly require `Authorization: Bearer <RS256 JWT>` and `Idempotency-Key: <UUIDv7>`. All monetary fields use integer `*_minor` suffixes to eliminate client ambiguity. Updates enforce Optimistic Concurrency Control via `If-Match: "<version>"`.

| Method & Endpoint | Required Headers | Success Status & Behavior | Domain Error Codes |
| --- | --- | --- | --- |
| POST /v1/groups | Auth, Idempotency-Key | 201 Created — Creates group, adds creator as ADMIN. | 400 INVALID_CURRENCY, 422 VALIDATION_FAILED |
| POST /v1/groups/{gid}/members | Auth, Idempotency-Key | 201 Created — Adds user or creates/links Ghost User. | 403 NOT_GROUP_MEMBER, 409 ALREADY_MEMBER |
| DELETE /v1/groups/{gid}/members/{uid} | Auth | 204 No Content — Soft-leaves group ONLY if balance == 0. | 403 FORBIDDEN, 409 NON_ZERO_BALANCE_CANNOT_LEAVE |
| POST /v1/expenses | Auth, Idempotency-Key | 201 Created — Atomic ledger tx + pairwise + outbox + ETag: "1". | 400 UNBALANCED_SPLIT, 409 IDEMPOTENCY_HASH_MISMATCH |
| PUT /v1/expenses/{eid} | Auth, Idempotency-Key, If-Match | 200 OK — OCC version check, appends reversal + new ledger tx, ETag: "v+1". | 409 VERSION_CONFLICT (returns latest state), 410 EXPENSE_DELETED |
| DELETE /v1/expenses/{eid} | Auth, If-Match | 200 OK — Sets deleted_at, appends negating ledger tx. | 403 FORBIDDEN, 409 VERSION_CONFLICT |
| POST /v1/settlements | Auth, Idempotency-Key | 201 Created — Records zero-sum SETTLEMENT tx debtor->creditor. | 400 NON_POSITIVE_AMOUNT, 403 NOT_GROUP_MEMBER |
| GET /v1/groups/{gid}/balances | Auth, If-None-Match (opt) | 200 OK (or 304) — Valkey cached net balances + simplified transfers. | 403 NOT_GROUP_MEMBER (enforced by Rust + PG RLS) |
| POST /v1/expenses/{eid}/receipts/presign | Auth | 200 OK — Returns 300s S3/MinIO pre-signed PUT URL + receipt_id. | 413 PAYLOAD_TOO_LARGE (>10MB), 415 UNSUPPORTED_MIME |
| GET /v1/sync/delta?cursor={ver} | Auth | 200 OK — Offline-first mobile delta feed of expenses/balances since cursor. | 400 INVALID_CURSOR, 410 CURSOR_TOO_OLD (full resync) |

### 3.1 Canonical JSON Request / Response & RFC-9457 Error Payload

**Canonical API Payloads — Minor-Unit JSON & RFC-9457 Problem Details**
```json
// POST /v1/expenses
// Headers: Authorization: Bearer <jwt> | Idempotency-Key: 0194f2a1-7b3c-7000-8000-000000000042
{
  "group_id": "0194f2a0-0001-7000-8000-000000000001",
  "description": "Tokyo Ramen Dinner",
  "total_minor": 10000,
  "currency_code": "USD",
  "minor_exponent": 2,
  "split_type": "EQUAL",
  "payers": [
    { "user_id": "0194f2a0-aaaa-7000-8000-000000000001", "paid_minor": 10000 }
  ],
  "participants": [
    { "user_id": "0194f2a0-aaaa-7000-8000-000000000001", "weight": 1 },
    { "user_id": "0194f2a0-bbbb-7000-8000-000000000002", "weight": 1 },
    { "user_id": "0194f2a0-cccc-7000-8000-000000000003", "weight": 1 }
  ]
}

// 201 Created | ETag: "1"
{
  "expense_id": "0194f2a1-9999-7000-8000-000000000099",
  "version": 1,
  "ledger_tx_id": "0194f2a1-9999-7000-8000-0000000000aa",
  "ledger_version": 42,
  "allocations": [
    { "user_id": "0194f2a0-aaaa-7000-8000-000000000001", "share_minor": 3334, "net_minor": 6666 },
    { "user_id": "0194f2a0-bbbb-7000-8000-000000000002", "share_minor": 3333, "net_minor": -3333 },
    { "user_id": "0194f2a0-cccc-7000-8000-000000000003", "share_minor": 3333, "net_minor": -3333 }
  ]
}

// 409 Conflict (RFC-9457 Problem Details on OCC Mismatch)
{
  "type": "https://api.example.org/errors/version-conflict",
  "title": "Expense Version Conflict",
  "status": 409,
  "code": "VERSION_CONFLICT",
  "expected_version": 1,
  "current_version": 2,
  "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736"
}
```

## 4. Idiomatic Rust Axum + SQLx Transaction & Domain Boundary Pattern

**Axum + SQLx Handler: Pure Domain Validation -> RLS Context -> Idempotency -> Canonical Lock Order -> Outbox Commit**
```rust
//! Crate: api-server/src/handlers/expenses.rs (Axum + SQLx Transaction Boundary)
use axum::{extract::State, http::{HeaderMap, StatusCode}, Json};
use sqlx::PgPool;
use uuid::Uuid;

pub async fn create_expense_handler(
    State(pool): State<PgPool>,
    auth: AuthenticatedUser,            // Verified RS256 JWT extractor
    idem: IdempotencyKeyHeader,         // Mandatory UUID header + SHA-256 body hash
    Json(req): Json<CreateExpenseReq>,
) -> Result<(StatusCode, HeaderMap, Json<ExpenseResp>), ApiError> {
    // 1. Pure Rust Domain Validation (Zero DB round-trip on invalid input!)
    let shares = ledger_core::allocate_hamilton_weighted(req.total_minor, &req.weights())?;
    let validated_tx = ledger_core::build_expense_tx(
        req.currency_code, req.total_minor, &req.payers_vec(), &shares,
    )?;

    // 2. Single ACID PostgreSQL Transaction with RLS Context + Canonical Lock Order
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT set_config('app.current_user_id', $1, true)")
        .bind(auth.user_id.0.to_string())
        .execute(&mut *tx).await?;

    // 3. Idempotency Replay Guard (within same Tx)
    if let Some(cached) = check_idempotency(&mut tx, auth.user_id, idem.key, &idem.body_sha256).await? {
        return Ok(cached.into_response());
    }

    // 4. Verify Group Membership (Defense-in-Depth alongside PG RLS)
    verify_active_group_member(&mut tx, req.group_id, auth.user_id).await?;

    // 5. Compute Pairwise Deltas & SORT Canonically: (group_id, min(u1,u2), max(u1,u2), ccy)
    let mut deltas = compute_pairwise_deltas(req.group_id, &validated_tx);
    deltas.sort_by_key(|d| (d.group_id, d.user_a, d.user_b, d.currency_code));

    // 6. Persist Expense + Immutable Ledger Tx/Entries + Ordered Pairwise Upserts + Outbox
    let resp = persist_expense_and_outbox(&mut tx, auth.user_id, &req, &validated_tx, &deltas).await?;
    save_idempotency(&mut tx, auth.user_id, idem.key, &idem.body_sha256, 201, &resp).await?;

    // 7. COMMIT triggers PostgreSQL DEFERRABLE trg_enforce_zero_sum!
    tx.commit().await?;

    let mut headers = HeaderMap::new();
    headers.insert("ETag", "\"1\"".parse().map_err(ApiError::internal)?);
    Ok((StatusCode::CREATED, headers, Json(resp)))
}
```

## 5. End-to-End Critical Sequence Diagrams

Figure 5.2 traces both the happy-path idempotent expense creation (including asynchronous Kafka debt recomputation) and the concurrent edit race condition protected by Optimistic Concurrency Control (`If-Match` -> HTTP `409 Conflict`).

![Figure 5.2: Detailed Sequence Flows — (A) Idempotent Create + Outbox + Async Simplification; (B) Concurrent Edit OCC 409 Resolution](diagrams/fig5_2_sequence_flows.png)
*Figure 5.2: Detailed Sequence Flows — (A) Idempotent Create + Outbox + Async Simplification; (B) Concurrent Edit OCC 409 Resolution*
