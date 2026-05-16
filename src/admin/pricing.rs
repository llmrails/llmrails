//! Admin CRUD for [`PricingOverride`] resources.

use axum::{
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use http::StatusCode;
use uuid::Uuid;

use crate::{
    admin::{
        AppState,
        types::{APIError, DeleteResponse, ItemResponse, ListResponse},
    },
    config::{
        PutEntry,
        entities::{PricingOverride, pricing::SCHEMA_VALIDATOR},
    },
    utils::jsonschema::format_evaluation_error,
};

pub const OPENAPI_TAG: &str = "Pricing";

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/pricing",
    tag = OPENAPI_TAG,
    responses((status = 200, description = "list", body = ListResponse<ItemResponse<PricingOverride>>))
)]
pub async fn list(State(state): State<AppState>) -> Response {
    let data = match state
        .config_provider
        .get_all::<serde_json::Value>("/pricing")
        .await
    {
        Ok(d) => d,
        Err(err) => return APIError::from_config_error(err).into_response(),
    };
    ListResponse {
        total: data.len(),
        list: data
            .into_iter()
            .map(|item| ItemResponse {
                key: item.key,
                value: item.value,
                created_index: Some(item.create_revision),
                modified_index: Some(item.mod_revision),
            })
            .collect(),
    }
    .into_response()
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/pricing/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Pricing override id")),
    responses((status = 200, description = "get", body = ItemResponse<PricingOverride>))
)]
pub async fn get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/pricing/{id}");
    let data = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return APIError::NotFound(format!("Pricing override {id} not found"))
                .into_response();
        }
        Err(err) => return APIError::from_config_error(err).into_response(),
    };
    ItemResponse {
        key,
        value: data.value,
        created_index: Some(data.create_revision),
        modified_index: Some(data.mod_revision),
    }
    .into_response()
}

#[utoipa::path(
    post,
    context_path = crate::admin::PATH_PREFIX,
    path = "/pricing",
    tag = OPENAPI_TAG,
    responses((status = 201, description = "created", body = ItemResponse<PricingOverride>))
)]
pub async fn post(State(state): State<AppState>, body: Bytes) -> Response {
    update(state, &Uuid::new_v4().to_string(), body).await
}

#[utoipa::path(
    put,
    context_path = crate::admin::PATH_PREFIX,
    path = "/pricing/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Pricing override id")),
    responses((status = 200, description = "updated", body = ItemResponse<PricingOverride>))
)]
pub async fn put(State(state): State<AppState>, Path(id): Path<String>, body: Bytes) -> Response {
    update(state, &id, body).await
}

#[utoipa::path(
    delete,
    context_path = crate::admin::PATH_PREFIX,
    path = "/pricing/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Pricing override id")),
    responses((status = 200, description = "deleted", body = DeleteResponse))
)]
pub async fn delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/pricing/{id}");
    match state.config_provider.delete(&key).await {
        Ok(deleted) if deleted > 0 => DeleteResponse { deleted, key }.into_response(),
        Ok(_) => APIError::NotFound(format!("Pricing override {id} not found"))
            .into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

async fn update(state: AppState, id: &str, body: Bytes) -> Response {
    let key = format!("/pricing/{id}");
    let value = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(v) => v,
        Err(err) => return APIError::BadRequest(format!("Invalid JSON: {err}")).into_response(),
    };
    let evaluation = SCHEMA_VALIDATOR.evaluate(&value);
    if !evaluation.flag().valid {
        return APIError::BadRequest(format!(
            "JSON schema validation error: {}",
            format_evaluation_error(&evaluation)
        ))
        .into_response();
    }
    let row = match serde_json::from_value::<PricingOverride>(value) {
        Ok(v) => v,
        Err(err) => {
            return APIError::BadRequest(format!("Invalid pricing override: {err}"))
                .into_response();
        }
    };
    // Reject collisions on `model` across ids so look-up stays deterministic.
    if let Some(existing) = state.resources.pricing_overrides.get_by_model(&row.model)
        && existing.id != id
    {
        return APIError::BadRequest(format!(
            "A pricing override for model '{}' already exists",
            row.model
        ))
        .into_response();
    }
    match state.config_provider.put(&key, &row).await {
        Ok(PutEntry::Created) => (
            StatusCode::CREATED,
            ItemResponse {
                key,
                value: row,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Ok(PutEntry::Updated(_)) => (
            StatusCode::OK,
            ItemResponse {
                key,
                value: row,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}
