//! Admin CRUD for [`Prompt`] resources. Mirrors the webhooks /
//! plugins endpoint shape.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    admin::{
        AppState,
        types::{APIError, DeleteResponse, ItemResponse, ListResponse},
    },
    config::{
        PutEntry,
        entities::{Prompt, prompts::SCHEMA_VALIDATOR},
    },
    prompts::{PromptRef, resolve},
    utils::jsonschema::format_evaluation_error,
};

pub const OPENAPI_TAG: &str = "Prompts";

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/prompts",
    tag = OPENAPI_TAG,
    responses((status = 200, description = "list", body = ListResponse<ItemResponse<Prompt>>))
)]
pub async fn list(State(state): State<AppState>) -> Response {
    let data = match state
        .config_provider
        .get_all::<serde_json::Value>("/prompts")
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
    path = "/prompts/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Prompt id")),
    responses((status = 200, description = "get", body = ItemResponse<Prompt>))
)]
pub async fn get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/prompts/{id}");
    let data = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return APIError::NotFound(format!("Prompt {id} not found")).into_response();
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
    path = "/prompts",
    tag = OPENAPI_TAG,
    responses((status = 201, description = "created", body = ItemResponse<Prompt>))
)]
pub async fn post(State(state): State<AppState>, body: Bytes) -> Response {
    update(state, &Uuid::new_v4().to_string(), body).await
}

#[utoipa::path(
    put,
    context_path = crate::admin::PATH_PREFIX,
    path = "/prompts/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Prompt id")),
    responses((status = 200, description = "updated", body = ItemResponse<Prompt>))
)]
pub async fn put(State(state): State<AppState>, Path(id): Path<String>, body: Bytes) -> Response {
    update(state, &id, body).await
}

#[utoipa::path(
    delete,
    context_path = crate::admin::PATH_PREFIX,
    path = "/prompts/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "Prompt id")),
    responses((status = 200, description = "deleted", body = DeleteResponse))
)]
pub async fn delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/prompts/{id}");
    match state.config_provider.delete(&key).await {
        Ok(deleted) if deleted > 0 => DeleteResponse { deleted, key }.into_response(),
        Ok(_) => APIError::NotFound(format!("Prompt {id} not found")).into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

/// Body of `POST /prompts/{name}/preview`. The admin UI's "test
/// prompt" button posts this to get back the rendered string
/// without storing or shipping anything to a provider.
#[derive(Debug, Deserialize, ToSchema)]
pub struct PreviewRequest {
    /// Caller-supplied variables, keyed by name (same shape as the
    /// `variables` map on the proxy-side [`PromptRef`]).
    #[serde(default)]
    pub variables: HashMap<String, String>,
    /// Optional version pin. When set and the stored prompt's
    /// version differs, the endpoint mirrors the proxy's
    /// `VersionMismatch` 400 so the admin UI can warn the operator
    /// before they save a change that an existing caller is
    /// pinned to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
}

/// Response body of `POST /prompts/{name}/preview`. Echoes back
/// the resolved metadata + the substituted text. Identical to what
/// the proxy would prepend as a system message.
#[derive(Debug, Serialize, ToSchema)]
pub struct PreviewResponse {
    pub rendered: String,
    pub prompt_name: String,
    pub prompt_version: u64,
}

#[utoipa::path(
    post,
    context_path = crate::admin::PATH_PREFIX,
    path = "/prompts/{name}/preview",
    tag = OPENAPI_TAG,
    params(("name" = String, Path, description = "Prompt name (the entity's `name` field, NOT the resource id)")),
    request_body = PreviewRequest,
    responses(
        (status = 200, description = "rendered preview", body = PreviewResponse),
        (status = 400, description = "validation failure"),
        (status = 404, description = "prompt not found"),
    )
)]
pub async fn preview(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<PreviewRequest>,
) -> Response {
    match render_preview(&state.resources.prompts, name, body).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => err.into_response(),
    }
}

