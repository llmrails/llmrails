//! Per-invocation Store + Instance lifecycle.
//!
//! One [`invoke_once`] call:
//!
//! 1. builds a fresh [`Store`] (so plugins cannot bleed state between
//!    requests),
//! 2. seeds fuel, the epoch deadline, and the memory limiter,
//! 3. links the module (no host imports in P2),
//! 4. calls `alloc(len)` to obtain an input buffer in linear memory,
//! 5. writes the JSON envelope,
//! 6. calls the hook export, receiving a packed `(ptr, len)`,
//! 7. reads the JSON output back and decodes a [`Decision`].
//!
//! All of the above is sync and runs on the tokio blocking pool. The
//! caller wraps the spawn in [`tokio::time::timeout`] as a
//! belt-and-braces wall-clock fence.

use std::time::{Duration, Instant};

use anyhow::anyhow;
use serde::{Serialize, Serializer, ser::SerializeMap};
use thiserror::Error;
use wasmtime::{Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap, TypedFunc};

use crate::{
    abi,
    decision::Decision,
    outcome::PluginOutcome,
    PipelineConfig,
};

/// JSON envelope passed as the first argument to every plugin hook.
/// Lifetimes are tied to the request — the gateway adapter builds one
/// per request and hands it to the pipeline without cloning into an
/// owned form.
/// Request-bound fields handed to plugins on every invocation. The
/// per-spec `config` value lives outside this struct — the pipeline
/// merges it in at serialize time so callers (and tests) never have
/// to track it.
#[derive(Debug, Clone, Serialize)]
pub struct RequestEnvelope<'a> {
    pub method: &'a str,
    pub path: &'a str,
    #[serde(serialize_with = "serialize_headers")]
    pub headers: &'a [(String, String)],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_id: Option<&'a str>,
    pub now_unix: u64,
    /// Reserved. The pipeline replaces this with the per-spec
    /// `config` value when it serialises the envelope; callers can
    /// leave it `&serde_json::Value::Null`.
    #[serde(skip)]
    pub config: &'a serde_json::Value,
}

fn serialize_headers<S>(headers: &&[(String, String)], s: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let mut map = s.serialize_map(Some(headers.len()))?;
    for (k, v) in headers.iter() {
        map.serialize_entry(k, v)?;
    }
    map.end()
}

