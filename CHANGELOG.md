# Changelog

All notable changes to llmrails will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0] — 2026-05-25

The "multimodal" release. Image inputs work end-to-end across
OpenAI / Anthropic / Bedrock / Gemini; a new `gemini-native`
provider exposes Gemini's full native API including Files-API
uploads for oversized images; `/v1/batches` translates the OpenAI
batch shape onto Anthropic Message Batches and Bedrock's
`CreateModelInvocationJob`. Six Grafana dashboards ship in-tree
and a docker-compose demo stack gets you to a working chat
completion in under 2 minutes.

### Added

- **Multimodal feature end-to-end** across OpenAI / Anthropic /
  Bedrock / Gemini. Three URL schemes accepted on every chat-shape
  endpoint: inline `data:`, gateway-managed `file:<id>` (per-key
  isolation, 403 on cross-key), external `http(s)://` (SSRF-hardened
  fetcher with DNS-resolver-layer blocking of RFC1918 / loopback /
  link-local / multicast / IPv6 ULA / IPv4-mapped-v6 private). 25
  MiB default per-request inline ceiling. New
  `llmrails_multimodal_resolve_total`,
  `llmrails_multimodal_inlined_bytes_total`,
  `llmrails_multimodal_resolve_duration_seconds` metrics. Shipped
  via PRs #30 – #36 (Tier 4 Item 3 Phase 1b through 3d).
- **`gemini-native` provider** talks Gemini's native
  `:generateContent` (and `:streamGenerateContent`) API instead of
  the OpenAI-compat shim. Full multimodal surface (`InlineData` +
  `FileData`), streaming, and function-calling. Sibling to the
  existing `gemini` provider so operators can run both side-by-side
  during migration.
- **Gemini Files API integration** for oversized images. Files
  larger than the route's inline ceiling auto-upload to
  `/upload/v1beta/files` and reference the returned `fileUri` via
  an internal `gemini-file:<mime>;<uri>` URL scheme the translator
  emits as a `GeminiPart::FileData` part. Per-key, per-content-hash
  cache with 47 h TTL pruned at lookup; survives request retries
  without re-uploading.
- **`/v1/batches` translates across three providers** — OpenAI
  passthrough + Anthropic Message Batches (inline `requests[]`
  shape) + Bedrock `CreateModelInvocationJob` with S3 staging.
  Supervised poller + SQLite-backed state per pod; opt in via
  `LLMRAILS_BATCH_PATH`. Cross-format JSONL translator handles
  OpenAI → Anthropic-on-Bedrock today.
- **Grafana dashboards in-tree** under `grafana/`. Six dashboards
  covering every metric family the gateway emits: overview, cache,
  multimodal, batches, plugins, system-health. Auto-provisioning
  manifests at `grafana/provisioning/`. JSON-importable into any
  Grafana 11.x.
- **Docker-compose demo stack** under `demo/`. `./up.sh` brings up
  the gateway + an echo-mode mock upstream + Prometheus + Grafana
  with the dashboards auto-loaded; `seed.sh` registers a Provider /
  Model / Route / ApiKey so a `curl` round-trips in under 2 minutes.
  No real LLM keys required.
- **Plugin reference docs** + Mintlify nav update. New
  `docs/reference/plugin-examples.md` walks the two reference
  plugins in `examples/plugins/` with annotated code + patterns;
  Plugins and Internals groups now visible in the docs site
  navigation; `examples/plugins/README.md` is the operator-friendly
  entry point.
- **Docs site coverage** for the multimodal and batches features
  (`docs/features/multimodal.md`, `docs/features/batches.md`) plus
  cross-link updates on routes, caching, providers, environment
  variables, and the OpenAI / Anthropic SDK integration pages.
- **`InMemoryCache` memory ceiling** with FIFO eviction. New
  `CacheLimits { max_entries, max_total_bytes }` config — defaults
  10 000 entries / 1 GiB total — caps the in-memory response cache
  so a bad route config or attacker spraying unique prompts can't
  fill gateway RAM. Eviction emits the new
  `llmrails_cache_evictions_total{reason=bytes|entries}` counter
  so operators can see when the caps are binding.
