//! Read + write the hot-reloadable runtime settings singleton.
//!
//! Knobs that *can't* hot-reload (TLS, admin keys, body limits,
//! tokio worker count) live in `config.yaml` and are surfaced
//! elsewhere as informational fields; they are intentionally not
//! reachable through this endpoint.

use axum::{Json, extract::State, response::IntoResponse, response::Response};
use bytes::Bytes;

use crate::{
    admin::{AppState, types::APIError},
    config::entities::{RuntimeSettings, runtime::RUNTIME_KEY},
};

pub const OPENAPI_TAG: &str = "Settings";

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/settings/runtime",
    tag = OPENAPI_TAG,
    responses(
        (status = 200, description = "Current runtime settings", body = RuntimeSettings)
    )
)]
pub async fn get_runtime(State(state): State<AppState>) -> Response {
    Json(state.runtime().current().as_ref().clone()).into_response()
}

#[utoipa::path(
    put,
    context_path = crate::admin::PATH_PREFIX,
    path = "/settings/runtime",
    tag = OPENAPI_TAG,
    responses(
        (status = 200, description = "Updated runtime settings", body = RuntimeSettings)
    )
)]
pub async fn put_runtime(State(state): State<AppState>, body: Bytes) -> Response {
    let raw = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(v) => v,
        Err(err) => {
            return APIError::BadRequest(format!("Invalid JSON: {err}")).into_response();
        }
    };
    if let Err(err) = RuntimeSettings::validate_json(&raw) {
        return APIError::BadRequest(err).into_response();
    }
    let next = match serde_json::from_value::<RuntimeSettings>(raw) {
        Ok(v) => v,
        Err(err) => {
            return APIError::BadRequest(format!("Invalid runtime settings: {err}"))
                .into_response();
        }
    };
    match state.config_provider.put(RUNTIME_KEY, &next).await {
        Ok(_) => {
            // Make the change visible immediately on this pod rather
            // than waiting for the watch event round-trip.
            state.runtime().replace(next.clone());
            Json(next).into_response()
        }
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}
