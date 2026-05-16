//! Admin CRUD for [`Route`] resources.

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
        entities::{Route, routes::SCHEMA_VALIDATOR},
    },
    utils::jsonschema::format_evaluation_error,
};

pub const OPENAPI_TAG: &str = "Routes";

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/routes",
    tag = OPENAPI_TAG,
    responses(
        (status = StatusCode::OK, description = "Get route list success", body = ListResponse<ItemResponse<Route>>),
        (status = StatusCode::INTERNAL_SERVER_ERROR, description = "Internal server error", body = APIError)
    )
)]
pub async fn list(State(state): State<AppState>) -> Response {
    let data = match state
        .config_provider
        .get_all::<serde_json::Value>("/routes")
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
    path = "/routes/{id}",
    tag = OPENAPI_TAG,
    params(
        ("id" = String, Path, description = "The ID of the route"),
    ),
    responses(
        (status = StatusCode::OK, description = "Get route success", body = ItemResponse<Route>),
        (status = StatusCode::NOT_FOUND, description = "Route not found", body = APIError),
        (status = StatusCode::INTERNAL_SERVER_ERROR, description = "Internal server error", body = APIError)
    )
)]
pub async fn get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/routes/{}", id);
    let data = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(opt) => match opt {
            Some(data) => data,
            None => {
                return APIError::NotFound(format!("Route with ID {} not found", id))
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
    path = "/routes",
    tag = OPENAPI_TAG,
    request_body(content_type = "application/json", content = Route),
    responses(
        (status = StatusCode::CREATED, description = "Route created successfully", body = ItemResponse<Route>),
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
    path = "/routes/{id}",
    tag = OPENAPI_TAG,
    params(
        ("id" = String, Path, description = "The ID of the route"),
    ),
    request_body(content_type = "application/json", content = Route),
    responses(
        (status = StatusCode::OK, description = "Route updated successfully", body = ItemResponse<Route>),
        (status = StatusCode::CREATED, description = "Route created successfully", body = ItemResponse<Route>),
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
    path = "/routes/{id}",
    tag = OPENAPI_TAG,
    params(
        ("id" = String, Path, description = "The ID of the route"),
    ),
    responses(
        (status = StatusCode::OK, description = "Route deleted successfully", body = DeleteResponse),
        (status = StatusCode::NOT_FOUND, description = "Route not found", body = APIError),
        (status = StatusCode::INTERNAL_SERVER_ERROR, description = "Internal server error", body = APIError)
    )
)]
pub async fn delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/routes/{}", id);
    match state.config_provider.delete(&key).await {
        Ok(deleted) if deleted > 0 => DeleteResponse { deleted, key }.into_response(),
        Ok(_) => APIError::NotFound(format!("Route with ID {} not found", id)).into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

async fn update(state: AppState, id: &str, body: Bytes) -> Response {
    let key = format!("/routes/{id}");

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

    let route = match serde_json::from_value::<Route>(value) {
        Ok(r) => r,
        Err(err) => {
            return APIError::BadRequest(format!("Invalid route data: {}", err)).into_response();
        }
    };

    // Each attempt's model_name must point to a currently-configured Model.
    // We check the live cache first (zero-cost) and fall back to a full
    // etcd scan to catch races against just-created routes.
    for att in &route.attempts {
        if state
            .resources
            .models
            .get_by_name(&att.model_name)
            .is_some()
        {
            continue;
        }
        match state
            .config_provider
            .get_all::<crate::config::entities::Model>("/models")
            .await
        {
            Ok(data) => {
                if !data.iter().any(|item| item.value.name == att.model_name) {
                    return APIError::BadRequest(format!(
                        "Route attempt references unknown model '{}'",
                        att.model_name
                    ))
                    .into_response();
                }
            }
            Err(err) => return APIError::from_config_error(err).into_response(),
        }
    }

    // Each referenced MCP tool group must exist. Skip the etcd
    // round-trip — tool groups are watched and the in-memory snapshot
    // is authoritative for reads (writers wait for the watcher to
    // catch up before treating their write as live).
    if !route.mcp_tool_groups.is_empty() {
        let groups = state.resources.mcp_tool_groups.list();
        let known: std::collections::HashSet<&str> =
            groups.values().map(|g| g.name.as_str()).collect();
        for name in &route.mcp_tool_groups {
            if !known.contains(name.as_str()) {
                return APIError::BadRequest(format!(
                    "Route references unknown MCP tool group '{name}'"
                ))
                .into_response();
            }
        }
    }

    // Enforce unique route names.
    if let Some(found) = state.resources.routes.get_by_name(&route.name)
        && found.id != id
    {
        return APIError::BadRequest("Route name already exists".to_string()).into_response();
    }
    match state.config_provider.get_all::<Route>("/routes").await {
        Ok(data) => {
            if data
                .iter()
                .any(|item| item.value.name == route.name && item.key != key)
            {
                return APIError::BadRequest("Route name already exists".to_string())
                    .into_response();
            }
        }
        Err(err) => return APIError::from_config_error(err).into_response(),
    }

    match state.config_provider.put(&key, &route).await {
        Ok(PutEntry::Created) => (
            StatusCode::CREATED,
            ItemResponse {
                key: key.to_string(),
                value: route,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Ok(PutEntry::Updated(_)) => (
            StatusCode::OK,
            ItemResponse {
                key: key.to_string(),
                value: route,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}