- **S3-compatible files-API backend** behind a new `s3-files`
  cargo feature (off by default; the `ghcr.io/llmrails/llmrails`
  image ships with it on). `S3FileStore` implements the existing
  `FileStore` trait — sidecar JSON metadata per object, paginated
  list, standard AWS credential chain. Works with AWS S3, MinIO,
  Cloudflare R2, and GCS via its S3-compat shim.
  Runtime selection via `LLMRAILS_FILES_BACKEND={local,s3}` +
  `LLMRAILS_FILES_S3_{BUCKET,PREFIX,REGION,ENDPOINT_URL}`.
  Unblocks multi-pod deployments of `/v1/files`. Helm chart values
  expose the new backend at `values.files.{backend,local,s3}`;
  CI lints both branches via the existing `ci/test-values.yaml`.

### Changed

- **`Provider` data layer gained two capability flags** —
  `accepts_external_image_urls()` (default `true`; Bedrock and
  `gemini-native` return `false`) and `supports_files_api_uploads()`
  (default `false`; only `gemini-native` returns `true`). The
  multimodal pre-dispatch step reads both to decide whether to
  pre-inline `http(s)://` URLs and whether to fall back to Files-API
  upload on oversized blobs.
- **`PluginRejection::Multimodal(MultimodalError)`** variant carries
  the typed HTTP status (404 / 403 / 413 / 400 / 502 / 500) instead
  of collapsing every multimodal failure into a generic 400.
- **`ChatTransform::transform_stream_chunk` on `gemini-native`** now
  translates Gemini's `:streamGenerateContent` SSE events to OpenAI
  `ChatCompletionChunk` deltas. Previously emitted a Bridge error
  saying "streaming not yet supported"; that placeholder is gone.
- **`ImageUrlScheme` extended** with a `GeminiFile { mime_type,
  file_uri }` variant for the internal `gemini-file:<mime>;<uri>`
  scheme the Files-API path composes.
- **`wasmtime` 43.0.2 → 44.0.1** (`wasm-plugins` feature only).
  Picks up GHSA-p8xm-42r7-89xg (host-OOM panic when allocating
  wasm tables exceeding address space) plus assorted minor fixes.
  No API changes required — the 7 `plugin-wasm` smoke + 4 sample
  tests pass unchanged. The wasi-tls crate consolidation and the
  experimental component-model `map<K,V>` type in 44 don't touch
  any code path we use.
- **MSRV** bumped 1.88 → 1.92 (transitive requirement from
  wasmtime 44). CI already builds on Rust stable (currently 1.95);
  this only affects contributors building from source on older
  toolchains.

### CI / supply-chain

- **Renovate** added (`renovate.json`) to manage SHA-pinned GitHub
  Actions: keeps the `uses: owner/action@<sha> # <semver>` shape
  with the comment in sync, runs Mondays before 10:00 UTC, groups
  minor+patch and major bumps into separate PRs. The
  `github-actions` block was removed from `dependabot.yml` so the
  two bots don't race on the same workflow files.
- **`.trivyignore`** CVE-2026-0861 entry annotated with a
  re-verification recipe and a 2026-05-17 "last-checked" timestamp.
  The distroless `cc-debian12:nonroot` image still ships libc6
  `2.36-9+deb12u13` (fix lands in `+deb12u14`), so the waiver stays
  in place until the upstream base image rebuilds.

## [0.2.1] — 2026-05-16

CI / supply-chain patch release. No functional changes to the
gateway request/response path; one security-relevant dep bump
described below.

### Changed

- **`wasmtime` 34.0.2 → 43.0.2** (`wasm-plugins` feature only).
  Closes 16 RustSec advisories in a single bump:
  * Critical: RUSTSEC-2026-0095 (Winch sandbox escape),
    RUSTSEC-2026-0096 (aarch64 Cranelift miscompile).
  * Medium / low: panic-on-misaligned-UTF-16, out-of-bounds reads
    in component-model strings, panic in resource exhaustion
    paths, data leakage in pooling-allocator, etc.
  No user-facing API change; one internal `.context()` →
  `.map_err(anyhow::anyhow!)?` migration in `engine.rs` because
  wasmtime 43 stopped re-exporting anyhow's `Error`.
- **MSRV** bumped to 1.88 to accommodate `time 0.3.47`
  (RUSTSEC-2026-0009 DoS-via-stack-exhaustion fix). llmrails is a
  binary, not a published library, so this only affects
  contributors building from source — no published-API
  consequence.

### Added — Release plumbing

- **`.github/workflows/release.yaml`** — fires on `v*` tag push:
  builds release-mode binaries (linux/x86_64, darwin/aarch64) as
  `llmrails-<tag>-<target>.tar.gz` with sha256 alongside, attaches
  them to the GitHub release, and pushes the Helm chart to
  `oci://ghcr.io/llmrails/charts/llmrails:<ver>`.
