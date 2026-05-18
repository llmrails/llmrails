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
//! 2. **State-mirroring** (enabled when `LLMRAILS_BATCH_PATH` is set
//!    and an [`AppState::batches`] is plumbed). The handler validates
//!    input file ownership, optionally bridges a gateway-managed file
//!    to the upstream (reading bytes via the [`FileStore`] and POSTing
//!    them to the upstream's `/v1/files` with `purpose=batch`), runs
//!    the operation through a [`BatchAdapter`], and mirrors the result
//!    into the local SQLite store. The supervised poller drives state
//!    forward and the boot path replays any active rows from a prior
//!    process incarnation.
//!
//! File-bridging metadata: when a job's `input_file_id` was bridged,
//! the original gateway id is recorded under
//! `metadata.llmrails.gateway_input_file_id` for traceability.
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
        BatchAdapter, BatchAdapterError, BatchJob, BatchStatus, BedrockBatchAdapter,
        CreateBatchRequest, OpenAiBatchAdapter,
    },
    config::entities::{ApiKey, ResourceEntry, providers::Provider},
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
    let (provider_type, instance, _entry) = pick_provider_entry(state, headers)?;
    Ok((provider_type, instance))
}

/// Same selection rule as [`pick_provider_instance`] but also returns
/// the [`ResourceEntry<Provider>`] so callers needing provider-typed
/// config (e.g. Bedrock's `BatchCapability`) can read it without a
/// second registry lookup.
fn pick_provider_entry(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(String, ProviderInstance, ResourceEntry<Provider>), BatchesError> {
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
    Ok((provider_type, instance, entry))
}

/// Extract Bedrock's per-provider batch config off a provider entry.
/// Local-only because the match on `ProviderConfig` is otherwise
/// invisible to the rest of the handler. Returns `None` for non-
/// Bedrock providers or Bedrock providers without a `batch:` block.
fn bedrock_batch_config_for(
    entry: &ResourceEntry<Provider>,
) -> Option<llmrails_core::providers::bedrock::BedrockBatchConfig> {
    use crate::config::entities::providers::ProviderConfig;
    match &entry.provider {
        ProviderConfig::Bedrock(c) => c.batch.as_deref().cloned(),
        _ => None,
    }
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

/// Probe the [`FileStore`](crate::files::FileStore) for `file_id` and
/// classify ownership.
///
/// Returns:
/// * `Ok(Some(bytes))` — gateway-managed file owned by `api_key_id`;
///   bytes are loaded ready for bridging to the upstream.
/// * `Ok(None)` — id is not gateway-managed (no row, or the store is
///   disabled / errored on lookup). Caller treats it as
///   upstream-managed and forwards verbatim.
/// * `Err(InputFileForbidden)` — row exists but belongs to a
///   different api key. Hard reject.
async fn resolve_input_file(
    files: &dyn crate::files::FileStore,
    api_key_id: &str,
    file_id: &str,
) -> Result<Option<(String, bytes::Bytes)>, BatchesError> {
    let _ = GATEWAY_FILE_ID_PREFIX;
    let obj = match files.get(file_id).await {
        Ok(o) => o,
        Err(crate::files::FileStoreError::NotFound(_)) => return Ok(None),
        Err(_) => return Ok(None),
    };
    if obj.created_by_api_key_id.as_deref() != Some(api_key_id) {
        return Err(BatchesError::InputFileForbidden(file_id.to_string()));
    }
    let bytes = files
        .content(file_id)
        .await
        .map_err(|e| BatchesError::Store(format!("read input file bytes: {e}")))?;
    Ok(Some((obj.filename, bytes)))
}

fn now() -> SystemTime {
    SystemTime::now()
}

fn make_openai_adapter(state: &AppState, instance: ProviderInstance) -> Arc<OpenAiBatchAdapter> {
    Arc::new(OpenAiBatchAdapter::new(state.gateway(), instance))
}

/// Build a poll/cancel-capable adapter for the given provider.
/// Submission requires inline bytes for Anthropic and Bedrock — the
/// `create` handler constructs those bytes-bearing adapters inline
/// rather than going through this helper.
fn make_adapter(
    state: &AppState,
    provider_type: &str,
    instance: ProviderInstance,
    entry: &ResourceEntry<Provider>,
) -> Result<Arc<dyn BatchAdapter>, BatchesError> {
    match provider_type {
        "openai" => Ok(make_openai_adapter(state, instance) as Arc<dyn BatchAdapter>),
        "anthropic" => Ok(
            Arc::new(crate::batches::AnthropicMessageBatchesAdapter::new(
                state.gateway(),
                instance,
            )) as Arc<dyn BatchAdapter>,
        ),
        "bedrock" => {
            let batch_cfg = bedrock_batch_config_for(entry).ok_or_else(|| {
                BatchesError::Adapter("bedrock provider missing `batch` config block".to_string())
            })?;
            let adapter = BedrockBatchAdapter::try_from_instance(&instance, batch_cfg)
                .map_err(|e| BatchesError::Adapter(format!("bedrock adapter construction: {e}")))?;
            Ok(Arc::new(adapter) as Arc<dyn BatchAdapter>)
        }
        other => Err(BatchesError::Adapter(format!(
            "provider type {other:?} not supported for /v1/batches"
        ))),
    }
}

/// Metadata key the bridged input's original gateway file id is
/// stored under, for traceability + future garbage collection.
const META_GATEWAY_INPUT_FILE_ID: &str = "llmrails.gateway_input_file_id";

pub async fn create(
    State(state): State<AppState>,
    Extension(api_key): Extension<ResourceEntry<ApiKey>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, BatchesError> {
    let (provider_type, instance, entry) = pick_provider_entry(&state, &headers)?;
    let Some(store) = state.batches().cloned() else {
        return passthrough(&state, &instance, Method::POST, "/v1/batches", Some(&body)).await;
    };
    let req: CreateBatchRequest = serde_json::from_value(body.clone())
        .map_err(|e| BatchesError::Adapter(format!("malformed create batch request: {e}")))?;

    // Resolve gateway-managed input files BEFORE inserting the row.
    // If the upstream upload fails, we'd rather not leave an orphan
    // `validating` row in the store.
    let bridged_input =
        resolve_input_file(state.files().as_ref(), &api_key.id, &req.input_file_id).await?;

    // Per-provider input shaping. OpenAI takes an upstream file id;
    // we upload the bridged bytes and swap in the upstream-issued id.
    // Anthropic has no file API — we MUST have inline bytes, so the
    // adapter is constructed bytes-bearing and `input_file_id`
    // continues to reference the gateway file id (used only for
    // traceability — Anthropic never sees it).
    let (effective_input_file_id, gateway_input_metadata, submit_adapter): (
        String,
        Option<String>,
        Arc<dyn BatchAdapter>,
    ) = match provider_type.as_str() {
        "anthropic" => {
            let (_filename, bytes) = bridged_input.ok_or_else(|| {
                BatchesError::Adapter(
                    "anthropic batches require a gateway-managed input file (the upstream has no file upload API); upload via /v1/files first".into(),
                )
            })?;
            let adapter = Arc::new(
                crate::batches::AnthropicMessageBatchesAdapter::new(state.gateway(), instance)
                    .with_input_bytes(bytes),
            ) as Arc<dyn BatchAdapter>;
            (
                req.input_file_id.clone(),
                Some(req.input_file_id.clone()),
                adapter,
            )
        }
        "bedrock" => {
            // Bedrock has no upstream file API — the gateway must
            // PUT the input JSONL to S3 itself, so we need the raw
            // bytes from `/v1/files` exactly like Anthropic.
            let (_filename, bytes) = bridged_input.ok_or_else(|| {
                BatchesError::Adapter(
                    "bedrock batches require a gateway-managed input file (the upstream stages inputs in S3); upload via /v1/files first".into(),
                )
            })?;
            let batch_cfg = bedrock_batch_config_for(&entry).ok_or_else(|| {
                BatchesError::Adapter(
                    "bedrock provider missing `batch` config block — set `s3_input_bucket`, `s3_output_bucket`, `s3_role_arn`, and `model_id` on the provider definition".to_string(),
                )
            })?;
            let adapter = BedrockBatchAdapter::try_from_instance(&instance, batch_cfg)
                .map_err(|e| BatchesError::Adapter(format!("bedrock adapter construction: {e}")))?
                .with_input_bytes(bytes);
            (
                req.input_file_id.clone(),
                Some(req.input_file_id.clone()),
                Arc::new(adapter) as Arc<dyn BatchAdapter>,
            )
        }
        _ => {
            let openai_adapter = make_openai_adapter(&state, instance);
            let (file_id, gateway_meta) = if let Some((filename, bytes)) = bridged_input {
                let upstream_file_id = openai_adapter
                    .upload_input_file(&filename, bytes)
                    .await
                    .map_err(|e| BatchesError::Adapter(format!("bridge upload failed: {e}")))?;
                (upstream_file_id, Some(req.input_file_id.clone()))
            } else {
                (req.input_file_id.clone(), None)
            };
            (
                file_id,
                gateway_meta,
                openai_adapter as Arc<dyn BatchAdapter>,
            )
        }
    };

    let mut metadata = req.metadata.clone().unwrap_or_default();
    if let Some(gateway_id) = gateway_input_metadata.as_ref() {
        metadata.insert(META_GATEWAY_INPUT_FILE_ID.to_string(), gateway_id.clone());
    }
    let metadata = if metadata.is_empty() {
        None
    } else {
        Some(metadata)
    };

    let created_at = now();
    let mut job = BatchJob {
        id: BatchJob::new_id(),
        upstream_id: None,
        provider: provider_type,
        api_key_id: api_key.id.clone(),
        endpoint: req.endpoint.clone(),
        completion_window: req.completion_window.clone(),
        input_file_id: effective_input_file_id,
        output_file_id: None,
        error_file_id: None,
        status: BatchStatus::Validating,
        request_counts: Default::default(),
        metadata,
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

    let outcome = submit_adapter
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
        let (provider_type, instance, entry) = pick_provider_entry(&state, &headers)?;
        let adapter = make_adapter(&state, &provider_type, instance, &entry)?;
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
    use crate::files::FileStore;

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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_input_file_returns_bytes_when_owned() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::files::LocalFileStore::new(dir.path()).unwrap();
        let obj = store
            .put(
                "input.jsonl".into(),
                "batch".into(),
                bytes::Bytes::from_static(b"{\"line\": 1}\n"),
                Some("api-key-1".into()),
            )
            .await
            .unwrap();
        let resolved = resolve_input_file(&store, "api-key-1", &obj.id)
            .await
            .unwrap();
        let (filename, bytes) = resolved.expect("gateway-managed file resolves to bytes");
        assert_eq!(filename, "input.jsonl");
        assert_eq!(&bytes[..], b"{\"line\": 1}\n");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_input_file_forbids_cross_key() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::files::LocalFileStore::new(dir.path()).unwrap();
        let obj = store
            .put(
                "x.jsonl".into(),
                "batch".into(),
                bytes::Bytes::from_static(b"x"),
                Some("owner-key".into()),
            )
            .await
            .unwrap();
        let err = resolve_input_file(&store, "intruder-key", &obj.id)
            .await
            .unwrap_err();
        assert!(matches!(err, BatchesError::InputFileForbidden(_)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_input_file_returns_none_for_unknown_id() {
        // Upstream-managed (or simply unknown) ids fall through —
        // the handler forwards them verbatim, matching pre-bridging
        // behaviour.
        let dir = tempfile::tempdir().unwrap();
        let store = crate::files::LocalFileStore::new(dir.path()).unwrap();
        let resolved = resolve_input_file(&store, "k", "file-not-in-store")
            .await
            .unwrap();
        assert!(resolved.is_none());
    }
}
