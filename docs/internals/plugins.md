# Plugin ABI

The llmrails gateway loads user-authored WebAssembly modules and calls
them on the request path. This document is the formal contract between
the host (gateway) and the guest (plugin module).

The implementation lives in [`crates/llmrails-plugin-wasm`](../../crates/llmrails-plugin-wasm/).
For the user-facing tutorial, see [`docs/guides/authoring-a-plugin.md`](../guides/authoring-a-plugin.md).

## Wire format

- **Module flavour:** plain core WebAssembly (binary `.wasm`). No
  Component Model, no `wasi-preview2`, no host imports (in P2). Build
  with `cargo build --target wasm32-unknown-unknown --release`.
- **Memory model:** WASM32. Pointers are 32 bits, all offsets are
  unsigned, the guest owns a single default-exported linear memory.
- **Text encoding:** UTF-8 in both directions.
- **Body encoding:** UTF-8 JSON. Plugins receive a request envelope as
  JSON bytes and return a decision envelope as JSON bytes.

## Required exports

| Export | Signature | Purpose |
|---|---|---|
| `memory` | linear memory, 1+ pages | Host reads input and output bytes from here. |
| `alloc` | `(len: i32) -> i32` | Host calls this to obtain a buffer pointer for writing the input. May return any address inside the linear memory; the only constraint is that `[ptr .. ptr+len)` does not overlap the data segment(s) holding the output buffer. |
| `on_request_received` | `(ptr: i32, len: i32) -> i64` | The hook. Reads `len` bytes of input JSON starting at `ptr`, returns a packed `(out_ptr, out_len)` describing the output buffer. |

Plugins **must not** import any host function in P2. Modules that
import (e.g. `wasi_snapshot_preview1.fd_write` from a stray `println!`)
fail at instantiation and the host treats the failure under
`fail_open` policy.

## Return value packing

The hook's `i64` return value packs `(out_ptr, out_len)`:

```
return = (out_ptr as u64) << 32 | (out_len as u64)
```

- `out_ptr` is the address of a `len`-byte UTF-8 JSON buffer inside the
  guest's linear memory.
- `out_len` is the length of that buffer.
- The host reads `[out_ptr .. out_ptr + out_len)` immediately after the
  hook returns, before tearing down the instance.
- `out_len == 0` is interpreted as `{ "decision": "continue" }` —
  convenient for the zero-effort no-op plugin.

The guest may write the output buffer anywhere in memory (data segment,
heap, the same region it received input in after copying out the
input). The host does not call `free`; the entire `Store` is discarded
on return.

## Input envelope

The host serialises one envelope per invocation:

```json
{
  "method": "POST",
  "path": "/v1/chat/completions",
  "headers": { "x-tenant": "acme", "content-type": "application/json" },
  "api_key_id": "k_2025_alpha",
  "now_unix": 1737000000,
  "config": { /* the plugin's per-spec config object, verbatim */ }
}
```

Notes:
- `model` is `null` at the `on_request_received` hook because the
  request body has not been parsed yet. (A future `on_authorize` hook
  will receive it.)
- `api_key_id` is set only after the gateway's authorization middleware
  ran. Anonymous traffic does not reach plugins.
- `headers` are lower-cased and last-write-wins on duplicates.
- `config` is the JSON object an operator stored on the plugin entity
  in etcd. Schema is plugin-defined — the host does not validate it
  beyond JSON well-formedness.

Total input size is capped at 8 KiB (configurable). The host counts
JSON bytes, not header lines. Plugins that need more should ask
operators to slim their headers, not raise the cap.

## Decision envelope

The plugin returns one of:

```json
{ "decision": "continue" }
```
Pass the request through to the next plugin / handler.

```json
{ "decision": "reject", "status": 429, "reason": "tenant over budget" }
```
Stop the chain. The gateway responds with HTTP `status` and the
`reason` is surfaced in the response body + log line.

```json
{ "decision": "mutate", "set_headers": [["x-trace", "abc"], ["x-tenant-class", "free"]] }
```
Continue the chain, but add the listed headers to the eventual
response. Multiple plugins' `mutate` outputs accumulate; later plugins
that also mutate append to the list.

Output size is capped at 8 KiB. Plugins exceeding the cap fail under
`fail_open` policy.

