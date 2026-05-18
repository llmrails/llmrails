//! Route entity: a named ordered list of model attempts plus a retry
//! policy. The proxy resolves a request's `model` string by first
//! looking up a [`Route`] by that name, then walking
//! [`Route::attempts`] in order until one succeeds.
//!
//! Routes are independent etcd resources; they do **not** replace
//! [`crate::config::entities::Model`]. A request body's `model` field
//! can match either a Route name or a Model name — Routes take
//! precedence when both exist (see [`crate::config::entities::ResourceRegistry::resolve_attempts`]).

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ConfigProvider, EntityStore, IndexFn, ResourceEntry};
use crate::utils::jsonschema::format_evaluation_error;

static SCHEMA: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("routes-schema.json"))
        .expect("Invalid JSON document for Route schema")
});
pub static SCHEMA_VALIDATOR: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| jsonschema::validator_for(&SCHEMA).expect("Invalid JSON schema for Route"));

/// Strategy controlling how [`Route::attempts`] is consumed when more
/// than one attempt is configured.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RouteStrategy {
    /// Try attempts in declared order. Use this for primary +
    /// progressive fallback.
    #[default]
    Fallback,
    /// Choose an initial attempt by weighted random selection, then
    /// fall back through the remaining attempts in declared order on
    /// retryable failures.
    Weighted,
}

/// One attempt in a Route's attempt list.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RouteAttempt {
    /// Name of a configured [`Model`](crate::config::entities::Model).
    pub model_name: String,
    /// Relative weight for [`RouteStrategy::Weighted`]. Ignored for
    /// the `Fallback` strategy. Missing or zero is treated as "do not
    /// pick first".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<u32>,
}

/// Retry policy for the attempt loop. `retry_on` is a stable subset of
/// [`llmrails_core::error::ProviderErrorClass`] strings; anything not in
/// the list halts the loop and propagates the error.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RouteRetryPolicy {
    /// Maximum number of upstream attempts (including the first).
    /// Defaults to `attempts.len()`. Capped by `attempts.len()` at
    /// runtime regardless.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,

    /// Error classes that trigger a fall-through to the next attempt.
    /// If absent, a sensible default is used (see
    /// [`RouteRetryPolicy::effective_retry_on`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_on: Option<Vec<String>>,
}

