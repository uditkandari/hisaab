//! PostgreSQL 17 schema invariant integration tests.
//!
//! Covers:
//! - Deferred zero-sum constraint trigger (`23514 LEDGER_ZERO_SUM_VIOLATION`)
//! - Valid balanced double-entry commit
//! - Row-Level Security (`FORCE ROW LEVEL SECURITY`) BOLA isolation on `expenses`
//!   and `pairwise_balances` under `app_rw_role`
//! - Least-privilege `app_rw_role` (`NOBYPASSRLS` + no `UPDATE`/`DELETE` on ledger tables)

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

async fn connect_test_pool() -> TestResult<PgPool> {
    let _ = dotenvy::dotenv();
    let database_url = std::env::var("DATABASE_URL")?;
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&database_url)
        .await?;
    Ok(pool)
}

async fn seed_user(pool: &PgPool, label: &str) -> TestResult<Uuid> {
    let user_id = Uuid::now_v7();
    let email = format!("{label}-{user_id}@example.test");
    sqlx::query(
        "INSERT INTO users (id, email, display_name, default_ccy) VALUES ($1, $2, $3, 'USD')",
    )
    .bind(user_id)
    .bind(email)
    .bind(label)
    .execute(pool)
    .await?;
    Ok(user_id)
}

async fn seed_group(pool: &PgPool, creator_id: Uuid, name: &str) -> TestResult<Uuid> {
    let group_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO groups (id, name, default_ccy, created_by) VALUES ($1, $2, 'USD', $3)",
    )
    .bind(group_id)
    .bind(name)
    .bind(creator_id)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO group_members (group_id, user_id, role) VALUES ($1, $2, 'ADMIN')")
        .bind(group_id)
        .bind(creator_id)
        .execute(pool)
        .await?;
    Ok(group_id)
}

async fn seed_expense(
    pool: &PgPool,
    group_id: Uuid,
    creator_id: Uuid,
    description: &str,
    total_minor: i64,
) -> TestResult<Uuid> {
    let expense_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO expenses (
            id, group_id, description, total_minor, currency_code, minor_exponent, split_type, created_by
         ) VALUES ($1, $2, $3, $4, 'USD', 2, 'EQUAL', $5)",
    )
    .bind(expense_id)
    .bind(group_id)
    .bind(description)
    .bind(total_minor)
    .bind(creator_id)
    .execute(pool)
    .await?;
    Ok(expense_id)
}

async fn seed_ledger_tx(
    pool: &PgPool,
    expense_id: Uuid,
    group_id: Uuid,
    actor_user_id: Uuid,
) -> TestResult<Uuid> {
    let tx_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO ledger_transactions (
            id, expense_id, group_id, tx_type, currency_code, actor_user_id
         ) VALUES ($1, $2, $3, 'EXPENSE_CREATE', 'USD', $4)",
    )
    .bind(tx_id)
    .bind(expense_id)
    .bind(group_id)
    .bind(actor_user_id)
    .execute(pool)
    .await?;
    Ok(tx_id)
}

async fn enter_app_role_with_user(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Option<Uuid>,
) -> TestResult {
    sqlx::query("SET LOCAL ROLE app_rw_role")
        .execute(&mut **tx)
        .await?;
    let user_setting = user_id.map(|id| id.to_string()).unwrap_or_default();
    sqlx::query("SELECT set_config('app.current_user_id', $1, true)")
        .bind(user_setting)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn cleanup_fixture(
    pool: &PgPool,
    tx_ids: &[Uuid],
    expense_ids: &[Uuid],
    group_ids: &[Uuid],
    user_ids: &[Uuid],
) {
    for tx_id in tx_ids {
        let _ = sqlx::query("DELETE FROM ledger_entries WHERE tx_id = $1")
            .bind(tx_id)
            .execute(pool)
            .await;
        let _ = sqlx::query("DELETE FROM ledger_transactions WHERE id = $1")
            .bind(tx_id)
            .execute(pool)
            .await;
    }
    for group_id in group_ids {
        let _ = sqlx::query("DELETE FROM pairwise_balances WHERE group_id = $1")
            .bind(group_id)
            .execute(pool)
            .await;
    }
    for expense_id in expense_ids {
        let _ = sqlx::query("DELETE FROM expenses WHERE id = $1")
            .bind(expense_id)
            .execute(pool)
            .await;
    }
    for group_id in group_ids {
        let _ = sqlx::query("DELETE FROM group_members WHERE group_id = $1")
            .bind(group_id)
            .execute(pool)
            .await;
        let _ = sqlx::query("DELETE FROM groups WHERE id = $1")
            .bind(group_id)
            .execute(pool)
            .await;
    }
    for user_id in user_ids {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user_id)
            .execute(pool)
            .await;
    }
}

