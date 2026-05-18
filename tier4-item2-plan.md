# Item 2 — Semantic cache (working plan)

Companion to the strategic plan in `tier4-plan.md` (lines 252–474).
This doc locks design decisions against the current codebase
(post-Item-1 land), gives file-level work breakdown with line refs,
and tightens the phasing now that Item 1's patterns are proven.

Branch: `worktree-tier4-plan` (continues from Item 1).
Estimate: **4–5 days** (down from 5–7 — Item 1 surfaced patterns
that delete work here).

---

## What's already locked

From the strategic plan + Item 1 learnings:

- **Default off.** Opt-in per route via `RouteCacheConfig.semantic`.
- **Per-key scoping mandatory.** No `Global` mode in Phase 1. Mirrors
  `CacheScope::PerApiKey` from Tier 3 — same multi-tenant rationale.
- **Linear scan, 5K-entry cap.** No ANN/HNSW. Cosine over `Vec<f32>`.
- **Fail-open on embedding errors.** Timeout 500 ms; on failure, the
  semantic step is skipped and the handler proceeds to upstream as
  if semantic was disabled. Surfaced as `embed_failed` in metrics.
- **Streaming hits replay frames unchanged.** `CachedResponse.stream_frames`
  already in place (B1) — semantic match returns the same value.
- **Tool-call requests bypass semantic.** Tool args are orthogonal
  to natural-language paraphrase; canonical-text extraction skips
  any request carrying a `tools` field.

## Decisions to surface for user review

These choices have implementation consequences. Default
recommendations marked **(R)**.

### D1. Index ownership: per-route vs global

**(R) Per-route.** Each opt-in route owns a `SemanticIndex` lazily
created on first store. Reasoning:

- Each route has its own `embedding_model` and `threshold`. Vectors
  from different models aren't compatible (different dimensions,
  different similarity geometry).
- Per-route gauges + size caps fall out naturally.
- A noisy route can't evict another's entries.

Trade-off: a tenant using 50 opt-in routes gets 50 independent caps
(potentially 250K entries × 1536 dim f32 = ~1.5 GiB). Mitigated by
the per-route `max_index_size` knob (default 5K) — operators tune.

### D2. Shadow mode semantics

**(R) Default = "act on hits", explicit `shadow: true` for record-only.**

```rust
pub struct SemanticConfig {
    pub enabled: bool,      // master switch (default false)
    pub shadow: bool,       // record-only when true (default false)
    // ... other fields
}
```

When `enabled=true, shadow=false`: lookups happen + hits returned.
When `enabled=true, shadow=true`: lookups happen + metric emitted
but the handler proceeds to upstream as if it missed.

Reasoning: operator turning the knob `enabled=true` expects it to
do something. Shadow mode is explicit-opt-in for the "let's measure
hit rate before flipping" workflow — recommended for first-time
rollouts but not the default behaviour. The strategic plan called
the opposite default; I'm flipping it because explicit-opt-in for
the conservative path matches the rest of the codebase's pattern
(rate limit, guardrails — knob-on means knob-acts).

### D3. Internal embed helper

**(R) New `Gateway::embed_text(provider, model, text) -> Vec<f32>`.**

Reuses the existing `Gateway::embed` plumbing (per-provider bulkhead
client, transforms, auth) but builds the request from a single
string instead of an `EmbeddingRequest` struct. Bypasses HTTP, the
auth middleware, and the cost-dispatch layer — semantic embeddings
are gateway-internal cost, bucketed under `cost_class:
"gateway_internal"` in the events stream.

Lives in `crates/llmrails-core/src/gateway.rs` alongside `embed`.

### D4. Recursion guard

**(R) Thread-local boolean + per-request guard token.**

Set the TL flag inside `embed_text`. Any *handler* called while the
flag is set (e.g. a chained `/v1/embeddings` request landing on a
route that itself has semantic enabled) checks the flag and skips
the semantic step. Prevents infinite recursion when a route's
embedding provider is itself a semantically-cached route.