impl RouteRetryPolicy {
    /// Default set of retryable error classes when the route does not
    /// override the list.
    pub fn default_retry_on() -> &'static [&'static str] {
        &[
            "rate_limited",
            "upstream_server_error",
            "network",
            "timeout",
        ]
    }

    /// The retry-on list to apply, falling back to the default when the
    /// policy didn't specify one.
    pub fn effective_retry_on(&self) -> Vec<String> {
        match &self.retry_on {
            Some(list) => list.clone(),
            None => Self::default_retry_on()
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Route {
    pub name: String,

    #[serde(default, skip_serializing_if = "is_default_strategy")]
    pub strategy: RouteStrategy,

    pub attempts: Vec<RouteAttempt>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<RouteRetryPolicy>,

    /// Response caching for this route. When `None`, responses are
    /// never cached. See [`RouteCacheConfig`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<RouteCacheConfig>,

    /// Guardrail rules applied to input prompts and / or output
    /// content. See [`RouteGuardrails`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guardrails: Option<RouteGuardrails>,

    /// Multimodal-input policy: byte ceiling, file-reference and
    /// external-URL allow flags. `None` means "use defaults from
    /// [`RouteMultimodal::default`]" which preserves today's
    /// behaviour for text-only routes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multimodal: Option<RouteMultimodal>,

    /// Names of [`super::McpToolGroup`]s whose servers' cached tools
    /// are injected into the request's `tools` field before forwarding
    /// upstream. Empty / absent means MCP is disabled for this route.
    /// Tool names from multiple groups are merged; the first
    /// occurrence wins on collision (deterministic ordering by group
    /// name).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_tool_groups: Vec<String>,

    /// When `true`, streaming requests on this route keep streaming
    /// end-to-end across MCP tool-call iterations — chunks flow to
    /// the client as they arrive from the upstream, the tool loop
    /// runs in-band between turns, and the SSE stream is spliced
    /// back together transparently. When `false` (the default) the
    /// gateway downgrades the upstream call to non-streaming under
    /// the hood and replays the final response as SSE — correct but
    /// costs time-to-first-byte. Only honoured by adapters that
    /// implement streaming passthrough (chat-completions today).
    #[serde(default, skip_serializing_if = "is_false")]
    pub mcp_streaming_passthrough: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Per-route response cache settings. Caching is opt-in: an absent
/// `cache` field on the [`Route`] means the proxy never stores or
/// looks up cached responses for it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RouteCacheConfig {
    /// Master switch. When `false`, the route is treated as if no
    /// cache config existed.
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Time-to-live for cached responses in seconds. Defaults to
    /// 300 (five minutes) when unspecified.
    #[serde(default = "default_ttl_seconds")]
    pub ttl_seconds: u64,

    /// Top-level fields in the request body to strip before hashing
    /// — e.g. `["user", "metadata"]` so requests that differ only in
    /// caller-bookkeeping fields share a cache entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_fields: Vec<String>,

    /// Scope of the cache namespace. Default [`CacheScope::PerApiKey`]
    /// — each api key gets its own cache namespace so two tenants
    /// sending the same prompt never share a hit. Operators running
    /// a single-tenant deployment (one api key, no isolation
    /// concerns) can set [`CacheScope::Global`] to recover the
    /// cross-key hit rate at the cost of letting any caller see
    /// another caller's cached response for an identical request.
    /// Wire-format note: omitted when at the default so existing
    /// routes round-trip through the JSON-schema validator without
    /// requiring schema migration. The schema explicitly lists
    /// `scope` as an optional enum, so operators *can* set it
    /// directly via the admin API.
    #[serde(default, skip_serializing_if = "CacheScope::is_default")]
    pub scope: CacheScope,

    /// Opt-in semantic cache settings. When present + `enabled=true`,
    /// the response cache falls through to an embedding-similarity
    /// lookup on exact-key miss. Default `None` keeps the route at
    /// pre-Item-2 behaviour. See [`SemanticConfig`] for full
    /// risk + tuning notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic: Option<SemanticConfig>,
}

/// Semantic cache settings for one route.
///
/// Each opt-in route owns its own `SemanticIndex` (created lazily on
/// first store). The index is keyed by the canonical request text's
/// embedding from `embedding_provider`/`embedding_model`; on miss,
/// the handler scans for the highest-similarity entry above
/// `threshold` and serves its cached response if found.
///
/// Risk profile: a paraphrase-near-but-factually-distinct prompt
/// will hit the cached answer to the *original* prompt. The
/// adversarial-test gate (`tests/fixtures/semantic-adversarial.jsonl`)
/// asserts <2% false-positive at the default threshold before each
/// release. Operators tune via `threshold` + the
/// `llmrails_cache_semantic_similarity` histogram (top-candidate
/// score on every lookup, hit or miss). Shadow mode disables hits
/// but still records the distribution — recommended for first
/// rollout.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SemanticConfig {
    /// Master switch. When false, the semantic step is skipped
    /// entirely — even if `shadow` is true. (`enabled=false +
    /// shadow=true` is meaningless; the master switch takes
    /// precedence.)
    #[serde(default)]
    pub enabled: bool,

    /// Record-only mode. When true, the handler still performs the
    /// lookup + emits metrics (similarity distribution, hit-rate)
    /// but does NOT return the matched cache entry — the request
    /// proceeds to upstream as if semantic was disabled. Recommended
    /// for the initial rollout so operators can observe what the
    /// hit rate would have been before flipping the live switch.
    #[serde(default)]
    pub shadow: bool,

    /// Cosine-similarity cutoff (0.0–1.0). A match is returned only
    /// if its top-candidate similarity is >= this value. Default
    /// 0.92 — calibrated to the adversarial regression set; bump to
    /// 0.95 if the false-positive rate exceeds 2% in CI.
    #[serde(default = "default_semantic_threshold")]
    pub threshold: f32,

    /// Provider name (or id) to call for embeddings. Must be a
    /// provider that exposes `as_embed_transform()` — i.e. supports
    /// `/v1/embeddings`. The chart resolves this name via
    /// `ResourceRegistry` at request time.
    pub embedding_provider: String,

    /// Embedding model. Stable across the route's lifetime; a
    /// change-then-reload requires `drop_route()` on the registry
    /// because vectors from different models aren't comparable.
    pub embedding_model: String,

    /// Maximum entries the per-route index will hold before FIFO
    /// eviction. 5K × 1536-dim f32 ≈ 30 MiB per route — fine for
    /// the default. Operators with very wide prompt distributions
    /// can bump this; the linear-scan cost grows linearly.
    #[serde(default = "default_semantic_max_index_size")]
    pub max_index_size: u32,

    /// Embed-call timeout. On timeout the semantic step is skipped
    /// and the request falls through to upstream — fail-open is
    /// preferred over an extra 5xx propagated to the caller for
    /// what's an opportunistic cache layer.
    #[serde(default = "default_semantic_embed_timeout_ms")]
    pub embed_timeout_ms: u64,
}

impl SemanticConfig {
    /// True iff this config will make the handler do anything at
    /// all. Centralised so the format handler stays terse.
    pub fn is_active(&self) -> bool {
        self.enabled
    }
}

fn default_semantic_threshold() -> f32 {
    0.92
}

fn default_semantic_max_index_size() -> u32 {
    5_000
}

fn default_semantic_embed_timeout_ms() -> u64 {
    500
}

/// Cache key namespace.
///
/// Default is per-api-key isolation: even when two api keys submit
/// byte-identical requests against the same route, they observe
/// independent cache state. This prevents tenant-to-tenant data
/// leakage where a cached response from one tenant would otherwise
/// be served to another for an equivalent prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum CacheScope {
    /// One cache namespace per api key. Safe default for
    /// multi-tenant deployments.
    #[default]
    PerApiKey,
    /// Single shared namespace across all api keys. Use only when
    /// every key represents the same trust boundary (e.g. a
    /// gateway fronting a single-tenant product where the api key
    /// is a deployment credential rather than a tenant identity).
    Global,
}

