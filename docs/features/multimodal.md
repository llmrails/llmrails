---
title: 'Multimodal'
description: 'Inline image inputs across OpenAI / Anthropic / Bedrock / Gemini. file:<id> + http(s):// + data: schemes, per-key isolation, SSRF-hardened external fetch, gemini-native Files API fallback for oversized blobs.'
---

Multimodal lets a route accept image inputs in ChatCompletion / Anthropic Messages / OpenAI Responses requests and forward them to whichever upstream the route resolves to. The gateway normalises three URL schemes (`data:` / `file:<id>` / `http(s)://`) into the right shape for each provider — inline base64 for Bedrock and Gemini-native, server-side fetch for Anthropic, Files-API upload for Gemini when content is too large to inline.

It is **on by default** on every route (`RouteMultimodal::enabled = true`). The route policy controls the inline byte ceiling and which schemes callers may use; per-key file isolation is enforced unconditionally.

## TL;DR

- **One request shape, four providers.** Callers send OpenAI ChatCompletion `image_url` (or Anthropic Messages `image` / Responses `input_image`) and the gateway maps to the upstream's native multimodal surface.
- **Three URL schemes:** `data:image/png;base64,…` (inline), `file:<id>` (gateway-managed `/v1/files` reference), `http(s)://…` (external URL). `file:<id>` is per-api-key — cross-key access returns 403.
- **SSRF-hardened external fetch.** When the resolved provider can't fetch external URLs server-side (Bedrock, gemini-native), the gateway pulls the bytes through a DNS-validated fetcher that blocks RFC1918 / loopback / link-local / multicast / IPv6 ULA / IPv4-mapped-v6 private at lookup time.
- **gemini-native Files API.** Oversized payloads (over the route's `max_inline_bytes_per_request` ceiling) on a `gemini-native` route auto-upload to Google's Files API and reference the returned `fileUri` instead of inlining. Per-key, per-content-hash cache with 47h TTL.
- **25 MiB default ceiling.** Operators can raise or lower per-route.

## URL schemes

| Scheme | Where the bytes live | Gateway behaviour |
|---|---|---|
| `data:image/<mime>;base64,<payload>` | Inline in the request body | Passes through verbatim (Anthropic / OpenAI vision) or decoded for inline-only providers (Bedrock, gemini-native). |
| `file:<id>` | Gateway's `/v1/files` store, owned by the calling api key | Resolved to inline base64 before guardrails / cache / upstream. Per-key isolation: a file owned by another key returns 403. |
| `http(s)://…` | External web | Pass-through when the resolved provider can fetch server-side (Anthropic). Pre-inlined via SSRF-hardened fetch when it can't (Bedrock, gemini-native). |
| `gemini-file:<mime>;<uri>` | Gemini Files API | Internal scheme composed by the proxy after a Files-API upload — never set by callers. The `gemini-native` translator emits this as a `fileData` part. |

`file:<id>` is the recommended primary scheme. Callers `POST /v1/files` with `purpose=vision`, get back a `file-<uuid>` id, then reference it as `"image_url": { "url": "file:file-<uuid>" }`. The reference scopes to the uploading api-key automatically.

## Provider behaviour matrix

| Provider | Inline `data:` | `http(s)://` server-fetch | Files API upload |
|---|---|---|---|
| OpenAI / Azure / OpenRouter | ✅ pass-through | ✅ pass-through | n/a |
| Anthropic | ✅ pass-through (`Base64` source) | ✅ pass-through (`Url` source) | n/a |
| Bedrock | ✅ decoded → `BedrockImageBlock` | ❌ pre-inlined by gateway | n/a |
| `gemini-native` | ✅ decoded → `InlineData` | ❌ pre-inlined by gateway | ✅ for oversized blobs |
| `gemini` (OpenAI-compat shim) | ✅ pass-through | ✅ pass-through | n/a |

Two capability flags on `Provider` drive the matrix above:

- **`accepts_external_image_urls()`** — false for Bedrock + `gemini-native`. When false, the gateway's `ExternalFetcher` pulls the bytes and inlines them before `transform_request` runs.
- **`supports_files_api_uploads()`** — true only for `gemini-native`. When true, oversized `file:<id>` references (and oversized `http(s)://` fetches) fall back to a Files-API upload instead of erroring with `413 multimodal_payload_too_large`.

Both flags fire when **any** attempt in a multi-provider route has the requirement, so Anthropic-primary / Bedrock-fallback routes inline external URLs too (the wasted-on-primary cost is the price of fallback safety).

## Route configuration

Multimodal policy lives on `Route.multimodal`. Defaults preserve today's behaviour; an existing route doesn't need to be touched to keep working:

```json
{
  "name": "vision-route",
  "multimodal": {
    "enabled": true,
    "max_inline_bytes_per_request": 26214400,
    "allow_external_urls": true,
    "allow_file_refs": true
  }
}
```

| Field | Default | Notes |
|---|---|---|
| `enabled` | `true` | Master toggle. `false` disables resolution entirely; `file:<id>` and `http(s)://` URLs flow through to upstream verbatim (and will fail at the provider). |
| `max_inline_bytes_per_request` | `25 * 1024 * 1024` (25 MiB) | Running total of bytes inlined per request. On `gemini-native`, oversized content uploads to Files API instead of erroring. Other providers return 413. |
| `allow_external_urls` | `true` | When `false`, `http(s)://` schemes return 400 `external_url_blocked`. |
| `allow_file_refs` | `true` | When `false`, `file:<id>` schemes return 400 `file_refs_disabled`. |

The byte ceiling is per-request, not per-image — multiple images in one request accumulate against the same budget.

## The `gemini-native` provider

`gemini-native` is a separate provider type from the existing OpenAI-compat `gemini` shim. The native provider talks `POST /v1beta/models/{model}:generateContent` (and `:streamGenerateContent`) instead of `/v1beta/openai/chat/completions`, which gives the gateway access to Gemini's full multimodal surface — inline images, the Files API for oversized payloads, and the function-calling shape Google documents.

Pick it when you want:

- **Multimodal images.** The compat shim's image handling is partial; `gemini-native` exposes the full `InlineData` + `FileData` part shape.
- **Streaming with tool calls in one provider.** The `:streamGenerateContent` SSE translator emits OpenAI-shaped `ChatCompletionChunk` deltas including `tool_calls` deltas.
- **Files API uploads.** Oversized files automatically route through `POST /upload/v1beta/files` and reference `fileUri` in subsequent requests.

Stick with `gemini` when you need behavioural parity with the OpenAI-compat shim (and don't need multimodal beyond what the shim handles).

Provider config is identical between the two — operators just register a second `Provider` entity with `type: "gemini-native"`:

```json
{
  "name": "gemini-vision",
  "type": "gemini-native",
  "config": {
    "api_key": "AIza...",
    "api_base": "https://generativelanguage.googleapis.com"
  }
}
```

### The `gemini-file:` internal scheme

When the proxy uploads a blob to Gemini's Files API, it composes a sentinel URL of the shape `gemini-file:<mime_type>;<file_uri>` and rewrites the request body to use it. The `gemini-native` translator recognises this scheme and emits a `GeminiPart::FileData` part. **Callers never construct this scheme** — it's only produced by the proxy's pre-translation step.

## SSRF policy

The `ExternalFetcher` (used by Bedrock and `gemini-native` for pre-inlining `http(s)://`) refuses to connect to:

- **IPv4 loopback** (`127.0.0.0/8`) and unspecified (`0.0.0.0/8`)
- **IPv4 private** (`10/8`, `172.16/12`, `192.168/16`)
- **IPv4 link-local** (`169.254/16` — includes AWS metadata `169.254.169.254`)
- **IPv4 multicast / broadcast** (`224/4`, `255.255.255.255`)
- **IPv6 loopback** (`::1`) and unspecified (`::`)
- **IPv6 link-local** (`fe80::/10`)
- **IPv6 ULA** (`fc00::/7`)
- **IPv6 multicast** (`ff00::/8`)
- **IPv4-mapped IPv6** where the inner v4 falls in any of the above

The check happens at DNS-resolver layer (via a custom `reqwest::dns::Resolve` impl), so DNS rebinding can't swap in a private IP at connect time. Defense-in-depth: URLs with IP-literal hosts (`http://10.0.0.5/x.png`, `http://[::1]/x.png`) are filtered separately before the request is even sent.

**Redirects are disabled.** A 3xx response from the upstream surfaces as `502 external_url_fetch_failed`; a redirect to a private network would defeat the resolver-layer guard.

**Body cap.** The fetcher accumulates bytes streamingly with a hard cap (10 MiB by default, configurable via `LLMRAILS_MULTIMODAL_FETCHER_MAX_BYTES`). When the resolved route supports `supports_files_api_uploads`, the cap is raised to 25 MiB for that fetch and oversized bodies upload to the Files API instead of erroring.

**Magic-bytes format detection** via the `infer` crate. The fetcher ignores the upstream's `Content-Type` header and inspects the first few bytes — recognised formats today are `image/png`, `image/jpeg`, `image/gif`, `image/webp`. Unrecognised content surfaces as 400 `invalid_url_scheme`.

## Files API upload cache

Phase 3b ships a per-process cache for Gemini Files API uploads keyed by `(principal_api_key_id, sha256(bytes))`. Two callers uploading identical bytes don't see each other's cached `fileUri`s — the principal is part of the key so timing side channels can't leak cross-caller upload history.

- **TTL: 47 hours.** Gemini auto-deletes uploaded files at 48h; 47h gives an hour of headroom for clock drift and propagation. Entries past the TTL are pruned at lookup time (no background sweeper).
- **No persistence across restarts.** The cache lives in process memory; a restart forces re-uploads on next access. Acceptable given Gemini's 48h side-server TTL is similar.
- **No env knobs.** Defaults are sane and the cache is internal; operators don't tune it.

The path from "operator uploads a file via `/v1/files`" to "Gemini sees a `fileData` part" is:

1. Caller `POST /v1/files` with `purpose=vision` → gateway issues `file-<uuid>`.
2. Caller `POST /v1/chat/completions` with `"image_url": { "url": "file:file-<uuid>" }` routed to a `gemini-native` model.
3. `FileResolver::resolve_file` reads the bytes via the FileStore; size exceeds `max_inline_bytes_per_request`.
4. Adapter catches `MultimodalError::TooLarge` and calls `FileResolver::upload_to_files_api` (cache lookup first, then upload on miss).
5. Translator sees `gemini-file:image/png;https://generativelanguage.googleapis.com/v1beta/files/abc` in the request body and emits `GeminiPart::FileData`.

## Metrics quick reference

| Metric | Labels | Notes |
|---|---|---|
| `llmrails_multimodal_resolve_total` | `kind`={`file_id`,`http_url`}, `result`={9 outcomes} | Counter per resolution attempt. Cardinality 2 × 9 = 18 fixed series. |
| `llmrails_multimodal_inlined_bytes_total` | `provider` | Cumulative bytes inlined per upstream provider. Drives capacity planning. |
| `llmrails_multimodal_resolve_duration_seconds` | `kind`={`file_id`,`http_url`} | Histogram of resolve latency; the FileStore latency dominates `file_id`, external HTTP dominates `http_url`. |

`result` label vocabulary: `success`, `cache_hit`, `success_uploaded`, `not_found`, `forbidden`, `too_large`, `blocked`, `fetch_failed`, `storage_error`, `refs_disabled`, `unsupported_scheme`.

## Limitations

- **Image mime allow-list.** Today the gateway recognises `image/png`, `image/jpeg`, `image/gif`, `image/webp` only. Heic / heif / PDF would require expanding the allow-list in `gemini_native/transform.rs::validate_gemini_mime_type` + the magic-bytes detector — gated on operator demand.
- **Streaming tool-call argument deltas on `gemini-native`.** Gemini emits the full `functionCall` part in one SSE event rather than streaming the JSON argument bytes. The translator emits the corresponding OpenAI `ChunkToolCall` in a single delta — clients that expect a stream of argument chunks (the way Bedrock streams tool inputs) will see the whole thing at once.
- **`http(s)://` oversized fallback is `gemini-native`-only.** Bedrock routes still 413 on oversized fetched URLs — Bedrock has no inline-bypass equivalent to Gemini's Files API. Operators with oversized image workflows on Bedrock should use `file:<id>` (via `/v1/files`) instead of inlining `http(s)://` references.
- **Documents.** Anthropic accepts `Document` blocks with PDF content; the gateway today resolves `file:<id>` document references but doesn't pre-inline `http(s)://` document URLs and doesn't bridge documents to Bedrock or Gemini.

## Related

- [`Routes`](./routes) — the `RouteMultimodal` policy block sits on the route entity.
- [`Caching`](./caching) — multimodal-resolved content participates in the response cache the same way text-only requests do (cache key hashes the post-resolution body).
- [`Semantic Cache`](./semantic-cache) — the canonical-text extractor refuses to embed any request whose content carries non-text parts, so multimodal requests skip semantic lookup entirely.
- [`Guardrails`](./guardrails) — input guardrails evaluate the resolved body, so PII redaction etc. see the inlined image references rather than the raw `file:<id>` URLs.

## See also

- The seven-PR implementation chain: `#30` (Phase 1b — FileResolver wire-in), `#31` (Phase 2a — Bedrock image types), `#32` (Phase 2b — Bedrock translator + SSRF fetcher), `#33` (Phase 3a — gemini-native provider), `#34` (Phase 3b — Gemini Files API), `#35` (Phase 3c — streaming + tools + http oversized), `#36` (Phase 3d — adapter Files-API tests).
