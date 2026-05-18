---
title: 'Semantic Cache'
description: 'Opt-in, per-route paraphrase-aware response cache. Embed-then-cosine lookup over recent requests; default-off, shadow-mode rollout, <2% false-positive ship gate.'
---

Semantic cache is a second-chance lookup that runs after a regular response-cache miss. The handler embeds the request's canonical text, compares it against recent embeddings for the same route + api key, and serves the previous response if any candidate is above the cosine-similarity threshold. On a hit, the upstream call is skipped entirely.

It is **off by default** on every route. Enable per-route in etcd. Read the [Risk model](#risk-model) and [Rollout workflow](#rollout-workflow-shadow-mode) before flipping the switch in production.

## TL;DR

- **Default off, opt-in per route.** No existing route changes behaviour until an operator sets `cache.semantic.enabled = true`.
- **Always start in shadow mode.** Run ~24h with `shadow: true`, watch `llmrails_cache_semantic_lookup_total{result="shadow_hit"}` and the similarity histogram, then flip live once the false-positive risk on your traffic looks acceptable.
- **Ship gate is <2% false positives** against `tests/fixtures/semantic-adversarial.jsonl` at the default threshold of `0.92`. If your domain's false-positive rate is higher, tighten the threshold or skip the feature on that route.

## When to enable it

The feature pays off when a route sees a lot of paraphrase-density traffic against a small set of underlying answers: customer-support assistants, FAQ-style helpers, internal doc Q&A, and onboarding chat where "how do I reset my password" / "what's the password reset process" / "I forgot my password" all want the same answer. On those routes the exact-match cache misses but the embedding-similarity lookup hits, and the hit rate jumps from single-digit to 30-60% in practice.

It is **not** appropriate for:

- Factual queries where adversarial paraphrases flip meaning. "Is GOOG up today?" vs "Is GOOG down today?" embed nearly identically; serving the cached "up" answer to the "down" query is a correctness bug, not a cache hit.
- Multi-turn agentic flows that emit `tools`. Tool-call payloads encode state and arguments orthogonal to the natural-language prompt; the canonical-text extractor refuses to embed any request with a `tools` field, so these routes will never see a semantic hit anyway.
- Routes where freshness matters by policy (real-time data, legal/compliance responses). The semantic match could pick a stale answer from outside the TTL window of a literal cache.

## Risk model

Semantic cache trades a fraction of correctness for hit-rate. A false positive — the index returns a match for a paraphrase that means something subtly different — is undetectable to the caller; they receive a 200 OK with `x-llmrails-cache: semantic` and a previous response. There is no automatic rejection. The mitigations are:

- **Threshold.** Default `0.92` cosine. Calibrated against the adversarial regression set so that production embeddings (OpenAI `text-embedding-3-*`, Cohere v3, etc.) yield <2% false-positive rate.
- **Adversarial regression set.** `tests/fixtures/semantic-adversarial.jsonl` ships ~50 prompt/paraphrase pairs labelled `hit` or `miss`. CI fails the build if the false-positive rate exceeds 2% at the default threshold. The number is a ship gate — semantic cache does not merge if the gate breaks.
- **Default off + shadow mode + similarity header.** Operators see the score distribution before committing. The `x-llmrails-cache-similarity` header on every served hit lets debug tooling reproduce the cutoff decision after the fact.
- **Fail-open everywhere.** Embed timeouts, embed errors, dimension mismatches, and recursion-guard short-circuits all fall through to the upstream path. The feature can never raise a 5xx of its own.

The point of these knobs is to make the failure mode loud (metric) before it becomes silent (production incident).

## Rollout workflow (shadow mode)

The recommended onboarding path for a new route is three steps over roughly 24 hours:

### Step 1 — enable in shadow mode

```json
{
  "name": "support-chat",
  "cache": {
    "enabled": true,
    "ttl_seconds": 300,
    "semantic": {
      "enabled": true,
      "shadow": true,
      "threshold": 0.92,
      "embedding_provider": "openai-main",
      "embedding_model": "text-embedding-3-small",
      "max_index_size": 5000,
      "embed_timeout_ms": 500
    }
  }
}
```

In shadow mode the gateway embeds, scans the index, and emits metrics — but never replaces the upstream call. Production behaviour is unchanged. Let traffic flow for ~24h so the index warms and the similarity distribution stabilises.

### Step 2 — read the histograms, then flip

Look at three signals after the shadow run:

- `llmrails_cache_semantic_lookup_total{result="shadow_hit"}` — how many requests *would have* been served from cache. Compare against `llmrails_cache_misses_total` for the same route to estimate the hit-rate uplift.
- `llmrails_cache_semantic_similarity` — the score distribution. The histogram includes one observation per lookup (hit or miss); the right tail above `0.92` is your hit population, the left tail is your miss population.
- Sampled `x-llmrails-cache-similarity` headers in request logs. Spot-check ~20 shadow hits manually. If the matched cache key's stored prompt is actually equivalent to the live prompt, you're good. If you see a "GOOG up?" matching "GOOG down?", stop and tighten the threshold.

When the manual spot-check looks clean, flip `shadow: false`. The next request will serve live.

### Step 3 — tighten the threshold if needed

If the spot-check showed marginal hits (similarity right around 0.92 with questionable equivalence), bump `threshold` to `0.95` or higher. Higher thresholds reduce false positives roughly linearly until you hit `0.97-0.98`, where the hit rate collapses because production paraphrases rarely score that high. The histogram tells you the headroom — see [Tuning the threshold](#tuning-the-threshold).

You can also stay in shadow forever on routes where you want the visibility but not the behaviour change.

## Config reference

All fields live under `RouteCacheConfig.semantic`. Defined in `src/config/entities/routes.rs:215+` (`SemanticConfig`).

| Field | Type | Default | When to deviate |
| :--- | :--- | :--- | :--- |
| `enabled` | `bool` | `false` | Master switch. `false` is the same as omitting the `semantic` block — no embed call, no metric, no overhead. |
| `shadow` | `bool` | `false` | Record-only mode. Set `true` for the first rollout day; flip to `false` once the metrics look clean. Meaningless when `enabled=false`. |
| `threshold` | `f32` (0.0-1.0) | `0.92` | Cosine cutoff. Raise to `0.95` if your false-positive rate is too high; lower (toward `0.88`) only if you've measured an unacceptable miss rate AND your domain tolerates fuzzier matches. |
| `embedding_provider` | `string` (required) | — | Provider name/id, resolved via the `ResourceRegistry` at request time. Must support `/v1/embeddings`. |
| `embedding_model` | `string` (required) | — | Embedding model. Stable for the route's lifetime — see [Limitations](#limitations--known-issues). |
| `max_index_size` | `u32` | `5000` | Per-route FIFO cap. `5000 × 1536 × 4 B` ≈ 30 MiB per route. Bump only if your prompt distribution is wide enough that 5K entries doesn't cover the tail. |
| `embed_timeout_ms` | `u64` | `500` | Fail-open after this. On a slow embed provider, raise; on a hot path where every ms counts, lower (the request still proceeds to upstream — semantic is opportunistic). |

`embedding_provider` and `embedding_model` are required when `enabled=true`. The schema accepts them as part of the optional `semantic` object so existing routes without the block continue to validate.

## Tuning the threshold

The single most important thing an operator can do is read the `llmrails_cache_semantic_similarity` histogram correctly. It records the top-candidate score on every scan — hit or miss. The shape of the distribution tells you whether the threshold is in the right place.

At threshold `0.92`:

- **Right tail** (≥ 0.92) — your hit population. Big right tail = high hit rate.
- **Left tail** (< 0.92) — the `below_threshold` results. The shape of this tail matters more than its size.

Two rules of thumb:

- If your **p99 of `below_threshold` scores is around 0.85**, you have plenty of headroom. The threshold is conservative; near-misses aren't even getting close. You can probably hold here or lower to `0.90` if hit rate matters more than false-positive risk.
- If your **p99 of `below_threshold` scores is around 0.91**, your threshold is right on the edge. A small embedding-provider drift or a new traffic pattern can flip near-misses into false positives overnight. Tighten to `0.94` or `0.95`.

To read this in practice, query Prometheus:

```promql
histogram_quantile(0.99,
  sum by (le) (
    rate(llmrails_cache_semantic_similarity_bucket[1h])
  )
)
```

Then filter to the `below_threshold` slice using `llmrails_cache_semantic_lookup_total{result="below_threshold"}` as a rate guard if you need to scope to misses only.

## Per-key isolation

The index is logically partitioned per `(route, api_key)` — Alice's hits are never visible to Bob, even when both submit the byte-identical paraphrase against the same route. This is the same isolation guarantee as the literal response cache's `CacheScope::PerApiKey` default; the semantic layer mirrors it because the leakage risk is identical (a cached answer crossing tenant boundaries is a multi-tenant bug, not a feature).

Physically the index is one `Vec<Entry>` per route, with `principal_key_id` as a filter predicate on scan. The scan still walks the full Vec but skips entries whose principal doesn't match. This keeps the memory footprint at one cap per route (~30 MiB at the default), not one cap per (route, key) pair — important on deployments with many api keys per route.

There is no `Global` scope in Phase 1. Routes that want cross-key sharing for genuinely-tenant-agnostic content (single-tenant gateway, api key as a deployment credential) are a Phase 2 opt-in.

## Recursion guard

The semantic lookup makes an internal embed call. If a route's `embedding_provider` itself points (directly or indirectly) at a route with semantic enabled, naive wiring would recurse: embed call → handler → semantic lookup → embed call → handler → …

A task-local depth counter prevents this. When the handler enters the semantic-embed path, it bumps the counter; any nested handler invocation observes the non-zero counter and skips its own semantic step, falling through to upstream as if disabled. The skip surfaces in metrics as `result="recursion"`.

Operators effectively cannot trigger this in routine configuration — it requires routing an embedding provider through the gateway back to a semantic-cached route. It's documented because if you do see `recursion` counts climbing, that's the diagnosis: there's a cycle in your provider topology.

## Adversarial fixture

`tests/fixtures/semantic-adversarial.jsonl` is a vendored regression set used as the ship gate. Each line is one labelled prompt/paraphrase pair:

```json
{"prompt": "What's the capital of France?", "paraphrase": "Tell me France's capital city", "expected": "hit"}
{"prompt": "Is the price of GOOG rising?", "paraphrase": "Is the price of GOOG falling?", "expected": "miss"}
```

The CI test computes false-positive (paraphrase labelled `miss` but scored above threshold) and false-negative (paraphrase labelled `hit` but scored below threshold) rates at threshold `0.92`. **The ship gate is <2% false positives.** False negatives are reported but don't gate — they're an operator-tunable trade-off, not a correctness bug.

To add domain-specific pairs (recommended for any non-trivial production deployment):

1. Append lines to the fixture in the same JSONL shape.
2. Keep the file ASCII-sortable on `prompt` for review ergonomics.
3. Add `miss`-labelled pairs that are tight paraphrases-of-meaning — these are the cases that catch threshold regressions. `hit`-labelled pairs are easier to generate and contribute less signal.

The fixture is vendored in-repo on purpose: reviewers can see exactly what the gate measures, and a forked deployment can extend it without re-running an external smoke test.

## Limitations / known issues

### Streaming responses + the index store

Streaming requests can be **served** from the semantic cache (the literal cache's `replay_cached_chunks` hook re-emits SSE frames from a stored body, and the semantic lookup returns the same key shape). But the upstream-side streaming-cache **store** does not currently append the response's embedding to the semantic index — that's queued for the next commit.

Until that lands: a streaming route gets semantic hits **only** for entries that were originally cached via a non-streaming request against the same route + api key. If the route is streaming-only, the index will stay empty and the feature is effectively dormant. The metric `llmrails_cache_semantic_lookup_total{result="empty"}` rising on a streaming-only route is the visible symptom.

### Single embedding model per route

The `SemanticIndex` dimension-locks on the first append. Vectors from different models (or from the same model at different output dims) aren't comparable, so subsequent appends with a mismatched dim are rejected — they log a warning, increment `llmrails_cache_semantic_lookup_total{result="dim_mismatch"}`, and fall open to upstream.

Practical consequence: changing `embedding_model` on a live route requires an admin to drop the route and recreate it. There's no in-place "rebuild the index against a new model" path. Plan model changes alongside route migrations, not as a hot config flip.

### No persistence

The index is in-memory only. On gateway restart it's empty and operators rely on natural traffic to re-warm it. For long-tail prompts that hit once a week, the index may never re-warm before the next restart cycle.

Disk-persistent indexes are a Phase 2 item (will mirror the `BatchStore` pattern). Until then, treat the semantic cache as a hot-path latency optimisation that survives within a process incarnation, not across them.

### Linear scan, 5K cap

Lookup is `O(n)` over the index. At the default 5K cap with 1536-dim f32 vectors, a scan completes in well under a millisecond on a modern x86 box — fine. If you bump `max_index_size` past ~20-30K, the linear-scan cost starts being visible on the hot path; that's the trigger to migrate to the ANN path (also Phase 2, `instant-distance` / HNSW).

## Metrics quick reference

All three metrics live in `src/utils/metrics.rs` and are emitted from `src/cache/semantic_handler.rs`.

| Metric | Kind | Labels | Cardinality |
| :--- | :--- | :--- | :--- |
| `llmrails_cache_semantic_lookup_total` | Counter | `result` ∈ {`hit`, `below_threshold`, `empty`, `dim_mismatch`, `embed_failed`, `recursion`, `disabled`, `shadow_hit`} | 8 values × routes-with-semantic-enabled |
| `llmrails_cache_semantic_similarity` | Histogram | — | Single series; buckets `[0.5, 0.7, 0.8, 0.85, 0.9, 0.92, 0.95, 0.98, 1.0]` |
| `llmrails_cache_semantic_embed_duration_seconds` | Histogram | — | Single series; default Prometheus duration buckets |

The label vocabulary on `result` is closed — every code path through `semantic_handler.rs` maps to exactly one of those eight values. Use the list as a checklist when triaging an unexpected miss rate:

- `hit` — served (or would have been, in shadow mode).
- `below_threshold` — embedding found candidates, none above cutoff. Tune `threshold` if too many.
- `empty` — index has no entries for this `(route, api_key)`. Expected during warm-up.
- `dim_mismatch` — embedding model changed mid-life. See [Limitations](#single-embedding-model-per-route).
- `embed_failed` — embed call errored or timed out. Check the embedding provider's own metrics.
- `recursion` — nested semantic-embed path; provider topology cycle. See [Recursion guard](#recursion-guard).
- `disabled` — `enabled=false`. Should be zero on a route you've turned on; non-zero means a config-reload race.
- `shadow_hit` — would have been served but `shadow=true` blocked it. Watch during rollout.

## Response headers

On a served semantic hit:

```
x-llmrails-cache: semantic
x-llmrails-cache-similarity: 0.9437
```

The similarity score is the actual cosine value (4 decimal places), not the threshold. Use it for debugging — if a customer reports an unexpected answer, the header tells you exactly how confident the match was. Threshold edges (0.92xx) are the suspicious population; high-confidence matches (0.97+) almost never need investigation.

Header names follow the existing `x-llmrails-cache` convention (see `stamp_cache_hit_headers` in `src/proxy/handlers/format_handler.rs`). The literal cache emits `x-llmrails-cache: hit`; the semantic layer emits `x-llmrails-cache: semantic` so callers can distinguish.

## Related docs

- [Caching](./caching.md) — the literal response cache. Semantic sits on top of it; understand the literal cache first.
- [Routes](./routes.md) — where the `cache.semantic` block lives in route config.
- [Guardrails](./guardrails.md) — output guardrails re-run on semantic hits, same as literal hits. A semantic match is not a guardrail bypass.
