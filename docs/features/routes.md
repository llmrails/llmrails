---
title: 'Routes (Fallback & Weighted)'
description: 'Define named routes with fallback or weighted attempt lists, per-route retry policies, and per-route tool / cache / guardrail config. The unit llmrails uses to compose model behaviour.'
---

A **Route** is the unit llmrails uses to compose model behaviour. Where a Model row says *"this is the OpenAI endpoint to call"*, a Route says *"when a client asks for `agentic-route`, try Anthropic first, then OpenAI, retry on 429, cache for five minutes, attach these MCP tools."*

If a request's `model` field matches a Route name, the Route's strategy decides which underlying Model serves it. Routes coexist with bare Models — clients can request either.

## Strategy

```json
{
  "name": "smart-chat",
  "strategy": "fallback",
  "attempts": [
    { "model_name": "primary-claude" },
    { "model_name": "fallback-openai" },
    { "model_name": "fallback-deepseek" }
  ]
}
```

| Strategy | Primary selection | When the next attempt fires |
| :--- | :--- | :--- |
| `fallback` (default) | First element of `attempts` | On `retry_on` errors from the previous attempt |
| `weighted` | Random pick weighted by `attempts[*].weight` | Same as above — once the first pick fails, fallback semantics take over for the remaining attempts |

Weighted is for traffic shaping (canary, A/B, cost optimization). Fallback is for resilience.

### Stable weighted selection

Each request gets a stable seed at intake. The same seed always picks the same primary — retries against the upstream don't accidentally re-roll the model. This matters for idempotency and audit clarity.

## Retry policy

```json
{
  "retry_policy": {
    "max_attempts": 3,
    "retry_on": ["rate_limited", "upstream_server_error", "timeout"]
  }
}
```

| `retry_on` value | Maps to |
| :--- | :--- |
| `rate_limited` | Upstream 429 |
| `upstream_server_error` | Upstream 5xx |
| `network` | TCP / DNS / connection-reset failures before any byte was sent |
| `timeout` | Per-attempt timeout elapsed |
| `stream` | Mid-stream error (rare — only fires before any token reached the client) |
| `serialization` | Upstream emitted JSON that didn't deserialize |

Defaults when `retry_policy` is omitted: all attempts in the list, every error class above except `stream` and `serialization`.

**Fallback is no longer safe after the upstream has started writing tokens.** If an attempt produces *any* response chunk before failing, llmrails returns the error to the client rather than retrying — flipping models mid-stream would corrupt the client's parser.

## Caching

A route's response cache short-circuits identical follow-up requests:

```json
{
  "cache": {
    "enabled": true,
    "ttl_seconds": 300,
    "ignore_fields": ["user", "metadata"]
  }
}
```

See [Response Caching](./caching.md) for details. Streaming hits replay via per-adapter SSE chunks; non-streaming hits return the cached body directly.

## Multimodal

Per-route image-input policy:

```json
{
  "multimodal": {
    "enabled": true,
    "max_inline_bytes_per_request": 26214400,
    "allow_external_urls": true,
    "allow_file_refs": true
  }
}
```

Three URL schemes accepted in `image_url.url`: inline `data:`, gateway-managed `file:<id>` (per-key isolation), and external `http(s)://`. The gateway translates each scheme to whatever the resolved upstream expects (inline base64 for Bedrock + gemini-native, `Url` source for Anthropic, Files-API upload for oversized gemini-native payloads).

See [Multimodal](./multimodal.md) for the full schemes / providers / SSRF / Files-API surface.

## Guardrails

Per-route input/output filters. Attach as many as you like:

```json
{
  "guardrails": {
    "input": [
      { "kind": "regex_block", "pattern": "(?i)(ssn|social security)", "reason": "PII" },
      { "kind": "max_tokens", "max_tokens": 8192 }
    ],
    "output": [
      { "kind": "pii_redact" }
    ]
  }
}
```

See [Guardrails](./guardrails.md) for the full rule catalog.

## MCP tools

Attach one or more [Tool Groups](./mcp.md) to merge their cached tools into every request matching this route:

```json
{
  "mcp_tool_groups": ["github-tools", "docs-search"],
  "mcp_streaming_passthrough": false
}
```

## Full example

```bash
curl -X POST http://127.0.0.1:3001/llmrails/admin/routes \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "smart-chat",
    "strategy": "fallback",
    "attempts": [
      { "model_name": "claude-sonnet-4-6" },
      { "model_name": "openai-gpt-4o" },
      { "model_name": "deepseek-chat" }
    ],
    "retry_policy": {
      "max_attempts": 3,
      "retry_on": ["rate_limited", "upstream_server_error", "timeout"]
    },
    "cache": {
      "enabled": true,
      "ttl_seconds": 300,
      "ignore_fields": ["user"]
    },
    "guardrails": {
      "output": [{ "kind": "pii_redact" }]
    },
    "mcp_tool_groups": ["github-tools"]
  }'
```

Clients now hit it like any other model:

```bash
curl -X POST http://127.0.0.1:3000/v1/chat/completions \
  -H "Authorization: Bearer my-api-key" \
  -d '{ "model": "smart-chat", "messages": [...] }'
```

## Operational notes

- **Name collisions.** Route name must be globally unique; admin write fails if a Model already owns the name.
- **Unknown model references.** Admin writes are rejected if any `attempts[*].model_name` doesn't match a configured Model. Catches typos before traffic hits.
- **Hot-reload.** Route changes propagate via etcd watch in &lt;100 ms across every gateway pod. No restart needed.
- **Observability.** Every event log row carries `requested_model` (what the client asked for — usually a Route name) and `model_name` (the attempt that actually served). Span attribute `llmrails.route.attempt_idx` records which attempt won.

## Related docs

- [Response Caching](./caching.md)
- [Semantic Cache](./semantic-cache.md)
- [Multimodal](./multimodal.md)
- [Guardrails](./guardrails.md)
- [MCP Gateway](./mcp.md)
- [Model Management](../guides/model-management.md)
