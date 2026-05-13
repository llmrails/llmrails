---
title: 'Metrics'
description: 'Every Prometheus metric llmrails exports. Naming, labels, unit, and recommended PromQL for the most common dashboards and alerts.'
---

llmrails exports Prometheus metrics on a dedicated port (default `:9090`). Wire a `ServiceMonitor` (operator) or scrape annotations on the Deployment, and you have a full latency + cost + cardinality picture.

## Endpoint

```yaml
observability:
  prometheus:
    enabled: true
    listen: 0.0.0.0:9090
```

`curl http://localhost:9090/metrics` returns the standard Prometheus text format.

## Cardinality philosophy

llmrails is deliberately careful about label cardinality. Common labels:

- `model` (string) — bounded by your configured Model count.
- `provider` (string) — bounded by configured Providers (small).
- `route` (string) — bounded by configured Routes.
- `status` (`success` / `error`) — bounded.
- `error_class` (enum) — bounded to ~10 values.

The `key_id` is **never** a label — it would explode cardinality. Per-key metrics live in the [Event Log](./event-log.md) and can be aggregated server-side via your TSDB query.

## Request metrics

| Metric | Type | Unit | Labels | Notes |
| :--- | :--- | :--- | :--- | :--- |
| `llmrails_requests_total` | counter | — | `route`, `model`, `provider`, `status` | One per request. |
| `llmrails_request_duration_seconds` | histogram | seconds | `route`, `model`, `provider`, `status` | End-to-end gateway latency. |
| `llmrails_upstream_duration_seconds` | histogram | seconds | `model`, `provider` | Just the upstream call. |
| `llmrails_first_token_seconds` | histogram | seconds | `model`, `provider`, `streamed` | TTFT for streaming, total for non-streaming. |
| `llmrails_inflight_requests` | gauge | — | `route` | Current in-flight count. Useful as an HPA metric. |

## Token & cost metrics

| Metric | Type | Unit | Labels | Notes |
| :--- | :--- | :--- | :--- | :--- |
| `llmrails_core_tokens_total` | counter | tokens | `kind` (`input`/`output`/`cache_read`/`cache_write`), `model`, `provider` | Lifetime token throughput. |
| `llmrails_core_cost_usd` | histogram | USD | `model`, `provider` | Per-request cost. |
| `llmrails_core_cost_usd_sum` (derived) | counter | USD | same | Lifetime spend (`rate()` for $/min). |

## Routing & retry

| Metric | Type | Labels | Notes |
| :--- | :--- | :--- | :--- |
| `llmrails_route_attempts_total` | counter | `route`, `attempt_idx`, `status` | One per attempt — multiple per request when retries fire. |
| `llmrails_route_fallback_total` | counter | `route`, `from_idx`, `to_idx` | A fallback hop happened. |

## Rate limiting

| Metric | Type | Labels | Notes |
| :--- | :--- | :--- | :--- |
| `llmrails_rate_limit_admitted_total` | counter | `scope_kind`, `kind` (`rpm`/`tpm`/`concurrent`) | Requests that passed. |
| `llmrails_rate_limit_rejected_total` | counter | `scope_kind`, `kind` | Requests that were rejected. |
| `llmrails_rate_limit_concurrent_inflight` | gauge | `scope_kind` | Current in-flight slots (only for concurrent limits). |

## Cache

| Metric | Type | Labels | Notes |
| :--- | :--- | :--- | :--- |
| `llmrails_cache_hits_total` | counter | `route` | Counted once per served hit. |
| `llmrails_cache_misses_total` | counter | `route` | Lookups that found nothing or stale. |
| `llmrails_cache_stored_total` | counter | `route` | Writes after a successful upstream response. |
| `llmrails_cache_size_bytes` | gauge | — | Approximate in-memory cache size. |

## Budgets & spend

| Metric | Type | Labels | Notes |
| :--- | :--- | :--- | :--- |
| `llmrails_budget_blocked_total` | counter | `scope_kind`, `action` (`warn`/`block`) | One per triggered budget. |

## Provider health

| Metric | Type | Labels | Notes |
| :--- | :--- | :--- | :--- |
| `llmrails_provider_circuit_open` | gauge | `provider` | `1` = breaker is open, `0` = closed. |
| `llmrails_provider_probe_total` | counter | `provider`, `status` | Background probe results. |
| `llmrails_provider_errors_total` | counter | `provider`, `class` | Errors counted toward the breaker threshold. |

## Guardrails

