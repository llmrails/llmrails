---
title: 'Chat Playground'
description: 'Test any configured model, route, or MCP-attached pipeline from the Admin UI. Side-by-side columns, parameter tuning, streaming output, exportable prompts.'
---

The Playground is the Admin UI's built-in test surface. It calls the real proxy endpoint over the same auth path your production clients use — what you see is exactly what an external caller would see.

Open it at `/ui/#/playground`.

## What you can do

- **Side-by-side columns.** Run the same prompt against two or more models / routes at the same time. The result columns scroll independently so you can compare token usage and finish reasons.
- **Streaming output.** Every column streams chunks as they arrive from the upstream — including responses delivered via the MCP downgrade / passthrough paths.
- **Parameter tuning.** Per-column `temperature`, `top_p`, `n`, `max_tokens`, `stream`, and stop sequences. Edit between sends without leaving the page.
- **Conversation history.** Multi-turn — the assistant's reply is appended to the column's `messages` and sent back on the next send.
- **JSON export.** Save the current prompt + parameters to a `.json` file. Load it later or check it into the repo.

## How it talks to the proxy

The playground hits `POST /llmrails/admin/playground/chat/completions`. This is a thin alias: it rewrites the URI to `/v1/chat/completions` and forwards to the proxy router. Auth is **API key**, not admin key — paste a key from your configured `apikeys` list into the picker.

That auth choice means:

- Allowed-model checks fire normally — you can't test a model your key isn't allowed to call.
- Rate limits, budgets, guardrails, MCP injection, caching, retries, and observability all run exactly as they would for an external client.
- Event log rows from playground traffic show up alongside production traffic — keep that in mind if you tail prod logs while testing.

A small sentinel header (`x-llmrails-source: playground`) marks playground traffic so dashboards can filter it out if you want a production-only view.

## Streaming UI behaviour

| Header on response | Means | Playground render |
| :--- | :--- | :--- |
| (none) | Plain SSE — normal upstream stream | Chunks render as they arrive |
| `x-llmrails-cache: hit` | Cache replay | Same as above; UI shows a small "cached" badge |
| `x-llmrails-mcp: loop` | MCP downgrade-and-replay | Single-burst render, "mcp tool loop" badge |
| `x-llmrails-mcp: passthrough` | MCP streaming passthrough | Chunks render live across tool turns |

## Why use it

- **Reproduce production failures.** Paste an API key and the exact prompt; the playground hits the same pipeline. If it fails, the error is in your config — not in the client.
- **Tune routes.** A/B test two routes (e.g. fallback vs. weighted) on the same prompt before pointing live traffic at the new one.
- **MCP smoke-test.** Verify a newly-registered MCP server is reachable + responds to tool calls before attaching it to a production route.
- **Cost preview.** Each column prints the per-request `usage` and computed `cost_usd` after every send.

## What it isn't

- **Not a load tester.** Single requests, manual sends. Use a real benchmarking tool (k6, Vegeta, oha) for throughput tests.
- **Not auth-bypass.** Same API key auth as `/v1`. You still need a key, and that key's allowed-models list still applies.
- **Not a transcript store.** Conversations live in browser local storage. Closing the tab loses them — use Export to save what you care about.

## Related docs

- [Admin UI](../getting-started/admin-ui.md) — overview of the dashboard.
- [Authentication](../guides/authentication.md) — how API keys + allowed_models work.
- [Routes](./routes.md) — what shows up in the model picker.
