---
title: 'Metrics'
description: 'Every Prometheus metric llmrails exports. Naming, labels, unit, and recommended PromQL for the most common dashboards and alerts.'
---

llmrails exports OpenTelemetry metrics that the OTLP exporter pushes to Prometheus. Prometheus appends unit suffixes to histogram names (`_milliseconds_bucket`, `_seconds_bucket`); counters get the standard `_total` suffix. The names below are the **emitted** keys — what you actually query in Prometheus.

For the Jaeger + Prometheus + Grafana setup, see the [Observability quick-start in the demo stack](https://github.com/llmrails/llmrails/tree/main/examples/demo).

## Cardinality philosophy

llmrails is deliberately careful about label cardinality. Common labels:

- `model` (string) — bounded by your configured Model count.
- `provider` (string) — bounded by configured Providers (small).
- `endpoint` (string) — matched route path (e.g., `/v1/chat/completions`).
- `outcome` (enum) — `success` | `timeout` | error class.
- `result` (enum) — bounded per metric, documented inline below.

The `api_key_id` is **never** a label — it would explode cardinality. Per-key data lives in the [Event Log](./event-log.md) and can be aggregated server-side via your TSDB query.

## Request metrics

| Metric | Type | Unit | Labels |
| :--- | :--- | :--- | :--- |
| `llmrails_request_count_total` | counter | — | `method`, `endpoint`, `status_code` |
| `llmrails_request_latency_milliseconds` | histogram | ms | `method`, `endpoint`, `status_code` |
| `llmrails_proxy_overhead_milliseconds` | histogram | ms | `endpoint` |
| `llmrails_token_count_total` | counter | tokens | `model`, `type` (`prompt`/`completion`/`total`) |

`llmrails_proxy_overhead_milliseconds` = request total − upstream call wall time. Streaming caveat: stream-drain time accumulates here, not in the upstream histogram, since the gateway returns at first byte for streaming responses.

## Upstream / provider metrics

| Metric | Type | Unit | Labels |
| :--- | :--- | :--- | :--- |
| `llmrails_core_latency_milliseconds` | histogram | ms | `model` |
| `llmrails_core_first_token_latency_milliseconds` | histogram | ms | `model` |
| `llmrails_core_inter_token_latency_milliseconds` | histogram | ms | `model` |
| `llmrails_core_request_cost_usd` | histogram | USD | `model`, `provider_type` |
| `llmrails_upstream_attempt_total` | counter | — | `provider`, `model`, `outcome`, `attempt_idx` |
| `llmrails_gateway_provider_clients_total` | counter | — | `provider` |

`outcome` values: `success` | `timeout` | error class. Sum of `outcome != "success"` approximates retry-budget consumption.

`llmrails_core_inter_token_latency_milliseconds` p99 tracks upstream throughput variance — alert on regressions here even if first-token latency stays flat.

`llmrails_gateway_provider_clients_total` counts distinct upstream `reqwest::Client`s the gateway has lazily built. Separate counts means bulkheaded providers (each owns its own connection pool).

## Cache

| Metric | Type | Labels |
| :--- | :--- | :--- |
| `llmrails_cache_lookup_total` | counter | `result` (`hit`/`miss`/`skip`) |
| `llmrails_cache_evictions_total` | counter | `reason` (`bytes`/`entries`) |
| `llmrails_cache_singleflight_total` | counter | `role` (`leader`/`follower_wait`/`follower_hit`) |
| `llmrails_cache_semantic_lookup_total` | counter | `result` |
| `llmrails_cache_semantic_similarity` | histogram | — |
| `llmrails_cache_semantic_embed_duration_seconds` | histogram | — |

`cache_lookup_total.result == "skip"` = route has no cache config. Hit rate = `hit / (hit + miss)`.

`cache_semantic_lookup_total.result` values: `hit` | `below_threshold` | `empty` | `dim_mismatch` | `embed_failed` | `recursion` | `disabled` | `shadow_hit`. Alert on `embed_failed` and `recursion` — both indicate misconfiguration. See [Semantic Cache](../features/semantic-cache.md) for threshold-tuning recipes.

## Rate limiting

| Metric | Type | Labels |
| :--- | :--- | :--- |
| `llmrails_ratelimit_throttled_total` | counter | `scope`, `metric` |
| `llmrails_ratelimit_consumption_pct` | gauge | `scope`, `metric` |

Cardinality bounded to `{model, apikey} × {rpm, rpd, tpm, tpd, concurrency}` = 10 series. The gauge is sampled at admin scrape time; spans also carry `llmrails.ratelimit.throttled=true`, `llmrails.ratelimit.scope`, and `llmrails.ratelimit.metric` whenever a request is shed.

## Budgets

| Metric | Type | Labels |
| :--- | :--- | :--- |
| `llmrails_budget_exceeded_total` | counter | `scope`, `action` (`warn`/`block`) |

One increment per triggered budget. Pair with `llmrails_core_request_cost_usd_sum` for $/min burn alerts.

## Multimodal

| Metric | Type | Unit | Labels |
| :--- | :--- | :--- | :--- |
| `llmrails_multimodal_resolve_total` | counter | — | `kind` (`file_id`/`http_url`), `result` |
| `llmrails_multimodal_inlined_bytes_total` | counter | bytes | `provider` |
| `llmrails_multimodal_resolve_duration_seconds` | histogram | — | `kind` |

`result` values: `success` | `cache_hit` | `not_found` | `forbidden` | `too_large` | `blocked` | `fetch_failed` | `storage_error` | `refs_disabled`. Cardinality fixed at 18 series.

## Batches

| Metric | Type | Labels |
| :--- | :--- | :--- |
| `llmrails_batch_jobs_total` | counter | `provider`, `terminal_status` (`completed`/`failed`/`cancelled`/`expired`) |
| `llmrails_batch_poll_total` | counter | `provider`, `result` (`success`/`transient_failure`/`hard_failure`/`unsupported`) |
| `llmrails_batch_jobs_active` | gauge | `provider` |
| `llmrails_batch_job_duration_seconds` | histogram | `provider`, `terminal_status` |

Sustained `transient_failure` indicates upstream churn; `hard_failure` is a per-job fatal. Histogram buckets reflect OpenAI's 24h batch window.

## Guardrails

| Metric | Type | Labels |
| :--- | :--- | :--- |
| `llmrails_guardrail_stream_intercepts_total` | counter | `code` |

Streaming-aware guardrail interceptions, one per terminal SSE frame. `code` carries the adapter-specific error code (e.g., `guardrail_violation`, `bedrock_topic_policy`).

## Reliability

| Metric | Type | Labels |
| :--- | :--- | :--- |
| `llmrails_background_task_panics_total` | counter | `task` |
| `llmrails_etcd_reconnect_total` | counter | `result` (`success`/`failure`) |
| `llmrails_event_bus_dropped_total` | counter | `reason` (`full`/`closed`) |
| `llmrails_event_bus_queue_depth` | gauge | — |
| `llmrails_mcp_event_bus_dropped_total` | counter | `reason` |

`background_task_panics_total` should normally be 0 — any increase points to a bug. `task` label carries the supervisor-assigned name (currently 4 names).

`event_bus_queue_depth` close to capacity precedes `event_bus_dropped_total` ramp. Watch the gauge to predict drops before they happen.

## Outbox (durable event sink)

| Metric | Type | Labels |
| :--- | :--- | :--- |
| `llmrails_outbox_push_total` | counter | `result` |
| `llmrails_outbox_replay_total` | counter | — |

Only emitted when `LLMRAILS_OUTBOX_PATH` is set (durable mode). See [environment variables](../reference/environment-variables.md).

## OIDC admin

Only emitted when admin OIDC is configured (feature flag `oidc-admin`).

| Metric | Type | Labels |
| :--- | :--- | :--- |
| `llmrails_admin_session` | gauge | `state` |
| `llmrails_admin_oidc_pending` | gauge | — |

## Plugin host

| Metric | Type | Labels |
| :--- | :--- | :--- |
| `llmrails_plugin_wasm_*` | various | `plugin`, `hook`, `outcome` |

The plugin host emits a family of counters under the `llmrails_plugin_wasm_` prefix. See [Plugin internals](../internals/plugins.md#metrics) for the full list.

## Recommended dashboards

### "Is it working?" — single screen

```promql
# P95 end-to-end latency, last 5 min
histogram_quantile(0.95, sum by (le) (rate(llmrails_request_latency_milliseconds_bucket[5m])))

# Error rate, last 5 min
sum(rate(llmrails_request_count_total{status_code=~"5.."}[5m]))
  /
sum(rate(llmrails_request_count_total[5m]))

# Cost burn, $/min
sum(rate(llmrails_core_request_cost_usd_sum[1m])) * 60

# Background task panics (should be flat at 0)
sum(rate(llmrails_background_task_panics_total[5m]))
```

### Per-endpoint view

```promql
# Top-10 endpoints by traffic
topk(10, sum by (endpoint) (rate(llmrails_request_count_total[5m])))

# P99 latency per endpoint
histogram_quantile(0.99, sum by (le, endpoint) (rate(llmrails_request_latency_milliseconds_bucket[5m])))

# Cache hit rate
sum(rate(llmrails_cache_lookup_total{result="hit"}[5m]))
  /
sum(rate(llmrails_cache_lookup_total{result=~"hit|miss"}[5m]))
```

### Per-model view

```promql
# P99 upstream latency by model
histogram_quantile(0.99, sum by (le, model) (rate(llmrails_core_latency_milliseconds_bucket[5m])))

# Tokens/sec by model and type
sum by (model, type) (rate(llmrails_token_count_total[5m]))

# Cumulative cost by model, last 1h
sum by (model) (increase(llmrails_core_request_cost_usd_sum[1h]))
```

## Recommended alerts

```yaml
# prometheus.rules.yml
groups:
  - name: llmrails-slo
    interval: 30s
    rules:
      # P99 end-to-end latency > 2s for 5m
      - alert: LlmrailsP99LatencyHigh
        expr: histogram_quantile(0.99, sum by (le) (rate(llmrails_request_latency_milliseconds_bucket[5m]))) > 2000
        for: 5m
        labels: { severity: page }
        annotations:
          summary: "llmrails p99 latency exceeds 2s"

      # 5xx error rate > 5% for 5m
      - alert: LlmrailsErrorRateHigh
        expr: |
          (
            sum(rate(llmrails_request_count_total{status_code=~"5.."}[5m]))
            /
            sum(rate(llmrails_request_count_total[5m]))
          ) > 0.05
        for: 5m
        labels: { severity: page }
        annotations:
          summary: "llmrails 5xx error rate > 5%"

      # Sustained throttling: > 50 rejects/min for 10m
      - alert: LlmrailsThrottlingSustained
        expr: sum(rate(llmrails_ratelimit_throttled_total[5m])) * 60 > 50
        for: 10m
        labels: { severity: warn }
        annotations:
          summary: "llmrails is shedding traffic via ratelimit"

      # Background task panics (any) — supervised panics indicate a bug
      - alert: LlmrailsBackgroundTaskPanic
        expr: rate(llmrails_background_task_panics_total[5m]) > 0
        for: 1m
        labels: { severity: warn }
        annotations:
          summary: "background task {{ $labels.task }} is panicking"

      # Event bus queue depth approaching capacity — drops imminent
      - alert: LlmrailsEventBusBackPressure
        expr: llmrails_event_bus_queue_depth > 800
        for: 5m
        labels: { severity: warn }
        annotations:
          summary: "event bus queue depth > 800, drops imminent"

      # Semantic-cache embed failures — operator misconfiguration
      - alert: LlmrailsSemanticCacheEmbedFailing
        expr: rate(llmrails_cache_semantic_lookup_total{result="embed_failed"}[5m]) > 0
        for: 5m
        labels: { severity: warn }
        annotations:
          summary: "semantic cache embed call is failing"
```

## Grafana dashboards

Six dashboards live in-tree under `grafana/dashboards/`:

| Dashboard | Panels cover |
| :--- | :--- |
| `overview.json` | Total requests, P95 latency, error rate, cost burn |
| `cache.json` | Hit rate, evictions, singleflight role split, semantic-similarity histogram |
| `multimodal.json` | Resolve outcomes, inlined-byte rate by provider, fetch-latency split |
| `batches.json` | Active jobs by provider, terminal-status histogram, poll-result split |
| `plugins.json` | Plugin invocations by hook, fail rate, fuel usage |
| `system-health.json` | Background-task panics, event-bus depth, etcd reconnects |

The provisioning configs in `grafana/provisioning/` auto-load all six when Grafana mounts the directory. See [`examples/demo/docker-compose.yaml`](https://github.com/llmrails/llmrails/tree/main/examples/demo) for a working stack.

## Related docs

- [Distributed Tracing](./tracing.md) — for per-request investigation, not aggregate dashboards.
- [Event Log Format](./event-log.md) — per-request rows for SIEM / data warehouse ingestion.
- [Production Checklist](../deployment/production-checklist.md) — alert wiring + scrape config.
