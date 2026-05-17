# llmrails — Tier 4 implementation plan

Snapshot at `9eaef93` on `main`. Three independent strategic items, each
1–2 weeks. They share no code and can be sequenced or parallelised at
will. This plan is file-level. Phasing inside each item is sized so
Phase 1 ships behind a default-off knob and proves the shape before
the heavier phases land.

Recommended sequencing (independent, but if forced to pick):
**Item 1 → Item 3 → Item 2.** Item 1 (batch runtime) is the highest
operator-asked-for win and unlocks file-heavy workflows. Item 3
(non-OpenAI multimodal) builds on the file_id resolution work that
Item 1 introduces. Item 2 (semantic cache) is risky and benefits
from being last — by then we'll have more production traffic data
to tune the threshold against.

---

## Item 1 — Cross-provider batch runtime (1–2 wk)

### Goal

Expose the OpenAI Batch API shape and translate it to provider-native
batch APIs so customers can run async, discounted bulk inference
across providers behind a single endpoint.

### Out of scope (this iteration)

- Vertex / Gemini batch — requires the native Gemini adapter from
  Item 3. Defer to a Phase 5 follow-up.
- Cross-provider job sharding (one logical batch fanned out to
  multiple providers). Single-provider per batch only.
- Streaming results — batch is request/response, not SSE.

### HTTP surface

OpenAI-compatible:
- `POST /v1/batches` — submit. Body: `{ input_file_id, endpoint,
  completion_window, metadata? }`.
- `GET /v1/batches/{id}` — status.
- `GET /v1/batches?after=&limit=` — list.
- `POST /v1/batches/{id}/cancel` — cancel.

Reuses existing `/v1/files` for `input_file_id` / `output_file_id` /
`error_file_id`. No new file surface.

### Provider mapping

| Provider  | Native API                             | Notes |
|-----------|----------------------------------------|-------|
| OpenAI    | `/v1/batches` (passthrough)            | Phase 1 — passthrough + state mirror. |
| Anthropic | `/v1/messages/batches`                 | Phase 3 — Message Batches; up to 100k requests / 24h window. |
| Bedrock   | `CreateModelInvocationJob` + S3        | Phase 4 — needs customer-owned S3 bucket. |
| Gemini    | `batchPredict` (Vertex AI)             | Deferred — depends on Item 3's native Gemini adapter. |

### Architecture

Batch is **not** request/response — it's a long-lived job with
external state. Don't extend `FormatHandlerAdapter`. Sibling trait:

```rust
// src/batches/adapter.rs
#[async_trait]
pub trait BatchAdapter: Send + Sync {
    async fn submit(&self, job: &BatchJob, input: BatchInput) -> Result<UpstreamId>;
    async fn poll(&self, upstream_id: &str) -> Result<UpstreamStatus>;
    async fn cancel(&self, upstream_id: &str) -> Result<()>;
    async fn fetch_results(&self, upstream_id: &str) -> Result<BatchResults>;
}
```

### Files (new)

- `src/batches/mod.rs` — public surface, `BatchJob` / `BatchStatus`
  state machine, `BatchRuntime` orchestrator.
- `src/batches/store.rs` — SQLite-backed `BatchJobStore`, reusing the
  `outbox.rs` pattern: `Arc<Mutex<Connection>>` + `spawn_blocking`,
  WAL + `synchronous=NORMAL`. Schema: `id, upstream_id, provider,
  api_key_id, input_file_id, output_file_id?, error_file_id?, status,
  created_unix_ms, updated_unix_ms, completion_window_unix_ms,
  request_counts_json`.
- `src/batches/adapter.rs` — trait + types above.
- `src/batches/adapters/openai.rs` — passthrough.
- `src/batches/adapters/anthropic.rs` — Message Batches translator.
- `src/batches/adapters/bedrock.rs` — S3-staged jobs.
- `src/batches/poller.rs` — supervised polling loop, one task per
  active job; uses `utils::supervisor::spawn_supervised`.
- `src/batches/translate.rs` — line-format translation: each line of
  the input file (JSONL) is an OpenAI-shape request; per-provider
  translation reuses the existing format-adapter shape.
