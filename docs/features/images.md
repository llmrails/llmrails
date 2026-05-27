---
title: 'Images'
description: 'OpenAI-compatible /v1/images/generations, /v1/images/edits, /v1/images/variations. Per-key cache on generations; edits and variations skip the cache by design.'
---

llmrails exposes the three OpenAI image endpoints. Generation gets a per-key response cache with singleflight (two callers asking for the same prompt share one upstream call); edits and variations skip the cache because their multipart input rarely repeats verbatim and the body-hash cost isn't worth it.

## Routes

| Method | Path | Body cap | Cached? |
| :--- | :--- | :--- | :--- |
| `POST` | `/v1/images/generations` | 10 MB (default) | yes, per-key + singleflight |
| `POST` | `/v1/images/edits` | 8 MB | no |
| `POST` | `/v1/images/variations` | 8 MB | no |

The 8 MB caps on edits and variations match OpenAI's documented upload limit for image edits — generated images aren't useful above that size and the gateway rejects oversize multipart bodies before allocating any buffer.

## Format

OpenAI-compatible only.

```bash
# Generate
curl https://gateway/v1/images/generations \
  -H "Authorization: Bearer $LLMRAILS_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"dall-e-3","prompt":"a watercolor mountain","n":1,"size":"1024x1024"}'

# Edit (multipart)
curl https://gateway/v1/images/edits \
  -H "Authorization: Bearer $LLMRAILS_KEY" \
  -F image=@photo.png \
  -F mask=@mask.png \
  -F prompt="add a small boat on the lake" \
  -F n=1

# Variation (multipart)
curl https://gateway/v1/images/variations \
  -H "Authorization: Bearer $LLMRAILS_KEY" \
  -F image=@photo.png \
  -F n=2
```

## Provider support

Only providers that implement the `ImageGenTransform` trait serve these routes — currently **OpenAI** and **Azure**. Every other provider returns HTTP 501 (`image_generation_not_supported`). Edits and variations are gated separately: a provider can implement generation but not edits/variations; missing impls also return 501.

## Caching

Generation is the only image endpoint with a response cache. The cache key hashes the JSON request body plus (when scope is `per_api_key`) the calling principal's key id. Two requests with the same `(api_key, model, prompt, n, size, quality, style)` reuse one upstream call via [singleflight](./caching), and the generated image URLs (or base64) are stored per route.

- **Scope:** `per_api_key` by default; set `cache.scope: global` on the route for single-tenant deployments.
- **TTL:** inherits the route's `cache.ttl_seconds`. Be conservative — DALL·E image URLs expire on OpenAI's CDN.

Edits and variations skip the cache deliberately. Their multipart input includes raw image bytes and rarely matches verbatim across requests, so the hash + store cost dwarfs any hit benefit.

## Streaming

Not supported on any image endpoint. Generation returns the full response once the upstream finishes; edits and variations return a single response envelope.

## Errors

Standard OpenAI envelope `{ error: { message, type, code } }`. Common shapes:

| Code | HTTP | Meaning |
| :--- | :--- | :--- |
| `image_generation_not_supported` | 501 | The matched provider doesn't implement images. |
| `gateway_error` | 502 | Upstream returned an error or invalid payload. |
| `upstream_timeout` | 504 | Upstream took longer than the configured timeout. |

## Related

- [Caching](./caching) — how the generations cache key is built and how singleflight collapses concurrent requests.
- [Providers Catalog](../providers/overview) — which providers carry the `ImageGenTransform` trait.
- [OpenAI SDK](../integrations/openai-sdk) — the official OpenAI client's image methods work unchanged.
