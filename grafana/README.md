# Grafana dashboards

Six dashboards covering every metric the llmrails gateway emits. Each is a Grafana 11.x JSON model file that imports cleanly via the Grafana UI or via the auto-provisioning manifests in this directory.

| Dashboard | Purpose |
|---|---|
| [`overview.json`](./dashboards/overview.json) | Single-pane operator view — request rate, latency p50/p95/p99, TTFT/TTBT, token throughput, cost/min, upstream attempt errors. |
| [`cache.json`](./dashboards/cache.json) | Response cache hit rate + evictions, singleflight role distribution, semantic-cache lookup outcomes + embed duration + similarity heatmap. |
| [`multimodal.json`](./dashboards/multimodal.json) | `file:<id>` + `http(s)://` resolve outcomes, inlined bytes by provider, resolve duration, error / blocked rate. |
| [`batches.json`](./dashboards/batches.json) | Active jobs by provider, terminal-status counter, poll outcomes, job duration. |
| [`plugins.json`](./dashboards/plugins.json) | WASM plugin invocations, latency p99, compile counter, outcome share. |
| [`system-health.json`](./dashboards/system-health.json) | Background task panics, event-bus queue depth, rate-limit throttles + consumption, guardrail stream intercepts, provider client pool size. |

## Import via the Grafana UI

1. **Settings → Data sources → Add data source → Prometheus**, point at whichever Prometheus is scraping the llmrails gateway's `/metrics` endpoint.
2. **Dashboards → Import**, drop in one of the JSON files from [`dashboards/`](./dashboards/) (one at a time), and select the Prometheus datasource you just added when prompted.

Repeat for each dashboard, or use the auto-provisioning path below for a one-shot install.

## Auto-provisioning

The two manifests under [`provisioning/`](./provisioning/) tell Grafana to load the datasource + dashboards at boot, no UI clicks needed:

- [`datasources.yaml`](./provisioning/datasources.yaml) — registers a Prometheus datasource (named `Prometheus`, default) pointing at `http://prometheus:9090`.
- [`dashboards.yaml`](./provisioning/dashboards.yaml) — registers a file provider that loads every JSON file under the mounted dashboards directory.

The [`demo/`](../demo/) docker-compose stack consumes these manifests directly; an operator integrating these dashboards into an existing Grafana mounts this directory at `/etc/grafana/provisioning/` and the dashboards directory at `/var/lib/grafana/dashboards/`.

Standard `docker-compose.yml` snippet for an existing Grafana:

```yaml
services:
  grafana:
    image: grafana/grafana:11.3.0
    volumes:
      - ./grafana/provisioning:/etc/grafana/provisioning:ro
      - ./grafana/dashboards:/var/lib/grafana/dashboards:ro
```

Adjust the Prometheus URL in `datasources.yaml` if your scraper isn't at `http://prometheus:9090`.

## Expected Prometheus scrape job

The dashboards don't filter by `job` label, so any Prometheus instance scraping the gateway's `/metrics` endpoint will populate them. The recommended job name is `llmrails`:

```yaml
# prometheus.yml
scrape_configs:
  - job_name: llmrails
    static_configs:
      - targets: ['llmrails:9090']
```

The gateway's metrics endpoint defaults to `0.0.0.0:9090` (see `LLMRAILS_OBSERVABILITY_PROMETHEUS_LISTEN` in the [environment-variables reference](../docs/reference/environment-variables.md)).

## Metric catalog

The dashboards reference every metric family the gateway emits. The full catalog lives in [`src/utils/metrics.rs`](../src/utils/metrics.rs) (production code, source of truth) and is documented in [`docs/observability/metrics.md`](../docs/observability/metrics.md) (operator-facing).

| Family | Metrics | Dashboard |
|---|---|---|
| Request lifecycle | `llmrails_request_count`, `llmrails_request_latency`, `llmrails_token_count`, `llmrails_core_*` | overview |
| Response cache | `llmrails_cache_lookup_total`, `llmrails_cache_evictions_total`, `llmrails_cache_singleflight_total` | cache |
| Semantic cache | `llmrails_cache_semantic_lookup_total`, `llmrails_cache_semantic_similarity`, `llmrails_cache_semantic_embed_duration_seconds` | cache |
| Multimodal | `llmrails_multimodal_resolve_total`, `llmrails_multimodal_inlined_bytes_total`, `llmrails_multimodal_resolve_duration_seconds` | multimodal |
| Batches | `llmrails_batch_jobs_total`, `llmrails_batch_jobs_active`, `llmrails_batch_poll_total`, `llmrails_batch_job_duration_seconds` | batches |
| WASM plugins | `llmrails_plugin_invocations_total`, `llmrails_plugin_latency_ms`, `llmrails_plugin_compile_total` | plugins |
| Upstream attempt | `llmrails_upstream_attempt_total` | overview |
| Rate limit | `llmrails_ratelimit_throttled_total`, `llmrails_ratelimit_consumption_pct` | system-health |
| Background tasks | `llmrails_background_task_panics_total` | system-health |
| Event bus | `llmrails_event_bus_queue_depth` | system-health |
| Guardrail | `llmrails_guardrail_stream_intercepts_total` | system-health |
| Gateway | `llmrails_gateway_provider_clients_total` | system-health |

## Customising

Each dashboard has:

- **`$DS_PROMETHEUS`** datasource variable — set when importing; no other config needed.
- **`llmrails`** tag — group filter in Grafana's "Manage dashboards" view.
- 30s default refresh, time range varying by dashboard (1h for live ones, 3-6h for batches + system health).

Fork freely. The schema version is 39 (Grafana 11.x); older Grafana versions may refuse to import — upgrade Grafana or re-save the dashboards through the UI of the older version to downgrade them.

## See also

- [`docs/observability/metrics.md`](../docs/observability/metrics.md) — operator-facing description of every metric.
- [`docs/observability/tracing.md`](../docs/observability/tracing.md) — OpenTelemetry tracing setup, separate from these dashboards.
- [`demo/`](../demo/) — docker-compose stack that brings up llmrails + Prometheus + Grafana with these dashboards auto-provisioned.
