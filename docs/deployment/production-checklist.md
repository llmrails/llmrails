---
title: 'Production Checklist'
description: 'What to verify before pointing real traffic at llmrails. Security, observability, capacity, and incident-readiness items, organised by priority.'
---

Run through this before going live. Items are ordered roughly by blast radius — fix the top items first.

## Security

- [ ] **Rotate the admin key.** The quickstart prints a generated key, but anything you've used during testing has been on disk and in your shell history. Generate a fresh 32+ byte random key for production and load it from a Secret / KMS / Vault. Never bake it into the image.

- [ ] **Restrict admin-API ingress.** The admin API on `:3001` is full-control. Bind it to an internal interface, put it behind an internal LB / VPC peering / mTLS proxy. Do not expose it to the public internet.

- [ ] **TLS on the proxy.** Either terminate TLS at llmrails (`server.proxy.tls.enabled: true`) or at an Ingress / LB in front. Plain HTTP on the proxy endpoint is fine inside a private network but never for public traffic — API keys would travel in cleartext.

- [ ] **TLS to etcd.** Configure `deployment.etcd.tls` with CA + cert + key. Loss of integrity on etcd = total takeover; mTLS is the floor.

- [ ] **Limit per-key scopes.** Use the `allowed_models` allow-list on every API key. The default `[]` means *no models*, but legacy keys with `["*"]` should be tightened.

- [ ] **Set hard budgets.** A `block`-action budget per API key with a sane monthly cap is your last line of defence against a leaked key. See [Budgets](../features/budgets-and-spend.md).

- [ ] **Rate limits.** Per-key RPM/TPM with a `block` action prevents runaway loops. See [Rate Limiting](../guides/rate-limiting.md).

- [ ] **Guardrails.** At minimum, attach a `max_tokens` input guardrail to every route to prevent prompt-bomb DoS. PII redaction on output for any route that touches user data.

- [ ] **Audit log retention.** Set `audit.retention_days` to at least your compliance window. Ship to an external SIEM via webhooks if you need >30 days or immutable storage.

## Capacity

- [ ] **Minimum 3 replicas.** Required for `PodDisruptionBudget` to actually do its job.

- [ ] **etcd quorum.** 3-node etcd minimum. Loss of quorum freezes config (data plane keeps serving on its last cached snapshot).

- [ ] **HPA configured.** CPU-based works for most loads; switch to `llmrails_inflight_requests` for latency-sensitive workloads. See [Kubernetes](./kubernetes.md#horizontal-pod-autoscaler).

- [ ] **PodDisruptionBudget.** `minAvailable: 2` (or `maxUnavailable: 33%`). Without this, a node drain takes the whole gateway down.

- [ ] **terminationGracePeriodSeconds: 30** (or 60+ if you have long-running streaming clients).

- [ ] **Resource limits set.** Memory limit at least 2x the request value — streaming connections can briefly balloon a pod's working set.

## Observability

- [ ] **Prometheus scrape.** Either via `ServiceMonitor` (operator) or scrape annotations on the Deployment. Confirm `llmrails_*` metrics appear in your TSDB.

- [ ] **OTel collector.** Distributed tracing endpoint configured. Trace at least 1% in production (`LLMRAILS_TRACE_SAMPLE_RATIO=0.01`).

- [ ] **Event-log sink.** The per-request event log is in-memory only. Ship to Loki / Splunk / CloudWatch / a webhook sink for retention.

- [ ] **Grafana dashboards.** Import `grafana/llmrails-overview.json` from the repo. Verify the panels populate before you go live — easier than debugging a blank dashboard during an incident.

- [ ] **Alerts.** Minimum set:
  - `llmrails_request_duration_seconds_bucket{le="1.0"} / total < 0.95` over 5 min → P95 latency degraded.
  - `llmrails_provider_circuit_open{provider}` for >5 min → an upstream is down.
  - `llmrails_event_bus_dropped_total / rate > 0` → telemetry is being dropped.
  - `llmrails_webhook_queue_depth > 1000` → a webhook sink is backing up.
  - etcd connectivity: `llmrails_config_watcher_disconnected_total > 0` over 5 min.

## Incident readiness

- [ ] **Runbook for the admin key rotation.** Step-by-step. Treat the admin key like a root credential.

- [ ] **Runbook for circuit-breaker tripping.** Manual close via the Admin UI / API. The breaker auto-closes after `cool_down` + a successful probe, but operator override is useful.

- [ ] **Runbook for cache purge.** When a guardrail is added that should invalidate hot cache: `POST /llmrails/admin/cache/purge`. See [Caching](../features/caching.md).

- [ ] **Backup of etcd.** Daily snapshot to S3 / GCS. Restore drill at least once. The pricing-override table, custom routes, and API keys all live here.

- [ ] **Disable the chat playground in production.** It's gated behind admin-key auth on the admin port; if the admin port is properly locked down, the playground is too. If for some reason you have admin-port public, set `admin.playground.enabled: false`.

## Performance

- [ ] **Caching enabled where appropriate.** Cached responses are free; turn it on per-route for any route with non-personalised output. See [Caching](../features/caching.md).

- [ ] **`RUST_LOG=warn` in prod.** `info` is the default for debugging; `warn` removes the per-request log overhead that becomes visible above 1K rps.

- [ ] **Connection-pool warm-up.** First request to each provider eats the TCP+TLS handshake cost. If P99 first-token latency matters, configure a tiny background probe that hits each provider every 30s.

- [ ] **Provider timeouts.** Set `model.timeout_ms` per Model. Default is no timeout — fine for development, dangerous in prod (a hung connection holds an in-flight slot indefinitely).

## Compliance

- [ ] **PII handling.** If you process EU / Californian user data, attach `pii_redact` to output guardrails on user-facing routes.

- [ ] **Prompt/completion capture.** `observability.capture_bodies: false` by default. Turn on only with a sampling rate (`capture_sample_ratio: 0.01`) and a clear retention policy.

- [ ] **Data residency.** If you have requirements, place llmrails, etcd, and provider egress all in the same region. Provider hostnames may resolve to different regions — verify with `dig` or use vendor-specific regional endpoints.

## Backups

- [ ] **etcd snapshot schedule.** `etcdctl snapshot save` on a cron. Restore tested at least once.

- [ ] **Config-as-code mirror.** Optional but recommended: a Terraform / Kubernetes manifest that recreates every entity from scratch. etcd corruption is rare but recoverable via this path.

## Done?

Once everything above is checked, run a synthetic load test (k6 / Vegeta / oha) at 2x your projected peak for at least 30 minutes. Watch the Grafana dashboard — if no panel goes red, you're ready.

## Related docs

- [Kubernetes](./kubernetes.md)
- [etcd Setup](./etcd.md)
- [Observability — Tracing](../observability/tracing.md)
- [Observability — Metrics](../observability/metrics.md)
