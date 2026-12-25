//! Expense lifecycle (`POST`/`PUT`/`DELETE /v1/expenses`) and settlements (`POST /v1/settlements`).
//!
//! Enforces pure domain validation via `ledger-core`, dual-layer BOLA/RLS,
//! SHA-256 `Idempotency-Key` replay/mismatch checks, `If-Match` OCC (`409`),
//! append-only compensating reversals, canonical `pairwise_balances` locking,
//! and transactional outbox insertion.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use ledger_core::{
    LedgerPosting, UserId, ValidatedLedgerTx, allocate_hamilton_weighted, build_expense_tx,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::{AuthenticatedUser, IdempotencyKeyHeader, parse_if_match_version, sha256_bytes};
use crate::config::AppState;
use crate::db::{
    NON_GROUP_SENTINEL, PairwiseKey, accumulate_pairwise_deltas, apply_pairwise_deltas,
    begin_rls_tx, bump_group_ledger_version, check_idempotency, fetch_latest_expense_ledger_tx,
    format_currency_code, insert_ledger_tx_and_entries, insert_outbox_event, parse_currency_code,
    save_idempotency, verify_active_group_member,
};
use crate::error::ApiError;

#[derive(Debug, Deserialize)]
pub struct PayerInput {
    pub user_id: Uuid,
    pub paid_minor: i64,
}

#[derive(Debug, Deserialize)]
pub struct ParticipantInput {
    pub user_id: Uuid,
    pub weight: Option<u64>,
    pub share_minor: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct ExpenseReq {
    pub group_id: Option<Uuid>,
    pub description: String,
    pub total_minor: i64,
    pub currency_code: String,
    #[serde(default = "default_minor_exponent")]
    pub minor_exponent: i16,
    #[serde(default = "default_split_type")]
    pub split_type: String,
    pub payers: Vec<PayerInput>,
    pub participants: Vec<ParticipantInput>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub incurred_at: Option<OffsetDateTime>,
}

fn default_minor_exponent() -> i16 {
    2
}

fn default_split_type() -> String {
    "EQUAL".to_owned()
}

#[derive(Debug, Serialize)]
pub struct AllocationDto {
    pub user_id: Uuid,
    pub share_minor: i64,
    pub net_minor: i64,
}

#[derive(Debug, Serialize)]
pub struct ExpenseResp {
    pub expense_id: Uuid,
    pub version: i32,
    pub ledger_tx_id: Uuid,
    pub ledger_version: i64,
    pub allocations: Vec<AllocationDto>,
}

#[derive(Debug, Serialize)]
pub struct DeleteExpenseResp {
    pub expense_id: Uuid,
    pub version: i32,
    pub reversal_tx_id: Uuid,
    pub ledger_version: i64,
    pub deleted: bool,
}

type ValidatedExpense = (
    ledger_core::CurrencyCode,
    Vec<(UserId, i64)>,
    ValidatedLedgerTx,
);

fn validate_expense_domain(req: &ExpenseReq) -> Result<ValidatedExpense, ApiError> {
    let desc = req.description.trim();
    if desc.is_empty() || desc.chars().count() > 255 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_FAILED",
            "Description must be 1..=255 characters",
        ));
    }
    if !matches!(req.minor_exponent, 0 | 2 | 3) {
        return Err(ApiError::bad_request(
            "INVALID_CURRENCY",
            "minor_exponent must be 0, 2, or 3",
        ));
    }
    if !matches!(
        req.split_type.as_str(),
        "EQUAL" | "EXACT" | "PERCENTAGE" | "SHARES" | "ADJUSTMENT"
    ) {
        return Err(ApiError::bad_request(
            "INVALID_SPLIT_TYPE",
            "Unsupported split_type",
        ));
    }
    if req.total_minor <= 0 {
        return Err(ApiError::bad_request(
            "NON_POSITIVE_AMOUNT",
            "total_minor must be strictly positive",
        ));
    }
    if req.payers.is_empty() || req.participants.is_empty() {
        return Err(ApiError::bad_request(
            "INVALID_SPLIT",
            "payers and participants must be non-empty",
        ));
    }
    for p in &req.payers {
        if p.paid_minor < 0 {
            return Err(ApiError::bad_request(
                "NEGATIVE_PAYER_AMOUNT",
                "paid_minor must be non-negative",
            ));
        }
    }

    let ccy = parse_currency_code(&req.currency_code)?;

    let shares: Vec<(UserId, i64)> = if req.split_type == "EXACT" {
        let mut exact = Vec::with_capacity(req.participants.len());
        let mut share_sum: i64 = 0;
        for part in &req.participants {
            let s = part.share_minor.ok_or_else(|| {
                ApiError::bad_request(
                    "MISSING_SHARE_MINOR",
                    "EXACT split requires share_minor for every participant",
                )
            })?;
            if s < 0 {
                return Err(ApiError::bad_request(
                    "NEGATIVE_SHARE",
                    "share_minor must be non-negative",
                ));
            }
            share_sum = share_sum
                .checked_add(s)
                .ok_or_else(|| ApiError::bad_request("INTEGER_OVERFLOW", "Share sum overflow"))?;
            exact.push((UserId(part.user_id), s));
        }
        if share_sum != req.total_minor {
            return Err(ApiError::bad_request(
                "UNBALANCED_SPLIT",
                "Exact share amounts do not equal total_minor",
            ));
        }
        exact.sort_by_key(|&(u, _)| u);
        exact
    } else {
        let weights: Vec<(UserId, u64)> = req
            .participants
            .iter()
            .map(|p| {
                let w = if req.split_type == "EQUAL" {
                    1
                } else {
                    p.weight.unwrap_or(1)
                };
                (UserId(p.user_id), w)
            })
            .collect();
        if req.split_type == "PERCENTAGE" {
            let weight_sum: u128 = weights
                .iter()
                .try_fold(0u128, |acc, &(_, w)| acc.checked_add(u128::from(w)))
                .ok_or_else(|| ApiError::bad_request("INTEGER_OVERFLOW", "Weight sum overflow"))?;
            if weight_sum != 10_000 {
                return Err(ApiError::bad_request(
                    "UNBALANCED_SPLIT",
                    "PERCENTAGE basis-point weights must sum to 10000",
                ));
            }
        }
        allocate_hamilton_weighted(req.total_minor, &weights)?
    };

    let payers: Vec<(UserId, i64)> = req
        .payers
        .iter()
        .map(|p| (UserId(p.user_id), p.paid_minor))
        .collect();
    let validated_tx = build_expense_tx(ccy, req.total_minor, &payers, &shares)?;
    Ok((ccy, shares, validated_tx))
}

