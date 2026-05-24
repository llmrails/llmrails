//! Gemini native provider — talks
//! `POST /v1beta/models/{model}:generateContent` instead of the
//! OpenAI-compat shim at `/v1beta/openai/chat/completions` that
//! [`crate::providers::gemini`] (the existing `GoogleDef`) uses.
//!
//! Phase 3a (Tier 4 Item 3) wires the chat + inline-image multimodal
//! happy path; streaming and tool calling return a clear "fall back
//! to the `gemini` compat provider" error from the translator until
//! a follow-up phase lands them.
//!
//! Operators register both providers side-by-side during migration —
//! the existing `"gemini"` identifier stays unchanged and routes
//! continue to use it; the new `"gemini-native"` identifier opts
//! into the native API surface per-route.

use std::borrow::Cow;

use http::{HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    error::{GatewayError, Result},
    provider_instance::ProviderAuth,
    traits::{
        ChatStreamState, ChatTransform, ProviderCapabilities, ProviderMeta,
        ProviderSemanticConventions, provider::encode_path_segment,
    },
    types::openai::{ChatCompletionChunk, ChatCompletionRequest, ChatCompletionResponse},
};

mod transform;

pub const IDENTIFIER: &str = "gemini-native";

const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com";

/// Operator-supplied config for a `gemini-native` provider entry.
/// Shape matches the existing [`crate::providers::gemini::GeminiProviderConfig`]
/// on purpose — the user-facing surface is identical; only the
/// upstream wire shape differs.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct GeminiNativeProviderConfig {
    pub api_key: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_base: Option<String>,
}

pub struct GeminiNativeDef;

impl ProviderMeta for GeminiNativeDef {
    fn name(&self) -> &'static str {
        IDENTIFIER
    }

    fn default_base_url(&self) -> &'static str {
        DEFAULT_BASE_URL
    }

    fn semantic_conventions(&self) -> ProviderSemanticConventions {
        ProviderSemanticConventions {
            gen_ai_provider_name: "gcp.gemini",
            llm_system: "gemini",
            llm_provider: Some("google"),
        }
    }

    fn chat_endpoint_path(&self, model: &str) -> Cow<'static, str> {
        Cow::Owned(format!(
            "/v1beta/models/{}:generateContent",
            encode_path_segment(model)
        ))
    }

    fn build_auth_headers(&self, auth: &ProviderAuth) -> Result<HeaderMap> {
        const HEADER_NAME: http::header::HeaderName =
            http::header::HeaderName::from_static("x-goog-api-key");
        let mut headers = HeaderMap::new();
        let value = HeaderValue::from_str(auth.api_key_for(self.name())?)
            .map_err(|error| GatewayError::Validation(error.to_string()))?;
        headers.insert(HEADER_NAME, value);
        Ok(headers)
    }
}

impl ChatTransform for GeminiNativeDef {
    fn transform_request(&self, request: &ChatCompletionRequest) -> Result<Value> {
        serde_json::to_value(transform::openai_to_gemini_request(request)?)
            .map_err(|error| GatewayError::Transform(error.to_string()))
    }

    fn transform_response(&self, _body: Value) -> Result<ChatCompletionResponse> {
        Err(GatewayError::Transform(
            "gemini-native transform_response requires request context".into(),
        ))
    }

    fn transform_response_with_request(
        &self,
        request: &ChatCompletionRequest,
        body: Value,
    ) -> Result<ChatCompletionResponse> {
        let response = serde_json::from_value(body)
            .map_err(|error| GatewayError::Transform(error.to_string()))?;
        transform::gemini_to_openai_response(request, response)
    }

    fn transform_stream_chunk(
        &self,
        _raw: &str,
        _state: &mut ChatStreamState,
    ) -> Result<Vec<ChatCompletionChunk>> {
        Err(GatewayError::Bridge(
            "gemini-native: streaming not yet supported — fall back to the `gemini` \
             OpenAI-compat provider until Phase 3a follow-up lands"
                .into(),
        ))
    }
}

impl ProviderCapabilities for GeminiNativeDef {}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn chat_endpoint_path_encodes_model_segment() {
        let def = GeminiNativeDef;
        assert_eq!(
            def.chat_endpoint_path("gemini-2.5-flash"),
            "/v1beta/models/gemini-2.5-flash:generateContent"
        );
        // The Bedrock-style encode_path_segment helper preserves
        // alphanumerics + dashes + dots + underscores; ":" is not
        // path-safe in our model identifiers today and shouldn't
        // appear, but if it did we'd want it percent-encoded so a
        // model name can't escape the segment boundary.
        let path = def.chat_endpoint_path("gemini-2.5-flash-001");
        assert!(path.ends_with(":generateContent"));
        assert!(path.contains("gemini-2.5-flash-001"));
    }

    #[test]
    fn build_auth_headers_sets_x_goog_api_key() {
        let def = GeminiNativeDef;
        let headers = def
            .build_auth_headers(&ProviderAuth::ApiKey("gemini-key-123".into()))
            .unwrap();
        assert_eq!(headers["x-goog-api-key"], "gemini-key-123");
        // Distinct from the OpenAI-compat shim's Bearer Authorization
        // header pattern — Gemini native demands x-goog-api-key.
        assert!(!headers.contains_key("authorization"));
    }

    #[test]
    fn default_base_url_and_semantic_conventions() {
        let def = GeminiNativeDef;
        assert_eq!(
            def.default_base_url(),
            "https://generativelanguage.googleapis.com"
        );
        let conv = def.semantic_conventions();
        assert_eq!(conv.gen_ai_provider_name, "gcp.gemini");
        assert_eq!(conv.llm_system, "gemini");
        assert_eq!(conv.llm_provider, Some("google"));
    }
}