/// Errors specific to the invocation path. The pipeline converts
/// these into [`PluginOutcome`] before recording an event.
#[derive(Debug, Error)]
pub enum InvokeError {
    #[error("input would exceed max_io_bytes={limit} (got {got})")]
    InputOversize { limit: usize, got: usize },
    #[error("output would exceed max_io_bytes={limit} (got {got})")]
    OutputOversize { limit: usize, got: usize },
    #[error("output JSON did not parse as a Decision: {0}")]
    BadResponse(serde_json::Error),
    #[error("fuel exhausted")]
    Fuel,
    #[error("epoch deadline / host timeout")]
    Timeout,
    #[error("plugin trapped: {0}")]
    Trap(String),
    #[error("plugin missing required export: {0}")]
    MissingExport(String),
    #[error("internal error: {0}")]
    Internal(#[from] anyhow::Error),
}

impl InvokeError {
    pub fn outcome(&self) -> PluginOutcome {
        match self {
            Self::InputOversize { .. } | Self::OutputOversize { .. } => PluginOutcome::Oversize,
            Self::BadResponse(_) => PluginOutcome::BadResponse,
            Self::Fuel => PluginOutcome::Fuel,
            Self::Timeout => PluginOutcome::Timeout,
            Self::Trap(_) => PluginOutcome::Trap,
            Self::MissingExport(_) => PluginOutcome::Trap,
            Self::Internal(_) => PluginOutcome::Trap,
        }
    }
}

pub struct StoreData {
    pub limits: StoreLimits,
}

pub struct InvokeReport {
    pub decision: Decision,
    pub outcome: PluginOutcome,
    pub elapsed: Duration,
}

/// Build a Store, instantiate the module, invoke the hook, decode the
/// output. Sync function — call from `tokio::task::spawn_blocking`.
///
/// `epoch_ticks` is the number of engine epoch increments equal to the
/// wall-clock timeout. With the default 1 ms tick this equals
/// `timeout.as_millis()`.
pub fn invoke_once(
    engine: &Engine,
    module: &Module,
    cfg: &PipelineConfig,
    epoch_ticks: u64,
    hook_export: &str,
    input: &[u8],
) -> Result<Decision, InvokeError> {
    if input.len() > cfg.max_io_bytes {
        return Err(InvokeError::InputOversize {
            limit: cfg.max_io_bytes,
            got: input.len(),
        });
    }

    let limits = StoreLimitsBuilder::new()
        .memory_size(cfg.max_memory_bytes)
        .instances(1)
        .tables(8)
        .build();
    let mut store = Store::new(engine, StoreData { limits });
    store.limiter(|d| &mut d.limits);
    store
        .set_fuel(cfg.fuel_per_call)
        .map_err(|e| InvokeError::Internal(anyhow!("set_fuel: {e}")))?;
    store.set_epoch_deadline(epoch_ticks);

    let linker: Linker<StoreData> = Linker::new(engine);
    let instance = linker
        .instantiate(&mut store, module)
        .map_err(map_runtime_err)?;

    let memory = instance
        .get_memory(&mut store, abi::EXPORT_MEMORY)
        .ok_or_else(|| InvokeError::MissingExport(abi::EXPORT_MEMORY.into()))?;
    let alloc: TypedFunc<i32, i32> = instance
        .get_typed_func(&mut store, abi::EXPORT_ALLOC)
        .map_err(|_| InvokeError::MissingExport(abi::EXPORT_ALLOC.into()))?;
    let hook: TypedFunc<(i32, i32), i64> = instance
        .get_typed_func(&mut store, hook_export)
        .map_err(|_| InvokeError::MissingExport(hook_export.to_string()))?;

    let len_i32: i32 = input
        .len()
        .try_into()
        .map_err(|_| InvokeError::InputOversize {
            limit: cfg.max_io_bytes,
            got: input.len(),
        })?;
    let ptr_i32 = alloc.call(&mut store, len_i32).map_err(map_runtime_err)?;
    if ptr_i32 < 0 {
        return Err(InvokeError::Internal(anyhow!(
            "alloc returned negative pointer {ptr_i32}"
        )));
    }
    abi::write_into(&mut store, &memory, ptr_i32 as u32, input)
        .map_err(InvokeError::Internal)?;

    let ret = hook.call(&mut store, (ptr_i32, len_i32)).map_err(map_runtime_err)?;
    let (out_ptr, out_len) = abi::unpack(ret);
    if out_len as usize > cfg.max_io_bytes {
        return Err(InvokeError::OutputOversize {
            limit: cfg.max_io_bytes,
            got: out_len as usize,
        });
    }
    if out_len == 0 {
        // A zero-length output is treated as "continue" — the easiest
        // shape for hand-written / generated .wat samples.
        return Ok(Decision::Continue);
    }
    let bytes =
        abi::read_from(&store, &memory, out_ptr, out_len).map_err(InvokeError::Internal)?;
    serde_json::from_slice::<Decision>(&bytes).map_err(InvokeError::BadResponse)
}

fn map_runtime_err(err: wasmtime::Error) -> InvokeError {
    if let Some(trap) = err.downcast_ref::<Trap>() {
        return match trap {
            Trap::OutOfFuel => InvokeError::Fuel,
            Trap::Interrupt => InvokeError::Timeout,
            other => InvokeError::Trap(other.to_string()),
        };
    }
    InvokeError::Trap(err.to_string())
}

/// Helper that pairs an [`InvokeReport`] back together for the caller
/// (used by the pipeline). Keeps the timing logic out of the hot
/// blocking section.
pub fn report_from(result: Result<Decision, InvokeError>, start: Instant) -> InvokeReport {
    let elapsed = start.elapsed();
    match result {
        Ok(decision) => {
            let outcome = match &decision {
                Decision::Continue => PluginOutcome::Ok,
                Decision::Reject { .. } => PluginOutcome::Reject,
                Decision::Mutate { .. } => PluginOutcome::Mutate,
            };
            InvokeReport {
                decision,
                outcome,
                elapsed,
            }
        }
        Err(e) => {
            let outcome = e.outcome();
            InvokeReport {
                decision: Decision::Continue,
                outcome,
                elapsed,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineHandle;
    use crate::loader::Loader;
    use crate::{PluginSource, PluginSpec};

    fn spec(name: &str, wasm: Vec<u8>, timeout_ms: u64) -> PluginSpec {
        PluginSpec {
            name: name.into(),
            source: PluginSource::Bytes(wasm),
            enabled: true,
            timeout: Duration::from_millis(timeout_ms),
            fail_open: true,
            required: false,
            config: serde_json::json!({}),
        }
    }

    /// Returns `decision: continue` regardless of input.
    fn continue_wat() -> Vec<u8> {
        let wat = r#"
            (module
              (memory (export "memory") 1)
              ;; Plant the response JSON at offset 256 of linear memory.
              (data (i32.const 256) "{\"decision\":\"continue\"}")
              (func (export "alloc") (param i32) (result i32) i32.const 0)
              (func (export "on_request_received") (param i32 i32) (result i64)
                ;; Return ((256 << 32) | 23), i.e. 23 bytes at offset 256.
                i64.const 1099511627799))
        "#;
        wat::parse_str(wat).expect("parse continue.wat")
    }

    /// Burns fuel in an infinite loop.
    fn fuel_burn_wat() -> Vec<u8> {
        let wat = r#"
            (module
              (memory (export "memory") 1)
              (func (export "alloc") (param i32) (result i32) i32.const 0)
              (func (export "on_request_received") (param i32 i32) (result i64)
                (loop (br 0))
                unreachable))
        "#;
        wat::parse_str(wat).expect("parse fuel.wat")
    }

    /// Returns an output pointer past memory end → Oversize / OOB.
    fn oversize_wat() -> Vec<u8> {
        let wat = r#"
            (module
              (memory (export "memory") 1)
              (func (export "alloc") (param i32) (result i32) i32.const 0)
              (func (export "on_request_received") (param i32 i32) (result i64)
                ;; ptr=0, len=10_000_000 → outsize > 8 KiB → Oversize
                i64.const 10000000))
        "#;
        wat::parse_str(wat).expect("parse oversize.wat")
    }

    async fn compile(wasm: Vec<u8>) -> (EngineHandle, Module) {
        let h = EngineHandle::new().unwrap();
        let loader = Loader::new(&PipelineConfig::default()).unwrap();
        let plugin = loader
            .load(h.engine(), spec("t", wasm, 50))
            .await
            .expect("load");
        (h, plugin.module)
    }

    #[tokio::test]
    async fn happy_path_continue() {
        let (h, m) = compile(continue_wat()).await;
        let cfg = PipelineConfig::default();
        let envelope = br#"{"method":"POST","path":"/","headers":{},"now_unix":0,"config":{}}"#;
        let decision = invoke_once(h.engine(), &m, &cfg, 50, "on_request_received", envelope)
            .expect("invoke");
        assert_eq!(decision, Decision::Continue);
    }

    #[tokio::test]
    async fn fuel_exhausted_maps_to_fuel_outcome() {
        let (h, m) = compile(fuel_burn_wat()).await;
        let cfg = PipelineConfig::default();
        let err = invoke_once(h.engine(), &m, &cfg, 50, "on_request_received", b"{}")
            .expect_err("should run out of fuel");
        assert_eq!(err.outcome(), PluginOutcome::Fuel);
    }

    #[tokio::test]
    async fn oversize_output_caught() {
        let (h, m) = compile(oversize_wat()).await;
        let cfg = PipelineConfig::default();
        let err = invoke_once(h.engine(), &m, &cfg, 50, "on_request_received", b"{}")
            .expect_err("oversize");
        assert_eq!(err.outcome(), PluginOutcome::Oversize);
    }

    #[tokio::test]
    async fn missing_export_caught() {
        let wat = r#"
            (module
              (memory (export "memory") 1)
              (func (export "alloc") (param i32) (result i32) i32.const 0))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let (h, m) = compile(wasm).await;
        let cfg = PipelineConfig::default();
        let err = invoke_once(h.engine(), &m, &cfg, 50, "on_request_received", b"{}")
            .expect_err("missing");
        assert!(matches!(err, InvokeError::MissingExport(_)));
    }
}
