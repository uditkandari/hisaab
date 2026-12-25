//! Liveness (`/healthz`) and readiness (`/readyz`) probe handlers.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;

use crate::config::AppState;

#[derive(Debug, Serialize)]
pub struct HealthResp {
    pub status: &'static str,
}

pub async fn healthz() -> (StatusCode, Json<HealthResp>) {
    (StatusCode::OK, Json(HealthResp { status: "ok" }))
}

pub async fn readyz(State(state): State<AppState>) -> (StatusCode, Json<HealthResp>) {
    match sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pool)
        .await
    {
        Ok(_) => (StatusCode::OK, Json(HealthResp { status: "ready" })),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(HealthResp {
                status: "not_ready",
            }),
        ),
    }
}
