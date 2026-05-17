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
}

/// Build the concrete guardrail set from configured rules. Invalid
/// rules (e.g. malformed regex, unresolved provider reference) are
/// skipped with a logged warning so one bad rule doesn't disable
/// the rest of the policy.
///
/// `resources` is needed by rules that delegate to a configured
/// provider (e.g. `openai_moderation`).
pub fn build_rules(
    rules: &[GuardrailRule],
    resources: Option<&ResourceRegistry>,
) -> Vec<Box<dyn Guardrail>> {
    let mut out: Vec<Box<dyn Guardrail>> = Vec::with_capacity(rules.len());
    for rule in rules {
        match rule {
            GuardrailRule::RegexBlock { pattern, reason } => match Regex::new(pattern) {
                Ok(re) => out.push(Box::new(RegexBlockRule {
                    regex: re,
                    reason: reason
                        .clone()
                        .unwrap_or_else(|| format!("blocked by pattern /{pattern}/")),
                })),
                Err(err) => {
                    log::warn!("guardrail regex_block: invalid pattern '{pattern}' skipped — {err}",)
                }
            },
            GuardrailRule::PiiRedact { categories } => {
                out.push(Box::new(PiiRedactRule::with_categories(categories)));
            }
            GuardrailRule::MaxTokens { max_tokens } => {
                out.push(Box::new(MaxTokensRule {
                    max_bytes: *max_tokens as usize,
                }));
            }
            GuardrailRule::OpenAiModeration { provider_id } => {
                let Some(reg) = resources else {
                    log::warn!(
                        "guardrail openai_moderation: provider_id={provider_id} skipped — no resource registry available",
                    );
                    continue;
                };
                match OpenAiModerationRule::build(provider_id, reg) {
                    Ok(rule) => out.push(Box::new(rule)),
                    Err(err) => log::warn!(
                        "guardrail openai_moderation: provider_id={provider_id} skipped — {err}",
                    ),
                }
            }
            GuardrailRule::Bedrock(config) => match BedrockRule::build(config.clone()) {
                Ok(rule) => out.push(Box::new(rule)),
                Err(err) => log::warn!(
                    "guardrail bedrock: identifier={} skipped — {err}",
                    config.identifier,
                ),
            },
        }
    }
    out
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

    #[tokio::test]
    async fn regex_block_matches() {
        let r = build_rules(
            &[GuardrailRule::RegexBlock {
                pattern: "secret".to_string(),
                reason: Some("nope".to_string()),
            }],
            None,
        );
        assert_eq!(r.len(), 1);
        match r[0]
            .evaluate(Direction::Input, "this has secret content")
            .await
        {
            Action::Block(outcome) => assert_eq!(outcome.reason, "nope"),
            other => panic!("expected Block, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn regex_block_allows_when_no_match() {
        let r = build_rules(
            &[GuardrailRule::RegexBlock {
                pattern: "secret".to_string(),
                reason: None,
            }],
            None,
        );
        assert_eq!(
            r[0].evaluate(Direction::Input, "innocent").await,
            Action::Allow
        );
    }

    #[test]
    fn malformed_regex_skipped() {
        let r = build_rules(
            &[GuardrailRule::RegexBlock {
                pattern: "[unclosed".to_string(),
                reason: None,
            }],
            None,
        );
        assert!(r.is_empty(), "invalid regex should be filtered out");
    }

    #[tokio::test]
    async fn pii_redact_email_default_categories() {
        let r = build_rules(&[GuardrailRule::PiiRedact { categories: vec![] }], None);
        match r[0]
            .evaluate(Direction::Output, "contact me at alice@example.com please")
            .await
        {
            Action::Mask(text) => assert!(text.contains("[REDACTED]"), "got {text:?}"),
            other => panic!("expected Mask, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn pii_redact_specific_category() {
        let r = build_rules(
            &[GuardrailRule::PiiRedact {
                categories: vec!["ssn".to_string()],
            }],
            None,
        );
        match r[0]
            .evaluate(Direction::Output, "Customer SSN is 123-45-6789")
            .await
        {
            Action::Mask(text) => assert!(!text.contains("123-45-6789")),
            other => panic!("expected Mask, got {other:?}"),
        }
        assert_eq!(
            r[0].evaluate(Direction::Output, "alice@example.com").await,
            Action::Allow,
        );
    }

    #[tokio::test]
    async fn pii_redact_credit_card() {
        let r = build_rules(
            &[GuardrailRule::PiiRedact {
                categories: vec!["credit_card".to_string()],
            }],
            None,
        );
        let card = "4111 1111 1111 1111";
        match r[0]
            .evaluate(Direction::Output, &format!("card: {card}"))
            .await
        {
            Action::Mask(text) => assert!(!text.contains(card)),
            other => panic!("expected Mask, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn max_tokens_blocks_oversized() {
        let r = build_rules(&[GuardrailRule::MaxTokens { max_tokens: 5 }], None);
        match r[0].evaluate(Direction::Input, "this is too long").await {
            Action::Block(_) => {}
            other => panic!("expected Block, got {other:?}"),
        }
        assert_eq!(r[0].evaluate(Direction::Input, "hi").await, Action::Allow);
    }

    #[tokio::test]
    async fn pii_redact_no_match_is_allow() {
        let r = build_rules(&[GuardrailRule::PiiRedact { categories: vec![] }], None);
        assert_eq!(
            r[0].evaluate(Direction::Output, "hello world").await,
            Action::Allow
        );
    }

    #[test]
    fn openai_moderation_skipped_without_registry() {
        let r = build_rules(
            &[GuardrailRule::OpenAiModeration {
                provider_id: "anything".to_string(),
            }],
            None,
        );
        assert!(
            r.is_empty(),
            "openai_moderation needs the resource registry; build should skip without it",
        );
    }
}
