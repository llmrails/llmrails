# WASM Plugins — Implementation Plan (P2-P4)

Picks up from `docs/plugins-plan.md`. P1 (Plugin entity + admin CRUD + UI
list page) is shipped on `main`. This document is the contract the
`feat/wasm-plugins` branch executes against.

## Goals

1. **Ship a runtime loader** that takes a `Plugin` entity from etcd and
   invokes it on every request, with hard fuel + timeout + memory caps.
2. **Make deploy easy**: upload a `.wasm` blob via the admin UI, hit
   "enable", traffic immediately runs through it — no binary rebuild,
   no restart.
3. **Run on high-load prod**: 10K+ rps with a no-op plugin enabled
   adds < 1 ms to p99 gateway overhead. Misbehaving plugins (infinite
   loops, OOM, panics) cannot take the gateway down.
4. **Slim default binary**: operators who don't use WASM plugins pay
   zero — feature flag keeps wasmtime out of the build.

## Locked decisions (from plugins-plan.md, not re-opening)

| | |
|---|---|
| ABI | Core wasm modules, not Component Model |
| Hook surface (P2) | Only `on_request_received` |
| Distribution | Hybrid: inline base64 or URL+sha256 |
| Author language | Rust (wasm32-wasip2 target) documented; others later |
| Runtime style | sync wasmtime invoked from `tokio::task::spawn_blocking` |
| Fuel | 1,000,000 instructions per call |
| Default timeout | 50 ms, capped at 5000 ms |
| I/O bound | input ≤ 8 KiB, output ≤ 8 KiB |
| Memory cap | 16 MiB linear memory per instance |
| Failure policy | `fail_open=true` default; `required=true` blocks boot |

## New decisions (for this milestone)

| Decision | Choice | Reasoning |
|---|---|---|
| Crate layout | New workspace member `crates/llmrails-plugin-wasm` | Lets operators build without wasmtime/cranelift; feature-flag in the root crate gates the dep. Isolates wasmtime test surface from the gateway test suite. |
| Feature flag | `wasm-plugins` on the root crate (off by default for now) | Matches the name in plugins-plan.md pickup checklist. Flip default to on once we have one production deployment using it. |
| Wasmtime version | `wasmtime = "25"`, sync API | Sync API + blocking pool is simpler than async-wasmtime; we revisit if benchmarks force it. |
| Concurrency control | `tokio::sync::Semaphore` per plugin, cap 16 | Bounded queue, no goroutine-style explosion. Over-cap callers wait up to the configured `timeout_ms`. |
| Module cache | `DashMap&lt;plugin_name, Arc&lt;CompiledPlugin>>`, hot-swapped on etcd watch event | One compile per config revision; lookups are lock-free reads. |
| Store/instance lifecycle | One fresh `Store` + `Instance` per invocation | Per plugins-plan.md. Instance instantiation is ~µs; the safety win (no cross-request state bleed) is worth it. Revisit pooling if benches show > 100 µs overhead. |
| Hot reload | etcd watch on `/plugins/` → recompile changed module asynchronously; swap into the cache with `arc_swap` on success | Failed recompile leaves prior compiled module in place; logs a warning. |
| Wire-in point | Adapter `WasmPluginPipeline` is a single entry in the in-process `PluginRegistry`, runs **after** observability + authorization, **before** rate-limit | User plugins see only authenticated traffic. Decided here (open question in plugins-plan.md). |
| Decision envelope | `&#123; "decision": "continue" \| "reject" \| "mutate", ... }` returned as UTF-8 JSON | Matches plugins-plan.md. `mutate.set_headers` lands in P2; body mutation deferred until we have a use case. |
| Host calls (P2) | None besides `alloc`. No logging, no time, no env | Smallest attack surface. Logging via `host_log` lands in P5 once we have a sample plugin that needs it. |
| Invocation log buffer | Bounded ring buffer per plugin (last 256 events), in-memory only | Surfaces in P3 UI. Persistence is out of scope; the event ledger captures the per-request outcome. |

## Crate layout

