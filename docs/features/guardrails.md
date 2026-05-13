---
title: 'Guardrails'
description: 'Block, redact, or cap prompts and completions per-route. Regex, PII, token caps, and OpenAI moderation — composable, hot-reloadable.'
---

Guardrails are per-route filters that run before the upstream call (`input`) or before the response leaves the gateway (`output`). They block, redact, or cap content based on simple, hot-reloadable rules.

## Configure on a Route

```json
{
  "guardrails": {
    "input": [
      { "kind": "regex_block", "pattern": "(?i)(ssn|credit\\s*card)", "reason": "PII gate" },
      { "kind": "max_tokens", "max_tokens": 16384 }
    ],
    "output": [
      { "kind": "pii_redact" },
      { "kind": "openai_moderation", "provider_id": "<openai-provider-uuid>", "categories": ["sexual/minors", "self-harm"] }
    ]
  }
}
```

`input` rules run after authentication, before the upstream call. `output` rules run on the assembled response (streaming responses are checked after the stream completes — content already on the wire is not retroactively redacted).

## Rule catalog

| `kind` | Fields | What it does |
| :--- | :--- | :--- |
| `regex_block` | `pattern`, `reason` | If the regex matches anywhere in the input/output text, the request is rejected with `error_class: "guardrail"`. `reason` is surfaced in the response and log. |
| `pii_redact` | — | Replaces detected emails, phone numbers, SSN-shaped digits, credit-card-shaped digits, and IPs with placeholders. Output-only — input redaction would corrupt the prompt's intent. |
| `max_tokens` | `max_tokens` | Rejects when the assembled prompt (or response) exceeds the token cap. Uses tiktoken-equivalent estimation; cheaper than the upstream tokenizer, accurate within a few percent. |
| `openai_moderation` | `provider_id`, `categories` | Calls OpenAI's `/v1/moderations` endpoint with the configured provider's credentials. Rejects when any listed `categories` returns a positive flag. Cached per-prompt for 60s to limit cost. |

Rules within a list run in declaration order and short-circuit on first reject.

## Output failure semantics

If an output guardrail rejects, the client receives:

- HTTP `403 Forbidden`
- `{"error": {"message": "guardrail: <reason>", "type": "guardrail"}}`
- Event log row with `status: "error"`, `error_class: "guardrail"`, `http_status: 403`

The upstream cost still bills — the model already ran. This is intentional; an after-the-fact rejection isn't free, and pretending otherwise hides incidents.

## Input failure semantics

Same response shape (`403`) but `cost_usd: null` — the request never reached the upstream.

## Cache + guardrails

Output rules re-run on every cache hit. Tighten a rule, hits stop serving the violating body — no manual purge required. See [Caching](./caching.md).

## Custom rules

The four kinds above are baked-in. For anything more exotic, two options:

1. **Add a new rule kind.** Implement the `Guardrail` trait in `src/guardrails/` and register in the rule-builder; the route-level config gains a new tagged variant for free.
2. **Forward to a webhook + block externally.** Use a `block`-action webhook on `request.completed` to mark high-risk traffic and rotate the API key out-of-band. Less powerful but doesn't require a rebuild.

## Performance notes

- Compiled regexes are built per-request right now (the per-request cost is a few microseconds for typical patterns; profile before optimising).
- `openai_moderation` adds one extra HTTP round-trip to OpenAI per uncached prompt. Set the rule on routes that need it, not globally.
- `max_tokens` estimation is O(prompt-length) — bounded by the request's own size, so its overhead is dominated by serialisation, not tokenisation.

## Observability

| Signal | What |
| :--- | :--- |
| `llmrails_guardrail_rejected_total&#123;direction, kind}` | Counter. `direction` = `input`/`output`. |
| Span attribute `llmrails.guardrail.reject` | Carries the `reason` of the rejecting rule. |
| Event log | `status: "error"`, `error_class: "guardrail"` on rejected requests. |

## Related docs

- [Routes](./routes.md) — where the `guardrails` block sits.
- [Caching](./caching.md) — hits re-validate against output guardrails.
- [Audit Log](./audit-log.md) — guardrail config changes are audit-logged.
