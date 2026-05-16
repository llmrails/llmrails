//! Context-window guard plugin.
//!
//! Runs after the budget plugin and before the rate-limit plugin in
//! the request pipeline (see [`build_default`]). Reads the
//! [`PromptTokenEstimate`] stamped by `format_handler` and rejects
//! with **413 Payload Too Large** when the prompt would exceed the
//! upstream model's `max_input_tokens` (from the embedded LiteLLM
//! pricing table).
//!
//! Fail-mode is **permissive**: when there is no estimate (e.g. the
//! request format can't be flattened to OpenAI-shape messages) or
//! the model has no `max_input_tokens` entry (unvendored / custom
//! upstream), the request passes through unchecked. That matches the
//! proxy's job of routing whatever the operator configures; rejecting
//! a brand-new model just because its pricing row hasn't been
//! vendored yet is worse than letting the provider's own error
//! surface.
//!
//! [`build_default`]: crate::proxy::plugin::build_default
//! [`PromptTokenEstimate`]: crate::proxy::PromptTokenEstimate

use async_trait::async_trait;
use axum::{
    Json,
    body::Body,
    response::{IntoResponse, Response},
};
use http::StatusCode;
use llmrails_core::pricing::Pricing;
use log::debug;
use serde_json::json;

use crate::proxy::{
    PromptTokenEstimate,
    context::RequestContext,
    plugin::{
        rate_limit::RateLimitError,
        types::{Plugin, PluginRejection},
    },
};

#[derive(Debug, Default)]
pub struct ContextWindowPlugin;

#[async_trait]
impl Plugin for ContextWindowPlugin {
    fn name(&self) -> &'static str {
        "context_window"
    }

    async fn pre_upstream(&self, ctx: &mut RequestContext) -> Result<(), PluginRejection> {
        let estimate = match ctx.extensions().await.get::<PromptTokenEstimate>().cloned() {
            Some(e) => e,
            None => return Ok(()),
        };

        let max_input = match Pricing::embedded()
            .lookup(&estimate.provider_type, &estimate.model_id)
            .and_then(|row| row.max_input_tokens)
        {
            Some(n) => n,
            None => {
                debug!(
                    "context_window guard skipped: no max_input_tokens in pricing.json for \
                     provider={} model={}",
                    estimate.provider_type, estimate.model_id,
                );
                return Ok(());
            }
        };

        if estimate.prompt_tokens > max_input {
            return Err(reject_oversized(&estimate, max_input).into());
        }
        Ok(())
    }
}

fn reject_oversized(estimate: &PromptTokenEstimate, max_input: u32) -> RateLimitError {
    let body = json!({
        "error": {
            "message": format!(
                "prompt has {} tokens; model '{}' accepts at most {}",
                estimate.prompt_tokens, estimate.model_id, max_input,
            ),
            "type": "payload_too_large",
            "code": "context_length_exceeded",
        }
    });
    let resp = (StatusCode::PAYLOAD_TOO_LARGE, Json(body)).into_response();
    let (parts, body) = resp.into_parts();
    RateLimitError::Raw(Response::<Body>::from_parts(parts, body))
}

#[cfg(test)]
mod tests {
    use http::StatusCode;

    use super::*;

    fn estimate(prompt_tokens: u32) -> PromptTokenEstimate {
        PromptTokenEstimate {
            prompt_tokens,
            max_completion_tokens: Some(256),
            provider_type: "openai".into(),
            model_id: "gpt-4o-mini".into(),
        }
    }

    /// `gpt-4o-mini` in the embedded pricing table has a known
    /// `max_input_tokens` value (currently 128k). Pinning to a number
    /// would break when LiteLLM updates the row, so the tests pick
    /// "comfortably under" and "comfortably over" relative to the row
    /// looked up at runtime.
    fn known_max_input() -> u32 {
        Pricing::embedded()
            .lookup("openai", "gpt-4o-mini")
            .and_then(|row| row.max_input_tokens)
            .expect("gpt-4o-mini should have max_input_tokens in the embedded pricing table")
    }

    #[test]
    fn reject_oversized_builds_413_payload() {
        let err = reject_oversized(&estimate(5_000), 1_000);
        let RateLimitError::Raw(resp) = err;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn known_max_input_present_in_embedded_pricing() {
        // Regression: the integration depends on the embedded pricing
        // row having `max_input_tokens` set for at least one popular
        // model. If LiteLLM ever drops the field we'd silently fall
        // back to permissive everywhere — fail loudly in tests instead.
        let max = known_max_input();
        assert!(
            max >= 8_000,
            "expected a non-trivial context window, got {max}"
        );
    }
}
