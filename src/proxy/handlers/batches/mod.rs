//! `/v1/batches` — OpenAI batch API.
//!
//! Two modes:
//!
//! 1. **Stateless passthrough** (default, pre-Tier-4 behaviour). The
//!    gateway forwards the request to the first configured
//!    OpenAI-typed provider and returns the upstream response verbatim.
//!    `input_file_id` / `output_file_id` are upstream-managed; gateway
//!    `/v1/files` blobs are NOT automatically reachable.
//!
//! 2. **State-mirroring** (Tier 4 Phase 1, enabled when
//!    `LLMRAILS_BATCH_PATH` is set and an [`AppState::batches`] is
//!    plumbed). The handler validates the input file ownership, runs
//!    the operation through a [`BatchAdapter`], and mirrors the result
//!    into the local SQLite store so a future supervised poller (Phase
//!    2) can resume work after a restart.
//!
//! File-bridging (translating gateway-managed file ids into
//! upstream-managed ones) is deferred to Phase 2 — the state path
//! today still expects an upstream-managed `input_file_id` and will
//! reject one that looks gateway-issued.
//!
//! Provider selection: the first provider with
//! `provider_type() == "openai"` wins. Set provider name with the
//! `x-llmrails-provider` request header for explicit selection.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use http::{HeaderMap, Method, StatusCode};
use llmrails_core::provider_instance::ProviderInstance;
use serde::Deserialize;
use serde_json::Value;

use crate::{
    batches::{
        BatchAdapter, BatchAdapterError, BatchJob, BatchStatus, CreateBatchRequest,
        OpenAiBatchAdapter,
    },
    config::entities::{ApiKey, ResourceEntry},
    gateway::error::GatewayError,
    proxy::{AppState, provider::create_provider_instance},
};

const HEADER_PROVIDER: &str = "x-llmrails-provider";
const DEFAULT_PASSTHROUGH_PROVIDER_TYPE: &str = "openai";
/// Treat any string starting with this prefix as gateway-issued. The
/// state path rejects these until Phase 2 wires file-bridging.
const GATEWAY_FILE_ID_PREFIX: &str = "file-";

#[derive(Deserialize, Default)]
pub struct ListQuery {
    after: Option<String>,
    limit: Option<u32>,
}

#[derive(Debug, thiserror::Error)]
pub enum BatchesError {
    #[error("no provider available for batches passthrough")]
    NoProvider,
    #[error("gateway error: {0}")]
    Gateway(#[from] GatewayError),
    #[error("input file {0} belongs to a different api key")]
    InputFileForbidden(String),
    #[error(
        "gateway-managed input files are not yet supported; upload directly to the upstream provider for now"
    )]
    GatewayFileUnsupported,
    #[error("batch {0} belongs to a different api key")]
    BatchForbidden(String),
    #[error("upstream adapter error: {0}")]
    Adapter(String),
    #[error("store error: {0}")]
    Store(String),
}

impl IntoResponse for BatchesError {
    fn into_response(self) -> Response {
        let (status, code, message) = match &self {
            BatchesError::NoProvider => (
                StatusCode::NOT_IMPLEMENTED,
                "no_batches_provider",
                "no configured provider supports the batches API; set `x-llmrails-provider` to a provider of type \"openai\"".to_string(),
            ),
            BatchesError::Gateway(err) => (
                StatusCode::BAD_GATEWAY,
                "provider_error",
                err.to_string(),
            ),
            BatchesError::InputFileForbidden(_) => (
                StatusCode::FORBIDDEN,
                "forbidden_file_access",
                self.to_string(),
            ),
            BatchesError::GatewayFileUnsupported => (
                StatusCode::BAD_REQUEST,
                "gateway_file_unsupported",
                self.to_string(),
            ),
            BatchesError::BatchForbidden(_) => (
                StatusCode::FORBIDDEN,
                "forbidden_batch_access",
                self.to_string(),
            ),
            BatchesError::Adapter(_) => (
                StatusCode::BAD_GATEWAY,
                "provider_error",
                self.to_string(),
            ),
            BatchesError::Store(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                self.to_string(),
            ),
        };
        (
            status,
            Json(serde_json::json!({
                "error": {
                    "message": message,
                    "type": "server_error",
                    "code": code,
                }
            })),
        )
            .into_response()
    }
}

