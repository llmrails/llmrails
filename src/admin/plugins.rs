//! Admin CRUD for [`Plugin`] resources. Mirrors the webhooks endpoint
//! shape — the runtime loader doesn't live here; this is the durable
//! config surface only.

use axum::{
    Json,
    extract::{Multipart, Path, State},
    response::{IntoResponse, Response},
};
use base64::Engine as _;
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
        entities::{
            Plugin,
            plugins::{PluginSource as EntitySource, SCHEMA_VALIDATOR},
        },
    },
    utils::jsonschema::format_evaluation_error,
};

pub const OPENAPI_TAG: &str = "Plugins";

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/plugins",
    tag = OPENAPI_TAG,
    responses((status = 200, description = "list", body = ListResponse<ItemResponse<Plugin>>))
)]
pub async fn list(State(state): State<AppState>) -> Response {
    let data = match state
        .config_provider
        .get_all::<serde_json::Value>("/plugins")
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
    path = "/plugins/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Plugin id")),
    responses((status = 200, description = "get", body = ItemResponse<Plugin>))
)]
pub async fn get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/plugins/{id}");
    let data = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return APIError::NotFound(format!("Plugin {id} not found")).into_response();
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
    path = "/plugins",
    tag = OPENAPI_TAG,
    responses((status = 201, description = "created", body = ItemResponse<Plugin>))
)]
pub async fn post(State(state): State<AppState>, body: Bytes) -> Response {
    update(state, &Uuid::new_v4().to_string(), body).await
}

#[utoipa::path(
    put,
    context_path = crate::admin::PATH_PREFIX,
    path = "/plugins/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Plugin id")),
    responses((status = 200, description = "updated", body = ItemResponse<Plugin>))
)]
pub async fn put(State(state): State<AppState>, Path(id): Path<String>, body: Bytes) -> Response {
    update(state, &id, body).await
}

#[utoipa::path(
    delete,
    context_path = crate::admin::PATH_PREFIX,
    path = "/plugins/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Plugin id")),
    responses((status = 200, description = "deleted", body = DeleteResponse))
)]
pub async fn delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/plugins/{id}");
    match state.config_provider.delete(&key).await {
        Ok(deleted) if deleted > 0 => DeleteResponse { deleted, key }.into_response(),
        Ok(_) => APIError::NotFound(format!("Plugin {id} not found")).into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

/// Accepts a multipart upload with a single `.wasm` file field
/// (any field name works; the first file-shaped part is taken). The
/// server base64-encodes the bytes and replaces the existing
/// plugin's `source` with a `bytes`-typed variant. Returns the
/// updated entity. The plugin must already exist (POST or PUT a
/// stub entity first); upload is purely a body swap.
#[utoipa::path(
    post,
    context_path = crate::admin::PATH_PREFIX,
    path = "/plugins/{id}/upload",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Plugin id")),
    responses(
        (status = 200, description = "uploaded", body = UploadResponse),
        (status = 404, description = "plugin not found"),
        (status = 400, description = "bad multipart"),
    )
)]
pub async fn upload(
    State(state): State<AppState>,
    Path(id): Path<String>,
    mut form: Multipart,
) -> Response {
    let key = format!("/plugins/{id}");
    let existing = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return APIError::NotFound(format!("Plugin {id} not found")).into_response();
        }
        Err(err) => return APIError::from_config_error(err).into_response(),
    };
    let bytes = match read_first_file(&mut form).await {
        Ok(b) => b,
        Err(msg) => return APIError::BadRequest(msg).into_response(),
    };
    if bytes.is_empty() {
        return APIError::BadRequest("uploaded file was empty".into()).into_response();
    }

    let mut plugin: Plugin = match serde_json::from_value(existing.value.clone()) {
        Ok(p) => p,
        Err(e) => {
            return APIError::InternalError(format!("existing entity invalid: {e}"))
                .into_response();
        }
    };
    let size = bytes.len();
    let sha = sha256_hex(&bytes);
    plugin.source = EntitySource::Bytes {
        bytes_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
    };

    match state.config_provider.put(&key, &plugin).await {
        Ok(_) => (
            StatusCode::OK,
            Json(UploadResponse {
                key,
                size,
                sha256: sha,
            }),
        )
            .into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct UploadResponse {
    pub key: String,
    pub size: usize,
    pub sha256: String,
}

async fn read_first_file(form: &mut Multipart) -> Result<Vec<u8>, String> {
    while let Some(field) = form
        .next_field()
        .await
        .map_err(|e| format!("multipart parse error: {e}"))?
    {
        // Accept any field; the smallest plausible client only sends
        // one part. Reject parts with no filename so a stray text
        // field doesn't get treated as wasm bytes.
        if field.file_name().is_none() {
            continue;
        }
        let bytes = field
            .bytes()
            .await
            .map_err(|e| format!("multipart read error: {e}"))?
            .to_vec();
        return Ok(bytes);
    }
    Err("no file part in upload".into())
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Per-plugin invocation event ring buffer. Only present when the
/// gateway is built with the `wasm-plugins` feature; without it the
/// route returns 501.
/// Per-plugin invocation event ring buffer. Only present when the
/// gateway is built with the `wasm-plugins` feature; without it the
/// route returns 501.
#[cfg(feature = "wasm-plugins")]
#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/plugins/{id}/events",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Plugin id")),
    responses((status = 200, description = "events", body = serde_json::Value))
)]
pub async fn events(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/plugins/{id}");
    let existing = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return APIError::NotFound(format!("Plugin {id} not found")).into_response();
        }
        Err(err) => return APIError::from_config_error(err).into_response(),
    };
    let plugin: Plugin = match serde_json::from_value(existing.value) {
        Ok(p) => p,
        Err(e) => {
            return APIError::InternalError(format!("existing entity invalid: {e}"))
                .into_response();
        }
    };
    let Some(pipeline) = state.wasm_pipeline() else {
        return APIError::InternalError("wasm pipeline not initialized".into()).into_response();
    };
    let events = pipeline.events(&plugin.name);
    (
        StatusCode::OK,
        Json(serde_json::json!({ "events": events })),
    )
        .into_response()
}

