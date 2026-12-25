//! Direct-to-MinIO receipt pre-signed PUT URL endpoint.
//!
//! Zero receipt bytes pass through Axum; full signed URLs are never logged.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::AuthenticatedUser;
use crate::config::AppState;
use crate::db::{begin_rls_tx, verify_active_group_member};
use crate::error::ApiError;
use crate::s3::presign_put_object;

const MAX_RECEIPT_BYTES: i32 = 10_485_760; // 10 MiB

#[derive(Debug, Deserialize)]
pub struct PresignReceiptReq {
    pub mime_type: String,
    pub size_bytes: i32,
}

#[derive(Debug, Serialize)]
pub struct PresignReceiptResp {
    pub receipt_id: Uuid,
    pub object_key: String,
    pub upload_url: String,
    pub expires_in_secs: u64,
}

pub async fn presign_receipt_upload(
    State(state): State<AppState>,
    auth: AuthenticatedUser,
    Path(expense_id): Path<Uuid>,
    Json(req): Json<PresignReceiptReq>,
) -> Result<(StatusCode, Json<PresignReceiptResp>), ApiError> {
    let ext = match req.mime_type.as_str() {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        _ => {
            return Err(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "UNSUPPORTED_MIME",
                "Receipt mime_type must be image/jpeg, image/png, or image/webp",
            ));
        }
    };

    if req.size_bytes <= 0 || req.size_bytes > MAX_RECEIPT_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            "Receipt size_bytes must be between 1 and 10485760 bytes",
        ));
    }

    let mut tx = begin_rls_tx(&state.pool, auth.user_id).await?;
    let maybe_group_id: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT group_id FROM expenses WHERE id = $1 AND deleted_at IS NULL")
            .bind(expense_id)
            .fetch_optional(&mut *tx)
            .await?;

    let group_opt = maybe_group_id.ok_or_else(|| {
        ApiError::forbidden("NOT_GROUP_MEMBER", "Expense inaccessible or not found")
    })?;
    if let Some(gid) = group_opt {
        verify_active_group_member(&mut tx, gid, auth.user_id).await?;
    }

    let receipt_id = Uuid::now_v7();
    let object_key = format!("expenses/{expense_id}/{receipt_id}.{ext}");

    sqlx::query(
        "INSERT INTO receipts (id, expense_id, s3_object_key, mime_type, size_bytes, ocr_status)
         VALUES ($1, $2, $3, $4, $5, 'PENDING')",
    )
    .bind(receipt_id)
    .bind(expense_id)
    .bind(&object_key)
    .bind(&req.mime_type)
    .bind(req.size_bytes)
    .execute(&mut *tx)
    .await?;

    let upload_url = presign_put_object(
        &state.s3,
        &object_key,
        &req.mime_type,
        OffsetDateTime::now_utc(),
    )?;
    tx.commit().await?;

    Ok((
        StatusCode::OK,
        Json(PresignReceiptResp {
            receipt_id,
            object_key,
            upload_url,
            expires_in_secs: state.s3.presign_ttl_secs,
        }),
    ))
}