impl CacheScope {
    /// Used by serde `skip_serializing_if` so the field is omitted
    /// when at the default. Keeps existing routes round-tripping
    /// through the JSON-schema validator without requiring all
    /// stored entries to be re-saved.
    pub fn is_default(&self) -> bool {
        matches!(self, Self::PerApiKey)
    }
}

fn default_true() -> bool {
    true
}

fn default_ttl_seconds() -> u64 {
    300
}

/// Per-route guardrail policy.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
pub struct RouteGuardrails {
    /// Rules applied to inbound prompts before the upstream call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input: Vec<ScopedGuardrailRule>,

    /// Rules applied to outbound completions after the upstream call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output: Vec<ScopedGuardrailRule>,

    /// Sliding-window size for streaming-aware output gating, in
    /// chars. The proxy assembles up to `stream_window_chars` of
    /// the recent SSE frame text and runs output rules against
    /// each window. `0` disables streaming gating (current
    /// default — non-streaming output gating is unchanged).
    /// 2048 is a reasonable starting point: large enough to catch
    /// most multi-token policy violations, small enough to keep
    /// the gating cost bounded.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub stream_window_chars: u32,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// A guardrail rule together with the content slice it should be
/// evaluated against. Lets operators run a strict prompt-injection
/// regex against user text while letting tool-result content pass
/// (or vice versa).
///
/// In etcd JSON the `scope` field sits next to the rule's existing
/// tagged fields — there's no nesting:
/// ```json
/// { "kind": "regex_block", "pattern": "...", "scope": "prompt_text" }
/// ```
/// Omitting `scope` defaults to [`GuardrailContentScope::All`],
/// matching the pre-3.B.1 behaviour where every rule saw the
/// flattened union of all extractable text.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ScopedGuardrailRule {
    /// Wire-format note: omitted when at the default so existing
    /// rule entries (which never carried a `scope` field before)
    /// continue to pass through the JSON-schema validator that
    /// runs on every etcd watch event.
    #[serde(default, skip_serializing_if = "GuardrailContentScope::is_default")]
    pub scope: GuardrailContentScope,
    #[serde(flatten)]
    pub rule: GuardrailRule,
}

/// Which slice of the request/response the rule should evaluate.
/// Bedrock supports per-content-type policies natively; for other
/// rule kinds (regex / max_tokens / pii_redact / openai_moderation)
/// the gateway applies the same scoping by partitioning the body
/// text before evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailContentScope {
    /// Evaluate against every text-bearing field. Pre-3.B.1
    /// behaviour; safe default.
    #[default]
    All,
    /// Only user / system / assistant message text. Tool-call
    /// arguments and tool-result content are excluded.
    PromptText,
    /// Only tool I/O — assistant `tool_calls` argument JSON plus
    /// `role:"tool"` result content. Prompt text is excluded.
    ToolIo,
}

impl GuardrailContentScope {
    /// Used by serde `skip_serializing_if` so the field is omitted
    /// when at the default.
    pub fn is_default(&self) -> bool {
        matches!(self, Self::All)
    }
}