- **`cargo audit`** step in the Build workflow with curated
  `.cargo/audit.toml` allow-list — fails CI on any new RustSec
  advisory not on the list.
- **`.trivyignore`** for the one currently transient
  distroless-base CVE (`CVE-2026-0861` glibc memalign — waiting on
  the upstream image rebuild).
- **CycloneDX SBOM** emitted by the Docker workflow as a
  workflow-artifact (`trivy-sbom-cyclonedx`) for procurement /
  vendor-questionnaire consumers.
- Pinned `azure/setup-helm` to a commit SHA (closes the TODO from
  Stream B3).
- Bumped `pnpm/action-setup` v4.1.0 → v6.0.8 and
  `azure/setup-helm` v4.3.0 → v5.0.0 — both onto Node 24, ahead of
  GitHub's 2026-06-02 deprecation of Node 20 runners.

### Notable for the v0.2.0 release page

The v0.2.0 GitHub Release was tagged *before* `release.yaml`
existed, so its assets are Docker-only (`ghcr.io/llmrails/llmrails:0.2.0`,
which IS published). Prebuilt binaries + OCI Helm chart land first
with v0.2.1.

## [0.2.0] — 2026-05-16

Major OSS-readiness pass. Three parallel streams shipped in one day:
correctness close-the-loop, infrastructure expansion, observability
polish. 13 new endpoint slices on the public surface; gateway-owned
file storage; per-provider connection isolation; full OpenTelemetry
trace stitching with W3C `traceparent` forwarding; Kubernetes-native
deployment via the new Helm chart.

### Added — Multimodal endpoints

- **`POST /v1/images/generations`** (OpenAI + Azure OpenAI). New
  `ImageGenTransform` trait with default OpenAI pass-through;
  Azure overrides the path to `/openai/deployments/{model}/images/
  generations` and strips the inferred model field.
- **`POST /v1/images/edits`** + **`POST /v1/images/variations`**
  (OpenAI only). Multipart in (image PNG + optional mask + form
  fields), JSON out. Azure overrides both path methods to `None` so
  the handler responds 501 cleanly.
- **`POST /v1/audio/transcriptions`** + **`POST /v1/audio/translations`**
  + **`POST /v1/audio/speech`** (OpenAI + Azure OpenAI). New
  `AudioTransform` trait. Multipart in for transcription /
  translation (25 MB body cap matching Whisper); JSON in / binary
  out for speech with `Content-Type` propagated from upstream.
- **`/v1/files`** CRUD + `/content` — gateway-owned file storage.
  New `FileStore` trait + `LocalFileStore` filesystem-backed impl
  guarded by an `LLMRAILS_FILES_ROOT` env var (unset → endpoints
  respond 501 cleanly via the `DisabledFileStore` default). Path-
  traversal protection on every id.
- **`/v1/batches`** CRUD + `/cancel` — passthrough to the first
  configured `openai`-typed provider (override with
  `x-llmrails-provider` request header). New
  `Gateway::passthrough_json` helper reusable for future passthrough
  routes.

### Added — Infrastructure

- **Helm chart** (`charts/llmrails/`). Standard chart with values for
  image, replicas / autoscaling (HPA), ingress, NetworkPolicy, PDB,
  pod / container securityContext (non-root, read-only FS, drop ALL
  caps), probes wired to `/healthz` and `/readyz`, OIDC admin auth,
  and chart-managed-or-externally-managed Secret strategies. CI runs
  `helm lint` plus `helm template` against both default values and
  the `ci/test-values.yaml` "every gated path on" file. README walks
  through quickstart with Bitnami etcd, secret rotation, OTel
  exporter wiring, and prometheus-adapter-backed custom-metric
  autoscaling. `appVersion` is kept in sync with the cargo version.
- **Kubernetes probe endpoints** `GET /healthz` (liveness) and
  `GET /readyz` (readiness). `/readyz` reports 503 with body
  `{"status":"degraded","control_plane_degraded":true,
  "snapshot_age_secs":<n>}` when the etcd config provider is in
  degraded mode, so the kube-Service load balancer routes traffic to
  peers with a live control plane. Both routes bypass the auth and
  trace middleware layers — no credentials required, no span noise at
  kubelet probe cadence.
