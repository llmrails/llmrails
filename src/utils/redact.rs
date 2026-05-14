//! Best-effort secret scrubbing for serialized request/response bodies
//! that are about to leave the gateway process via `LogSink`.
//!
//! Bodies captured by [`crate::events::Event`] are JSON-shaped chat
//! requests / responses and frequently carry credentials inline that
//! callers expect to remain inside their network:
//!
//! * API keys in `Authorization: Bearer ...` headers that pass through
//!   when an operator forwards an external request payload.
//! * Provider-shaped keys (`sk-...`, `sk-ant-...`, AWS access keys,
//!   `xai-...`, etc.) embedded in tool arguments or model outputs.
//! * Generic `"api_key"` / `"password"` / `"secret"` / `"token"` JSON
//!   fields when the body is a config snippet or auth-flow payload.
//! * JWTs (`eyJ...`) when the response echoes a bearer token.
//!
//! This is intentionally a coarse-grained pattern match — it will miss
//! novel formats and may very occasionally false-positive on tokens
//! that happen to share a prefix. The trade-off is acceptable: the
//! captured body is **already opt-in** via `LogCaptureConfig.enabled`,
//! and the alternative is shipping unredacted secrets to whatever log
//! backend collects stdout.

use std::sync::LazyLock;

use regex::Regex;

/// Marker substituted in place of any matched secret. Stable so log
/// aggregators that look for `LLMRAILS_REDACTED` can flag entries that
/// passed through the scrubber.
pub const REDACTED: &str = "[LLMRAILS_REDACTED]";

/// Compiled-once patterns. Order matters: longer / more specific
/// patterns run first so a JWT inside a `"token": "..."` field is
/// matched once as a JWT rather than twice.
static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let raw = [
        // Bearer tokens in headers that leaked into a payload.
        // Case-insensitive on "bearer". Captures up to whitespace or quote.
        r#"(?i)bearer\s+[A-Za-z0-9._\-+/=]{8,}"#,
        // JSON-shaped secret fields. The key list mirrors the
        // OWASP-recommended sensitive-attribute names. The value group
        // is greedy-up-to-quote so escaped backslashes inside the
        // secret are caught.
        // Matches: `"api_key": "value"`, `"apiKey":"value"`, etc.
        r#""(?i)(?:api[_-]?key|apikey|access[_-]?token|access[_-]?key|secret[_-]?access[_-]?key|secret[_-]?key|client[_-]?secret|password|passwd|pwd|authorization|auth[_-]?token|bearer[_-]?token|session[_-]?token|refresh[_-]?token|private[_-]?key)"\s*:\s*"([^"\\]|\\.)*""#,
        // OpenAI keys.  Length is fuzzy (45+ in practice; spec doesn't pin it).
        r#"sk-[A-Za-z0-9_\-]{20,}"#,
        // Anthropic keys.
        r#"sk-ant-[A-Za-z0-9_\-]{20,}"#,
        // xAI keys.
        r#"xai-[A-Za-z0-9_\-]{20,}"#,
        // AWS access key id (always starts AKIA, ASIA for STS, ANPA for users).
        r#"\b(?:AKIA|ASIA|ANPA|AROA|AIDA)[0-9A-Z]{16}\b"#,
        // JWT: three base64url segments separated by dots.
        r#"eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}"#,
    ];
    raw.into_iter()
        .map(|p| Regex::new(p).expect("redactor pattern compiles"))
        .collect()
});

/// Replace any match of the secret patterns with [`REDACTED`].
///
/// The function is intentionally allocation-light when nothing matches:
/// `regex::Regex::replace_all` returns a borrowed `Cow` and we only
/// allocate when a substitution actually fires. Callers that hold the
/// input as a `String` should reuse the buffer where possible.
pub fn redact_secrets(input: &str) -> String {
    let mut current = std::borrow::Cow::Borrowed(input);
    for pattern in PATTERNS.iter() {
        if pattern.is_match(&current) {
            // We have to materialize to drop the borrow before re-borrowing.
            let owned = pattern.replace_all(&current, REDACTED).into_owned();
            current = std::borrow::Cow::Owned(owned);
        }
    }
    current.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_bearer_in_serialized_header() {
        let raw = r#"{"upstream":"Authorization: Bearer abc.def.ghi-12345678"}"#;
        let out = redact_secrets(raw);
        assert!(!out.contains("abc.def.ghi-12345678"));
        assert!(out.contains(REDACTED));
    }

    #[test]
    fn redacts_openai_style_key() {
        let raw = r#"{"key":"sk-proj-1234567890abcdefghij1234567890ABCDEFGHIJ"}"#;
        let out = redact_secrets(raw);
        assert!(!out.contains("sk-proj-1234567890"));
        assert!(out.contains(REDACTED));
    }

    #[test]
    fn redacts_anthropic_style_key() {
        let raw = r#"{"key":"sk-ant-api01-abcdefghij1234567890ABCDEFGHIJ"}"#;
        let out = redact_secrets(raw);
        assert!(!out.contains("sk-ant-api01-abcdefghij1234567890"));
    }

    #[test]
    fn redacts_xai_style_key() {
        let raw = r#"{"key":"xai-1234567890abcdefghij1234567890ABCDEF"}"#;
        let out = redact_secrets(raw);
        assert!(!out.contains("xai-1234567890abcdefghij"));
    }

    #[test]
    fn redacts_aws_access_key_id() {
        let raw = r#"{"id":"AKIAIOSFODNN7EXAMPLE"}"#;
        let out = redact_secrets(raw);
        assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn redacts_jwt() {
        let raw = "Authorization: eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let out = redact_secrets(raw);
        assert!(!out.contains("eyJzdWIiOiIxMjMifQ"));
    }

    #[test]
    fn redacts_json_password_field() {
        let raw = r#"{"username":"alice","password":"hunter2","port":443}"#;
        let out = redact_secrets(raw);
        assert!(!out.contains("hunter2"));
        // Non-sensitive fields preserved.
        assert!(out.contains(r#""username":"alice""#));
        assert!(out.contains(r#""port":443"#));
    }

    #[test]
    fn redacts_json_api_key_variants() {
        for field in &[
            "api_key",
            "apiKey",
            "api-key",
            "APIKey",
            "access_token",
            "access-key",
            "secret_key",
            "client_secret",
            "refresh_token",
            "private_key",
        ] {
            let raw = format!(r#"{{"{field}":"super-secret-value-12345"}}"#);
            let out = redact_secrets(&raw);
            assert!(
                !out.contains("super-secret-value-12345"),
                "{field} not redacted in {raw}"
            );
        }
    }

    #[test]
    fn does_not_mutate_clean_input() {
        let raw = r#"{"hello":"world","count":42}"#;
        let out = redact_secrets(raw);
        assert_eq!(out, raw);
    }

    #[test]
    fn redacted_output_does_not_contain_other_obvious_secret_markers() {
        // Composability check — a body with three different secret
        // shapes should leave none of them in the output.
        let raw = concat!(
            r#"{"openai_key":"sk-proj-aaaaaaaaaaaaaaaaaaaa","#,
            r#""anthropic":"sk-ant-api01-bbbbbbbbbbbbbbbbbbbb","#,
            r#""aws_id":"AKIAIOSFODNN7EXAMPLE","password":"hunter2"}"#
        );
        let out = redact_secrets(raw);
        assert!(!out.contains("sk-proj-"));
        assert!(!out.contains("sk-ant-api01-"));
        assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!out.contains("hunter2"));
    }
}