/// A single guardrail rule. Tagged by `kind`; each kind reads
/// different optional fields.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuardrailRule {
    /// Reject the request when the captured text matches this regex.
    RegexBlock {
        pattern: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Replace built-in PII categories (email, ssn, credit_card,
    /// phone, ipv4) with `[REDACTED]`. `categories` defaults to all
    /// when absent.
    PiiRedact {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        categories: Vec<String>,
    },
    /// Block when the captured text exceeds this many UTF-8 bytes.
    MaxTokens { max_tokens: u32 },
    /// Delegate to OpenAI's `/v1/moderations` on the named provider.
    /// Blocks the request when any category is flagged.
    OpenAiModeration { provider_id: String },
    /// Delegate to AWS Bedrock's `ApplyGuardrail` API. Credentials
    /// are inlined; `Debug` redacts them.
    Bedrock(crate::guardrails::BedrockGuardrailConfig),
}

fn is_default_strategy(s: &RouteStrategy) -> bool {
    *s == RouteStrategy::Fallback
}

/// Multimodal-input policy for a route. Routes without an explicit
/// `multimodal` block fall back to [`RouteMultimodal::default`],
/// which preserves today's behaviour: file refs allowed, external
/// URLs allowed, 25 MiB ceiling per request.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct RouteMultimodal {
    #[serde(default = "default_multimodal_enabled")]
    pub enabled: bool,

    /// Byte ceiling on the running total of bytes inlined from
    /// multimodal resolution within a single request. Includes
    /// `file:<id>` reads and external-URL fetches. Defaults to
    /// 25 MiB (26 214 400 bytes).
    #[serde(default = "default_max_inline_bytes_per_request")]
    pub max_inline_bytes_per_request: u64,

    /// Allow `image_url.url` values to be HTTP(S) URLs. Anthropic
    /// fetches these server-side; Bedrock can't, so the gateway
    /// fetches via the SSRF-hardened external fetcher. Defaults to
    /// `true`.
    #[serde(default = "default_allow_external_urls")]
    pub allow_external_urls: bool,

    /// Allow `image_url.url` values to be `file:<id>` references
    /// pointing at gateway-managed `/v1/files` blobs. Defaults to
    /// `true`.
    #[serde(default = "default_allow_file_refs")]
    pub allow_file_refs: bool,
}

fn default_multimodal_enabled() -> bool {
    true
}

/// 25 MiB. Calibrated against Anthropic's documented per-image cap
/// while leaving headroom for a small system prompt + multiple
/// content blocks. Operators raise for document-heavy workloads and
/// lower for cost-sensitive routes.
fn default_max_inline_bytes_per_request() -> u64 {
    25 * 1024 * 1024
}

fn default_allow_external_urls() -> bool {
    true
}

fn default_allow_file_refs() -> bool {
    true
}

impl Default for RouteMultimodal {
    fn default() -> Self {
        Self {
            enabled: default_multimodal_enabled(),
            max_inline_bytes_per_request: default_max_inline_bytes_per_request(),
            allow_external_urls: default_allow_external_urls(),
            allow_file_refs: default_allow_file_refs(),
        }
    }
}