fn build_allocations(
    shares: &[(UserId, i64)],
    validated_tx: &ValidatedLedgerTx,
) -> Vec<AllocationDto> {
    let net_map: BTreeMap<UserId, i64> = validated_tx
        .postings()
        .iter()
        .map(|p| (p.user_id, p.net_minor))
        .collect();
    let mut share_map: BTreeMap<UserId, i64> = BTreeMap::new();
    for &(u, s) in shares {
        let entry = share_map.entry(u).or_insert(0);
        *entry = entry.saturating_add(s);
    }
    let mut all_users: BTreeSet<UserId> = share_map.keys().copied().collect();
    all_users.extend(net_map.keys().copied());

    all_users
        .into_iter()
        .map(|u| AllocationDto {
            user_id: u.0,
            share_minor: share_map.get(&u).copied().unwrap_or(0),
            net_minor: net_map.get(&u).copied().unwrap_or(0),
        })
        .collect()
}

#[derive(Debug, Serialize)]
pub struct ExpensePostingDto {
    pub user_id: Uuid,
    pub net_minor: i64,
}

#[derive(Debug, Serialize)]
pub struct ExpenseListItemDto {
    pub expense_id: Uuid,
    pub group_id: Option<Uuid>,
    pub description: String,
    pub total_minor: i64,
    pub currency_code: String,
    pub minor_exponent: i16,
    pub split_type: String,
    pub version: i32,
    pub created_by: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub incurred_at: OffsetDateTime,
    pub postings: Vec<ExpensePostingDto>,
}

