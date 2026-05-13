# llmrails Development Plan

A phased plan to close the gap between current llmrails and a full enterprise-grade AI gateway. Each phase lists work packages, each package lists concrete subtasks with rough engineer-week sizing (e-w), dependencies, acceptance criteria, and where to skip / buy instead of build.

## How to read this document

- **Sizing** is engineer-weeks (e-w) for one senior engineer working on backend Rust + (where noted) TypeScript UI. Multiply by ~1.4 for unfamiliar territory.
- **Dep** = depends on this earlier subtask landing.
- **Cut** = drop this if budget is tight or audience is small.
- **Buy** = third-party service / library does this better; don't reinvent.
- **AC** = acceptance criteria (what "done" means).
- **Risk** = what's likely to bite. Address up front, not late.

## Sequencing principles

1. Lay the **plugin spine** and **event ledger** first. Every feature later is a plugin that writes events. Without these, you'll re-thread the request path five times.
2. Ship **table-stakes** (routing, cost tracking, request logs) before bespoke features. These are the "is this a real gateway" bar.
3. Within a phase, work backend → admin API → UI. The stub UI pages from the IA mirror get progressively wired.
4. Each phase ends with a docs + migration pass before moving on. Don't accumulate doc debt.

---

# Phase 0 — Foundations (1.5–2 months)

The work in Phase 0 has no user-visible feature. It exists to make Phases 1–5 cheaper. Resist the urge to ship a vertical feature first; you'll pay for it.

## 0.1 Plugin / hook framework (3 e-w)

Today `src/proxy/hooks/{authorization,observability,rate_limit}` are hard-wired into the request path. Make them first-class plugins.

### Subtasks

- **0.1.1** Define `Plugin` trait with lifecycle hooks: `on_request_received`, `on_route_resolved`, `pre_upstream`, `on_upstream_chunk` (streaming), `post_upstream`, `on_error`. (0.5 e-w)
- **0.1.2** Define `PluginContext`: mutable request, resolved route, key, model, provider, span, ledger sink, cancellation token. (0.5 e-w)
- **0.1.3** Plugin registry: name → instance, with priority + scope (global / per-route / per-key). Loaded from etcd `/plugins/`. (0.5 e-w)
- **0.1.4** Refactor existing hooks (`authorization`, `observability`, `rate_limit`) into plugins. Behavior must not change. (1 e-w)
- **0.1.5** Add short-circuit semantics: a plugin can return `Decision::Reject(reason)` to abort upstream call; `Decision::Replace(response)` to short-circuit with a synthetic response (caching uses this).
- **0.1.6** Document plugin author API in `docs/internals/plugins.md` with two example plugins.

### Dep
None. This is the foundation.

### AC
- Existing rate-limit, auth, otel tests pass unchanged.
- New synthetic test: a plugin that injects `x-debug` header on every response, loaded purely from etcd config without code change to the binary.

### Risk
- Async lifetime soup. Use `Arc<dyn Plugin>` + owned context. Don't try to be too clever with refs.

---

## 0.2 Event / cost ledger (3 e-w)

Single append-only stream of request events. Drives cost tracking, budgets, LLM logs, audit, and any future analytics.

### Subtasks

- **0.2.1** Event schema (Rust struct + JSON Schema): `request_id`, `ts_start`, `ts_end`, `key_id`, `model_id`, `provider_id`, `endpoint`, `prompt_tokens`, `completion_tokens`, `cached_tokens`, `cost_usd`, `latency_ms`, `status`, `error_code`, `http_status`, `request_bytes`, `response_bytes`, `cache_hit`, `guardrail_action`. (0.5 e-w)
- **0.2.2** Pluggable sink trait: `EventSink::emit(Event)`. Default impls: `ClickHouseSink`, `PostgresSink`, `LocalFileSink`, `NoopSink`. (1 e-w)
- **0.2.3** Async batched writer with backpressure (channel + flush every N events or T ms). Never blocks the request path. (1 e-w)
- **0.2.4** ClickHouse migration: `request_events` table partitioned by day. (0.25 e-w)
- **0.2.5** Read API (admin-side): aggregations per key/model/period. (0.5 e-w)
- **0.2.6** Document the schema as a stable contract in `docs/internals/event-schema.md`.

### Dep
0.1 (plugin spine emits events; the observability plugin owns this).

