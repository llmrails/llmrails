use axum::{Json, response::IntoResponse};
use http::StatusCode;
use thiserror::Error;
use tokio::time::error::Elapsed;

use crate::{
    gateway::error::GatewayError,
    proxy::{AuthorizationError, PluginRejection, RateLimitError},
};

#[derive(Debug, Error)]
pub enum ImageError {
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

impl From<PluginRejection> for ImageError {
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

impl IntoResponse for ImageError {
    fn into_response(self) -> axum::response::Response {
        match self {
            ImageError::AuthorizationError(err) => err.into_response(),
            ImageError::RateLimitError(RateLimitError::Raw(resp)) => resp,
            ImageError::GatewayError(err) => {
                let status = match &err {
                    GatewayError::Provider { .. }
                    | GatewayError::Http(_)
                    | GatewayError::Stream(_) => StatusCode::BAD_GATEWAY,
                    GatewayError::ImageGenerationNotSupported { .. } => StatusCode::NOT_IMPLEMENTED,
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
                    GatewayError::ImageGenerationNotSupported { .. } => (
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
            ImageError::Timeout(_) => (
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
            ImageError::MissingModelInContext => (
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
            ImageError::MissingField(name) => (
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
            ImageError::MultipartParse(msg) => (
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

#[cfg(test)]
mod tests {
    use axum::response::IntoResponse;
    use http::StatusCode;
    use http_body_util::BodyExt;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::ImageError;
    use crate::gateway::error::GatewayError;

    #[tokio::test]
    async fn image_generation_not_supported_returns_not_implemented() {
        let response = ImageError::GatewayError(GatewayError::ImageGenerationNotSupported {
            provider: "anthropic".into(),
        })
        .into_response();

        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let payload: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(
            payload,
            json!({
                "error": {
                    "message": "Provider error",
                    "type": "server_error",
                    "code": "provider_error"
                }
            })
        );
    }
}
