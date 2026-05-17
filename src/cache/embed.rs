//! Internal-embed helper for the semantic cache.
//!
//! Wraps [`Gateway::embed_text`] with two cross-cutting concerns the
//! semantic cache hot path needs:
//!
//! 1. **Recursion guard.** A route whose `embedding_provider` is
//!    itself a semantically-cached route would otherwise infinite-loop
//!    — the embed call lands on a handler that, on miss, tries to
//!    embed, which hits the same handler, etc. A task-local depth
//!    counter detects re-entry and surfaces an `EmbedSkipped::Recursion`
//!    so the caller can fall through to the upstream cleanly.
//!
//! 2. **SLRU dedupe.** A thundering-herd of cache misses for the same
//!    request (the singleflight layer kicks in *after* the semantic
//!    step) would otherwise embed the same text N times. A small
//!    in-memory SLRU keyed by `sha256(provider:model:text)` caches
//!    the f32 vector for ~1000 most-recent texts.
//!
//! The SLRU is *not* a correctness layer — it's an embed-cost
//! optimisation. Eviction or process restart is fine; the next
//! request re-embeds. Lifetime is tied to a `SemanticRegistry`.
//!
//! Threading: `EmbedCache` is `Send + Sync` via `Mutex<...>`; the
//! lock window is the few microseconds it takes to push/pop a key
//! from a small deque. The semantic step is gated to one inflight
//! lookup per request anyway, so contention here is low.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use sha2::{Digest, Sha256};

/// Default capacity for the embed-vector SLRU. ~1000 entries × 1536
/// f32 = ~6 MiB. Configurable per-process; route-level
/// `max_index_size` is independent.
pub const DEFAULT_EMBED_CACHE_CAPACITY: usize = 1024;

/// Maximum recursion depth before we trip the guard. `1` means: a
/// request's semantic step may issue exactly one embed call; that
/// embed call's own handler chain must not recurse back into a
/// semantic step. A higher value would buy nothing — semantic on
/// embed-on-semantic is always a misconfiguration.
const MAX_DEPTH: u32 = 1;

tokio::task_local! {
    /// Per-task recursion depth. Set by [`with_guard`] for the
    /// duration of an outer embed call. Nested semantic steps
    /// observe a value `>= MAX_DEPTH` and bail with
    /// `EmbedSkipped::Recursion`.
    ///
    /// `task_local!` is preferred over `thread_local!` because
    /// tokio tasks can move across worker threads — a thread-local
    /// would leak state between unrelated tasks scheduled on the
    /// same worker.
    static EMBED_DEPTH: u32;
}

