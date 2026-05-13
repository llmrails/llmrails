---
title: 'Custom Pricing'
description: 'Override the baked-in LiteLLM pricing table with per-model USD rates. Required for self-hosted models, negotiated enterprise contracts, or pre-launch models without public pricing.'
---

llmrails ships with a vendored snapshot of the [LiteLLM pricing database](https://github.com/BerriAI/litellm) so the public providers' costs work out-of-the-box. For anything outside that snapshot — self-hosted models, negotiated enterprise rates, pre-launch SKUs — define a Custom Pricing override.

## Where it sits in the cost chain

For each successful request:

1. **Custom Pricing override** matching the upstream `model` string → used.
2. **LiteLLM table fallback** → used.
3. **Neither** → `cost_usd` is `null` (token counts still recorded; budgets treat as zero).

## Define an override

```bash
curl -X POST http://127.0.0.1:3001/llmrails/admin/pricing \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "internal/llama-3.1-70b",
    "input_per_1m_usd": 0.20,
    "output_per_1m_usd": 0.60,
    "cache_read_per_1m_usd": 0.02,
    "description": "Self-hosted Llama-3.1, GPU cluster cost amortized"
  }'
```

| Field | Default | Notes |
| :--- | :--- | :--- |
| `model` | — | Upstream model string. **Matches `Model.model`** (what the gateway sends to the provider), not the gateway-side alias. |
| `input_per_1m_usd` | — | USD per 1 000 000 prompt tokens. |
| `output_per_1m_usd` | — | USD per 1 000 000 completion tokens. |
| `cache_read_per_1m_usd` | `input_per_1m_usd` | Per 1 000 000 cache-read tokens. Anthropic-style. |
| `cache_write_per_1m_usd` | `input_per_1m_usd` | Per 1 000 000 cache-write tokens. Anthropic-style. |
| `description` | — | Free-text — surfaces in the Admin UI. |

The Admin UI's **Custom Pricing** page provides the same CRUD with a form.

## When to use overrides

- **Self-hosted / on-prem models.** No LiteLLM entry exists. Without an override, cost is `null` and budgets can't enforce.
- **Enterprise contracts.** Your negotiated rate beats the public list price; override to bill against the real cost.
- **Pre-launch / preview models.** Vendor pricing not yet public.
- **Per-region pricing.** A model with different rates in different geographies — point each route at a Model that uses the upstream variant, override per-Model.

## How matching works

The override key is the upstream model string — i.e. whatever llmrails *sends* to the provider, after Route attempt resolution. Examples:

| Configured Model | What's matched against the override table |
| :--- | :--- |
| `name: "fast-claude", model: "anthropic/claude-haiku-4-5"` | `anthropic/claude-haiku-4-5` |
| `name: "internal-llm", model: "internal/llama-3.1-70b"` | `internal/llama-3.1-70b` |
| `name: "openai-gpt4", model: "openai/gpt-4o-mini"` | `openai/gpt-4o-mini` |

This means **one override applies to every Model that points at the same upstream string** — define once, charge consistently.

## Snapshot of the LiteLLM table

The baked-in table is regenerated from upstream LiteLLM on each llmrails release. Between releases:

- New public models added by vendors won't be priced until your next llmrails upgrade — add an override in the meantime.
- Pricing changes by vendors (rare but real) won't apply until you upgrade — same workaround.
- LiteLLM corrections (occasionally a bug fix) ship via llmrails upgrades.

## Production notes

- **Per-token math** divides per-1M into per-1 at compute time — no precision loss on the cost field (USD, `f64`).
- **Hot-reload.** Override edits propagate via etcd watch; new requests immediately use the new rate. In-flight requests use the rate they started with.
- **Listing.** `GET /llmrails/admin/pricing` returns all overrides, paginated. The Admin UI is the most convenient inspector.

## Related docs

- [Spend & Budgets](./budgets-and-spend.md) — what consumes the priced cost.
- [Routes](./routes.md) — pricing applies to the resolved attempt's Model, regardless of which Route name the client requested.
