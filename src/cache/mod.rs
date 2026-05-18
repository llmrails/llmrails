//! Response cache.
//!
//! Today: in-process [`InMemoryCache`] with TTL. Same shape as a
//! Redis/ClickHouse cache will use later — implement [`ResponseCache`]
//! for the new backend and swap one line in `lib.rs`.
//!
//! Cache scope: per `(identifier, normalized request body hash)`.
//! `identifier` is the user-facing model/route name in the request
//! body — this is intentional so a Route with a fallback chain still
//! gets a single cache entry (the served response, whichever attempt
//! produced it).
//!
//! Streaming responses are **not** cached in v1. Replaying a stream
//! from a stored body requires per-adapter chunk-assembly logic; the
//! handler skips cache write for streaming responses and the lookup
//! is gated on `?stream` being absent. Documented limitation.

use std::{
    collections::{HashMap, VecDeque},
    sync::RwLock,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use sha2::{Digest, Sha256};

pub mod canonical;
pub mod embed;
pub mod semantic;
pub mod semantic_handler;
pub mod singleflight;

pub use canonical::{TRUNCATE_CHARS as SEMANTIC_TRUNCATE_CHARS, truncate as truncate_canonical};
pub use embed::{DEFAULT_EMBED_CACHE_CAPACITY, EmbedAttempt, EmbedCache, EmbedSkipped};
pub use semantic::{
    DimMismatch, Entry as SemanticEntry, LookupResult as SemanticLookup, Match as SemanticMatch,
    SemanticIndex, SemanticRegistry, cosine_similarity,
};
pub use semantic_handler::{
    SemanticAttempt, record_store as record_semantic_store, try_lookup as try_semantic_lookup,
};

/// Record a cache lookup outcome on the central counter. `result` is
/// a stable `&'static str` so cardinality is bounded to the set of
/// constants defined here:
/// * `"hit"` — cache had the entry and it was served back to the client.
/// * `"miss"` — cache key was present in the request path but produced
///   no usable hit (key absent, expired, or hit found but streaming
///   adapter couldn't replay).
/// * `"skip"` — route had no cache config, so no lookup ran at all.
pub fn record_lookup(result: &'static str) {
    metrics::counter!("llmrails_cache_lookup_total", "result" => result).increment(1);
}

pub const CACHE_RESULT_HIT: &str = "hit";
pub const CACHE_RESULT_MISS: &str = "miss";
pub const CACHE_RESULT_SKIP: &str = "skip";

use crate::gateway::types::common::Usage;

/// One SSE frame captured from a successful streamed upstream
/// response, preserved verbatim so a future streaming cache hit can
/// be replayed byte-for-byte without per-adapter reconstruction.
#[derive(Debug, Clone)]
pub struct CachedSseFrame {
    /// SSE `data:` payload as emitted by the original stream — already
    /// the adapter's serialised chunk JSON.
    pub data: String,
    /// SSE `event:` type, if the adapter assigned one (Anthropic /
    /// Responses do; chat completions don't).
    pub event: Option<String>,
}

/// A binary response body captured from an endpoint that returns
/// raw bytes (today: only `POST /v1/audio/speech`). On a cache hit
/// the handler echoes these bytes back with the matching
/// `Content-Type`, so the cached response is wire-identical to the
/// live upstream reply.
#[derive(Debug, Clone)]
pub struct CachedBinaryBody {
    pub content_type: String,
    pub bytes: bytes::Bytes,
}

#[derive(Debug, Clone)]
pub struct CachedResponse {
    pub body: serde_json::Value,
    pub usage: Usage,
    pub stored_at: Instant,
    pub ttl: Duration,
    /// Resource id of the route or model that produced this response.
    /// Used for purge-by-route.
    pub source_id: Option<String>,
    /// Pre-encoded SSE frames captured from a streaming upstream, in
    /// original order. When `Some`, a streaming cache hit replays
    /// these directly instead of asking the adapter to reconstruct a
    /// chunk sequence from `body`. `None` for entries captured from a
    /// non-streamed upstream — the read path then either serves
    /// `body` directly (non-streaming request) or asks the adapter to
    /// derive chunks via `FormatHandlerAdapter::replay_cached_chunks`
    /// (streaming request, legacy path).
    pub stream_frames: Option<Vec<CachedSseFrame>>,
    /// Raw binary response body captured from a binary-out endpoint
    /// (today: text-to-speech). When `Some`, a cache hit replies with
    /// these bytes + the carried `Content-Type` verbatim. `None` for
    /// JSON / streaming entries — `body` / `stream_frames` already
    /// cover those.
    pub bytes_body: Option<CachedBinaryBody>,
}

impl CachedResponse {
    pub fn is_expired(&self) -> bool {
        self.stored_at.elapsed() >= self.ttl
    }
}

/// Trait every cache backend implements. Async so a Redis impl can
/// `await` network I/O; the in-process default is sync-fast.
#[async_trait]
pub trait ResponseCache: Send + Sync {
    async fn lookup(&self, key: &str) -> Option<CachedResponse>;
    async fn store(&self, key: String, value: CachedResponse);
    /// Drop entries whose `source_id` matches. Returns count purged.
    async fn purge_source(&self, source_id: &str) -> usize;
    async fn purge_all(&self) -> usize;
}

/// Caps on the in-memory cache. `None` on either field disables that
/// gate. Defaults aim for "operate cleanly on a 1-pod gateway with
/// ~16 GiB of RAM":
/// * 10_000 entries — comfortably above typical hit-set sizes
/// * 1 GiB total bytes — bounds worst-case memory under attack /
///   prompt-spray scenarios. Streamed responses (multi-MB) and
///   speech bytes (≤5 MiB each per F3 cap) all fit comfortably.
#[derive(Debug, Clone, Copy)]
pub struct CacheLimits {
    pub max_entries: Option<usize>,
    pub max_total_bytes: Option<u64>,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            max_entries: Some(10_000),
            max_total_bytes: Some(1024 * 1024 * 1024),
        }
    }
}

