//! Admin CRUD for governance entities (users, teams, customers,
//! business units, access profiles). One module per entity would be
//! ~150 lines of identical boilerplate × 5 — instead we generate
//! them through a macro that delegates to a single internal helper.

use axum::{
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use http::StatusCode;
use jsonschema::Validator;
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::{
    admin::{
        AppState,
        types::{APIError, DeleteResponse, ItemResponse, ListResponse},
    },
    config::PutEntry,
    utils::jsonschema::format_evaluation_error,
};

pub const OPENAPI_TAG: &str = "Governance";

/// Generic list endpoint for any etcd-stored entity. The caller
/// passes the prefix (e.g. `"/users"`).
async fn list_impl(state: AppState, prefix: &str) -> Response {
    let data = match state
        .config_provider
        .get_all::<serde_json::Value>(prefix)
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

async fn get_impl(state: AppState, prefix: &str, id: &str) -> Response {
    let key = format!("{prefix}/{id}");
    let data = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return APIError::NotFound(format!("Entity {id} not found")).into_response();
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

async fn delete_impl(state: AppState, prefix: &str, id: &str) -> Response {
    let key = format!("{prefix}/{id}");
    match state.config_provider.delete(&key).await {
        Ok(deleted) if deleted > 0 => DeleteResponse { deleted, key }.into_response(),
        Ok(_) => APIError::NotFound(format!("Entity {id} not found")).into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

async fn update_impl<T>(
    state: AppState,
    prefix: &str,
    id: &str,
    body: Bytes,
    validator: &Validator,
) -> Response
where
    T: DeserializeOwned + Serialize + utoipa::ToSchema + Send + Sync + 'static,
{
    let key = format!("{prefix}/{id}");
    let value = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(v) => v,
        Err(err) => return APIError::BadRequest(format!("Invalid JSON: {err}")).into_response(),
    };
    let evaluation = validator.evaluate(&value);
    if !evaluation.flag().valid {
        return APIError::BadRequest(format!(
            "JSON schema validation error: {}",
            format_evaluation_error(&evaluation)
        ))
        .into_response();
    }
    let parsed: T = match serde_json::from_value(value) {
        Ok(v) => v,
        Err(err) => {
            return APIError::BadRequest(format!("Invalid entity data: {err}")).into_response();
        }
    };
    match state.config_provider.put(&key, &parsed).await {
        Ok(PutEntry::Created) => (
            StatusCode::CREATED,
            ItemResponse {
                key,
                value: parsed,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Ok(PutEntry::Updated(_)) => (
            StatusCode::OK,
            ItemResponse {
                key,
                value: parsed,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

macro_rules! entity_crud {
    ($mod_name:ident, $prefix:literal, $rust_type:ty, $schema:path) => {
        pub mod $mod_name {
            use super::*;

            #[utoipa::path(
                get,
                context_path = crate::admin::PATH_PREFIX,
                path = $prefix,
                tag = super::OPENAPI_TAG,
                responses((status = 200, description = "list", body = ListResponse<ItemResponse<serde_json::Value>>))
            )]
            pub async fn list(State(state): State<AppState>) -> Response {
                list_impl(state, $prefix).await
            }

            #[utoipa::path(
                get,
                context_path = crate::admin::PATH_PREFIX,
                path = concat!($prefix, "/{id}"),
                tag = super::OPENAPI_TAG,
                params(("id" = String, Path, description = "Entity id")),
                responses((status = 200, description = "get", body = ItemResponse<serde_json::Value>))
            )]
            pub async fn get(
                State(state): State<AppState>,
                Path(id): Path<String>,
            ) -> Response {
                get_impl(state, $prefix, &id).await
            }

            #[utoipa::path(
                post,
                context_path = crate::admin::PATH_PREFIX,
                path = $prefix,
                tag = super::OPENAPI_TAG,
                responses((status = 201, description = "created", body = ItemResponse<serde_json::Value>))
            )]
            pub async fn post(State(state): State<AppState>, body: Bytes) -> Response {
                let id = Uuid::new_v4().to_string();
                update_impl::<$rust_type>(state, $prefix, &id, body, &$schema.1).await
            }

            #[utoipa::path(
                put,
                context_path = crate::admin::PATH_PREFIX,
                path = concat!($prefix, "/{id}"),
                tag = super::OPENAPI_TAG,
                params(("id" = String, Path, description = "Entity id")),
                responses((status = 200, description = "updated", body = ItemResponse<serde_json::Value>))
            )]
            pub async fn put(
                State(state): State<AppState>,
                Path(id): Path<String>,
                body: Bytes,
            ) -> Response {
                update_impl::<$rust_type>(state, $prefix, &id, body, &$schema.1).await
            }

            #[utoipa::path(
                delete,
                context_path = crate::admin::PATH_PREFIX,
                path = concat!($prefix, "/{id}"),
                tag = super::OPENAPI_TAG,
                params(("id" = String, Path, description = "Entity id")),
                responses((status = 200, description = "deleted", body = DeleteResponse))
            )]
            pub async fn delete(
                State(state): State<AppState>,
                Path(id): Path<String>,
            ) -> Response {
                delete_impl(state, $prefix, &id).await
            }
        }
    };
}

entity_crud!(
    users,
    "/users",
    crate::config::entities::User,
    crate::config::entities::governance::USERS_SCHEMA
);
entity_crud!(
    teams,
    "/teams",
    crate::config::entities::Team,
    crate::config::entities::governance::TEAMS_SCHEMA
);
entity_crud!(
    customers,
    "/customers",
    crate::config::entities::Customer,
    crate::config::entities::governance::CUSTOMERS_SCHEMA
);
entity_crud!(
    business_units,
    "/business_units",
    crate::config::entities::BusinessUnit,
    crate::config::entities::governance::BUSINESS_UNITS_SCHEMA
);
entity_crud!(
    access_profiles,
    "/access_profiles",
    crate::config::entities::AccessProfile,
    crate::config::entities::governance::ACCESS_PROFILES_SCHEMA
);
