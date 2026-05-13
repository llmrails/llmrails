---
title: 'Admin API'
description: 'REST API for managing every dynamic config entity in llmrails. Path conventions, auth, response shapes, and where to find the full OpenAPI spec.'
---

The Admin API is the single REST interface for every dynamic config entity in llmrails. It's served on port `3001` by default at the prefix `/llmrails/admin`, and a full OpenAPI 3.1 spec lives at `/llmrails/admin/openapi` (rendered Scalar at `/llmrails/admin/scalar`).

This page is the hand-curated tour. For exhaustive request/response schemas, [open the OpenAPI doc](http://127.0.0.1:3001/llmrails/admin/scalar) — it's auto-generated from the Rust types and always current.

## Authentication

Every admin request must carry a Bearer token:

```http
Authorization: Bearer <admin-key>
```

`<admin-key>` is one of:

- A key from `deployment.admin.admin_key[]` in `config.yaml`
- A row in the etcd-stored admin key list (manageable via `/llmrails/admin/admin-keys`)

The bootstrap key from `config.yaml` is intended only for first-run setup — rotate it to an etcd-stored, scoped key as soon as the gateway is healthy.

### Access profiles

Admin keys can be restricted by attaching an `access_profile`:

| Profile | Permits |
| :--- | :--- |
| (none) | Full admin — every endpoint. |
| `readonly` | All `GET` endpoints. No writes. |
| Custom (etcd) | Define via `POST /llmrails/admin/access_profiles` with a list of `resource_kind:action` rules. |

## Path conventions

```
/llmrails/admin/<resource>            # list / create
/llmrails/admin/<resource>/{id}       # get / update / delete
```

Standard verbs:

| Method | Effect |
| :--- | :--- |
| `GET /&lt;resource>` | List with `total` + `list[]`. |
| `GET /&lt;resource>/&#123;id}` | Fetch a single row. |
| `POST /&lt;resource>` | Create. Returns the new row with `201 Created`. |
| `PUT /&lt;resource>/&#123;id}` | Update. `200 OK` on success. |
| `DELETE /&lt;resource>/&#123;id}` | Delete. `200 OK` with `&#123;"deleted": &lt;n>, "key": &lt;etcd-key>}`. |

Errors are always:

```http
HTTP/1.1 <status>
Content-Type: application/json

{"error_msg": "human-readable description"}
```

Status codes:

- `400` — Schema-invalid body or unprocessable references.
- `401` — Missing or invalid admin key.
- `403` — Admin key's `access_profile` denies the operation.
- `404` — No such row.
- `500` — Internal failure (etcd unreachable, serialization error).

## Resource catalog

Configurable entities, grouped by lifecycle role:

### Routing & models

| Resource | Path | What |
| :--- | :--- | :--- |
| Providers | `/providers` | Per-vendor credentials + base URL. |
| Models | `/models` | A model name + the provider + the upstream model string. |
| Routes | `/routes` | Named fallback/weighted attempt lists with retry, cache, guardrails, MCP. |
| API keys | `/apikeys` | Client API keys with allowed-models, rate limits, budgets. |

### Cost & policy

| Resource | Path | What |
| :--- | :--- | :--- |
| Budgets | `/budgets` | USD ceilings per scope + period. |
| Pricing overrides | `/pricing` | Custom per-model USD/1M rates. |
| Guardrails | (per-route, no top-level endpoint) | Inline on `Route` rows. |

### MCP

| Resource | Path | What |
| :--- | :--- | :--- |
| MCP servers | `/mcp/servers` | One row per backend. Plus `/tools`, `/probe`, `/invoke` sub-paths. |
| MCP tool groups | `/mcp/tool-groups` | Bundles servers + allow-lists. |
| MCP stats | `GET /mcp/stats` | Aggregated counts + per-server probe state. |
| MCP activity | `GET /mcp/activity` | Newest-first tool-call ring. |

### Governance

| Resource | Path | What |
| :--- | :--- | :--- |
| Users / Teams / Customers / Business Units | `/users`, `/teams`, `/customers`, `/business_units` | Org-chart entities. API keys can attach to any. |
| Access profiles | `/access_profiles` | Reusable permission sets for admin keys. |
| Prompts | `/prompts` | Reusable prompt templates. |
| Plugins | `/plugins` | User-authored plugin metadata. |

### Operational

| Resource | Path | What |
| :--- | :--- | :--- |
| Webhooks | `/webhooks` | Event delivery configs. |
| Cache | `POST /cache/purge?route_name=&lt;name>` | Drop one route's cache (or all when called without `route_name`). |
| Audit log | `GET /audit` | Read the audit ring. |
| Event log | `GET /logs` | Read recent request events. |
| Spend | `GET /spend/&#123;daily|monthly}` | Read spend buckets. |
| Cluster | `GET /cluster/info` | Pod registry + sync recency. |
| Observability summary | `GET /observability/summary` | Lifetime traffic + cost. |
| Rate limit stats | `GET /ratelimit/stats` | Current consumption. |
| Runtime settings | `GET/PUT /settings/runtime` | Hot-reloadable runtime knobs. |

### SCIM v2 (stub)

Standard SCIM 2.0 endpoints for IdP-driven user provisioning:

```
/llmrails/admin/scim/v2/Users
/llmrails/admin/scim/v2/Groups
```

Same admin-key auth as the rest of the API. Required by enterprise SSO flows.

## Examples

### Create a Model

```bash
curl -X POST http://127.0.0.1:3001/llmrails/admin/models \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "fast-claude",
    "model": "anthropic/claude-haiku-4-5",
    "provider_config": {
      "api_key": "<your-anthropic-key>"
    },
    "timeout_ms": 30000
  }'
```

### List API keys

```bash
curl http://127.0.0.1:3001/llmrails/admin/apikeys \
  -H "Authorization: Bearer $ADMIN_KEY"
```

```json
{
  "total": 4,
  "list": [
    {
      "key": "/apikeys/<uuid>",
      "value": {
        "key": "<secret>",
        "allowed_models": ["fast-claude"],
        "limits": { "rpm": 100, "tpm": 50000 }
      },
      "created_index": 12345,
      "modified_index": 12345
    }
  ]
}
```

### Update a Route

```bash
curl -X PUT http://127.0.0.1:3001/llmrails/admin/routes/<uuid> \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "smart-chat",
    "attempts": [{ "model_name": "fast-claude" }, { "model_name": "fallback-openai" }],
    "mcp_tool_groups": ["docs-search"]
  }'
```

### Purge a route's cache

```bash
curl -X POST "http://127.0.0.1:3001/llmrails/admin/cache/purge?route_name=smart-chat" \
  -H "Authorization: Bearer $ADMIN_KEY"
```

## OpenAPI spec

The full spec is served by llmrails itself:

| URL | What |
| :--- | :--- |
| `http://127.0.0.1:3001/llmrails/admin/openapi` | Raw OpenAPI 3.1 JSON. |
| `http://127.0.0.1:3001/llmrails/admin/scalar` | Interactive Scalar UI. |

Generate clients with `openapi-generator-cli` or your language's tool of choice from the JSON endpoint.

## Audit

Every write through this API is recorded in the [Audit Log](../features/audit-log.md). The audit row carries the admin-key id, the request id, the resource kind+id+name, and a short summary.

## Related docs

- [Configuration Reference](./configuration.md) — for *static* config that's not via this API.
- [Authentication](../guides/authentication.md) — admin keys + access profiles.
- [Audit Log](../features/audit-log.md).
