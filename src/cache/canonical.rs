//! Canonical-text extraction helpers shared by the format adapters'
//! [`FormatHandlerAdapter::canonical_text`] overrides.
//!
//! Goals:
//! * One natural-language string per request that the embedding
//!   provider can map to a semantically-meaningful vector. Field
//!   ordering matters less than content equivalence; we concatenate
//!   user + system text in encounter order.
//! * Skip orthogonal noise: tool calls, image blocks, function
//!   metadata. A paraphrase-near-but-tool-differs request should not
//!   semantic-hit because its tool args happened to embed similarly.
//! * Truncate at a generous ceiling so a multi-MB context window
//!   doesn't blow embed cost.

/// Maximum chars of canonical text we'll embed. 8192 corresponds to
/// roughly 2000 tokens at the typical 1-token-per-4-chars ratio —
/// big enough to capture the request shape, small enough that embed
/// cost + latency stay bounded.
pub const TRUNCATE_CHARS: usize = 8192;

/// Truncate `s` to at most `TRUNCATE_CHARS` chars, aligned to a
/// UTF-8 char boundary so the result remains valid UTF-8 even when
/// the truncation point falls mid-codepoint. Cheaper than the
/// `floor_char_boundary` approach: char-counts iterate, so we just
/// take the first N chars.
pub fn truncate(s: &str) -> String {
    if s.chars().count() <= TRUNCATE_CHARS {
        return s.to_string();
    }
    s.chars().take(TRUNCATE_CHARS).collect()
}

/// Skip-semantic predicate the adapters share. Today only one rule:
/// when the request carries any `tools` field (function-calling or
/// MCP), bypass the semantic step. Tool-call requests have args
/// that are orthogonal to natural-language paraphrase — embedding
/// over the prose part would silently miss factual divergence in
/// the args.
pub fn skip_for_tools(has_tools: bool) -> bool {
    has_tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_passes_short_strings_unchanged() {
        assert_eq!(truncate("hello"), "hello");
    }

    #[test]
    fn truncate_clips_overlong_strings_to_cap() {
        let s = "a".repeat(TRUNCATE_CHARS + 100);
        let out = truncate(&s);
        assert_eq!(out.chars().count(), TRUNCATE_CHARS);
    }

    #[test]
    fn truncate_keeps_utf8_char_boundary() {
        // Emoji ≥ 4 bytes — verify chars().take() doesn't split mid-codepoint.
        let prefix = "x".repeat(TRUNCATE_CHARS - 1);
        let s = format!("{prefix}😀ignored");
        let out = truncate(&s);
        // Last char must be the emoji, not a fragment.
        assert!(out.ends_with('😀'));
        assert_eq!(out.chars().count(), TRUNCATE_CHARS);
        // No invalid utf-8.
        assert!(std::str::from_utf8(out.as_bytes()).is_ok());
    }

    #[test]
    fn skip_for_tools_returns_input() {
        assert!(skip_for_tools(true));
        assert!(!skip_for_tools(false));
    }
}