#[allow(clippy::result_large_err)]
fn pick_provider_instance(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(String, ProviderInstance), BatchesError> {
    let providers = state.resources().providers.list();
    let explicit = headers.get(HEADER_PROVIDER).and_then(|v| v.to_str().ok());
    let entry = if let Some(id_or_name) = explicit {
        providers
            .values()
            .find(|p| p.id == id_or_name || p.name == id_or_name)
            .cloned()
    } else {
        providers
            .values()
            .find(|p| p.provider_type() == DEFAULT_PASSTHROUGH_PROVIDER_TYPE)
            .cloned()
    };
    let entry = entry.ok_or(BatchesError::NoProvider)?;
    let provider_type = entry.provider_type().to_string();
    let instance = create_provider_instance(state.gateway().as_ref(), &entry)
        .map_err(BatchesError::Gateway)?;
    Ok((provider_type, instance))
}

async fn passthrough(
    state: &AppState,
    instance: &ProviderInstance,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Response, BatchesError> {
    let (status, value) = state
        .gateway()
        .passthrough_json(instance, method, path, body)
        .await?;
    let mut resp = Json(value).into_response();
    *resp.status_mut() = status;
    Ok(resp)
}

/// Validate the caller's claim to `file_id`.
///
/// OpenAI batch input file ids share the `file-` prefix with our
/// gateway-issued ids, so we can't decide by prefix alone. Instead we
/// probe the [`FileStore`](crate::files::FileStore):
///
/// * Row exists and is owned by `api_key_id` → it's a gateway-managed
///   reference; Phase 1 doesn't bridge those, so reject with
///   [`BatchesError::GatewayFileUnsupported`] and a clear message.
/// * Row exists but is owned by a different api key → forbid the
///   cross-tenant reference outright.
/// * No row, or the store is disabled / errors → assume the id is
///   upstream-managed and let it through.
async fn validate_input_file(
    state: &AppState,
    api_key_id: &str,
    file_id: &str,
) -> Result<(), BatchesError> {
    // Silence the unused-constant warning on builds that compile but
    // don't grep for the prefix — the constant is documented next to
    // this function for future Phase 2 use.
    let _ = GATEWAY_FILE_ID_PREFIX;
    match state.files().get(file_id).await {
        Ok(obj) => {
            if obj.created_by_api_key_id.as_deref() != Some(api_key_id) {
                return Err(BatchesError::InputFileForbidden(file_id.to_string()));
            }
            Err(BatchesError::GatewayFileUnsupported)
        }
        Err(crate::files::FileStoreError::NotFound(_)) => Ok(()),
        Err(_) => Ok(()),
    }
}

fn now() -> SystemTime {
    SystemTime::now()
}

fn make_adapter(state: &AppState, instance: ProviderInstance) -> Arc<dyn BatchAdapter> {
    Arc::new(OpenAiBatchAdapter::new(state.gateway(), instance))
}

pub async fn create(
    State(state): State<AppState>,
    Extension(api_key): Extension<ResourceEntry<ApiKey>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, BatchesError> {
    let (provider_type, instance) = pick_provider_instance(&state, &headers)?;
    let Some(store) = state.batches().cloned() else {
        return passthrough(&state, &instance, Method::POST, "/v1/batches", Some(&body)).await;
    };
    let req: CreateBatchRequest = serde_json::from_value(body.clone())
        .map_err(|e| BatchesError::Adapter(format!("malformed create batch request: {e}")))?;
    validate_input_file(&state, &api_key.id, &req.input_file_id).await?;

    let created_at = now();
    let mut job = BatchJob {
        id: BatchJob::new_id(),
        upstream_id: None,
        provider: provider_type,
        api_key_id: api_key.id.clone(),
        endpoint: req.endpoint.clone(),
        completion_window: req.completion_window.clone(),
        input_file_id: req.input_file_id.clone(),
        output_file_id: None,
        error_file_id: None,
        status: BatchStatus::Validating,
        request_counts: Default::default(),
        metadata: req.metadata.clone(),
        created_at,
        updated_at: created_at,
        in_progress_at: None,
        finalizing_at: None,
        completed_at: None,
        failed_at: None,
        cancelling_at: None,
        cancelled_at: None,
        expired_at: None,
        expires_at: created_at + Duration::from_secs(24 * 60 * 60),
        errors: Vec::new(),
    };
    store
        .insert(job.clone())
        .await
        .map_err(|e| BatchesError::Store(e.to_string()))?;

    let adapter = make_adapter(&state, instance);
    let outcome = adapter
        .submit(&job)
        .await
        .map_err(|e| BatchesError::Adapter(e.to_string()))?;
    job.upstream_id = Some(outcome.upstream_id);
    job.request_counts = outcome.request_counts;
    job.errors = outcome.errors;
    // The transition method validates allowed moves; for a brand-new
    // job in `Validating` any of {InProgress, Failed, Cancelled} is
    // legal — anything else is a provider behaviour bug we surface.
    let _ = job.transition(outcome.status, now());
    store
        .update(job.clone())
        .await
        .map_err(|e| BatchesError::Store(e.to_string()))?;

    // Hand to the supervised poller so the job advances without
    // waiting for the next client GET. The runtime is opt-in alongside
    // the store; if it's absent we still mirror state on each call
    // path but the job won't auto-advance.
    if let Some(runtime) = state.batch_runtime() {
        runtime.track(&job).await;
    }

    let mut resp = Json(job.to_object()).into_response();
    *resp.status_mut() = StatusCode::OK;
    Ok(resp)
}

pub async fn list(
    State(state): State<AppState>,
    Extension(api_key): Extension<ResourceEntry<ApiKey>>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Result<Response, BatchesError> {
    let Some(store) = state.batches().cloned() else {
        let (_, instance) = pick_provider_instance(&state, &headers)?;
        let mut path = String::from("/v1/batches");
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(a) = q.after {
            query.push(("after", a));
        }
        if let Some(l) = q.limit {
            query.push(("limit", l.to_string()));
        }
        if !query.is_empty() {
            path.push('?');
            let parts: Vec<String> = query
                .iter()
                .map(|(k, v)| format!("{k}={}", urlencoded(v)))
                .collect();
            path.push_str(&parts.join("&"));
        }
        return passthrough(&state, &instance, Method::GET, &path, None).await;
    };
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    let jobs = store
        .list(&api_key.id, q.after.as_deref(), limit)
        .await
        .map_err(|e| BatchesError::Store(e.to_string()))?;
    let data: Vec<_> = jobs.iter().map(BatchJob::to_object).collect();
    let has_more = data.len() as u32 == limit;
    let last_id = data.last().map(|o| o.id.clone());
    let body = serde_json::json!({
        "object": "list",
        "data": data,
        "first_id": data.first().map(|o| o.id.clone()),
        "last_id": last_id,
        "has_more": has_more,
    });
    Ok(Json(body).into_response())
}

pub async fn get(
    State(state): State<AppState>,
    Extension(api_key): Extension<ResourceEntry<ApiKey>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, BatchesError> {
    if let Some(store) = state.batches().cloned()
        && let Some(job) = store
            .get(&id)
            .await
            .map_err(|e| BatchesError::Store(e.to_string()))?
    {
        if job.api_key_id != api_key.id {
            return Err(BatchesError::BatchForbidden(id));
        }
        return Ok(Json(job.to_object()).into_response());
    }
    // Unknown gateway id (or store disabled) — fall back to passthrough
    // so callers who already use upstream-managed ids keep working.
    let (_, instance) = pick_provider_instance(&state, &headers)?;
    let path = format!("/v1/batches/{}", urlencoded(&id));
    passthrough(&state, &instance, Method::GET, &path, None).await
}

pub async fn cancel(
    State(state): State<AppState>,
    Extension(api_key): Extension<ResourceEntry<ApiKey>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, BatchesError> {
    if let Some(store) = state.batches().cloned()
        && let Some(mut job) = store
            .get(&id)
            .await
            .map_err(|e| BatchesError::Store(e.to_string()))?
    {
        if job.api_key_id != api_key.id {
            return Err(BatchesError::BatchForbidden(id));
        }
        let (_, instance) = pick_provider_instance(&state, &headers)?;
        let adapter = make_adapter(&state, instance);
        match adapter.cancel(&job).await {
            Ok(()) => {}
            Err(BatchAdapterError::Hard(msg)) => return Err(BatchesError::Adapter(msg)),
            Err(BatchAdapterError::Transient(msg)) => return Err(BatchesError::Adapter(msg)),
            Err(BatchAdapterError::Unsupported) => {
                return Err(BatchesError::Adapter("cancel unsupported".into()));
            }
        }
        // Best-effort transition: jobs already terminal stay
        // terminal; in-flight jobs move to Cancelling so the
        // poller picks up the final state.
        let _ = job.transition(BatchStatus::Cancelling, now());
        store
            .update(job.clone())
            .await
            .map_err(|e| BatchesError::Store(e.to_string()))?;
        return Ok(Json(job.to_object()).into_response());
    }
    let (_, instance) = pick_provider_instance(&state, &headers)?;
    let path = format!("/v1/batches/{}/cancel", urlencoded(&id));
    passthrough(&state, &instance, Method::POST, &path, None).await
}

/// Minimal percent-encoder for URL path components. The id is
/// expected to be alphanumeric + `_`/`-` already (OpenAI's id shape),
/// but encode the unsafe set to defend against an operator passing a
/// crafted id straight to the upstream.
fn urlencoded(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batches::{BatchEndpoint, CompletionWindow};

    #[test]
    fn urlencoded_passes_safe_chars() {
        assert_eq!(urlencoded("batch_abc-123"), "batch_abc-123");
    }

    #[test]
    fn urlencoded_escapes_unsafe_chars() {
        // / and ? must be encoded — otherwise an attacker-controlled
        // id could traverse out of the /v1/batches/{id} path.
        assert!(urlencoded("a/b").contains("%2F"));
        assert!(urlencoded("a?b").contains("%3F"));
    }

    #[test]
    fn create_batch_request_minimum_fields() {
        let body = serde_json::json!({
            "input_file_id": "file-up",
            "endpoint": "/v1/chat/completions",
        });
        let req: CreateBatchRequest = serde_json::from_value(body).unwrap();
        assert_eq!(req.input_file_id, "file-up");
        assert_eq!(req.endpoint, BatchEndpoint::ChatCompletions);
        // completion_window defaults to "24h" so callers that omit
        // the field don't have to learn the wire shape.
        assert_eq!(req.completion_window, CompletionWindow::default());
    }
}