type ExpenseListRow = (
    Uuid,
    Option<Uuid>,
    String,
    i64,
    String,
    i16,
    String,
    i32,
    Uuid,
    OffsetDateTime,
);

/// Lists active (`deleted_at IS NULL`) expenses for a group with dual-layer membership + RLS checks.
pub async fn list_group_expenses(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    Path(group_id): Path<Uuid>,
) -> Result<(StatusCode, Json<Vec<ExpenseListItemDto>>), ApiError> {
    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    verify_active_group_member(&mut tx, group_id, auth.user_id).await?;

    let rows: Vec<ExpenseListRow> = sqlx::query_as(
        "SELECT id, group_id, description, total_minor, currency_code, minor_exponent,
                split_type, version, created_by, incurred_at
         FROM expenses
         WHERE group_id = $1 AND deleted_at IS NULL
         ORDER BY incurred_at DESC, id DESC",
    )
    .bind(group_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut items = Vec::with_capacity(rows.len());
    for (
        expense_id,
        gid,
        description,
        total_minor,
        currency_code,
        minor_exponent,
        split_type,
        version,
        created_by,
        incurred_at,
    ) in rows
    {
        let latest_tx: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM ledger_transactions
             WHERE expense_id = $1 AND tx_type IN ('EXPENSE_CREATE', 'EXPENSE_REVISION', 'SETTLEMENT')
             ORDER BY created_at DESC, id DESC
             LIMIT 1",
        )
        .bind(expense_id)
        .fetch_optional(&mut *tx)
        .await?;

        let postings = if let Some(tx_id) = latest_tx {
            let entry_rows: Vec<(Uuid, i64)> = sqlx::query_as(
                "SELECT user_id, amount_minor FROM ledger_entries WHERE tx_id = $1 ORDER BY user_id ASC",
            )
            .bind(tx_id)
            .fetch_all(&mut *tx)
            .await?;
            entry_rows
                .into_iter()
                .map(|(user_id, net_minor)| ExpensePostingDto { user_id, net_minor })
                .collect()
        } else {
            Vec::new()
        };

        items.push(ExpenseListItemDto {
            expense_id,
            group_id: gid,
            description,
            total_minor,
            currency_code,
            minor_exponent,
            split_type,
            version,
            created_by,
            incurred_at,
            postings,
        });
    }
    tx.rollback().await?;
    Ok((StatusCode::OK, Json(items)))
}

