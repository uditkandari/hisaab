//! Strictly dev-gated session endpoint (`POST /v1/dev/session`).
//!
//! Disabled (`404 Not Found`) unless `DEV_AUTH_ENABLED=true` configures
//! `AppState::dev_signer`. Issues a real EdDSA-signed JWT verified by the exact
//! same `AuthenticatedUser` middleware and PostgreSQL RLS policies.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use jsonwebtoken::{Algorithm, Header, encode};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::config::AppState;
use crate::error::ApiError;

#[derive(Debug, Deserialize)]
pub struct DevSessionReq {
    pub email: String,
    pub display_name: String,
}

#[derive(Debug, Serialize)]
pub struct DevUserDto {
    pub user_id: Uuid,
    pub email: String,
    pub display_name: String,
}

#[derive(Debug, Serialize)]
pub struct DevSessionResp {
    pub token: String,
    pub user: DevUserDto,
}

#[derive(Debug, Serialize)]
struct DevClaims {
    sub: String,
    iss: String,
    aud: String,
    exp: u64,
}

pub async fn create_dev_session(
    State(state): State<AppState>,
    Json(req): Json<DevSessionReq>,
) -> Result<(StatusCode, Json<DevSessionResp>), ApiError> {
    // Fail-closed: 404 when DEV_AUTH_ENABLED is not explicitly enabled.
    let signer = state
        .dev_signer
        .as_deref()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "NOT_FOUND", "Not Found"))?;

    let email = req.email.trim().to_ascii_lowercase();
    let display_name = req.display_name.trim();
    if email.is_empty() || !email.contains('@') || email.len() > 254 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_FAILED",
            "Provide a valid email address",
        ));
    }
    if display_name.is_empty() || display_name.chars().count() > 120 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_FAILED",
            "display_name must be 1..=120 characters",
        ));
    }

    let new_id = Uuid::now_v7();
    let (user_id, stored_email, stored_name): (Uuid, String, String) = sqlx::query_as(
        "INSERT INTO users (id, email, display_name, is_ghost, default_ccy)
         VALUES ($1, $2, $3, FALSE, 'USD')
         ON CONFLICT (email)
         DO UPDATE SET display_name = EXCLUDED.display_name, is_ghost = FALSE
         RETURNING id, email::TEXT, display_name",
    )
    .bind(new_id)
    .bind(&email)
    .bind(display_name)
    .fetch_one(&state.pool)
    .await?;

    let exp_i64 = OffsetDateTime::now_utc().unix_timestamp() + 86_400;
    let exp = u64::try_from(exp_i64.max(0))
        .map_err(|_| ApiError::internal("Invalid system clock timestamp"))?;
    let claims = DevClaims {
        sub: user_id.to_string(),
        iss: signer.issuer.clone(),
        aud: signer.audience.clone(),
        exp,
    };
    let token = encode(
        &Header::new(Algorithm::EdDSA),
        &claims,
        &signer.encoding_key,
    )
    .map_err(|_| ApiError::internal("Failed to sign dev JWT"))?;

    Ok((
        StatusCode::OK,
        Json(DevSessionResp {
            token,
            user: DevUserDto {
                user_id,
                email: stored_email,
                display_name: stored_name,
            },
        }),
    ))
}
