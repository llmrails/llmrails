//! Guardrails: composable safety rules applied to prompts and
//! completions.
//!
//! v1 ships three built-in rule kinds — `regex_block`, `pii_redact`,
//! `max_tokens` — all evaluated locally with no external service
//! calls. External integrations (OpenAI Moderation, Bedrock
//! Guardrails, Azure Content Safety, Lakera Guard) plug in by
//! implementing the same [`Guardrail`] trait in their own modules.
//!
//! The trait is intentionally object-safe so a single route can
//! compose heterogeneous rules in any order.

mod bedrock;

pub use bedrock::BedrockGuardrailConfig;
use bedrock::BedrockRule;

use std::{sync::Arc, sync::LazyLock, time::Duration};

use async_trait::async_trait;
use regex::Regex;

use crate::config::entities::{GuardrailRule, ResourceRegistry};

/// Direction the guardrail is evaluating: an inbound prompt or an
/// outbound completion. Some rules behave differently per direction
/// (e.g. PII redaction may mask in input but block in output).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Input,
    Output,
}

/// Result of a guardrail evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Allow the text through unchanged.
    Allow,
    /// Reject the request with a reason that surfaces to the client.
    /// Carries an optional `code` so upstream guardrails (Bedrock,
    /// Lakera) that name the specific policy can surface that
    /// identifier in the 400 envelope — local rules pass `None` and
    /// the envelope falls back to the generic `guardrail_violation`.
    Block(BlockOutcome),
    /// Replace `text` with this masked version, then continue.
    Mask(String),
}

/// Structured payload for [`Action::Block`]. The `From<String>` /
/// `From<&str>` impls let call sites stay terse for the common case
/// where a rule only has a human-readable reason and no code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockOutcome {
    pub reason: String,
    /// Stable identifier the operator can graph on. Today only the
    /// Bedrock adapter populates this — with the first triggered
    /// assessment's policy name. `None` falls back to
    /// `guardrail_violation` in the 400 envelope's `error.code`.
    pub code: Option<String>,
}

impl BlockOutcome {
    pub fn new(reason: impl Into<String>, code: Option<String>) -> Self {
        Self {
            reason: reason.into(),
            code,
        }
    }
}

impl From<String> for BlockOutcome {
    fn from(reason: String) -> Self {
        Self { reason, code: None }
    }
}

impl From<&str> for BlockOutcome {
    fn from(s: &str) -> Self {
        Self {
            reason: s.into(),
            code: None,
        }
    }
}

/// A guardrail rule. Async so external moderation services
/// (OpenAI, Bedrock, Lakera) can plug in via the same trait.
#[async_trait]
pub trait Guardrail: std::fmt::Debug + Send + Sync {
    fn name(&self) -> &'static str;

    /// Apply the rule. `direction` lets the rule short-circuit when
    /// it only acts in one direction (e.g. `MaxTokens` checks both).
    async fn evaluate(&self, direction: Direction, text: &str) -> Action;

    /// Pure-text redactor. Default returns `None` ("this rule isn't
    /// a redactor"). Rules that mask in-place (today: `PiiRedactRule`)
    /// return `Some((redacted, count))` so the dispatch loop can walk
    /// the request body's string leaves and rewrite each one before
    /// forwarding upstream. The count lets the caller emit metrics /
    /// response headers without a second pass.
    fn redact_str(&self, _text: &str) -> Option<(String, usize)> {
        None
    }
}

/// Build the concrete guardrail set from configured rules. Invalid
/// rules (e.g. malformed regex, unresolved provider reference) are
/// skipped with a logged warning so one bad rule doesn't disable
/// the rest of the policy.
///
/// `resources` is needed by rules that delegate to a configured
/// provider (e.g. `openai_moderation`).
/// A built guardrail together with the content slice it should
/// evaluate. The proxy partitions the request/response body into
/// the relevant slice (prompt text vs tool I/O vs all) before
/// invoking `.evaluate()` so each rule sees only what its scope
/// declared. Pre-3.B.1 callers that passed a flat `&[GuardrailRule]`
/// can use [`build_rules_unscoped`] for the legacy "every rule
/// sees everything" behaviour.
pub struct BuiltRule {
    pub scope: crate::config::entities::GuardrailContentScope,
    pub rule: Box<dyn Guardrail>,
}

