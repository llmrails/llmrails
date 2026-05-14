//! Exact BPE-based token counting via `tiktoken-rs`.

use tiktoken_rs::{
    ChatCompletionRequestMessage as TiktokenMessage, cl100k_base, num_tokens_from_messages,
    o200k_base,
};

use super::{MessageView, Tokenizer};

/// Exact tokenizer for OpenAI-shaped models. Maps the gateway's
/// model string to a tiktoken BPE family, falling back to
/// `o200k_base` (the encoding used by gpt-4o, gpt-4.1, and the
/// o-series) when the model is unknown — that family is the most
/// recent and tracks current usage closer than `cl100k_base`.
///
/// Some "OpenAI-compatible" upstreams (DeepSeek, Groq, xAI, etc.)
/// don't actually use OpenAI's BPE under the hood. The output here
/// is then an *estimate*, but a reasonable one for pre-flight
/// gating where the goal is order-of-magnitude correctness rather
/// than billing-exact accounting.
pub struct TiktokenTokenizer {
    /// The model name we'll hand to `num_tokens_from_messages` for
    /// per-message framing overhead. We normalise unknown models to
    /// "gpt-4o" so the call always succeeds.
    model_for_framing: String,
    /// The encoding name — used for plain-text counts where we don't
    /// have message framing.
    encoding: Encoding,
}

#[derive(Debug, Clone, Copy)]
enum Encoding {
    O200kBase,
    Cl100kBase,
}

impl TiktokenTokenizer {
    pub fn for_model(model: &str) -> Self {
        let (model_for_framing, encoding) = pick_encoding(model);
        Self {
            model_for_framing,
            encoding,
        }
    }
}

/// Map an upstream model name to (model-for-framing, encoding).
///
/// "Framing model" is the string `num_tokens_from_messages` uses to
/// pick per-message overhead constants — it doesn't have to be the
/// real model, just one that shares the same overhead. The encoding
/// is the actual BPE family.
fn pick_encoding(model: &str) -> (String, Encoding) {
    let lower = model.to_ascii_lowercase();

    // o200k_base: gpt-4o, gpt-4.1, o-series, the gpt-5 family.
    if lower.contains("gpt-4o")
        || lower.contains("gpt-4.1")
        || lower.contains("gpt-5")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("chatgpt-4o")
    {
        return (canonical_o200k_model(&lower), Encoding::O200kBase);
    }

    // cl100k_base: gpt-3.5, gpt-4, gpt-4-turbo, ada-002 embeddings.
    if lower.starts_with("gpt-4") || lower.starts_with("gpt-3.5") || lower.contains("turbo") {
        return (canonical_cl100k_model(&lower), Encoding::Cl100kBase);
    }

    // Default: o200k_base under gpt-4o framing. This is the rolling
    // forward-compatible bet — newer OpenAI families have been
    // o200k-based and the framing overhead is a near match.
    ("gpt-4o".to_string(), Encoding::O200kBase)
}

fn canonical_o200k_model(lower: &str) -> String {
    if lower.contains("gpt-4.1") {
        // gpt-4.1 family uses cl100k_base framing overhead (3,1).
        "gpt-4-0613".to_string()
    } else {
        // gpt-4o, o1/o3/o4, gpt-5, and the fallback all share the
        // gpt-4o framing.
        "gpt-4o".to_string()
    }
}

fn canonical_cl100k_model(lower: &str) -> String {
    if lower.starts_with("gpt-3.5") {
        "gpt-3.5-turbo".to_string()
    } else {
        "gpt-4-0613".to_string()
    }
}

