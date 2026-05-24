---
title: 'Response Caching'
description: 'Cut LLM cost and latency with per-route response caching. SHA-256 fingerprinting, ignore-fields, streaming replay, and per-route purge.'
---

llmrails caches successful upstream responses per-route. Identical follow-up requests within `ttl_seconds` are served from cache — never billed, never streamed from the provider.

## Enable

Per-route, in the Route's `cache` config:

```json
{
  "name": "smart-chat",
  "attempts": [{ "model_name": "openai-gpt4" }],
  "cache": {
    "enabled": true,
    "ttl_seconds": 300,
    "ignore_fields": ["user", "metadata", "request_id"]
  }
}
```

| Field | Default | Meaning |
| :--- | :--- | :--- |
| `enabled` | `true` | Master switch. `false` is equivalent to omitting the whole block. |
| `ttl_seconds` | `300` (5 min) | Lifetime of a cached entry. |
| `ignore_fields` | `[]` | Top-level fields stripped from the body before hashing. Use this for caller-bookkeeping fields that don't change semantics (`user`, request IDs, telemetry tokens, etc.). |

Cache is **opt-in.** Routes without a `cache` block never store or look up.

## Key composition

The cache key is `sha256(canonical_json(stripped_body) || ":" || api_key_identifier)`:

- `api_key_identifier` is part of the key — keys can't probe each other's hits.
- `stripped_body` is the request JSON with `ignore_fields` removed.
- Canonical JSON keeps key order stable so two semantically identical bodies always hash the same.
- The body is hashed **after** multimodal resolution. `file:<id>` references and gateway-inlined `http(s)://` URLs flatten to inline `data:` (or to a `gemini-file:` reference) before hashing, so a retry of the same file content + same prompt hits cache regardless of which scheme the caller used.

## Order of operations

Cache lookup happens **after** authentication, model access checks, and input guardrails. Two consequences:

1. An unauthorized request can never probe cache state.
2. A toxic prompt that would be blocked by guardrails can never be re-served from cache, even if a clean run is sitting there from before the rule was added.

The reverse is true on writes: a cached response is re-validated against the current output guardrails on every hit. Tighten a rule, hits stop serving the violating body — no manual purge required.

## Streaming hits

Streaming requests can still hit the cache. The adapter's `replay_cached_chunks` hook converts a stored JSON body into a sequence of SSE events that mirror what a fresh upstream stream would emit:

- **Chat-completions** — one `chat.completion.chunk` delta carrying the full assistant message + `[DONE]`.
- **Anthropic /messages** — `message_start` → `content_block_start` → `content_block_delta` → `content_block_stop` per block → `message_delta` → `message_stop`.
- **Responses API** — `response.created` → `response.in_progress` → per-output-item lifecycle → `response.completed`.

The client gets a stream that looks identical to a real upstream's. They cannot tell whether the response was cached unless they inspect the `x-llmrails-cache: hit` header.

## Purge

### Drop one route's cache

```bash
curl -X POST "http://127.0.0.1:3001/llmrails/admin/cache/purge?route_name=smart-chat" \
  -H "Authorization: Bearer $ADMIN_KEY"
```

### Drop everything

```bash
curl -X POST http://127.0.0.1:3001/llmrails/admin/cache/purge \
  -H "Authorization: Bearer $ADMIN_KEY"
```

Both return `{"purged": <count>}`. The Admin UI's **Caching** page exposes the same actions with a confirmation step.

## What's NOT cached

- Non-2xx responses.
- Tool-using turns inside an in-flight MCP execution loop (only the final response, after the loop converges).
- Streaming responses on adapters that don't implement `replay_cached_chunks` (none today — all three adapters do).
- Requests that fail an output guardrail re-validation on hit.

## Observability

| Metric | Notes |
| :--- | :--- |
| `llmrails_cache_hits_total&#123;route}` | Bumps on every served hit. |
| `llmrails_cache_misses_total&#123;route}` | Bumps on a miss (or on a stale entry pruned during lookup). |
| `x-llmrails-cache: hit` | Response header on every served cache hit, streaming or not. |

The cache lives in-process and is **not** replicated across gateway pods. Two clients hitting two pods will each independently warm their pod's cache. Set the TTL to a value that's tolerable as a per-pod warm-up.

## When NOT to cache

- Anything with personalised output (`user`-keyed responses you can't strip — or where stripping changes the answer).
- Anything stateful (function-call tools that mutate the world).
- High-volume single-use prompts where the hit rate is essentially zero — wastes memory.
- Where output must be fresh by policy (legal compliance, real-time data).

## Related docs

- [Routes](./routes.md) — where the `cache` block sits.
- [Guardrails](./guardrails.md) — output guardrails re-validate cached bodies on every hit.
- [Spend & Budgets](./budgets-and-spend.md) — cached hits are free; budget counters do not advance.
