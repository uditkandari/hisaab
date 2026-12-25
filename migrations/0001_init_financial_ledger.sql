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

-- LEAST-PRIVILEGE APPEND-ONLY PROTECTION (App role created & locked down in 0002_row_level_security.sql)