### AC
- 10k req/s sustained on the proxy with the sink enabled, no measurable latency overhead (p99 within 1 ms of disabled baseline).
- ClickHouse `system.parts` shows healthy batch sizes (not one row per part).
- After 24h of traffic, aggregate spend matches sum of per-request `cost_usd` to within rounding.

### Risk
- ClickHouse becoming a hard dep. Mitigate: `NoopSink` is the default; ClickHouse is opt-in via config.

### Buy
- ClickHouse Cloud / Aiven for the storage. Don't self-host unless you must.

---

## 0.3 Provider abstraction hardening (2 e-w)

Today the proxy calls each provider with vendored client code. To support cost tracking, routing, and pricing across 17 providers, normalize the surface.

### Subtasks

- **0.3.1** Pricing table: per provider+model, input/output/cached/batch USD per 1M tokens. Loaded from a versioned `pricing.json` (vendored) + override entity in etcd. (1 e-w)
- **0.3.2** Token counting normalization: each provider returns `Usage { prompt, completion, cached_prompt, reasoning }`. Backfill from response body or tiktoken-equivalent counter. (0.5 e-w)
- **0.3.3** `ProviderHealth` trait: `probe()` returns `Healthy | Degraded(reason) | Down(reason)`. Used by 1.1 circuit breakers. (0.25 e-w)
- **0.3.4** Stable provider error taxonomy: rate_limited / context_overflow / auth / upstream_5xx / network / cancelled. (0.25 e-w)

### Dep
None (but 1.x is gated on this).

### AC
- For a synthetic 1k-message run on each of `openai`, `anthropic`, `gemini`, `bedrock`: llmrails-computed cost is within 1% of vendor-reported cost.
- Error taxonomy mapped 1:1 in tests for each provider's known failure modes.

### Risk
- Vendor pricing changes silently. Wire a CI job that diffs `pricing.json` against vendor pricing pages quarterly.

---

# Phase 1 — Table stakes (3–4 months)

## 1.1 Routing & resilience (2 months)

The biggest single feature gap. Without fallback / circuit breaking, llmrails is a thin reverse proxy.

### 1.1.1 Fallback chain (1.5 e-w)
- New entity: `Route { id, name, primary: ModelRef, fallbacks: [ModelRef], retry_policy }`.
- Plugin `RouterPlugin` resolves `model` (string from request) → `Route` → ordered attempt list.
- Retry on `network`, `upstream_5xx`, `rate_limited` (within budget); never on `auth` or `context_overflow`.
- **AC**: kill primary upstream mid-test; request lands on fallback within retry budget; ledger event records which provider served.

### 1.1.2 Weighted routing (1 e-w)
- `Route.strategy: First | Weighted([(ModelRef, weight)])`.
- Stable hashing on request_id to make weights deterministic per request, not per call.
- **AC**: 1k requests against 70/30 weighting → empirical split within ±2%.

### 1.1.3 Circuit breaker per provider+model (2 e-w)
- Sliding window: error rate over last N requests or T seconds.
- States: closed → open (no traffic) → half-open (probe). Configurable thresholds.
- Surfaces in admin API: `GET /llmrails/admin/health/providers`.
- **AC**: synthetic upstream returning 500s opens the breaker within window; clears after probe success.
- **Risk**: shared in-process state needs care under load; use `arc-swap` for the state machine.

### 1.1.4 Health probes (1 e-w)
- Background task per provider: hits a cheap `/models` or pricing endpoint every N seconds.
- Records into the cost ledger as `endpoint: probe`.
- **AC**: provider health endpoint reflects probe failures within 10 s.

### 1.1.5 Retry / idempotency (1 e-w)
- Idempotency-key passthrough where vendor supports.
- Generate llmrails-side idempotency key for streaming retries to dedupe partial deliveries.
- **AC**: forced retry on a streaming response does not duplicate user-visible tokens.

### 1.1.6 Admin API + UI (1.5 e-w)
- CRUD for routes; preview tool (dry-run a request → see which provider chain would be hit).
- Wire `/ui/routing-rules` stub → real page.

### Dep
0.1, 0.3.3, 0.3.4.

### Cut
Adaptive (cost-aware) routing. Add in Phase 6 once you have a cost feedback signal worth optimizing against.

---

## 1.2 Cost tracking & budgets (1.5 months)

