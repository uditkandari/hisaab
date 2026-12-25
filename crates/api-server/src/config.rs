//! Application configuration and shared Axum state.

use std::sync::Arc;

use jsonwebtoken::EncodingKey;
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::JwtVerifier;
use crate::cache::Singleflight;
use crate::metrics::MetricsRegistry;

/// Strictly dev-only JWT signer enabled exclusively when `DEV_AUTH_ENABLED=true`.
#[derive(Clone)]
pub struct DevJwtSigner {
    pub encoding_key: EncodingKey,
    pub issuer: String,
    pub audience: String,
}

#[derive(Debug, Clone)]
pub struct S3Config {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
    pub presign_ttl_secs: u64,
}

impl S3Config {
    pub fn from_env() -> Self {
        let endpoint =
            std::env::var("S3_ENDPOINT").unwrap_or_else(|_| "http://localhost:9000".to_owned());
        let bucket = std::env::var("S3_BUCKET_RECEIPTS").unwrap_or_else(|_| "receipts".to_owned());
        let region = std::env::var("S3_REGION").unwrap_or_else(|_| "us-east-1".to_owned());
        let access_key =
            std::env::var("MINIO_ROOT_USER").unwrap_or_else(|_| "minioadmin".to_owned());
        let secret_key = std::env::var("MINIO_ROOT_PASSWORD")
            .unwrap_or_else(|_| "minioadmin_dev_password".to_owned());
        let presign_ttl_secs = std::env::var("S3_PRESIGN_TTL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0 && v <= 300)
            .unwrap_or(300);

        Self {
            endpoint,
            bucket,
            region,
            access_key,
            secret_key,
            presign_ttl_secs,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub jwt_verifier: Arc<JwtVerifier>,
    pub s3: Arc<S3Config>,
    pub valkey: Option<ConnectionManager>,
    pub singleflight: Arc<Singleflight<Uuid, (i64, String)>>,
    pub dev_signer: Option<Arc<DevJwtSigner>>,
    pub metrics: MetricsRegistry,
}

impl AppState {
    pub fn new(pool: PgPool, jwt_verifier: JwtVerifier, s3: S3Config) -> Self {
        Self {
            pool,
            jwt_verifier: Arc::new(jwt_verifier),
            s3: Arc::new(s3),
            valkey: None,
            singleflight: Arc::new(Singleflight::new()),
            dev_signer: None,
            metrics: MetricsRegistry::new(),
        }
    }

    pub fn with_valkey(mut self, valkey: ConnectionManager) -> Self {
        self.valkey = Some(valkey);
        self
    }

    pub fn with_dev_signer(mut self, dev_signer: DevJwtSigner) -> Self {
        self.dev_signer = Some(Arc::new(dev_signer));
        self
    }
}
