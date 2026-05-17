//! Per-request glue between the format handler's cache-lookup loop
//! and the [`SemanticIndex`]/[`EmbedCache`]/recursion-guard layers.
//!
//! Two entry points:
//!
//! * [`try_lookup`] — called once per request after the exact-cache
//!   miss, before the singleflight acquire. Performs canonical-text
//!   embedding (with cache + guard + timeout) and scans the per-route
//!   index. Returns a [`SemanticAttempt`] that the caller threads
//!   down to the store path.
//!
//! * [`record_store`] — called once per request after the upstream
//!   response is cached under its exact key. Appends `(embedding,
//!   cache_key, principal_key_id)` to the per-route index so future
//!   paraphrase queries can match.
//!
//! Failure modes are all fail-open: an embed error, timeout, or
//! recursion-guard trip surfaces a metric and the caller proceeds
//! to upstream as if semantic was disabled.

use std::sync::Arc;
use std::time::Duration;

use llmrails_core::provider_instance::ProviderInstance;
use llmrails_core::Gateway;

use super::embed::{would_recurse, with_guard, EmbedCache, EmbedSkipped};
use super::semantic::{Entry, LookupResult, Match, SemanticIndex, SemanticRegistry};
use crate::config::entities::routes::SemanticConfig;
use crate::utils::metrics;

/// Per-request state for the semantic step. `embedding` is populated
/// when the embed call succeeded (even if the index missed) so the
/// store path can append without re-embedding. `matched` is the
/// scan result above threshold, when present.
#[derive(Debug, Default)]
pub struct SemanticAttempt {
    pub embedding: Option<Vec<f32>>,
    pub matched: Option<Match>,
    /// Top-candidate similarity score seen during the scan, even on
    /// misses. Surfaced into the `llmrails_cache_semantic_similarity`
    /// histogram so operators can tune the threshold from the
    /// observed distribution.
    pub top_score: Option<f32>,
}

/// Stable metric label values for `llmrails_cache_semantic_lookup_total`.
pub const RESULT_HIT: &str = "hit";
pub const RESULT_BELOW_THRESHOLD: &str = "below_threshold";
pub const RESULT_EMPTY: &str = "empty";
pub const RESULT_DIM_MISMATCH: &str = "dim_mismatch";
pub const RESULT_EMBED_FAILED: &str = "embed_failed";
pub const RESULT_RECURSION: &str = "recursion";
pub const RESULT_DISABLED: &str = "disabled";
pub const RESULT_SHADOW_HIT: &str = "shadow_hit";

/// Try to find a semantic match for `canonical_text`. Returns an
/// attempt struct carrying the (best-effort) embedding and the match,
/// if any. Never panics; fail-open on every error path.
///
/// `index` is the per-route `SemanticIndex` (lazily created by the
/// caller via `registry.get_or_create(route_id, cfg.max_index_size)`).
///
/// `provider_instance` resolves to the embedding provider's bulkhead
/// client. The caller looks it up from `ResourceRegistry` before
/// calling — keeps this module decoupled from the resource layer.
pub async fn try_lookup(
    gateway: &Gateway,
    provider_instance: &ProviderInstance,
    provider_name: &str,
    cfg: &SemanticConfig,
    index: &SemanticIndex,
    embed_cache: &EmbedCache,
    canonical_text: &str,
    principal_key_id: Option<&str>,
) -> SemanticAttempt {
    if !cfg.enabled {
        metrics::record_cache_semantic_lookup(RESULT_DISABLED);
        return SemanticAttempt::default();
    }
    // Recursion guard — a route whose embedding_provider is itself
    // semantic-enabled would otherwise loop. Caller is expected to
    // have entered `with_guard` before calling this function; if not,
    // we still check the flag for defensive depth.
    if would_recurse() {
        metrics::record_cache_semantic_lookup(RESULT_RECURSION);
        return SemanticAttempt::default();
    }

    // Embed cache first — same canonical text + provider + model
    // means the same vector, deterministically.
    let embedding =
        match embed_cache.lookup(provider_name, &cfg.embedding_model, canonical_text) {
            Some(v) => v,
            None => {
                let started = std::time::Instant::now();
                let timeout = Duration::from_millis(cfg.embed_timeout_ms);
                let embed_fut = with_guard(gateway.embed_text(
                    provider_instance,
                    &cfg.embedding_model,
                    canonical_text,
                ));
                let result = tokio::time::timeout(timeout, embed_fut).await;
                metrics::observe_cache_semantic_embed_duration(started.elapsed().as_secs_f64());
                match result {
                    Ok(Ok(v)) => {
                        embed_cache.insert(
                            provider_name,
                            &cfg.embedding_model,
                            canonical_text,
                            v.clone(),
                        );
                        v
                    }
                    Ok(Err(err)) => {
                        log::debug!(
                            "semantic cache: embed call failed ({err}); falling open"
                        );
                        metrics::record_cache_semantic_lookup(RESULT_EMBED_FAILED);
                        return SemanticAttempt::default();
                    }
                    Err(_) => {
                        log::debug!(
                            "semantic cache: embed call timed out (>{}ms); falling open",
                            cfg.embed_timeout_ms
                        );
                        metrics::record_cache_semantic_lookup(RESULT_EMBED_FAILED);
                        let _ = EmbedSkipped::Timeout; // referenced via metrics; touch to retain
                        return SemanticAttempt::default();
                    }
                }
            }
        };

    // Scan the per-route index.
    let result = index.lookup(&embedding, principal_key_id, cfg.threshold);
    let mut attempt = SemanticAttempt {
        embedding: Some(embedding),
        matched: None,
        top_score: None,
    };
    match result {
        LookupResult::Hit(m) => {
            attempt.top_score = Some(m.similarity);
            metrics::observe_cache_semantic_similarity(m.similarity);
            metrics::record_cache_semantic_lookup(if cfg.shadow {
                RESULT_SHADOW_HIT
            } else {
                RESULT_HIT
            });
            attempt.matched = Some(m);
        }
        LookupResult::BelowThreshold { top_score } => {
            attempt.top_score = Some(top_score);
            metrics::observe_cache_semantic_similarity(top_score);
            metrics::record_cache_semantic_lookup(RESULT_BELOW_THRESHOLD);
        }
        LookupResult::Empty => {
            metrics::record_cache_semantic_lookup(RESULT_EMPTY);
        }
        LookupResult::DimMismatch { expected, observed } => {
            log::warn!(
                "semantic cache: query dim {observed} doesn't match index dim {expected}; \
                 falling open (route's embedding_model likely changed; drop the route)"
            );
            metrics::record_cache_semantic_lookup(RESULT_DIM_MISMATCH);
        }
    }
    attempt
}

