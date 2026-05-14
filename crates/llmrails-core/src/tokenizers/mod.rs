//! Pluggable tokenizers for pre-flight token estimation.
//!
//! Upstream providers report `usage` on the response *after* the model
//! has produced its output. That's too late for any decision the
//! gateway needs to make before forwarding: TPM rate-limit pre-flight,
//! per-key budget pre-estimate, hard model-context-window enforcement.
//!
//! This module exposes a [`Tokenizer`] trait that returns an estimate
//! of the input-message token cost for an OpenAI-compatible request,
//! plus concrete implementations:
//!
//! * [`tiktoken::TiktokenTokenizer`] — exact for OpenAI / Azure /
//!   DeepSeek / OpenRouter / Groq / Mistral and any other model that
//!   uses the OpenAI BPE families (`cl100k_base`, `o200k_base`).
//! * [`anthropic::AnthropicHeuristicTokenizer`] — a deliberately crude
//!   character-based heuristic for Anthropic Messages requests. The
//!   real Anthropic counter requires a network round-trip to their
//!   `/v1/messages/count_tokens` endpoint; the heuristic gives a
//!   bounded over-estimate suitable for gating without that
//!   dependency. A higher-fidelity remote counter can be layered in
//!   later via [`Tokenizer`].
//!
//! Selection: callers use [`for_provider_and_model`] to get a sensible
//! default. The factory is intentionally permissive — anything it
//! doesn't recognise gets the heuristic counter, so adding a new
//! provider doesn't require touching this module.

pub mod anthropic;
pub mod tiktoken;

use crate::types::openai::{ChatMessage, MessageContent, ContentPart};

/// A simple message view that both the OpenAI and Anthropic message
/// shapes can flatten into. Tokenizers count over `&[MessageView]`
/// instead of a provider-specific type so callers don't have to
/// reshape data they already have.
#[derive(Debug, Clone)]
pub struct MessageView<'a> {
    pub role: &'a str,
    pub content: String,
    pub name: Option<&'a str>,
}

/// Pre-flight token counter for an OpenAI-compatible chat request.
///
/// Implementations may be exact (BPE replay) or approximate
/// (character heuristic). Callers that need a hard bound should
/// prefer over-estimating implementations; callers that need
/// accuracy for billing should prefer exact ones.
pub trait Tokenizer: Send + Sync {
    /// Stable identifier for this tokenizer — used in metrics and
    /// debug output. Should not include the model name.
    fn name(&self) -> &'static str;

    /// Count the tokens for an arbitrary text fragment, ignoring any
    /// chat-framing overhead.
    fn count_text(&self, text: &str) -> usize;

    /// Count tokens for a sequence of chat messages including the
    /// per-message framing overhead the upstream model will add.
    fn count_messages(&self, messages: &[MessageView<'_>]) -> usize;

    /// Convenience wrapper that flattens
    /// [`crate::types::openai::ChatMessage`]s into views and counts
    /// them. The default implementation handles `MessageContent::Text`
    /// and concatenates `MessageContent::Parts` text fragments;
    /// image_url parts are skipped (their token cost is provider-
    /// specific and reported via the response `usage` instead).
    fn count_openai_chat_messages(&self, messages: &[ChatMessage]) -> usize {
        let views: Vec<MessageView<'_>> = messages
            .iter()
            .map(|m| MessageView {
                role: m.role.as_str(),
                content: flatten_openai_message_content(m.content.as_ref()),
                name: m.name.as_deref(),
            })
            .collect();
        self.count_messages(&views)
    }
}

/// Flatten `MessageContent` to a single string for tokenizer input.
/// Multi-part messages have their text fragments concatenated with
/// spaces; non-text parts (image_url) are dropped because their
/// token cost is set by the provider's image-tokenization pricing,
/// not by the text tokenizer.
pub(crate) fn flatten_openai_message_content(content: Option<&MessageContent>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    match content {
        MessageContent::Text(text) => text.clone(),
        MessageContent::Parts(parts) => {
            let texts: Vec<&str> = parts
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    ContentPart::ImageUrl { .. } => None,
                })
                .collect();
            texts.join(" ")
        }
    }
}

/// Pick a sensible default tokenizer for a (provider_type, model)
/// pair. Falls back to the Anthropic heuristic counter when the
/// upstream isn't recognised as an OpenAI-shaped BPE family — that
/// counter is intentionally pessimistic, so an unknown provider
/// over-charges rather than under-charges.
///
/// `provider_type` is the gateway's stable provider identifier
/// (`"openai"`, `"anthropic"`, `"deepseek"`, etc — see
/// `ProviderConfig::provider_type`). `model` is the upstream model
/// string sent on the wire.
pub fn for_provider_and_model(
    provider_type: &str,
    model: &str,
) -> Box<dyn Tokenizer> {
    match provider_type {
        "openai"
        | "azure"
        | "deepseek"
        | "openrouter"
        | "groq"
        | "mistral"
        | "moonshot"
        | "modelscope"
        | "siliconflow"
        | "stepfun"
        | "fireworks"
        | "openai-compatible"
        | "xai"
        | "cohere" => Box::new(tiktoken::TiktokenTokenizer::for_model(model)),
        "anthropic" | "bedrock" => Box::new(anthropic::AnthropicHeuristicTokenizer::new()),
        _ => Box::new(anthropic::AnthropicHeuristicTokenizer::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::openai::{ContentPart, ImageUrl, MessageContent};

    #[test]
    fn factory_routes_openai_to_tiktoken() {
        let t = for_provider_and_model("openai", "gpt-4o");
        assert_eq!(t.name(), "tiktoken");
    }

    #[test]
    fn factory_routes_anthropic_to_heuristic() {
        let t = for_provider_and_model("anthropic", "claude-sonnet-4");
        assert_eq!(t.name(), "anthropic-heuristic");
    }

    #[test]
    fn factory_routes_bedrock_to_heuristic() {
        let t = for_provider_and_model("bedrock", "anthropic.claude-3-5-sonnet");
        assert_eq!(t.name(), "anthropic-heuristic");
    }

    #[test]
    fn factory_routes_unknown_provider_to_heuristic() {
        // Conservatively over-estimate rather than crash when an
        // unrecognised provider shows up.
        let t = for_provider_and_model("definitely-not-a-real-provider", "x");
        assert_eq!(t.name(), "anthropic-heuristic");
    }

    #[test]
    fn flatten_multipart_concatenates_text_drops_images() {
        let content = MessageContent::Parts(vec![
            ContentPart::Text { text: "look".into() },
            ContentPart::ImageUrl {
                image_url: ImageUrl {
                    url: "https://example.com/cat.jpg".into(),
                    detail: None,
                },
            },
            ContentPart::Text { text: "at this".into() },
        ]);
        let flat = flatten_openai_message_content(Some(&content));
        assert_eq!(flat, "look at this");
    }

    #[test]
    fn flatten_handles_missing_content() {
        let flat = flatten_openai_message_content(None);
        assert_eq!(flat, "");
    }

    #[test]
    fn flatten_handles_plain_text_content() {
        let flat = flatten_openai_message_content(Some(&MessageContent::Text("hi".into())));
        assert_eq!(flat, "hi");
    }
}
