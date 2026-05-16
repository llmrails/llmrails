//! `/v1/batches` — OpenAI batch API passthrough.
//!
//! The gateway does not run batches itself. It forwards the request
//! to the first configured OpenAI-typed provider and returns the
//! upstream response verbatim. This means:
//!
//! * `input_file_id` / `output_file_id` are **upstream-managed**
//!   ids. Files uploaded via the gateway's `/v1/files` endpoints are
//!   *not* automatically reachable; users wanting batches today need
//!   to upload their input file via the upstream OpenAI account
//!   directly (or via a separate provider-aware client).
//! * Cross-provider batches (Anthropic batch API, Bedrock batch
//!   inference) are out of scope for v1 — those wire shapes differ
//!   substantially. A B4.7 follow-up would translate.
//!
//! Provider selection: the first provider with
//! `provider_type() == "openai"` wins. Set provider name with the
//! `x-llmrails-provider` request header for explicit selection.

use axum::{
    Json,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use http::{HeaderMap, Method, StatusCode};
use llmrails_core::provider_instance::ProviderInstance;
use serde::Deserialize;
use serde_json::Value;

use crate::{
    gateway::error::GatewayError,
    proxy::{AppState, provider::create_provider_instance},
};

const HEADER_PROVIDER: &str = "x-llmrails-provider";
const DEFAULT_PASSTHROUGH_PROVIDER_TYPE: &str = "openai";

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
}

impl IntoResponse for BatchesError {
    fn into_response(self) -> Response {
        match self {
            BatchesError::NoProvider => (
                StatusCode::NOT_IMPLEMENTED,
                Json(serde_json::json!({
                    "error": {
                        "message": "no configured provider supports the batches API; set `x-llmrails-provider` to a provider of type \"openai\"",
                        "type": "server_error",
                        "code": "no_batches_provider"
                    }
                })),
            )
                .into_response(),
            BatchesError::Gateway(err) => (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({
                    "error": {
                        "message": err.to_string(),
                        "type": "server_error",
                        "code": "provider_error"
                    }
                })),
            )
                .into_response(),
        }
    }
}

#[allow(clippy::result_large_err)]
fn pick_provider_instance(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<ProviderInstance, BatchesError> {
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
    create_provider_instance(state.gateway().as_ref(), &entry).map_err(BatchesError::Gateway)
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

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, BatchesError> {
    let instance = pick_provider_instance(&state, &headers)?;
    passthrough(&state, &instance, Method::POST, "/v1/batches", Some(&body)).await
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Result<Response, BatchesError> {
    let instance = pick_provider_instance(&state, &headers)?;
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
    passthrough(&state, &instance, Method::GET, &path, None).await
}

pub async fn get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, BatchesError> {
    let instance = pick_provider_instance(&state, &headers)?;
    let path = format!("/v1/batches/{}", urlencoded(&id));
    passthrough(&state, &instance, Method::GET, &path, None).await
}

pub async fn cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, BatchesError> {
    let instance = pick_provider_instance(&state, &headers)?;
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
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}
