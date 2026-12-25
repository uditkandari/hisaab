---
trigger: glob
globs: "migrations/*.sql, **/*.sql"
description: "Enforce PostgreSQL 17 zero-downtime expand-and-contract migrations, UUIDv7 PKs, BIGINT minor units, RLS, and safe locking."
---
# PostgreSQL 17 Migration & Schema Rules

1. **Zero-Downtime Expand-and-Contract**: Never `DROP COLUMN`, `RENAME COLUMN`, or alter a column type destructively in a single migration. Follow Expand -> Backfill -> Switch -> Contract (`@docs/06_Reliability_Security_Failure_Handling_and_SRE_Runbook.md`).
2. **Non-Blocking Indexes**: Any index added to an existing populated table MUST use `CREATE INDEX CONCURRENTLY` (never wrap `CONCURRENTLY` inside a transaction block).
3. **Monetary Columns**: Strictly `BIGINT` with `_minor` suffix and explicit `CHECK` constraints (`total_minor > 0`, `amount_minor <> 0`). Never `FLOAT`, `REAL`, or `DOUBLE PRECISION`.
4. **Canonical Pair Ordering**: Tables keyed by two users MUST enforce `CONSTRAINT chk_canonical_pair CHECK (user_a < user_b)`.
5. **Immutability & Zero-Sum**: Preserve `trg_enforce_zero_sum` (`DEFERRABLE INITIALLY DEFERRED`) on `ledger_entries`. Never grant `UPDATE` or `DELETE` on `ledger_transactions` or `ledger_entries` to the runtime application role.
6. **Row-Level Security**: Every user-scoped or group-scoped table MUST enable `ALTER TABLE ... ENABLE ROW LEVEL SECURITY; ALTER TABLE ... FORCE ROW LEVEL SECURITY;` with tested policies using `current_setting('app.current_user_id', true)::UUID`.
