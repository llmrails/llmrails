# Plugins — deferred plan

P1 shipped (Plugin entity + admin CRUD + list page). The runtime
loader (P2+) is being built on `feat/wasm-plugins` — see
[`internals/wasm-plugins-implementation.md`](internals/wasm-plugins-implementation.md)
for the full per-task plan. The sidebar entry is back to coming-soon
until the loader lands. This doc captures the decisions made during
planning so the next session can pick up cleanly.

## ABI decision

Plain WebAssembly core modules (no Component Model). Plugin contract:

```text
exports:
  memory                 (1+ pages, default linear memory)
  alloc(len: i32) -> i32
  on_request_received(ptr: i32, len: i32) -> i64
```

The high 32 bits of the return value are the output pointer; the low
32 bits are the length. The plugin owns the output buffer until the
next host call; the host copies it out before the next invocation
reuses the slot.

Input format: UTF-8 JSON. Output format: UTF-8 JSON.

Why not the Component Model: tooling is still settling, wit-bindgen
ergonomics are heavy, and we only need one hook to start. We can move
to components later by wrapping the same logical contract.

## Runtime choices (locked in)

| Decision | Choice |
|---|---|
| **Hook scope for P2** | One hook (`on_request_received`) to start; expand once we have a working sample. |
| **Distribution channel** | Hybrid — `PluginSource::Bytes &#123; bytes_base64 }` (etcd-stored) and `PluginSource::Url &#123; url, sha256 }` (lazy fetch). |
| **Authoring languages documented in P4** | Rust only (wasm32-wasip2 target). TinyGo / AssemblyScript samples deferred. |

## High-load invariants (must hold at 10K+ rps)

- **One Engine per process**, shared across plugins. `wasmtime::Engine`
  is cheap to clone and thread-safe.
- **Per-plugin Module cached in memory**. Recompile only on plugin
  config change (etcd watch event on `/plugins/`).
- **Per-plugin per-pod Store cache**. Stores are *not* shared between
  invocations of the same plugin — each invocation gets a fresh store
  to keep memory bounded. Pool stores by `(plugin_id, pod_id)` with a
  cap of 16 simultaneous instances per plugin; over-cap callers wait
  in a bounded async queue.
- **Fuel limit**: 1,000,000 instructions per invocation. Exceeding →
  `llmrails_plugin_fuel_exceeded_total` + fail policy applies.
- **Wall-clock timeout**: configurable `timeout_ms` (default 50 ms,
  capped at 5000 ms by schema). Enforced via `tokio::time::timeout`
  around the invoke future.
- **Bounded I/O**: input ≤ 8 KiB, output ≤ 8 KiB. Reject larger.
- **Memory cap**: each instance limited to 16 MiB linear memory
  (`Config::max_wasm_stack` + memory limits). Module init that asks
  for more is rejected at compile time.
- **Failure policy**: `fail_open` (default `true`) lets the request
  continue when the plugin errors or times out. `required=true`
  blocks the gateway from starting if the plugin cannot load.
- **Metric cardinality**: counter labels are `{plugin: id, outcome:
  ok|fuel|timeout|trap|reject}`. Plugin id stays low-cardinality
  because it's an etcd key — operators don't churn it per-request.

## Implementation outline (P2)

```
src/proxy/plugin/wasm/
  mod.rs        — public PluginRuntime + Invoke trait
  loader.rs     — compile-from-bytes, URL fetch+sha256, module cache
  invoke.rs     — store/instance setup, alloc+call+read pattern
  ctx.rs        — host-call ABI (logging stub, no I/O)
```

Pre-upstream plugin hook iterates `state.resources.plugins.list()`,
filters to `enabled && hooks.contains(OnRequestReceived)`, invokes
each in order, applies the first non-Continue decision.

Request envelope passed to the plugin (subject to refinement):

```json
{
  "method": "POST",
  "path": "/v1/chat/completions",
  "headers": { "x-tenant": "acme" },
  "model": "gpt-4o",
  "api_key_id": "...",
  "now_unix": 1737000000
}
```

Decision envelope returned from the plugin:

```json
{ "decision": "continue" }
{ "decision": "reject", "status": 429, "reason": "tenant over budget" }
{ "decision": "mutate", "set_headers": { "x-trace": "abc" } }
```

## Implementation outline (P3)

UI page already lists plugins (P1). P3 adds:

- Enable / disable toggle (PUT with `enabled: !current.enabled`).
- Upload .wasm bytes (multipart → base64 → POST/PUT with
  `source.type=bytes`).
- Per-plugin invocation log (recent N events from a new ring buffer
  in the loader). Surfaces fuel exceedances, timeouts, decisions.

## Implementation outline (P4)

`docs/plugins.md` covering:

- The ABI contract in detail.
- `cargo build --target wasm32-wasip2 --release` recipe.
- A worked example: `examples/plugins/rate-limit-by-header/` — a
  plugin that reads `headers["x-tenant"]`, looks up an in-memory
  counter, returns reject on overage.

## Tasks tracker

| Task | Status |
|---|---|
| P1 — Plugin entity + admin CRUD + list page | **shipped** (P1 list page is still a stub; replaced when P3 UI lands) |
| P2 — wasmtime + ABI + loader + invocation | **shipped** behind `wasm-plugins` feature flag |
| P3 — admin endpoints (upload + events) | **shipped** |
| P3 — UI lifecycle (enable toggle, upload dialog, events drawer, test panel, e2e) | **deferred** — handed off for a session where the dev server can verify the UX |
| P4 — Author docs + sample plugins | **shipped** |

Shipped pieces:

- `crates/llmrails-plugin-wasm/` — full runtime (engine, ABI, loader, invoke, pool, events, metrics, pipeline). 43 tests pass, warm-path bench ~25 µs.
- `src/proxy/plugin/wasm_adapter.rs` — in-process Plugin trait impl, etcd watch → install/remove bridge.
- `src/admin/plugins.rs` — `POST /llmrails/admin/plugins/{id}/upload` multipart + `GET /llmrails/admin/plugins/{id}/events`.
- `docs/internals/plugins.md` — formal ABI contract.
- `docs/guides/authoring-a-plugin.md` — end-user tutorial.
- `examples/plugins/header-injector/` — minimal sample stamping a response header.
- `examples/plugins/tenant-blocklist/` — sample that rejects blocklisted tenants.

The implementation plan in
[`internals/wasm-plugins-implementation.md`](internals/wasm-plugins-implementation.md)
remains the canonical reference for the locked invariants. Decisions
that diverged from the original plan:

- Sample replaced: `rate-limit-by-header` was planned but stateless
  rate limiting isn't possible with fresh-`Store`-per-call. Shipped
  `tenant-blocklist` instead. Rate-limit-by-header returns when the
  host exposes counter primitives (future milestone).
- Target: `wasm32-unknown-unknown` (no wasi imports), not `wasm32-wasip2`.
  The plugin contract has no host imports so wasi is unnecessary baggage.

## Open follow-ups

1. UI: enable/disable toggle, upload dialog, events drawer, test
   panel, e2e — the runtime is fully usable from the admin API today,
   but the UX is curl-only.
2. Host primitives: counters / cache get-set for stateful plugins
   (rate-limit, semantic-cache hints, etc.).
3. Additional hooks: `on_authorize` (model-aware decisions), `post_upstream` (response shaping).