#[tokio::test]
async fn unbalanced_ledger_entries_roll_back_with_zero_sum_violation() -> TestResult {
    let pool = connect_test_pool().await?;
    let alice = seed_user(&pool, "alice-zero-sum").await?;
    let group = seed_group(&pool, alice, "Zero Sum Test Group").await?;
    let expense = seed_expense(&pool, group, alice, "Unbalanced Dinner", 1000).await?;
    let ledger_tx = seed_ledger_tx(&pool, expense, group, alice).await?;

    let test_outcome: TestResult = async {
        let mut tx = pool.begin().await?;
        enter_app_role_with_user(&mut tx, Some(alice)).await?;

        sqlx::query(
            "INSERT INTO ledger_entries (id, tx_id, user_id, currency_code, amount_minor)
             VALUES ($1, $2, $3, 'USD', 1000)",
        )
        .bind(Uuid::now_v7())
        .bind(ledger_tx)
        .bind(alice)
        .execute(&mut *tx)
        .await?;

        let commit_err = tx
            .commit()
            .await
            .err()
            .ok_or("expected deferred zero-sum trigger failure on commit")?;

        let db_err = match commit_err {
            sqlx::Error::Database(err) => err,
            other => return Err(format!("expected database error, got: {other}").into()),
        };

        assert_eq!(db_err.code().as_deref(), Some("23514"));
        assert!(
            db_err.message().contains("LEDGER_ZERO_SUM_VIOLATION"),
            "unexpected database error message: {}",
            db_err.message()
        );

        let persisted_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ledger_entries WHERE tx_id = $1")
                .bind(ledger_tx)
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            persisted_count, 0,
            "unbalanced ledger transaction must leave 0 persisted rows"
        );
        println!(
            "PASS: unbalanced ledger_entries rolled back with SQLSTATE {:?}: {}",
            db_err.code(),
            db_err.message()
        );
        Ok(())
    }
    .await;

    cleanup_fixture(&pool, &[ledger_tx], &[expense], &[group], &[alice]).await;
    test_outcome
}

#[tokio::test]
async fn balanced_ledger_entries_commit_cleanly() -> TestResult {
    let pool = connect_test_pool().await?;
    let alice = seed_user(&pool, "alice-balanced").await?;
    let bob = seed_user(&pool, "bob-balanced").await?;
    let group = seed_group(&pool, alice, "Balanced Test Group").await?;
    let expense = seed_expense(&pool, group, alice, "Balanced Lunch", 5000).await?;
    let ledger_tx = seed_ledger_tx(&pool, expense, group, alice).await?;

    let test_outcome: TestResult = async {
        let mut tx = pool.begin().await?;
        enter_app_role_with_user(&mut tx, Some(alice)).await?;

        sqlx::query(
            "INSERT INTO ledger_entries (id, tx_id, user_id, currency_code, amount_minor)
             VALUES ($1, $2, $3, 'USD', 5000), ($4, $2, $5, 'USD', -5000)",
        )
        .bind(Uuid::now_v7())
        .bind(ledger_tx)
        .bind(alice)
        .bind(Uuid::now_v7())
        .bind(bob)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        let sum_minor: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(amount_minor), 0)::BIGINT FROM ledger_entries WHERE tx_id = $1",
        )
        .bind(ledger_tx)
        .fetch_one(&pool)
        .await?;
        assert_eq!(sum_minor, 0);
        println!("PASS: balanced ledger_entries committed cleanly (sum={sum_minor})");
        Ok(())
    }
    .await;

    cleanup_fixture(&pool, &[ledger_tx], &[expense], &[group], &[alice, bob]).await;
    test_outcome
}