- **Per-provider `reqwest::Client` bulkhead.** Each provider
  definition now gets its own connection pool, lazily built on first
  use. Slow Bedrock no longer starves OpenAI's connection slots.
  Keyed by `ProviderCapabilities::name()` so instances of the same
  provider with different api keys share the pool — reqwest handles
  per-host isolation internally. New
  `llmrails_gateway_provider_clients_total{provider}` counter fires
  on first-build.
- **Streaming response cache.** Captures the raw SSE frames from a
  successful streaming upstream and replays them verbatim on the
  next identical request. Adapter-agnostic — relies only on the
  existing `serialize_chunk_payload` + `sse_event_type` hooks.
  Closes the long-standing ~0% hit rate on streaming traffic.

### Added — Reliability

- **Honor upstream `Retry-After` on same-provider retry.** The
  gateway parses the RFC 9110 delta-seconds form on `429` responses
  and sleeps before the next attempt (capped at 5 s so a misbehaving
  upstream returning `Retry-After: 600` can't pin a request open).
  Cross-provider fallback skips the sleep since the hint is
  provider-scoped.
- **Background-task panic supervision.** Long-running tasks
  (health monitor, MCP manager + per-server refresh loops, webhook
  dispatcher, etcd watch supervisor) are now wrapped so a panic
  surfaces as a logged error + counter increment instead of silently
  killing the subsystem. Health monitor auto-restarts on panic with
  exponential backoff up to 30 s; the others log + record but don't
  auto-restart (their owned state — mpsc receivers, watch streams —
  can't be safely rebuilt mid-flight). New
  `llmrails_background_task_panics_total{task}` counter.
- **etcd disk-cache admin surfacing.** Admin writes during degraded
  mode now return HTTP 503 with
  `{"code":"control_plane_offline","error_msg":"…"}` so clients can
  distinguish "control plane offline" from a real 500. The
  `/admin/observability/summary` endpoint exposes `control_plane.
  degraded` + `control_plane.snapshot_age_secs` for UI banners.

### Added — Auth

- **OIDC `groups` claim → `Principal.groups`.** The previously
  parsed-but-unused `LLMRAILS_OIDC_GROUPS_CLAIM` is now wired
  end-to-end. Group memberships from the IdP flow through the
  session cookie into the request principal, where the RBAC plugin
  consults them for `access_profile` resolution.

### Added — Observability (Stream C polish)

- **W3C `traceparent` forwarding** to upstream providers via
  `fastrace-reqwest`. Distributed traces now stitch through the
  gateway for any backend that propagates the header (self-hosted
  vLLM/TGI/Ollama, internal proxies, APM agents on both sides of
  the HTTP call). Public SaaS providers accept the header but don't
  currently emit OTel spans, so it's a no-op there — but costless.
- **`gateway.send_request` fastrace span** carrying
  `http.request.method`, `server.address`, `http.response.status_code`,
  and `error.type` on non-2xx (`rate_limited`,
  `upstream_server_error`, `upstream_client_error`, `timeout`,
  `network_connect`, `network_request`, `http_other`).
- **LLM latency histogram bucket overrides** via an OTel SDK view.
  Replaces the default 10 s top bucket with
  `[100, 500, 1000, 2000, 5000, 10000, 30000, 60000, 120000, 300000]`
  ms — coverage for o1 / claude-opus / deepseek-r1 long-thinking
  flows and batch endpoints.
- **`llmrails_proxy_overhead{model}` histogram** — request total
  minus upstream-call wall time. Tells operators how much latency is
  gateway vs upstream.
- **`llmrails_core_inter_token_latency{model}` (TTBT)** — gap
  between consecutive output chunks on streaming responses. Catches
  upstream throughput regressions that don't move first-token
  latency.
- **`llmrails_cache_lookup_total{result=hit|miss|skip}`** —
  cache hit rate over time.
- **`llmrails_upstream_attempt_total{provider, model, outcome,
  attempt_idx}`** — distinguishes "succeeded first try" from
  "succeeded after fallback"; non-success outcomes by error class
  expose retry budget consumption.
- **`llmrails_event_bus_queue_depth` gauge** — sampled on every
  drain cycle via `Receiver::{max_capacity, capacity}` (not a held
  Sender — that would block orderly shutdown).

### Added — Resilience

- **Configurable HTTP client tuning** via the new
- **Configurable HTTP client tuning** via the new
  `llmrails_core::gateway::HttpClientConfig` struct. Exposes
  `connect_timeout`, `complete_request_timeout`, `stream_idle_timeout`,
  `pool_max_idle_per_host`, `pool_idle_timeout`, `tcp_keepalive`, and
  HTTP/2 keep-alive interval/timeout. Defaults: 10s connect / 30s
  complete / 120s stream-idle / 32 idle per host / 90s idle / 30s TCP
  keepalive / 20s HTTP/2 PING.
- **Per-chunk streaming idle deadline.** `streams::idle_timeout_byte_stream`
  wraps `response.bytes_stream()` so a half-open TLS connection or
  network partition mid-stream surfaces as a `GatewayError::Stream`
  instead of pinning the connection forever.
- **OpenAI-style SSE error frame** emitted by `/v1/chat/completions`
  when an upstream connection fails mid-stream. Matches the wire shape
  upstream OpenAI uses: `data: {"error": {"message", "type", "code",
  "param"}}`. Anthropic `/v1/messages` and OpenAI `/v1/responses`
  already emitted typed error events; chat completions had been
  silently truncating.
- **Coordinated graceful shutdown.** SIGINT (Ctrl-C) **or** SIGTERM
  flips a shared watch channel; the TLS server uses
  `axum_server::Handle::graceful_shutdown` and the plain server uses
  `with_graceful_shutdown` racing a hard 30-second deadline. In-flight
  requests now complete (or are force-closed at the deadline) instead
  of being TCP-RST when the process exits.
- **`observability.capture.{prompts_to_traces, user_id_to_traces}`**
  runtime settings, both defaulting to `false`. When off, prompts,
  completions, embedding inputs/outputs, tool definitions, and the
  request-supplied end-user identifier are kept out of span attributes
  so they don't leak to Jaeger/Tempo/Honeycomb in plaintext.

### Changed

- **`api_key_id` is hashed at externalized boundaries.** The
  `llmrails.apikey_id` span attribute is now `llmrails.apikey_id_hash`
  (truncated SHA-256, 16 hex chars), and `LogSink` emits `key_id_hash`
  in stdout JSON. The unhashed value is still served via the Admin API
  for authenticated operator-side correlation.
- **etcd boot backoff** is now exponential up to 60s with jitter and
  8 attempts (was fixed 5×5s constant).
- **etcd `get_raw` / `get_all_raw` / `put_raw` / `delete`** are wrapped
  with `tokio::time::timeout(config.timeout, ...)` so a partitioned
  etcd member no longer hangs admin requests indefinitely.

### Security

- Trace backends no longer receive raw prompts, completions, tool
  definitions, embedding payloads, or end-user identifiers unless the
  operator explicitly opts in via runtime settings.
- API-key resource IDs no longer appear in plaintext on log-shipped
  events (LogSink) or distributed traces (spans).

## [0.1.0] — 2026-05-13

Initial open-source release of the llmrails gateway. Forked from
[AISIX](https://github.com/api7/aisix); see [`NOTICE`](./NOTICE) for the
upstream attribution.

### Added

- Multi-provider gateway with OpenAI-compatible API surface covering
  18 providers (OpenAI, Anthropic, Gemini, DeepSeek, Bedrock, Azure,
  Cohere, Groq, xAI, Fireworks, Mistral, Moonshot, ModelScope,
  OpenRouter, SiliconFlow, StepFun, Zhipu, and the generic OpenAI-
  compatible adapter).
- Chat completions, embeddings, Anthropic `/v1/messages`, OpenAI
  `/v1/responses`, and MCP passthrough endpoints.
- Streaming support for SSE and AWS EventStream readers.
- Dynamic configuration via etcd with hot-reload across models,
  routes, API keys, providers, budgets, and runtime settings.
- Rate limiting (RPM / RPD / TPM / TPD / concurrent) with cluster-aware
  slicing across pod count.
- Per-key model allowlist, admin API authentication, and SCIM v2 user
  provisioning.
- Routing with fallback / weighted strategies, per-route circuit
  breaker, and configurable retry policy.
- Spend tracking with cluster-aware peer sync via etcd, budget
  enforcement plugin (block / warn) with webhook alerts.
- Guardrails: regex block, PII redact, max-tokens, OpenAI Moderation,
  Bedrock Guardrails.
- Response cache (exact-match) with TTL and purge-by-source.
- OpenTelemetry distributed tracing (via fastrace) and Prometheus
  metrics export.
- WASM plugin runtime, MCP integration layer, audit ring, webhook
  dispatcher.
- React-based Admin UI for models, API keys, budgets, audit,
  observability, and chat playground.

[Unreleased]: https://github.com/llmrails/llmrails/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/llmrails/llmrails/releases/tag/v0.1.0