fn validate(key: &str, value: &Route) -> Result<(), String> {
    let evaluation = SCHEMA_VALIDATOR.evaluate(
        &serde_json::to_value(value)
            .map_err(|e| format!("Failed to serialize route for validation: {}", e))?,
    );
    if !evaluation.flag().valid {
        return Err(format!(
            r#"JSON schema validation error on route "{key}": {}"#,
            format_evaluation_error(&evaluation)
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct RoutesStore {
    store: EntityStore<Route>,
}

static INDEX_FNS: &[IndexFn<Route>] = &[("by_name", |r: &Route| Some(r.name.clone()))];

impl RoutesStore {
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        Self {
            store: EntityStore::new(provider, "/routes/", "routes", Some(validate), INDEX_FNS)
                .await,
        }
    }

    pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<Route>>> {
        self.store.list()
    }

    pub fn get_by_name(&self, name: &str) -> Option<ResourceEntry<Route>> {
        self.store.get_by_secondary("by_name", name)
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::{SCHEMA, SCHEMA_VALIDATOR, format_evaluation_error};

    #[test]
    fn schema_is_valid() {
        assert!(jsonschema::meta::is_valid(&SCHEMA));
    }

    #[rstest::rstest]
    #[case::ok_minimal(json!({
        "name": "smart",
        "attempts": [{"model_name": "gpt-4o"}]
    }), true, None)]
    #[case::ok_with_fallbacks(json!({
        "name": "smart",
        "strategy": "fallback",
        "attempts": [
            {"model_name": "gpt-4o"},
            {"model_name": "claude-sonnet-4"}
        ],
        "retry_policy": {"max_attempts": 2, "retry_on": ["timeout"]}
    }), true, None)]
    #[case::ok_weighted(json!({
        "name": "split",
        "strategy": "weighted",
        "attempts": [
            {"model_name": "gpt-4o", "weight": 70},
            {"model_name": "claude-sonnet-4", "weight": 30}
        ]
    }), true, None)]
    #[case::missing_attempts(json!({
        "name": "x"
    }), false, Some(r#"property "/" validation failed: "attempts" is a required property"#.to_string()))]
    #[case::empty_attempts(json!({
        "name": "x",
        "attempts": []
    }), false, Some(r#"property "/attempts" validation failed: [] has less than 1 item"#.to_string()))]
    #[case::bad_strategy(json!({
        "name": "x",
        "strategy": "round_robin",
        "attempts": [{"model_name": "m"}]
    }), false, Some(r#"property "/strategy" validation failed: "round_robin" is not one of "fallback" or "weighted""#.to_string()))]
    #[case::extra_field_rejected(json!({
        "name": "x",
        "attempts": [{"model_name": "m"}],
        "extra": "no"
    }), false, Some(r#"property "/" validation failed: Additional properties are not allowed ('extra' was unexpected)"#.to_string()))]
    #[case::ok_with_semantic_cache(json!({
        "name": "smart",
        "attempts": [{"model_name": "gpt-4o"}],
        "cache": {
            "enabled": true,
            "semantic": {
                "enabled": true,
                "threshold": 0.92,
                "embedding_provider": "openai",
                "embedding_model": "text-embedding-3-small"
            }
        }
    }), true, None)]
    #[case::ok_semantic_minimum(json!({
        "name": "x",
        "attempts": [{"model_name": "m"}],
        "cache": {
            "semantic": {
                "embedding_provider": "openai",
                "embedding_model": "text-embedding-3-small"
            }
        }
    }), true, None)]
    #[case::semantic_threshold_out_of_range(json!({
        "name": "x",
        "attempts": [{"model_name": "m"}],
        "cache": {
            "semantic": {
                "threshold": 1.5,
                "embedding_provider": "openai",
                "embedding_model": "text-embedding-3-small"
            }
        }
    }), false, Some(r#"property "/cache/semantic/threshold" validation failed: 1.5 is greater than the maximum of 1.0"#.to_string()))]
    #[case::semantic_missing_provider(json!({
        "name": "x",
        "attempts": [{"model_name": "m"}],
        "cache": {
            "semantic": {
                "embedding_model": "text-embedding-3-small"
            }
        }
    }), false, Some(r#"property "/cache/semantic" validation failed: "embedding_provider" is a required property"#.to_string()))]
    fn schema_cases(
        #[case] input: serde_json::Value,
        #[case] ok: bool,
        #[case] expected_error: Option<String>,
    ) {
        let evaluation = SCHEMA_VALIDATOR.evaluate(&input);
        assert_eq!(evaluation.flag().valid, ok, "unexpected evaluation result");
        if !ok {
            assert_eq!(
                format_evaluation_error(&evaluation),
                expected_error.unwrap(),
            );
        }
    }

    #[test]
    fn deserialize_route_preserves_strategy_default() {
        let r: super::Route = serde_json::from_value(json!({
            "name": "smart",
            "attempts": [{"model_name": "gpt-4o"}]
        }))
        .unwrap();
        assert_eq!(r.strategy, super::RouteStrategy::Fallback);
        assert_eq!(r.attempts.len(), 1);
    }

    #[test]
    fn retry_policy_default_retry_on_includes_common_transient_errors() {
        let policy = super::RouteRetryPolicy {
            max_attempts: None,
            retry_on: None,
        };
        let effective = policy.effective_retry_on();
        assert!(effective.contains(&"timeout".to_string()));
        assert!(effective.contains(&"network".to_string()));
        assert!(effective.contains(&"upstream_server_error".to_string()));
        assert!(effective.contains(&"rate_limited".to_string()));
        assert!(!effective.contains(&"bad_request".to_string()));
    }
}