/// Rough byte-cost estimate for a single cache entry. Counts the
/// key, the JSON body (serialized length, upper-bound for `Value`
/// memory), captured SSE frames, and the binary body. Skips the
/// fixed-size scalar fields (`stored_at`, `ttl`, `usage`) — those
/// are < 64 B per entry and noise vs. the variable-size fields.
fn entry_bytes(key: &str, value: &CachedResponse) -> u64 {
    let mut n = key.len() as u64;
    n += value.body.to_string().len() as u64;
    if let Some(sid) = &value.source_id {
        n += sid.len() as u64;
    }
    if let Some(frames) = &value.stream_frames {
        for f in frames {
            n += f.data.len() as u64;
            if let Some(e) = &f.event {
                n += e.len() as u64;
            }
        }
    }
    if let Some(b) = &value.bytes_body {
        n += b.content_type.len() as u64;
        n += b.bytes.len() as u64;
    }
    n
}

#[derive(Debug, Default)]
struct InMemoryCacheInner {
    entries: HashMap<String, CachedResponse>,
    /// Insertion order, for FIFO eviction. On re-store of an existing
    /// key, the old key position is removed and a fresh one pushed
    /// onto the back — so updates "renew" the entry.
    order: VecDeque<String>,
    total_bytes: u64,
}

/// In-memory backend. Single-process correctness — fine for a single
/// gateway instance. Production clusters should swap in a Redis impl.
#[derive(Debug)]
pub struct InMemoryCache {
    inner: RwLock<InMemoryCacheInner>,
    limits: CacheLimits,
}

impl Default for InMemoryCache {
    fn default() -> Self {
        Self::with_limits(CacheLimits::default())
    }
}

