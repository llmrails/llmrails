---
title: 'Audit Log'
description: 'Every admin write — who, what, when — recorded in a bounded ring backed by etcd. Compliance-ready trail of configuration changes.'
---

Every admin API write — create, update, delete on any configurable entity — produces one audit log row. The log is the compliance-ready answer to "who changed what, when, and why".

## What's recorded

| Field | Notes |
| :--- | :--- |
| `ts` | Wall clock at write time, fractional unix seconds. |
| `actor` | Admin key identifier (the resource UUID, never the secret). |
| `action` | `created` / `updated` / `deleted`. |
| `resource_kind` | `model` / `api_key` / `provider` / `route` / `budget` / `webhook` / `mcp_server` / `mcp_tool_group` / `pricing_override` / `plugin` / `prompt` / `user` / `team` / `customer` / `business_unit` / `access_profile` / `runtime_settings`. |
| `resource_id` | UUID of the resource. |
| `resource_name` | Human-readable name at the time of the write. |
| `request_id` | UUID for correlating with the admin request's span. |
| `summary` | One-line description of the change (e.g. "Created Route 'smart-chat'"). |

The actual payload body is **not** recorded — secrets in API key configs, raw provider keys, etc., would leak. If you need full bodies, ship them to an external sink via webhooks.

## Read

```bash
# Recent activity, newest-first
curl "http://127.0.0.1:3001/llmrails/admin/audit?limit=100" \
  -H "Authorization: Bearer $ADMIN_KEY"

# Filtered: only one actor's actions on routes
curl "http://127.0.0.1:3001/llmrails/admin/audit?actor=<key-uuid>&resource=route" \
  -H "Authorization: Bearer $ADMIN_KEY"
```

Response:

```json
{
  "total": 312,
  "list": [
    {
      "ts": 1778538342.144,
      "actor": "577efa2f-b37a-47e7-8bc7-352542d47704",
      "action": "updated",
      "resource_kind": "route",
      "resource_id": "...",
      "resource_name": "smart-chat",
      "request_id": "...",
      "summary": "Updated Route 'smart-chat' (added MCP tool group 'github-tools')"
    }
  ]
}
```

The Admin UI's **Audit Log** page provides the same view with filtering.

## Storage

- In-memory ring backed by `RuntimeStore` for sub-second reads. Capacity is configurable via runtime settings (default 10 000 rows).
- Periodic flush to etcd keyed by `/llmrails-audit/<ts-millis>-<nonce>` so the trail survives a pod restart.
- Cluster-mode pods read each other's audit rows from etcd on every list — you see actions from every pod in one place.

## What's NOT in the audit log

- **Data-plane traffic.** Per-request logs (prompts, completions, token counts) are the [Event Log](../observability/event-log.md), not audit. Different lifecycle, different retention.
- **Plugin telemetry.** Spans and metrics are separate.
- **Secret values.** Never written to the ring or etcd.
- **Admin reads.** Only writes are recorded. Listing all routes 100 times is not audit-worthy.

## Retention

The in-memory ring is FIFO-bounded. The etcd-persisted rows live until pruned — see `audit.retention_days` in [Runtime Settings](../reference/configuration.md). Default is 30 days. A background task deletes etcd rows older than the configured window on a 1-hour schedule.

## Webhook integration

Subscribe a webhook to `request.completed` if you need every admin write delivered to an external SIEM. The audit log row is included in the event payload under `audit:`. See [Webhooks](./webhooks.md).

## Production checklist

- [ ] Pick a retention window that satisfies your compliance requirements (SOC2 typically asks for 1 year).
- [ ] Ship audit rows to an external store (Loki / Splunk / SIEM) via webhooks if you need long retention or immutable storage.
- [ ] Restrict admin key scopes so service accounts can only read the audit log, not write to it. Use the `readonly` access profile.

## Related docs

- [Webhooks](./webhooks.md)
- [Authentication](../guides/authentication.md) — admin key scopes.
- [Configuration Reference](../reference/configuration.md) — `audit.retention_days`.
