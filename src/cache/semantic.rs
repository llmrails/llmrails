//! Semantic cache index — Phase 1 of Tier 4 Item 2.
//!
//! On a response-cache miss, the handler optionally embeds the
//! canonical request text and asks this index for a nearest neighbour
//! above a route-configured similarity threshold. If a match is
//! found, the matched cache key looks up the existing `CachedResponse`
//! and the handler returns it without an upstream call.
//!
//! Phase 1 scope (this file):
//! * In-memory linear-scan index, capped at `max_index_size` entries.
//! * Cosine similarity over f32 vectors.
//! * Per-principal-key filter so multi-tenant deployments don't leak
//!   cached responses across api keys.
//! * FIFO eviction when the cap is hit.
//!
//! Out of scope (deferred to Phase 2):
//! * ANN/HNSW for indexes that outgrow linear scan.
//! * Disk persistence — index is rebuilt per process incarnation.
//! * Operator-opt-in `Global` scope.
//!
//! Threading: `SemanticIndex` is a parking-lot-style `RwLock` around a
//! `Vec<Entry>`. Reads (the lookup hot path) take the shared lock;
//! writes (append, evict) take the exclusive lock. Index size cap is
//! small enough (5K default) that a linear scan under the read lock
//! is sub-millisecond at 1536-dim f32.

use std::sync::{Arc, RwLock};

use dashmap::DashMap;

/// One indexed (embedding, cache-key) pair.
///
/// `embedding` is stored verbatim — no normalisation up-front because
/// embeddings from production providers (OpenAI `text-embedding-3-*`,
/// Cohere v3, etc.) are already L2-normalised, so cosine reduces to
/// a dot product. We normalise on the fly if the caller asks; see
/// `SemanticIndex::lookup_with_normalisation`.
#[derive(Debug, Clone)]
pub struct Entry {
    pub embedding: Vec<f32>,
    pub cache_key: String,
    pub principal_key_id: Option<String>,
}

/// In-memory semantic index for one route. Cheap to construct;
/// expected lifetime is the process.
#[derive(Debug)]
pub struct SemanticIndex {
    inner: RwLock<Inner>,
    max_entries: usize,
    /// Vector dimension this index was first written with. Used to
    /// reject mismatched embeddings instead of silently scanning past
    /// a dimensionally-incompatible entry. Set lazily on first append.
    dim: RwLock<Option<usize>>,
}

#[derive(Debug, Default)]
struct Inner {
    /// FIFO ordering. Oldest at index 0; new entries pushed to back.
    /// On eviction the front is popped.
    entries: Vec<Entry>,
}

/// Result of a successful lookup. Carries the matched key and the
/// observed similarity score so the handler can stamp the response
/// with `x-llmrails-cache-similarity` for debuggability.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub cache_key: String,
    pub similarity: f32,
}

