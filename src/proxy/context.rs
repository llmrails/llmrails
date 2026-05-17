//! Per-request mutable context shared across the plugin pipeline.
//!
//! Built once per request from the auth middleware, threaded through
//! every [`Plugin`] lifecycle method, and used by handlers when they
//! need to read state populated by an earlier plugin (e.g. the resolved
//! [`Model`]).
//!
//! The context wraps an `http::Extensions` map behind an `RwLock` so
//! plugins can both read and mutate without taking ownership; reads
//! greatly outnumber writes in the hot path.
//!
//! [`Plugin`]: crate::proxy::plugin::Plugin
//! [`Model`]: crate::config::entities::Model

use std::sync::Arc;

use axum::extract::FromRequestParts;
use http::request::Parts;
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::{
    config::entities::{ApiKey, ResourceEntry},
    proxy::AppState,
};

struct RequestContextInner {
    app_state: AppState,
    extensions: RwLock<http::Extensions>,
}

/// Cheaply cloneable handle to the per-request context. Clones share
/// the same underlying extension map.
#[derive(Clone)]
pub struct RequestContext {
    inner: Arc<RequestContextInner>,
}

impl FromRequestParts<AppState> for RequestContext {
    type Rejection = ();

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let mut ctx = http::Extensions::new();
        ctx.insert(parts.extensions.remove::<ResourceEntry<ApiKey>>().expect(
            "Authentication middleware should have inserted ApiKey into request extensions",
        ));
        // Lightweight HTTP method + path snapshot. Always present so
        // every plugin in the chain (most notably the RBAC plugin) can
        // map the request to a governance `(Resource, Action)` without
        // re-plumbing the extractor signature.
        ctx.insert(crate::proxy::plugin::ProxyRequestRoute {
            method: parts.method.clone(),
            path: parts.uri.path().to_string(),
        });
        // Capture request meta for user-authored WASM plugins. Only
        // happens when the gateway is built with `wasm-plugins`; an
        // operator who runs without the feature pays nothing for the
        // headers clone.
        #[cfg(feature = "wasm-plugins")]
        ctx.insert(crate::proxy::plugin::ProxyRequestMeta {
            method: parts.method.clone(),
            path: parts.uri.path().to_string(),
            headers: parts.headers.clone(),
        });
        Ok(Self {
            inner: Arc::new(RequestContextInner {
                app_state: state.clone(),
                extensions: RwLock::new(ctx),
            }),
        })
    }
}

impl RequestContext {
    pub fn app_state(&self) -> &AppState {
        &self.inner.app_state
    }

    pub async fn extensions(&self) -> RwLockReadGuard<'_, http::Extensions> {
        self.inner.extensions.read().await
    }

    pub async fn extensions_mut(&self) -> RwLockWriteGuard<'_, http::Extensions> {
        self.inner.extensions.write().await
    }
}

/// Pre-flight token count for the current attempt's upstream call,
/// computed once in `format_handler` and shared across plugins. Read
/// by the rate-limit TPM pre-check (cost = prompt + max_completion),
/// the budget plugin's pre-estimate, and the context-window guard.
///
/// Wall-clock duration of the upstream `gateway.chat()` call for the
/// *winning* attempt. Set by the format handler around the upstream
/// invocation; read by the observability plugin's `post_upstream`
/// hook to derive `proxy_overhead = request_total - upstream_elapsed`.
///
/// Streaming caveat: for streaming responses, `gateway.chat()` returns
/// once the upstream replies with stream headers; the actual byte
/// drain happens after this duration is captured. As a result, in the
/// streaming case `upstream_elapsed` is "time-to-first-byte" and the
/// drain time accumulates into `proxy_overhead` rather than
/// `upstream`. Acceptable approximation — most operator alerts care
/// about the *non-streaming* p99 anyway.
#[derive(Debug, Clone, Copy)]
pub struct UpstreamCallElapsed(pub std::time::Duration);

/// Stamp left in `request_ctx.extensions` when an input-side PII
/// redactor rewrote one or more strings in the request body.
/// Read on the way out by each handler's response builder so
/// callers see a single `x-llmrails-guardrail-redactions: N`
/// header without having to inspect the (now-masked) prompt.
#[derive(Debug, Clone, Copy)]
pub struct GuardrailRedactionCount(pub u32);

/// Stamp `x-llmrails-guardrail-redactions: N` when the input-side
/// PII redactor rewrote one or more strings in this request body.
/// Absent when no redaction fired — the bare-zero case isn't worth
/// the header noise. Shared across handlers so the header shape
/// stays uniform regardless of endpoint.
pub async fn inject_redaction_header(
    request_ctx: &mut RequestContext,
    headers: &mut http::HeaderMap,
) {
    let count = request_ctx
        .extensions()
        .await
        .get::<GuardrailRedactionCount>()
        .copied()
        .map(|c| c.0)
        .unwrap_or(0);
    if count == 0 {
        return;
    }
    if let Ok(value) = http::HeaderValue::from_str(&count.to_string()) {
        headers.insert("x-llmrails-guardrail-redactions", value);
    }
}

/// Absent when the request format can't be flattened to OpenAI-shaped
/// messages, when no provider is resolvable, or when tokenization
/// itself returns 0 — every consumer must treat `None` as "skip this
/// check" so a missing estimate is never a hard error.
#[derive(Debug, Clone)]
pub struct PromptTokenEstimate {
    pub prompt_tokens: u32,
    pub max_completion_tokens: Option<u32>,
    /// llmrails provider identifier (e.g. `openai`, `anthropic`),
    /// suitable for `Pricing::lookup` and the tokenizer factory.
    pub provider_type: String,
    /// Upstream model identifier (`Model.model`, not the route alias).
    pub model_id: String,
}