```
crates/llmrails-plugin-wasm/
  Cargo.toml             — wasmtime, base64, sha2, dashmap, arc-swap, tokio, fastrace, metrics, serde, serde_json, thiserror, async-trait, reqwest (for URL source)
  src/
    lib.rs               — public API: PluginPipeline, PluginPipelineConfig, PluginOutcome, Decision
    engine.rs            — wasmtime::Engine init with Config (fuel, max_memory, max_wasm_stack, parallel_compilation)
    module.rs            — CompiledPlugin { module, instance_pre, source_hash, config_snapshot }
    loader.rs            — bytes/URL fetch, sha256 verify, compile-on-load, watch-driven recompile
    invoke.rs            — per-invocation store + instance + alloc/call/read, fuel + timeout enforcement
    abi.rs               — host-side ABI codec (pack/unpack ptr|len, input/output buffers)
    decision.rs          — Decision { Continue, Reject { status, reason }, Mutate { set_headers } }
    pool.rs              — Semaphore-backed instance pool
    events.rs            — PluginEvent (per-invocation), bounded ring buffer
    metrics.rs           — counters + histogram registration
  tests/
    smoke.rs             — happy path with hand-written .wat
    safety.rs            — fuel exceeded, trap, timeout, oversize output
    hot_reload.rs        — module swap via in-memory loader fixture
  benches/
    invoke.rs            — criterion: cold/warm invocation, no-op plugin
```

## Public API (consumed by the gateway crate)

```rust
// crates/llmrails-plugin-wasm/src/lib.rs
pub struct PluginPipeline { /* engine, module cache, semaphores */ }

impl PluginPipeline {
    pub fn new(cfg: PipelineConfig) -> Self;
    pub fn install(&self, name: &str, plugin: &llmrails::config::entities::Plugin) -> anyhow::Result<()>;
    pub fn remove(&self, name: &str);
    pub async fn on_request_received(&self, input: &RequestEnvelope) -> Decision;
    pub fn events(&self, name: &str) -> Vec<PluginEvent>;
}

pub struct RequestEnvelope<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub headers: &'a http::HeaderMap,
    pub model: Option<&'a str>,
    pub api_key_id: Option<&'a str>,
    pub now_unix: u64,
}

pub enum Decision { Continue, Reject { status: u16, reason: String }, Mutate { set_headers: Vec<(String, String)> } }
```

Gateway side (`src/proxy/plugin/wasm_adapter.rs`) implements the
in-process `Plugin` trait, holds an `Arc<PluginPipeline>`, and is
inserted into `default_registry_with_breaker` after the authorization
plugin.

## Request flow

```
inbound HTTP
  → ObservabilityPlugin.on_request_received    (stamp request_id)
  → AuthorizationPlugin.on_request_received    (validate api key)
  → CircuitBreakerPlugin.on_request_received
  → BudgetPlugin.on_request_received
  → WasmPluginPipeline.on_request_received     ← new in P2
       └─ for each enabled WASM plugin (in name order):
            • acquire semaphore (bounded wait)
            • spawn_blocking { fresh Store, alloc input, call, read output, drop Store }
            • tokio::time::timeout
            • record event in ring buffer + metrics
            • apply Decision
  → RateLimitPlugin.on_request_received
  → handler dispatch
```

## Hot-reload mechanics

1. Boot: `PluginsStore::new` populates the etcd-backed entity cache and
   spawns a watcher. Today (P1) the cache is consumed only by the admin
   list endpoint.
2. P2 adds a subscriber that bridges entity events to
   `PluginPipeline::{install,remove}`:
   - `Created` / `Updated` → `install(name, plugin)` (recompile, swap)
   - `Deleted` → `remove(name)`
3. `install` is async-safe and idempotent. A compile failure on a
   `required=true` plugin marks the pipeline unhealthy (the readiness
   probe fails); on any other plugin it just logs and keeps the prior
   version (if any).
4. URL-sourced plugins recompile if the `sha256` field changes; we do
   **not** re-fetch and diff bytes on a fixed pin (saves bandwidth and
   leaves the operator in control).

## High-load invariants (concrete)

- **Hot path allocation**: input envelope serialization uses a
  thread-local `BytesMut` reused per invocation. Output decoding uses
  `serde_json::from_slice` directly into a stack-typed `Decision`.
