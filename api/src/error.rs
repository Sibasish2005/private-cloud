use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use thiserror::Error;
use uuid::Uuid;

tokio::task_local! {
    pub static CURRENT_REQUEST_ID: Uuid;
}

#[derive(Debug, Clone, Copy)]
pub struct RequestId(pub Uuid);

#[derive(Debug, Clone)]
pub struct RouteTemplate(pub String);

#[derive(Debug, Serialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    code: &'static str,
    message: &'static str,
    request_id: String,
}

#[derive(Debug, Error)]
pub enum ApiError {
    #[error("bad request: {0}")]
    BadRequest(&'static str),

    #[error("request body read timed out")]
    RequestTimeout,

    #[error("invalid credential: {0}")]
    InvalidCredential(&'static str),

    #[error("forbidden: {0}")]
    Forbidden(&'static str),

    #[error("device revoked")]
    Revoked,

    #[error("not found")]
    NotFound,

    #[error("method not allowed")]
    MethodNotAllowed,

    #[error("already enrolled")]
    AlreadyEnrolled,

    #[error("conflict: {0}")]
    Conflict(&'static str),

    #[error("version conflict")]
    VersionConflict,

    #[error("intake paused: {0}")]
    IntakePaused(&'static str),

    #[error("source conflict")]
    SourceConflict,

    #[error("integrity hold")]
    IntegrityHold,

    #[error("unsupported format: {0}")]
    UnsupportedFormat(&'static str),

    #[error("invalid image: {0}")]
    InvalidImage(&'static str),

    #[error("digest mismatch")]
    DigestMismatch,

    #[error("busy")]
    Busy { retry_after_secs: u64 },

    #[error("quota exceeded")]
    QuotaExceeded,

    #[error("disk low")]
    DiskLow,

    #[error("payload too large")]
    PayloadTooLarge,

    #[error("unsupported media type")]
    UnsupportedMediaType,

    #[error("invalid fields: {0}")]
    InvalidFields(&'static str),

    #[error("invalid policy: {0}")]
    InvalidPolicy(&'static str),

    #[error("rate limited")]
    RateLimited { retry_after_secs: u64 },

    #[error("service unavailable")]
    Unavailable { retry_after_secs: Option<u64> },

    #[error("internal error")]
    Internal,
}

impl ApiError {
    pub fn status_and_code(&self) -> (StatusCode, &'static str, &'static str, Option<u64>) {
        match self {
            ApiError::BadRequest(msg) => (StatusCode::BAD_REQUEST, "bad_request", msg, None),
            ApiError::RequestTimeout => (
                StatusCode::REQUEST_TIMEOUT,
                "request_timeout",
                "Request body read timed out.",
                None,
            ),
            ApiError::InvalidCredential(msg) => {
                (StatusCode::UNAUTHORIZED, "invalid_credential", msg, None)
            }
            ApiError::Forbidden(msg) => (StatusCode::FORBIDDEN, "forbidden", msg, None),
            ApiError::Revoked => (
                StatusCode::FORBIDDEN,
                "revoked",
                "This device installation has been revoked.",
                None,
            ),
            ApiError::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "The requested resource was not found.",
                None,
            ),
            ApiError::MethodNotAllowed => (
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "HTTP method is not allowed for this route.",
                None,
            ),
            ApiError::AlreadyEnrolled => (
                StatusCode::CONFLICT,
                "already_enrolled",
                "This tailnet node already has an active installation.",
                None,
            ),
            ApiError::Conflict(msg) => (StatusCode::CONFLICT, "conflict", msg, None),
            ApiError::VersionConflict => (
                StatusCode::CONFLICT,
                "version_conflict",
                "Settings were modified concurrently; reload and retry.",
                None,
            ),
            ApiError::IntakePaused(msg) => (StatusCode::CONFLICT, "intake_paused", msg, None),
            ApiError::SourceConflict => (
                StatusCode::CONFLICT,
                "source_conflict",
                "Source key was already committed with different metadata or content.",
                None,
            ),
            ApiError::IntegrityHold => (
                StatusCode::CONFLICT,
                "integrity_hold",
                "Server detected an original file integrity mismatch.",
                None,
            ),
            ApiError::UnsupportedFormat(msg) => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_format",
                msg,
                None,
            ),
            ApiError::InvalidImage(msg) => {
                (StatusCode::UNPROCESSABLE_ENTITY, "invalid_image", msg, None)
            }
            ApiError::DigestMismatch => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "digest_mismatch",
                "Uploaded content digest or size does not match metadata.",
                None,
            ),
            ApiError::Busy { retry_after_secs } => (
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "Server upload slot is currently busy; retry shortly.",
                Some(*retry_after_secs),
            ),
            ApiError::QuotaExceeded => (
                StatusCode::INSUFFICIENT_STORAGE,
                "quota",
                "Configured original storage quota has been reached.",
                None,
            ),
            ApiError::DiskLow => (
                StatusCode::INSUFFICIENT_STORAGE,
                "disk_low",
                "Backup is waiting for free disk space.",
                None,
            ),
            ApiError::PayloadTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "Request body exceeds the allowed maximum.",
                None,
            ),
            ApiError::UnsupportedMediaType => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                "Content-Type must be application/json.",
                None,
            ),
            ApiError::InvalidFields(msg) => {
                (StatusCode::UNPROCESSABLE_ENTITY, "invalid_fields", msg, None)
            }
            ApiError::InvalidPolicy(msg) => {
                (StatusCode::UNPROCESSABLE_ENTITY, "invalid_policy", msg, None)
            }
            ApiError::RateLimited { retry_after_secs } => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many requests; retry later.",
                Some(*retry_after_secs),
            ),
            ApiError::Unavailable { retry_after_secs } => (
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "Service state is temporarily unavailable.",
                *retry_after_secs,
            ),
            ApiError::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "An internal error occurred.",
                None,
            ),
        }
    }

    pub fn into_response_with_request_id(self, request_id: Uuid) -> Response {
        let (status, code, message, retry_after) = self.status_and_code();
        let body = ErrorEnvelope {
            error: ErrorBody {
                code,
                message,
                request_id: request_id.to_string(),
            },
        };
        let mut response = (status, Json(body)).into_response();
        let headers = response.headers_mut();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
        if let Some(secs) = retry_after {
            if let Ok(val) = HeaderValue::from_str(&secs.max(1).to_string()) {
                headers.insert(header::RETRY_AFTER, val);
            }
        }
        response
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let req_id = CURRENT_REQUEST_ID
            .try_with(|id| *id)
            .unwrap_or_else(|_| Uuid::new_v4());
        self.into_response_with_request_id(req_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn error_response_sets_security_headers_retry_after_and_envelope() {
        let req_id = Uuid::new_v4();
        let resp = ApiError::RateLimited {
            retry_after_secs: 42,
        }
        .into_response_with_request_id(req_id);

        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(resp.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert_eq!(
            resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
        assert_eq!(
            resp.headers().get(header::REFERRER_POLICY).unwrap(),
            "no-referrer"
        );
        assert_eq!(resp.headers().get(header::RETRY_AFTER).unwrap(), "42");

        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"]["code"], "rate_limited");
        assert_eq!(json["error"]["request_id"], req_id.to_string());
    }
}