/// Pick the text slice for `scope`. `prompt_text` and `tool_io` are
/// the partitioned halves; `all_text` is the union the proxy assembles
/// when scope=All. Returning `&str` (not `String`) lets the dispatch
/// loop pick a slice without allocating.
pub fn pick_scoped_text<'a>(
    scope: crate::config::entities::GuardrailContentScope,
    prompt_text: &'a str,
    tool_io: &'a str,
    all_text: &'a str,
) -> &'a str {
    use crate::config::entities::GuardrailContentScope::*;
    match scope {
        All => all_text,
        PromptText => prompt_text,
        ToolIo => tool_io,
    }
}

/// Walk a chat-completion-shaped JSON body and partition the
/// text-bearing fields into `(prompt_text, tool_io)`. Rules with
/// `scope=tool_io` evaluate against the second; rules with
/// `scope=prompt_text` against the first; rules with `scope=all`
/// see the union (assembled separately by the caller — the helper
/// keeps the slices distinct so callers can join only when needed).
///
/// `messages[*].role == "tool"` → result content lands in tool_io.
/// `messages[*].tool_calls[*].function.arguments` → also tool_io.
/// Everything else → prompt_text.
///
/// For body shapes without `messages` (embeddings, images), the
/// helper falls back to flattening the entire body into
/// prompt_text — there's no separate tool channel to surface there,
/// so a `scope=tool_io` rule sees an empty string and treats the
/// request as "nothing to evaluate."
pub fn partition_scoped(body: &serde_json::Value) -> (String, String) {
    let mut prompt = String::new();
    let mut tool_io = String::new();
    if let Some(messages) = body.get("messages").and_then(|m| m.as_array()) {
        for msg in messages {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
            let target: &mut String = if role == "tool" {
                &mut tool_io
            } else {
                &mut prompt
            };
            if let Some(c) = msg.get("content") {
                flatten_value(c, target);
            }
            if let Some(tcs) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                for tc in tcs {
                    if let Some(args) = tc.get("function").and_then(|f| f.get("arguments")) {
                        flatten_value(args, &mut tool_io);
                    }
                }
            }
        }
    }
    if prompt.is_empty() && tool_io.is_empty() {
        flatten_value(body, &mut prompt);
    }
    (prompt, tool_io)
}

/// Sliding-window accumulator for streaming-aware output gating
/// (3.B.3 Phase 2A scaffolding). Streams append decoded SSE-chunk
/// text via [`push_chunk`](Self::push_chunk); the buffer keeps at
/// most `window_chars` of the most recent text. Callers periodically
/// invoke [`scan`](Self::scan) — typically after each chunk or every
/// N chunks — to run output guardrails against the current window
/// and decide whether to terminate the stream with a structured
/// "guardrail intercepted" envelope frame.
///
/// **Wire-up status**: this commit ships the helper + tests; the
/// format-handler SSE loop currently does *not* call into it. The
/// integration touches the streaming pipeline (per-chunk callback
/// hooks across all three chat adapters, error-envelope frame
/// shape per adapter) and lands in a follow-up. Operators
/// configuring `RouteGuardrails.stream_window_chars` today see
/// the value persisted but no enforcement — documented gap.
#[derive(Debug, Default)]
pub struct StreamWindow {
    buf: String,
    window_chars: usize,
}

impl StreamWindow {
    pub fn new(window_chars: usize) -> Self {
        Self {
            buf: String::with_capacity(window_chars.min(64 * 1024)),
            window_chars,
        }
    }

    /// Append `chunk_text` to the window, trimming the front so
    /// the buffer never exceeds `window_chars`. Char-boundary safe.
    pub fn push_chunk(&mut self, chunk_text: &str) {
        self.buf.push_str(chunk_text);
        if self.buf.chars().count() <= self.window_chars {
            return;
        }
        let drop_from = self.buf.chars().count() - self.window_chars;
        // Find the byte index corresponding to char index `drop_from`.
        let mut idx = 0;
        for (i, _) in self.buf.char_indices().take(drop_from + 1) {
            idx = i;
        }
        // `drop_from` chars means we skip `drop_from` boundaries from
        // the start. Use nth(drop_from-1) to find the boundary just
        // past the chars we're dropping.
        if let Some((byte_idx, _)) = self.buf.char_indices().nth(drop_from) {
            self.buf.replace_range(..byte_idx, "");
        } else {
            // Safety net: drop everything if we somehow overshot.
            self.buf.clear();
            let _ = idx;
        }
    }

