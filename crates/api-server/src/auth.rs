//! RS256 / EdDSA JWT verification and request guard extractors.
//!
//! Never trusts user IDs from JSON request bodies as the actor and never logs
//! raw JWTs or PII.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, header};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use ledger_core::UserId;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::AppState;
use crate::error::ApiError;

#[derive(Debug, Clone, Deserialize)]
struct Claims {
    sub: String,
    #[allow(dead_code)]
    exp: u64,
    #[allow(dead_code)]
    iss: String,
    #[allow(dead_code)]
    aud: String,
}

#[derive(Clone)]
pub struct JwtVerifier {
    decoding_key: DecodingKey,
    validation: Validation,
}

impl JwtVerifier {
    /// Builds a verifier strictly pinned to `RS256` or `EdDSA` (prevents algorithm confusion).
    pub fn from_rsa_pem(pem: &[u8], issuer: &str, audience: &str) -> Result<Self, ApiError> {
        let key = DecodingKey::from_rsa_pem(pem)
            .map_err(|_| ApiError::internal("Invalid RSA public key configuration"))?;
        Ok(Self::build(key, Algorithm::RS256, issuer, audience))
    }

    /// Builds a verifier strictly pinned to `EdDSA` (Ed25519).
    pub fn from_ed_pem(pem: &[u8], issuer: &str, audience: &str) -> Result<Self, ApiError> {
        let key = DecodingKey::from_ed_pem(pem)
            .map_err(|_| ApiError::internal("Invalid EdDSA public key configuration"))?;
        Ok(Self::build(key, Algorithm::EdDSA, issuer, audience))
    }

    /// Builds a verifier from raw Ed25519 32-byte public key bytes (ideal for tests/JWKS).
    pub fn from_ed_der(der: &[u8], issuer: &str, audience: &str) -> Result<Self, ApiError> {
        let key = DecodingKey::from_ed_der(der);
        Ok(Self::build(key, Algorithm::EdDSA, issuer, audience))
    }

    fn build(
        decoding_key: DecodingKey,
        algorithm: Algorithm,
        issuer: &str,
        audience: &str,
    ) -> Self {
        let mut validation = Validation::new(algorithm);
        validation.set_issuer(&[issuer]);
        validation.set_audience(&[audience]);
        validation.validate_exp = true;
        validation.leeway = 5;
        validation.set_required_spec_claims(&["sub", "exp", "iss", "aud"]);
        Self {
            decoding_key,
            validation,
        }
    }

    pub fn verify_bearer_token(&self, token: &str) -> Result<UserId, ApiError> {
        let data = decode::<Claims>(token, &self.decoding_key, &self.validation)
            .map_err(|_| ApiError::unauthorized("INVALID_TOKEN", "Invalid or expired JWT"))?;
        let user_uuid = Uuid::parse_str(&data.claims.sub)
            .map_err(|_| ApiError::unauthorized("INVALID_TOKEN_SUB", "JWT sub must be a UUID"))?;
        Ok(UserId(user_uuid))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AuthenticatedUser {
    pub user_id: UserId,
}

impl FromRequestParts<AppState> for AuthenticatedUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth_header = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                ApiError::unauthorized("MISSING_AUTH", "Missing Authorization Bearer header")
            })?;
        let token = auth_header.strip_prefix("Bearer ").ok_or_else(|| {
            ApiError::unauthorized(
                "INVALID_AUTH_SCHEME",
                "Expected Bearer authentication scheme",
            )
        })?;
        let user_id = state.jwt_verifier.verify_bearer_token(token)?;
        Ok(Self { user_id })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct IdempotencyKeyHeader {
    pub key: Uuid,
}

impl FromRequestParts<AppState> for IdempotencyKeyHeader {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let raw = parts
            .headers
            .get("idempotency-key")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                ApiError::bad_request(
                    "MISSING_IDEMPOTENCY_KEY",
                    "Idempotency-Key header is required",
                )
            })?;
        let key = Uuid::parse_str(raw.trim()).map_err(|_| {
            ApiError::bad_request(
                "INVALID_IDEMPOTENCY_KEY",
                "Idempotency-Key must be a valid UUID",
            )
        })?;
        Ok(Self { key })
    }
}

pub fn sha256_bytes(body: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(body);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Extracts and validates strong integer `If-Match: "<version>"` OCC header.
pub fn parse_if_match_version(headers: &HeaderMap) -> Result<i32, ApiError> {
    let raw = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            ApiError::precondition_required(
                "MISSING_IF_MATCH",
                "If-Match header is required for optimistic concurrency control",
            )
        })?;
    let trimmed = raw.trim();
    if trimmed.starts_with("W/") {
        return Err(ApiError::bad_request(
            "WEAK_IF_MATCH",
            "If-Match must be a strong ETag version",
        ));
    }
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| {
            ApiError::bad_request(
                "INVALID_IF_MATCH",
                "If-Match must be a quoted integer version like \"1\"",
            )
        })?;
    let version = unquoted.parse::<i32>().map_err(|_| {
        ApiError::bad_request("INVALID_IF_MATCH", "If-Match version must be an integer")
    })?;
    if version < 1 {
        return Err(ApiError::bad_request(
            "INVALID_IF_MATCH",
            "If-Match version must be >= 1",
        ));
    }
    Ok(version)
}
