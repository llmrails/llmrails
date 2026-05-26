# Authoring an llmrails plugin

This guide walks through building, uploading, and observing a WASM
plugin for the llmrails gateway. By the end you'll have a plugin that
inspects every request and either passes it through, rejects it, or
adds response headers — without rebuilding the gateway binary and
without restarting any process.

For the formal ABI contract see
[`docs/internals/plugins.md`](../internals/plugins.md).

## Prerequisites

- Rust toolchain (stable, 1.85+).
- The `wasm32-unknown-unknown` target:

  ```sh
  rustup target add wasm32-unknown-unknown
  ```
- The llmrails gateway built with the `wasm-plugins` feature:

  ```sh
  cargo build --release --features wasm-plugins
  ```
- An admin API key for the running gateway.

## The shape of a plugin

A plugin is a Rust `cdylib` that exports two functions:

```rust
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: i32) -> i32 { /* ... */ }

#[unsafe(no_mangle)]
pub extern "C" fn on_request_received(ptr: i32, len: i32) -> i64 { /* ... */ }
```

`alloc` returns a pointer where the host should write the input JSON.
`on_request_received` receives that pointer + length, does its work,
and returns a packed `(out_ptr, out_len)` `i64`.

Three worked examples in this repo are good starting points:

- [`examples/plugins/header-injector/`](https://github.com/llmrails/llmrails/tree/main/examples/plugins/header-injector)
  — adds a header to every response (fail-open mutation).
- [`examples/plugins/tenant-blocklist/`](https://github.com/llmrails/llmrails/tree/main/examples/plugins/tenant-blocklist)
  — rejects requests from blocklisted tenants (fail-open rejection).
- [`examples/plugins/maintenance-window/`](https://github.com/llmrails/llmrails/tree/main/examples/plugins/maintenance-window)
  — rejects with 503 inside operator-configured time windows
  (fail-closed rejection using `now_unix` + `path`).

All three are ~100–150 LOC, stateless, and self-contained.

## Step 1 — new crate

```sh
cargo new --lib my-plugin
cd my-plugin
```

Edit `Cargo.toml`:

```toml
[package]
name = "my-plugin"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"

[profile.release]
opt-level = "s"   # smaller binary
lto = true
strip = true
```

## Step 2 — the boilerplate

`src/lib.rs`:

```rust
use std::sync::OnceLock;

// A static bump buffer for output. The host gives us a fresh memory
// every call, so we don't need to "free" anything between
// invocations — but we *do* need to keep the output buffer alive
// long enough for the host to read it.
const OUT_BUF_OFFSET: usize = 1 << 20; // 1 MiB into linear memory

#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: i32) -> i32 {
    // Hand the host the start of linear memory. Inputs are bounded
    // at 8 KiB by the host, so they will not collide with our
    // output region at OUT_BUF_OFFSET.
    let _ = len;
    0
}

fn pack(ptr: u32, len: u32) -> i64 {
    (((ptr as u64) << 32) | (len as u64)) as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn on_request_received(ptr: i32, len: i32) -> i64 {
    // 1. Read the input envelope.
    let input = unsafe {
        std::slice::from_raw_parts(ptr as *const u8, len as usize)
    };
    let envelope: serde_json::Value = match serde_json::from_slice(input) {
        Ok(v) => v,
        Err(_) => return 0, // zero-length output → host treats as continue
    };

    // 2. Make the decision. Replace this with your logic.
    let decision = my_logic(&envelope);

    // 3. Write the output JSON into our buffer region and return its
    //    (ptr, len) packed into one i64.
    let out = decision.to_string();
    let out_bytes = out.as_bytes();
    unsafe {
        std::ptr::copy_nonoverlapping(
            out_bytes.as_ptr(),
            OUT_BUF_OFFSET as *mut u8,
            out_bytes.len(),
        );
    }
    pack(OUT_BUF_OFFSET as u32, out_bytes.len() as u32)
}

fn my_logic(envelope: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "decision": "continue" })
}
```

## Step 3 — build

```sh
cargo build --target wasm32-unknown-unknown --release
```

The output is `target/wasm32-unknown-unknown/release/my_plugin.wasm`
(note: the underscore — cargo replaces `-` with `_` for the artifact).

## Step 4 — register the plugin

First create a stub entity so the gateway knows the plugin exists:

```sh
curl -X POST http://localhost:3001/llmrails/admin/plugins \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "my-plugin",
    "kind": "wasm",
    "source": { "type": "bytes", "bytes_base64": "AGFzbQEAAAA=" },
    "hooks": ["on_request_received"],
    "enabled": false,
    "fail_open": true,
    "timeout_ms": 50,
    "config": { "tenant_classes": { "acme": "enterprise" } }
  }'
```

The response contains a key like `/plugins/abc-123-...`. The trailing
segment is the plugin id you'll use next.

> Pick a meaningful `name` field — that's the identifier you'll see in
> metrics labels and event logs.

## Step 5 — upload the binary

The stub `source.bytes_base64` was a placeholder. Replace it with the
real binary via the upload endpoint:

```sh
curl -X POST http://localhost:3001/llmrails/admin/plugins/abc-123-.../upload \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -F "file=@target/wasm32-unknown-unknown/release/my_plugin.wasm"
```

The response echoes the size and sha256 of what the gateway stored.

## Step 6 — enable

```sh
curl -X PUT http://localhost:3001/llmrails/admin/plugins/abc-123-... \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "my-plugin",
    "kind": "wasm",
    "source": { "type": "bytes", "bytes_base64": "AGFzbQEAAAA=" },
    "hooks": ["on_request_received"],
    "enabled": true,
    "fail_open": true,
    "timeout_ms": 50,
    "config": { "tenant_classes": { "acme": "enterprise" } }
  }'
```

(The `bytes_base64` placeholder doesn't matter on PUT — the upload
endpoint persisted the real bytes already; PUT just changes other
fields.)

Within ~50 ms (the etcd watch + reconcile cycle) the gateway picks up
the change and routes traffic through your plugin.

## Step 7 — observe

Fire a couple of requests against the proxy, then ask for the
invocation log:

```sh
curl -s http://localhost:3001/llmrails/admin/plugins/abc-123-.../events \
  -H "Authorization: Bearer $ADMIN_KEY" | jq
```

```json
{
  "events": [
    {
      "at_ms": 1737000000123,
      "outcome": "ok",
      "elapsed_us": 412,
      "message": null
    },
    {
      "at_ms": 1737000000050,
      "outcome": "reject",
      "elapsed_us": 387,
      "message": "tenant in blocklist"
    }
  ]
}
```

Outcomes are documented in [the ABI doc](../internals/plugins.md#outcome-taxonomy).

If you see `bad_response`, your output JSON didn't parse. If you see
`oversize`, your output is over 8 KiB. If you see `trap`, the binary
panicked.

## Iteration loop

Edit → `cargo build --target wasm32-unknown-unknown --release` → upload
→ traffic now runs the new version. No restart, no rebuild of llmrails.

The plugin's compiled module is held in process memory until the watch
event triggers reconciliation; in-flight requests finish on the old
module while new requests use the new one.

## Tips and gotchas

- **No `println!`, no I/O.** Anything that compiles to a `wasi`
  import will fail instantiation. Use `Result::ok()` and silent
  failures rather than `unwrap` + panic.
- **No state across calls.** The host gives you a fresh linear memory
  every request. If you need persistent state, the gateway needs new
  primitives (planned for the future); for now keep state in the
  plugin's `config`.
- **Watch your binary size.** With `opt-level = "s"` + `lto` + `strip`,
  a typical plugin lands at ~20-40 KB. Big plugins are slow to compile
  on hot-reload.
- **Test locally without the gateway.** Write a small `host.rs`
  binary that uses `wasmtime` and feeds your plugin the envelope it
  would see in production. Faster iteration than the curl-upload loop.
- **`fail_open=true` is your friend.** Ship with it on. Once you've
  proven the plugin in production, flip to `fail_open=false` for the
  reject-flavoured ones.

## Limits at a glance

| | Default | Notes |
|---|---|---|
| Fuel per call | 1,000,000 | Roughly 10s of µs of CPU work. |
| Wall-clock timeout | 50 ms | Plugin's `timeout_ms` field caps this. |
| Linear memory | 16 MiB | Per-instance; you almost certainly won't hit it. |
| Input + output | 8 KiB each | Hard cap; resize via gateway config if needed. |
| Concurrent calls | 16 / plugin | Excess waits up to `timeout_ms` then degrades. |

## Where to next

- **Start from a working example** — copy either
  [`header-injector`](../../examples/plugins/header-injector/) or
  [`tenant-blocklist`](../../examples/plugins/tenant-blocklist/), rename
  the crate, edit `src/lib.rs`. Both are standalone Cargo workspaces
  (no llmrails crate dependency) so they compile cleanly on their own.
- **Annotated walkthrough** — [Plugin examples](../reference/plugin-examples.md)
  reads both example plugins line by line with the patterns + gotchas
  spelled out (fail-open semantics, output-buffer placement,
  serde defaults, what plugins can and can't do today).
- **Formal contract** — [Plugin ABI](../internals/plugins.md) is the
  source of truth for what the host promises.
- File issues if a hook you want isn't on the menu yet; the ABI is
  designed to add hooks additively without breaking existing plugins.