## Host invariants per invocation

| Invariant | Default | Source |
|---|---|---|
| Wasmtime fuel | 1,000,000 instructions | `PipelineConfig::fuel_per_call` |
| Wall-clock timeout | 50 ms | plugin entity `timeout_ms` (1-5000 ms) |
| Linear memory ceiling | 16 MiB | `PipelineConfig::max_memory_bytes` |
| Input + output bytes | 8 KiB each | `PipelineConfig::max_io_bytes` |
| Per-plugin concurrency | 16 in-flight | `PipelineConfig::max_concurrency` |

The wall-clock timeout is enforced by two layers:

1. The engine's **epoch counter** ticks every 1 ms; `Store::set_epoch_deadline(timeout_ms)`
   causes a trap when the deadline is reached. The plugin sees this as
   `Trap::Interrupt`.
2. A `tokio::time::timeout` wraps the invocation so a host-side bug
   (lost epoch tick, deadlocked instantiation) cannot exceed the
   timeout by more than ~10 ms.

The fuel limit catches infinite loops that don't yield to the epoch
interrupt machinery (rare in practice — branch backedges are
instrumented). A plugin out of fuel sees a `Trap::OutOfFuel`.

## Isolation guarantees

- **Fresh Store per invocation.** Plugins cannot keep state in linear
  memory across requests. The host instantiates a new `Store` from
  the cached `Module` on every call. Whatever your `static mut COUNTER`
  was the previous request, it's zero again now.
- **No filesystem, no network, no clock.** The host injects no
  imports. Whatever utility a plugin needs must come from the input
  envelope's `config` or `headers`.
- **Bounded memory.** The host attaches a `StoreLimits` that rejects
  memory growth past `max_memory_bytes`. Plugins that try
  `memory.grow` past the cap get a trap.

State that needs to persist between requests must live in the
**plugin's `config`** (changed by an operator via the admin API).

## Failure policy

Every plugin entity carries two policy bits:

- `fail_open` (default `true`): when the plugin traps, times out, or
  produces an output the host can't decode, the request **continues**
  as if the plugin had returned `continue`. The event ring records the
  failure for later inspection.
- `required` (default `false`): when `true`, a failure to compile or
  initially install the plugin at gateway boot blocks the gateway from
  starting. Use sparingly — `required` plugins are the only thing
  in this whole system that can cause downtime from a typo.

## Outcome taxonomy

The host classifies every invocation into one of these outcomes,
exposed as the `outcome` label on the
`llmrails_plugin_invocations_total` counter and as the per-event field
in `GET /llmrails/admin/plugins/{id}/events`:

| Label | Meaning |
|---|---|
| `ok` | Plugin returned `decision: continue`. |
| `reject` | Plugin returned `decision: reject`. |
| `mutate` | Plugin returned `decision: mutate`. |
| `fuel` | Wasmtime fuel exhausted. |
| `timeout` | Epoch interrupt or host tokio timeout fired. |
| `trap` | Any other guest trap (panic, OOB memory, missing export). |
| `oversize` | Input or output exceeded `max_io_bytes`. |
| `bad_response` | Output bytes did not parse as a valid `Decision`. |
| `saturated` | Per-plugin semaphore at cap; wait exceeded the timeout. |
| `not_configured` | Plugin spec was disabled or removed mid-flight. |

## Versioning

The ABI is `v0` — backwards-incompatible changes are allowed without a
deprecation window until we declare `v1`. Concrete consequences:

- Adding new hook exports (`on_authorize`, `pre_upstream`, etc.) is
  additive and won't break v0 plugins.
- The input envelope shape may grow new fields. Plugins should ignore
  unknown fields (serde's default).
- The decision envelope shape may grow new variants. The host will
  reject unknown decisions with `bad_response` to keep behaviour
  explicit.

We will publish a `v1` ABI doc the first time we need to remove or
rename a field.

## See also

- [Authoring a plugin](../guides/authoring-a-plugin.md) — step-by-step build + deploy.
- [Plugin examples](../reference/plugin-examples.md) — annotated walkthrough of the three reference plugins shipped under [`examples/plugins/`](https://github.com/llmrails/llmrails/tree/main/examples/plugins).