impl SemanticIndex {
    /// Build an empty index sized for at most `max_entries` rows.
    /// `max_entries` is clamped to at least 1 — a zero-cap index is
    /// always-miss and would be a silent footgun.
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: RwLock::new(Inner::default()),
            max_entries: max_entries.max(1),
            dim: RwLock::new(None),
        }
    }

    /// Total entries in the index (across all principals).
    pub fn len(&self) -> usize {
        self.inner
            .read()
            .expect("semantic index poisoned")
            .entries
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Dimension this index was first populated with. `None` until
    /// the first append. Useful for debug surfaces.
    pub fn dim(&self) -> Option<usize> {
        *self.dim.read().expect("semantic index dim poisoned")
    }

    /// Append a new entry. If the index is at its cap, evict the
    /// oldest entry FIFO. If the embedding dimension doesn't match
    /// what's already in the index, the append is rejected — a
    /// route's embedding model is expected to be stable across the
    /// process lifetime; a dim mismatch indicates a configuration
    /// change that would silently degrade hit quality otherwise.
    pub fn append(&self, entry: Entry) -> Result<(), DimMismatch> {
        let new_dim = entry.embedding.len();
        // Lock dim first so an interleaving lookup doesn't see a
        // dim-mismatch entry race.
        {
            let mut dim_slot = self.dim.write().expect("semantic index dim poisoned");
            match *dim_slot {
                Some(existing) if existing != new_dim => {
                    return Err(DimMismatch {
                        existing,
                        observed: new_dim,
                    });
                }
                Some(_) => {}
                None => *dim_slot = Some(new_dim),
            }
        }
        let mut inner = self.inner.write().expect("semantic index poisoned");
        if inner.entries.len() >= self.max_entries {
            // FIFO eviction — `remove(0)` is O(n) but n is bounded by
            // `max_entries` (5K default) and eviction is rare (only
            // when the cap is hit). Acceptable.
            inner.entries.remove(0);
        }
        inner.entries.push(entry);
        Ok(())
    }

    /// Remove every entry whose cache_key matches. Used when the
    /// underlying `InMemoryCache` evicts an entry — we sync the
    /// semantic index so we don't return matches that no longer have
    /// a backing value.
    pub fn forget_key(&self, cache_key: &str) -> usize {
        let mut inner = self.inner.write().expect("semantic index poisoned");
        let before = inner.entries.len();
        inner.entries.retain(|e| e.cache_key != cache_key);
        before - inner.entries.len()
    }

    /// Drop every entry. Mirrors `ResponseCache::purge_all`.
    pub fn clear(&self) {
        let mut inner = self.inner.write().expect("semantic index poisoned");
        inner.entries.clear();
    }

    /// Scan for the highest-similarity entry whose
    /// `principal_key_id` matches `principal_key_id`. Returns the
    /// match only if its similarity >= `threshold`. Always returns
    /// the *top* candidate's score (or `None` when the principal
    /// filter excludes everything) so the caller can emit the
    /// similarity-distribution histogram even on a miss.
    ///
    /// When `principal_key_id` is `None`, *only* entries whose stored
    /// `principal_key_id` is also `None` match. This matches the
    /// Tier-3 CacheScope::PerApiKey rule: an unauthenticated request
    /// (no principal) sees a separate namespace from any
    /// authenticated key.
    pub fn lookup(
        &self,
        query: &[f32],
        principal_key_id: Option<&str>,
        threshold: f32,
    ) -> LookupResult {
        // Reject dim mismatch at the boundary — a query of the wrong
        // dim against existing entries is meaningless cosine math.
        if let Some(expected) = *self.dim.read().expect("semantic index dim poisoned")
            && !query.is_empty()
            && query.len() != expected
        {
            return LookupResult::DimMismatch {
                expected,
                observed: query.len(),
            };
        }
        if query.is_empty() {
            return LookupResult::Empty;
        }
        let inner = self.inner.read().expect("semantic index poisoned");
        let mut best: Option<(f32, &Entry)> = None;
        for entry in &inner.entries {
            if entry.principal_key_id.as_deref() != principal_key_id {
                continue;
            }
            let sim = cosine_similarity(query, &entry.embedding);
            match best {
                Some((b, _)) if sim <= b => {}
                _ => best = Some((sim, entry)),
            }
        }
        match best {
            None => LookupResult::Empty,
            Some((score, _)) if score < threshold => {
                LookupResult::BelowThreshold { top_score: score }
            }
            Some((score, entry)) => LookupResult::Hit(Match {
                cache_key: entry.cache_key.clone(),
                similarity: score,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("semantic index dim mismatch: existing={existing}, observed={observed}")]
pub struct DimMismatch {
    pub existing: usize,
    pub observed: usize,
}

/// Outcome of a `lookup` call. The `BelowThreshold` and `DimMismatch`
/// variants carry diagnostic data so the caller can emit accurate
/// metrics on the miss path.
#[derive(Debug, Clone, PartialEq)]
pub enum LookupResult {
    Hit(Match),
    BelowThreshold {
        top_score: f32,
    },
    /// No entries for this principal — query never scanned.
    Empty,
    /// Query dim doesn't match index dim. Treat as `embed_failed`
    /// for metrics purposes; usually indicates a model misconfiguration.
    DimMismatch {
        expected: usize,
        observed: usize,
    },
}

/// Per-route registry of `SemanticIndex` instances. Lookup paths
/// hit this first; the registry creates the per-route index lazily
/// on first append. Concurrent reads + writes are safe via
/// `DashMap` — the same lock-free shape the cache/singleflight
/// layers already use.
///
/// Why per-route? Each opt-in route has its own embedding model
/// (different dim, different similarity geometry) and its own
/// threshold + cap. A noisy route should not be able to evict
/// another's entries.
///
/// The registry also owns the process-wide [`super::EmbedCache`] so
/// the format handler can reach it through a single `state.semantic()`
/// hop. One cache across all routes is correct: keys include the
/// `(provider, model, text)` triple, so cross-route collisions are
/// impossible by construction.
#[derive(Debug)]
pub struct SemanticRegistry {
    routes: DashMap<String, Arc<SemanticIndex>>,
    embed_cache: Arc<super::EmbedCache>,
}

impl Default for SemanticRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SemanticRegistry {
    pub fn new() -> Self {
        Self {
            routes: DashMap::new(),
            embed_cache: Arc::new(super::EmbedCache::default()),
        }
    }

    /// Build with a custom `EmbedCache` capacity. Tests use a small
    /// value to exercise eviction; production uses the default.
    pub fn with_embed_cache_capacity(capacity: usize) -> Self {
        Self {
            routes: DashMap::new(),
            embed_cache: Arc::new(super::EmbedCache::new(capacity)),
        }
    }

    /// Access the process-wide embed cache. Cheap to clone.
    pub fn embed_cache(&self) -> &Arc<super::EmbedCache> {
        &self.embed_cache
    }

    /// Get or create the index for `route_id` with `max_entries`
    /// cap. The cap is honoured on initial creation; subsequent
    /// calls return the existing index regardless of the requested
    /// cap (a hot-reload of `max_index_size` is handled by a
    /// `drop_route` + lazy recreate).
    pub fn get_or_create(&self, route_id: &str, max_entries: usize) -> Arc<SemanticIndex> {
        if let Some(existing) = self.routes.get(route_id) {
            return existing.clone();
        }
        self.routes
            .entry(route_id.to_string())
            .or_insert_with(|| Arc::new(SemanticIndex::new(max_entries)))
            .clone()
    }

    /// Lookup the index for `route_id` without creating it. Returns
    /// `None` when the route hasn't been touched yet — the handler
    /// treats that as a clean miss without paying the embed cost.
    pub fn get(&self, route_id: &str) -> Option<Arc<SemanticIndex>> {
        self.routes.get(route_id).map(|e| e.clone())
    }

    /// Drop the index for `route_id`. Used on route config
    /// hot-reload when the `max_index_size` or `embedding_model`
    /// changes — the next append rebuilds the index with the new
    /// shape.
    pub fn drop_route(&self, route_id: &str) -> bool {
        self.routes.remove(route_id).is_some()
    }

    /// Total entries across every route. For admin / metrics
    /// surfacing.
    pub fn total_entries(&self) -> usize {
        self.routes.iter().map(|e| e.value().len()).sum()
    }

    /// Iterate `(route_id, entry_count)` pairs for the metrics
    /// gauge. The closure is invoked once per route under a read
    /// lock on each index — keep it fast.
    pub fn for_each_route<F: FnMut(&str, usize)>(&self, mut f: F) {
        for entry in self.routes.iter() {
            f(entry.key(), entry.value().len());
        }
    }
}

/// Cosine similarity over two f32 vectors. Returns `0.0` when either
/// vector has zero norm (would otherwise be NaN). Public so adapters
/// can reuse it (e.g. for adversarial-test scoring).
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    let len = a.len().min(b.len());
    if len == 0 {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for i in 0..len {
        let av = a[i];
        let bv = b[i];
        dot += av * bv;
        na += av * av;
        nb += bv * bv;
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec3(x: f32, y: f32, z: f32) -> Vec<f32> {
        vec![x, y, z]
    }

    #[test]
    fn cosine_identical_vectors_is_one() {
        let v = vec3(1.0, 2.0, 3.0);
        let sim = cosine_similarity(&v, &v);
        assert!((sim - 1.0).abs() < 1e-6, "expected ~1.0, got {sim}",);
    }

    #[test]
    fn cosine_orthogonal_vectors_is_zero() {
        let a = vec3(1.0, 0.0, 0.0);
        let b = vec3(0.0, 1.0, 0.0);
        assert!(cosine_similarity(&a, &b).abs() < 1e-6);
    }

    #[test]
    fn cosine_opposite_vectors_is_minus_one() {
        let a = vec3(1.0, 0.0, 0.0);
        let b = vec3(-1.0, 0.0, 0.0);
        let sim = cosine_similarity(&a, &b);
        assert!((sim + 1.0).abs() < 1e-6, "expected ~-1.0, got {sim}");
    }

    #[test]
    fn cosine_zero_vector_returns_zero_not_nan() {
        // Defensive: a zero embedding (some providers' fallback for
        // empty input) must not produce NaN through the divide.
        let a = vec3(0.0, 0.0, 0.0);
        let b = vec3(1.0, 0.0, 0.0);
        assert_eq!(cosine_similarity(&a, &b), 0.0);
        assert_eq!(cosine_similarity(&b, &a), 0.0);
    }

    #[test]
    fn cosine_empty_returns_zero() {
        let a: Vec<f32> = vec![];
        let b = vec3(1.0, 0.0, 0.0);
        assert_eq!(cosine_similarity(&a, &b), 0.0);
    }

    #[test]
    fn append_then_lookup_finds_self() {
        let idx = SemanticIndex::new(10);
        idx.append(Entry {
            embedding: vec3(1.0, 0.0, 0.0),
            cache_key: "k1".into(),
            principal_key_id: Some("alice".into()),
        })
        .unwrap();
        let LookupResult::Hit(m) = idx.lookup(&[1.0, 0.0, 0.0], Some("alice"), 0.9) else {
            panic!("expected hit");
        };
        assert_eq!(m.cache_key, "k1");
        assert!((m.similarity - 1.0).abs() < 1e-6);
    }

    #[test]
    fn lookup_returns_below_threshold_with_top_score() {
        // Score of 0.6 against threshold 0.9 → BelowThreshold with
        // the actual top score surfaced so metrics see distribution.
        let idx = SemanticIndex::new(10);
        idx.append(Entry {
            embedding: vec3(1.0, 0.0, 0.0),
            cache_key: "k1".into(),
            principal_key_id: Some("alice".into()),
        })
        .unwrap();
        // Query ~36.87° off — cos ≈ 0.8
        let q = vec![0.8, 0.6, 0.0];
        match idx.lookup(&q, Some("alice"), 0.9) {
            LookupResult::BelowThreshold { top_score } => {
                assert!((top_score - 0.8).abs() < 1e-6, "got {top_score}");
            }
            other => panic!("expected BelowThreshold, got {other:?}"),
        }
    }

    #[test]
    fn lookup_picks_highest_of_multiple_candidates() {
        let idx = SemanticIndex::new(10);
        idx.append(Entry {
            embedding: vec3(0.6, 0.8, 0.0),
            cache_key: "less-similar".into(),
            principal_key_id: Some("alice".into()),
        })
        .unwrap();
        idx.append(Entry {
            embedding: vec3(0.95, 0.31, 0.0),
            cache_key: "most-similar".into(),
            principal_key_id: Some("alice".into()),
        })
        .unwrap();
        idx.append(Entry {
            embedding: vec3(0.0, 1.0, 0.0),
            cache_key: "orthogonal".into(),
            principal_key_id: Some("alice".into()),
        })
        .unwrap();
        let LookupResult::Hit(m) = idx.lookup(&[1.0, 0.0, 0.0], Some("alice"), 0.5) else {
            panic!("expected hit");
        };
        assert_eq!(m.cache_key, "most-similar");
    }

    #[test]
    fn per_principal_filter_isolates_tenants() {
        let idx = SemanticIndex::new(10);
        // Alice's entry shouldn't be returned for Bob's lookup, even
        // when the vectors are identical — tenant leakage prevention.
        idx.append(Entry {
            embedding: vec3(1.0, 0.0, 0.0),
            cache_key: "alice-secret".into(),
            principal_key_id: Some("alice".into()),
        })
        .unwrap();
        // Bob's lookup against the same vector — no matching entry.
        assert!(matches!(
            idx.lookup(&[1.0, 0.0, 0.0], Some("bob"), 0.0),
            LookupResult::Empty
        ));
        // Alice still hits her own.
        assert!(matches!(
            idx.lookup(&[1.0, 0.0, 0.0], Some("alice"), 0.9),
            LookupResult::Hit(_)
        ));
    }

    #[test]
    fn none_principal_does_not_match_some_principal() {
        // An unauthenticated request (no principal) must NOT see
        // entries written with `Some(principal)` — and vice versa.
        let idx = SemanticIndex::new(10);
        idx.append(Entry {
            embedding: vec3(1.0, 0.0, 0.0),
            cache_key: "authenticated".into(),
            principal_key_id: Some("alice".into()),
        })
        .unwrap();
        assert!(matches!(
            idx.lookup(&[1.0, 0.0, 0.0], None, 0.0),
            LookupResult::Empty
        ));
    }

    #[test]
    fn size_cap_evicts_fifo() {
        let idx = SemanticIndex::new(3);
        for (i, k) in ["a", "b", "c", "d"].iter().enumerate() {
            let v = vec3(1.0, i as f32, 0.0);
            idx.append(Entry {
                embedding: v,
                cache_key: (*k).into(),
                principal_key_id: Some("p".into()),
            })
            .unwrap();
        }
        assert_eq!(idx.len(), 3);
        // "a" was the oldest, should have been evicted.
        // Confirm by forget_key + observe count: forget_key("a")
        // removes 0 entries because it's already gone.
        assert_eq!(idx.forget_key("a"), 0);
        assert_eq!(idx.forget_key("b"), 1);
        assert_eq!(idx.len(), 2);
    }

    #[test]
    fn append_rejects_dim_mismatch() {
        let idx = SemanticIndex::new(10);
        idx.append(Entry {
            embedding: vec![1.0, 0.0, 0.0],
            cache_key: "k1".into(),
            principal_key_id: None,
        })
        .unwrap();
        let err = idx
            .append(Entry {
                embedding: vec![1.0, 0.0, 0.0, 0.0], // 4-dim into a 3-dim index
                cache_key: "k2".into(),
                principal_key_id: None,
            })
            .unwrap_err();
        assert_eq!(err.existing, 3);
        assert_eq!(err.observed, 4);
        // Rejected append must not pollute the index.
        assert_eq!(idx.len(), 1);
    }

    #[test]
    fn lookup_returns_dim_mismatch_when_query_dim_wrong() {
        let idx = SemanticIndex::new(10);
        idx.append(Entry {
            embedding: vec![1.0, 0.0, 0.0],
            cache_key: "k1".into(),
            principal_key_id: None,
        })
        .unwrap();
        let result = idx.lookup(&[1.0, 0.0, 0.0, 0.0], None, 0.5);
        assert!(matches!(
            result,
            LookupResult::DimMismatch {
                expected: 3,
                observed: 4
            }
        ));
    }

    #[test]
    fn forget_key_removes_all_matching_entries() {
        let idx = SemanticIndex::new(10);
        idx.append(Entry {
            embedding: vec3(1.0, 0.0, 0.0),
            cache_key: "shared".into(),
            principal_key_id: Some("alice".into()),
        })
        .unwrap();
        idx.append(Entry {
            embedding: vec3(0.0, 1.0, 0.0),
            cache_key: "shared".into(),
            principal_key_id: Some("bob".into()),
        })
        .unwrap();
        idx.append(Entry {
            embedding: vec3(0.0, 0.0, 1.0),
            cache_key: "unique".into(),
            principal_key_id: Some("alice".into()),
        })
        .unwrap();
        assert_eq!(idx.forget_key("shared"), 2);
        assert_eq!(idx.len(), 1);
    }

    #[test]
    fn clear_drops_everything() {
        let idx = SemanticIndex::new(10);
        for k in ["a", "b", "c"] {
            idx.append(Entry {
                embedding: vec3(1.0, 0.0, 0.0),
                cache_key: k.into(),
                principal_key_id: None,
            })
            .unwrap();
        }
        idx.clear();
        assert!(idx.is_empty());
    }

    #[test]
    fn registry_lazy_creates_per_route() {
        let reg = SemanticRegistry::new();
        assert!(reg.get("route-a").is_none());
        let idx_a = reg.get_or_create("route-a", 100);
        // Re-fetching the same route returns the same Arc (no
        // duplicate index spawn).
        let idx_a_again = reg.get_or_create("route-a", 100);
        assert!(Arc::ptr_eq(&idx_a, &idx_a_again));

        let idx_b = reg.get_or_create("route-b", 100);
        assert!(!Arc::ptr_eq(&idx_a, &idx_b));
        assert_eq!(reg.total_entries(), 0);
    }

    #[test]
    fn registry_drop_route_releases_index() {
        let reg = SemanticRegistry::new();
        let idx = reg.get_or_create("route-x", 100);
        idx.append(Entry {
            embedding: vec3(1.0, 0.0, 0.0),
            cache_key: "k".into(),
            principal_key_id: None,
        })
        .unwrap();
        assert_eq!(reg.total_entries(), 1);
        assert!(reg.drop_route("route-x"));
        assert_eq!(reg.total_entries(), 0);
        assert!(reg.get("route-x").is_none());
        // Idempotent.
        assert!(!reg.drop_route("route-x"));
    }

    #[test]
    fn zero_max_clamps_to_one_not_silent_always_miss() {
        let idx = SemanticIndex::new(0);
        idx.append(Entry {
            embedding: vec3(1.0, 0.0, 0.0),
            cache_key: "k".into(),
            principal_key_id: None,
        })
        .unwrap();
        // Cap of 1 (clamped) — entry is retained.
        assert_eq!(idx.len(), 1);
    }
}

#[cfg(test)]
mod adversarial_fixture_tests {
    //! Structural validation for `tests/fixtures/semantic-adversarial.jsonl`.
    //!
    //! This is the **ship gate** for Item 2 — the fixture captures
    //! ~50 prompt/paraphrase pairs with human-labelled hit/miss
    //! ground truth. The live similarity-evaluation gate (<2% false
    //! positives at threshold 0.92) requires a real embedding model
    //! and isn't run from `cargo test` (no credentials in CI by
    //! default). This module only enforces the file's shape so a
    //! drift between the fixture and the schema gets caught early.
    //!
    //! Operators running the live gate locally:
    //!
    //!   export LLMRAILS_ADVERSARIAL_PROVIDER=openai
    //!   export LLMRAILS_ADVERSARIAL_MODEL=text-embedding-3-small
    //!   cargo run --example semantic_eval -- --threshold 0.92
    //!
    //! (Example tool lands separately — the fixture is the
    //! load-bearing artefact; the runner can iterate.)
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct AdversarialPair {
        prompt: String,
        paraphrase: String,
        expected: String,
        rationale: String,
    }

    /// Total count operators expect from the fixture. Hard-pinned
    /// so a sloppy append goes red in CI.
    const EXPECTED_PAIRS: usize = 50;

    /// Minimum count of `miss` cases. Adversarial signal comes from
    /// these — if someone strips the harder pairs, the gate goes
    /// soft. Pinned at 20 (the file ships with 25; this leaves room
    /// for ~5 retirements without forcing a doc update).
    const MIN_MISS_CASES: usize = 20;

    fn load() -> Vec<AdversarialPair> {
        let raw = include_str!("../../tests/fixtures/semantic-adversarial.jsonl");
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<AdversarialPair>(l).expect("valid JSON per line"))
            .collect()
    }

    #[test]
    fn fixture_loads_at_expected_count() {
        let pairs = load();
        assert_eq!(
            pairs.len(),
            EXPECTED_PAIRS,
            "tests/fixtures/semantic-adversarial.jsonl has drifted from the documented count"
        );
    }

    #[test]
    fn every_entry_has_non_empty_fields() {
        for (i, p) in load().iter().enumerate() {
            assert!(!p.prompt.is_empty(), "line {} prompt empty", i + 1);
            assert!(!p.paraphrase.is_empty(), "line {} paraphrase empty", i + 1);
            assert!(!p.rationale.is_empty(), "line {} rationale empty", i + 1);
            assert!(
                matches!(p.expected.as_str(), "hit" | "miss"),
                "line {} expected must be 'hit' or 'miss', got '{}'",
                i + 1,
                p.expected,
            );
        }
    }

    #[test]
    fn adversarial_balance_holds() {
        let pairs = load();
        let miss_count = pairs.iter().filter(|p| p.expected == "miss").count();
        let hit_count = pairs.len() - miss_count;
        assert!(
            miss_count >= MIN_MISS_CASES,
            "adversarial set has eroded — only {miss_count} miss cases (require >= {MIN_MISS_CASES})",
        );
        assert!(
            hit_count >= MIN_MISS_CASES,
            "fixture is miss-heavy — hits ({hit_count}) should roughly balance misses ({miss_count})",
        );
    }

    #[test]
    fn rationale_brevity_caps_at_120_chars() {
        // The rationale is a code-review aid, not a thesis. Keep it
        // one sentence so reviewers actually read every line on the
        // next adversarial-set audit.
        for (i, p) in load().iter().enumerate() {
            assert!(
                p.rationale.chars().count() <= 120,
                "line {} rationale exceeds 120 chars: '{}'",
                i + 1,
                p.rationale,
            );
        }
    }

    #[test]
    fn miss_cases_are_not_trivially_different() {
        // A meaningful miss pair must share enough surface to be a
        // realistic adversarial case. We check a cheap proxy: the
        // two strings must share at least one common token.
        // Trivially-different pairs ("hello" / "quantum mechanics")
        // add no signal — the embedding model gets them right
        // without thinking. The actual cosine-similarity check is
        // out of scope for unit tests; this guards against the
        // fixture being silently corrupted by an over-aggressive
        // tidy-up.
        for (i, p) in load()
            .iter()
            .enumerate()
            .filter(|(_, p)| p.expected == "miss")
        {
            let prompt_tokens: std::collections::HashSet<String> = p
                .prompt
                .split_whitespace()
                .map(|t| {
                    t.to_lowercase()
                        .trim_matches(|c: char| !c.is_alphanumeric())
                        .to_string()
                })
                .filter(|t| !t.is_empty() && t.len() >= 3)
                .collect();
            let paraphrase_tokens: std::collections::HashSet<String> = p
                .paraphrase
                .split_whitespace()
                .map(|t| {
                    t.to_lowercase()
                        .trim_matches(|c: char| !c.is_alphanumeric())
                        .to_string()
                })
                .filter(|t| !t.is_empty() && t.len() >= 3)
                .collect();
            let overlap = prompt_tokens.intersection(&paraphrase_tokens).count();
            assert!(
                overlap >= 1,
                "miss pair on line {} shares no significant tokens — too trivial to be adversarial: '{}' vs '{}'",
                i + 1,
                p.prompt,
                p.paraphrase,
            );
        }
    }
}