/// Outcome when the caller asks "should we embed this text right
/// now?" The caller treats every non-`Vector` variant as "skip the
/// semantic step, fall through to upstream as if disabled."
#[derive(Debug, Clone)]
pub enum EmbedAttempt {
    /// Got an embedding (either fresh or from the SLRU).
    Vector(Vec<f32>),
    /// The task is already inside an embed-text call — we'd recurse.
    /// Metric: `embed_failed{reason="recursion"}`.
    Skipped(EmbedSkipped),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedSkipped {
    /// Detected by the task-local depth guard.
    Recursion,
    /// Embed call timed out.
    Timeout,
    /// Upstream returned an error.
    UpstreamError,
}

/// Process-wide cache of `(provider, model, text) -> Vec<f32>`. SLRU
/// (Stochastic LRU — actually a simple insertion-order eviction here
/// since the semantic hot path doesn't benefit from frequency
/// tracking). On capacity overflow, oldest entry by insertion order
/// is dropped.
#[derive(Debug)]
pub struct EmbedCache {
    inner: Mutex<EmbedCacheInner>,
    capacity: usize,
}

#[derive(Debug, Default)]
struct EmbedCacheInner {
    map: HashMap<[u8; 32], Vec<f32>>,
    order: VecDeque<[u8; 32]>,
}

impl EmbedCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(EmbedCacheInner::default()),
            capacity: capacity.max(1),
        }
    }

    /// Capacity the cache was built with. Bounded to at least 1 so a
    /// zero-cap configuration doesn't degrade to always-miss without
    /// any signal.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.inner.lock().expect("embed cache poisoned").map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Lookup. Returns the cached vector on hit, `None` on miss.
    /// Does NOT promote the entry — insertion order is the eviction
    /// order. (Frequency-tracking would help if we had hot keys, but
    /// in practice every miss is a *new* canonical text.)
    pub fn lookup(&self, provider: &str, model: &str, text: &str) -> Option<Vec<f32>> {
        let key = hash_key(provider, model, text);
        self.inner
            .lock()
            .expect("embed cache poisoned")
            .map
            .get(&key)
            .cloned()
    }

    /// Insert. Evicts FIFO when at capacity. Re-inserting an existing
    /// key updates the vector but keeps the old insertion position
    /// (so a recently-updated entry can still be evicted "soon").
    /// That's deliberate — the value should be deterministic for a
    /// given `(provider, model, text)` triple so re-insertion only
    /// happens when the SLRU was raced; renewing the position would
    /// be redundant.
    pub fn insert(&self, provider: &str, model: &str, text: &str, embedding: Vec<f32>) {
        let key = hash_key(provider, model, text);
        let mut inner = self.inner.lock().expect("embed cache poisoned");
        // entry().or_insert pattern would re-promote; we explicitly
        // want re-insert to NOT promote. The two-step lookup-then-
        // insert is intentional. `clippy::map_entry` thinks it's a
        // suboptimal HashMap pattern — silenced so the no-promotion
        // contract stays readable.
        #[allow(clippy::map_entry)]
        if inner.map.contains_key(&key) {
            inner.map.insert(key, embedding);
            return;
        }
        if inner.map.len() >= self.capacity
            && let Some(oldest) = inner.order.pop_front()
        {
            inner.map.remove(&oldest);
        }
        inner.order.push_back(key);
        inner.map.insert(key, embedding);
    }

    /// Clear every entry. Mirrors `ResponseCache::purge_all` for the
    /// admin surface.
    pub fn clear(&self) {
        let mut inner = self.inner.lock().expect("embed cache poisoned");
        inner.map.clear();
        inner.order.clear();
    }
}

impl Default for EmbedCache {
    fn default() -> Self {
        Self::new(DEFAULT_EMBED_CACHE_CAPACITY)
    }
}

fn hash_key(provider: &str, model: &str, text: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(provider.as_bytes());
    h.update([0xff]);
    h.update(model.as_bytes());
    h.update([0xff]);
    h.update(text.as_bytes());
    h.finalize().into()
}

/// Run `inner` under the recursion guard. On entry, increments the
/// task-local depth; on exit (drop), restores it. Nested calls
/// observe the elevated depth via [`would_recurse`] and short-circuit
/// without making an embed call.
///
/// Returns the result of `inner` unchanged. The guard itself does
/// not produce `EmbedSkipped::Recursion` — that's the caller's
/// responsibility on the *nested* invocation, after observing
/// `would_recurse() == true`.
pub async fn with_guard<F, T>(inner: F) -> T
where
    F: std::future::Future<Output = T>,
{
    let next = EMBED_DEPTH.try_with(|d| *d + 1).unwrap_or(1);
    EMBED_DEPTH.scope(next, inner).await
}

