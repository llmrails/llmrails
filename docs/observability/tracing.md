---
title: 'Distributed Tracing'
description: 'OpenTelemetry tracing in llmrails. Span hierarchy, semantic conventions, sampling, exporter configuration, and what every span attribute means.'
---

llmrails emits OpenTelemetry traces for every request through both the proxy and admin APIs. Configure an OTLP endpoint, point Jaeger / Tempo / Honeycomb / your collector at it, and watch end-to-end latency break down by phase.

## Enable

```yaml
observability:
  otel_endpoint: "http://otel-collector:4317"
  trace_sample_ratio: 0.05      # 5% of requests
  service_name: llmrails
  service_namespace: production
```

Or via env:

```bash
LLMRAILS_OBSERVABILITY_OTEL_ENDPOINT=http://otel-collector:4317
LLMRAILS_OBSERVABILITY_TRACE_SAMPLE_RATIO=0.05
```

Sample at 100% in dev/staging, 1–5% in production. The cost is bandwidth + collector load — at 10K rps × 100% trace, you're shipping ~10K spans/s per pod, which becomes the dominant network egress.

## Prompt and end-user-id capture

Prompt bodies, completion bodies, embedding inputs/outputs, tool definitions, and the request-supplied `user` identifier are **omitted from spans by default**. Most trace backends (Jaeger, Tempo, Honeycomb) persist span attributes in plaintext and grant broader read access than your production database — sending raw prompts there is rarely what an operator wants.

Opt in per axis via the hot-reloadable runtime settings at etcd key `/llmrails/settings/runtime`:

```json
{
  "observability": {
    "capture": {
      "prompts_to_traces": true,
      "user_id_to_traces": false
    }
  }
}
```

| Flag | What it gates |
| :--- | :--- |
| `prompts_to_traces` | `gen_ai.input.messages`, `gen_ai.output.messages`, `llm.input_messages.*`, `llm.output_messages.*`, `gen_ai.tool.definitions`, `llm.tools.*`, embeddings `input.value` / `output.value` / per-vector text and vectors, streaming assembled-text properties. |
| `user_id_to_traces` | OTel `gen_ai.user.id` (sourced from OpenAI `user`, Anthropic `metadata.user_id`, Responses input `user`). |

Both default to `false`. Token counts, latency, finish reasons, request/response IDs, model names, and provider metadata are always captured regardless — they are not considered sensitive.

When the flags are off, the same payloads are still available via the [Event log](./event-log.md) if `logging.sample_rate > 0`; that store is in-process only and easier to access-control.

## Span hierarchy

```
llmrails.proxy.request                            [root span, one per request]
├── llmrails.plugin.on_request_received
├── llmrails.plugin.on_authorize
├── llmrails.guardrail.input                      [per rule]
├── llmrails.cache.lookup
├── llmrails.route.attempt_idx=0                  [per attempt]
│   ├── llmrails.plugin.pre_upstream
│   ├── llmrails.llm.chat_completions             [upstream call]
│   │   ├── llmrails.provider.request
│   │   └── llmrails.provider.response
│   ├── llmrails.mcp.invoke                       [per tool call, when MCP active]
│   │   └── llmrails.mcp.client.tools_call
│   ├── llmrails.guardrail.output
│   └── llmrails.plugin.post_upstream
└── llmrails.cache.store
```

Streaming responses get one extra child:

```
└── llmrails.stream.assemble                      [collector pass over chunks]
```

## Key attributes

The trace follows the OpenTelemetry semantic conventions for GenAI plus llmrails-specific extensions.

### On the root span

