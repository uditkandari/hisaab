//! Group lifecycle, membership (including Ghost Users), and balance endpoints.

use std::collections::BTreeMap;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use ledger_core::{SolverAlgorithm, UserId, simplify_debts};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::{AuthenticatedUser, IdempotencyKeyHeader, sha256_bytes};
use crate::cache::{
    DEFAULT_CACHE_TTL_SECS, FlightRole, cas_set_cached_balances, get_cached_balances,
};
use crate::config::AppState;
use crate::db::{
    begin_rls_tx, check_idempotency, format_currency_code, parse_currency_code, save_idempotency,
    verify_active_group_member,
};
use crate::error::ApiError;

#[derive(Debug, Deserialize)]
pub struct CreateGroupReq {
    pub name: String,
    #[serde(default = "default_usd")]
    pub default_ccy: String,
    #[serde(default = "default_true")]
    pub simplify_debts: bool,
}

fn default_usd() -> String {
    "USD".to_owned()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
pub struct GroupResp {
    pub group_id: Uuid,
    pub name: String,
    pub default_ccy: String,
    pub simplify_debts: bool,
    pub ledger_version: i64,
}

#[derive(Debug, Serialize)]
pub struct GroupMemberSummaryDto {
    pub user_id: Uuid,
    pub display_name: String,
    pub email: Option<String>,
    pub is_ghost: bool,
    pub role: String,
}

#[derive(Debug, Serialize)]
pub struct GroupSummaryDto {
    pub group_id: Uuid,
    pub name: String,
    pub default_ccy: String,
    pub simplify_debts: bool,
    pub ledger_version: i64,
    pub members: Vec<GroupMemberSummaryDto>,
}

/// Lists all active groups the authenticated user belongs to, along with active members.
pub async fn list_groups(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
) -> Result<(StatusCode, Json<Vec<GroupSummaryDto>>), ApiError> {
    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    let group_rows: Vec<(Uuid, String, String, bool, i64)> = sqlx::query_as(
        "SELECT g.id, g.name, g.default_ccy, g.simplify_debts, g.ledger_version
         FROM groups g
         JOIN group_members gm ON gm.group_id = g.id
         WHERE gm.user_id = $1 AND gm.left_at IS NULL AND g.archived_at IS NULL
         ORDER BY g.created_at DESC, g.id DESC",
    )
    .bind(auth.user_id.0)
    .fetch_all(&mut *tx)
    .await?;

    let mut result = Vec::with_capacity(group_rows.len());
    for (group_id, name, default_ccy, simplify_debts, ledger_version) in group_rows {
        let member_rows: Vec<(Uuid, String, Option<String>, bool, String)> = sqlx::query_as(
            "SELECT u.id, u.display_name, u.email::TEXT, u.is_ghost, gm.role
             FROM group_members gm
             JOIN users u ON u.id = gm.user_id
             WHERE gm.group_id = $1 AND gm.left_at IS NULL
             ORDER BY u.id ASC",
        )
        .bind(group_id)
        .fetch_all(&mut *tx)
        .await?;
        let members = member_rows
            .into_iter()
            .map(
                |(user_id, display_name, email, is_ghost, role)| GroupMemberSummaryDto {
                    user_id,
                    display_name,
                    email,
                    is_ghost,
                    role,
                },
            )
            .collect();
        result.push(GroupSummaryDto {
            group_id,
            name,
            default_ccy,
            simplify_debts,
            ledger_version,
            members,
        });
    }
    tx.rollback().await?;
    Ok((StatusCode::OK, Json(result)))
}

pub async fn create_group(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    idem: IdempotencyKeyHeader,
    raw_body: Bytes,
) -> Result<Response, ApiError> {
    let body_hash = sha256_bytes(&raw_body);
    let req: CreateGroupReq = serde_json::from_slice(&raw_body).map_err(|_| {
        ApiError::bad_request("VALIDATION_FAILED", "Invalid JSON payload for group")
    })?;

    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_FAILED",
            "Group name must be 1..=120 characters",
        ));
    }
    let ccy = parse_currency_code(&req.default_ccy)?;
    let ccy_str = format_currency_code(ccy)?;

    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    if let Some(cached) = check_idempotency(&mut tx, auth.user_id, idem.key, &body_hash).await? {
        tx.rollback().await?;
        return Ok(cached.into_response());
    }

    let group_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO groups (id, name, simplify_debts, default_ccy, ledger_version, created_by)
         VALUES ($1, $2, $3, $4, 0, $5)",
    )
    .bind(group_id)
    .bind(name)
    .bind(req.simplify_debts)
    .bind(&ccy_str)
    .bind(auth.user_id.0)
    .execute(&mut *tx)
    .await?;

    sqlx::query("INSERT INTO group_members (group_id, user_id, role) VALUES ($1, $2, 'ADMIN')")
        .bind(group_id)
        .bind(auth.user_id.0)
        .execute(&mut *tx)
        .await?;

    let resp = GroupResp {
        group_id,
        name: name.to_owned(),
        default_ccy: ccy_str,
        simplify_debts: req.simplify_debts,
        ledger_version: 0,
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

#[derive(Debug, Deserialize)]
pub struct AddMemberReq {
    pub user_id: Option<Uuid>,
    pub email: Option<String>,
    pub phone_e164: Option<String>,
    pub display_name: Option<String>,
    #[serde(default = "default_member_role")]
    pub role: String,
}

fn default_member_role() -> String {
    "MEMBER".to_owned()
}

#[derive(Debug, Serialize)]
pub struct AddMemberResp {
    pub group_id: Uuid,
    pub user_id: Uuid,
    pub role: String,
    pub is_ghost: bool,
}

pub async fn add_group_member(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    idem: IdempotencyKeyHeader,
    Path(group_id): Path<Uuid>,
    raw_body: Bytes,
) -> Result<Response, ApiError> {
    let body_hash = sha256_bytes(&raw_body);
    let req: AddMemberReq = serde_json::from_slice(&raw_body).map_err(|_| {
        ApiError::bad_request("VALIDATION_FAILED", "Invalid JSON payload for member")
    })?;

    if req.role != "ADMIN" && req.role != "MEMBER" {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_FAILED",
            "Role must be ADMIN or MEMBER",
        ));
    }

    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    if let Some(cached) = check_idempotency(&mut tx, auth.user_id, idem.key, &body_hash).await? {
        tx.rollback().await?;
        return Ok(cached.into_response());
    }

    verify_active_group_member(&mut tx, group_id, auth.user_id).await?;

    let (target_user_id, is_ghost) = if let Some(existing_id) = req.user_id {
        let ghost: Option<bool> = sqlx::query_scalar("SELECT is_ghost FROM users WHERE id = $1")
            .bind(existing_id)
            .fetch_optional(&mut *tx)
            .await?;
        let is_ghost = ghost
            .ok_or_else(|| ApiError::bad_request("USER_NOT_FOUND", "Referenced user not found"))?;
        (existing_id, is_ghost)
    } else {
        let email = req
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let phone = req
            .phone_e164
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if email.is_none() && phone.is_none() {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "VALIDATION_FAILED",
                "Provide user_id or email/phone_e164 for ghost user creation",
            ));
        }
        let existing: Option<(Uuid, bool)> = if let Some(e) = email {
            sqlx::query_as("SELECT id, is_ghost FROM users WHERE email = $1")
                .bind(e)
                .fetch_optional(&mut *tx)
                .await?
        } else {
            sqlx::query_as("SELECT id, is_ghost FROM users WHERE phone_e164 = $1")
                .bind(phone)
                .fetch_optional(&mut *tx)
                .await?
        };

        if let Some(found) = existing {
            found
        } else {
            let display_name = req
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().count() <= 120)
                .unwrap_or("Invited User");
            let new_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO users (id, email, phone_e164, display_name, is_ghost)
                 VALUES ($1, $2, $3, $4, TRUE)",
            )
            .bind(new_id)
            .bind(email)
            .bind(phone)
            .bind(display_name)
            .execute(&mut *tx)
            .await?;
            (new_id, true)
        }
    };

    let existing_member: Option<(bool,)> = sqlx::query_as(
        "SELECT left_at IS NULL FROM group_members WHERE group_id = $1 AND user_id = $2",
    )
    .bind(group_id)
    .bind(target_user_id)
    .fetch_optional(&mut *tx)
    .await?;

    match existing_member {
        Some((true,)) => {
            return Err(ApiError::conflict(
                "ALREADY_MEMBER",
                "User is already an active member of this group",
            ));
        }
        Some((false,)) => {
            sqlx::query(
                "UPDATE group_members SET left_at = NULL, role = $3
                 WHERE group_id = $1 AND user_id = $2",
            )
            .bind(group_id)
            .bind(target_user_id)
            .bind(&req.role)
            .execute(&mut *tx)
            .await?;
        }
        None => {
            sqlx::query("INSERT INTO group_members (group_id, user_id, role) VALUES ($1, $2, $3)")
                .bind(group_id)
                .bind(target_user_id)
                .bind(&req.role)
                .execute(&mut *tx)
                .await?;
        }
    }

    let resp = AddMemberResp {
        group_id,
        user_id: target_user_id,
        role: req.role,
        is_ghost,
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

pub async fn remove_group_member(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    Path((group_id, target_user_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    verify_active_group_member(&mut tx, group_id, auth.user_id).await?;

    // Check target member has strictly zero net balance in every currency inside this group.
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT currency_code,
                COALESCE(SUM(CASE WHEN user_a = $2 THEN net_minor ELSE -net_minor END), 0)::BIGINT
         FROM pairwise_balances
         WHERE group_id = $1 AND (user_a = $2 OR user_b = $2)
         GROUP BY currency_code",
    )
    .bind(group_id)
    .bind(target_user_id)
    .fetch_all(&mut *tx)
    .await?;

    if rows.iter().any(|(_, net)| *net != 0) {
        return Err(ApiError::conflict(
            "NON_ZERO_BALANCE_CANNOT_LEAVE",
            "Member must settle all balances to zero before leaving the group",
        ));
    }

    let updated = sqlx::query(
        "UPDATE group_members SET left_at = NOW()
         WHERE group_id = $1 AND user_id = $2 AND left_at IS NULL",
    )
    .bind(group_id)
    .bind(target_user_id)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "MEMBER_NOT_FOUND",
            "Active group membership not found",
        ));
    }

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize)]
pub struct UserBalanceDto {
    pub user_id: Uuid,
    pub net_minor: i64,
}

