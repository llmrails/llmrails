# llmrails example plugins

Three reference WASM plugins. Each is a standalone Cargo workspace —
clone the directory, rename the crate, edit `src/lib.rs`, ship.

| Plugin | Pattern | One-liner |
|---|---|---|
| [`tenant-blocklist`](./tenant-blocklist/) | Fail-open rejection | Rejects requests whose `x-tenant` header is in a config-supplied blocklist. |
| [`header-injector`](./header-injector/) | Fail-open response mutation | Stamps an `x-tenant-class` response header from a tenant → class map. |
| [`maintenance-window`](./maintenance-window/) | Fail-closed rejection | Rejects with 503 when `now_unix` falls inside a configured window; `allowlist_paths` bypass it. |

Both compile to `wasm32-unknown-unknown` and run unmodified on the
gateway's plugin host.

## Quick start

```sh
# One-time setup
rustup target add wasm32-unknown-unknown

# Build either plugin
cd tenant-blocklist   # or header-injector
cargo build --target wasm32-unknown-unknown --release

# Artifact:
#   target/wasm32-unknown-unknown/release/<plugin_name>.wasm
```

Each subdirectory has its own `README.md` with the exact build
command, the `config` JSON shape, an example entity definition,
and the curl-based register + upload flow.

## Where to start

- **Authoring a plugin** ([`docs/guides/authoring-a-plugin.md`](../../docs/guides/authoring-a-plugin.md))
  — the full step-by-step from scratch.
- **Plugin examples reference** ([`docs/reference/plugin-examples.md`](../../docs/reference/plugin-examples.md))
  — annotated walkthrough of both samples in this directory, with
  patterns + gotchas.
- **Plugin ABI** ([`docs/internals/plugins.md`](../../docs/internals/plugins.md))
  — the formal host/guest contract.

## Patterns these cover

- Header parsing + serde-friendly config decoding.
- Output buffer at a fixed high-memory offset (avoids host/guest
  collisions).
- Both **fail-open** (return 0 on malformed) and **fail-closed**
  (reject on malformed) — see `maintenance-window` for the
  fail-closed shape and the reasoning behind picking one over the
  other.
- The `decision: "reject"` + `decision: "mutate"` shapes.
- Reading `now_unix` and `path` off the envelope, not just headers.

## Patterns these don't (yet) cover

- **Per-request counters** for rate limiting — needs host counter
  API; on the roadmap.
- **Cross-plugin coordination** — no shared memory across instances.
- **Async I/O** — pure compute only.
- **Request body rewriting** — the envelope exposes headers / method
  / path; body access lands later.

File an issue with your use case when a gap blocks you. The wire
format is forward-compatible (new envelope fields are additive),
so most gaps are about which host hooks ship rather than the
contract.