| Metric | Type | Labels | Notes |
| :--- | :--- | :--- | :--- |
| `llmrails_guardrail_rejected_total` | counter | `direction` (`input`/`output`), `kind` | One per rejection. |

## MCP

| Metric | Type | Labels | Notes |
| :--- | :--- | :--- | :--- |
| `llmrails_mcp_probe_total` | counter | `server_id`, `status` | One per probe (boot + periodic + force). |
| `llmrails_mcp_invoke_total` | counter | `server_id`, `status` | One per `tools/call`. |
| `llmrails_mcp_invoke_duration_seconds` | histogram | `server_id` | Per `tools/call` latency. |
| `llmrails_mcp_event_bus_dropped_total` | counter | `reason` (`full`/`closed`) | Bumps when an activity event is dropped. |

## Cluster mode

| Metric | Type | Labels | Notes |
| :--- | :--- | :--- | :--- |
| `llmrails_cluster_pod_count` | gauge | — | Live peer count including self. |
| `llmrails_cluster_sync_seconds` | histogram | `kind` (`spend`/`ratelimit`) | Sync round-trip. |
| `llmrails_cluster_stale_peers_total` | counter | — | Peer snapshots pruned as stale. |

## Event bus & webhooks

| Metric | Type | Labels | Notes |
| :--- | :--- | :--- | :--- |
| `llmrails_event_bus_dropped_total` | counter | `reason` (`full`/`closed`) | Chat event log dropped. |
| `llmrails_webhook_delivered_total` | counter | `webhook`, `status` (`success`/`failed`/`dropped`) | One per delivery attempt outcome. |
| `llmrails_webhook_delivery_seconds` | histogram | `webhook` | Round-trip to the sink. |
| `llmrails_webhook_queue_depth` | gauge | `webhook` | In-flight queue depth — watch for sink back-pressure. |

## Config watcher

| Metric | Type | Labels | Notes |
| :--- | :--- | :--- | :--- |
| `llmrails_config_watcher_connected` | gauge | `etcd_host` | `1` when connected, `0` when disconnected. |
| `llmrails_config_watcher_revision` | gauge | — | Latest etcd revision seen. |
| `llmrails_config_watcher_disconnected_total` | counter | — | Lifetime disconnect count. |

## Recommended dashboards

### "Is it working?" — single screen

```promql
# P95 end-to-end latency, last 5 min
histogram_quantile(0.95, sum(rate(llmrails_request_duration_seconds_bucket[5m])) by (le))

# Error rate, last 5 min
sum(rate(llmrails_requests_total{status="error"}[5m])) /
sum(rate(llmrails_requests_total[5m]))

# Cost burn, $/min
sum(rate(llmrails_core_cost_usd_sum[1m])) * 60

# Open circuits
sum(llmrails_provider_circuit_open) by (provider)
```

### Per-route view

```promql
# Top-10 routes by traffic
topk(10, sum by (route) (rate(llmrails_requests_total[5m])))

# P99 latency per route
histogram_quantile(0.99, sum by (le, route) (rate(llmrails_request_duration_seconds_bucket[5m])))

# Cache hit rate per route
sum by (route) (rate(llmrails_cache_hits_total[5m])) /
(sum by (route) (rate(llmrails_cache_hits_total[5m])) + sum by (route) (rate(llmrails_cache_misses_total[5m])))
```

## Recommended alerts

| Symptom | PromQL |
| :--- | :--- |
| P95 latency degraded | `histogram_quantile(0.95, ...) > 2.0` for 10 min |
| Error rate spiking | `llmrails_requests_total&#123;status="error"} rate > 5%` for 5 min |
| Provider circuit open | `llmrails_provider_circuit_open == 1` for 5 min |
| Telemetry dropped | `rate(llmrails_event_bus_dropped_total[5m]) > 0` for 5 min |
| Webhook queue backing up | `llmrails_webhook_queue_depth > 1000` for 5 min |
| Config watcher offline | `llmrails_config_watcher_connected == 0` for 5 min |

## Grafana dashboards

Importable JSON lives at `grafana/llmrails-overview.json` in the repo. Two panels-of-panels: **Latency & Errors** and **Cost & Capacity**.

## Related docs

- [Distributed Tracing](./tracing.md) — for per-request investigation, not aggregate dashboards.
- [Event Log Format](./event-log.md) — per-request rows for SIEM / data warehouse ingestion.
- [Production Checklist](../deployment/production-checklist.md) — recommended alerts.
