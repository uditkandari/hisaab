//! HTTP API server library crate exposing `build_router` for both the binary
//! entrypoint and integration tests.

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

pub mod auth;
pub mod cache;
pub mod config;
pub mod db;
pub mod error;
pub mod handlers;
pub mod metrics;
pub mod s3;

use axum::Router;
use axum::http::{HeaderName, HeaderValue, Method, header};
use axum::middleware;
use axum::routing::{delete, get, post, put};
use tower_http::cors::CorsLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::trace::TraceLayer;

use crate::config::AppState;

const MAX_JSON_BODY_BYTES: usize = 1_048_576; // 1 MiB per DOC-06 STRIDE DoS controls

pub fn build_router(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("http://localhost:5173"),
            HeaderValue::from_static("http://127.0.0.1:5173"),
        ])
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::IF_MATCH,
            header::IF_NONE_MATCH,
            HeaderName::from_static("idempotency-key"),
        ])
        .expose_headers([header::ETAG, HeaderName::from_static("x-cache")]);

    let metrics = state.metrics.clone();
    let metrics_route = Router::new()
        .route("/metrics", get(metrics::metrics_handler))
        .with_state(metrics.clone());

    Router::new()
        .route("/healthz", get(handlers::health::healthz))
        .route("/readyz", get(handlers::health::readyz))
        .route(
            "/v1/dev/session",
            post(handlers::dev_auth::create_dev_session),
        )
        .route(
            "/v1/groups",
            get(handlers::groups::list_groups).post(handlers::groups::create_group),
        )
        .route(
            "/v1/groups/{gid}/members",
            post(handlers::groups::add_group_member),
        )
        .route(
            "/v1/groups/{gid}/members/{uid}",
            delete(handlers::groups::remove_group_member),
        )
        .route(
            "/v1/groups/{gid}/balances",
            get(handlers::groups::get_group_balances),
        )
        .route(
            "/v1/groups/{gid}/expenses",
            get(handlers::expenses::list_group_expenses),
        )
        .route("/v1/expenses", post(handlers::expenses::create_expense))
        .route(
            "/v1/expenses/{eid}",
            put(handlers::expenses::update_expense),
        )
        .route(
            "/v1/expenses/{eid}",
            delete(handlers::expenses::delete_expense),
        )
        .route(
            "/v1/settlements",
            post(handlers::expenses::create_settlement),
        )
        .route(
            "/v1/expenses/{eid}/receipts/presign",
            post(handlers::receipts::presign_receipt_upload),
        )
        .route("/v1/sync/delta", get(handlers::sync::sync_delta))
        .layer(middleware::from_fn_with_state(
            metrics,
            metrics::red_metrics_middleware,
        ))
        .layer(RequestBodyLimitLayer::new(MAX_JSON_BODY_BYTES))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
        .merge(metrics_route)
}