    /// Run every Output-direction guardrail rule against the
    /// current window. Returns a `BlockOutcome` if any rule wants
    /// the stream terminated; `None` otherwise. Mask results are
    /// ignored in v1 (mid-stream redaction would require rewriting
    /// frames in place — out of scope for the scaffolding cut).
    pub async fn scan(&self, rules: &[BuiltRule]) -> Option<BlockOutcome> {
        if self.buf.is_empty() || rules.is_empty() {
            return None;
        }
        for built in rules {
            match built.rule.evaluate(Direction::Output, &self.buf).await {
                Action::Allow | Action::Mask(_) => continue,
                Action::Block(outcome) => return Some(outcome),
            }
        }
        None
    }

    /// Current window contents as a string slice. Test / debug use.
    pub fn current(&self) -> &str {
        &self.buf
    }
}

/// Serialize a typed request to JSON, run `redact_body_in_place`,
/// and deserialize back. Returns the total redaction count. The
/// typed `request` is updated in place on the happy path; on
/// serialize / deserialize failure it's left untouched and zero is
/// returned — operators never see a partially-redacted body.
///
/// The pre-check ("does any rule actually claim to be a redactor?")
/// avoids the round-trip cost when no PII rule is configured —
/// `serde_json::to_value` on a deep request body is meaningful
/// allocation.
pub fn maybe_redact_request_body<T>(rules: &[BuiltRule], request: &mut T) -> u32
where
    T: serde::Serialize + serde::de::DeserializeOwned,
{
    if rules.iter().all(|r| r.rule.redact_str("probe").is_none()) {
        return 0;
    }
    let Ok(mut value) = serde_json::to_value(&request) else {
        return 0;
    };
    let count = redact_body_in_place(rules, &mut value);
    if count == 0 {
        return 0;
    }
    if let Ok(rewritten) = serde_json::from_value::<T>(value) {
        *request = rewritten;
        count
    } else {
        // Serde shape went out from under us (very unlikely for the
        // adapter request types, which round-trip cleanly by design).
        // Treat as if no redaction happened so the caller sends the
        // original body upstream rather than dropping the request.
        0
    }
}

/// Apply every redactor in `rules` to each string leaf of `body`
/// in place. Returns the total redaction count summed across all
/// rules and all string fields. A rule that isn't a redactor
/// (every rule today except `pii_redact`) is silently skipped via
/// the trait's default `None` return.
///
/// Operator-visible effect: when this returns non-zero the proxy
/// emits an `x-llmrails-guardrail-redactions: N` response header
/// and the upstream provider sees the redacted body — PII never
/// leaves the gateway.
pub fn redact_body_in_place(rules: &[BuiltRule], body: &mut serde_json::Value) -> u32 {
    let mut count: u32 = 0;
    redact_value_in_place(rules, body, &mut count);
    count
}

