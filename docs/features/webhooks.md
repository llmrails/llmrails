---
title: 'Webhooks'
description: 'Fan out request events, error spikes, budget breaches, and provider health changes to your own HTTP endpoints. HMAC-signed, retried with exponential back-off.'
---

Webhooks send llmrails events to your own HTTP endpoints in near real-time. Use them to ingest into your data warehouse, page on errors, or trigger downstream automation.

## Event types

| Event | When it fires |
| :--- | :--- |
| `request.completed` | Every successful upstream call. Carries the full event log payload. |
| `request.failed` | Same, but for error outcomes. |
| `budget.warning` | A `warn`-action budget tripped. |
| `budget.blocked` | A `block`-action budget blocked a request. |
| `provider.health` | Circuit-breaker state change (open / half-open / closed). |
| `mcp.tool.error` | An MCP `tools/call` returned an error or timed out. |

Subscribe to one or more on each webhook row.

## Define a webhook

```bash
curl -X POST http://127.0.0.1:3001/llmrails/admin/webhooks \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "datadog-pipe",
    "url": "https://intake.example.com/llmrails",
    "secret": "<long-random-string>",
    "events": ["request.failed", "budget.blocked", "provider.health"],
    "enabled": true,
    "max_retries": 5,
    "timeout_ms": 3000
  }'
```

| Field | Default | Notes |
| :--- | :--- | :--- |
| `secret` | — | Used as the HMAC-SHA256 signing key. Rotate by editing the row; in-flight retries continue with the old secret, new deliveries use the new one. |
| `events` | `[]` | Empty = receive nothing (so a freshly created webhook is silent until configured). |
| `max_retries` | `5` | Retry on HTTP `5xx`, `408`, `429`, and network failures. Exponential back-off: 1s, 2s, 4s, 8s, 16s, capped. |
| `timeout_ms` | `3000` | Per-attempt timeout. |
| `enabled` | `true` | Toggle without deleting the row. |

## Delivery semantics

- **At-least-once.** A retried delivery may repeat. Use the `Idempotency-Key` header (see below) to deduplicate on your side.
- **Best-effort ordering.** Events flow through a per-webhook FIFO queue; llmrails preserves order *within one webhook* but does not synchronise across pods. In cluster mode, two events emitted on different pods can arrive at the sink in any order.
- **Bounded queue.** Per-webhook queue capacity is 8 192 events. If your sink stalls past that, llmrails drops the oldest events and bumps `llmrails_webhook_dropped_total{webhook}`. Provision your sink for at least 2× your peak event rate.

## Request shape

`POST <url>` with:

```http
Content-Type: application/json
X-llmrails-Event: request.failed
X-llmrails-Delivery: 2bd6c0e2-2dc9-4b1c-8e8d-6f5d0e2e8b8b   # delivery UUID
X-llmrails-Signature: t=1778538342,v1=<hex-hmac>
Idempotency-Key: <delivery UUID, identical across retries>
User-Agent: llmrails/<version>
```

Body is the event payload — for `request.*` events, the same JSON line written to the LLM log:

```json
{
  "event": "request.failed",
  "ts": 1778538342.144,
  "request_id": "5c6a...",
  "key_id": "...",
  "requested_model": "smart-chat",
  "model_name": "openai-gpt4",
  "provider_id": "...",
  "provider_type": "openai",
  "input_tokens": 0,
  "output_tokens": 0,
  "cost_usd": null,
  "status": "error",
  "error_class": "rate_limited",
  "http_status": 429
}
```

## Signature verification

The `X-llmrails-Signature` header is:

```
t=<unix-seconds>,v1=<hex-hmac>
```

`v1` is `HMAC-SHA256(secret, "<t>.<raw-body>")`. Verify in pseudo-code:

```python
import hmac, hashlib, time

def verify(signature_header, body_bytes, secret):
    parts = dict(p.split("=", 1) for p in signature_header.split(","))
    t = int(parts["t"])
    if abs(time.time() - t) > 300:
        return False  # replay-protect: reject older than 5 minutes
    expected = hmac.new(
        secret.encode(),
        f"{t}.".encode() + body_bytes,
        hashlib.sha256,
    ).hexdigest()
    return hmac.compare_digest(expected, parts["v1"])
```

Reject anything that doesn't pass.

## Success response

Return HTTP `2xx` (any) within the timeout to mark a delivery as successful. Any other status — including `3xx` redirects — is treated as a failure and retried.

## Observability

| Signal | What |
| :--- | :--- |
| `llmrails_webhook_delivered_total&#123;webhook, status}` | Counter, `status` = `success` / `failed` / `dropped`. |
| `llmrails_webhook_delivery_seconds&#123;webhook}` | Histogram of round-trip time. |
| `llmrails_webhook_queue_depth&#123;webhook}` | Gauge — watch this for sink-side back-pressure. |
| Admin UI `/webhooks` | Per-webhook recent-delivery table + retry status. |

## Production checklist

- [ ] Pin a long random `secret` per webhook; never reuse across endpoints.
- [ ] Verify the signature on every delivery.
- [ ] Implement an `Idempotency-Key` dedup window on your side (≥1 hour).
- [ ] Provision sink throughput for ≥2× peak event rate.
- [ ] Monitor `llmrails_webhook_queue_depth` and `llmrails_webhook_dropped_total`.

## Related docs

- [Audit Log](./audit-log.md) — webhook config changes are audit-logged.
- [Event Log Format](../observability/event-log.md) — the JSON shape webhooks deliver.
