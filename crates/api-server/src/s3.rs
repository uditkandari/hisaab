//! Pure-Rust AWS SigV4 pre-signed PUT URL generator for MinIO S3 receipt uploads.
//!
//! Keeps 100% of binary receipt traffic off Axum pods. Never logs full signed URLs.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::macros::format_description;

use crate::config::S3Config;
use crate::error::ApiError;

type HmacSha256 = Hmac<Sha256>;

fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32], ApiError> {
    let mut mac =
        HmacSha256::new_from_slice(key).map_err(|_| ApiError::internal("SigV4 HMAC init error"))?;
    mac.update(data);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    Ok(out)
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

fn uri_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

/// Generates a 300-second AWS SigV4 pre-signed PUT URL targeting MinIO / S3.
pub fn presign_put_object(
    cfg: &S3Config,
    object_key: &str,
    content_type: &str,
    now: OffsetDateTime,
) -> Result<String, ApiError> {
    let endpoint = cfg.endpoint.trim_end_matches('/');
    let host = endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .ok_or_else(|| ApiError::internal("Invalid S3 endpoint scheme"))?;

    let amz_date_fmt = format_description!("[year][month][day]T[hour][minute][second]Z");
    let date_stamp_fmt = format_description!("[year][month][day]");
    let amz_date = now
        .format(&amz_date_fmt)
        .map_err(|_| ApiError::internal("SigV4 timestamp formatting failed"))?;
    let date_stamp = now
        .format(&date_stamp_fmt)
        .map_err(|_| ApiError::internal("SigV4 date formatting failed"))?;
    let scope = format!("{date_stamp}/{}/s3/aws4_request", cfg.region);
    let credential = format!("{}/{scope}", cfg.access_key);

    let encoded_key = object_key
        .split('/')
        .map(uri_encode)
        .collect::<Vec<_>>()
        .join("/");
    let canonical_uri = format!("/{}/{}", uri_encode(&cfg.bucket), encoded_key);

    // Query parameters MUST be sorted lexicographically by key name for SigV4.
    let canonical_query = format!(
        "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={}&X-Amz-Date={}&X-Amz-Expires={}&X-Amz-SignedHeaders=content-type%3Bhost",
        uri_encode(&credential),
        amz_date,
        cfg.presign_ttl_secs,
    );

    let canonical_headers = format!("content-type:{content_type}\nhost:{host}\n");
    let signed_headers = "content-type;host";
    let canonical_request = format!(
        "PUT\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\nUNSIGNED-PAYLOAD"
    );

    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(
        format!("AWS4{}", cfg.secret_key).as_bytes(),
        date_stamp.as_bytes(),
    )?;
    let k_region = hmac_sha256(&k_date, cfg.region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, b"s3")?;
    let k_signing = hmac_sha256(&k_service, b"aws4_request")?;
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes())?);

    Ok(format!(
        "{endpoint}{canonical_uri}?{canonical_query}&X-Amz-Signature={signature}"
    ))
}
