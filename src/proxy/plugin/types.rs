//! Core types for the plugin framework: the [`Plugin`] trait and the
//! [`PluginRejection`] short-circuit error.

use async_trait::async_trait;
use axum::response::{IntoResponse, Response};
use http::HeaderMap;
use llmrails_core::error::ProviderErrorClass;
use thiserror::Error;

use crate::{
    gateway::types::common::Usage,
    proxy::{
        context::RequestContext,
        plugin::{
            auth::AuthorizationError, circuit_breaker::CircuitOpenError, rate_limit::RateLimitError,
        },
    },
};

/// Reasons a plugin can reject a request. Each variant maps to a
/// specific upstream-friendly HTTP response, but handlers may still
/// re-shape it (the Anthropic Messages endpoint reformats authorization
/// failures to match Anthropic's error envelope, for instance).
#[derive(Debug, Error)]
pub enum PluginRejection {
    #[error(transparent)]
    Authorization(#[from] AuthorizationError),
    #[error(transparent)]
    RateLimit(#[from] RateLimitError),
    /// Circuit breaker is open for this attempt's (provider, model)
    /// pair. The handler treats this as "skip this attempt" and falls
    /// through to the next attempt in the route, rather than aborting
    /// the whole request.
    #[error(transparent)]
    CircuitOpen(#[from] CircuitOpenError),
    /// Configured guardrail rule rejected the prompt or completion.
    /// Carries the human-readable reason for the rejection.
    #[error("guardrail blocked request: {}", .0.reason)]
    Guardrail(crate::guardrails::BlockOutcome),
    /// Generic request-payload validation failure surfaced from a
    /// pre-dispatch step (today: prompt-ref resolution). Maps to 400
    /// with `type: invalid_request_error` so callers can distinguish
    /// it from auth / rate-limit / circuit-open failures.
    #[error("invalid request: {0}")]
    BadRequest(String),
    /// Multimodal pre-dispatch step (file:<id> resolution + external-
    /// URL inlining) refused the request. Maps to the per-variant HTTP
    /// status defined in [`crate::multimodal::MultimodalError`]
    /// (404 / 403 / 413 / 400 / 502 / 500) so callers see status code
    /// precision instead of every failure collapsing into a 400.
    #[error(transparent)]
    Multimodal(#[from] crate::multimodal::MultimodalError),
}

impl PluginRejection {
    /// `true` when the rejection means "this specific attempt is not
    /// viable" rather than "abort this request". The handler uses
    /// this to decide whether to fall through to the next route
    /// attempt.
    pub fn is_attempt_local(&self) -> bool {
        matches!(self, Self::CircuitOpen(_))
    }
}

impl IntoResponse for PluginRejection {
    fn into_response(self) -> Response {
        use axum::Json;
        use http::StatusCode;
        match self {
            Self::Authorization(e) => e.into_response(),
            Self::RateLimit(e) => e.into_response(),
            Self::CircuitOpen(e) => e.into_response(),
            Self::Guardrail(outcome) => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": {
                        "message": format!("Guardrail blocked: {}", outcome.reason),
                        "type": "invalid_request_error",
                        // Upstream-supplied policy code when present
                        // (Bedrock surfaces this from the triggered
                        // assessment); generic fallback otherwise.
                        "code": outcome.code.as_deref().unwrap_or("guardrail_violation"),
                    }
                })),
            )
                .into_response(),
            Self::BadRequest(reason) => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": {
                        "message": reason,
                        "type": "invalid_request_error",
                        "code": "invalid_request"
                    }
                })),
            )
                .into_response(),
            Self::Multimodal(err) => multimodal_into_response(err),
        }
    }
}

