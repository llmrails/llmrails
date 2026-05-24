use axum::{Json, response::IntoResponse};
use http::StatusCode;
use thiserror::Error;
use tokio::time::error::Elapsed;

use crate::{
    gateway::error::GatewayError,
    proxy::{AuthorizationError, PluginRejection, RateLimitError},
};

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("Authorization error: {0}")]
    AuthorizationError(#[from] AuthorizationError),
    #[error("Rate limit error: {0}")]
    RateLimitError(#[from] RateLimitError),
    #[error("Gateway error: {0}")]
    GatewayError(#[from] GatewayError),
    #[error("Request timed out")]
    Timeout(#[from] Elapsed),
    #[error("Model was not inserted into request context after authorization check")]
    MissingModelInContext,
    #[error("Multipart request missing required field: {0}")]
    MissingField(String),
    #[error("Multipart parse error: {0}")]
    MultipartParse(String),
}

impl From<PluginRejection> for AudioError {
    fn from(rejection: PluginRejection) -> Self {
        match rejection {
            PluginRejection::Authorization(e) => Self::AuthorizationError(e),
            PluginRejection::RateLimit(e) => Self::RateLimitError(e),
            PluginRejection::CircuitOpen(e) => {
                Self::RateLimitError(RateLimitError::Raw(e.into_response()))
            }
            other @ (PluginRejection::Guardrail(_)
            | PluginRejection::BadRequest(_)
            | PluginRejection::Multimodal(_)) => {
                Self::RateLimitError(RateLimitError::Raw(other.into_response()))
            }
        }
    }
}

impl IntoResponse for AudioError {
    fn into_response(self) -> axum::response::Response {
        match self {
            AudioError::AuthorizationError(err) => err.into_response(),
            AudioError::RateLimitError(RateLimitError::Raw(resp)) => resp,
            AudioError::GatewayError(err) => {
                let status = match &err {
                    GatewayError::Provider { .. }
                    | GatewayError::Http(_)
                    | GatewayError::Stream(_) => StatusCode::BAD_GATEWAY,
                    GatewayError::AudioNotSupported { .. } => StatusCode::NOT_IMPLEMENTED,
                    _ => err.status_code(),
                };
                let (message, error_type, code) = match err {
                    GatewayError::Provider { .. }
                    | GatewayError::Http(_)
                    | GatewayError::Stream(_) => (
                        "Provider error".to_string(),
                        "server_error",
                        "provider_error",
                    ),
                    GatewayError::AudioNotSupported { .. } => (
                        "Provider error".to_string(),
                        "server_error",
                        "provider_error",
                    ),
                    GatewayError::Internal(_) => (
                        "Gateway internal error".to_string(),
                        "server_error",
                        "internal_error",
                    ),
                    _ => (
                        err.to_string(),
                        if status.is_client_error() {
                            "invalid_request_error"
                        } else {
                            "server_error"
                        },
                        "gateway_error",
                    ),
                };
                (
                    status,
                    Json(serde_json::json!({
                        "error": {
                            "message": message,
                            "type": error_type,
                            "code": code
                        }
                    })),
                )
                    .into_response()
            }
            AudioError::Timeout(_) => (
                StatusCode::GATEWAY_TIMEOUT,
                Json(serde_json::json!({
                    "error": {
                        "message": "Provider request timed out",
                        "type": "server_error",
                        "code": "request_timeout"
                    }
                })),
            )
                .into_response(),
            AudioError::MissingModelInContext => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": {
                        "message": "model missing in request context",
                        "type": "server_error",
                        "code": "internal_error"
                    }
                })),
            )
                .into_response(),
            AudioError::MissingField(name) => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": {
                        "message": format!("missing required field: {name}"),
                        "type": "invalid_request_error",
                        "code": "missing_field"
                    }
                })),
            )
                .into_response(),
            AudioError::MultipartParse(msg) => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": {
                        "message": format!("multipart parse error: {msg}"),
                        "type": "invalid_request_error",
                        "code": "multipart_parse_error"
                    }
                })),
            )
                .into_response(),
        }
    }
}