| Attribute | Source |
| :--- | :--- |
| `http.request.method` | HTTP verb. |
| `http.route` | Matched router path (`/v1/chat/completions`, `/v1/messages`, etc.). |
| `http.response.status_code` | Final response status. |
| `llmrails.route.name` | Route the client asked for (may be a Route name or a bare Model name). |
| `llmrails.request.id` | The gateway-assigned request UUID. Same value appears in event log + audit log. |
| `llmrails.apikey_id_hash` | Truncated SHA-256 (16 hex chars) of the API-key resource id. Stable per tenant, but the raw id is never sent to the trace backend — see [Event log → key_id_hash](./event-log.md#field-reference) for the rationale. |

### On `llmrails.llm.*` spans

GenAI semantic-convention attributes:

| Attribute | Notes |
| :--- | :--- |
| `gen_ai.system` | Provider type (`openai`, `anthropic`, ...). |
| `gen_ai.request.model` | Upstream model string sent over the wire. |
| `gen_ai.response.model` | Model echoed back by upstream (may differ — Anthropic, Bedrock both do this). |
| `gen_ai.response.finish_reasons` | Array of finish reasons per choice. |
| `gen_ai.usage.input_tokens` | Prompt tokens. |
| `gen_ai.usage.output_tokens` | Completion tokens. |
| `gen_ai.usage.cache_creation.input_tokens` | Cache-write tokens (Anthropic). |
| `gen_ai.usage.cache_read.input_tokens` | Cache-read tokens (Anthropic). |
| `gen_ai.usage.cost_usd` | llmrails-computed cost. |

llmrails extensions:

| Attribute | Notes |
| :--- | :--- |
| `llmrails.route.attempt_idx` | Which attempt in the route this was (0-based). |
| `llmrails.route.attempts_total` | Total attempts in the route. |
| `llmrails.upstream.duration_ms` | Just the upstream call latency, excluding plugin overhead. |
| `llmrails.streamed` | Whether the response was streamed. |
| `llmrails.mcp.path` | `"none"` / `"downgrade"` / `"passthrough"` — which MCP code path served the request. |

### On error

| Attribute | Notes |
| :--- | :--- |
| `error.type` | `gateway_error`, `timeout`, `stream_error`, `guardrail`, `auth`, `budget`. |
| `error.message` | One-line reason. |
| `llmrails.error.class` | `rate_limited`, `upstream_server_error`, `network`, `timeout`, `validation`, etc. — same value that appears in the event log. |

## Sampling

`trace_sample_ratio: 0.05` samples 5% of requests at the root span. Sampling is **head-based** (decided at request intake) so child spans inherit the parent's decision — you never get a partially-sampled trace.

For high-value endpoints (errors, expensive requests) you can force sampling by sending the `X-llmrails-Force-Trace: 1` header from a trusted client. Useful for synthetic checks and on-call investigations.

## Span events

Notable events recorded on the proxy request span:

| Event | When |
| :--- | :--- |
| `attempt.retried` | A `retry_on` error fired and we're moving to the next attempt. |
| `cache.hit` | Response served from cache. |
| `cache.store` | Response written to cache. |
| `guardrail.rejected` | An input or output guardrail blocked the request. |
| `budget.warn` / `budget.block` | A budget tripped. |
| `mcp.tool_call.start` / `mcp.tool_call.complete` | One MCP `tools/call` round-trip. |

## Worked example

A streaming chat-completion against a Route with two attempts, where the first fails with 429 and the second succeeds:

```
[1.2s] llmrails.proxy.request
├── [0.3ms] llmrails.plugin.on_request_received
├── [0.4ms] llmrails.plugin.on_authorize
├── [0.1ms] llmrails.cache.lookup [miss]
├── [220ms] llmrails.route.attempt_idx=0
│   ├── [219ms] llmrails.llm.chat_completions
│   │   ├── error.type=gateway_error
│   │   └── llmrails.error.class=rate_limited
│   └── event: attempt.retried
├── [980ms] llmrails.route.attempt_idx=1
│   ├── [978ms] llmrails.llm.chat_completions
│   │   ├── gen_ai.usage.input_tokens=87
│   │   ├── gen_ai.usage.output_tokens=412
│   │   ├── llmrails.streamed=true
│   │   └── gen_ai.usage.cost_usd=0.001237
│   └── [1.1ms] llmrails.plugin.post_upstream
└── [0.2ms] llmrails.cache.store
```

## Collector setup tips

- **Tail-based sampling at the collector** is a good second sampling stage. llmrails head-samples to reduce ship volume; the collector can keep all errors and a slice of normal traffic.
- **Resource attributes** — set `service.namespace`, `deployment.environment`, `service.version` via `OTEL_RESOURCE_ATTRIBUTES` so dashboards can filter cleanly across environments.
- **Span limits** — llmrails caps per-span attributes at 64 by default to stay under most collector limits. If you raise this, raise the collector limit too.

## Related docs

- [Metrics](./metrics.md) — what gets reported as time-series, not spans.
- [Event Log Format](./event-log.md) — per-request rows that complement traces.
- [Configuration: observability](../reference/configuration.md#observability).