pub async fn create_expense(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    idem: IdempotencyKeyHeader,
    raw_body: Bytes,
) -> Result<Response, ApiError> {
    let body_hash = sha256_bytes(&raw_body);
    let req: ExpenseReq = serde_json::from_slice(&raw_body).map_err(|_| {
        ApiError::bad_request("VALIDATION_FAILED", "Invalid JSON payload for expense")
    })?;

    // 1. Pure Rust domain validation before opening any DB connection!
    let (ccy, shares, validated_tx) = validate_expense_domain(&req)?;
    let ccy_str = format_currency_code(ccy)?;
    let group_id = req.group_id.ok_or_else(|| {
        ApiError::bad_request(
            "MISSING_GROUP_ID",
            "group_id is required for group expenses",
        )
    })?;

    // 2. Single ACID transaction under app_rw_role + RLS
    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    if let Some(cached) = check_idempotency(&mut tx, auth.user_id, idem.key, &body_hash).await? {
        tx.rollback().await?;
        return Ok(cached.into_response());
    }

    // 3. Verify actor and every referenced payer/participant are active group members
    verify_active_group_member(&mut tx, group_id, auth.user_id).await?;
    for posting in validated_tx.postings() {
        verify_active_group_member(&mut tx, group_id, posting.user_id).await?;
    }

    // 4. Acquire group row lock first (monotonic ledger_version & causal Kafka order)
    let ledger_version = bump_group_ledger_version(&mut tx, group_id).await?;

    // 5. Persist expense metadata + immutable ledger tx/entries
    let expense_id = Uuid::now_v7();
    let incurred_at = req.incurred_at.unwrap_or_else(OffsetDateTime::now_utc);
    sqlx::query(
        "INSERT INTO expenses (
            id, group_id, description, total_minor, currency_code, minor_exponent,
            split_type, version, created_by, incurred_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, 1, $8, $9)",
    )
    .bind(expense_id)
    .bind(group_id)
    .bind(req.description.trim())
    .bind(req.total_minor)
    .bind(&ccy_str)
    .bind(req.minor_exponent)
    .bind(&req.split_type)
    .bind(auth.user_id.0)
    .bind(incurred_at)
    .execute(&mut *tx)
    .await?;

    let ledger_tx_id = insert_ledger_tx_and_entries(
        &mut tx,
        expense_id,
        Some(group_id),
        "EXPENSE_CREATE",
        None,
        auth.user_id,
        &validated_tx,
    )
    .await?;

    // 6. Compute & apply pairwise deltas in canonical lexicographical lock order
    let mut deltas: BTreeMap<PairwiseKey, i64> = BTreeMap::new();
    accumulate_pairwise_deltas(&mut deltas, group_id, &validated_tx)?;
    apply_pairwise_deltas(&mut tx, &deltas).await?;

    // 7. Insert Transactional Outbox event in SAME ACID transaction (zero dual writes!)
    let event_payload = json!({
        "event_id": Uuid::now_v7(),
        "group_id": group_id,
        "expense_id": expense_id,
        "ledger_tx_id": ledger_tx_id,
        "ledger_version": ledger_version,
        "currency_code": ccy_str,
    });
    insert_outbox_event(&mut tx, group_id, "expense.created.v1", &event_payload).await?;

    let resp = ExpenseResp {
        expense_id,
        version: 1,
        ledger_tx_id,
        ledger_version,
        allocations: build_allocations(&shares, &validated_tx),
    };
    save_idempotency(
        &mut tx,
        auth.user_id,
        idem.key,
        &body_hash,
        StatusCode::CREATED,
        &resp,
    )
    .await?;

    // 8. COMMIT triggers PostgreSQL DEFERRABLE trg_enforce_zero_sum!
    tx.commit().await?;

    let mut headers = HeaderMap::new();
    headers.insert(header::ETAG, header::HeaderValue::from_static("\"1\""));
    Ok((StatusCode::CREATED, headers, Json(resp)).into_response())
}

