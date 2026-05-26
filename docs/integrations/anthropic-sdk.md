---
title: 'Anthropic SDK'
description: 'Point the official Anthropic SDK at llmrails. Native /v1/messages support means streaming, tool use, prompt caching, and the full Messages API work unchanged.'
---

llmrails speaks Anthropic's `/v1/messages` natively. Point the official SDK's `base_url` at the gateway and every feature — streaming, tool use, prompt caching, multi-image — works unchanged.

## Python

```python
import anthropic

client = anthropic.Anthropic(
    base_url="http://llmrails.internal:3000",
    api_key="my-llmrails-api-key",
)

msg = client.messages.create(
    model="fast-claude",                       # llmrails Model name
    max_tokens=1024,
    messages=[{"role": "user", "content": "hi"}],
)
print(msg.content[0].text)
```

Note `base_url` does **not** include `/v1` — the Anthropic SDK adds that itself.

### Streaming

```python
with client.messages.stream(
    model="fast-claude",
    max_tokens=1024,
    messages=[{"role": "user", "content": "summarise X"}],
) as stream:
    for chunk in stream.text_stream:
        print(chunk, end="", flush=True)
```

llmrails emits the canonical `message_start → content_block_* → message_delta → message_stop` sequence. The SDK reassembles it transparently.

### Tool use

```python
tools = [{
    "name": "get_weather",
    "description": "Get the weather in a city",
    "input_schema": {
        "type": "object",
        "properties": {"city": {"type": "string"}},
        "required": ["city"],
    },
}]

msg = client.messages.create(
    model="fast-claude",
    max_tokens=1024,
    tools=tools,
    messages=[{"role": "user", "content": "what's the weather in SF?"}],
)
```

If the route is attached to an [MCP tool group](../features/mcp.md), llmrails merges those tools into `tools` (client's wins on name collision). In-gateway execution: llmrails dispatches the `tool_use` block and continues the conversation automatically — by default via a downgrade-and-replay path that still emits proper Anthropic SSE.

### Prompt caching

```python
msg = client.messages.create(
    model="fast-claude",
    max_tokens=1024,
    system=[
        {
            "type": "text",
            "text": "<long system preamble>",
            "cache_control": {"type": "ephemeral"},
        }
    ],
    messages=[{"role": "user", "content": "hi"}],
)
```

Anthropic's native prompt caching works through llmrails — `cache_creation_input_tokens` and `cache_read_input_tokens` appear in both the SDK response and the event log.

## Node.js / TypeScript

```typescript
import Anthropic from "@anthropic-ai/sdk";

const client = new Anthropic({
  baseURL: "http://llmrails.internal:3000",
  apiKey: "my-llmrails-api-key",
});

const msg = await client.messages.create({
  model: "fast-claude",
  max_tokens: 1024,
  messages: [{ role: "user", content: "hi" }],
});
```

### Streaming

```typescript
const stream = await client.messages.stream({
  model: "fast-claude",
  max_tokens: 1024,
  messages: [{ role: "user", content: "hello" }],
});

for await (const event of stream) {
  // Same event shape as direct Anthropic.
  if (event.type === "content_block_delta") {
    process.stdout.write(event.delta.text);
  }
}
```

## What's served

| Endpoint | Status |
| :--- | :--- |
| `POST /v1/messages` | ✅ Native shape end-to-end. |
| `POST /v1/messages` with `stream: true` | ✅ Native SSE. |
| Tools (`tool_use` / `tool_result`) | ✅ End-to-end. |
| Prompt caching (`cache_control: ephemeral`) | ✅ Tokens reported separately. |
| Multi-image (`source: base64`) | ✅ Pass-through. |
| Multi-image (`source: url`) | ✅ Anthropic fetches server-side; the gateway round-trips signed-URL query strings unchanged. |
| Gateway `file:<id>` image references (`source: { type: "url", url: "file:..." }`) | ✅ Resolved to inline base64 before forwarding; per-API-key file isolation enforced. See [Multimodal](../features/multimodal.md). |
| `POST /v1/complete` (legacy text completions) | — Not implemented; long deprecated. |

## Pointing OpenAI-format clients at Anthropic

If your codebase uses the OpenAI SDK but you want to call Anthropic, register the Anthropic provider in llmrails and put it on a Route, then call via the OpenAI SDK's `/v1/chat/completions`:

```python
# OpenAI SDK, talking to Claude via llmrails
from openai import OpenAI
client = OpenAI(base_url="http://llmrails.internal:3000/v1", api_key="...")
resp = client.chat.completions.create(
    model="fast-claude",                  # backed by an Anthropic Provider
    messages=[{"role": "user", "content": "hi"}],
)
```

llmrails translates between the two shapes — `tool_calls` ↔ `tool_use`, `messages[i].content` parts, finish reasons, etc. The translation layer is tested round-trip but extremely complex shapes (e.g. multi-modal with specific media types) are best served by the SDK that matches the underlying model.

## Headers you'll see back

Same as the [OpenAI SDK doc](./openai-sdk.md#headers-youll-see-back). The `x-llmrails-mcp` header tells you whether the MCP loop served the response, and the `x-llmrails-cache: hit` header signals a cache hit. The Anthropic SDK ignores them, but they're useful when diagnosing from `curl`.

## Related docs

- [MCP Gateway](../features/mcp.md)
- [Routes](../features/routes.md)
- [Providers Catalog](../providers/overview.md)
