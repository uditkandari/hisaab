-- Migration: 0002_row_level_security.sql (Defense-in-Depth BOLA Protection)

-- 1. Least-Privilege Runtime Application Role (NOLOGIN; grant to environment login role in deployment)
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'app_rw_role') THEN
        CREATE ROLE app_rw_role NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS;
    END IF;
END
$$;

ALTER ROLE app_rw_role NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS;

GRANT USAGE ON SCHEMA public TO app_rw_role;
GRANT SELECT, INSERT, UPDATE, DELETE ON
    users,
    groups,
    group_members,
    expenses,
    pairwise_balances,
    simplified_debts,
    idempotency_keys,
    outbox_events,
    receipts
TO app_rw_role;
GRANT USAGE, SELECT ON SEQUENCE outbox_events_id_seq TO app_rw_role;

-- Append-only ledger immutability: app_rw_role can never UPDATE or DELETE historical ledger rows
GRANT SELECT, INSERT ON ledger_transactions, ledger_entries TO app_rw_role;
REVOKE UPDATE, DELETE ON ledger_transactions, ledger_entries FROM app_rw_role;

-- 2. Row-Level Security Policies (exact DOC-06 definitions)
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