impl InMemoryCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_limits(limits: CacheLimits) -> Self {
        Self {
            inner: RwLock::new(InMemoryCacheInner::default()),
            limits,
        }
    }

    /// Number of currently-stored entries (including expired ones
    /// that haven't been swept yet). Useful for tests.
    pub fn len(&self) -> usize {
        self.inner.read().map(|m| m.entries.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Total tracked bytes across all entries. Test / introspection only.
    pub fn total_bytes(&self) -> u64 {
        self.inner.read().map(|m| m.total_bytes).unwrap_or(0)
    }
}

impl InMemoryCacheInner {
    fn evict_until_under(&mut self, limits: &CacheLimits) {
        loop {
            let over_count = limits.max_entries.is_some_and(|m| self.entries.len() > m);
            let over_bytes = limits.max_total_bytes.is_some_and(|m| self.total_bytes > m);
            if !over_count && !over_bytes {
                break;
            }
            let Some(victim) = self.order.pop_front() else {
                break;
            };
            if let Some(v) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(entry_bytes(&victim, &v));
                let reason = if over_bytes { "bytes" } else { "entries" };
                metrics::counter!(
                    "llmrails_cache_evictions_total",
                    "reason" => reason
                )
                .increment(1);
            }
        }
    }
}

#[async_trait]
impl ResponseCache for InMemoryCache {
    async fn lookup(&self, key: &str) -> Option<CachedResponse> {
        let guard = self.inner.read().ok()?;
        let entry = guard.entries.get(key)?;
        if entry.is_expired() {
            return None;
        }
        Some(entry.clone())
    }

    async fn store(&self, key: String, value: CachedResponse) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        let new_bytes = entry_bytes(&key, &value);
        // Re-store of an existing key: subtract old size first and
        // strip the prior order entry so the renewed entry lives at
        // the FIFO tail.
        if let Some(old) = guard.entries.remove(&key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(entry_bytes(&key, &old));
            if let Some(pos) = guard.order.iter().position(|k| k == &key) {
                guard.order.remove(pos);
            }
        }
        guard.entries.insert(key.clone(), value);
        guard.order.push_back(key);
        guard.total_bytes = guard.total_bytes.saturating_add(new_bytes);
        let limits = self.limits;
        guard.evict_until_under(&limits);
    }

    async fn purge_source(&self, source_id: &str) -> usize {
        let Ok(mut guard) = self.inner.write() else {
            return 0;
        };
        let to_remove: Vec<String> = guard
            .entries
            .iter()
            .filter(|(_, v)| v.source_id.as_deref() == Some(source_id))
            .map(|(k, _)| k.clone())
            .collect();
        let mut purged = 0;
        for key in &to_remove {
            if let Some(v) = guard.entries.remove(key) {
                guard.total_bytes = guard.total_bytes.saturating_sub(entry_bytes(key, &v));
                purged += 1;
            }
        }
        guard.order.retain(|k| !to_remove.iter().any(|r| r == k));
        purged
    }

    async fn purge_all(&self) -> usize {
        let Ok(mut guard) = self.inner.write() else {
            return 0;
        };
        let n = guard.entries.len();
        guard.entries.clear();
        guard.order.clear();
        guard.total_bytes = 0;
        n
    }
}