impl Tokenizer for TiktokenTokenizer {
    fn name(&self) -> &'static str {
        "tiktoken"
    }

    fn count_text(&self, text: &str) -> usize {
        let bpe = match self.encoding {
            Encoding::O200kBase => o200k_base(),
            Encoding::Cl100kBase => cl100k_base(),
        };
        match bpe {
            Ok(b) => b.encode_with_special_tokens(text).len(),
            Err(_) => fallback_char_estimate(text),
        }
    }

    fn count_messages(&self, messages: &[MessageView<'_>]) -> usize {
        let tiktoken_messages: Vec<TiktokenMessage> = messages
            .iter()
            .map(|view| TiktokenMessage {
                role: view.role.to_string(),
                content: Some(view.content.clone()),
                name: view.name.map(|n| n.to_string()),
                function_call: None,
                tool_calls: vec![],
                refusal: None,
            })
            .collect();
        match num_tokens_from_messages(&self.model_for_framing, &tiktoken_messages) {
            Ok(n) => n,
            // Conservative fallback — sum per-message char heuristic
            // + 3 framing tokens per message (matches OpenAI's
            // o200k_base overhead).
            Err(_) => messages
                .iter()
                .map(|m| fallback_char_estimate(&m.content) + 3)
                .sum::<usize>()
                .saturating_add(3),
        }
    }
}

/// Coarse fall-back: roughly 4 ASCII characters per token.
fn fallback_char_estimate(s: &str) -> usize {
    s.len().div_ceil(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn views(pairs: &[(&str, &str)]) -> Vec<MessageView<'static>> {
        pairs
            .iter()
            .map(|(role, content)| MessageView {
                role: Box::leak(role.to_string().into_boxed_str()),
                content: content.to_string(),
                name: None,
            })
            .collect()
    }

    #[test]
    fn count_text_is_positive_for_nonempty_input() {
        let t = TiktokenTokenizer::for_model("gpt-4o");
        assert!(t.count_text("hello world") > 0);
    }

    #[test]
    fn count_text_empty_is_zero() {
        let t = TiktokenTokenizer::for_model("gpt-4o");
        assert_eq!(t.count_text(""), 0);
    }

    #[test]
    fn count_messages_includes_framing_overhead() {
        let t = TiktokenTokenizer::for_model("gpt-4o");
        let m = views(&[("user", "hi")]);
        let with_framing = t.count_messages(&m);
        let raw = t.count_text("hi");
        // OpenAI cookbook says >= 3 tokens of framing per message
        // plus 3 for the assistant priming. Compute a lower bound
        // rather than pinning the exact value so a future tiktoken
        // bump doesn't break the test.
        assert!(with_framing > raw, "framing={with_framing} raw={raw}");
        assert!(with_framing >= raw + 3);
    }

    #[test]
    fn count_messages_scales_with_message_count() {
        let t = TiktokenTokenizer::for_model("gpt-4o");
        let single = t.count_messages(&views(&[("user", "hello")]));
        let triple = t.count_messages(&views(&[
            ("user", "hello"),
            ("assistant", "world"),
            ("user", "again"),
        ]));
        assert!(triple > single);
    }

    #[test]
    fn pick_encoding_routes_gpt4o_to_o200k() {
        let (model, enc) = pick_encoding("gpt-4o-2024-08-06");
        assert_eq!(model, "gpt-4o");
        assert!(matches!(enc, Encoding::O200kBase));
    }

    #[test]
    fn pick_encoding_routes_gpt35_to_cl100k() {
        let (model, enc) = pick_encoding("gpt-3.5-turbo");
        assert!(model.starts_with("gpt-3.5"));
        assert!(matches!(enc, Encoding::Cl100kBase));
    }

    #[test]
    fn pick_encoding_routes_o3_to_o200k() {
        let (_, enc) = pick_encoding("o3-mini");
        assert!(matches!(enc, Encoding::O200kBase));
    }

    #[test]
    fn pick_encoding_unknown_defaults_to_o200k_via_gpt4o() {
        let (model, enc) = pick_encoding("never-heard-of-this");
        assert_eq!(model, "gpt-4o");
        assert!(matches!(enc, Encoding::O200kBase));
    }
}
