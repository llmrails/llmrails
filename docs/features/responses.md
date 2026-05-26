---
title: 'Responses API'
description: 'OpenAI Responses API (POST /v1/responses) routed through every chat provider via Chat-Completions transcode. Streaming SSE, full multimodal, response cache, file:<id> + Files-API upload fallback.'
---

llmrails speaks the OpenAI Responses API natively. Point any client at `POST /v1/responses` and the gateway routes the request through the same provider catalog as `/v1/chat/completions` — Responses requests on Anthropic, Gemini, Bedrock, or any other configured provider get transcoded down to chat-completions for the upstream call, and the reply transcodes back to the Responses shape on the way out.

## The route

| Method | Path |
| :--- | :--- |
| `POST` | `/v1/responses` |

Request body: standard `ResponsesApiRequest` (`model`, `input`, `instructions`, `tools`, `tool_choice`, `stream`, …). `input` can be a plain string (`Text`) or an array of `ResponsesInputItem` (`Message`, `FunctionCallOutput`, …). `content` parts include `InputText`, `InputImage`, and the OpenAI-native `file_id` reference.

## Provider support

**Every chat provider serves Responses.** The gateway runs a Responses → Chat-Completions transcode (`crates/llmrails-core/src/formats/openai/responses.rs`) so providers that don't speak the Responses shape natively still answer correctly. The transcode covers: text input, instructions → system message, tool definitions, multi-image input, function-call output items, and the streaming event sequence.

A native-passthrough fast path (`NativeOpenAIResponsesSupport`) is plumbed in the provider trait for the day a provider implements the Responses shape end-to-end. No concrete provider implements it yet — every Responses call today goes through transcode.

## Multimodal

Image inputs work three ways inside a Responses message part:

| Shape | Behaviour |
| :--- | :--- |
| `{ type: "input_image", file_id: "file-…" }` | OpenAI-native files; resolved by the upstream when the provider is OpenAI. |
| `{ type: "input_image", image_url: { url: "file:<id>" } }` | `file:` scheme references a gateway-managed `/v1/files` entry; inlined as base64 before the upstream call. Per-key isolation enforced. |
| `{ type: "input_image", image_url: { url: "data:..." } }` or `"http(s)://..."` | Standard data URLs and external URLs. External fetches go through the SSRF-hardened fetcher. |

On `gemini-native`, oversize images auto-fall back to a Gemini Files API upload — the resolver picks the fallback when the inline byte ceiling would be exceeded. External HTTP fetches respect a 25 MiB hard cap.

See [Multimodal](./multimodal) for the full resolution rules, the SSRF posture, and the per-provider capability matrix.

## Caching

Responses uses the same response cache as `/v1/chat/completions` (built on `format_handler`). The cache key hashes the post-resolution request body plus (when scope is `per_api_key`) the calling principal's key id. Concurrent requests with the same key share one upstream call via [singleflight](./caching). Streaming responses are also cached when the route has `cache.enabled` — subsequent identical requests replay the cached SSE frames.

## Streaming

`stream: true` switches to SSE. The gateway emits `event: <type>\ndata: <json>` frames matching the OpenAI Responses event sequence (`response.created`, `response.output_item.added`, `response.output_text.delta`, `response.completed`, …). Mid-stream guardrail interceptions emit a terminal `event: error` frame and close the stream — see [Guardrails](./guardrails) for the streaming-aware gating policy.

## Errors

Standard OpenAI envelope `{ error: { message, type, code } }`. Errors map the same way as `/v1/chat/completions`: provider error → 502, timeout → 504, guardrail block → 400 with the `code` set by the guardrail.

## Related

- [Caching](./caching) — cache key shape + singleflight semantics.
- [Multimodal](./multimodal) — image resolution and SSRF guard.
- [Guardrails](./guardrails) — streaming-aware gating including the `response.error` terminal frame.
- [OpenAI SDK](../integrations/openai-sdk) — the official OpenAI client's `responses.create` works unchanged.