/// Map a [`crate::multimodal::MultimodalError`] to its intended HTTP
/// response. Keeps the per-variant status / code table in a single
/// place so a future variant can extend both error and response sides
/// in one edit.
fn multimodal_into_response(err: crate::multimodal::MultimodalError) -> Response {
    use crate::multimodal::MultimodalError as M;
    use axum::Json;
    use http::StatusCode;
    let (status, code, message, extra): (StatusCode, &'static str, String, serde_json::Value) =
        match err {
            M::NotFound(id) => (
                StatusCode::NOT_FOUND,
                "file_not_found",
                format!("multimodal file {id:?} not found"),
                serde_json::Value::Null,
            ),
            M::Forbidden(id) => (
                StatusCode::FORBIDDEN,
                "forbidden_file_access",
                format!("multimodal file {id:?} is not accessible to this api key"),
                serde_json::Value::Null,
            ),
            M::TooLarge {
                actual,
                next,
                ceiling,
            } => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "multimodal_payload_too_large",
                format!("multimodal payload too large: {actual} + {next} > {ceiling} bytes"),
                serde_json::json!({
                    "actual": actual,
                    "next": next,
                    "ceiling": ceiling,
                }),
            ),
            M::ExternalUrlBlocked(reason) => (
                StatusCode::BAD_REQUEST,
                "external_url_blocked",
                format!("external url blocked: {reason}"),
                serde_json::Value::Null,
            ),
            M::ExternalFetchFailed(reason) => (
                StatusCode::BAD_GATEWAY,
                "external_url_fetch_failed",
                format!("external url fetch failed: {reason}"),
                serde_json::Value::Null,
            ),
            M::Storage(reason) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage_error",
                format!("multimodal storage error: {reason}"),
                serde_json::Value::Null,
            ),
            M::UnsupportedScheme(reason) => (
                StatusCode::BAD_REQUEST,
                "invalid_url_scheme",
                format!("unsupported multimodal url scheme: {reason}"),
                serde_json::Value::Null,
            ),
            M::FileRefsDisabled => (
                StatusCode::BAD_REQUEST,
                "file_refs_disabled",
                "file references disabled on this route".to_string(),
                serde_json::Value::Null,
            ),
            M::FilesApiUploadFailed(reason) => (
                StatusCode::BAD_GATEWAY,
                "files_api_upload_failed",
                format!("files api upload failed: {reason}"),
                serde_json::Value::Null,
            ),
        };
    let mut error_body = serde_json::json!({
        "message": message,
        "type": "invalid_request_error",
        "code": code,
    });
    if let serde_json::Value::Object(extra) = extra
        && let Some(obj) = error_body.as_object_mut()
    {
        for (k, v) in extra {
            obj.insert(k, v);
        }
    }
    (status, Json(serde_json::json!({ "error": error_body }))).into_response()
}

/// One stage of the request pipeline. All methods are optional —
/// implementers override only the lifecycle points they care about.
///
/// Methods that return [`Result`] short-circuit the registry on error;
/// infallible methods (`on_first_token`, `post_upstream`,
/// `inject_response_headers`, `on_error`) always run for every plugin
/// in order.
#[async_trait]
pub trait Plugin: Send + Sync + std::fmt::Debug {
    /// Stable identifier for diagnostics / metric labels.
    fn name(&self) -> &'static str;

    /// Called as soon as the request reaches the proxy, before any
    /// authorization or rate-limit work.
    async fn on_request_received(&self, _ctx: &mut RequestContext) -> Result<(), PluginRejection> {
        Ok(())
    }

    /// Called once the model name has been extracted from the request
    /// body. Authorization plugins resolve the configured model and
    /// api-key here and stash them in the context.
    async fn on_authorize(
        &self,
        _ctx: &mut RequestContext,
        _model_name: &str,
    ) -> Result<(), PluginRejection> {
        Ok(())
    }

    /// Called immediately before the upstream provider call. Plugins
    /// that enforce quotas or budgets run here.
    async fn pre_upstream(&self, _ctx: &mut RequestContext) -> Result<(), PluginRejection> {
        Ok(())
    }

    /// Called the first time content is observed on a streaming
    /// response. Used to record first-token latency.
    async fn on_first_token(&self, _ctx: &mut RequestContext) {}

    /// Called after the upstream call has produced a final
    /// [`Usage`]. `streamed` distinguishes the streaming completion
    /// path from the non-streaming one — semantics are otherwise
    /// identical.
    async fn post_upstream(&self, _ctx: &mut RequestContext, _usage: &Usage, _streamed: bool) {}

    /// Called when the upstream call (or the pipeline before it)
    /// failed. Plugins that record telemetry use this to emit an error
    /// event.
    async fn on_error(
        &self,
        _ctx: &mut RequestContext,
        _class: ProviderErrorClass,
        _http_status: Option<u16>,
    ) {
    }

    /// Called while assembling the response headers. Plugins use this
    /// to advertise their state (rate-limit remaining, etc.).
    async fn inject_response_headers(&self, _ctx: &mut RequestContext, _headers: &mut HeaderMap) {}
}
