//! Admin CRUD for [`Budget`] resources.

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
        entities::{Budget, budgets::SCHEMA_VALIDATOR},
    },
    utils::jsonschema::format_evaluation_error,
};

pub const OPENAPI_TAG: &str = "Budgets";

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/budgets",
    tag = OPENAPI_TAG,
    responses(
        (status = StatusCode::OK, description = "Get budget list success", body = ListResponse<ItemResponse<Budget>>),
        (status = StatusCode::INTERNAL_SERVER_ERROR, description = "Internal server error", body = APIError)
    )
)]
pub async fn list(State(state): State<AppState>) -> Response {
    let data = match state
        .config_provider
        .get_all::<serde_json::Value>("/budgets")
        .await
    {
        Ok(data) => data,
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
    path = "/budgets/{id}",
    tag = OPENAPI_TAG,
    params(
        ("id" = String, Path, description = "The ID of the budget"),
    ),
    responses(
        (status = StatusCode::OK, description = "Get budget success", body = ItemResponse<Budget>),
        (status = StatusCode::NOT_FOUND, description = "Budget not found", body = APIError),
        (status = StatusCode::INTERNAL_SERVER_ERROR, description = "Internal server error", body = APIError)
    )
)]
pub async fn get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/budgets/{}", id);
    let data = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(opt) => match opt {
            Some(data) => data,
            None => {
                return APIError::NotFound(format!("Budget with ID {} not found", id))
                    .into_response();
            }
        },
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
    path = "/budgets",
    tag = OPENAPI_TAG,
    request_body(content_type = "application/json", content = Budget),
    responses(
        (status = StatusCode::CREATED, description = "Budget created successfully", body = ItemResponse<Budget>),
        (status = StatusCode::BAD_REQUEST, description = "Bad request", body = APIError),
        (status = StatusCode::INTERNAL_SERVER_ERROR, description = "Internal server error", body = APIError)
    )
)]
pub async fn post(State(state): State<AppState>, body: Bytes) -> Response {
    update(state, &Uuid::new_v4().to_string(), body).await
}

#[utoipa::path(
    put,
    context_path = crate::admin::PATH_PREFIX,
    path = "/budgets/{id}",
    tag = OPENAPI_TAG,
    params(
        ("id" = String, Path, description = "The ID of the budget"),
    ),
    request_body(content_type = "application/json", content = Budget),
    responses(
        (status = StatusCode::OK, description = "Budget updated successfully", body = ItemResponse<Budget>),
        (status = StatusCode::CREATED, description = "Budget created successfully", body = ItemResponse<Budget>),
        (status = StatusCode::BAD_REQUEST, description = "Bad request", body = APIError),
        (status = StatusCode::INTERNAL_SERVER_ERROR, description = "Internal server error", body = APIError)
    )
)]
pub async fn put(State(state): State<AppState>, Path(id): Path<String>, body: Bytes) -> Response {
    update(state, &id, body).await
}

#[utoipa::path(
    delete,
    context_path = crate::admin::PATH_PREFIX,
    path = "/budgets/{id}",
    tag = OPENAPI_TAG,
    params(
        ("id" = String, Path, description = "The ID of the budget"),
    ),
    responses(
        (status = StatusCode::OK, description = "Budget deleted successfully", body = DeleteResponse),
        (status = StatusCode::NOT_FOUND, description = "Budget not found", body = APIError),
        (status = StatusCode::INTERNAL_SERVER_ERROR, description = "Internal server error", body = APIError)
    )
)]
pub async fn delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/budgets/{}", id);
    match state.config_provider.delete(&key).await {
        Ok(deleted) if deleted > 0 => DeleteResponse { deleted, key }.into_response(),
        Ok(_) => APIError::NotFound(format!("Budget with ID {} not found", id)).into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

async fn update(state: AppState, id: &str, body: Bytes) -> Response {
    let key = format!("/budgets/{id}");

    let value = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(v) => v,
        Err(err) => return APIError::BadRequest(format!("Invalid JSON: {}", err)).into_response(),
    };

    let evaluation = SCHEMA_VALIDATOR.evaluate(&value);
    if !evaluation.flag().valid {
        return APIError::BadRequest(format!(
            "JSON schema validation error: {}",
            format_evaluation_error(&evaluation)
        ))
        .into_response();
    }

    let budget = match serde_json::from_value::<Budget>(value) {
        Ok(b) => b,
        Err(err) => {
            return APIError::BadRequest(format!("Invalid budget data: {}", err)).into_response();
        }
    };

    // Enforce unique budget name.
    if let Some(found) = state.resources.budgets.get_by_name(&budget.name)
        && found.id != id
    {
        return APIError::BadRequest("Budget name already exists".to_string()).into_response();
    }
    match state.config_provider.get_all::<Budget>("/budgets").await {
        Ok(data) => {
            if data
                .iter()
                .any(|item| item.value.name == budget.name && item.key != key)
            {
                return APIError::BadRequest("Budget name already exists".to_string())
                    .into_response();
            }
        }
        Err(err) => return APIError::from_config_error(err).into_response(),
    }

    match state.config_provider.put(&key, &budget).await {
        Ok(PutEntry::Created) => (
            StatusCode::CREATED,
            ItemResponse {
                key: key.to_string(),
                value: budget,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Ok(PutEntry::Updated(_)) => (
            StatusCode::OK,
            ItemResponse {
                key: key.to_string(),
                value: budget,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}