#[tokio::test]
async fn rls_blocks_non_member_from_reading_other_group_expenses_and_balances() -> TestResult {
    let pool = connect_test_pool().await?;
    let alice = seed_user(&pool, "alice-rls").await?;
    let carol = seed_user(&pool, "carol-rls").await?;
    let bob_outsider = seed_user(&pool, "bob-outsider-rls").await?;
    let group_a = seed_group(&pool, alice, "Alice Private Group").await?;

    let test_outcome: TestResult = async {
        sqlx::query(
            "INSERT INTO group_members (group_id, user_id, role) VALUES ($1, $2, 'MEMBER')",
        )
        .bind(group_a)
        .bind(carol)
        .execute(&pool)
        .await?;

        let expense_a = seed_expense(&pool, group_a, alice, "Private Dinner", 12000).await?;
        let (user_a, user_b) = if alice < carol {
            (alice, carol)
        } else {
            (carol, alice)
        };
        sqlx::query(
            "INSERT INTO pairwise_balances (group_id, user_a, user_b, currency_code, net_minor)
             VALUES ($1, $2, $3, 'USD', 6000)",
        )
        .bind(group_a)
        .bind(user_a)
        .bind(user_b)
        .execute(&pool)
        .await?;

        // Active member (Alice) sees the expense and pairwise balance.
        let mut member_tx = pool.begin().await?;
        enter_app_role_with_user(&mut member_tx, Some(alice)).await?;
        let member_expense_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM expenses WHERE id = $1")
                .bind(expense_a)
                .fetch_one(&mut *member_tx)
                .await?;
        let member_balance_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pairwise_balances WHERE group_id = $1")
                .bind(group_a)
                .fetch_one(&mut *member_tx)
                .await?;
        member_tx.rollback().await?;
        assert_eq!(member_expense_count, 1);
        assert_eq!(member_balance_count, 1);

        // Non-member (Bob) is blocked by PostgreSQL FORCE RLS on both tables.
        let mut outsider_tx = pool.begin().await?;
        enter_app_role_with_user(&mut outsider_tx, Some(bob_outsider)).await?;
        let outsider_expense_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM expenses WHERE id = $1")
                .bind(expense_a)
                .fetch_one(&mut *outsider_tx)
                .await?;
        let outsider_balance_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pairwise_balances WHERE group_id = $1")
                .bind(group_a)
                .fetch_one(&mut *outsider_tx)
                .await?;
        outsider_tx.rollback().await?;
        assert_eq!(outsider_expense_count, 0);
        assert_eq!(outsider_balance_count, 0);

        // Unset app.current_user_id fails closed (0 rows).
        let mut unset_tx = pool.begin().await?;
        enter_app_role_with_user(&mut unset_tx, None).await?;
        let unset_expense_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM expenses WHERE id = $1")
                .bind(expense_a)
                .fetch_one(&mut *unset_tx)
                .await?;
        unset_tx.rollback().await?;
        assert_eq!(unset_expense_count, 0);

        println!(
            "PASS: RLS isolated Group A (member sees {member_expense_count}/{member_balance_count}, \
             outsider sees {outsider_expense_count}/{outsider_balance_count}, \
             unset sees {unset_expense_count})"
        );
        cleanup_fixture(&pool, &[], &[expense_a], &[group_a], &[]).await;
        Ok(())
    }
    .await;

    cleanup_fixture(&pool, &[], &[], &[group_a], &[alice, carol, bob_outsider]).await;
    test_outcome
}

#[tokio::test]
async fn app_rw_role_is_least_privilege_and_ledger_is_append_only() -> TestResult {
    let pool = connect_test_pool().await?;
    let alice = seed_user(&pool, "alice-priv").await?;
    let bob = seed_user(&pool, "bob-priv").await?;
    let group = seed_group(&pool, alice, "Immutability Test Group").await?;
    let expense = seed_expense(&pool, group, alice, "Immutable Entry", 2000).await?;
    let ledger_tx = seed_ledger_tx(&pool, expense, group, alice).await?;
    let entry_credit = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO ledger_entries (id, tx_id, user_id, currency_code, amount_minor)
         VALUES ($1, $2, $3, 'USD', 2000), ($4, $2, $5, 'USD', -2000)",
    )
    .bind(entry_credit)
    .bind(ledger_tx)
    .bind(alice)
    .bind(Uuid::now_v7())
    .bind(bob)
    .execute(&pool)
    .await?;

    let test_outcome: TestResult = async {
        let (rolsuper, rolbypassrls): (bool, bool) = sqlx::query_as(
            "SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = 'app_rw_role'",
        )
        .fetch_one(&pool)
        .await?;
        assert!(!rolsuper, "app_rw_role must not be superuser");
        assert!(!rolbypassrls, "app_rw_role must have NOBYPASSRLS");

        let denied_queries = [
            (
                "UPDATE ledger_entries SET amount_minor = 1 WHERE id = $1",
                entry_credit,
                "UPDATE ledger_entries",
            ),
            (
                "DELETE FROM ledger_entries WHERE id = $1",
                entry_credit,
                "DELETE ledger_entries",
            ),
            (
                "UPDATE ledger_transactions SET tx_type = 'SETTLEMENT' WHERE id = $1",
                ledger_tx,
                "UPDATE ledger_transactions",
            ),
            (
                "DELETE FROM ledger_transactions WHERE id = $1",
                ledger_tx,
                "DELETE ledger_transactions",
            ),
        ];

        let mut tx = pool.begin().await?;
        enter_app_role_with_user(&mut tx, Some(alice)).await?;
        for (sql, target_id, label) in denied_queries {
            sqlx::query("SAVEPOINT sp_immutability")
                .execute(&mut *tx)
                .await?;
            let err = sqlx::query(sql)
                .bind(target_id)
                .execute(&mut *tx)
                .await
                .err()
                .ok_or_else(|| format!("expected permission denied for {label}"))?;
            let db_err = match err {
                sqlx::Error::Database(e) => e,
                other => return Err(format!("expected db error for {label}, got {other}").into()),
            };
            assert_eq!(db_err.code().as_deref(), Some("42501"), "{label}");
            sqlx::query("ROLLBACK TO SAVEPOINT sp_immutability")
                .execute(&mut *tx)
                .await?;
        }
        tx.rollback().await?;
        println!(
            "PASS: app_rw_role is NOBYPASSRLS and denied UPDATE/DELETE (42501) on ledger tables"
        );
        Ok(())
    }
    .await;

    cleanup_fixture(&pool, &[ledger_tx], &[expense], &[group], &[alice, bob]).await;
    test_outcome
}
