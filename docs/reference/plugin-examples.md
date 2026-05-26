---
title: 'Plugin Examples'
description: 'Annotated walkthroughs of the three reference WASM plugins (tenant-blocklist + header-injector + maintenance-window). Start here when authoring your first plugin.'
---

Three reference plugins ship under [`examples/plugins/`](https://github.com/llmrails/llmrails/tree/main/examples/plugins). They're stateless, dependency-light, and represent the three most common plugin shapes: **fail-open rejection** (block a known-bad request, let everything else through on plugin error), **response mutation** (stamp headers after the upstream returns), and **fail-closed rejection** (reject when the plugin can't make a confident allow decision). Together they cover ~90% of the plugin patterns operators ask for; fork any one as a starting template.

This page walks through all three with annotated code and explains the patterns that generalise to other plugin shapes. For the formal contract, see [Plugin ABI](../internals/plugins). For the build/deploy flow, see [Authoring a plugin](../guides/authoring-a-plugin).

## Where to start

| Pattern | Reference plugin | When to fork |
|---|---|---|
| Reject requests based on headers + config | [`tenant-blocklist`](https://github.com/llmrails/llmrails/tree/main/examples/plugins/tenant-blocklist) | Tenant block lists, IP allowlists, env-gated rollouts, kill switches. |
| Stamp response headers from a lookup table | [`header-injector`](https://github.com/llmrails/llmrails/tree/main/examples/plugins/header-injector) | Tenant classification, A/B cohort labelling, observability stamps. |
| Reject during time windows (fail-closed) | [`maintenance-window`](https://github.com/llmrails/llmrails/tree/main/examples/plugins/maintenance-window) | Scheduled outages, rollout freeze windows, compliance-required hard gates. |

Clone the repo, copy any of the three directories, rename the crate, and edit `src/lib.rs`. All samples are standalone Cargo workspaces with no dependencies beyond `serde` + `serde_json`.

## `tenant-blocklist` — stateless rejection

Rejects requests whose `x-tenant` header is listed in the plugin's config. Returns 403 with a configurable reason. Requests from tenants not on the list, or requests missing the header entirely, pass through.

### Wire shape

The plugin receives a JSON envelope and returns a JSON decision. The envelope shape is documented in [Plugin ABI § Envelope](../internals/plugins). For this plugin we only care about two fields:

```json
{
  "headers": { "x-tenant": "banned-corp", "authorization": "..." },
  "config":  { "blocklist": ["banned-corp"], "reason": "...", "status": 403 }
}
```

### Annotated implementation

```rust
const OUT_BUF_OFFSET: usize = 512 * 1024;
const DEFAULT_STATUS: u16 = 403;
const DEFAULT_REASON: &str = "tenant in blocklist";
```

The output buffer lives at offset 512 KiB inside linear memory — comfortably above the 8 KiB input cap so the host's input write and the plugin's output write can never collide. The default status + reason cover operators who upload a binary without an entity update.

```rust
#[unsafe(no_mangle)]
pub extern "C" fn alloc(_len: i32) -> i32 { 0 }
```

The ABI requires an `alloc` export but the host calls it with the host's intended input length and expects a guest-side address. Since the plugin always writes input at offset 0 (the host treats `0` as "I'll handle it") and reads from there, returning `0` works as the minimum-effort allocator. A real allocator would use `core::alloc::Layout` plus a bump arena — overkill for the request envelope shape we're seeing.

```rust
fn pack(ptr: u32, len: u32) -> i64 {
    (((ptr as u64) << 32) | (len as u64)) as i64
}
```

The hook's `i64` return packs `(out_ptr, out_len)`. Helper, used twice.

```rust
#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    headers: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    config: PluginConfig,
}

#[derive(Deserialize, Default)]
struct PluginConfig {
    #[serde(default)]
    blocklist: Vec<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    status: Option<u16>,
}
```

`#[serde(default)]` on every field means an operator-supplied config that misses a field doesn't fail to parse — the plugin falls through to defaults. This is the friendlier shape; the alternative (`Deserialize` without `default`) rejects partial configs at the JSON layer which makes config errors hard to debug in production.

```rust
#[unsafe(no_mangle)]
pub extern "C" fn on_request_received(ptr: i32, len: i32) -> i64 {
    if len <= 0 { return 0; }
    let input = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    let envelope: Envelope = match serde_json::from_slice(input) {
        Ok(e) => e,
        Err(_) => return 0,                              // (1)
    };

    let Some(tenant) = envelope.headers.get("x-tenant").and_then(|v| v.as_str()) else {
        return 0;                                        // (2)
    };
    if !envelope.config.blocklist.iter().any(|listed| listed == tenant) {
        return 0;                                        // (3)
    }
    let status = envelope.config.status.unwrap_or(DEFAULT_STATUS);
    let reason = envelope.config.reason.as_deref()
        .unwrap_or(DEFAULT_REASON).to_string();
    let decision = serde_json::json!({
        "decision": "reject",
        "status": status,
        "reason": reason,
    });
    write_output(decision.to_string().as_bytes())        // (4)
}
```

**(1)** Malformed envelope → fall through silently. The host treats `return 0` as `{ "decision": "continue" }`. Plugins that abort on bad input become a single-point-of-failure; falling through preserves availability.

**(2)** No `x-tenant` header → continue. The plugin's contract is "block tenants on the list"; absence of the header isn't a "should reject" signal, it's a "no opinion" signal.

**(3)** Tenant present but not blocked → continue. Same shape as (2).

**(4)** Tenant matched the blocklist → write a `reject` decision into the output buffer and pack `(ptr, len)` for the host to read.

```rust
fn write_output(bytes: &[u8]) -> i64 {
    if bytes.is_empty() { return 0; }
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            OUT_BUF_OFFSET as *mut u8,
            bytes.len(),
        );
    }
    pack(OUT_BUF_OFFSET as u32, bytes.len() as u32)
}
```

Copies the decision bytes to the reserved output region and returns the packed pointer. The host reads `[OUT_BUF_OFFSET .. OUT_BUF_OFFSET + len)` immediately after the hook returns, before tearing down the instance.

### Config

```json
{
  "blocklist": ["banned-corp", "test-tenant-shadow"],
  "reason": "tenant temporarily suspended",
  "status": 403
}
```

- `blocklist` — exact-match strings; lowercase headers please.
- `reason` — surfaced as the rejection reason and in event logs.
  Defaults to `"tenant in blocklist"`.
- `status` — HTTP status code. Defaults to `403`.

### Behaviour matrix

| Input | Decision |
|---|---|
| `x-tenant` matches an entry in `config.blocklist` | `reject { status, reason }` |
| `x-tenant` not on the list | `continue` |
| No `x-tenant` header | `continue` |
| Envelope malformed | `continue` (zero-length output) |

## `header-injector` — stateless response mutation

Reads `x-tenant`, looks up the tenant in a config-provided class table, and stamps an `x-tenant-class` response header. Tenants not in the table or missing the header pass through unchanged.

### Wire shape

```json
{
  "headers": { "x-tenant": "acme" },
  "config":  { "tenant_classes": { "acme": "enterprise", "globex": "free" } }
}
```

### Annotated implementation

The boilerplate (`alloc`, `pack`, `write_output`, `OUT_BUF_OFFSET`) is identical to `tenant-blocklist`. The interesting part is the decision:

```rust
let tenant = match envelope.headers.get("x-tenant").and_then(|v| v.as_str()) {
    Some(t) => t.to_string(),
    None => return 0,
};
let class = match envelope.config.tenant_classes.get(&tenant).and_then(|v| v.as_str()) {
    Some(c) => c.to_string(),
    None => return 0,
};
let decision = serde_json::json!({
    "decision": "mutate",
    "set_headers": [["x-tenant-class", class]]
});
write_output(decision.to_string().as_bytes())
```

- `decision: "mutate"` mutates the response on the way out. The host applies `set_headers` to the response headers map before sending to the client.
- `set_headers` is a list of `[name, value]` pairs. Multiple pairs in one call. The host overwrites any existing header by the same name.

### Config

```json
{
  "tenant_classes": { "acme": "enterprise", "globex": "free", "initech": "trial" }
}
```

Tenants not in the map fall through unchanged. The header name (`x-tenant`) is hardcoded; fork the plugin if you need a different key.

### Behaviour matrix

| Input | Decision |
|---|---|
| `x-tenant` matches a config entry | `mutate { set_headers: [["x-tenant-class", <class>]] }` |
| `x-tenant` missing or unknown | `continue` |
| Envelope malformed | `continue` |

## `maintenance-window` — fail-closed availability gate

Rejects requests with HTTP 503 when `envelope.now_unix` falls inside any operator-configured time window. Paths in `allowlist_paths` (prefix match) bypass the window check so health probes and the admin surface stay reachable during maintenance. **Fails closed**: a malformed envelope rejects with HTTP 400, not `continue`.

### Wire shape

This sample uses envelope fields the other two don't:

```json
{
  "path": "/v1/chat/completions",
  "now_unix": 1737001800,
  "config": {
    "windows": [
      { "start_unix": 1737000000, "end_unix": 1737003600 }
    ],
    "allowlist_paths": ["/healthz", "/readyz", "/llmrails/admin"],
    "reason": "scheduled maintenance — see status.example.com",
    "status": 503
  }
}
```

### Annotated implementation

The boilerplate (`alloc`, `pack`, `write_output`, `OUT_BUF_OFFSET`) is identical to the other two samples. The interesting parts are the envelope shape and the malformed-envelope branch:

```rust
#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    path: String,
    #[serde(default)]
    now_unix: u64,
    #[serde(default)]
    config: PluginConfig,
}

#[derive(Deserialize, Default)]
struct PluginConfig {
    #[serde(default)]
    windows: Vec<Window>,
    #[serde(default)]
    allowlist_paths: Vec<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    status: Option<u16>,
}

#[derive(Deserialize)]
struct Window { start_unix: u64, end_unix: u64 }
```

The envelope reads `path` and `now_unix` straight off the host-provided JSON. `now_unix` is the host's wall-clock at invocation time — plugins cannot read the system clock themselves (no host imports for time), and that's intentional: deterministic input makes behaviour testable.

```rust
#[unsafe(no_mangle)]
pub extern "C" fn on_request_received(ptr: i32, len: i32) -> i64 {
    if len <= 0 {
        return reject(400, REJECT_ON_MALFORMED);    // (1)
    }
    let input = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    let envelope: Envelope = match serde_json::from_slice(input) {
        Ok(e) => e,
        Err(_) => return reject(400, REJECT_ON_MALFORMED),  // (1)
    };

    if path_is_allowlisted(&envelope.path, &envelope.config.allowlist_paths) {
        return 0;                                    // (2)
    }
    if !inside_any_window(envelope.now_unix, &envelope.config.windows) {
        return 0;                                    // (3)
    }

    let status = envelope.config.status.unwrap_or(DEFAULT_STATUS);
    let reason = envelope.config.reason.as_deref().unwrap_or(DEFAULT_REASON);
    reject(status, reason)                           // (4)
}
```

**(1)** Both malformed-envelope branches reject with HTTP 400. This is the fail-closed contract — the alternative is silently serving traffic during a declared outage window.

**(2)** Allowlisted path → `continue`. Prefix match is intentional: `/llmrails/admin` matches `/llmrails/admin/keys` and `/llmrails/admin/routes` so the entire admin surface stays open with one entry.

**(3)** Outside every window → `continue`. The window check uses half-open `[start, end)` so two adjacent windows sharing a boundary don't double-reject the boundary second.

**(4)** Inside a window and not allowlisted → `reject { status, reason }`.

```rust
fn inside_any_window(now: u64, windows: &[Window]) -> bool {
    windows.iter().any(|w| w.start_unix <= now && now < w.end_unix)
}
```

A linear scan — windows lists are short in practice. Operators with hundreds of windows should build a different data structure (sorted intervals + binary search); the sample optimises for clarity.

### Behaviour matrix

| Input | Decision |
|---|---|
| `path` starts with an allowlist prefix | `continue` |
| `now_unix` outside every window | `continue` |
| `now_unix` inside a window, path not allowlisted | `reject { status, reason }` |
| Envelope malformed | `reject { 400, "request envelope malformed" }` |

### Pairing with `fail_open: false`

The plugin code rejects on malformed envelopes, but the host's plugin entity also has a `fail_open` policy that decides what happens when the plugin itself panics or its wasm module traps (out of fuel, out of memory, etc.). For fail-closed plugins, set `fail_open: false` on the entity so both layers reject in sync. Otherwise an in-plugin trap would silently `continue` even though your code is written to reject — defeating the point of the fail-closed shape.

## Common patterns

### Output buffer at high-end offset

Both samples reserve `OUT_BUF_OFFSET = 512 * 1024` for the output. The host writes input bytes starting at offset 0 (or wherever your `alloc` returns); reserving the high end of the default 1 MiB linear memory means input and output can't collide regardless of how the host writes. If your plugin emits larger outputs (e.g. rewriting the request body), use a `static mut` buffer in the data segment instead — the linker chooses the offset and `unsafe { std::ptr::addr_of_mut!(BUF) as *mut u8 }` exposes it.

### `#[serde(default)]` everywhere

Plugin entities are operator-edited JSON; partial configs are common during onboarding. Every field in your `PluginConfig` should be `Option<_>` or `Vec<_>` with `#[serde(default)]` so a config that's missing a field falls through to a documented default rather than failing JSON parse at the gateway boundary.

### Fail-open vs fail-closed

`tenant-blocklist` and `header-injector` fail **open** on malformed envelopes (return `0` = continue). For most plugin shapes this is correct — a plugin malfunction shouldn't take down request flow.

`maintenance-window` fails **closed**: a malformed envelope rejects with HTTP 400 instead of falling through. See the [maintenance-window walkthrough](#maintenance-window--fail-closed-availability-gate) below for the full pattern. Fail-**closed** is appropriate when:

- The plugin enforces a hard security boundary (e.g. PII redaction). A malformed envelope that bypasses the redactor leaks data; better to 502 and surface the bug.
- The plugin is the only gate on something compliance-required.
- The plugin's job is to *remove* availability (rollout freeze, scheduled maintenance). Treating malformed as "continue" silently serves traffic during a declared outage.

Implement fail-closed by writing a `reject` decision in the malformed-envelope branch instead of `return 0`. The gateway's `fail_open` policy on the plugin entity also controls this at the host level — `fail_open: false` makes the host translate a plugin panic / wasm trap into a 502 rather than swallowing it. Pair fail-closed plugins with `fail_open: false` so both the in-plugin and host-level error paths reject.

### Per-instance fresh state

Every plugin invocation gets a fresh `Store` and fresh linear memory. **Persistent counters in `static mut` don't survive across requests.** This is intentional — the host pools instances and recycles their memory aggressively, and giving each request its own state-free instance avoids cross-tenant data leaks.

What you can do:
- Derive every decision from the request envelope + config.
- Use `config` to encode operator-managed state (the blocklist, the lookup table).
- Emit decisions; the host carries the outcome (rate-limit counters, etc.) when it ships.

What you can't do (yet):
- In-plugin per-tenant counters for rate limiting.
- Plugin-to-plugin coordination.
- Async I/O (no host-imported `fd_write` or similar; pure compute only).

Host-side counter primitives are on the roadmap — when they land, plugins will be able to atomically increment counters across requests and read the running totals as part of the envelope.

## What's not yet expressible

- **Per-request rate limiting** — needs the host counter API (above).
- **Cross-plugin coordination** — no shared memory between plugin instances.
- **Async I/O** — pure compute only; no fetch / read / sleep available.
- **Streaming response mutation** — plugins run on the request path, not the response stream. A plugin can stamp response headers via `mutate`, but it can't rewrite SSE chunks.
- **Wide JSON manipulation** — the envelope today exposes headers, method, path, and a (limited) body view. Rewriting the request body is not on the contract.

When any of these gaps blocks your use case, file an issue with the plugin shape you'd need — the wire format is forward-compatible (new envelope fields are additive) so the gap is usually about which host hooks ship, not the protocol itself.

## See also

- [Authoring a plugin](../guides/authoring-a-plugin) — full build/deploy walkthrough.
- [Plugin ABI](../internals/plugins) — the formal host/guest contract.
- [Example plugin sources on GitHub](https://github.com/llmrails/llmrails/tree/main/examples/plugins) — both reference implementations.