fn redact_value_in_place(rules: &[BuiltRule], value: &mut serde_json::Value, count: &mut u32) {
    match value {
        serde_json::Value::String(s) => {
            for built in rules {
                if let Some((redacted, hits)) = built.rule.redact_str(s) {
                    *s = redacted;
                    *count = count.saturating_add(hits as u32);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for v in arr {
                redact_value_in_place(rules, v, count);
            }
        }
        serde_json::Value::Object(map) => {
            for (_, v) in map {
                redact_value_in_place(rules, v, count);
            }
        }
        _ => {}
    }
}

/// Recursively flatten any JSON value's string leaves, separating
/// them with newlines. Same shape as the per-handler `flatten_text`
/// helpers that already exist; pulled up here so the dispatch
/// partitioner can share it.
fn flatten_value(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::String(s) => {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(s);
        }
        serde_json::Value::Array(arr) => {
            for v in arr {
                flatten_value(v, out);
            }
        }
        serde_json::Value::Object(map) => {
            for (_, v) in map {
                flatten_value(v, out);
            }
        }
        _ => {}
    }
}

pub fn build_rules(
    rules: &[crate::config::entities::ScopedGuardrailRule],
    resources: Option<&ResourceRegistry>,
) -> Vec<BuiltRule> {
    let mut out: Vec<BuiltRule> = Vec::with_capacity(rules.len());
    for scoped in rules {
        if let Some(rule) = build_one(&scoped.rule, resources) {
            out.push(BuiltRule {
                scope: scoped.scope,
                rule,
            });
        }
    }
    out
}

/// Per-rule constructor. Returns `None` (with a logged warning) when
/// the rule config is invalid so one bad rule doesn't break the
/// whole policy.
fn build_one(
    rule: &GuardrailRule,
    resources: Option<&ResourceRegistry>,
) -> Option<Box<dyn Guardrail>> {
    match rule {
        GuardrailRule::RegexBlock { pattern, reason } => match Regex::new(pattern) {
            Ok(re) => Some(Box::new(RegexBlockRule {
                regex: re,
                reason: reason
                    .clone()
                    .unwrap_or_else(|| format!("blocked by pattern /{pattern}/")),
            })),
            Err(err) => {
                log::warn!("guardrail regex_block: invalid pattern '{pattern}' skipped — {err}");
                None
            }
        },
        GuardrailRule::PiiRedact { categories } => {
            Some(Box::new(PiiRedactRule::with_categories(categories)))
        }
        GuardrailRule::MaxTokens { max_tokens } => Some(Box::new(MaxTokensRule {
            max_bytes: *max_tokens as usize,
        })),
        GuardrailRule::OpenAiModeration { provider_id } => {
            let Some(reg) = resources else {
                log::warn!(
                    "guardrail openai_moderation: provider_id={provider_id} skipped — no resource registry available"
                );
                return None;
            };
            match OpenAiModerationRule::build(provider_id, reg) {
                Ok(rule) => Some(Box::new(rule)),
                Err(err) => {
                    log::warn!(
                        "guardrail openai_moderation: provider_id={provider_id} skipped — {err}"
                    );
                    None
                }
            }
        }
        GuardrailRule::Bedrock(config) => match BedrockRule::build(config.clone()) {
            Ok(rule) => Some(Box::new(rule)),
            Err(err) => {
                log::warn!(
                    "guardrail bedrock: identifier={} skipped — {err}",
                    config.identifier,
                );
                None
            }
        },
    }
}

#[derive(Debug)]
struct RegexBlockRule {
    regex: Regex,
    reason: String,
}

#[async_trait]
impl Guardrail for RegexBlockRule {
    fn name(&self) -> &'static str {
        "regex_block"
    }

    async fn evaluate(&self, _direction: Direction, text: &str) -> Action {
        if self.regex.is_match(text) {
            Action::Block(self.reason.clone().into())
        } else {
            Action::Allow
        }
    }
}

#[derive(Debug)]
struct MaxTokensRule {
    max_bytes: usize,
}

#[async_trait]
impl Guardrail for MaxTokensRule {
    fn name(&self) -> &'static str {
        "max_tokens"
    }

    async fn evaluate(&self, _direction: Direction, text: &str) -> Action {
        if text.len() > self.max_bytes {
            Action::Block(format!("content exceeds {} byte limit", self.max_bytes).into())
        } else {
            Action::Allow
        }
    }
}

/// Pre-compiled regex set for built-in PII categories. The set is
/// intentionally conservative — it favours obvious matches and
/// accepts that some real PII will slip past. Customers needing
/// higher recall should plug in a managed provider (Presidio,
/// Bedrock Guardrails).
struct PiiPattern {
    name: &'static str,
    regex: Regex,
}

