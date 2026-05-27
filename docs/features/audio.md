---
title: 'Audio'
description: 'OpenAI-compatible /v1/audio/transcriptions, /v1/audio/translations, and /v1/audio/speech. Routes calls to OpenAI or Azure with per-key cache on speech.'
---

llmrails exposes the three OpenAI audio endpoints. Transcription and translation are stateless passthroughs sized for typical Whisper uploads; speech (text-to-audio) gets a per-key response cache with singleflight so two callers asking for the same line don't both pay the upstream call.

## Routes

| Method | Path | Body cap | Cached? |
| :--- | :--- | :--- | :--- |
| `POST` | `/v1/audio/transcriptions` | 25 MB | no |
| `POST` | `/v1/audio/translations` | 25 MB | no |
| `POST` | `/v1/audio/speech` | 10 MB (default) | yes, per-key + singleflight |

## Format

OpenAI-compatible only. Transcription / translation take a multipart body with a `file` field plus the usual OpenAI knobs (`model`, `language`, `prompt`, `response_format`, `temperature`). Speech takes JSON (`model`, `voice`, `input`, `response_format`, `speed`) and returns binary audio.

```bash
# Transcribe an mp3
curl https://gateway/v1/audio/transcriptions \
  -H "Authorization: Bearer $LLMRAILS_KEY" \
  -F file=@meeting.mp3 \
  -F model=whisper-1

# Speech synthesis
curl https://gateway/v1/audio/speech \
  -H "Authorization: Bearer $LLMRAILS_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"tts-1","voice":"alloy","input":"Hello, world."}' \
  --output hello.mp3
```

## Provider support

Only providers that implement the `AudioTransform` trait serve these routes — currently **OpenAI** and **Azure**. Every other provider returns HTTP 501 (`audio_not_supported`). Azure uses deployment-scoped path templates, OpenAI uses the standard `/v1/audio/*` paths.

## Caching

Speech is the only audio endpoint with a response cache. The cache key hashes the request body plus (when scope is `per_api_key`) the calling principal's key id. Two requests with the same `(api_key, model, voice, input, response_format, speed)` reuse one upstream call via [singleflight](./caching), and the resulting audio is stored per route.

- **Per-entry cap:** 5 MiB. Outputs larger than this bypass the cache with a warning and stream straight to the caller.
- **Scope:** `per_api_key` by default; set `cache.scope: global` on the route for single-tenant deployments.
- **TTL:** inherits the route's `cache.ttl_seconds`.

Transcription and translation deliberately skip the cache — the input is a binary blob the gateway hashes only once for cache-key purposes; for typical Whisper traffic the hit rate doesn't justify the per-request overhead.

## Streaming

Not supported on any audio endpoint. Speech returns the full audio body once the upstream completes. Transcription and translation return a single JSON envelope.

## Errors

Standard OpenAI envelope `{ error: { message, type, code } }`. Common shapes:

| Code | HTTP | Meaning |
| :--- | :--- | :--- |
| `audio_not_supported` | 501 | The matched provider doesn't implement audio. |
| `gateway_error` | 502 | Upstream returned an error or invalid payload. |
| `upstream_timeout` | 504 | Upstream took longer than the configured timeout. |

## Related

- [Caching](./caching) — how the speech cache key is built and how singleflight collapses concurrent requests.
- [Providers Catalog](../providers/overview) — which providers carry the `AudioTransform` trait.
- [OpenAI SDK](../integrations/openai-sdk) — point the official OpenAI client at the gateway and the audio methods work unchanged.