### 1.2.1 Spend rollups (1 e-w)
- Background job aggregates `request_events` into `spend_daily { day, scope_type, scope_id, model, prompt_tokens, completion_tokens, cost_usd }`. Scopes: key, model, provider, team, customer.
- **AC**: rollup matches sum of underlying events.

### 1.2.2 Budget entity (1 e-w)
- `Budget { id, scope, period: Daily|Monthly, limit_usd, action: Warn|Block }`.
- Stored in etcd, watched.

### 1.2.3 Budget enforcement plugin (1 e-w)
- Pre-upstream: check `spend_period_to_date(scope) + estimated_cost_of_request > limit`?
- Estimate cost from prompt tokens × input price (no completion yet → use historical avg ratio).
- On `Block`: reject with synthetic OpenAI-shaped error, 429 with `x-llmrails-budget-exceeded`.

### 1.2.4 Alerts (1 e-w)
- On crossing 80%/100% of budget, emit a webhook event.
- Email / Slack adapters (use the webhook framework from 5.3.4).

### 1.2.5 UI (1 e-w)
- Wire `/ui/custom-pricing` → pricing override editor (uses 0.3.1).
- Spend chart on dashboard.

### Dep
0.2 (event ledger), 0.3.1 (pricing), 0.1 (plugin for enforcement).

### Buy
- Don't try to mirror Stripe-style usage records. Just rollup to ClickHouse / Postgres.

---

## 1.3 LLM request logs viewer (1.5 months)

### 1.3.1 Content capture plugin (1 e-w)
- Captures prompt + completion (configurable: full / first 1KB / off).
- Streaming: assemble final completion at stream end; store with `is_streamed: true`.
- Cost: cheap; the body is already in memory.

### 1.3.2 Storage with redaction (1.5 e-w)
- Store in ClickHouse `request_bodies` partitioned by day. Separate table from `request_events` so retention can differ.
- Optional inline redaction (regex set; PII-style patterns) before write.

### 1.3.3 Sampling + retention (0.5 e-w)
- Per-key sampling rate; per-tenant retention days.
- Background TTL job (ClickHouse TTL clause does most of this).

### 1.3.4 Admin API (1 e-w)
- `GET /llmrails/admin/logs?filter=…`. Pagination, time-range, key, model, status, contains-text.

### 1.3.5 UI (2 e-w)
- Wire `/ui/logs` stub. Virtualized list, detail pane (prompt, completion, latency waterfall, cost).
- "Replay in playground" button (sets playground inputs from the captured request).

### Dep
0.2.

### Risk
- Privacy / compliance: capturing prompts is a data-handling decision. Surface this in admin onboarding; ship with capture **off** by default.

---

# Phase 2 — Caching + Guardrails (3 months)

## 2.1 Response caching (3 e-w)

### 2.1.1 Cache plugin
- Pre-upstream: build cache key from `(model, normalized_messages, normalized_params)`. Look up Redis.
- On hit: short-circuit via `Decision::Replace(cached_response)`.
- On miss: pass through; post-upstream stores result.
- **AC**: identical request returns identical body with `x-llmrails-cache: hit`.

### 2.1.2 Streaming cache
- Cache concatenated completion + tool calls; on next hit, replay as a synthetic stream (SSE) with the same chunk shape.
- **AC**: streaming client cannot distinguish hit from miss at the protocol level.

### 2.1.3 Cache key knobs
- Per-route override: ignore `temperature`, ignore `user`, include `tools`, etc.
- TTL per route.

### 2.1.4 Invalidation
- Admin API: `POST /llmrails/admin/cache/purge { route_id?, key_id? }`.

### Buy
- Redis (managed). Don't roll your own LRU.

---

## 2.2 Semantic caching (6 e-w) — **Cut from MVP**

This is research-heavy and easy to underestimate. Ship 2.1 first; revisit only if customers ask.

### Subtasks (if pursued)
- Embedding provider configurable (must be cheap; recommend `text-embedding-3-small` or a local model via vLLM).
- Vector store: `pgvector` (simplest) or `qdrant`. Per-route index.
- Similarity threshold per route, A/B-able.
- Honest hit metrics: false-positive rate matters more than raw hit-rate.
- Cache invalidation strategy when the underlying model changes.

### Risk
- A bad threshold causes wrong-answer bugs that users blame on the model. Add a "shadow mode" where you check the cache but always serve from upstream, comparing answers, before going live.

---