/// Check whether the current task is already inside an embed call.
/// Returns `true` when a nested embed would recurse; the caller
/// should skip the semantic step and treat it as
/// [`EmbedSkipped::Recursion`] for metrics.
pub fn would_recurse() -> bool {
    EMBED_DEPTH.try_with(|d| *d >= MAX_DEPTH).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_basic_insert_and_lookup() {
        let c = EmbedCache::new(10);
        assert!(c.is_empty());
        c.insert("openai", "text-embedding-3-small", "hello", vec![1.0, 0.0]);
        let v = c
            .lookup("openai", "text-embedding-3-small", "hello")
            .unwrap();
        assert_eq!(v, vec![1.0, 0.0]);
    }

    #[test]
    fn cache_lookup_misses_on_different_triple() {
        let c = EmbedCache::new(10);
        c.insert("openai", "m", "t1", vec![1.0]);
        // Same text, different model.
        assert!(c.lookup("openai", "m2", "t1").is_none());
        // Same model, different text.
        assert!(c.lookup("openai", "m", "t2").is_none());
        // Same model + text, different provider.
        assert!(c.lookup("anthropic", "m", "t1").is_none());
    }

    #[test]
    fn cache_evicts_oldest_when_at_capacity() {
        let c = EmbedCache::new(3);
        for (i, t) in ["a", "b", "c", "d"].iter().enumerate() {
            c.insert("p", "m", t, vec![i as f32]);
        }
        // "a" was the oldest, should have been evicted.
        assert!(c.lookup("p", "m", "a").is_none());
        assert!(c.lookup("p", "m", "b").is_some());
        assert!(c.lookup("p", "m", "c").is_some());
        assert!(c.lookup("p", "m", "d").is_some());
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn cache_reinsert_does_not_promote() {
        // The contract: an existing key's eviction position is NOT
        // renewed on re-insert. Documented so future readers don't
        // confuse this with classic LRU.
        let c = EmbedCache::new(3);
        c.insert("p", "m", "a", vec![1.0]);
        c.insert("p", "m", "b", vec![2.0]);
        c.insert("p", "m", "c", vec![3.0]);
        // Re-insert "a" — value updates but position stays at front.
        c.insert("p", "m", "a", vec![99.0]);
        // Add "d" — "a" still evicted as the oldest.
        c.insert("p", "m", "d", vec![4.0]);
        assert!(c.lookup("p", "m", "a").is_none());
        assert!(c.lookup("p", "m", "d").is_some());
    }

    #[test]
    fn cache_clear_drops_everything() {
        let c = EmbedCache::new(10);
        c.insert("p", "m", "t", vec![1.0]);
        c.clear();
        assert!(c.is_empty());
        assert!(c.lookup("p", "m", "t").is_none());
    }

    #[test]
    fn cache_zero_capacity_clamps_to_one() {
        let c = EmbedCache::new(0);
        assert_eq!(c.capacity(), 1);
        c.insert("p", "m", "a", vec![1.0]);
        c.insert("p", "m", "b", vec![2.0]);
        assert_eq!(c.len(), 1);
        // "a" was evicted by "b".
        assert!(c.lookup("p", "m", "b").is_some());
    }

    #[test]
    fn hash_key_collision_resistant_against_concat() {
        // The `\xff` separator prevents (provider="ab", model="c")
        // colliding with (provider="a", model="bc"). Defensive
        // regression test in case someone simplifies the impl.
        let h1 = hash_key("ab", "c", "x");
        let h2 = hash_key("a", "bc", "x");
        assert_ne!(h1, h2);
    }

    #[tokio::test]
    async fn guard_blocks_recursive_embed() {
        // Outer call: depth = 1. Inner call (during outer) sees
        // depth >= MAX_DEPTH (=1) and short-circuits.
        let result = with_guard(async {
            // First level — we're inside; would_recurse() now true.
            assert!(would_recurse(), "outer scope should already trip guard");
            // Nested call: another level — also true.
            with_guard(async { would_recurse() }).await
        })
        .await;
        assert!(result, "nested scope must observe the guard");
    }

    #[tokio::test]
    async fn guard_does_not_leak_across_tasks() {
        // task_local! must NOT propagate across `tokio::spawn`'d
        // tasks — a freshly-spawned task sees the default
        // (would_recurse = false) even if the parent is inside a
        // guarded scope.
        let result = with_guard(async {
            // Parent task: guarded.
            assert!(would_recurse());
            let spawned = tokio::spawn(async { would_recurse() }).await.unwrap();
            spawned
        })
        .await;
        assert!(
            !result,
            "spawned task must NOT inherit the parent's guard state"
        );
    }

    #[tokio::test]
    async fn guard_unset_outside_scope() {
        // Sanity: no scope, no recursion flag.
        assert!(!would_recurse());
    }
}