- `src/proxy/handlers/batches/mod.rs` — HTTP handlers (`submit`,
  `get`, `list`, `cancel`).

### Files (existing — touch points)

- `src/proxy/mod.rs:137–229` — wire four new routes in `create_router`.
  Same auth+trace middleware stack as other endpoints.
- `src/config/entities/providers.rs:22–91` — add
  `batch: Option<BatchCapability>` to provider config variants
  that support batch (OpenAI, Anthropic, Bedrock). `BatchCapability`
  carries provider-specific bits — Bedrock needs `s3_input_bucket`,
  `s3_output_bucket`, `s3_role_arn`.
- `src/config/entities/routes.rs` — new `RouteBatch` entity (sibling
  to `Route`), since batch jobs don't map onto request-shape routes.
  Keys it by endpoint path (`/v1/chat/completions`) and binds to a
  provider + model.
- `src/files/mod.rs` — no surface change; batch reads input files via
  `FileStore::content()` and writes outputs via `FileStore::put()`.
- `src/proxy/handlers/files/mod.rs` — per-key quota path already
  counts batch output files (they go through `FileStore::put`); add
  a `purpose: batch_output` tag for visibility.
- `src/state.rs` (or wherever `AppState` lives) — embed
  `Option<Arc<BatchRuntime>>`. Boot path constructs it when
  `LLMRAILS_BATCH_PATH` is set (mirrors `LLMRAILS_OUTBOX_PATH`).
- `src/main.rs` / boot sequence — on startup call
  `BatchRuntime::replay_pending` to resume active jobs (mirrors
  `EventBus::replay_pending`).

### Persistence + crash recovery

Reuse outbox pattern verbatim. Storage path
`LLMRAILS_BATCH_PATH=/var/lib/llmrails/batches.db`; on boot the
runtime loads all non-terminal jobs, re-attaches the poller to each.
A crashed gateway loses no batch state — `upstream_id` is what the
provider tracks, we just remember the mapping.

### State machine

```
validating → queued → in_progress → finalizing → completed
                                  ↘ failed
                                  ↘ cancelled
                                  ↘ expired
```

Mirror OpenAI's exact strings so existing client libraries don't
need a shim. `validating` is gateway-side only (input file lookup,
JSONL parse); the moment we hand off to upstream we move to
`queued` and start polling.

### Polling cadence

Backoff schedule per job: 5s → 15s → 30s → 60s, capped at 120s once
in_progress. Tunable via `LLMRAILS_BATCH_POLL_INTERVAL_SECONDS` and
`...MAX_INTERVAL`. Supervised — restart on panic via
`spawn_supervised`.

### Cost / blast radius

- Poller is one task per active job. At 1000 concurrent batches
  this is 1000 tokio tasks — fine.
- Input/output file round-trips can be large. Stream them; never
  buffer the full file. Bedrock S3 staging is a special case —
  reads from `FileStore`, writes to customer S3 (or our managed S3
  if `s3-files` feature is on and the bucket is owned by us).

### Helm

```yaml
batches:
  enabled: false                        # default OFF
  path: /var/lib/llmrails/batches.db
  pollIntervalSeconds: 30
  maxIntervalSeconds: 120
  persistence:
    enabled: false
    size: 10Gi
    storageClass: ""
    accessModes: [ReadWriteOnce]
```

When `persistence.enabled=true` the workload uses the same
`StatefulSet` switch as outbox — extends the existing
`volumeClaimTemplates` rather than adding a new one (one
StatefulSet holding both outbox + batches DB on the same PVC).

### Metrics

- `llmrails_batch_jobs_total{provider, terminal_status}` — counter,
  incremented on terminal transitions (completed/failed/cancelled/
  expired).
- `llmrails_batch_jobs_active{provider, status}` — gauge.
- `llmrails_batch_poll_total{provider, result}` — counter
  (success / transient_failure / hard_failure).
- `llmrails_batch_job_duration_seconds{provider, terminal_status}`
  — histogram, terminal jobs only, buckets `[60, 300, 1800, 3600,
  14400, 86400]`.