pub async fn update_expense(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    idem: IdempotencyKeyHeader,
    Path(expense_id): Path<Uuid>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, ApiError> {
    let expected_version = parse_if_match_version(&headers)?;
    let body_hash = sha256_bytes(&raw_body);
    let req: ExpenseReq = serde_json::from_slice(&raw_body).map_err(|_| {
        ApiError::bad_request("VALIDATION_FAILED", "Invalid JSON payload for expense")
    })?;

    let (ccy, shares, new_tx) = validate_expense_domain(&req)?;
    let ccy_str = format_currency_code(ccy)?;

    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    if let Some(cached) = check_idempotency(&mut tx, auth.user_id, idem.key, &body_hash).await? {
        tx.rollback().await?;
        return Ok(cached.into_response());
    }

    // RLS hides expenses from non-members -> returning 403 prevents UUID enumeration!
    let existing: Option<(Option<Uuid>, i32, bool)> = sqlx::query_as(
        "SELECT group_id, version, deleted_at IS NOT NULL FROM expenses WHERE id = $1",
    )
    .bind(expense_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (maybe_group_id, current_version, is_deleted) = existing.ok_or_else(|| {
        ApiError::forbidden("NOT_GROUP_MEMBER", "Expense inaccessible or not found")
    })?;

    let group_id = maybe_group_id.unwrap_or(NON_GROUP_SENTINEL);
    if let Some(gid) = maybe_group_id {
        verify_active_group_member(&mut tx, gid, auth.user_id).await?;
    }
    if is_deleted {
        return Err(ApiError::gone(
            "EXPENSE_DELETED",
            "Expense has already been deleted",
        ));
    }
    if current_version != expected_version {
        return Err(ApiError::version_conflict(
            expected_version,
            current_version,
        ));
    }

    // Lock group row first for consistent global lock ordering.
    let ledger_version = if let Some(gid) = maybe_group_id {
        bump_group_ledger_version(&mut tx, gid).await?
    } else {
        0
    };

    // Optimistic Concurrency Control UPDATE (`WHERE id = $1 AND version = $2`).
    let new_version: Option<i32> = sqlx::query_scalar(
        "UPDATE expenses
         SET description = $3, total_minor = $4, currency_code = $5,
             minor_exponent = $6, split_type = $7, version = version + 1, updated_at = NOW()
         WHERE id = $1 AND version = $2 AND deleted_at IS NULL
         RETURNING version",
    )
    .bind(expense_id)
    .bind(expected_version)
    .bind(req.description.trim())
    .bind(req.total_minor)
    .bind(&ccy_str)
    .bind(req.minor_exponent)
    .bind(&req.split_type)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(new_version) = new_version else {
        let latest: i32 = sqlx::query_scalar("SELECT version FROM expenses WHERE id = $1")
            .bind(expense_id)
            .fetch_one(&mut *tx)
            .await?;
        return Err(ApiError::version_conflict(expected_version, latest));
    };

    // Append-only compensating reversal + fresh revision tx (never mutates historical rows!).
    let (prior_tx_id, prior_tx) = fetch_latest_expense_ledger_tx(&mut tx, expense_id).await?;
    let reversal_tx = prior_tx.negate()?;
    insert_ledger_tx_and_entries(
        &mut tx,
        expense_id,
        maybe_group_id,
        "EXPENSE_REVERSAL",
        Some(prior_tx_id),
        auth.user_id,
        &reversal_tx,
    )
    .await?;

    let revision_tx_id = insert_ledger_tx_and_entries(
        &mut tx,
        expense_id,
        maybe_group_id,
        "EXPENSE_REVISION",
        Some(prior_tx_id),
        auth.user_id,
        &new_tx,
    )
    .await?;

    let mut deltas: BTreeMap<PairwiseKey, i64> = BTreeMap::new();
    accumulate_pairwise_deltas(&mut deltas, group_id, &reversal_tx)?;
    accumulate_pairwise_deltas(&mut deltas, group_id, &new_tx)?;
    apply_pairwise_deltas(&mut tx, &deltas).await?;

    let event_payload = json!({
        "event_id": Uuid::now_v7(),
        "group_id": group_id,
        "expense_id": expense_id,
        "ledger_tx_id": revision_tx_id,
        "ledger_version": ledger_version,
        "version": new_version,
        "currency_code": ccy_str,
    });
    insert_outbox_event(&mut tx, group_id, "expense.updated.v1", &event_payload).await?;

    let resp = ExpenseResp {
        expense_id,
        version: new_version,
        ledger_tx_id: revision_tx_id,
        ledger_version,
        allocations: build_allocations(&shares, &new_tx),
    };
    save_idempotency(
        &mut tx,
        auth.user_id,
        idem.key,
        &body_hash,
        StatusCode::OK,
        &resp,
    )
    .await?;
    tx.commit().await?;

    let mut resp_headers = HeaderMap::new();
    let etag = format!("\"{new_version}\"");
    if let Ok(val) = header::HeaderValue::from_str(&etag) {
        resp_headers.insert(header::ETAG, val);
    }
    Ok((StatusCode::OK, resp_headers, Json(resp)).into_response())
}

pub async fn delete_expense(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    idem: IdempotencyKeyHeader,
    Path(expense_id): Path<Uuid>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, ApiError> {
    let expected_version = parse_if_match_version(&headers)?;
    let body_hash = sha256_bytes(&raw_body);

    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    if let Some(cached) = check_idempotency(&mut tx, auth.user_id, idem.key, &body_hash).await? {
        tx.rollback().await?;
        return Ok(cached.into_response());
    }

    let existing: Option<(Option<Uuid>, i32, bool)> = sqlx::query_as(
        "SELECT group_id, version, deleted_at IS NOT NULL FROM expenses WHERE id = $1",
    )
    .bind(expense_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (maybe_group_id, current_version, is_deleted) = existing.ok_or_else(|| {
        ApiError::forbidden("NOT_GROUP_MEMBER", "Expense inaccessible or not found")
    })?;

    let group_id = maybe_group_id.unwrap_or(NON_GROUP_SENTINEL);
    if let Some(gid) = maybe_group_id {
        verify_active_group_member(&mut tx, gid, auth.user_id).await?;
    }
    if is_deleted {
        return Err(ApiError::gone(
            "EXPENSE_DELETED",
            "Expense has already been deleted",
        ));
    }
    if current_version != expected_version {
        return Err(ApiError::version_conflict(
            expected_version,
            current_version,
        ));
    }

    let ledger_version = if let Some(gid) = maybe_group_id {
        bump_group_ledger_version(&mut tx, gid).await?
    } else {
        0
    };

    let new_version: Option<i32> = sqlx::query_scalar(
        "UPDATE expenses
         SET deleted_at = NOW(), version = version + 1, updated_at = NOW()
         WHERE id = $1 AND version = $2 AND deleted_at IS NULL
         RETURNING version",
    )
    .bind(expense_id)
    .bind(expected_version)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(new_version) = new_version else {
        let latest: i32 = sqlx::query_scalar("SELECT version FROM expenses WHERE id = $1")
            .bind(expense_id)
            .fetch_one(&mut *tx)
            .await?;
        return Err(ApiError::version_conflict(expected_version, latest));
    };

    let (prior_tx_id, prior_tx) = fetch_latest_expense_ledger_tx(&mut tx, expense_id).await?;
    let reversal_tx = prior_tx.negate()?;
    let reversal_tx_id = insert_ledger_tx_and_entries(
        &mut tx,
        expense_id,
        maybe_group_id,
        "EXPENSE_REVERSAL",
        Some(prior_tx_id),
        auth.user_id,
        &reversal_tx,
    )
    .await?;

    let mut deltas: BTreeMap<PairwiseKey, i64> = BTreeMap::new();
    accumulate_pairwise_deltas(&mut deltas, group_id, &reversal_tx)?;
    apply_pairwise_deltas(&mut tx, &deltas).await?;

    let event_payload = json!({
        "event_id": Uuid::now_v7(),
        "group_id": group_id,
        "expense_id": expense_id,
        "ledger_tx_id": reversal_tx_id,
        "ledger_version": ledger_version,
        "version": new_version,
    });
    insert_outbox_event(&mut tx, group_id, "expense.deleted.v1", &event_payload).await?;

    let resp = DeleteExpenseResp {
        expense_id,
        version: new_version,
        reversal_tx_id,
        ledger_version,
        deleted: true,
    };
    save_idempotency(
        &mut tx,
        auth.user_id,
        idem.key,
        &body_hash,
        StatusCode::OK,
        &resp,
    )
    .await?;
    tx.commit().await?;

    Ok((StatusCode::OK, Json(resp)).into_response())
}

#[derive(Debug, Deserialize)]
pub struct SettlementReq {
    pub group_id: Uuid,
    pub from_user_id: Uuid,
    pub to_user_id: Uuid,
    pub amount_minor: i64,
    pub currency_code: String,
    #[serde(default = "default_minor_exponent")]
    pub minor_exponent: i16,
    #[serde(default = "default_settlement_note")]
    pub note: String,
}

fn default_settlement_note() -> String {
    "Settlement payment".to_owned()
}

#[derive(Debug, Serialize)]
pub struct SettlementResp {
    pub settlement_expense_id: Uuid,
    pub ledger_tx_id: Uuid,
    pub ledger_version: i64,
}

pub async fn create_settlement(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    idem: IdempotencyKeyHeader,
    raw_body: Bytes,
) -> Result<Response, ApiError> {
    let body_hash = sha256_bytes(&raw_body);
    let req: SettlementReq = serde_json::from_slice(&raw_body).map_err(|_| {
        ApiError::bad_request("VALIDATION_FAILED", "Invalid JSON payload for settlement")
    })?;

    if req.amount_minor <= 0 {
        return Err(ApiError::bad_request(
            "NON_POSITIVE_AMOUNT",
            "Settlement amount_minor must be strictly positive",
        ));
    }
    if req.from_user_id == req.to_user_id {
        return Err(ApiError::bad_request(
            "INVALID_SETTLEMENT",
            "from_user_id and to_user_id must differ",
        ));
    }
    if !matches!(req.minor_exponent, 0 | 2 | 3) {
        return Err(ApiError::bad_request(
            "INVALID_CURRENCY",
            "minor_exponent must be 0, 2, or 3",
        ));
    }
    let ccy = parse_currency_code(&req.currency_code)?;
    let ccy_str = format_currency_code(ccy)?;

    // Debtor (`from_user_id`) pays creditor (`to_user_id`):
    // debtor receives +amount_minor (debt shrinks), creditor receives -amount_minor (credit shrinks).
    let neg_amount = req
        .amount_minor
        .checked_neg()
        .ok_or_else(|| ApiError::bad_request("INTEGER_OVERFLOW", "Amount overflow"))?;
    let validated_tx = ValidatedLedgerTx::try_new(
        ccy,
        vec![
            LedgerPosting {
                user_id: UserId(req.from_user_id),
                net_minor: req.amount_minor,
            },
            LedgerPosting {
                user_id: UserId(req.to_user_id),
                net_minor: neg_amount,
            },
        ],
    )?;

    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    if let Some(cached) = check_idempotency(&mut tx, auth.user_id, idem.key, &body_hash).await? {
        tx.rollback().await?;
        return Ok(cached.into_response());
    }

    verify_active_group_member(&mut tx, req.group_id, auth.user_id).await?;
    verify_active_group_member(&mut tx, req.group_id, UserId(req.from_user_id)).await?;
    verify_active_group_member(&mut tx, req.group_id, UserId(req.to_user_id)).await?;

    let ledger_version = bump_group_ledger_version(&mut tx, req.group_id).await?;
    let expense_id = Uuid::now_v7();
    let note = req.note.trim();
    let desc = if note.is_empty() || note.chars().count() > 255 {
        "Settlement payment"
    } else {
        note
    };

    sqlx::query(
        "INSERT INTO expenses (
            id, group_id, description, total_minor, currency_code, minor_exponent,
            split_type, version, created_by
         ) VALUES ($1, $2, $3, $4, $5, $6, 'SETTLEMENT', 1, $7)",
    )
    .bind(expense_id)
    .bind(req.group_id)
    .bind(desc)
    .bind(req.amount_minor)
    .bind(&ccy_str)
    .bind(req.minor_exponent)
    .bind(auth.user_id.0)
    .execute(&mut *tx)
    .await?;

    let ledger_tx_id = insert_ledger_tx_and_entries(
        &mut tx,
        expense_id,
        Some(req.group_id),
        "SETTLEMENT",
        None,
        auth.user_id,
        &validated_tx,
    )
    .await?;

    let mut deltas: BTreeMap<PairwiseKey, i64> = BTreeMap::new();
    accumulate_pairwise_deltas(&mut deltas, req.group_id, &validated_tx)?;
    apply_pairwise_deltas(&mut tx, &deltas).await?;

    let event_payload = json!({
        "event_id": Uuid::now_v7(),
        "group_id": req.group_id,
        "expense_id": expense_id,
        "ledger_tx_id": ledger_tx_id,
        "ledger_version": ledger_version,
        "currency_code": ccy_str,
    });
    insert_outbox_event(
        &mut tx,
        req.group_id,
        "settlement.created.v1",
        &event_payload,
    )
    .await?;

    let resp = SettlementResp {
        settlement_expense_id: expense_id,
        ledger_tx_id,
        ledger_version,
    };
    save_idempotency(
        &mut tx,
        auth.user_id,
        idem.key,
        &body_hash,
        StatusCode::CREATED,
        &resp,
    )
    .await?;
    tx.commit().await?;

    Ok((StatusCode::CREATED, Json(resp)).into_response())
}
