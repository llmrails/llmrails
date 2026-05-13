---
title: 'MCP Gateway'
description: 'Connect Model Context Protocol (MCP) servers to llmrails and expose their tools to any OpenAI-, Anthropic-, or Responses-API client. Discovery, tool injection, in-gateway execution, and full streaming.'
---

The llmrails MCP gateway turns a fleet of [Model Context Protocol](https://modelcontextprotocol.io/) servers into a single tool catalog that every supported LLM can call — without the client having to speak MCP, run a tool runtime, or even know which server backs which tool.

## What you get

- **Registry** — register any MCP server (over `streamable_http`) once; llmrails keeps the connection warm, refreshes the tool list on a schedule, and surfaces probe state in the UI.
- **Tool groups** — bundle servers + per-server tool allow-lists into named groups that routes can attach to.
- **Per-route tool injection** — when a route is attached to a tool group, llmrails merges the cached tool definitions into every request's `tools` field before forwarding upstream. Works on `/v1/chat/completions`, `/v1/messages`, and `/v1/responses`.
- **In-gateway execution loop** — the model emits `tool_calls`, llmrails dispatches them to the right MCP server over JSON-RPC, appends the results to the conversation, and re-invokes the upstream. Bounded by `MAX_TOOL_ITERATIONS = 8` per request.
- **Streaming-aware** — by default, MCP-using streaming requests run a transparent "downgrade then replay" so SSE clients get the correct chunk shape with no special handling. An opt-in passthrough mode preserves time-to-first-byte by keeping the upstream streaming end-to-end.
- **Activity log** — every tool invocation (success, error, disabled-server reject, etc.) flows through a dedicated event bus into an in-memory ring you can inspect from the Admin UI.

## Architecture

```text
            ┌─────────────┐
            │ Route       │  mcp_tool_groups: ["github-tools"]
            └──────┬──────┘
                   │
       ┌───────────▼───────────┐    ┌──────────────────┐
       │ Chat / Messages /     │    │ McpToolGroup     │
       │ Responses request     ├───▶│  (named bundle)  │
       │                       │    └────────┬─────────┘
       └───────────┬───────────┘             │
                   │ inject tools            │ servers + allow-lists
                   ▼                         ▼
            ┌─────────────┐         ┌──────────────────┐
            │ Upstream    │         │ McpServer rows   │
            │ LLM         │         │ (one per backend)│
            └──────┬──────┘         └────────┬─────────┘
                   │ tool_calls              │
                   ▼                         │
            ┌─────────────┐ tools/call       │
            │ llmrails loop  ├──────────────────┘
            │ + activity  │   (JSON-RPC over streamable_http)
            └─────────────┘
```

Every piece is dynamic — register a new server, change a tool group, attach it to a route, and the gateway picks it up via the etcd watch without a restart.

## Concepts

### McpServer

A single MCP backend. Defined by `name`, `transport` (`streamable_http`), `url`, optional `headers`, `timeout_ms`, `refresh_interval_secs`, and `enabled`. The connection manager:

1. Probes every enabled server at boot to populate the tool cache.
2. Runs one tokio task per server, re-probing on `refresh_interval_secs` (minimum 5s).
3. Stamps each row with `last_refresh_unix` + optional `last_error` so the UI can surface stale or failing servers.

### McpToolGroup

A named bundle of servers + per-server `allowed_tools` allow-lists. Example:

```json
{
  "name": "github-tools",
  "description": "Read-only repo tools for the docs assistant",
  "servers": [
    {
      "server_id": "<uuid-of-mcp-server-row>",
      "allowed_tools": ["search_code", "read_file"]
    }
  ],
  "enabled": true
}
```

`allowed_tools` empty/absent → expose every tool the server publishes. `enabled: false` → group is paused, attached routes see zero tools from it.

### Route attachment

A `Route` row gains two MCP-related fields:

| Field | Type | Default | Effect |
| :--- | :--- | :--- | :--- |
| `mcp_tool_groups` | `string[]` | `[]` | Tool groups to merge into every request matching this route. |
| `mcp_streaming_passthrough` | `boolean` | `false` | Keep streaming end-to-end across tool-call iterations. Off = downgrade upstream to non-streaming and replay as SSE. Chat-completions only. |

Admin validation rejects writes pointing at unknown tool-group names, so the runtime never has to fail-open.

## Setup

### 1. Register an MCP server

```bash
curl -X POST http://127.0.0.1:3001/llmrails/admin/mcp/servers \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "github-mcp",
    "transport": "streamable_http",
    "url": "https://your-mcp-server.example.com/mcp",
    "timeout_ms": 5000,
    "refresh_interval_secs": 60,
    "enabled": true,
    "headers": {
      "Authorization": "Bearer your-mcp-token"
    }
  }'
```

Or use the UI at `/ui/#/mcp/registry`. The gateway probes the server immediately; check `/llmrails/admin/mcp/stats` or the Admin UI's MCP > Settings page for the result.

### 2. Define a tool group

```bash
curl -X POST http://127.0.0.1:3001/llmrails/admin/mcp/tool-groups \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "github-tools",
    "servers": [
      { "server_id": "<server-uuid-from-step-1>" }
    ],
    "enabled": true
  }'
```

### 3. Attach the group to a route

```bash
curl -X POST http://127.0.0.1:3001/llmrails/admin/routes \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "agentic-route",
    "attempts": [{ "model_name": "openai-gpt4" }],
    "mcp_tool_groups": ["github-tools"]
  }'
```

### 4. Call it

```bash
curl -X POST http://127.0.0.1:3000/v1/chat/completions \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer my-api-key" \
  -d '{
    "model": "agentic-route",
    "messages": [{ "role": "user", "content": "find references to foo()" }]
  }'
```

The model sees `tools` populated with whatever the MCP server published. If it calls one, llmrails dispatches the call, returns the result, and the conversation continues — invisibly to the caller.

## Streaming behavior

| `mcp_streaming_passthrough` | Behavior | Trade-off |
| :---: | :--- | :--- |
| `false` (default) | Upstream runs non-streaming; the final response is replayed as SSE. | Correct on every adapter; loses time-to-first-byte. |
| `true` | Upstream stays streaming. Chunks flow to the client; the tool loop runs in-band between turns; new upstream streams are spliced into the response. | Real TTFB recovery, but only for chat-completions today. Costs more concurrent state. |

The default is the safe path. Turn passthrough on per-route after you've verified your clients handle multi-turn SSE correctly. The `x-llmrails-mcp` response header (`loop` or `passthrough`) lets you confirm which path served a given request.

## Activity & health

| Endpoint | What it returns |
| :--- | :--- |
| `GET /llmrails/admin/mcp/stats` | Aggregated counts (servers / enabled / tool groups / cached tools / probes-in-error) + per-server cache snapshot |
| `GET /llmrails/admin/mcp/servers/&#123;id}/tools` | Cached tool list for one server |
| `POST /llmrails/admin/mcp/servers/&#123;id}/probe` | Force a fresh probe (writes back into cache) |
| `POST /llmrails/admin/mcp/servers/&#123;id}/invoke` | Operator-side test invocation (also stamped on the activity ring with `source="admin"`) |
| `GET /llmrails/admin/mcp/activity?limit=100` | Newest-first ring of tool-call events |

The Admin UI's **MCP > Settings** page surfaces the stats; **MCP > Activity** shows both the per-server probe table and the tool-call ring.

## Production notes

- **Probe load** — one HTTP POST per server per `refresh_interval_secs`. With 50 servers at 60s, that's &lt;1 rps to the MCP fleet. Don't set `refresh_interval_secs` below 5.
- **Tool-cache reads** — single `DashMap` shard lookup per request. No I/O on the hot path.
- **Activity ring** — bounded (500 events), `Mutex<VecDeque>`, batched writes via the event bus. At 10K rps × 1 tool call / request the bus sees ~10K events/s with channel capacity 16 384 — orders of magnitude of headroom.
- **Dropped events** — surfaced on `llmrails_mcp_event_bus_dropped_total{reason="full|closed"}`. If you see this, raise capacity or check whether a sink is blocking.
- **Iteration bound** — `MAX_TOOL_ITERATIONS = 8`. A misbehaving model can't pin a request.

## Related docs

- [Routes](./routes.md) — how `mcp_tool_groups` and `mcp_streaming_passthrough` plug into the route's attempt + retry behavior.
- [Audit Log](./audit-log.md) — admin writes against MCP entities are audit-logged.
- [Request Lifecycle Hooks](../core-concepts/request-lifecycle-hooks.md) — where MCP tool injection sits in the plugin chain.
