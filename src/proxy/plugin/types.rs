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
        }
    }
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
