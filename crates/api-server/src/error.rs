//! RFC-9457 Problem Details error type (`application/problem+json`).

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use ledger_core::LedgerError;
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub title: &'static str,
    pub detail: Option<String>,
    pub expected_version: Option<i32>,
    pub current_version: Option<i32>,
    pub trace_id: String,
}

#[derive(Debug, Serialize)]
struct ProblemBody<'a> {
    #[serde(rename = "type")]
    problem_type: String,
    title: &'a str,
    status: u16,
    code: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_version: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_version: Option<i32>,
    trace_id: &'a str,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, title: &'static str) -> Self {
        Self {
            status,
            code,
            title,
            detail: None,
            expected_version: None,
            current_version: None,
            trace_id: Uuid::now_v7().simple().to_string(),
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn unauthorized(code: &'static str, title: &'static str) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, code, title)
    }

    pub fn forbidden(code: &'static str, title: &'static str) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, title)
    }

    pub fn bad_request(code: &'static str, title: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, title)
    }

    pub fn conflict(code: &'static str, title: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, code, title)
    }

    pub fn version_conflict(expected_version: i32, current_version: i32) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "VERSION_CONFLICT",
            title: "Expense Version Conflict",
            detail: None,
            expected_version: Some(expected_version),
            current_version: Some(current_version),
            trace_id: Uuid::now_v7().simple().to_string(),
        }
    }

    pub fn gone(code: &'static str, title: &'static str) -> Self {
        Self::new(StatusCode::GONE, code, title)
    }

    pub fn precondition_required(code: &'static str, title: &'static str) -> Self {
        Self::new(StatusCode::PRECONDITION_REQUIRED, code, title)
    }

    pub fn internal(context: &'static str) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", context)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let slug = self.code.to_ascii_lowercase().replace('_', "-");
        let body = ProblemBody {
            problem_type: format!("https://api.example.org/errors/{slug}"),
            title: self.title,
            status: self.status.as_u16(),
            code: self.code,
            detail: self.detail.as_deref(),
            expected_version: self.expected_version,
            current_version: self.current_version,
            trace_id: &self.trace_id,
        };
        let payload = serde_json::to_vec(&body).unwrap_or_else(|_| {
            b"{\"title\":\"Internal Error\",\"status\":500,\"code\":\"INTERNAL_ERROR\"}".to_vec()
        });
        (
            self.status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            payload,
        )
            .into_response()
    }
}

impl From<LedgerError> for ApiError {
    fn from(err: LedgerError) -> Self {
        match err {
            LedgerError::NonZeroSum { .. } | LedgerError::PayerShareMismatch { .. } => {
                Self::bad_request("UNBALANCED_SPLIT", "Split does not balance")
                    .with_detail(err.to_string())
            }
            LedgerError::ZeroOrNegativeTotal => {
                Self::bad_request("NON_POSITIVE_AMOUNT", "Amount must be strictly positive")
                    .with_detail(err.to_string())
            }
            LedgerError::InvalidWeightSum | LedgerError::EmptyEntries => {
                Self::bad_request("INVALID_SPLIT", "Invalid split specification")
                    .with_detail(err.to_string())
            }
            LedgerError::IntegerOverflow => {
                Self::bad_request("INTEGER_OVERFLOW", "Monetary amount overflow")
            }
        }
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        if let sqlx::Error::Database(ref db_err) = err {
            match db_err.code().as_deref() {
                Some("23505") => {
                    return Self::conflict("RESOURCE_CONFLICT", "Duplicate resource");
                }
                Some("23514") => {
                    return Self::bad_request(
                        "CONSTRAINT_VIOLATION",
                        "Financial invariant constraint violated",
                    );
                }
                Some("23503") => {
                    return Self::bad_request("REFERENCE_NOT_FOUND", "Referenced entity not found");
                }
                Some("42501") => {
                    return Self::forbidden("FORBIDDEN", "Insufficient database privilege");
                }
                _ => {}
            }
        }
        // Never leak raw SQL, connection strings, or PII in HTTP responses or logs.
        tracing::error!(error_kind = %std::any::type_name_of_val(&err), "database error");
        Self::internal("Database operation failed")
    }
}
