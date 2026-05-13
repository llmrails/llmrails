//! WASM plugin runtime for the llmrails gateway.
//!
//! Plugins are core WebAssembly modules (no Component Model) that
//! expose two exports: `memory` and `alloc(len: i32) -> i32`, plus one
//! function per supported hook. Hooks return an `i64` packing
//! `(ptr << 32) | len` of a JSON envelope describing the decision the
//! host should take.
//!
//! Hard limits enforced by the host:
//!
//! - Input + output ≤ 8 KiB (configurable per [`PipelineConfig`])
//! - 1,000,000 wasmtime fuel units per call (configurable)
//! - 16 MiB linear memory per instance (configurable)
//! - Per-plugin concurrency cap (default 16)
//! - Default 50 ms wall-clock timeout, capped at 5000 ms by the
//!   gateway entity schema
//!
//! See `docs/internals/wasm-plugins-implementation.md` in the gateway
//! tree for the milestone plan and rationale.

mod abi;
mod decision;
mod engine;
mod events;
mod invoke;
mod loader;
mod metrics_ids;
mod outcome;
mod pipeline;
mod pool;

pub use decision::Decision;
pub use engine::EngineHandle;
pub use events::{EventRing, PluginEvent};
pub use invoke::{InvokeError, InvokeReport, RequestEnvelope, invoke_once, report_from};
pub use loader::{CompiledPlugin, LoadError, Loader};
pub use metrics_ids::{COUNTER_COMPILE, COUNTER_INVOCATIONS, HISTOGRAM_LATENCY_MS};
pub use outcome::PluginOutcome;
pub use pipeline::{HookResult, PipelineError, PluginPipeline, Rejection, TestInvokeReport};

use std::time::Duration;

/// Tuning knobs for [`PluginPipeline`]. Defaults match the values
/// committed in `docs/plugins-plan.md`.
#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub max_io_bytes: usize,
    pub fuel_per_call: u64,
    pub max_memory_bytes: usize,
    pub max_concurrency: u32,
    pub default_timeout: Duration,
    pub fetch_timeout: Duration,
    pub max_plugin_bytes: usize,
    pub event_ring_size: usize,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            max_io_bytes: 8 * 1024,
            fuel_per_call: 1_000_000,
            max_memory_bytes: 16 * 1024 * 1024,
            max_concurrency: 16,
            default_timeout: Duration::from_millis(50),
            fetch_timeout: Duration::from_secs(10),
            max_plugin_bytes: 16 * 1024 * 1024,
            event_ring_size: 256,
        }
    }
}

/// Runtime-side representation of a configured plugin. The gateway
/// translates its etcd-stored `Plugin` entity into this struct when
/// asking the pipeline to install or update.
#[derive(Debug, Clone)]
pub struct PluginSpec {
    pub name: String,
    pub source: PluginSource,
    pub enabled: bool,
    pub timeout: Duration,
    pub fail_open: bool,
    pub required: bool,
    pub config: serde_json::Value,
}

/// Where the plugin bytes live. The `Bytes` variant carries the raw
/// (already base64-decoded) module body; the `Url` variant defers the
/// fetch to install time.
#[derive(Debug, Clone)]
pub enum PluginSource {
    Bytes(Vec<u8>),
    Url {
        url: String,
        sha256: Option<[u8; 32]>,
    },
}
