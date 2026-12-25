//! HTTP API server binary entrypoint.

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;

use api_server::auth::JwtVerifier;
use api_server::build_router;
use api_server::config::{AppState, DevJwtSigner, S3Config};
use ed25519_dalek::SigningKey;
use ed25519_dalek::pkcs8::EncodePrivateKey;
use jsonwebtoken::EncodingKey;
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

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
    let dev_auth_enabled = matches!(
        std::env::var("DEV_AUTH_ENABLED").ok().as_deref(),
        Some("true") | Some("1")
    );

    let (jwt_verifier, dev_signer) = if let Ok(pem) = std::env::var("JWT_ED25519_PUBLIC_KEY_PEM") {
        let v = JwtVerifier::from_ed_pem(pem.as_bytes(), &issuer, &audience)
            .map_err(|e| format!("failed to load EdDSA public key: {}", e.title))?;
        (v, None)
    } else if let Ok(pem) = std::env::var("JWT_RSA_PUBLIC_KEY_PEM") {
        let v = JwtVerifier::from_rsa_pem(pem.as_bytes(), &issuer, &audience)
            .map_err(|e| format!("failed to load RS256 public key: {}", e.title))?;
        (v, None)
    } else if dev_auth_enabled {
        // Dev-only ephemeral Ed25519 keypair: JWT verification & PG RLS remain fully enforced!
        let mut key_bytes = [0u8; 32];
        key_bytes[..16].copy_from_slice(&Uuid::now_v7().into_bytes());
        key_bytes[16..].copy_from_slice(&Uuid::now_v7().into_bytes());
        let signing_key = SigningKey::from_bytes(&key_bytes);
        let pkcs8_der = signing_key.to_pkcs8_der()?;
        let pub_bytes = signing_key.verifying_key().to_bytes();
        let verifier = JwtVerifier::from_ed_der(&pub_bytes, &issuer, &audience)
            .map_err(|e| format!("failed to build dev JWT verifier: {}", e.title))?;
        let signer = DevJwtSigner {
            encoding_key: EncodingKey::from_ed_der(pkcs8_der.as_bytes()),
            issuer: issuer.clone(),
            audience: audience.clone(),
        };
        tracing::warn!(
            "DEV_AUTH_ENABLED=true: POST /v1/dev/session active with ephemeral EdDSA keypair"
        );
        (verifier, Some(signer))
    } else {
        return Err("Set JWT_ED25519_PUBLIC_KEY_PEM or JWT_RSA_PUBLIC_KEY_PEM".into());
    };

    let mut state = AppState::new(pool, jwt_verifier, S3Config::from_env());
    if let Some(signer) = dev_signer {
        state = state.with_dev_signer(signer);
    }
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