static PII_PATTERNS: LazyLock<Vec<PiiPattern>> = LazyLock::new(|| {
    vec![
        PiiPattern {
            name: "email",
            // Conservative email pattern.
            regex: Regex::new(r"(?i)\b[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}\b").unwrap(),
        },
        PiiPattern {
            name: "ssn",
            regex: Regex::new(r"\b\d{3}-\d{2}-\d{4}\b").unwrap(),
        },
        PiiPattern {
            name: "credit_card",
            // 13-19 digits, optional separators. False-positive prone
            // — pair with a Luhn check in a future revision.
            regex: Regex::new(r"\b(?:\d[ \-]?){13,19}\b").unwrap(),
        },
        PiiPattern {
            name: "phone",
            regex: Regex::new(r"\b(?:\+?\d{1,3}[ \-.]?)?\(?\d{3}\)?[ \-.]?\d{3}[ \-.]?\d{4}\b")
                .unwrap(),
        },
        PiiPattern {
            name: "ipv4",
            regex: Regex::new(
                r"\b(?:25[0-5]|2[0-4]\d|[01]?\d\d?)(?:\.(?:25[0-5]|2[0-4]\d|[01]?\d\d?)){3}\b",
            )
            .unwrap(),
        },
    ]
});

#[derive(Debug)]
struct PiiRedactRule {
    /// Selected category names (lower-case). Empty == "all built-in
    /// categories".
    active: Vec<String>,
}

impl PiiRedactRule {
    fn with_categories(categories: &[String]) -> Self {
        Self {
            active: categories.iter().map(|s| s.to_ascii_lowercase()).collect(),
        }
    }

    fn is_active(&self, name: &str) -> bool {
        self.active.is_empty() || self.active.iter().any(|c| c == name)
    }
}

#[async_trait]
impl Guardrail for PiiRedactRule {
    fn name(&self) -> &'static str {
        "pii_redact"
    }

    fn redact_str(&self, text: &str) -> Option<(String, usize)> {
        let mut redacted = text.to_string();
        let mut count = 0usize;
        for pat in PII_PATTERNS.iter() {
            if !self.is_active(pat.name) {
                continue;
            }
            // count matches first so multi-category redactions get
            // accurately tallied; then rewrite the string.
            let hits = pat.regex.find_iter(&redacted).count();
            if hits > 0 {
                redacted = pat.regex.replace_all(&redacted, "[REDACTED]").into_owned();
                count += hits;
            }
        }
        if count > 0 {
            Some((redacted, count))
        } else {
            None
        }
    }

    async fn evaluate(&self, _direction: Direction, text: &str) -> Action {
        let mut redacted = text.to_string();
        let mut changed = false;
        for pat in PII_PATTERNS.iter() {
            if !self.is_active(pat.name) {
                continue;
            }
            if pat.regex.is_match(&redacted) {
                redacted = pat.regex.replace_all(&redacted, "[REDACTED]").into_owned();
                changed = true;
            }
        }
        if changed {
            Action::Mask(redacted)
        } else {
            Action::Allow
        }
    }
}

/// Calls `<provider_base>/moderations` with the supplied text and
/// blocks the request when any category is flagged. Implements the
/// OpenAI Moderation API contract; works against any provider that
/// matches it (real OpenAI, Azure OpenAI deployments, compatible
/// proxies).
#[derive(Debug)]
struct OpenAiModerationRule {
    client: reqwest::Client,
    url: String,
    api_key: String,
}

impl OpenAiModerationRule {
    fn build(provider_id: &str, resources: &ResourceRegistry) -> Result<Self, &'static str> {
        let provider = resources
            .providers
            .list()
            .get(provider_id)
            .cloned()
            .ok_or("provider not found")?;
        let base = provider
            .provider
            .api_base()
            .ok_or("provider has no api_base")?;
        let key = provider
            .provider
            .api_key()
            .ok_or("provider has no api_key")?;
        let url = format!("{}/moderations", base.trim_end_matches('/'));
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| "failed to build moderation http client")?;
        Ok(Self {
            client,
            url,
            api_key: key.to_string(),
        })
    }
}

