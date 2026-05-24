---
title: 'Provider Catalog'
description: 'Every LLM provider llmrails speaks natively. OpenAI, Anthropic, Gemini, DeepSeek, Bedrock, Azure, plus the OpenAI-compatible aggregators (Groq, Fireworks, OpenRouter, xAI, Mistral, and more).'
---

llmrails ships native support for every major provider plus OpenAI-compatible aggregators. The table below maps each `type` to its auth surface and the upstream model-string convention. For per-provider deep dives, scroll to the section below the catalog.

## At a glance

| Provider `type` | Auth | Streaming | Embeddings | Tool use |
| :--- | :--- | :---: | :---: | :---: |
| `openai` | API key | ✅ | ✅ | ✅ |
| `anthropic` | API key | ✅ | — | ✅ |
| `gemini` | API key | ✅ | ✅ | ✅ |
| `gemini-native` | API key | ✅ | — | ✅ |
| `deepseek` | API key | ✅ | — | ✅ |
| `bedrock` | AWS SigV4 (static or IAM role) | ✅ | ✅ (Titan) | ✅ |
| `azure` | API key + deployment | ✅ | ✅ | ✅ |
| `cohere` | API key | ✅ | ✅ | ✅ |
| `groq` | API key | ✅ | — | ✅ |
| `fireworks` | API key | ✅ | — | ✅ |
| `mistral` | API key | ✅ | ✅ | ✅ |
| `openrouter` | API key | ✅ | — | ✅ |
| `xai` | API key | ✅ | — | ✅ |
| `moonshot` / `moonshot_cn` | API key | ✅ | — | ✅ |
| `siliconflow` / `siliconflow_cn` | API key | ✅ | ✅ | ✅ |
| `modelscope` / `modelscope_cn` | API key | ✅ | ✅ | ✅ |
| `stepfun` | API key | ✅ | — | ✅ |
| `zhipuai` | API key | ✅ | ✅ | ✅ |

Everything not listed natively can still be served through `openrouter` (broadest coverage) or a custom OpenAI-compatible provider.

## OpenAI

```bash
curl -X POST http://127.0.0.1:3001/llmrails/admin/providers \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "openai-main",
    "type": "openai",
    "config": {
      "api_key": "sk-..."
    }
  }'

curl -X POST http://127.0.0.1:3001/llmrails/admin/models \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "gpt-4o-mini",
    "model": "gpt-4o-mini",
    "provider_id": "<provider-uuid>"
  }'
```

Optional `config.api_base` overrides the default `https://api.openai.com/v1` — useful for Azure-style proxies or local mocks.

## Anthropic

```json
{
  "name": "claude-prod",
  "type": "anthropic",
  "config": { "api_key": "sk-ant-..." }
}
```

Model strings: `claude-opus-4-7`, `claude-sonnet-4-6`, `claude-haiku-4-5`, etc. llmrails speaks both Anthropic's native `/v1/messages` shape and the OpenAI `/v1/chat/completions` shape against Anthropic — the gateway translates between the two.

## Google Gemini

```json
{
  "name": "gemini-main",
  "type": "gemini",
  "config": { "api_key": "..." }
}
```

Model strings: `gemini-2.5-flash`, `gemini-2.5-pro`, `gemini-3-flash-preview`, etc. Embeddings supported via `text-embedding-004` and successors.

This is the OpenAI-compat shim — talks `/v1beta/openai/chat/completions` upstream. Register the **`gemini-native`** provider type instead when you need:

- Multimodal images with Gemini's full `InlineData` + `FileData` surface (the compat shim is partial).
- Files API uploads for oversized images (see [Multimodal](../features/multimodal.md#files-api-upload-cache)).
- Tool calling via Gemini's native `tools.functionDeclarations` shape.

Config is identical between the two; operators can register both side-by-side and route per-model:

```json
{
  "name": "gemini-vision",
  "type": "gemini-native",
  "config": { "api_key": "..." }
}
```

`gemini-native` talks `/v1beta/models/{model}:generateContent` upstream and supports streaming via `:streamGenerateContent`.

## DeepSeek

```json
{
  "name": "deepseek",
  "type": "deepseek",
  "config": { "api_key": "..." }
}
```

Model strings: `deepseek-chat`, `deepseek-reasoner`.

## AWS Bedrock

Two auth modes:

**Static credentials:**

```json
{
  "name": "bedrock-us-east",
  "type": "bedrock",
  "config": {
    "region": "us-east-1",
    "access_key_id": "AKIA...",
    "secret_access_key": "...",
    "session_token": ""
  }
}
```

**IAM role** (recommended for EC2 / EKS):

```json
{
  "name": "bedrock-us-east",
  "type": "bedrock",
  "config": {
    "region": "us-east-1",
    "use_iam_role": true
  }
}
```

Model strings follow Bedrock's `<vendor>.<model>` convention: `anthropic.claude-3-5-sonnet-20241022-v2:0`, `meta.llama3-70b-instruct-v1:0`, `amazon.titan-embed-text-v2:0`, etc.

## Azure OpenAI

```json
{
  "name": "azure-prod",
  "type": "azure",
  "config": {
    "api_key": "...",
    "api_base": "https://my-instance.openai.azure.com",
    "api_version": "2024-08-01-preview"
  }
}
```

The model string on the `Model` row is the **deployment name** in your Azure resource — not the underlying OpenAI model id.

## OpenAI-compatible aggregators

Groq, Fireworks, OpenRouter, xAI, Mistral, Moonshot, SiliconFlow, ModelScope, StepFun, and ZhipuAI all speak the OpenAI chat-completions shape natively. llmrails handles per-provider quirks (model name prefixes, base URL, regional endpoints) but the config shape is uniform:

```json
{
  "name": "groq",
  "type": "groq",
  "config": { "api_key": "..." }
}
```

For Chinese-region variants (`moonshot_cn`, `siliconflow_cn`, `modelscope_cn`) the only difference is the base URL — the same `type` minus `_cn` reaches the international endpoint.

## Adding a provider not in this list

Two paths, in increasing order of effort:

1. **OpenAI-compatible.** Most newer providers expose a `/v1/chat/completions`-compatible endpoint. Use `type: "openai"` with a custom `api_base`:

   ```json
   {
     "type": "openai",
     "config": {
       "api_key": "...",
       "api_base": "https://my-custom-llm.example.com/v1"
     }
   }
   ```

   Streaming and tool use work as long as the upstream actually implements them.

2. **Native adapter.** For non-OpenAI-shaped APIs (e.g. a SOAP service, a vendor with a unique JSON schema), implement the `ChatTransform` + `ChatFormat` traits in `crates/llmrails-core/src/providers/<your-provider>.rs`. Open an issue first — we may already have it on the roadmap.

## Provider-level circuit breaker

Every provider has a circuit breaker. Repeated failures (configurable threshold) open the breaker for `cool_down_seconds`; new requests get fast-fail `503 Service Unavailable` until a probe succeeds. Tune via the Runtime Settings entity.

See [Routes](../features/routes.md) for how this interacts with attempt fallback.

## Related docs

- [Routes](../features/routes.md) — combining multiple providers with fallback / weighted strategies.
- [Custom Pricing](../features/custom-pricing.md) — for providers without LiteLLM pricing entries (Bedrock per-region rates, self-hosted, etc.).
- [Authentication](../guides/authentication.md) — how client API keys map to allowed Models and thus to providers.