/// Build a cache key from an identifier (route/model name as supplied
/// by the caller) and the request body. The body is canonicalised
/// before hashing: ignored fields (per [`CacheKeyConfig::ignore_fields`])
/// are removed and the remaining JSON is hashed via SHA-256.
///
/// When `config.scope` is [`CacheKeyScope::PerApiKey`] and
/// `principal_key_id` is `Some`, the principal's api-key resource id
/// is folded into the hash so two callers asking the same question on
/// the same route never share a cache entry. When the scope is
/// [`CacheKeyScope::Global`], the principal is ignored — useful for
/// single-tenant deployments where the api key is a deployment
/// credential, not a tenant identity.
///
/// Stable across process restarts — useful for a future Redis backend.
pub fn build_cache_key(
    identifier: &str,
    body: &serde_json::Value,
    config: &CacheKeyConfig,
    principal_key_id: Option<&str>,
) -> String {
    let mut canon = body.clone();
    for path in &config.ignore_fields {
        strip_field(&mut canon, path);
    }
    let serialized = serde_json::to_string(&canon).unwrap_or_default();
    let mut hasher = Sha256::new();
    // Domain-separate the principal section from the identifier
    // section so a maliciously-chosen identifier can't collide with a
    // principal id.
    if matches!(config.scope, CacheKeyScope::PerApiKey)
        && let Some(key_id) = principal_key_id
    {
        hasher.update(b"k:");
        hasher.update(key_id.as_bytes());
        hasher.update([0xff]);
    }
    hasher.update(identifier.as_bytes());
    hasher.update([0xff]);
    hasher.update(serialized.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(2 + identifier.len() + 1 + 64);
    hex.push_str("v1:");
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// Scope of the cache key namespace. Mirrors
/// [`crate::config::entities::routes::CacheScope`] but lives here so
/// the cache layer doesn't depend on the config-entity crate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CacheKeyScope {
    /// Per-api-key isolation. Each principal gets its own namespace.
    #[default]
    PerApiKey,
    /// Shared namespace across all principals.
    Global,
}

/// Knobs that shape the cache key. Today we support dropping
/// top-level fields (e.g. `"user"`, `"metadata"`) and switching the
/// namespace [`CacheKeyScope`]. Deep JSON-path support lands later as
/// needed.
#[derive(Debug, Clone, Default)]
pub struct CacheKeyConfig {
    pub ignore_fields: Vec<String>,
    pub scope: CacheKeyScope,
}

fn strip_field(value: &mut serde_json::Value, field: &str) {
    if let serde_json::Value::Object(map) = value {
        map.remove(field);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(role: &str, content: &str) -> serde_json::Value {
        serde_json::json!({
            "model": "gpt-4o",
            "messages": [{"role": role, "content": content}],
            "user": "alice"
        })
    }

    fn cached(body: serde_json::Value, source: Option<&str>) -> CachedResponse {
        CachedResponse {
            body,
            usage: Usage::default(),
            stored_at: Instant::now(),
            ttl: Duration::from_secs(60),
            source_id: source.map(|s| s.to_string()),
            stream_frames: None,
            bytes_body: None,
        }
    }

    #[tokio::test]
    async fn lookup_then_store_round_trip() {
        let cache = InMemoryCache::new();
        let key = "k1".to_string();
        assert!(cache.lookup(&key).await.is_none());
        cache
            .store(
                key.clone(),
                cached(serde_json::json!({"answer": 42}), Some("route-1")),
            )
            .await;
        let got = cache.lookup(&key).await.expect("should hit");
        assert_eq!(got.body["answer"], 42);
        assert_eq!(got.source_id.as_deref(), Some("route-1"));
    }

    #[tokio::test]
    async fn stream_frames_round_trip_through_cache() {
        let cache = InMemoryCache::new();
        let key = "k-stream".to_string();
        let frames = vec![
            CachedSseFrame {
                data: r#"{"choices":[{"delta":{"content":"hi"}}]}"#.into(),
                event: None,
            },
            CachedSseFrame {
                data: r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#.into(),
                event: Some("message_delta".into()),
            },
        ];
        cache
            .store(
                key.clone(),
                CachedResponse {
                    body: serde_json::Value::Null,
                    usage: Usage::default(),
                    stored_at: Instant::now(),
                    ttl: Duration::from_secs(60),
                    source_id: Some("route-stream".into()),
                    stream_frames: Some(frames.clone()),
                    bytes_body: None,
                },
            )
            .await;

        let got = cache.lookup(&key).await.expect("stream entry should hit");
        let got_frames = got
            .stream_frames
            .as_ref()
            .expect("entry was stored with stream_frames");
        assert_eq!(got_frames.len(), 2);
        assert_eq!(got_frames[0].data, frames[0].data);
        assert_eq!(got_frames[0].event, None);
        assert_eq!(got_frames[1].event.as_deref(), Some("message_delta"));
        // Non-stream-captured entries keep `stream_frames = None` so
        // the read path can distinguish them.
        assert!(got.body.is_null());
    }

    #[tokio::test]
    async fn binary_body_round_trips_through_cache() {
        let cache = InMemoryCache::new();
        let key = "k-binary".to_string();
        let payload = bytes::Bytes::from_static(b"OggS\x00\x01\x02\x03");
        cache
            .store(
                key.clone(),
                CachedResponse {
                    body: serde_json::Value::Null,
                    usage: Usage::default(),
                    stored_at: Instant::now(),
                    ttl: Duration::from_secs(60),
                    source_id: Some("route-tts".into()),
                    stream_frames: None,
                    bytes_body: Some(CachedBinaryBody {
                        content_type: "audio/ogg".into(),
                        bytes: payload.clone(),
                    }),
                },
            )
            .await;

        let got = cache.lookup(&key).await.expect("binary entry should hit");
        let binary = got
            .bytes_body
            .as_ref()
            .expect("entry was stored with bytes_body");
        assert_eq!(binary.content_type, "audio/ogg");
        assert_eq!(&binary.bytes[..], &payload[..]);
        // The other body fields stay neutral so a JSON read path
        // would distinguish this from a non-binary entry.
        assert!(got.body.is_null());
        assert!(got.stream_frames.is_none());
    }

    #[tokio::test]
    async fn expired_entries_return_none() {
        let cache = InMemoryCache::new();
        let key = "expired".to_string();
        cache
            .store(
                key.clone(),
                CachedResponse {
                    body: serde_json::json!({}),
                    usage: Usage::default(),
                    stored_at: Instant::now()
                        .checked_sub(Duration::from_secs(120))
                        .expect("epoch arithmetic"),
                    ttl: Duration::from_secs(60),
                    source_id: None,
                    stream_frames: None,
                    bytes_body: None,
                },
            )
            .await;
        assert!(
            cache.lookup(&key).await.is_none(),
            "expired entry must not be returned",
        );
    }

    #[tokio::test]
    async fn purge_source_only_affects_matching_entries() {
        let cache = InMemoryCache::new();
        cache
            .store("a".into(), cached(serde_json::json!({}), Some("route-1")))
            .await;
        cache
            .store("b".into(), cached(serde_json::json!({}), Some("route-2")))
            .await;
        cache
            .store("c".into(), cached(serde_json::json!({}), Some("route-1")))
            .await;
        let purged = cache.purge_source("route-1").await;
        assert_eq!(purged, 2);
        assert_eq!(cache.len(), 1);
        assert!(cache.lookup("b").await.is_some());
    }

    #[tokio::test]
    async fn purge_all_drops_everything() {
        let cache = InMemoryCache::new();
        cache
            .store("a".into(), cached(serde_json::json!({}), None))
            .await;
        cache
            .store("b".into(), cached(serde_json::json!({}), None))
            .await;
        let purged = cache.purge_all().await;
        assert_eq!(purged, 2);
        assert!(cache.is_empty());
    }

    #[test]
    fn keys_are_stable_for_equivalent_bodies() {
        let cfg = CacheKeyConfig::default();
        let a = build_cache_key("smart-chat", &body("user", "hello"), &cfg, Some("k1"));
        let b = build_cache_key("smart-chat", &body("user", "hello"), &cfg, Some("k1"));
        assert_eq!(a, b);
    }

    #[test]
    fn keys_differ_on_message_content() {
        let cfg = CacheKeyConfig::default();
        let a = build_cache_key("smart-chat", &body("user", "hello"), &cfg, Some("k1"));
        let b = build_cache_key("smart-chat", &body("user", "world"), &cfg, Some("k1"));
        assert_ne!(a, b);
    }

    #[test]
    fn ignore_fields_strips_user_so_keys_match() {
        let cfg = CacheKeyConfig {
            ignore_fields: vec!["user".to_string()],
            scope: CacheKeyScope::Global,
        };
        let alice = serde_json::json!({"messages":[], "user":"alice"});
        let bob = serde_json::json!({"messages":[], "user":"bob"});
        // Scope=Global plus ignore_fields stripping the body-level
        // `user` field — both should collide cleanly.
        assert_eq!(
            build_cache_key("smart-chat", &alice, &cfg, None),
            build_cache_key("smart-chat", &bob, &cfg, None),
        );
    }

    #[test]
    fn keys_differ_per_identifier() {
        let cfg = CacheKeyConfig::default();
        let a = build_cache_key("route-a", &body("user", "x"), &cfg, Some("k1"));
        let b = build_cache_key("route-b", &body("user", "x"), &cfg, Some("k1"));
        assert_ne!(a, b);
    }

    #[test]
    fn per_api_key_scope_isolates_tenants() {
        // Two different principals sending byte-identical requests
        // against the same route must observe independent cache
        // entries — this is the headline security guarantee.
        let cfg = CacheKeyConfig::default(); // default scope = PerApiKey
        let body = body("user", "summarise my private doc");
        let alice = build_cache_key("smart-chat", &body, &cfg, Some("apikey-alice"));
        let bob = build_cache_key("smart-chat", &body, &cfg, Some("apikey-bob"));
        assert_ne!(
            alice, bob,
            "per-api-key scope must produce distinct keys for different principals"
        );
    }

    #[test]
    fn per_api_key_scope_stable_within_principal() {
        let cfg = CacheKeyConfig::default();
        let body = body("user", "hi");
        let first = build_cache_key("smart-chat", &body, &cfg, Some("apikey-alice"));
        let second = build_cache_key("smart-chat", &body, &cfg, Some("apikey-alice"));
        assert_eq!(first, second);
    }

    #[test]
    fn global_scope_ignores_principal() {
        // Single-tenant operators opt into Global to recover
        // cross-key hits.
        let cfg = CacheKeyConfig {
            ignore_fields: Vec::new(),
            scope: CacheKeyScope::Global,
        };
        let body = body("user", "hi");
        let alice = build_cache_key("smart-chat", &body, &cfg, Some("apikey-alice"));
        let bob = build_cache_key("smart-chat", &body, &cfg, Some("apikey-bob"));
        let nobody = build_cache_key("smart-chat", &body, &cfg, None);
        assert_eq!(alice, bob, "global scope must collide across principals");
        assert_eq!(alice, nobody, "global scope must ignore principal=None too");
    }

    #[test]
    fn per_api_key_scope_with_none_principal_falls_through_to_no_key_namespace() {
        // If the caller couldn't extract a principal id (defence-in-
        // depth: should never happen on authenticated paths), the
        // cache key shouldn't crash. It just builds a global-shaped
        // key. Documented behavior so callers can rely on it.
        let cfg = CacheKeyConfig::default();
        let body = body("user", "hi");
        let with_none = build_cache_key("smart-chat", &body, &cfg, None);
        let global_cfg = CacheKeyConfig {
            ignore_fields: Vec::new(),
            scope: CacheKeyScope::Global,
        };
        let global = build_cache_key("smart-chat", &body, &global_cfg, None);
        assert_eq!(with_none, global);
    }

    #[tokio::test]
    async fn fifo_evicts_oldest_when_entry_cap_hit() {
        let cache = InMemoryCache::with_limits(CacheLimits {
            max_entries: Some(2),
            max_total_bytes: None,
        });
        cache
            .store("a".into(), cached(serde_json::json!({"v": 1}), None))
            .await;
        cache
            .store("b".into(), cached(serde_json::json!({"v": 2}), None))
            .await;
        cache
            .store("c".into(), cached(serde_json::json!({"v": 3}), None))
            .await;
        assert_eq!(cache.len(), 2);
        // Oldest entry (a) is gone; b and c survive.
        assert!(cache.lookup("a").await.is_none());
        assert!(cache.lookup("b").await.is_some());
        assert!(cache.lookup("c").await.is_some());
    }

    #[tokio::test]
    async fn fifo_evicts_oldest_when_byte_cap_hit() {
        let cache = InMemoryCache::with_limits(CacheLimits {
            max_entries: None,
            max_total_bytes: Some(2500),
        });
        // Each chunky ~ 1200 B (1200 "x"s + JSON framing).
        let chunky = |label: &str| serde_json::json!({ "payload": format!("{}{}", label, "x".repeat(1200)) });
        cache.store("a".into(), cached(chunky("A"), None)).await;
        cache.store("b".into(), cached(chunky("B"), None)).await;
        // Storing `c` (a third ~1200 B entry) pushes total over
        // 2500 B → oldest (a) is evicted until we're back under cap.
        cache.store("c".into(), cached(chunky("C"), None)).await;
        assert!(cache.lookup("a").await.is_none(), "oldest entry evicted");
        assert!(cache.lookup("b").await.is_some());
        assert!(cache.lookup("c").await.is_some());
        assert!(cache.total_bytes() <= 2500);
    }

    #[tokio::test]
    async fn entry_larger_than_byte_cap_is_not_cached() {
        // Edge case: a single entry whose size alone exceeds the cap.
        // The store succeeds (cache::store doesn't return a result)
        // but eviction immediately drops the just-written entry to
        // stay under the limit — predictable, no oversized entries
        // linger.
        let cache = InMemoryCache::with_limits(CacheLimits {
            max_entries: None,
            max_total_bytes: Some(100),
        });
        let big = serde_json::json!({"payload": "x".repeat(500)});
        cache.store("a".into(), cached(big, None)).await;
        assert!(
            cache.lookup("a").await.is_none(),
            "oversize entry shouldn't linger"
        );
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.total_bytes(), 0);
    }

    #[tokio::test]
    async fn store_renews_existing_key_position_in_fifo() {
        let cache = InMemoryCache::with_limits(CacheLimits {
            max_entries: Some(2),
            max_total_bytes: None,
        });
        cache
            .store("a".into(), cached(serde_json::json!({"v": 1}), None))
            .await;
        cache
            .store("b".into(), cached(serde_json::json!({"v": 2}), None))
            .await;
        // Re-storing `a` moves it to the tail; the next store should
        // evict `b` (now the oldest), not `a`.
        cache
            .store("a".into(), cached(serde_json::json!({"v": 99}), None))
            .await;
        cache
            .store("c".into(), cached(serde_json::json!({"v": 3}), None))
            .await;
        assert!(
            cache.lookup("a").await.is_some(),
            "renewed entry should survive"
        );
        assert!(
            cache.lookup("b").await.is_none(),
            "stale entry should be evicted"
        );
        assert!(cache.lookup("c").await.is_some());
    }

    #[tokio::test]
    async fn purge_source_releases_tracked_bytes() {
        let cache = InMemoryCache::new();
        cache
            .store(
                "a".into(),
                cached(serde_json::json!({"v": 1}), Some("route-x")),
            )
            .await;
        cache
            .store(
                "b".into(),
                cached(serde_json::json!({"v": 2}), Some("route-y")),
            )
            .await;
        let before = cache.total_bytes();
        let purged = cache.purge_source("route-x").await;
        assert_eq!(purged, 1);
        assert!(cache.total_bytes() < before);
        assert_eq!(cache.len(), 1);
    }
}
