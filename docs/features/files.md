---
title: 'Files API'
description: 'OpenAI-compatible /v1/files for gateway-owned storage. LocalFileStore + S3-compatible (S3 / MinIO / R2 / GCS) backends. Per-key quota with 413 on exceed. Referenced from chat / responses via the file:<id> scheme.'
---

`/v1/files` is the gateway's storage surface. Files uploaded here are **not forwarded to upstream providers** — they sit in a `FileStore` next to the gateway and become referenceable from chat and Responses requests via the `file:<id>` URL scheme. The multimodal resolver inlines them as base64 (or, when supported, uploads to a provider's own Files API on demand) before the upstream call.

## Routes

| Method | Path | Body cap | Notes |
| :--- | :--- | :--- | :--- |
| `POST` | `/v1/files` | 512 MB | Multipart upload (`file`, `purpose`). |
| `GET` | `/v1/files` | — | List; optional `?purpose=…` filter. |
| `GET` | `/v1/files/{id}` | — | Metadata. |
| `DELETE` | `/v1/files/{id}` | — | Remove. |
| `GET` | `/v1/files/{id}/content` | — | Download bytes. |

IDs have the `file-<uuid>` shape — they're gateway-issued, never echoed from an upstream.

## Format

OpenAI-compatible. Upload is multipart with two required fields:

```bash
curl https://gateway/v1/files \
  -H "Authorization: Bearer $LLMRAILS_KEY" \
  -F "file=@invoice.pdf" \
  -F "purpose=batch"
```

Returns a `FileObject`: `{ id, object, bytes, created_at, filename, purpose }`. `purpose` is opaque to the gateway — common values are `batch`, `assistants`, `vision`.

## Storage backends

The `FileStore` trait has two backends; pick at boot via config (`files.backend`) or Helm value:

| Backend | When | Notes |
| :--- | :--- | :--- |
| `local` | Single-node dev / single-replica prod | Filesystem at `<root>/<id>` with a `<id>.meta.json` sidecar. |
| `s3` | Multi-replica prod | AWS S3 by default; also works with MinIO, Cloudflare R2, and GCS via the S3-compat shim. Requires the `s3-files` Cargo feature (on by default in the published Docker image). |

Multi-replica deployments need the S3 backend — `LocalFileStore` is pod-local and a request landing on a different pod can't find the file.

## Per-key quota

Every API key carries an optional `files_quota_bytes` cap. The upload handler sums the calling key's current usage via `FileStore::usage_for_api_key` and rejects when the new upload would push it over the limit.

| Field | Type | Default | Notes |
| :--- | :--- | :--- | :--- |
| `ApiKey.files_quota_bytes` | `Option<u64>` | `None` | `None` = unlimited. |

Quota rejections return HTTP **413** with the OpenAI error envelope plus three diagnostic fields:

```json
{
  "error": {
    "message": "files quota exceeded",
    "type": "invalid_request_error",
    "code": "files_quota_exceeded",
    "used": 134217728,
    "attempted": 67108864,
    "limit": 157286400
  }
}
```

`LocalFileStore.usage_for_api_key` is O(N) over stored entries (acceptable up to a few thousand files per key); the `S3FileStore` override is O(1) via tag-aggregation.

## Referencing files from chat / responses

A file uploaded to `/v1/files` can be referenced from a chat or Responses message part with the `file:<id>` URL scheme:

```json
{
  "type": "image_url",
  "image_url": { "url": "file:file-abcdef1234" }
}
```

The multimodal resolver looks up the file (rejecting cross-key references with 403), inlines the bytes as base64 for the upstream call, or — on providers that support it — uploads to the provider's own Files API and references the upstream id. See [Multimodal](./multimodal) for the full resolution flow and per-provider capabilities.

## Streaming

Not supported. Content download buffers the full body before responding; multipart upload also fully buffers. Large files (hundreds of MB) should use the S3 backend so the gateway is mostly a metadata proxy — the actual bytes flow client → S3 directly through pre-signed URLs on the next iteration of this API.

## Errors

Standard OpenAI envelope. Common codes:

| Code | HTTP |
| :--- | :--- |
| `missing_field` | 400 |
| `multipart_parse_error` | 400 |
| `files_quota_exceeded` | 413 |
| `file_not_found` | 404 |
| `invalid_file_id` | 400 |
| `files_backend_error` | 502 |

## Related

- [Multimodal](./multimodal) — how `file:<id>` references resolve, SSRF guard for `http(s)://`, per-provider capability matrix.
- [Batches](./batches) — input/output JSONL files for batch jobs use this storage with `purpose=batch`.