/// Plain-data inner half of [`preview`]. Doesn't depend on Axum
/// state, so unit tests can exercise the full happy / error
/// matrix without spinning up a Router or constructing an
/// [`AppState`].
pub(super) async fn render_preview(
    store: &crate::config::entities::prompts::PromptsStore,
    name: String,
    body: PreviewRequest,
) -> Result<PreviewResponse, APIError> {
    let prompt_ref = PromptRef::Full {
        id: name,
        version: body.version,
        variables: body.variables,
    };
    match resolve(store, &prompt_ref).await {
        Ok(resolved) => Ok(PreviewResponse {
            rendered: resolved.rendered,
            prompt_name: resolved.prompt_name,
            prompt_version: resolved.prompt_version,
        }),
        Err(err) => match err {
            crate::prompts::ResolveError::NotFound(_) => Err(APIError::NotFound(err.to_string())),
            _ => Err(APIError::BadRequest(err.to_string())),
        },
    }
}

async fn update(state: AppState, id: &str, body: Bytes) -> Response {
    let key = format!("/prompts/{id}");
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
    let prompt = match serde_json::from_value::<Prompt>(value) {
        Ok(v) => v,
        Err(err) => {
            return APIError::BadRequest(format!("Invalid prompt data: {err}")).into_response();
        }
    };
    // Reject name collisions on create (different id, same name) so
    // the "use prompt 'X'" lookup stays unambiguous.
    if let Some(existing) = state.resources.prompts.get_by_name(&prompt.name)
        && existing.id != id
    {
        return APIError::BadRequest(format!("Prompt with name '{}' already exists", prompt.name))
            .into_response();
    }
    // Immutable past-version snapshot: write the new entity to a
    // separate-root path BEFORE updating the canonical pointer.
    // The path lives at `/prompt_versions/{id}/{N}` rather than as
    // a sub-key under `/prompts/{id}` because etcd's `get_all_raw`
    // uses string-prefix matching — a `/prompts/{id}/v/...`
    // sub-path would leak into every list-by-prefix the admin API
    // does against `/prompts`. Different root keeps the snapshot
    // trail out of the canonical entity stream entirely.
    let versioned_key = format!("/prompt_versions/{id}/{}", prompt.version);
    if let Err(err) = state.config_provider.put(&versioned_key, &prompt).await {
        log::warn!(
            "prompts: failed to snapshot version {} at {versioned_key}: {err}; canonical write will still proceed",
            prompt.version,
        );
    } else {
        prune_old_versions(&state.config_provider, id, prompt.version).await;
    }

    match state.config_provider.put(&key, &prompt).await {
        Ok(PutEntry::Created) => (
            StatusCode::CREATED,
            ItemResponse {
                key,
                value: prompt,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Ok(PutEntry::Updated(_)) => (
            StatusCode::OK,
            ItemResponse {
                key,
                value: prompt,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

/// Retain the most recent [`MAX_RETAINED_VERSIONS`] snapshots per
/// prompt. Older entries are dropped to keep the etcd namespace
/// bounded — without this a long-lived gateway accumulates one
/// versioned key per `helm upgrade` -driven config push.
///
/// Best-effort: a list-then-delete loop. Any single failure logs and
/// continues; the canonical pointer write that follows is the
/// authoritative state.
const MAX_RETAINED_VERSIONS: usize = 50;

async fn prune_old_versions(
    provider: &std::sync::Arc<dyn crate::config::ConfigProvider>,
    id: &str,
    current_version: u64,
) {
    let prefix = format!("/prompt_versions/{id}/");
    let entries = match provider.get_all::<serde_json::Value>(&prefix).await {
        Ok(e) => e,
        Err(err) => {
            log::debug!(
                "prompts: list versioned snapshots at {prefix} failed: {err}; skipping prune"
            );
            return;
        }
    };
    if entries.len() <= MAX_RETAINED_VERSIONS {
        return;
    }
    // Sort by trailing /v/{n} numeric suffix descending so the
    // newest stay. Keys we can't parse fall back to 0 and end up
    // near the tail.
    let mut numbered: Vec<(u64, String)> = entries
        .into_iter()
        .map(|e| {
            let v = e
                .key
                .rsplit('/')
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            (v, e.key)
        })
        .collect();
    numbered.sort_by_key(|(v, _)| std::cmp::Reverse(*v));
    let _ = current_version; // retained for future logging context
    for (_, key) in numbered.into_iter().skip(MAX_RETAINED_VERSIONS) {
        if let Err(err) = provider.delete(&key).await {
            log::debug!("prompts: failed to prune snapshot {key}: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for the preview endpoint. We exercise the inner
    //! `render_preview` helper rather than the full Axum handler so
    //! the test doesn't have to construct a 12-field `AppState`.
    //! Status-code mapping is the only logic this layer adds on
    //! top of the heavily-tested [`crate::prompts::resolve`].

    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::*;
    use crate::config::entities::prompts::PromptsStore;
    use crate::config::{ConfigEvent, ConfigEventReceiver, ConfigProvider, GetEntry, PutEntry};

    struct InMemoryProvider {
        data: Vec<(String, Vec<u8>)>,
        watch_rx: Mutex<Option<ConfigEventReceiver>>,
    }

    impl InMemoryProvider {
        fn with_prompts(prompts: &[serde_json::Value]) -> Arc<Self> {
            let (_tx, rx) = mpsc::channel::<ConfigEvent>(8);
            let data = prompts
                .iter()
                .map(|p| {
                    let key = format!("/prompts/{}", p["name"].as_str().expect("fixture has name"));
                    (key, serde_json::to_vec(p).expect("fixture serialises"))
                })
                .collect();
            Arc::new(Self {
                data,
                watch_rx: Mutex::new(Some(rx)),
            })
        }
    }

    #[async_trait]
    impl ConfigProvider for InMemoryProvider {
        async fn get_all_raw(
            &self,
            _prefix: Option<&str>,
        ) -> Result<Vec<GetEntry<Vec<u8>>>, String> {
            Ok(self
                .data
                .iter()
                .enumerate()
                .map(|(i, (k, v))| GetEntry {
                    key: k.clone(),
                    value: v.clone(),
                    create_revision: i as i64 + 1,
                    mod_revision: i as i64 + 1,
                })
                .collect())
        }
        async fn get_raw(&self, _: &str) -> Result<Option<GetEntry<Vec<u8>>>, String> {
            Ok(None)
        }
        async fn put_raw(&self, _: &str, _: Vec<u8>) -> Result<PutEntry<Vec<u8>>, String> {
            Ok(PutEntry::Created)
        }
        async fn delete(&self, _: &str) -> Result<i64, String> {
            Ok(0)
        }
        async fn watch(&self, _: Option<&str>) -> anyhow::Result<ConfigEventReceiver> {
            Ok(self.watch_rx.lock().unwrap().take().expect("watch once"))
        }
        async fn shutdown(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    async fn store_with(value: serde_json::Value) -> PromptsStore {
        let provider = InMemoryProvider::with_prompts(&[value]);
        PromptsStore::new(provider).await
    }

    #[tokio::test]
    async fn renders_with_variables() {
        let store = store_with(json!({
            "name": "translate",
            "body": "Translate {{text}} to {{lang}}",
            "version": 2,
            "variables": [
                { "name": "text", "required": true },
                { "name": "lang", "required": true }
            ]
        }))
        .await;
        let mut vars = HashMap::new();
        vars.insert("text".into(), "hello".into());
        vars.insert("lang".into(), "fr".into());
        let resp = render_preview(
            &store,
            "translate".into(),
            PreviewRequest {
                variables: vars,
                version: None,
            },
        )
        .await
        .unwrap_or_else(|_| panic!("preview should succeed"));
        assert_eq!(resp.rendered, "Translate hello to fr");
        assert_eq!(resp.prompt_name, "translate");
        assert_eq!(resp.prompt_version, 2);
    }

    #[tokio::test]
    async fn missing_required_variable_yields_bad_request() {
        let store = store_with(json!({
            "name": "p",
            "body": "{{x}}",
            "variables": [{ "name": "x", "required": true }]
        }))
        .await;
        let err = render_preview(
            &store,
            "p".into(),
            PreviewRequest {
                variables: HashMap::new(),
                version: None,
            },
        )
        .await
        .expect_err("missing required variable must error");
        assert!(matches!(err, APIError::BadRequest(_)));
    }

    #[tokio::test]
    async fn unknown_prompt_yields_not_found() {
        let store = store_with(json!({ "name": "exists", "body": "hi" })).await;
        let err = render_preview(
            &store,
            "does-not-exist".into(),
            PreviewRequest {
                variables: HashMap::new(),
                version: None,
            },
        )
        .await
        .expect_err("unknown prompt must error");
        assert!(matches!(err, APIError::NotFound(_)));
    }
}