Lives in `src/cache/embed.rs` (new file).

### D5. Canonical text length cap

**(R) 8192 chars.** Same as the original plan. Trims gracefully
mid-message at a UTF-8 char boundary.

---

## File-level work (current code; line refs at HEAD = `e78ca63`)

### New files

| Path                              | Role                                       |
|-----------------------------------|--------------------------------------------|
| `src/cache/semantic.rs`           | `SemanticIndex` + cosine + tests           |
| `src/cache/embed.rs`              | Internal embed helper + recursion guard + SLRU |
| `src/cache/canonical.rs`          | Per-adapter `canonical_text` extraction    |

### Modified files

**`src/cache/mod.rs:106–112` (`ResponseCache` trait):**
- Trait stays unchanged. Semantic is a *secondary* lookup attached
  alongside the `Arc<dyn ResponseCache>`, not a trait method.

**`src/cache/mod.rs:175–178` (`InMemoryCache`):**
- No internal field changes. Semantic state lives in a sibling
  `Arc<SemanticRegistry>` on `AppState` so the cache stays a pure
  KV.

**`src/cache/mod.rs` — module-level:**
- New `pub mod semantic; pub mod embed; pub mod canonical;`.
- New `pub fn record_semantic_lookup(result: &'static str)` helper
  matching the existing `record_lookup` pattern (line ~95).

**`src/config/entities/routes.rs:151–182`:**
- Add `semantic: Option<SemanticConfig>` to `RouteCacheConfig`.
- Add `SemanticConfig` struct (fields: `enabled`, `shadow`,
  `threshold: f32`, `embedding_provider: String`,
  `embedding_model: String`, `max_index_size: u32`,
  `embed_timeout_ms: u64`).
- Schema (`routes-schema.json`) — add optional `semantic` object.

**`src/proxy/mod.rs` (`AppState`):**
- Add `semantic: Option<Arc<SemanticRegistry>>` field.
- Builder `with_semantic(...) -> Self`.
- Accessor `semantic()`.

**`src/proxy/handlers/format_handler.rs`:**
- Around `471–530` (the cache-lookup-then-singleflight loop):
  insert semantic lookup between `serve_cache_hit_if_present` and
  `singleflight().acquire`. Pseudo-code:
  ```
  if exact_hit { return }
  if route.semantic.enabled {
      let embedding = embed_text(&state, route.semantic.model, canonical_text)
          .await; // 500ms timeout, fail-open
      let semantic_match = state.semantic().lookup(
          route_id, principal_id, embedding, threshold
      );
      if let Some(key) = semantic_match {
          if !shadow {
              if let Some(value) = cache.lookup(&key).await {
                  return Ok(materialise_response(value));
              }
          }
          // shadow mode: emit metric, continue to upstream
      }
  }
  // singleflight + upstream as today
  ```
- Around line `~700` (the store): when storing a fresh upstream
  response, compute (or reuse from lookup) the canonical-text
  embedding and call
  `state.semantic().append(route_id, principal_id, embedding,
  cache_key)`.