- `llmrails_batch_input_bytes_total{provider}` /
  `llmrails_batch_output_bytes_total{provider}` — counters.

Label cardinality: `provider` is bounded (~5), `status` is bounded
(~7). Safe.

### Tests

Unit:
- State-machine transitions reject illegal moves
  (`completed → in_progress`, etc.).
- Store crash recovery: write 3 jobs, drop store, reopen, all 3
  reload with original `upstream_id`s.
- Backoff schedule produces expected intervals at attempt N.
- JSONL parser rejects malformed lines with per-line error codes.

Integration:
- OpenAI passthrough end-to-end against a mock OpenAI server
  (httpmock).
- Anthropic translation: JSONL of `/v1/chat/completions` requests
  → Message Batches submission shape → result fan-back to
  `/v1/chat/completions`-shaped JSONL output file.
- Bedrock S3 staging: input → S3 PUT → CreateModelInvocationJob →
  S3 GET → output file.

Failure-mode:
- Kill gateway mid-poll, restart, ensure job resumes.
- Upstream 5xx during poll → exponential backoff, not job failure.
- Upstream 4xx during submit → job moves to `failed` with
  structured error in `errors_file_id`.
- API-key quota exceeded mid-batch (output file write) → job moves
  to `failed`, partial output preserved.

### Phasing (10 days)

| Phase | Work                                                | Days |
|-------|-----------------------------------------------------|------|
| 1     | OpenAI passthrough + store + handlers + boot replay | 2.5  |
| 2     | Supervised poller + state machine + metrics + Helm  | 1.5  |
| 3     | Anthropic Message Batches adapter + translator     | 2.5  |
| 4     | Bedrock S3 adapter + integration test               | 3    |

### Risks

- **Per-key billing** — batch results need to attribute spend to the
  submitting API key, not a route default. The job row already
  carries `api_key_id`; ensure the cost-dispatch path reads from
  there, not from `request_ctx` (which is absent for poller-driven
  emissions).
- **Bedrock S3 ownership** — we don't manage the customer's S3
  bucket. The `BatchCapability` config carries `s3_role_arn` that
  the gateway assumes via STS; misconfiguration there fails the
  submission early with a clear 400. Helm doc must call this out.
- **Anthropic atomic delivery** — Message Batches return all
  results in one payload after the 24h window. For very large
  batches the response can be GB-scale. Stream the parse + per-line
  write into the output file; never hold the full result in memory.
- **Cancellation race** — provider may complete a job between our
  `cancel` call and their ack. State machine treats this as
  `completed`, not `cancelled`, and surfaces a warning in
  `request_counts.cancelled_after_completion`.

---

## Item 2 — Semantic cache (~1 wk; risky)

### Goal

On a response-cache miss, look up semantically-similar past requests
via embedding similarity, and return the matched cache entry if
similarity ≥ threshold. Behind a route-level opt-in.

### Why it's risky (and what default-off means here)

