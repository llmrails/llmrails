---
title: 'Event Log'
description: 'The per-request structured event llmrails produces. JSON schema, sampling, body-capture, and how to ship to Loki / Splunk / a SIEM.'
---

The event log is llmrails's per-request structured output — one JSON object per completed request, written to a sink. Where [traces](./tracing.md) give you span-level latency breakdown and [metrics](./metrics.md) aggregate over time, the event log is the row-by-row record. Ship it to Loki / Splunk / CloudWatch / your SIEM for retention, search, and per-user analytics.

## Default sink

By default events go to stdout as one JSON line per request, on a logger target named `access_log`:

```
2026-05-13T01:25:42.144Z  INFO access_log: llmrails::events: {"request_id":"...","ts":...}
```

Wire your log shipper (Fluent Bit, Vector, OTel collector with `filelog` receiver, Loki Promtail, etc.) at the standard container stdout stream. The `access_log` target lets you split this from operational logs:

```
RUST_LOG=llmrails=warn,access_log=info
```

In-memory: the same events are kept in a bounded ring (default 10 000) so the Admin UI's **Logs** page can show recent rows without your shipper being involved.

## Event schema

```json
{
  "request_id": "d0098b25-c8ad-4716-b5f0-119030d3c38d",
  "ts": 1778538342.144,
  "latency_ms": 4163,

  "key_id_hash": "fb13bc01429bf3a3",
  "requested_model": "smart-chat",
  "model_id": "1c3707af-0cd1-432f-970a-ec1f2927e0a4",
  "model_name": "fast-claude",
  "upstream_model": "anthropic/claude-haiku-4-5",

  "provider_id": "2ed3d8cf-6bb3-4a20-bdfb-4176712b3d03",
  "provider_type": "anthropic",

  "streamed": true,
  "input_tokens": 87,
  "output_tokens": 412,
  "total_tokens": 499,
  "cache_read_input_tokens": 0,
  "cache_creation_input_tokens": 0,

  "cost_usd": 0.001237,

  "status": "ok",
  "error_class": null,
  "http_status": 200,

  "request_body": "...",     // only when capture is on and sampled
  "response_body": "..."     // same
}
```

### Field reference

| Field | Notes |
| :--- | :--- |
| `request_id` | UUID assigned at intake. Matches the trace's root-span attribute. |
| `ts` | Wall clock at event emit time, fractional unix seconds. |
| `latency_ms` | End-to-end gateway latency. For streaming requests this is total stream duration. |
| `key_id_hash` | Truncated SHA-256 (16 hex chars) of the API-key resource id. Stable and deterministic — every event from the same API key carries the same hash, so log-aggregator joins still work — but the raw resource id never leaves the process via the log sink. The unhashed `key_id` is available on the in-memory ring via the Admin API (`GET /llmrails/admin/logs`), where the caller has already authenticated as an operator. |
| `requested_model` | What the client put in `model:` — usually a Route name, sometimes a bare Model name. |
| `model_id`, `model_name` | The Model that actually served (after route resolution + fallback). |
| `upstream_model` | The model string sent over the wire to the provider. |
| `provider_id`, `provider_type` | Same for the Provider entity. |
| `streamed` | Whether the response was delivered as SSE. |
| `input_tokens`, `output_tokens`, `total_tokens` | Token counts as reported by the upstream. |
| `cache_read_input_tokens`, `cache_creation_input_tokens` | Anthropic-style cache token breakdown when applicable. |
| `cost_usd` | llmrails-computed cost. `null` when no pricing entry exists. |
| `status` | `ok` / `error`. |
| `error_class` | One of `rate_limited`, `upstream_server_error`, `network`, `timeout`, `stream`, `serialization`, `validation`, `auth`, `guardrail`, `budget_exceeded`, `breaker_open`. Only set on errors. |
| `http_status` | Upstream HTTP status when the failure carried one. `null` for non-HTTP failures. |
| `request_body`, `response_body` | Only present when capture is enabled and the request was sampled. |

## Capture

Bodies are **not** captured by default. Turn on with care:

```yaml
capture:
  enabled: true
  sample_ratio: 0.01    # 1% sample
  max_body_bytes: 16384 # truncate beyond this
```

- `enabled: true, sample_ratio: 1.0` captures everything — a privacy and storage decision. Don't do this in production without explicit user-facing notice + retention policy.
- Sampled bodies are truncated to `max_body_bytes`. Truncation is byte-aware, not UTF-8-aware — you might end up with a partial codepoint at the boundary; downstream consumers should handle gracefully.
- For streaming responses, `response_body` is the assembled output text (currently — chat-completions and Anthropic; Responses API streaming capture is a follow-up).

## Read

The Admin UI exposes the in-memory ring with rich filtering:

- `/ui/#/logs` page
- Backing endpoint: `GET /llmrails/admin/logs?status=error&model_name=...&contains=foo&limit=100`

`contains` does a substring search across the assembled bodies when capture is on — fast for the ring but not a full-text index.

For long-term retention, query your log-storage backend (Loki, Splunk, etc.) by `request_id` to correlate with a trace or audit row.

## Sampling for capture vs. tracing

These are independent. A request might be:

| Trace sampled | Body captured | What's recorded |
| :---: | :---: | :--- |
| Yes | Yes | Full trace + body in event log. |
| Yes | No | Full trace + event log without bodies. |
| No | Yes | Body in event log, no spans shipped. |
| No | No | Event log without bodies, no spans. |

The event log itself is always written (no sampling on the log itself) — capturing it is cheap, the trace cost is in collector ingestion.

## Webhook delivery

Subscribe a webhook to `request.completed` or `request.failed` to receive event-log rows in near real-time. See [Webhooks](../features/webhooks.md). Useful for:

- Real-time data warehouse ingestion (Snowflake, BigQuery via a small ingest service).
- Per-user analytics (your app stores `key_id → user_id` mapping; events become user-facing usage data).
- SIEM forwarding (write your own bridge that validates the HMAC and forwards to Splunk's HEC, CloudWatch, etc.).

## Cluster mode

In cluster mode every pod writes its own event-log lines to its own stdout. There is no central event log — your log aggregator (Loki, etc.) is what merges them. The `request_id` is unique per request so deduplication isn't a concern.

## PII handling

The event log can carry sensitive data when body capture is on. Two protections:

- Output `pii_redact` guardrails run **before** the response_body field is populated, so what's captured is the post-redacted version.
- For input bodies, redaction at the gateway would change the prompt the model saw — we don't do it. Apply redaction at the log-shipper layer (Vector + a regex transform, etc.) or use a guardrail to reject the request entirely.

## Related docs

- [Distributed Tracing](./tracing.md) — for per-span investigation.
- [Metrics](./metrics.md) — for aggregates over time.
- [Webhooks](../features/webhooks.md) — for fan-out to external systems.
- [Audit Log](../features/audit-log.md) — for admin writes, not request traffic.