#[derive(Debug, Serialize)]
pub struct SimplifiedTransferDto {
    pub from_user_id: Uuid,
    pub to_user_id: Uuid,
    pub amount_minor: i64,
}

#[derive(Debug, Serialize)]
pub struct CurrencyBalancesDto {
    pub currency_code: String,
    pub net_balances: Vec<UserBalanceDto>,
    pub simplified_transfers: Vec<SimplifiedTransferDto>,
    pub algorithm_used: &'static str,
}

#[derive(Debug, Serialize)]
pub struct GroupBalancesResp {
    pub group_id: Uuid,
    pub ledger_version: i64,
    pub currencies: Vec<CurrencyBalancesDto>,
}

pub async fn get_group_balances(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    Path(group_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // 1. Mandatory BOLA authorization BEFORE touching cache or balance rows.
    let mut auth_tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    verify_active_group_member(&mut auth_tx, group_id, auth.user_id).await?;
    auth_tx.rollback().await?;

    // 2. Valkey cache-aside read (sub-15ms hot path).
    if let Some(mut valkey) = state.valkey.clone()
        && let Ok(Some(cached_json)) = get_cached_balances(&mut valkey, group_id).await
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&cached_json)
        && let Some(cached_ver) = parsed.get("ledger_version").and_then(|v| v.as_i64())
    {
        let etag = format!("\"v{cached_ver}\"");
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert("x-cache", header::HeaderValue::from_static("HIT"));
        if let Ok(val) = header::HeaderValue::from_str(&etag) {
            resp_headers.insert(header::ETAG, val);
        }
        if let Some(inm) = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok())
            && (inm.trim() == etag || inm.trim() == "*")
        {
            return Ok((StatusCode::NOT_MODIFIED, resp_headers).into_response());
        }
        resp_headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        );
        return Ok((StatusCode::OK, resp_headers, cached_json).into_response());
    }

    // 3. Cache miss -> Singleflight coalescing (at most 1 DB computation per group per pod).
    let pool = state.pool.clone();
    let actor = auth.user_id;
    let valkey_opt = state.valkey.clone();
    let ((ledger_version, payload_json), role) = state
        .singleflight
        .execute(group_id, move || async move {
            let resp = load_group_balances_from_db(&pool, actor, group_id)
                .await
                .map_err(|e| e.title.to_owned())?;
            let json = serde_json::to_string(&resp)
                .map_err(|_| "Failed to serialize balances".to_owned())?;
            if let Some(mut valkey) = valkey_opt {
                let _ = cas_set_cached_balances(
                    &mut valkey,
                    group_id,
                    resp.ledger_version,
                    &json,
                    DEFAULT_CACHE_TTL_SECS,
                )
                .await;
            }
            Ok((resp.ledger_version, json))
        })
        .await
        .map_err(|_| ApiError::internal("Failed to load group balances"))?;

    let etag = format!("\"v{ledger_version}\"");
    let cache_hdr = match role {
        FlightRole::Leader => "MISS",
        FlightRole::Follower => "SINGLEFLIGHT",
    };
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert("x-cache", header::HeaderValue::from_static(cache_hdr));
    if let Ok(val) = header::HeaderValue::from_str(&etag) {
        resp_headers.insert(header::ETAG, val);
    }
    if let Some(inm) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        && (inm.trim() == etag || inm.trim() == "*")
    {
        return Ok((StatusCode::NOT_MODIFIED, resp_headers).into_response());
    }
    resp_headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    Ok((StatusCode::OK, resp_headers, payload_json).into_response())
}

