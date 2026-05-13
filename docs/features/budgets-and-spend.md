---
title: 'Spend Tracking & Budgets'
description: 'Track per-key, per-model, and per-provider USD spend with daily and monthly buckets. Enforce hard or warning budgets that block runaway usage.'
---

llmrails records the dollar cost of every successful request and bills it against three scopes simultaneously — API key, model, and provider — across both daily and monthly buckets. Budgets attach to those scopes and either warn (telemetry only) or block (request fails before reaching the upstream).

## How cost is computed

1. **Custom pricing first.** If a [Custom Pricing override](./custom-pricing.md) exists for the upstream model string, its USD/1M rates are used.
2. **LiteLLM table fallback.** A vendored snapshot of the LiteLLM pricing database covers the public models with no override. Updated on each release.
3. **No cost when unknown.** Self-hosted / pre-launch models with no override and no LiteLLM entry: token counts are still tracked, `cost_usd` stays `null`. The budget plugin treats this as zero — it can't block what it can't price.

Cost = `(input_tokens × input_per_token) + (output_tokens × output_per_token) + (cache_read × cache_read_per_token) + (cache_write × cache_write_per_token)`. Cache-read tokens default to the input rate when the pricing entry doesn't list a separate rate.

## Spend buckets

Every billable request records into three scopes × two periods:

```text
Scope:    ScopeKind::Key       ScopeKind::Model      ScopeKind::Provider
Period:   Period::Daily        Period::Monthly
```

Bucket labels:
- Daily: `2026-05-13`
- Monthly: `2026-05`

Cluster-mode deployments aggregate buckets across pods via the etcd-backed spend sync — see [Cluster Mode](./cluster-mode.md).

## Read spend

```bash
# Today's totals across every key
curl "http://127.0.0.1:3001/llmrails/admin/spend/daily" \
  -H "Authorization: Bearer $ADMIN_KEY"

# This month, filtered to one specific key
curl "http://127.0.0.1:3001/llmrails/admin/spend/monthly?scope_kind=key&scope_id=<key-uuid>" \
  -H "Authorization: Bearer $ADMIN_KEY"
```

Response shape:

```json
{
  "total": 2,
  "list": [
    {
      "scope_kind": "key",
      "scope_id": "<uuid>",
      "period_label": "2026-05-13",
      "cost_usd": 12.4731,
      "input_tokens": 4291203,
      "output_tokens": 832901,
      "requests": 17421
    }
  ]
}
```

The Admin UI's **Spend** page shows the same data with a per-scope drill-down.

## Budgets

A Budget enforces a USD ceiling for one scope over one period:

```bash
curl -X POST http://127.0.0.1:3001/llmrails/admin/budgets \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "team-monthly-cap",
    "scope_kind": "key",
    "scope_id": "<api-key-uuid>",
    "period": "monthly",
    "limit_usd": 250.00,
    "action": "block"
  }'
```

| Field | Values | Meaning |
| :--- | :--- | :--- |
| `scope_kind` | `key` / `model` / `provider` | Which bucket to compare against. |
| `scope_id` | resource UUID | Which row in that scope. |
| `period` | `daily` / `monthly` | Bucket period. |
| `limit_usd` | `> 0` | USD ceiling. |
| `action` | `warn` / `block` | `warn` only logs + bumps a metric. `block` fails the request *before* the upstream call. |

Multiple budgets can attach to the same scope — they're all evaluated, the strictest one wins. A `warn` and a `block` on the same scope: the `warn` always fires (telemetry), the `block` is what stops the request when it kicks in.

## Block behaviour

When a `block` budget triggers:

- HTTP `402 Payment Required` to the client.
- Response body: `{"error": {"message": "budget exceeded: <budget-name>", "type": "budget_exceeded"}}`.
- Event log row stamped with `status: "error"`, `error_class: "budget_exceeded"`.
- No upstream call, no cost.

## Cluster mode

In a multi-pod deployment, spend totals are merged from this pod + every peer pod every five seconds. Budget checks use the merged view — a single pod can't blow past a budget just because the others haven't synced yet. See [Cluster Mode](./cluster-mode.md) for the protocol details.

## Pricing accuracy

- Cache-read tokens are excluded from billable input on Anthropic (matches their pricing) — `cache_read_per_token` is applied separately.
- Embeddings models are priced per-input-token only (no output stream).
- Streaming and non-streaming requests bill identically — the only difference is whether llmrails gets the usage block from the first response or the last.

## Observability

| Signal | What |
| :--- | :--- |
| `llmrails_core_cost_usd&#123;model, provider}` | Histogram (USD) per request. |
| `llmrails_core_tokens_total&#123;kind="input|output|cache_read|cache_write", model, provider}` | Lifetime token counters. |
| `llmrails_budget_blocked_total&#123;scope_kind, action}` | Bumps whenever a budget triggers. |
| Event log | Every event carries `cost_usd`, `input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`. |

## Related docs

- [Custom Pricing](./custom-pricing.md) — overriding the baked-in table.
- [Cluster Mode](./cluster-mode.md) — how spend is aggregated across pods.
- [Audit Log](./audit-log.md) — budget creation/edits are audit-logged.
