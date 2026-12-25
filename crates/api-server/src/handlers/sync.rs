//! Offline-first delta sync endpoint (`GET /v1/sync/delta?cursor={ver}`).

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::AuthenticatedUser;
use crate::config::AppState;
use crate::db::begin_rls_tx;
use crate::error::ApiError;

#[derive(Debug, Deserialize)]
pub struct SyncDeltaQuery {
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SyncGroupDto {
    pub group_id: Uuid,
    pub name: String,
    pub ledger_version: i64,
}

#[derive(Debug, Serialize)]
pub struct SyncExpenseDto {
    pub expense_id: Uuid,
    pub group_id: Option<Uuid>,
    pub description: String,
    pub total_minor: i64,
    pub currency_code: String,
    pub version: i32,
    pub deleted: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Serialize)]
pub struct SyncDeltaResp {
    pub cursor: i64,
    pub next_cursor: i64,
    pub groups: Vec<SyncGroupDto>,
    pub expenses: Vec<SyncExpenseDto>,
}

type SyncExpenseRow = (
    Uuid,
    Option<Uuid>,
    String,
    i64,
    String,
    i32,
    bool,
    OffsetDateTime,
);

pub async fn sync_delta(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    Query(query): Query<SyncDeltaQuery>,
) -> Result<(StatusCode, Json<SyncDeltaResp>), ApiError> {
    let cursor: i64 = match query.cursor.as_deref() {
        None | Some("") => 0,
        Some(raw) => {
            let parsed = raw.parse::<i64>().map_err(|_| {
                ApiError::bad_request("INVALID_CURSOR", "cursor must be a non-negative integer")
            })?;
            if parsed < 0 {
                return Err(ApiError::bad_request(
                    "INVALID_CURSOR",
                    "cursor must be >= 0",
                ));
            }
            parsed
        }
    };

    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;

    let group_rows: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT g.id, g.name, g.ledger_version
         FROM groups g
         JOIN group_members gm ON gm.group_id = g.id
         WHERE gm.user_id = $1 AND gm.left_at IS NULL AND g.ledger_version > $2
         ORDER BY g.ledger_version ASC",
    )
    .bind(auth.user_id.0)
    .bind(cursor)
    .fetch_all(&mut *tx)
    .await?;

    let group_ids: Vec<Uuid> = group_rows.iter().map(|(id, _, _)| *id).collect();
    let next_cursor = group_rows
        .iter()
        .map(|(_, _, ver)| *ver)
        .max()
        .unwrap_or(cursor);

    // PostgreSQL FORCE RLS on `expenses` enforces isolation as a second layer.
    let expense_rows: Vec<SyncExpenseRow> = if group_ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            "SELECT id, group_id, description, total_minor, currency_code,
                        version, deleted_at IS NOT NULL, updated_at
                 FROM expenses
                 WHERE group_id = ANY($1)
                 ORDER BY updated_at ASC, id ASC",
        )
        .bind(&group_ids)
        .fetch_all(&mut *tx)
        .await?
    };
    tx.rollback().await?;

    let groups = group_rows
        .into_iter()
        .map(|(group_id, name, ledger_version)| SyncGroupDto {
            group_id,
            name,
            ledger_version,
        })
        .collect();
    let expenses = expense_rows
        .into_iter()
        .map(
            |(
                expense_id,
                group_id,
                description,
                total_minor,
                currency_code,
                version,
                deleted,
                updated_at,
            )| {
                SyncExpenseDto {
                    expense_id,
                    group_id,
                    description,
                    total_minor,
                    currency_code,
                    version,
                    deleted,
                    updated_at,
                }
            },
        )
        .collect();

    Ok((
        StatusCode::OK,
        Json(SyncDeltaResp {
            cursor,
            next_cursor,
            groups,
            expenses,
        }),
    ))
}