async fn load_group_balances_from_db(
    pool: &sqlx::PgPool,
    actor: UserId,
    group_id: Uuid,
) -> Result<GroupBalancesResp, ApiError> {
    let mut tx = begin_rls_tx(pool, actor).await?;
    verify_active_group_member(&mut tx, group_id, actor).await?;

    let ledger_version: i64 = sqlx::query_scalar("SELECT ledger_version FROM groups WHERE id = $1")
        .bind(group_id)
        .fetch_one(&mut *tx)
        .await?;

    let pairwise_rows: Vec<(Uuid, Uuid, String, i64)> = sqlx::query_as(
        "SELECT user_a, user_b, currency_code, net_minor
         FROM pairwise_balances
         WHERE group_id = $1 AND net_minor <> 0",
    )
    .bind(group_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;

    let mut per_currency: BTreeMap<String, BTreeMap<UserId, i64>> = BTreeMap::new();
    for (user_a, user_b, ccy, net_minor) in pairwise_rows {
        let bucket = per_currency.entry(ccy).or_default();
        // net_minor > 0 means user_b owes user_a (+user_a, -user_b)
        let a_entry = bucket.entry(UserId(user_a)).or_insert(0);
        *a_entry = a_entry
            .checked_add(net_minor)
            .ok_or_else(|| ApiError::internal("Balance overflow"))?;
        let neg = net_minor
            .checked_neg()
            .ok_or_else(|| ApiError::internal("Balance overflow"))?;
        let b_entry = bucket.entry(UserId(user_b)).or_insert(0);
        *b_entry = b_entry
            .checked_add(neg)
            .ok_or_else(|| ApiError::internal("Balance overflow"))?;
    }

    let mut currencies = Vec::with_capacity(per_currency.len());
    for (ccy, users_map) in per_currency {
        let net_list: Vec<(UserId, i64)> =
            users_map.into_iter().filter(|(_, net)| *net != 0).collect();
        let simplified = simplify_debts(&net_list)?;
        let algorithm_used = match simplified.algorithm {
            SolverAlgorithm::ExactBitmaskDp => "EXACT_BITMASK_DP",
            SolverAlgorithm::TwoHeapGreedy => "TWO_HEAP_GREEDY",
        };
        let net_balances = net_list
            .into_iter()
            .map(|(u, net_minor)| UserBalanceDto {
                user_id: u.0,
                net_minor,
            })
            .collect();
        let simplified_transfers = simplified
            .transfers
            .into_iter()
            .map(|t| SimplifiedTransferDto {
                from_user_id: t.from.0,
                to_user_id: t.to.0,
                amount_minor: t.amount_minor,
            })
            .collect();
        currencies.push(CurrencyBalancesDto {
            currency_code: ccy,
            net_balances,
            simplified_transfers,
            algorithm_used,
        });
    }

    Ok(GroupBalancesResp {
        group_id,
        ledger_version,
        currencies,
    })
}
