//! HTTP API server binary entrypoint.

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;

use api_server::auth::JwtVerifier;
use api_server::build_router;
use api_server::config::{AppState, S3Config};
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,api_server=debug")),
        )
        .init();

    let database_url = std::env::var("DATABASE_URL")?;
    let pool = PgPoolOptions::new()
        .max_connections(20)
        .connect(&database_url)
        .await?;

    let issuer = std::env::var("OIDC_ISSUER_URL")
        .unwrap_or_else(|_| "http://localhost:8080/realms/hisaab".to_owned());
    let audience = std::env::var("OIDC_AUDIENCE").unwrap_or_else(|_| "hisaab-api".to_owned());

    let jwt_verifier = if let Ok(pem) = std::env::var("JWT_ED25519_PUBLIC_KEY_PEM") {
        JwtVerifier::from_ed_pem(pem.as_bytes(), &issuer, &audience)
            .map_err(|e| format!("failed to load EdDSA public key: {}", e.title))?
    } else if let Ok(pem) = std::env::var("JWT_RSA_PUBLIC_KEY_PEM") {
        JwtVerifier::from_rsa_pem(pem.as_bytes(), &issuer, &audience)
            .map_err(|e| format!("failed to load RS256 public key: {}", e.title))?
    } else {
        return Err("Set JWT_ED25519_PUBLIC_KEY_PEM or JWT_RSA_PUBLIC_KEY_PEM".into());
    };

    let mut state = AppState::new(pool, jwt_verifier, S3Config::from_env());
    if let Ok(valkey_url) = std::env::var("VALKEY_URL")
        && !valkey_url.trim().is_empty()
    {
        let client = redis::Client::open(valkey_url)?;
        let manager = redis::aio::ConnectionManager::new(client).await?;
        state = state.with_valkey(manager);
        tracing::info!("connected to valkey cache");
    }
    let router = build_router(state);

    let bind_addr: SocketAddr = std::env::var("API_BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".to_owned())
        .parse()?;
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    tracing::info!(%bind_addr, "api-server listening");

    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