/// Append the freshly-cached entry into the per-route semantic
/// index. Skips silently when the attempt didn't carry an embedding
/// (semantic lookup was disabled / failed / recursion-skipped).
pub fn record_store(
    registry: &Arc<SemanticRegistry>,
    route_id: &str,
    cfg: &SemanticConfig,
    cache_key: String,
    attempt: &SemanticAttempt,
    principal_key_id: Option<String>,
) {
    let Some(embedding) = attempt.embedding.as_ref() else {
        return;
    };
    let index = registry.get_or_create(route_id, cfg.max_index_size as usize);
    if let Err(err) = index.append(Entry {
        embedding: embedding.clone(),
        cache_key,
        principal_key_id,
    }) {
        log::warn!(
            "semantic cache: refusing to append entry with dim {} into route '{}' index (existing dim {}); \
             drop the route via admin to rebuild",
            err.observed,
            route_id,
            err.existing,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> SemanticConfig {
        SemanticConfig {
            enabled: true,
            shadow: false,
            threshold: 0.9,
            embedding_provider: "openai".into(),
            embedding_model: "text-embedding-3-small".into(),
            max_index_size: 5,
            embed_timeout_ms: 500,
        }
    }

    #[test]
    fn record_store_no_embedding_is_noop() {
        let reg = Arc::new(SemanticRegistry::new());
        let attempt = SemanticAttempt::default();
        record_store(
            &reg,
            "route-1",
            &cfg(),
            "key-1".into(),
            &attempt,
            Some("alice".into()),
        );
        // No index created — registry stays empty.
        assert!(reg.get("route-1").is_none());
    }

    #[test]
    fn record_store_with_embedding_appends() {
        let reg = Arc::new(SemanticRegistry::new());
        let attempt = SemanticAttempt {
            embedding: Some(vec![1.0, 0.0, 0.0]),
            matched: None,
            top_score: None,
        };
        record_store(
            &reg,
            "route-1",
            &cfg(),
            "key-1".into(),
            &attempt,
            Some("alice".into()),
        );
        let idx = reg.get("route-1").expect("index materialised on append");
        assert_eq!(idx.len(), 1);
    }

    #[test]
    fn record_store_logs_on_dim_mismatch_but_does_not_panic() {
        let reg = Arc::new(SemanticRegistry::new());
        let idx = reg.get_or_create("route-1", 5);
        idx.append(Entry {
            embedding: vec![1.0, 0.0, 0.0],
            cache_key: "seed".into(),
            principal_key_id: None,
        })
        .unwrap();
        // Subsequent append at a wrong dim — record_store must
        // swallow the DimMismatch (logged + dropped, NOT propagated).
        let attempt = SemanticAttempt {
            embedding: Some(vec![1.0, 0.0, 0.0, 0.0]),
            matched: None,
            top_score: None,
        };
        record_store(
            &reg,
            "route-1",
            &cfg(),
            "key-x".into(),
            &attempt,
            None,
        );
        // Original entry still there; mismatching entry not appended.
        assert_eq!(idx.len(), 1);
    }
}