False-positive hits return wrong answers — a paraphrase that's
semantically near but factually distinct (e.g. "is the price of X
falling?" vs "is the price of X rising?") will collide. Threshold
tuning is workload-specific. Default-off, opt-in per route only.
Every semantic hit must surface `x-llmrails-cache: semantic` and
the matched similarity score, so debugging is possible without
re-running the request.

### Design boundary

The semantic index is a **secondary lookup**, never a write-path
participant — exact-match cache continues to work as today. Order
in `format_handler`:

1. Build exact key → lookup `InMemoryCache` → return if hit.
2. **(new)** If route has semantic enabled and exact miss → embed
   canonical query → scan semantic index → return matched entry if
   similarity ≥ threshold.
3. Singleflight acquire → upstream fetch → store in cache → append
   `(embedding, key)` to semantic index.

### Files (new)

- `src/cache/semantic.rs` — `SemanticIndex` (linear scan, capped at
  `max_index_size` entries), `cosine_similarity` (f32), eviction
  hook synced with `InMemoryCache`'s FIFO.
- `src/cache/embed.rs` — internal `embed(provider, model, text) →
  Vec<f32>` helper. **Bypasses HTTP** — calls the embeddings adapter
  directly. Carries its own tiny SLRU keyed by
  `sha256(provider:model:text)` to avoid embedding the same text
  twice when a cache miss thunders herds.

### Files (existing — touch points)

- `src/cache/mod.rs`:
  - `InMemoryCache` gets `semantic: Option<Arc<SemanticIndex>>` field.
  - `store(key, value)` calls `semantic.append(embedding, key)` if
    set. The embedding is computed by the caller (format_handler)
    and passed alongside the value — `store` itself stays pure
    storage.
  - On FIFO eviction, the evicted key is also removed from the
    semantic index. Linear scan to find the entry; acceptable at
    10K cap.
- `src/cache/mod.rs:317–349` — `build_cache_key` unchanged.
  Semantic lookup operates on the canonical *text*, not the hash.
- `src/config/entities/routes.rs` — extend `RouteCacheConfig`:
  ```rust
  pub struct RouteCacheConfig {
      // existing fields...
      pub semantic: Option<SemanticConfig>,
  }
  pub struct SemanticConfig {
      pub enabled: bool,
      pub threshold: f32,                  // 0.0–1.0, default 0.92
      pub embedding_provider: String,      // route name to call
      pub embedding_model: String,
      pub max_index_size: u32,             // default 5000
      pub embed_timeout_ms: u64,           // default 500
  }
  ```
- `src/proxy/handlers/format_handler.rs`:
  - Around line 454–471 (exact lookup) insert the semantic lookup
    step after exact miss, before singleflight `acquire`.
  - Around line 675–700 (store), after the existing `store(key,
    value)` call, also `semantic.append(embedding, key)` if the
    embedding was successfully computed for this request.
- `src/proxy/handlers/embeddings/mod.rs:130–151` — same wiring, but
  guarded by "don't semantic-cache an embeddings request that's
  itself feeding the semantic cache" (provider-loop protection,
  see Risks below).

### Canonical text extraction

For each format adapter, define a `canonical_text(body) → String`
method (default impl, overridable per adapter):

- **Chat completions**: concatenate `messages[*].content` for roles
  in `{user, system}` in order, joined by `\n`. Skip `tool` /
  `function` messages (orthogonal noise). Truncate to 8192 chars.