- **No per-request module compile**: confirmed by an integration test
  that asserts the `llmrails_plugin_compile_total` counter stays flat
  across 10K requests for a fixed plugin.
- **Backpressure**: `Semaphore::try_acquire_owned` first, fall back to
  `acquire_owned` with `timeout_ms` budget. Over-budget returns
  `Outcome::Reject` *only* when `fail_open=false`; otherwise records a
  saturation metric and lets the request through.
- **Blocking pool sizing**: gateway boot tunes
  `Runtime::Builder::max_blocking_threads(env-or-default(512))`. We
  document that operators expecting > 10K rps with hot WASM plugins
  should bump this; the ratio (timeout × rps) gives a usable lower
  bound.
- **Memory accounting**: each Store sets `Store::limiter` with a 16
  MiB ceiling. Plugins that try to grow past it trap with
  `ResourceLimit` — counted as a fuel-equivalent failure.
- **Fuel exhaustion**: caught synchronously; the trap is mapped to
  `Outcome::Fuel`, `fail_open` decides whether traffic continues.
- **Epoch interrupts**: a background task on the `Engine` ticks the
  epoch at 1 ms granularity; long-running plugins yield via
  `Config::epoch_interruption` so timeouts don't depend on instruction
  counts.
- **Metric cardinality**:
  - `llmrails_plugin_invocations_total{plugin, outcome}` —
    outcome ∈ {ok, reject, mutate, fuel, timeout, trap, oversize,
    saturated, fetch_failed}.
  - `llmrails_plugin_latency_ms{plugin}` histogram, buckets [0.1, 0.5,
    1, 5, 10, 25, 50, 100, 250, 500, 1000, 5000].
  - `llmrails_plugin_compile_total{plugin, outcome}` —
    outcome ∈ {ok, sha_mismatch, fetch_failed, validate_failed}.
  - Plugin labels stay bounded because they come from etcd keys.

## P2 — Runtime loader (5 e-w)

| # | Task | Size | Dep |
|---|---|---|---|
| P2.1 | Workspace crate skeleton, feature flag `wasm-plugins` on root, Cargo.toml deps wired | 0.25 e-w | — |
| P2.2 | `engine.rs` — wasmtime Config with fuel + epoch + memory + parallel_compilation + cranelift opt-level | 0.25 | P2.1 |
| P2.3 | `abi.rs` — alloc/call/read pattern; ptr packing; input/output size guards | 0.5 | P2.2 |
| P2.4 | `loader.rs` — bytes source decode; URL source fetch (reqwest, 10 s deadline, 16 MiB cap, retry-once-on-5xx); sha256 verify; module compile; cache install/remove | 1 | P2.2 |
| P2.5 | `invoke.rs` — Store + linker + Instance per call; serialize envelope; alloc; invoke; read; deserialize Decision; map traps | 1 | P2.3, P2.4 |
| P2.6 | `pool.rs` — per-plugin Semaphore (cap 16), saturation metric, timeout-aware acquire | 0.25 | P2.5 |
| P2.7 | `events.rs` + `metrics.rs` — bounded ring buffer + counters/histograms registered with metrics crate | 0.25 | P2.6 |
| P2.8 | Gateway adapter `src/proxy/plugin/wasm_adapter.rs` implementing in-process `Plugin` trait; wire into `default_registry_with_breaker` | 0.5 | P2.7 |
| P2.9 | Etcd watch → install/remove bridge; readiness probe failure on required-plugin compile failure | 0.5 | P2.4, P2.8 |
| P2.10 | Integration tests: smoke (.wat), fuel-trap, oversize-output, timeout (busy loop), bad sha256, URL fetch-failure, fail_open vs required, hot reload | 0.75 | all |
| P2.11 | Criterion bench: cold invoke, warm invoke, 1 KiB envelope no-op plugin; CI gate at &lt; 200 µs warm | 0.25 | P2.5 |

**Definition of done for P2**:
- `cargo build` (no features) produces a binary that does not link
  wasmtime.
- `cargo build --features wasm-plugins` adds the dep; binary size
  delta < 8 MiB stripped.
- `cargo test --features wasm-plugins -p llmrails-plugin-wasm` green.
- 10K rps soak with a hand-written no-op WASM plugin enabled shows
  no measurable change in p99 vs disabled.
