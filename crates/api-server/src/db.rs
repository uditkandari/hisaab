//! Database transaction helpers: RLS activation, idempotency guard,
//! membership authorization, and canonically ordered pairwise balance locks.

use std::collections::BTreeMap;

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use ledger_core::{CurrencyCode, LedgerPosting, UserId, ValidatedLedgerTx, simplify_debts};
use serde::Serialize;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::error::ApiError;

pub const NON_GROUP_SENTINEL: Uuid = Uuid::nil();

/// Opens an ACID transaction, switches to least-privilege `app_rw_role`
/// (`NOBYPASSRLS`), and sets `app.current_user_id` for PostgreSQL `FORCE RLS`.
pub async fn begin_rls_tx(
    pool: &PgPool,
    actor: UserId,
) -> Result<Transaction<'_, Postgres>, ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL ROLE app_rw_role")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT set_config('app.current_user_id', $1, true)")
        .bind(actor.0.to_string())
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Explicit Rust membership check (defense-in-depth alongside PostgreSQL RLS).
pub async fn verify_active_group_member(
    tx: &mut Transaction<'_, Postgres>,
    group_id: Uuid,
    user_id: UserId,
) -> Result<(), ApiError> {
    let exists: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM group_members
         WHERE group_id = $1 AND user_id = $2 AND left_at IS NULL",
    )
    .bind(group_id)
    .bind(user_id.0)
    .fetch_optional(&mut **tx)
    .await?;

    if exists.is_none() {
        return Err(ApiError::forbidden(
            "NOT_GROUP_MEMBER",
            "User is not an active member of this group",
        ));
    }
    Ok(())
}

/// Locks the group row and monotonically increments `ledger_version`.
///
/// Acquiring the group row lock first across all mutations in the same group
/// guarantees causal `ledger_version` ordering alongside canonical pairwise sorting.
pub async fn bump_group_ledger_version(
    tx: &mut Transaction<'_, Postgres>,
    group_id: Uuid,
) -> Result<i64, ApiError> {
    let version: Option<i64> = sqlx::query_scalar(
        "UPDATE groups SET ledger_version = ledger_version + 1 WHERE id = $1 RETURNING ledger_version",
    )
    .bind(group_id)
    .fetch_optional(&mut **tx)
    .await?;
    version
        .ok_or_else(|| ApiError::forbidden("NOT_GROUP_MEMBER", "Group not found or inaccessible"))
}

pub struct CachedIdempotency {
    pub status: StatusCode,
    pub body: Value,
    pub etag: Option<String>,
}

impl CachedIdempotency {
    pub fn into_response(self) -> Response {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        );
        if let Some(etag) = self.etag
            && let Ok(val) = header::HeaderValue::from_str(&etag)
        {
            headers.insert(header::ETAG, val);
        }
        let bytes = serde_json::to_vec(&self.body).unwrap_or_default();
        (self.status, headers, bytes).into_response()
    }
}

