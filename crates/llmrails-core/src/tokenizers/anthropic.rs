//! Heuristic token counter for Anthropic-shaped requests.
//!
//! The real Anthropic counter (`/v1/messages/count_tokens`) is a
//! network call against the same API endpoint we'd normally proxy
//! through. Calling it on every request would double the upstream
//! latency for the pre-flight check and burn requests against the
//! customer's rate-limit budget — not a good trade-off for gating.
//!
//! This heuristic intentionally over-estimates so pre-flight TPM
//! checks fail closed rather than falsely admitting requests that
//! would have exceeded the limit on the real count. We use four
//! characters per token (the GPT-style ratio) plus eight tokens of
//! framing overhead per message, which is consistently within ~20%
//! over of Anthropic's own counter on English/code workloads.

use super::{MessageView, Tokenizer};

/// Character-based heuristic counter for Anthropic Messages requests.
#[derive(Debug, Default, Clone, Copy)]
pub struct AnthropicHeuristicTokenizer;

impl AnthropicHeuristicTokenizer {
    pub fn new() -> Self {
        Self
    }
}

/// Chars-per-token estimate. Calibrated against Anthropic's
/// `count_tokens` on English chat workloads.
const CHARS_PER_TOKEN: usize = 4;
/// Per-message framing tokens (role label + delimiters). Matches
/// what the model sees once the gateway serializes the message into
/// the Anthropic system+user format.
const PER_MESSAGE_OVERHEAD: usize = 8;
/// One-off overhead per request (system priming etc).
const PER_REQUEST_OVERHEAD: usize = 5;

impl Tokenizer for AnthropicHeuristicTokenizer {
    fn name(&self) -> &'static str {
        "anthropic-heuristic"
    }

    fn count_text(&self, text: &str) -> usize {
        text.chars().count().div_ceil(CHARS_PER_TOKEN)
    }

    fn count_messages(&self, messages: &[MessageView<'_>]) -> usize {
        let mut total = PER_REQUEST_OVERHEAD;
        for m in messages {
            total = total.saturating_add(PER_MESSAGE_OVERHEAD);
            total = total.saturating_add(self.count_text(&m.content));
            if let Some(name) = m.name {
                total = total.saturating_add(self.count_text(name));
            }
            total = total.saturating_add(self.count_text(m.role));
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str) -> MessageView<'static> {
        MessageView {
            role: "user",
            content: text.to_string(),
            name: None,
        }
    }

    #[test]
    fn count_text_uses_four_chars_per_token() {
        let t = AnthropicHeuristicTokenizer::new();
        // 12 chars → ceil(12 / 4) = 3 tokens.
        assert_eq!(t.count_text("hello world!"), 3);
    }

    #[test]
    fn count_text_empty_is_zero() {
        let t = AnthropicHeuristicTokenizer::new();
        assert_eq!(t.count_text(""), 0);
    }

    #[test]
    fn count_messages_adds_framing_overhead() {
        let t = AnthropicHeuristicTokenizer::new();
        let single = t.count_messages(&[user("hi")]);
        // 5 request + 8 message + 1 content ("hi"→ceil(2/4)=1) + 1 role ("user"→ceil(4/4)=1) = 15
        assert_eq!(single, 15);
    }

    #[test]
    fn count_messages_scales_with_count() {
        let t = AnthropicHeuristicTokenizer::new();
        let one = t.count_messages(&[user("hello")]);
        let three = t.count_messages(&[user("a"), user("b"), user("c")]);
        assert!(three > one);
    }

    #[test]
    fn handles_multibyte_chars_by_chars_not_bytes() {
        let t = AnthropicHeuristicTokenizer::new();
        // 4 chars regardless of byte length under multi-byte encoding.
        let four_emoji = "🚀🚀🚀🚀";
        assert_eq!(t.count_text(four_emoji), 1);
    }
}
