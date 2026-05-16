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
    collections::HashMap,
    sync::RwLock,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use sha2::{Digest, Sha256};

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

/// In-memory backend. Single-process correctness — fine for a single
/// gateway instance. Production clusters should swap in a Redis impl.
#[derive(Debug, Default)]
pub struct InMemoryCache {
    inner: RwLock<HashMap<String, CachedResponse>>,
}

impl InMemoryCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of currently-stored entries (including expired ones
    /// that haven't been swept yet). Useful for tests.
    pub fn len(&self) -> usize {
        self.inner.read().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl ResponseCache for InMemoryCache {
    async fn lookup(&self, key: &str) -> Option<CachedResponse> {
        let guard = self.inner.read().ok()?;
        let entry = guard.get(key)?;
        if entry.is_expired() {
            return None;
        }
        Some(entry.clone())
    }

    async fn store(&self, key: String, value: CachedResponse) {
        if let Ok(mut guard) = self.inner.write() {
            guard.insert(key, value);
        }
    }

    async fn purge_source(&self, source_id: &str) -> usize {
        let Ok(mut guard) = self.inner.write() else {
            return 0;
        };
        let before = guard.len();
        guard.retain(|_, v| v.source_id.as_deref() != Some(source_id));
        before - guard.len()
    }

    async fn purge_all(&self) -> usize {
        let Ok(mut guard) = self.inner.write() else {
            return 0;
        };
        let n = guard.len();
        guard.clear();
        n
    }
}

/// Build a cache key from an identifier (route/model name as supplied
/// by the caller) and the request body. The body is canonicalised
/// before hashing: ignored fields (per [`CacheKeyConfig::ignore_fields`])
/// are removed and the remaining JSON is hashed via SHA-256.
///
/// Stable across process restarts — useful for a future Redis backend.
pub fn build_cache_key(
    identifier: &str,
    body: &serde_json::Value,
    config: &CacheKeyConfig,
) -> String {
    let mut canon = body.clone();
    for path in &config.ignore_fields {
        strip_field(&mut canon, path);
    }
    let serialized = serde_json::to_string(&canon).unwrap_or_default();
    let mut hasher = Sha256::new();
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

/// Knobs that shape the cache key. Today we only support dropping
/// top-level fields (e.g. `"user"`, `"metadata"`). Deep JSON-path
/// support lands later as needed.
#[derive(Debug, Clone, Default)]
pub struct CacheKeyConfig {
    pub ignore_fields: Vec<String>,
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
            .store(
                "a".into(),
                cached(serde_json::json!({}), Some("route-1")),
            )
            .await;
        cache
            .store(
                "b".into(),
                cached(serde_json::json!({}), Some("route-2")),
            )
            .await;
        cache
            .store(
                "c".into(),
                cached(serde_json::json!({}), Some("route-1")),
            )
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
        let a = build_cache_key("smart-chat", &body("user", "hello"), &cfg);
        let b = build_cache_key("smart-chat", &body("user", "hello"), &cfg);
        assert_eq!(a, b);
    }

    #[test]
    fn keys_differ_on_message_content() {
        let cfg = CacheKeyConfig::default();
        let a = build_cache_key("smart-chat", &body("user", "hello"), &cfg);
        let b = build_cache_key("smart-chat", &body("user", "world"), &cfg);
        assert_ne!(a, b);
    }

    #[test]
    fn ignore_fields_strips_user_so_keys_match() {
        let cfg = CacheKeyConfig {
            ignore_fields: vec!["user".to_string()],
        };
        let alice = serde_json::json!({"messages":[], "user":"alice"});
        let bob = serde_json::json!({"messages":[], "user":"bob"});
        assert_eq!(
            build_cache_key("smart-chat", &alice, &cfg),
            build_cache_key("smart-chat", &bob, &cfg),
        );
    }

    #[test]
    fn keys_differ_per_identifier() {
        let cfg = CacheKeyConfig::default();
        let a = build_cache_key("route-a", &body("user", "x"), &cfg);
        let b = build_cache_key("route-b", &body("user", "x"), &cfg);
        assert_ne!(a, b);
    }
}
