# maintenance-window

A fail-closed llmrails plugin. Rejects requests with HTTP 503 when the
gateway's wall-clock time falls inside any operator-defined window.
Paths in `allowlist_paths` (prefix match) bypass the window check so
health probes and the admin surface stay reachable.

```
client request
  └─ path: /v1/chat/completions
       │
       ▼
  llmrails gateway
       │
       ├─ maintenance-window reads envelope.now_unix
       │  • inside a configured window → reject 503
       │  • path starts with an allowlisted prefix → continue
       │  • otherwise → continue
       ▼
  proxied request (or rejected with status + reason)
```

## Build

```sh
rustup target add wasm32-unknown-unknown   # one-time
cargo build --target wasm32-unknown-unknown --release
```

The artifact lands at
`target/wasm32-unknown-unknown/release/maintenance_window.wasm`.

## Configure

Plugin `config` shape:

```json
{
  "windows": [
    { "start_unix": 1737000000, "end_unix": 1737003600 },
    { "start_unix": 1737086400, "end_unix": 1737090000 }
  ],
  "allowlist_paths": ["/healthz", "/readyz", "/llmrails/admin"],
  "reason": "scheduled maintenance — see status.example.com",
  "status": 503
}
```

- `windows` — half-open `[start_unix, end_unix)` ranges in Unix seconds.
  The plugin rejects when `envelope.now_unix` falls inside any window.
  Empty list → never reject.
- `allowlist_paths` — prefix match. Any request whose `path` starts
  with one of these strings bypasses the window check. Empty list →
  every path is gated.
- `reason` — surfaced to clients as the rejection reason and in event
  logs. Defaults to `"service temporarily unavailable"`.
- `status` — HTTP status code. Defaults to `503`.

## Why fail-closed

`tenant-blocklist` and `header-injector` fail **open** on a malformed
envelope (return `continue`). That's correct for plugins that *add*
security or observability — a bug shouldn't break request flow.

This plugin is different: its job is to *remove* availability during
declared outages. A malformed envelope reaching the plugin and being
treated as "continue" would silently serve traffic during what an
operator declared as maintenance. So malformed envelopes reject with
HTTP 400 — the host's `fail_open: false` setting on the plugin entity
gives the same guarantee at the host level for plugin panics and wasm
traps.

## Deploy

See [`docs/guides/authoring-a-plugin.md`](../../../docs/guides/authoring-a-plugin.md)
for the curl-based register + upload flow. Pair this plugin with
`fail_open: false` on the entity so wasm traps also fail closed.

## Behaviour summary

| Input | Decision |
|---|---|
| `path` matches an allowlist prefix | `continue` |
| `now_unix` outside every window | `continue` |
| `now_unix` inside a window, path not allowlisted | `reject { status, reason }` |
| envelope malformed | `reject { 400, "request envelope malformed" }` |

## Notes

- `now_unix` is set by the host on every invocation. Plugin code can't
  read the system clock directly (no host imports for time) — that's
  by design, since deterministic input makes plugin behaviour testable.
- Half-open intervals (`start <= now < end`) mean two adjacent windows
  that share a boundary won't double-reject the boundary second.
- Prefix matching on `allowlist_paths` is intentional: `/llmrails/admin`
  matches both `/llmrails/admin/keys` and `/llmrails/admin/routes` so
  the entire admin surface stays open with one entry.