- Killing one plugin (planted infinite loop) at runtime: only that
  plugin's traffic is affected (fail_open=true → requests pass;
  fail_open=false → 503 for that path); the gateway stays up.

## P3 — UI lifecycle (3 e-w)

P1 already lists plugins. P3 makes the row interactive and surfaces
runtime state. All changes are confined to:
- `src/admin/plugins.rs` (two new endpoints)
- `crates/admin-ui/ui/src/routes/plugins/` (page + dialogs)

| # | Task | Size |
|---|---|---|
| P3.1 | Multipart upload endpoint `POST /llmrails/admin/plugins/&#123;id}/upload` — body is `multipart/form-data` with a `.wasm` file; server base64-encodes and re-writes the entity with `source.type = bytes` | 0.5 |
| P3.2 | Events endpoint `GET /llmrails/admin/plugins/&#123;id}/events` returning the in-memory ring buffer (most-recent first, capped at 256) | 0.5 |
| P3.3 | UI: per-row enable/disable toggle, calling existing PUT with `enabled: !current.enabled` | 0.25 |
| P3.4 | UI: upload dialog, drag-drop `.wasm`, progress, server-reported size + sha256 | 0.5 |
| P3.5 | UI: detail drawer showing last-N events table, color-coded outcome, link to docs | 0.5 |
| P3.6 | UI: "test" panel — sends a synthetic envelope and renders the Decision (no traffic side effects) | 0.75 |
| P3.7 | E2E test (Vitest) covering upload + toggle + events table | 0.25 |

Sidebar entry returns from "coming soon" to active when P3 lands.

## P4 — Author docs + sample plugin (2 e-w)

| # | Task | Size |
|---|---|---|
| P4.1 | `docs/internals/plugins.md` — ABI contract (binary layout, calling convention, JSON shapes), error semantics, fail_open/required semantics, hot-reload guarantees | 0.5 |
| P4.2 | `docs/guides/authoring-a-plugin.md` — user-facing tutorial: cargo project, `cargo build --target wasm32-wasip2 --release`, upload to UI, watch events, iterate | 0.5 |
| P4.3 | `examples/plugins/rate-limit-by-header/` — Rust crate, ~150 LOC; reads `x-tenant` header from the envelope, in-memory bucket with the config-supplied `limit_per_minute`, returns `Reject &#123; 429 }` on overage | 0.5 |
| P4.4 | `examples/plugins/header-injector/` — even simpler sample; returns `Mutate &#123; set_headers: [(x-tenant-class, ...)] }` based on a config-driven lookup | 0.25 |
| P4.5 | Update `docs/plugins-plan.md`: P2/P3/P4 status → shipped; link to this doc and the guide | 0.25 |
| P4.6 | README badge: "WASM plugins" feature row updated | 0.0 (trivial) |

## Cross-cutting: testing strategy

- **Unit tests** (in-crate): ABI codec round-trip; pool semaphore math;
  bounded ring buffer eviction; sha256 validation.
- **Integration tests** (`crates/llmrails-plugin-wasm/tests/`): all paths
  listed in P2.10. WASM fixtures are tiny hand-written `.wat` strings
  compiled at test boot with the `wat` crate — no toolchain dependency
  in CI.
- **E2E tests** (`tests/e2e/`): upload-via-admin → plugin runs against
  a real proxy request → ledger event records the plugin name in a new
  `applied_plugins` field. (This requires a small extension to the
  event schema; out-of-scope here, flagged for the event-ledger
  workstream.)
- **Load test**: standalone harness using `k6` against a gateway with
  the no-op plugin enabled. CI runs a 60 s shape with 1 K rps as a
  smoke test; full 10 K rps soak runs offline before each release.
- **Fuzz**: feed random JSON envelopes through a wasm fixture that
  echoes input → output. Catches ABI off-by-ones.

## Cross-cutting: observability

