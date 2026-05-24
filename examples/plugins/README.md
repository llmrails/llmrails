# llmrails example plugins

Two reference WASM plugins. Each is a standalone Cargo workspace —
clone the directory, rename the crate, edit `src/lib.rs`, ship.

| Plugin | Pattern | One-liner |
|---|---|---|
| [`tenant-blocklist`](./tenant-blocklist/) | Stateless rejection | Rejects requests whose `x-tenant` header is in a config-supplied blocklist. |
| [`header-injector`](./header-injector/) | Stateless response mutation | Stamps an `x-tenant-class` response header from a tenant → class map. |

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
- Fail-open on malformed envelopes (return 0 = continue).
- The `decision: "reject"` + `decision: "mutate"` shapes.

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