pub async fn check_idempotency(
    tx: &mut Transaction<'_, Postgres>,
    user_id: UserId,
    idem_key: Uuid,
    request_hash: &[u8; 32],
) -> Result<Option<CachedIdempotency>, ApiError> {
    let row: Option<(Vec<u8>, i16, Value)> = sqlx::query_as(
        "SELECT request_hash, response_status, response_body
         FROM idempotency_keys
         WHERE user_id = $1 AND idem_key = $2 AND expires_at > NOW()",
    )
    .bind(user_id.0)
    .bind(idem_key)
    .fetch_optional(&mut **tx)
    .await?;

    let Some((stored_hash, status_i16, body)) = row else {
        return Ok(None);
    };

    if stored_hash.len() != request_hash.len()
        || stored_hash
            .iter()
            .zip(request_hash.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            != 0
    {
        return Err(ApiError::conflict(
            "IDEMPOTENCY_HASH_MISMATCH",
            "Idempotency-Key reused with a different request payload",
        ));
    }

    let status_u16 = u16::try_from(status_i16)
        .map_err(|_| ApiError::internal("Stored idempotency status invalid"))?;
    let status = StatusCode::from_u16(status_u16)
        .map_err(|_| ApiError::internal("Stored idempotency status invalid"))?;
    let etag = body
        .get("version")
        .and_then(|v| v.as_i64())
        .map(|v| format!("\"{v}\""));

    Ok(Some(CachedIdempotency { status, body, etag }))
}

pub async fn save_idempotency<T: Serialize>(
    tx: &mut Transaction<'_, Postgres>,
    user_id: UserId,
    idem_key: Uuid,
    request_hash: &[u8; 32],
    status: StatusCode,
    response_body: &T,
) -> Result<(), ApiError> {
    let json_val = serde_json::to_value(response_body)
        .map_err(|_| ApiError::internal("Failed to serialize idempotency response"))?;
    let status_i16 = i16::try_from(status.as_u16())
        .map_err(|_| ApiError::internal("HTTP status code overflow"))?;
    sqlx::query(
        "INSERT INTO idempotency_keys (user_id, idem_key, request_hash, response_status, response_body)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(user_id.0)
    .bind(idem_key)
    .bind(request_hash.as_slice())
    .bind(status_i16)
    .bind(json_val)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PairwiseKey {
    pub group_id: Uuid,
    pub user_a: Uuid,
    pub user_b: Uuid,
    pub currency_code: [u8; 3],
}

/// Computes canonical pairwise deltas from a `ValidatedLedgerTx` and aggregates
/// them into a `BTreeMap` strictly sorted by `(group_id, user_a, user_b, currency_code)`.
///
/// Sign convention matches DOC-05:
/// `net_minor > 0` means `user_b` owes `user_a`; `< 0` means `user_a` owes `user_b`.
pub fn accumulate_pairwise_deltas(
    map: &mut BTreeMap<PairwiseKey, i64>,
    group_id: Uuid,
    validated_tx: &ValidatedLedgerTx,
) -> Result<(), ApiError> {
    let balances: Vec<(UserId, i64)> = validated_tx
        .postings()
        .iter()
        .map(|p| (p.user_id, p.net_minor))
        .collect();
    let simplified = simplify_debts(&balances)?;
    let ccy = validated_tx.currency().0;

    for transfer in simplified.transfers {
        let (user_a, user_b, delta) = if transfer.to.0 < transfer.from.0 {
            (transfer.to.0, transfer.from.0, transfer.amount_minor)
        } else {
            let neg = transfer
                .amount_minor
                .checked_neg()
                .ok_or_else(|| ApiError::bad_request("INTEGER_OVERFLOW", "Balance overflow"))?;
            (transfer.from.0, transfer.to.0, neg)
        };
        let key = PairwiseKey {
            group_id,
            user_a,
            user_b,
            currency_code: ccy,
        };
        let entry = map.entry(key).or_insert(0);
        *entry = entry
            .checked_add(delta)
            .ok_or_else(|| ApiError::bad_request("INTEGER_OVERFLOW", "Balance overflow"))?;
    }
    Ok(())
}

/// Applies pairwise balance upserts strictly in canonical lexicographical lock order
/// `(group_id, LEAST(u1, u2), GREATEST(u1, u2), currency_code)` to prevent `40P01`.
pub async fn apply_pairwise_deltas(
    tx: &mut Transaction<'_, Postgres>,
    deltas: &BTreeMap<PairwiseKey, i64>,
) -> Result<(), ApiError> {
    for (key, &delta) in deltas {
        if delta == 0 {
            continue;
        }
        let ccy = std::str::from_utf8(&key.currency_code)
            .map_err(|_| ApiError::bad_request("INVALID_CURRENCY", "Invalid ISO-4217 currency"))?;
        sqlx::query(
            "INSERT INTO pairwise_balances (group_id, user_a, user_b, currency_code, net_minor, updated_at)
             VALUES ($1, $2, $3, $4, $5, NOW())
             ON CONFLICT (group_id, user_a, user_b, currency_code)
             DO UPDATE SET
                 net_minor = pairwise_balances.net_minor + EXCLUDED.net_minor,
                 updated_at = NOW()",
        )
        .bind(key.group_id)
        .bind(key.user_a)
        .bind(key.user_b)
        .bind(ccy)
        .bind(delta)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub async fn insert_ledger_tx_and_entries(
    tx: &mut Transaction<'_, Postgres>,
    expense_id: Uuid,
    group_id: Option<Uuid>,
    tx_type: &str,
    reverses_tx_id: Option<Uuid>,
    actor: UserId,
    validated_tx: &ValidatedLedgerTx,
) -> Result<Uuid, ApiError> {
    let tx_id = Uuid::now_v7();
    let ccy_bytes = validated_tx.currency().0;
    let ccy = std::str::from_utf8(&ccy_bytes)
        .map_err(|_| ApiError::bad_request("INVALID_CURRENCY", "Invalid ISO-4217 currency"))?;

    sqlx::query(
        "INSERT INTO ledger_transactions (
            id, expense_id, group_id, tx_type, currency_code, reverses_tx_id, actor_user_id
         ) VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(tx_id)
    .bind(expense_id)
    .bind(group_id)
    .bind(tx_type)
    .bind(ccy)
    .bind(reverses_tx_id)
    .bind(actor.0)
    .execute(&mut **tx)
    .await?;

    for posting in validated_tx.postings() {
        sqlx::query(
            "INSERT INTO ledger_entries (id, tx_id, user_id, currency_code, amount_minor)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(tx_id)
        .bind(posting.user_id.0)
        .bind(ccy)
        .bind(posting.net_minor)
        .execute(&mut **tx)
        .await?;
    }
    Ok(tx_id)
}

pub async fn fetch_latest_expense_ledger_tx(
    tx: &mut Transaction<'_, Postgres>,
    expense_id: Uuid,
) -> Result<(Uuid, ValidatedLedgerTx), ApiError> {
    let header_row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, currency_code
         FROM ledger_transactions
         WHERE expense_id = $1 AND tx_type IN ('EXPENSE_CREATE', 'EXPENSE_REVISION')
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(expense_id)
    .fetch_optional(&mut **tx)
    .await?;

    let (prior_tx_id, ccy_str) = header_row
        .ok_or_else(|| ApiError::internal("Missing prior ledger transaction for expense"))?;
    let ccy = parse_currency_code(&ccy_str)?;

    let entries: Vec<(Uuid, i64)> =
        sqlx::query_as("SELECT user_id, amount_minor FROM ledger_entries WHERE tx_id = $1")
            .bind(prior_tx_id)
            .fetch_all(&mut **tx)
            .await?;

    let postings = entries
        .into_iter()
        .map(|(user_id, net_minor)| LedgerPosting {
            user_id: UserId(user_id),
            net_minor,
        })
        .collect();
    let validated = ValidatedLedgerTx::try_new(ccy, postings)?;
    Ok((prior_tx_id, validated))
}

pub async fn insert_outbox_event(
    tx: &mut Transaction<'_, Postgres>,
    aggregate_id: Uuid,
    event_type: &str,
    payload: &Value,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO outbox_events (aggregate_id, event_type, payload) VALUES ($1, $2, $3)",
    )
    .bind(aggregate_id)
    .bind(event_type)
    .bind(payload)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub fn parse_currency_code(raw: &str) -> Result<CurrencyCode, ApiError> {
    let bytes = raw.as_bytes();
    if bytes.len() != 3 || !bytes.iter().all(|b| b.is_ascii_uppercase()) {
        return Err(ApiError::bad_request(
            "INVALID_CURRENCY",
            "Currency code must be 3 uppercase ASCII ISO-4217 letters",
        ));
    }
    Ok(CurrencyCode([bytes[0], bytes[1], bytes[2]]))
}

pub fn format_currency_code(ccy: CurrencyCode) -> Result<String, ApiError> {
    std::str::from_utf8(&ccy.0)
        .map(|s| s.to_owned())
        .map_err(|_| ApiError::bad_request("INVALID_CURRENCY", "Invalid currency code"))
}
