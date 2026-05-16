use axum::{
    Json,
    response::{IntoResponse, Response},
};
use http::StatusCode;
use serde::Serialize;
use serde_json::json;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct ListResponse<T> {
    pub total: usize,
    pub list: Vec<T>,
}

impl<T: Serialize + ToSchema> IntoResponse for ListResponse<T> {
    fn into_response(self) -> Response {
        (StatusCode::OK, Json(self)).into_response()
    }
}

#[derive(Serialize, ToSchema)]
pub struct ItemResponse<T> {
    pub key: String,
    pub value: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_index: Option<i64>,
}

impl<T: Serialize + ToSchema> IntoResponse for ItemResponse<T> {
    fn into_response(self) -> Response {
        (StatusCode::OK, Json(self)).into_response()
    }
}

#[derive(Serialize, ToSchema)]
pub struct DeleteResponse {
    pub deleted: i64,
    pub key: String,
}

impl IntoResponse for DeleteResponse {
    fn into_response(self) -> Response {
        (StatusCode::OK, Json(self)).into_response()
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "error_msg")]
pub enum APIError {
    BadRequest(String),
    NotFound(String),
    InternalError(String),
    /// Returned when the config provider can't accept writes — today
    /// only when the etcd provider booted into degraded mode against
    /// a disk snapshot because etcd was unreachable. Carries a
    /// `control_plane_offline` code so the UI can show a banner
    /// without string-matching the human-readable message.
    ServiceUnavailable(String),
}

impl APIError {
    /// Map a [`crate::config::ConfigProvider`] error string to an
    /// `APIError`. The 503 mapping triggers when the message starts
    /// with the stable prefix the etcd provider returns from degraded
    /// mode — `crate::config::etcd::DEGRADED_WRITE_ERROR_PREFIX`.
    /// Everything else stays a 500.
    pub fn from_config_error(err: String) -> Self {
        if err.starts_with(crate::config::etcd::DEGRADED_WRITE_ERROR_PREFIX) {
            APIError::ServiceUnavailable(err)
        } else {
            APIError::InternalError(err)
        }
    }
}

impl IntoResponse for APIError {
    fn into_response(self) -> Response {
        match self {
            APIError::BadRequest(msg) => {
                (StatusCode::BAD_REQUEST, Json(json!({"error_msg": msg}))).into_response()
            }
            APIError::NotFound(msg) => {
                (StatusCode::NOT_FOUND, Json(json!({"error_msg": msg}))).into_response()
            }
            APIError::InternalError(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error_msg": msg})),
            )
                .into_response(),
            APIError::ServiceUnavailable(msg) => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error_msg": msg,
                    "code": "control_plane_offline",
                })),
            )
                .into_response(),
        }
    }
}

#[derive(Serialize, ToSchema)]
#[serde(tag = "error_msg")]
pub enum AuthError {
    MissingKey,
    InvalidKey,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        match self {
            AuthError::MissingKey => (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error_msg": "Missing API key"})),
            )
                .into_response(),
            AuthError::InvalidKey => (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error_msg": "Invalid API key"})),
            )
                .into_response(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::etcd::DEGRADED_WRITE_ERROR_PREFIX;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn degraded_prefix_maps_to_503_with_code() {
        let msg = format!("{DEGRADED_WRITE_ERROR_PREFIX}; cannot write providers/foo");
        let err = APIError::from_config_error(msg.clone());
        assert!(matches!(err, APIError::ServiceUnavailable(_)));

        let resp = err.into_response();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

        let bytes = to_bytes(resp.into_body(), 1024).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "control_plane_offline");
        assert_eq!(body["error_msg"], msg);
    }

    #[test]
    fn unknown_error_stays_500() {
        let err = APIError::from_config_error("etcd connection refused".into());
        assert!(matches!(err, APIError::InternalError(_)));
    }
}