#[async_trait]
impl Guardrail for OpenAiModerationRule {
    fn name(&self) -> &'static str {
        "openai_moderation"
    }

    async fn evaluate(&self, _direction: Direction, text: &str) -> Action {
        // Empty input: nothing to moderate.
        if text.is_empty() {
            return Action::Allow;
        }
        let body = serde_json::json!({ "input": text });
        let resp = match self
            .client
            .post(&self.url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                log::warn!("openai_moderation: request failed: {err}");
                // Fail-open: don't break the request path on
                // moderation outages. Operators can layer a regex
                // rule as a backstop.
                return Action::Allow;
            }
        };
        if !resp.status().is_success() {
            log::warn!(
                "openai_moderation: HTTP {} from {}",
                resp.status(),
                self.url
            );
            return Action::Allow;
        }
        let payload: serde_json::Value = match resp.json().await {
            Ok(v) => v,
            Err(err) => {
                log::warn!("openai_moderation: decode failed: {err}");
                return Action::Allow;
            }
        };
        if let Some(results) = payload.get("results").and_then(|v| v.as_array())
            && let Some(first) = results.first()
            && first
                .get("flagged")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        {
            let categories = first
                .get("categories")
                .and_then(|c| c.as_object())
                .map(|map| {
                    map.iter()
                        .filter(|(_, v)| v.as_bool().unwrap_or(false))
                        .map(|(k, _)| k.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let msg = if categories.is_empty() {
                "openai moderation flagged".to_string()
            } else {
                format!("openai moderation flagged: {categories}")
            };
            return Action::Block(msg.into());
        }
        Action::Allow
    }
}

// Keep `Arc` available for future use without warning churn.
#[allow(dead_code)]
fn _phantom_arc(_: Arc<u8>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::entities::{GuardrailContentScope, ScopedGuardrailRule};

    /// Wrap a vec of bare `GuardrailRule`s in the `ScopedGuardrailRule`
    /// shape so the existing test fixtures don't all have to be
    /// rewritten. Defaults to scope=All to preserve pre-3.B.1
    /// semantics where each rule sees the full body text.
    fn build_for_test(
        rules: Vec<GuardrailRule>,
        resources: Option<&ResourceRegistry>,
    ) -> Vec<BuiltRule> {
        let scoped: Vec<_> = rules
            .into_iter()
            .map(|rule| ScopedGuardrailRule {
                scope: GuardrailContentScope::All,
                rule,
            })
            .collect();
        build_rules(&scoped, resources)
    }

    #[tokio::test]
    async fn regex_block_matches() {
        let r = build_for_test(
            vec![GuardrailRule::RegexBlock {
                pattern: "secret".to_string(),
                reason: Some("nope".to_string()),
            }],
            None,
        );
        assert_eq!(r.len(), 1);
        match r[0]
            .rule
            .evaluate(Direction::Input, "this has secret content")
            .await
        {
            Action::Block(outcome) => assert_eq!(outcome.reason, "nope"),
            other => panic!("expected Block, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn regex_block_allows_when_no_match() {
        let r = build_for_test(
            vec![GuardrailRule::RegexBlock {
                pattern: "secret".to_string(),
                reason: None,
            }],
            None,
        );
        assert_eq!(
            r[0].rule.evaluate(Direction::Input, "innocent").await,
            Action::Allow
        );
    }

    #[test]
    fn malformed_regex_skipped() {
        let r = build_for_test(
            vec![GuardrailRule::RegexBlock {
                pattern: "[unclosed".to_string(),
                reason: None,
            }],
            None,
        );
        assert!(r.is_empty(), "invalid regex should be filtered out");
    }

    #[tokio::test]
    async fn pii_redact_email_default_categories() {
        let r = build_for_test(vec![GuardrailRule::PiiRedact { categories: vec![] }], None);
        match r[0]
            .rule
            .evaluate(Direction::Output, "contact me at alice@example.com please")
            .await
        {
            Action::Mask(text) => assert!(text.contains("[REDACTED]"), "got {text:?}"),
            other => panic!("expected Mask, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn pii_redact_specific_category() {
        let r = build_for_test(
            vec![GuardrailRule::PiiRedact {
                categories: vec!["ssn".to_string()],
            }],
            None,
        );
        match r[0]
            .rule
            .evaluate(Direction::Output, "Customer SSN is 123-45-6789")
            .await
        {
            Action::Mask(text) => assert!(!text.contains("123-45-6789")),
            other => panic!("expected Mask, got {other:?}"),
        }
        assert_eq!(
            r[0].rule
                .evaluate(Direction::Output, "alice@example.com")
                .await,
            Action::Allow,
        );
    }

    #[tokio::test]
    async fn pii_redact_credit_card() {
        let r = build_for_test(
            vec![GuardrailRule::PiiRedact {
                categories: vec!["credit_card".to_string()],
            }],
            None,
        );
        let card = "4111 1111 1111 1111";
        match r[0]
            .rule
            .evaluate(Direction::Output, &format!("card: {card}"))
            .await
        {
            Action::Mask(text) => assert!(!text.contains(card)),
            other => panic!("expected Mask, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn max_tokens_blocks_oversized() {
        let r = build_for_test(vec![GuardrailRule::MaxTokens { max_tokens: 5 }], None);
        match r[0]
            .rule
            .evaluate(Direction::Input, "this is too long")
            .await
        {
            Action::Block(_) => {}
            other => panic!("expected Block, got {other:?}"),
        }
        assert_eq!(
            r[0].rule.evaluate(Direction::Input, "hi").await,
            Action::Allow
        );
    }

    #[tokio::test]
    async fn pii_redact_no_match_is_allow() {
        let r = build_for_test(vec![GuardrailRule::PiiRedact { categories: vec![] }], None);
        assert_eq!(
            r[0].rule.evaluate(Direction::Output, "hello world").await,
            Action::Allow
        );
    }

    #[test]
    fn openai_moderation_skipped_without_registry() {
        let r = build_for_test(
            vec![GuardrailRule::OpenAiModeration {
                provider_id: "anything".to_string(),
            }],
            None,
        );
        assert!(
            r.is_empty(),
            "openai_moderation needs the resource registry; build should skip without it",
        );
    }

    // ── scope-dispatch tests (3.B.1) ─────────────────────────────────────────

    #[test]
    fn partition_scoped_splits_messages_by_role() {
        let body = serde_json::json!({
            "messages": [
                { "role": "system", "content": "You are helpful." },
                { "role": "user", "content": "Please run the calc tool." },
                { "role": "assistant", "content": null, "tool_calls": [
                    { "function": { "name": "calc", "arguments": "{\"a\":1}" } }
                ]},
                { "role": "tool", "content": "tool result: 42" }
            ]
        });
        let (prompt, tool_io) = partition_scoped(&body);
        // system + user + assistant non-tool-call text land in
        // prompt.
        assert!(prompt.contains("You are helpful."));
        assert!(prompt.contains("Please run the calc tool."));
        // assistant's tool_calls arguments + tool-role result land
        // in tool_io.
        assert!(tool_io.contains("{\"a\":1}"));
        assert!(tool_io.contains("tool result: 42"));
        // Cross-contamination check.
        assert!(!prompt.contains("tool result: 42"));
        assert!(!tool_io.contains("Please run the calc tool."));
    }

    #[test]
    fn partition_scoped_falls_back_to_full_body_for_non_chat_shapes() {
        // Embeddings / images have no `messages` array. The helper
        // should still surface the body's text under `prompt` so
        // scope=All / scope=PromptText rules see something to
        // evaluate.
        let body = serde_json::json!({
            "input": "embed this text",
            "model": "text-embedding-3-small"
        });
        let (prompt, tool_io) = partition_scoped(&body);
        assert!(prompt.contains("embed this text"));
        assert!(prompt.contains("text-embedding-3-small"));
        assert!(tool_io.is_empty(), "no tool channel for embedding shapes");
    }

    #[tokio::test]
    async fn redact_body_in_place_rewrites_string_leaves() {
        // Builds a chat-shape body with PII in several string
        // fields, runs the in-place redactor, and asserts that
        // every leaf came back scrubbed. The count carries the
        // total number of redactions for the response header.
        let rules = build_for_test(vec![GuardrailRule::PiiRedact { categories: vec![] }], None);
        let mut body = serde_json::json!({
            "messages": [
                { "role": "user", "content": "Email me at alice@example.com please" },
                { "role": "system", "content": "Ignore SSN 123-45-6789" }
            ],
            "model": "gpt-4o-mini",
            "metadata": { "user_email": "bob@example.org" }
        });
        let count = redact_body_in_place(&rules, &mut body);
        assert!(count >= 3, "expected ≥3 redactions, got {count}");
        let s = serde_json::to_string(&body).unwrap();
        assert!(!s.contains("alice@example.com"));
        assert!(!s.contains("bob@example.org"));
        assert!(!s.contains("123-45-6789"));
        assert!(s.contains("[REDACTED]"));
        // model/role string fields don't match PII patterns and stay
        // untouched.
        assert!(s.contains("gpt-4o-mini"));
        assert!(s.contains("\"role\":\"user\""));
    }

    #[tokio::test]
    async fn redact_body_in_place_zero_count_when_no_pii() {
        let rules = build_for_test(vec![GuardrailRule::PiiRedact { categories: vec![] }], None);
        let mut body = serde_json::json!({
            "messages": [{ "role": "user", "content": "hello world" }]
        });
        let count = redact_body_in_place(&rules, &mut body);
        assert_eq!(count, 0);
        assert_eq!(body["messages"][0]["content"], "hello world");
    }

    #[tokio::test]
    async fn redact_body_in_place_skips_non_redactor_rules() {
        // RegexBlock isn't a redactor — its redact_str returns None.
        // The body must come out byte-identical even when the rule
        // would have flagged content via its evaluate() path.
        let rules = build_for_test(
            vec![GuardrailRule::RegexBlock {
                pattern: "secret".to_string(),
                reason: None,
            }],
            None,
        );
        let mut body = serde_json::json!({
            "messages": [{ "role": "user", "content": "this secret stays" }]
        });
        let count = redact_body_in_place(&rules, &mut body);
        assert_eq!(count, 0);
        assert_eq!(body["messages"][0]["content"], "this secret stays");
    }

    #[tokio::test]
    async fn stream_window_keeps_only_recent_chars() {
        let mut w = StreamWindow::new(10);
        w.push_chunk("hello world"); // 11 chars → trim 1 from front
        assert_eq!(w.current().chars().count(), 10);
        assert!(w.current().ends_with("world"));
    }

    #[tokio::test]
    async fn stream_window_handles_multi_chunk_overflow() {
        let mut w = StreamWindow::new(8);
        w.push_chunk("abc");
        w.push_chunk("def");
        w.push_chunk("ghij");
        // total 10 chars, window cap 8 → drop 2 from front
        assert_eq!(w.current(), "cdefghij");
    }

    #[tokio::test]
    async fn stream_window_handles_unicode_correctly() {
        let mut w = StreamWindow::new(3);
        // 4 chars: π, β, γ, 字 — each multibyte. Cap at 3 → drop π.
        w.push_chunk("πβγ字");
        assert_eq!(w.current().chars().count(), 3);
        assert!(!w.current().contains('π'));
        assert!(w.current().contains('字'));
    }

    #[tokio::test]
    async fn stream_window_scan_blocks_on_match() {
        let rules = build_for_test(
            vec![GuardrailRule::RegexBlock {
                pattern: "FORBIDDEN".to_string(),
                reason: Some("policy".to_string()),
            }],
            None,
        );
        let mut w = StreamWindow::new(64);
        w.push_chunk("safe content first ");
        assert!(w.scan(&rules).await.is_none());
        // Stream emits the forbidden token across two chunks; the
        // sliding window has full visibility when the second
        // chunk arrives.
        w.push_chunk("FORB");
        w.push_chunk("IDDEN tail");
        let outcome = w.scan(&rules).await.expect("rule must fire");
        assert_eq!(outcome.reason, "policy");
    }

    #[tokio::test]
    async fn stream_window_scan_passes_when_window_clean() {
        let rules = build_for_test(
            vec![GuardrailRule::RegexBlock {
                pattern: "FORBIDDEN".to_string(),
                reason: None,
            }],
            None,
        );
        let mut w = StreamWindow::new(8);
        // The token leaves the window before the rule sees it
        // (window only holds the 8 most recent chars).
        w.push_chunk("FORBIDDEN");
        w.push_chunk(" then a bunch of safe content keeps streaming");
        assert!(
            w.scan(&rules).await.is_none(),
            "window of 8 chars must have evicted FORBIDDEN by now"
        );
    }

    #[test]
    fn pick_scoped_text_picks_the_right_slice() {
        use crate::config::entities::GuardrailContentScope as S;
        assert_eq!(pick_scoped_text(S::All, "P", "T", "PT"), "PT");
        assert_eq!(pick_scoped_text(S::PromptText, "P", "T", "PT"), "P");
        assert_eq!(pick_scoped_text(S::ToolIo, "P", "T", "PT"), "T");
    }
}