- **Messages (Anthropic)**: same shape, different field names.
  Extract `text` from any `Text` content blocks; ignore `Image` /
  `Document` blocks (they don't embed cleanly via text models).
- **Responses (OpenAI)**: `input` if string, else `input_text` parts
  from `input_messages`.

This is part of the adapter trait so format-specific quirks live
with the adapter.

### Embedding internals

`gateway.embed_internal` calls the embeddings provider/adapter
**directly**, bypassing:
- HTTP routing (no `/v1/embeddings` recursion).
- Auth middleware (uses the *route's* configured api-key context,
  not the caller's).
- Cost-dispatch (semantic embeddings are gateway-internal cost,
  bucketed under `cost_class: "gateway_internal"` in the events
  stream, attributable to the route owner).

Embed cache: small SLRU (e.g. 1000 entries), keyed by
`sha256(provider:model:text)`, value `Vec<f32>`. Lifetime: tied to
`SemanticIndex`. Survives `InMemoryCache` evictions.

### Per-key scoping

Mirror Tier-3 per-key cache scoping. Semantic index entries carry
`principal_key_id: Option<String>`. When scope is `PerApiKey`, scan
filters to entries whose `principal_key_id` matches; when `Global`,
no filter. Without this, semantic cache leaks responses across
tenants — same risk that motivated Tier-3 per-key scoping.

### Streaming hits

Semantic hits replay `stream_frames` exactly like exact-match hits
— no change in the SSE replay path. The cache value structure
already carries `Option<Vec<CachedSseFrame>>`.

### Helm

```yaml
cache:
  semantic:
    enabled: false                       # default OFF
    threshold: 0.92
    embeddingProvider: "openai"
    embeddingModel: "text-embedding-3-small"
    maxIndexSize: 5000
    embedTimeoutMs: 500
```

(Route-level config in etcd remains authoritative; this is just
operator defaults.)

### Metrics

- `llmrails_cache_semantic_lookup_total{result}` — `hit` /
  `below_threshold` / `embed_failed` / `disabled`.
- `llmrails_cache_semantic_similarity` — histogram, buckets
  `[0.5, 0.7, 0.8, 0.85, 0.9, 0.92, 0.95, 0.98, 1.0]`. Captures
  the top-candidate similarity on every semantic lookup, hit or
  miss — operators tune threshold from this distribution.
- `llmrails_cache_semantic_index_size` — gauge per route (label:
  `route`; route cardinality is bounded by config so this is safe).
- `llmrails_cache_semantic_embed_duration_ms` — histogram.

### Tests

Unit:
- Cosine similarity correctness on hand-picked vectors.
- Threshold gating: similarity = 0.91 with threshold 0.92 → miss.
- FIFO sync: append 10001 entries with cap 10000, oldest evicted
  from both `InMemoryCache` and the semantic index in lockstep.
- Per-key scope: same vector under two principals returns hits
  scoped to each principal.

Integration:
- End-to-end: warm route with prompt A, send paraphrase A'; assert
  `x-llmrails-cache: semantic` header + matched similarity score
  in `x-llmrails-cache-similarity` (new) header.
- Embedding-provider outage: lookup fails open → falls through to
  upstream call, not 500.
- Streaming hit replays `stream_frames` byte-for-byte identical to
  exact hit.

Adversarial (the part that catches the risk):
- Curated pairs — semantically near, factually divergent. Document
  the false-positive rate at default threshold 0.92. If > 2% in
  this regression set, bump default to 0.95 before shipping.
- Tool-call request paraphrases — tool args are orthogonal to
  natural-language paraphrase; ensure tool-call requests don't
  semantic-cache (skip canonical-text extraction when the request
  carries a `tools` field).

### Phasing (5–7 days)

| Phase | Work                                                  | Days |
|-------|-------------------------------------------------------|------|
| 1     | `SemanticIndex` + cosine + tests                      | 1    |
| 2     | `embed_internal` + embed-cache + canonical-text       | 1.5  |
| 3     | format_handler wiring + per-key scope                 | 1    |
| 4     | embeddings handler wiring + metrics + Helm + adversarial regression set | 1.5  |
| 5     | Docs + threshold-tuning guide + observability dashboard panel | 1    |

### Risks

- **Embedding-provider dependency on hot path** — every cache miss
  becomes an embedding call. Mitigate: 500 ms timeout, fail-open
  (skip semantic, proceed to upstream); embed SLRU absorbs
  duplicate-request thundering herd.
- **Tenant leakage** — without per-key scope, semantic cache is a
  cross-tenant data leak. Make per-key the only supported scope
  for Phase 1; revisit `Global` scope later when there's a clear
  ask.
- **Provider recursion** — if the semantic cache's
  `embedding_provider` route ALSO has semantic cache enabled, you
  get infinite recursion. `embed_internal` carries a thread-local
  recursion guard; second-level entry returns `embed_failed`.
- **False positives in production** — ship with a "shadow mode"
  knob (`SemanticConfig.shadow: bool`, default false) that does the
  lookup but doesn't return the hit — only emits the metric. Lets
  operators measure hit-rate before flipping the switch.

### Defer to a Phase 2 (post-MVP)

- ANN index (HNSW) — linear scan handles 5K entries (~10 ms at
  768-dim f32) but doesn't scale. Add when a single route's index
  consistently saturates the cap. Use `instant-distance` crate
  (HNSW, no_std-friendly, pure Rust).
- Disk-persistent index — today the index is in-memory only, lost
  on restart. Add SQLite or sled persistence once production
  operators ask.
- Multi-vector per entry — average pooling vs. last-token vs.
  late-interaction. Single-vector for now.

---

## Item 3 — Non-OpenAI multimodal (1–2 wk per provider)

### Goal

Extend image / document / file inputs to providers whose native
shape isn't OpenAI's. Today only chat-completions vision (image
URLs) works against OpenAI; Anthropic Messages supports images via
base64-data-URL only; Bedrock rejects all multimodal; Gemini reaches
us via OpenAI-compat mode only.

### Scope (Phase 1 + 2 land; Phase 3 deferred)

| Provider              | Today                              | This work                          | Phase |
|-----------------------|------------------------------------|------------------------------------|-------|
| Anthropic Messages    | base64 images only                 | + URL images + Document blocks     | 1     |
| Bedrock Converse      | text only (rejects images)         | + image content blocks             | 2     |
| Gemini native         | OpenAI-compat only (no native adapter) | new native adapter w/ inlineData / fileData | 3 (deferred) |

The shared infrastructure for all three is **file_id resolution** —
dereferencing `file_id` references in request bodies via the
existing `FileStore`. Build that once and reuse.

### Shared infra — file_id resolver

New helper, used by every multimodal-capable adapter:

```rust
// crates/llmrails-core/src/multimodal/resolver.rs
pub struct FileResolver<'a> {
    store: &'a dyn FileStore,
    principal: &'a str,
    cache: HashMap<String, Bytes>,       // dedupe per request
    bytes_inlined: u64,
    max_bytes: u64,                      // route ceiling
}

impl FileResolver<'_> {
    pub async fn resolve(&mut self, file_id: &str) -> Result<Bytes>;
}
```

- Per-request cache so the same `file_id` referenced twice (rare
  but possible) only reads once.
- `bytes_inlined` enforces a per-route ceiling so a single request
  can't inline 200 MB into a Bedrock Converse body.
- Per-key scope check: rejects file_ids belonging to a different
  api key (403) — `FileStore::usage_for_api_key`-style lookup but
  on metadata, not bytes.

Wired into adapter `to_hub()` translations: when an OpenAI request
carries `image_url: { url: "file:<file_id>" }` or `file_id` directly,
the adapter calls `resolver.resolve(file_id)` and substitutes inline
bytes.

URL scheme decision: extend `image_url.url` to recognise
`file:<file_id>` as a gateway-managed reference. Existing `http://`
/ `https://` / `data:` schemes continue to work.

### Phase 1 — Anthropic Messages (2–3 d)

**Files:**

- `crates/llmrails-core/src/types/anthropic.rs:147–151` —
  `ImageSource` today is `{ type: "base64", media_type, data }`.
  Extend:
  ```rust
  pub enum ImageSource {
      Base64 { media_type: String, data: String },
      Url { url: String },               // Anthropic added URL support in 2024
  }
  ```
  Tagged by `type` field — `base64` vs `url`.
- `crates/llmrails-core/src/types/anthropic.rs:109–143` — add
  `Document` variant to `AnthropicContentBlock`:
  ```rust
  Document { source: DocumentSource, cache_control: Option<...> }
  ```
  with `DocumentSource` similar to `ImageSource` (base64 or URL,
  media_type `application/pdf`).
- `crates/llmrails-core/src/formats/anthropic_messages.rs:766` —
  `openai_image_url_to_anthropic_source` currently rejects
  external URLs and only accepts data URLs. Replace with:
  - `data:` URL → `ImageSource::Base64`
  - `http(s)://` URL → `ImageSource::Url` (Anthropic resolves
    server-side)
  - `file:<file_id>` → resolver.resolve() → `ImageSource::Base64`
- `crates/llmrails-core/src/formats/anthropic_messages.rs:752` —
  `anthropic_source_to_openai_image_url` gains the URL → URL
  passthrough path.

**Tests:**

- URL image happy path (mock upstream sees the URL form).
- Data-URL image happy path (existing test, ensure no regression).
- `file:<file_id>` resolution against `LocalFileStore`.
- File belonging to a different api key → 403 with
  `forbidden_file_access` error code.
- File over the per-route inline ceiling → 413 with
  `multimodal_payload_too_large`.
- Document block round-trip (PDF bytes preserved).

### Phase 2 — Bedrock Converse (3–4 d)

**Files:**

- `crates/llmrails-core/src/types/bedrock.rs:99–111` —
  `ContentBlock` gains `Image { image: BedrockImageBlock }`. Bedrock
  Converse shape:
  ```rust
  pub struct BedrockImageBlock {
      pub format: String,                 // "png", "jpeg", "gif", "webp"
      pub source: BedrockImageSource,     // { bytes: <base64> }
  }
  ```
  Bedrock only accepts inline bytes (no URLs).
- `crates/llmrails-core/src/providers/bedrock/transform.rs:468` —
  replace the rejection with translation:
  - `ContentPart::ImageUrl { image_url }`:
    - If `image_url.url` starts with `data:` → decode base64 →
      `BedrockImageBlock`.
    - If `http(s)://` → fetch via reqwest (use per-provider bulkhead
      client from B2) → bytes → `BedrockImageBlock`.
    - If `file:<file_id>` → resolver.resolve() → bytes →
      `BedrockImageBlock`.
  - Infer `format` from media_type / Content-Type / magic-bytes.
    Reject unknown formats with a clear 400.

**Tests:**

- Image happy path with data URL.
- Image happy path with file_id.
- Image happy path with external HTTPS URL (mock fetch).
- Unsupported format (BMP, TIFF) → 400 with `unsupported_image_format`.
- Inline ceiling enforcement (same as Anthropic).
- Anthropic-on-Bedrock model receives image correctly (regression
  check — Bedrock-Claude is a common path).

### Phase 3 — Gemini native adapter (deferred; 5–7 d when scheduled)

**Why deferred**: the existing `/v1beta/openai` compat path
(`crates/llmrails-core/src/providers/gemini.rs:33`) covers chat and
embeddings. Native adapter adds multimodal (inlineData / fileData),
function calling fidelity, and the Files API integration. Worth
doing, but no operator has asked for it yet — only do this when
someone needs Gemini multimodal specifically.

**Sketch (when revived):**

- `crates/llmrails-core/src/providers/gemini_native.rs` — new
  provider entry, `provider_type() = "gemini-native"`. Distinct
  registry entry from `gemini` so operators can run both side by
  side during migration.
- `crates/llmrails-core/src/formats/gemini.rs` — translator.
  Gemini's `Content` shape:
  ```
  { role: "user" | "model", parts: [
      { text: "..." } |
      { inlineData: { mimeType, data } } |
      { fileData: { mimeType, fileUri } } |
      { functionCall: ... } |
      { functionResponse: ... }
  ]}
  ```
- `fileData.fileUri` integration: when a request carries
  `file_id`, the adapter can either inline (small files) or upload
  to Google's Files API and use `fileUri`. Phase-3a is inline only;
  Phase-3b adds Files API integration.
- Authentication is `x-goog-api-key` (same as compat mode) for the
  generativelanguage.googleapis.com endpoint, or service-account
  OAuth for Vertex (`aiplatform.googleapis.com`).

### Metrics

- `llmrails_multimodal_resolve_total{kind, result}` — `kind ∈
  {file_id, http_url}`, `result ∈ {success, not_found, forbidden,
  too_large, fetch_failed}`.
- `llmrails_multimodal_inlined_bytes_total{provider}` — counter.
- `llmrails_multimodal_resolve_duration_ms{kind}` — histogram.

### Route config

`RouteMultimodal` (new, on `Route`):
```rust
pub struct RouteMultimodal {
    pub enabled: bool,                     // default true (no behavior change for text-only routes)
    pub max_inline_bytes_per_request: u64, // default 25 MiB (Anthropic-friendly)
    pub allow_external_urls: bool,         // default true
    pub allow_file_refs: bool,             // default true
}
```

Sane defaults so existing routes keep working unchanged. The
`max_inline_bytes_per_request` ceiling is what protects against
the "200 MB into Bedrock Converse" footgun.

### Phasing (5–7 days for Phases 1+2; Phase 3 deferred)

| Phase | Work                                                       | Days |
|-------|------------------------------------------------------------|------|
| 0     | Shared `FileResolver` + tests + route config               | 1    |
| 1     | Anthropic URL images + Document blocks + file_id refs      | 2    |
| 2     | Bedrock Converse image content + tests                     | 2.5  |
| 3     | (deferred) Gemini native adapter                           | 5–7  |

### Risks

- **Wire-size blowup** — inlining a 25 MB image into every retry
  attempt is expensive. The provider client (B2 bulkhead) already
  has retry policy; ensure the resolved bytes are cached on
  `request_ctx` and not re-resolved per retry attempt.
- **Anthropic URL fetching** — Anthropic fetches server-side, which
  means private URLs (e.g. signed S3) need their query strings
  preserved. Make sure we don't strip URL params during translation.
- **Bedrock format detection** — magic-bytes fallback for missing
  Content-Type. Use the `infer` crate for this.
- **External-URL fetch as an SSRF vector** — if `allow_external_urls`
  is on, an attacker can ask Bedrock to fetch `http://169.254.169.254/`.
  Anthropic does this server-side (not our problem). Bedrock does
  not — we fetch and inline. Run external-URL fetches through a
  hardened HTTP client: deny private/loopback CIDRs, 5s timeout,
  10 MB max body, no redirects to private networks.

---

## Cross-cutting work (applies to all three items)

### Provider config schema validator

Each new etcd entity (`BatchRoute`, `SemanticConfig`,
`RouteMultimodal`) gets a schema validator following the existing
pattern in `src/config/schema.rs`. Bumps the schema version field;
operators get a clear error if they push invalid config.

### Boot-sequence integration

Add three new boot steps to `src/main.rs`:
1. After `EventBus::replay_pending`: `BatchRuntime::replay_pending`
   if `LLMRAILS_BATCH_PATH` is set.
2. After cache construction: warm `SemanticIndex` from disk if
   persistence is added in a later phase (today: no-op).
3. No new boot step for multimodal — it's per-request, no
   long-lived state.

### Docs

- `docs/features/batches.md` — new page, covers OpenAI-compatible
  API, provider matrix, S3 setup for Bedrock, observability.
- `docs/features/semantic-cache.md` — new page, threshold-tuning
  guide, shadow-mode workflow, false-positive risks called out
  prominently.
- `docs/providers/anthropic.md` — update with URL images +
  Document blocks.
- `docs/providers/bedrock.md` — update with multimodal section.
- `docs/internals/` — no internals docs needed for any of this;
  the existing patterns (outbox, format adapter, cache trait) are
  already documented.

### Release sequencing

Each item is independently shippable behind a default-off knob.
Suggested release tags:

- **v0.3.0** — Item 1 (batch runtime). Major feature, default-off.
- **v0.3.1** — Item 3 Phases 1+2 (Anthropic + Bedrock multimodal).
  Defaults preserve existing behaviour; risk is mostly in the
  resolver hot path.
- **v0.4.0** — Item 2 (semantic cache). Default-off, but the
  on-by-route behaviour and false-positive risk warrants its own
  release cycle for observation.

### Pre-merge checklist (every phase)

- `cargo fmt --check` (the `9eaef93` retro noted this was missed
  locally — bake it in)
- `cargo build --features wasm-plugins,s3-files` (the feature
  combo that broke at 3.B.4)
- `cargo test --features wasm-plugins,s3-files`
- `cargo audit`
- Helm smoke (fresh-install + upgrade) — already in CI

---

## Open questions for the user

1. **Batch — Bedrock S3 ownership.** Do we expect operators to bring
   their own S3 bucket, or do we offer to manage one (extending the
   `s3-files` feature)? The plan above assumes BYO; managed adds
   complexity but eases onboarding.
2. **Semantic cache — shadow mode as default rollout path?** I've
   planned shadow mode as a knob; if you'd rather skip it and rely
   on the threshold-tuning histogram alone, it saves a small bit of
   work. (My recommendation: keep shadow mode — false positives in
   production are very expensive trust to repair.)
3. **Multimodal — Gemini native, schedule it or strictly defer?**
   Phase 3 is sized at 5–7 d. If there's a customer ask, it bumps
   ahead of semantic cache.
4. **Per-key scope on batch jobs.** A batch submitted by api key A
   referencing an input file owned by api key B — reject (current
   plan) or allow with explicit grant (more flexible, more code)?