#[cfg(not(feature = "wasm-plugins"))]
pub async fn events(State(_state): State<AppState>, Path(_id): Path<String>) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(serde_json::json!({
            "error": "wasm-plugins feature not enabled in this build"
        })),
    )
        .into_response()
}

/// Side-effect-free invocation of one plugin against a synthetic
/// envelope. Used by the admin UI's "Test plugin" panel. Body shape:
///
/// ```json
/// {
///   "method": "POST",
///   "path": "/v1/chat/completions",
///   "headers": { "x-tenant": "acme" },
///   "api_key_id": "k_test",
///   "now_unix": 0
/// }
/// ```
///
/// Returns the plugin's decision plus the outcome label and elapsed
/// microseconds. Does **not** push to the events ring or record
/// metrics — operators want a probe, not production traffic.
#[cfg(feature = "wasm-plugins")]
#[utoipa::path(
    post,
    context_path = crate::admin::PATH_PREFIX,
    path = "/plugins/{id}/test",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Plugin id")),
    responses((status = 200, description = "decision", body = serde_json::Value))
)]
pub async fn test(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(envelope): Json<TestRequest>,
) -> Response {
    let key = format!("/plugins/{id}");
    let existing = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return APIError::NotFound(format!("Plugin {id} not found")).into_response();
        }
        Err(err) => return APIError::from_config_error(err).into_response(),
    };
    let plugin: Plugin = match serde_json::from_value(existing.value) {
        Ok(p) => p,
        Err(e) => {
            return APIError::InternalError(format!("existing entity invalid: {e}"))
                .into_response();
        }
    };
    let Some(pipeline) = state.wasm_pipeline() else {
        return APIError::InternalError("wasm pipeline not initialized".into()).into_response();
    };

    let headers_owned: Vec<(String, String)> = envelope.headers.into_iter().collect();
    let now_unix = envelope.now_unix.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    });
    let env = llmrails_plugin_wasm::RequestEnvelope {
        method: envelope.method.as_deref().unwrap_or("POST"),
        path: envelope.path.as_deref().unwrap_or("/"),
        headers: &headers_owned,
        model: envelope.model.as_deref(),
        api_key_id: envelope.api_key_id.as_deref(),
        now_unix,
        config: &serde_json::Value::Null,
    };
    match pipeline.test_invoke(&plugin.name, &env).await {
        Some(report) => (StatusCode::OK, Json(report)).into_response(),
        None => APIError::NotFound(format!(
            "Plugin {} not loaded in runtime (still compiling, or removed)",
            plugin.name
        ))
        .into_response(),
    }
}

#[cfg(feature = "wasm-plugins")]
#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct TestRequest {
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key_id: Option<String>,
    #[serde(default)]
    pub now_unix: Option<u64>,
}

#[cfg(not(feature = "wasm-plugins"))]
pub async fn test(State(_state): State<AppState>, Path(_id): Path<String>) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(serde_json::json!({
            "error": "wasm-plugins feature not enabled in this build"
        })),
    )
        .into_response()
}

async fn update(state: AppState, id: &str, body: Bytes) -> Response {
    let key = format!("/plugins/{id}");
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
    let plugin = match serde_json::from_value::<Plugin>(value) {
        Ok(v) => v,
        Err(err) => {
            return APIError::BadRequest(format!("Invalid plugin data: {err}")).into_response();
        }
    };
    match state.config_provider.put(&key, &plugin).await {
        Ok(PutEntry::Created) => (
            StatusCode::CREATED,
            ItemResponse {
                key,
                value: plugin,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Ok(PutEntry::Updated(_)) => (
            StatusCode::OK,
            ItemResponse {
                key,
                value: plugin,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}