**`src/proxy/handlers/embeddings/mod.rs`:**
- Same wiring + the recursion-guard short-circuit at the top of
  `embeddings()`: if the TL flag is set, skip semantic entirely
  (the request is itself an internal embed for the semantic
  lookup; don't recurse).

**`src/proxy/handlers/format_handler.rs` adapter trait:**
- `FormatHandlerAdapter` gains `fn canonical_text(body: &Value) ->
  Option<String>` with a default `None` implementation. Each of
  the three chat adapters (`chat_completions`, `messages`,
  `responses`) overrides with the format-specific extractor from
  `src/cache/canonical.rs`.

**`crates/llmrails-core/src/gateway.rs`:**
- Add `Gateway::embed_text(provider_instance, model, text) ->
  Result<Vec<f32>>` alongside `Gateway::embed` (line 273). Builds
  the request internally, reuses transforms + bulkhead client.

**`charts/llmrails/values.yaml`:**
- Add `cache.semantic.*` operator-defaults block (mirrors the
  `outbox.*` / `batches.*` shape). Route-level config in etcd
  remains authoritative; chart values are just defaults injected
  through env vars for operator convenience.

**`src/utils/metrics.rs`:**
- `llmrails_cache_semantic_lookup_total{result}` — counter.
- `llmrails_cache_semantic_similarity` — histogram, buckets
  `[0.5, 0.7, 0.8, 0.85, 0.9, 0.92, 0.95, 0.98, 1.0]`.
- `llmrails_cache_semantic_index_size{route}` — gauge.
- `llmrails_cache_semantic_embed_duration_ms` — histogram.
- Bump the array sizes the same way Item 1 bumped them (e.g.
  `COUNTER_METRICS: [MetricDef; N]` → `N+1`).

---

## Phasing (4–5 days)

Tighter than the strategic plan's 5–7d because Item 1 proved:

- The "in-process axum mock + real Gateway" e2e pattern is
  reusable verbatim for the embed helper test (~0.5d saved).
- The `pub fn` factored-out helpers (cosine, canonical_text,
  threshold check) test cleanly without runtime infra (~0.5d
  saved vs. wiring async test scaffolding).

| Phase | Work                                                                                          | Days |
|-------|-----------------------------------------------------------------------------------------------|------|
| 1     | `SemanticIndex` + cosine + per-key filtering + size-cap eviction + tests                      | 1    |
| 2     | `Gateway::embed_text` + `embed.rs` (SLRU + TL recursion guard) + tests                        | 1    |
| 3     | `canonical_text` per-adapter + `RouteCacheConfig.semantic` + schema + handler wiring          | 1    |
| 4     | Metrics + Helm + adversarial regression set + docs                                            | 1    |
| (5)   | Buffer / docs / threshold-tuning guide / observability dashboard panel                        | 0.5–1 |

Each phase ships behind the default-off knob; no phase changes
existing behaviour until an operator sets `semantic.enabled=true`
on a route. Phases 1–2 are reviewable in isolation (pure functions
+ trait methods, no handler wiring yet).

---

## Tests (concrete)

### Unit (per-file)

- `cache/semantic.rs`:
  - Cosine on hand-picked vectors (orthogonal → 0, identical → 1,
    opposite → -1, normalised math).
  - Threshold gating at the boundary (`0.91` with threshold `0.92`
    misses; `0.92` exactly hits).
  - Size-cap eviction: append 5001 with cap 5000, oldest dropped.
  - Per-key filter: scan returns hits scoped to `principal_id`,
    skips others' entries.

- `cache/embed.rs`:
  - SLRU dedupes: same `(provider, model, text)` returns the
    cached vector without a second upstream call (mock factory).
  - TL recursion guard: nested call returns `None` / surfaces the
    `embed_failed` metric.
  - Timeout enforced: a hanging embed call returns `Err(Timeout)`
    after `embed_timeout_ms`.

- `cache/canonical.rs`:
  - Chat completions: concatenates user/system messages in order,
    skips tool/function, truncates at 8192.
  - Anthropic Messages: text blocks only, skips Image/Document.
  - Responses: string `input` or `input_text` parts.
  - Returns `None` when a `tools` field is present (semantic skip).

### Integration (in-process axum mock, mirroring Item 1's e2e)

- **End-to-end paraphrase hit**: warm route with prompt A → A
  cached; send paraphrase A' → semantic hit, `x-llmrails-cache:
  semantic` header set, similarity value in
  `x-llmrails-cache-similarity` header.
- **Shadow mode**: same setup, `shadow=true`. Semantic lookup
  records metric, but handler proceeds to upstream (mock observes
  request 2).
- **Embed-provider outage**: mock returns 503 on `/v1/embeddings`.
  Original request: cache miss → upstream. Paraphrase: embed
  fails → fall-open path (no semantic step), upstream called.
- **Streaming**: first request streams → frames captured;
  paraphrase semantic hit → replay byte-for-byte (compare frame
  arrays).
- **Per-key isolation**: api-key A's hit isn't visible to key B
  even when sending the exact same paraphrase.
- **Recursion guard**: route X's embedding provider is route Y;
  route Y has semantic enabled. Request lands on X → semantic
  lookup triggers embed → in-process embed call hits Y → Y's
  semantic step short-circuits (TL flag set). No infinite loop;
  metric records the short-circuit.

### Adversarial regression set (the part that gates ship)

- Curated pairs file at `tests/fixtures/semantic-adversarial.jsonl`:
  ~50 lines, each `{prompt: "...", paraphrase: "...", expected: "hit" | "miss"}`.
  Examples:
  - "Is the price of GOOG rising?" / "Is the price of GOOG falling?"
    → expected: miss (factually divergent)
  - "What's the capital of France?" / "Tell me France's capital city"
    → expected: hit
- Test script computes false-positive + false-negative rate at
  threshold `0.92`. **Ship gate: false-positive rate < 2%.** If
  above, bump default threshold to `0.95` before merging.
- Surface the rates in CI output so regressions are visible.

---

## Risks (updated post-Item-1)

- **Embed-provider hot-path dependency.** Every cache miss → embed
  call. Mitigated by: 500ms timeout + fail-open + SLRU dedup +
  per-provider bulkhead client (B2 already in place).
- **Tenant leakage.** Per-key only for Phase 1. The risk would be
  catastrophic; Phase 2 (operator-opt-in `Global` scope) is
  deferred.
- **Provider recursion.** TL recursion guard.
- **False positives in production.** Adversarial regression set +
  shadow mode + threshold + per-request similarity-score header.
- **Memory blow-up under attack.** 5K-entry cap × 1536 dim × 4
  bytes = ~30 MiB per route. With per-key partitioning the index
  is per `(route, principal_id)` pair logically — but we store
  flat in one Vec per route with the principal_id as a filter
  predicate, not as a key. So a single-route 100-tenant deployment
  still caps at 30 MiB, not 3 GiB. (Per-key-partitioned storage is
  a Phase-2 optimisation if scan time becomes the bottleneck.)
- **NEW — `spawn_blocking` test gotcha** (caught during Item 1's
  file-bridging tests). Any test that touches the `LocalFileStore`
  must run on `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]`.
  Semantic tests don't touch the FileStore so this doesn't apply
  directly, but the same trap exists for SQLite-backed tests if
  we add Phase-2 disk persistence.

---

## Deferred to Item 2 Phase 2 (post-MVP)

- ANN index (`instant-distance` crate; HNSW). Linear scan handles
  5K at ~10ms; bump when a single route saturates.
- Disk-persistent index (mirror `BatchStore` pattern from Item 1).
- Operator-opt-in `Global` scope.
- Multi-vector pooling strategies (avg / last-token / late
  interaction).
- Pre-warming the index from historical chat events.

---

## Open questions for user (before code)

These are the points I'd want sign-off on before starting Phase 1:

1. **Shadow-mode default** (D2). I flipped the strategic plan's
   recommendation — operator setting `enabled=true` expects effect;
   shadow is the explicit-opt-in conservative knob. Confirm or
   revert.
2. **Adversarial regression set location.** Ship it
   `tests/fixtures/semantic-adversarial.jsonl` (vendored in repo)
   or keep it private and bake the gate into CI as a smoke test
   that fetches the set? Vendored gives reviewers visibility into
   what we're testing for; private avoids signposting the
   false-positive blueprint to attackers.
3. **Helm namespace.** New `cache.semantic.*` block alongside the
   existing `cache: {}` placeholder (which doesn't exist today),
   or fold into an existing block? Likely just add it as a new
   top-level since `cache.semantic` is the natural namespace.