Per `AGENTS.md` + project conventions: fastrace span on every
invocation (`#[fastrace::trace(short_name = true)]` on
`invoke::call_once`), span fields include `plugin.name`, `plugin.size`,
`plugin.outcome`. Metrics names listed above. Logs only on outcome ≠
`ok` (one log line per non-ok invocation, throttled per plugin so a
broken plugin can't flood logs).

## Cross-cutting: deploy ergonomics

The "easy to deploy" promise breaks down into three guarantees:

1. **Upload path is the same as everything else**: the entity is
   etcd-stored, watched, hot-reloaded. No restart. No file-system mount.
   No sidecar.
2. **Disable is one click**: `enabled: false` in etcd takes immediate
   effect. The compiled module stays in cache so re-enable is cheap.
3. **Safety rails on by default**: `fail_open=true`, `required=false`,
   conservative timeout, hard memory cap. A first-time author who
   uploads a broken plugin sees `fail_open=true` save them traffic;
   the events drawer tells them why it failed.

For ops shops that prefer GitOps over UI clicks: the admin API is
documented and supported. Plugins-as-code lives in a separate repo
and uses `POST /llmrails/admin/plugins/{id}` from CI.

## Risks & mitigations

| Risk | Mitigation |
|---|---|
| Wasmtime brings in cranelift; binary size jumps | Feature flag keeps it off-default. Stripped binary delta target: &lt; 8 MiB. CI checks. |
| spawn_blocking starvation under load | Tunable blocking pool, documented; saturation metric pages on. We can move to async wasmtime as a follow-up without changing the public API. |
| Authors expecting `print!` to work | P2 has no host imports; we document it. P5 can add `host_log(level, ptr, len)` once we have a real use case. |
| Module compile cost on hot reload | Compiles run on a dedicated background task, never on the request path. `arc-swap` makes the cache hot-swap O(1) for readers. |
| Plugins accumulate state in linear memory (per the "fresh Store per call" rule, they can't — but operators may not believe it) | Document this and add a sample plugin that *attempts* persistence and shows it doesn't work, so the contract is visible. |
| URL-sourced plugins fetched on each boot are a SSRF / supply-chain vector | Require sha256 pin in the schema (currently optional). Document allow-list of upstream hosts via gateway config. Defer enforcement to P5 unless customer asks. |
| OCI registry distribution requested by ops customers | Out of scope. Adapter that resolves OCI refs to bytes lives behind the existing `PluginSource::Url` once we add a `Source::Oci` variant. |

## Schedule (one senior engineer)

| Week | Work |
|---|---|
| 1 | P2.1–P2.4 (crate, engine, ABI, loader) |
| 2 | P2.5–P2.7 (invoke, pool, events/metrics) |
| 3 | P2.8–P2.11 (adapter, watch bridge, tests, bench). P2 ships behind feature flag. |
| 4 | P3.1–P3.5 (admin endpoints + main UI flows) |
| 5 | P3.6–P3.7 (test panel + e2e). P3 ships. |
| 6 | P4.1–P4.4 (docs + 2 samples). P4 ships. |
| 7 | Buffer: 10 K rps soak, fix whatever the soak surfaces, release notes. |

## What we are explicitly *not* doing

- Body mutation in `Mutate` (only headers). Adding body requires a
  streaming codec; defer until a use case appears.
- Component Model migration.
- Cross-pod plugin event aggregation. Per-pod ring buffer is fine for
  v1; logs/metrics carry the full picture.
- A plugin marketplace / registry. Out of scope; the OCI path is the
  hook for that later.
- Authoring docs for TinyGo/AssemblyScript. Rust only for P4.
- Persistent plugin state. Plugins are pure functions of the envelope
  + config; if state matters, the host owns it.

## Open questions to resolve before week 1

1. Confirm the wire-in point (after Authorization, before RateLimit).
   The plugins-plan.md is ambiguous — calling this out so we don't
   ship one position and discover ops wanted the other.
2. Confirm "plugins do not see unauthenticated traffic" as policy.
3. Confirm `wasm-plugins` defaults to **off** in the release binary
   until P4 ships, then flips to **on**.
4. Pick the metric prefix: `llmrails_plugin_*` (this doc) vs reusing
   `llmrails_wasm_*`. The latter is more specific but couples to the
   ABI; the former leaves room for non-WASM plugin kinds.

Answers go in a follow-up commit on this branch before P2.1 starts.