## 2.3 Guardrails (4 e-w)

### 2.3.1 Guardrail provider trait (0.5 e-w)
- `Guardrail::check(input | output) -> Action { Allow | Block(reason) | Mask(text) | Annotate(meta) }`.

### 2.3.2 Built-ins (1 e-w)
- Regex blocklist (prompt or completion).
- Max-tokens hard limit (in addition to vendor's).
- Profanity list (vendored).

### 2.3.3 External integrations (1.5 e-w)
- OpenAI Moderation.
- AWS Bedrock Guardrails.
- Azure Content Safety.
- Lakera Guard.
- Each is a thin adapter ~250 LOC.

### 2.3.4 PII redaction (1 e-w)
- Microsoft Presidio (Python sidecar) or a Rust-native pattern set.
- Two modes: redact-in-place (replace with `[REDACTED]`) or annotate.

### 2.3.5 Per-route policy (0.5 e-w)
- `Route.guardrails: [GuardrailRef]`, applied in order, with `fail_open | fail_closed` mode.

### 2.3.6 UI (1.5 e-w)
- Wire `/ui/guardrails/configuration` and `/ui/guardrails/providers`.

### Buy
- 100%. Don't build content classifiers. Proxy to existing services.

---

# Phase 3 — Governance & RBAC (4 months)

## 3.1 Entity model (2 e-w)

- New admin entities (etcd schema + admin API):
  - `User { id, email, name, status }`
  - `Team { id, name, members: [UserRef], owner }`
  - `Customer { id, name, contact }`
  - `BusinessUnit { id, name, customers: [CustomerRef] }`
- Foreign-key style references on `ApiKey`: `owner_user_id`, `team_id?`, `customer_id?`.

### Risk
- etcd is a key-value store, not a relational DB. Joins happen in the application. Either:
  - Accept the join cost in Rust (fine for small N), or
  - Move admin data to Postgres now (recommended once entity count > 4).

### AC
- Migration tool moves existing apikeys → owned by a default user.

---

## 3.2 Policy engine (2 e-w)

- Choose: **Cedar** (AWS, well-typed) or **OPA** (Rego).
- Recommendation: **Cedar**. Rust-native, no extra process, deterministic.
- Define resource types: ApiKey, Model, Provider, Route, Budget, Log.
- Define actions: read, write, delete, use.
- Default policies per role: Owner, Admin, Member, Viewer.

### AC
- An admin can grant a team Viewer access on Logs but not on Keys; UI reflects.
- Cedar evaluation in critical path < 100 µs.

---

## 3.3 Audit log (1 e-w)

- Plugin captures every admin API write: who (user_id), when, what (resource + action), before/after diff.
- Stored in same ClickHouse as request events but separate table.
- Wire `/ui/audit-logs`.

---

## 3.4 Access profiles (1 e-w)

- `AccessProfile { id, name, policies: [PolicyRef] }`.
- Attach to users or teams to bundle permissions.

---

## 3.5 SCIM (6 e-w) — **Cut unless enterprise audience**

### Subtasks (if pursued)
- `/scim/v2/Users`, `/scim/v2/Groups`.
- Standard filter / sort / pagination.
- Provider tested integrations: Okta, Azure AD, Google Workspace.

### Risk
- The SCIM spec has many footguns. Test against Okta's tenant test fixtures.

### Cut
- For non-enterprise audience, SSO (OIDC) covers 90% of the need at 10% the cost.

---

## 3.6 UI wiring (3 e-w)

- Replace stubs: `/ui/governance/{customers,teams,business-units,users,access-profiles,rbac,scim}`. Each is a CRUD page; share a `<DataTable>` template.

---

# Phase 4 — MCP + New Endpoints (3 months)

## 4.1 MCP gateway (2 months)

### 4.1.1 Server registration (1 e-w)
- `McpServer { id, name, transport: Stdio|Http|Sse, command|url, env, allow_tools: [Pattern] }`.

### 4.1.2 Tool catalog (1 e-w)
- Background task connects to each server, queries `tools/list`, caches schemas in etcd.
- Wire `/ui/mcp/registry`.

### 4.1.3 Tool groups (1 e-w)
- `ToolGroup { id, name, tools: [ToolRef], expose_under: ApiKeyRef[] }`.
- Wire `/ui/mcp/tool-groups`.

### 4.1.4 Invocation proxy (2 e-w)
- New endpoint `POST /v1/tools/invoke` (also expose via MCP SSE for clients).
- Forwards to upstream MCP server; captures latency + result into ledger.
- Wire `/ui/mcp/logs`.

### 4.1.5 Auth (0.5 e-w)
- API key model allowlist gets a sibling `allowed_tools: [Pattern]`.

### Risk
- MCP spec is moving; pick a version (2026-spec or current) and pin.

---

## 4.2 New endpoints (1 month)

### 4.2.1 Images (0.75 e-w per provider × 2 = 1.5 e-w)
- OpenAI: `/v1/images/generations`, `/v1/images/edits`, `/v1/images/variations`.
- Gemini: `:generateContent` w/ image parts. Wire to same handler shape.
- Stable Diffusion via OpenAI-compat: free.

### 4.2.2 Audio (1.5 e-w)
- TTS: `/v1/audio/speech` (OpenAI, ElevenLabs adapter).
- STT: `/v1/audio/transcriptions`, `/v1/audio/translations` (OpenAI Whisper, Deepgram).

### 4.2.3 Files API (1 e-w)
- `/v1/files` CRUD; storage in S3-compatible bucket.
- Used by Batch and Assistants APIs.

### 4.2.4 Batch API (2 e-w)
- `/v1/batches` for OpenAI passthrough.
- llmrails-side: track status, attribute cost on completion.
- Skip native batching across providers in v1; just proxy.

### 4.2.5 Native `gemini:generateContent` (1 e-w)
- Today llmrails translates Gemini → OpenAI shape. Add a passthrough route too, for clients using the Google SDK directly.

### Cut
- Fine-tuning passthrough. Almost no one does this via a gateway; let users go direct.

---

# Phase 5 — Prompts, Evals, Cluster Ops (3 months)

## 5.1 Prompt repository (3 e-w)

### 5.1.1 Entity
- `Prompt { id, name, version, content, variables: [VarSpec], created_by, created_at }`.
- Version history (append-only).

### 5.1.2 Render-by-id
- `POST /v1/chat/completions` accepts `prompt_id: prompt_xxx` and `variables: {...}` instead of `messages`. llmrails substitutes and forwards.

### 5.1.3 UI
- Wire `/ui/prompt-repo`. Editor with variable preview.

### Buy
- For storage and diffs, just use Postgres + JSON. Don't pretend it's git.

---

## 5.2 Eval harness (4 e-w)

### 5.2.1 Eval sets
- `EvalSet { id, name, items: [{ input, expected | rubric }] }`.

### 5.2.2 Runner
- Run an eval set against one or more model refs; collect outputs into ClickHouse.
- Scoring: exact match, regex, LLM-as-judge (call back into llmrails; bill against an internal key).

### 5.2.3 UI
- Eval results dashboard. Comparison view between two model refs.

### Buy
- **Strongly consider integrating with `promptfoo` instead of building.** It already does this well, has a CLI, and we'd ship in 1 week as an adapter rather than 4.

---

## 5.3 Cluster ops (2 months)

### 5.3.1 Helm chart (1 e-w)
- Standard chart: deployment, service, ingress, optional ClickHouse and Redis subcharts.
- Values for keys, etcd endpoint, OTel exporter.

### 5.3.2 Cluster topology view (2 e-w)
- Multi-instance llmrails: each pod registers itself in `/cluster/instances/<pod_id>` with a TTL.
- UI shows instances + their reported metrics.
- Wire `/ui/cluster`.

### 5.3.3 Config import / export (1 e-w)
- Admin API: `GET /llmrails/admin/export` returns full etcd subtree as JSON; `POST /llmrails/admin/import` applies (atomic w/ dry-run flag).
- **Risk**: don't include secrets in plain export. Mark sensitive fields and require re-entry on import.

### 5.3.4 Webhooks (2 e-w)
- `Webhook { id, url, events: [budget.warn, budget.exceed, audit.write, provider.down] }`.
- Outbound HMAC-signed POSTs with retry.

### 5.3.5 etcd state inspector (1 e-w)
- Debug-only page that shows raw etcd keys + revisions. Useful for support.

---

# Cross-cutting workstreams

## A. Testing strategy

- **Unit**: every new module gets table-driven tests. Target ~70% line coverage.
- **Integration**: `tests/` already exists. Add an integration test per provider for: chat-completions, embeddings (where supported), errors (rate-limit, context-overflow, auth).
- **Contract**: golden response files per provider; CI fails if a provider response shape changes unexpectedly.
- **Load**: `vegeta` or `k6` test in CI on a synthetic provider. Target: 10k RPS sustained, p99 < 50 ms gateway overhead.
- **Migration safety**: every etcd schema change ships with a migration test against fixtures from the prior schema.

## B. Observability of new features

Every new plugin / endpoint adds:
- A counter `llmrails_<feature>_requests_total{result}`.
- A histogram `llmrails_<feature>_latency_ms`.
- Span events on the existing request span; no new top-level spans unless the work is async.

## C. Documentation

For each phase:
- One `docs/guides/<feature>.md` end-user guide.
- One `docs/internals/<feature>.md` design doc (for maintainers).
- Update `README.md` feature matrix.
- Update the admin OpenAPI spec; regenerate Scalar UI.

## D. UI wiring tax

Every backend feature lands paired with its UI page replacement. Don't merge the backend if the stub is still showing "Coming soon" — the user-facing experience is what defines "shipped" here.

## E. Migration & backward compatibility

- All etcd schema changes are additive in their first release. Removal happens in N+1 only with a deprecation banner in N.
- Admin API versioning: `/llmrails/admin/v1/*`. New surfaces under `/llmrails/admin/v2/*` when breaking; double-publish for one release.

---

# Total sizing

| Phase | Duration | Headcount | Eng-months |
|---|---|---|---|
| 0 Foundations | 1.5–2 mo | 1 senior | 1.5–2 |
| 1 Table stakes | 3–4 mo | 1.5 | 5–6 |
| 2 Caching + Guardrails | 3 mo | 1.5 | 4.5 |
| 3 Governance | 4 mo | 1.5 | 6 |
| 4 MCP + Endpoints | 3 mo | 1.5 | 4.5 |
| 5 Prompts + Evals + Ops | 3 mo | 1.5 | 4.5 |
| **Total** | **17–19 mo** | — | **26–28 eng-months** |

This matches the earlier 18–30 estimate. To compress:

- **Cut SCIM, semantic cache, eval harness, fine-tuning**: ~3 months recovered.
- **Buy guardrails + evals (proxy / integrate)**: ~2 months recovered.
- **Drop SCIM, business units, custom pricing UI** for non-enterprise: ~1.5 months recovered.

Aggressive cut floor: ~20 eng-months with two senior engineers (~10 months wall clock).

---

# Suggested first 90 days

Concrete plan if you start tomorrow with one engineer:

| Week | Work |
|---|---|
| 1 | 0.1.1–0.1.3 Plugin trait + registry + refactor |
| 2 | 0.1.4 Move existing hooks; 0.1.5 short-circuit |
| 3 | 0.2.1–0.2.3 Event schema + sinks + batched writer |
| 4 | 0.2.4–0.2.6 ClickHouse migration, docs |
| 5 | 0.3.1–0.3.2 Pricing table + token normalization |
| 6 | 0.3.3–0.3.4 Health + error taxonomy |
| 7 | 1.1.1 Fallback chain |
| 8 | 1.1.3 Circuit breaker |
| 9 | 1.1.4 Health probes; 1.1.5 retries |
| 10 | 1.1.6 Admin API + UI for routing |
| 11 | 1.2.1–1.2.3 Spend rollups + budgets + enforcement |
| 12 | 1.2.4–1.2.5 Alerts + UI |
| 13 | Buffer / cleanup / load test |

By end of day 90 you have: plugin spine, ledger, routing/fallback, cost tracking and budgets, working UI for routing rules and custom pricing. That's a credible v2.

---

# Open questions to answer before week 1

1. **Storage**: ClickHouse vs. self-managed alternative? (Recommendation: ClickHouse.)
2. **Audience**: enterprise prospects (SCIM, business units matter) or devs/teams (cut them)?
3. **Policy engine**: Cedar or OPA? (Recommendation: Cedar.)
4. **MCP version**: pin which spec date?
5. **Pricing source of truth**: vendor pricing scraper or human-maintained file? (Recommendation: vendored file with quarterly CI diff.)
6. **Plugin distribution**: in-tree only, or out-of-tree via WASM? (Recommendation: in-tree for v2; revisit WASM later if user demand exists.)

Answer these in design notes before kickoff. Each one is a 1-page decision doc.
