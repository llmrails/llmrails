---
title: 'OpenAI SDK'
description: 'Point the official OpenAI SDK at llmrails. Works unchanged for Python, Node.js, Go, and Java — just swap the base URL.'
---

The OpenAI SDK works against llmrails with zero changes — just swap the `base_url` (and optionally the API key). Every other line of your code stays the same: `chat.completions.create()`, streaming via `stream=True`, tool use, the lot.

## Python

```python
from openai import OpenAI

client = OpenAI(
    base_url="http://llmrails.internal:3000/v1",
    api_key="my-llmrails-api-key",
)

resp = client.chat.completions.create(
    model="smart-chat",                       # llmrails route name
    messages=[{"role": "user", "content": "hi"}],
)
print(resp.choices[0].message.content)
```

### Streaming

```python
stream = client.chat.completions.create(
    model="smart-chat",
    messages=[{"role": "user", "content": "summarise X"}],
    stream=True,
)
for chunk in stream:
    if chunk.choices[0].delta.content:
        print(chunk.choices[0].delta.content, end="", flush=True)
```

### Tool use

```python
tools = [{
    "type": "function",
    "function": {
        "name": "get_weather",
        "parameters": {
            "type": "object",
            "properties": {"city": {"type": "string"}},
            "required": ["city"],
        },
    },
}]

resp = client.chat.completions.create(
    model="smart-chat",
    messages=[{"role": "user", "content": "what's the weather in SF?"}],
    tools=tools,
)
```

If the route is attached to an [MCP tool group](../features/mcp.md), llmrails merges those tools with the client's `tools` (client's wins on name collision). The gateway can also execute MCP tools server-side — see the MCP doc for the loop semantics.

### Async

```python
from openai import AsyncOpenAI

client = AsyncOpenAI(base_url="http://llmrails.internal:3000/v1", api_key="...")
resp = await client.chat.completions.create(...)
```

## Node.js / TypeScript

```typescript
import OpenAI from "openai";

const client = new OpenAI({
  baseURL: "http://llmrails.internal:3000/v1",
  apiKey: "my-llmrails-api-key",
});

const resp = await client.chat.completions.create({
  model: "smart-chat",
  messages: [{ role: "user", content: "hi" }],
});
```

Streaming uses the same `stream: true` flag and the async iterator.

## Go

```go
package main

import (
    "context"
    openai "github.com/sashabaranov/go-openai"
)

func main() {
    config := openai.DefaultConfig("my-llmrails-api-key")
    config.BaseURL = "http://llmrails.internal:3000/v1"
    client := openai.NewClientWithConfig(config)

    resp, _ := client.CreateChatCompletion(context.Background(),
        openai.ChatCompletionRequest{
            Model: "smart-chat",
            Messages: []openai.ChatCompletionMessage{
                {Role: "user", Content: "hi"},
            },
        })
}
```

## Embeddings

```python
emb = client.embeddings.create(
    model="my-embedding-model",
    input="The quick brown fox.",
)
print(emb.data[0].embedding[:5])
```

`/v1/embeddings` is supported for providers that offer it (OpenAI, Gemini, Cohere, Mistral, Bedrock Titan, etc.).

## What works, what doesn't

| Feature | llmrails support |
| :--- | :--- |
| `/v1/chat/completions` (non-stream + stream) | ✅ |
| `/v1/embeddings` | ✅ |
| `/v1/models` (list) | ✅ — returns configured Models + Routes. |
| Tools / function-calling | ✅ |
| Multi-modal inputs (`image_url`) | ✅ across OpenAI / Anthropic / Bedrock / Gemini. Three URL schemes: inline `data:`, gateway-managed `file:<id>` (recommended for large images — upload via `/v1/files`), or external `http(s)://`. See [Multimodal](../features/multimodal.md). |
| `/v1/files` | ✅ — gateway-owned storage (local FS or S3-compatible). Used by `file:<id>` image references + `/v1/batches`. |
| `/v1/fine_tunes` | — Not implemented. |
| `/v1/audio/*` | — Not implemented. Open an issue if you need this. |
| `/v1/moderations` | ✅ as a guardrail, not exposed directly via the SDK. |
| `n > 1` | ✅ pass-through to upstream. |
| `response_format: json_object` | ✅ pass-through. |

## Headers you'll see back

| Header | Meaning |
| :--- | :--- |
| `x-llmrails-version` | Gateway version. |
| `x-llmrails-request-id` | Same UUID that lands in the event log and trace. Pin it to your client-side logs. |
| `x-llmrails-cache: hit` | Response was served from the route's cache. |
| `x-llmrails-mcp: loop\|passthrough` | MCP loop served this response (only with MCP attached). |

The official SDKs ignore unknown headers — they don't affect your code.

## Cost tracking

The OpenAI SDK returns `usage` on each response (for non-streaming and for the final streaming chunk if you opt in with `stream_options.include_usage`). llmrails populates it from what the upstream reported. The `cost_usd` is **not** in the SDK response — it's in the event log + admin spend endpoint. Use the request id to correlate if you need to surface cost in your app.

## Related docs

- [Quick Start](../getting-started/quick-start.md) — full setup.
- [Authentication](../guides/authentication.md) — how the API key in `api_key` maps to allowed Models.
- [Anthropic SDK](./anthropic-sdk.md) — for `/v1/messages` clients.
