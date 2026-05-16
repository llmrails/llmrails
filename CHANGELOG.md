# Changelog

All notable changes to llmrails will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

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
