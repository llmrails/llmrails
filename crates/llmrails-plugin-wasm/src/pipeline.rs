//! Public façade. Owns the [`EngineHandle`], compiled-module cache,
//! per-plugin pool, and event ring. The gateway adapter holds an
//! [`Arc<PluginPipeline>`] and calls [`PluginPipeline::on_request_received`]
//! from its in-process plugin hook.

use std::{collections::BTreeMap, sync::Arc};

use arc_swap::ArcSwap;
use dashmap::DashMap;
use thiserror::Error;

use crate::{
    Decision, EngineHandle, EventRing, InvokeReport, LoadError, Loader, PipelineConfig,
    PluginEvent, PluginOutcome, PluginSpec, RequestEnvelope,
    invoke::{invoke_once, report_from},
    loader::CompiledPlugin,
    metrics_ids,
    pool::PluginPool,
};

const HOOK_ON_REQUEST_RECEIVED: &str = "on_request_received";

#[derive(Debug, Error)]
pub enum PipelineError {
    #[error(transparent)]
    Load(#[from] LoadError),
}

/// Captures the outcome of running the pre-request hook chain for one
/// inbound request. Empty when no plugins are installed or all are
/// disabled.
#[derive(Debug, Clone, Default)]
pub struct HookResult {
    pub headers_to_set: Vec<(String, String)>,
    pub rejection: Option<Rejection>,
}

#[derive(Debug, Clone)]
pub struct Rejection {
    pub plugin: String,
    pub status: u16,
    pub reason: String,
}

/// Returned by [`PluginPipeline::test_invoke`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct TestInvokeReport {
    pub decision: Decision,
    pub outcome: PluginOutcome,
    pub elapsed_us: u64,
}

pub struct PluginPipeline {
    cfg: PipelineConfig,
    engine: EngineHandle,
    loader: Loader,
    /// `plugin name → compiled bundle`. Reads are lock-free; writes
    /// hot-swap the cached entry via `arc-swap`.
    plugins: DashMap<String, Arc<ArcSwap<CompiledPlugin>>>,
    /// Order in which to invoke installed plugins. Refreshed on every
    /// install/remove.
    order: ArcSwap<Vec<String>>,
    pool: PluginPool,
    events: EventRing,
}

impl PluginPipeline {
    pub fn new(cfg: PipelineConfig) -> anyhow::Result<Self> {
        let engine = EngineHandle::new()?;
        let loader = Loader::new(&cfg)?;
        let pool = PluginPool::new(cfg.max_concurrency);
        let events = EventRing::new(cfg.event_ring_size);
        Ok(Self {
            cfg,
            engine,
            loader,
            plugins: DashMap::new(),
            order: ArcSwap::from_pointee(Vec::new()),
            pool,
            events,
        })
    }

    pub fn config(&self) -> &PipelineConfig {
        &self.cfg
    }

    /// Compile and install (or hot-swap) the plugin. Idempotent:
    /// repeating with the same spec is allowed; the only effect is a
    /// new compile + cache replacement.
    pub async fn install(&self, spec: PluginSpec) -> Result<(), PipelineError> {
        let name = spec.name.clone();
        let enabled = spec.enabled;
        let plugin = match self.loader.load(self.engine.engine(), spec).await {
            Ok(p) => {
                metrics_ids::record_compile(&name, "ok");
                p
            }
            Err(e) => {
                metrics_ids::record_compile(&name, compile_outcome_label(&e));
                return Err(e.into());
            }
        };
        let entry = Arc::new(ArcSwap::from_pointee(plugin));
        if let Some(existing) = self.plugins.get(&name) {
            existing.store(entry.load_full());
        } else {
            self.plugins.insert(name.clone(), entry);
            self.rebuild_order();
        }
        // Pre-create the semaphore so the first request does no
        // allocation on the hot path.
        let _ = self.pool.ensure(&name);
        log::info!(
            target: "llmrails_plugin_wasm",
            "installed plugin name={} enabled={}",
            name,
            enabled,
        );
        Ok(())
    }

    /// Remove a plugin by name. Future invocations skip it and
    /// pending invocations finish on the prior cached module.
    pub fn remove(&self, name: &str) {
        if self.plugins.remove(name).is_some() {
            self.rebuild_order();
            self.pool.remove(name);
            self.events.remove(name);
            log::info!(target: "llmrails_plugin_wasm", "removed plugin name={name}");
        }
    }

    /// Iterate enabled plugins in registration order, applying each
    /// one's `on_request_received` hook. Returns the first authoritative
    /// rejection (short-circuiting later plugins) and an accumulated
    /// list of mutate-driven headers.
    pub async fn on_request_received(&self, envelope: &RequestEnvelope<'_>) -> HookResult {
        let order = self.order.load();
        if order.is_empty() {
            return HookResult::default();
        }
        let mut headers_to_set: Vec<(String, String)> = Vec::new();
        for name in order.iter() {
            let Some(slot) = self.plugins.get(name) else {
                continue;
            };
            let entry = slot.load_full();
            if !entry.spec.enabled {
                continue;
            }
            let timeout = if entry.spec.timeout.is_zero() {
                self.cfg.default_timeout
            } else {
                entry.spec.timeout
            };
            let report = self
                .run_one(&entry, envelope, timeout, HOOK_ON_REQUEST_RECEIVED)
                .await;
            metrics_ids::record_invocation(name, report.outcome, report.elapsed);
            let event_message = match (&report.outcome, &report.decision) {
                (PluginOutcome::Reject, Decision::Reject { reason, .. }) => Some(reason.clone()),
                _ => None,
            };
            self.events.push(
                name,
                PluginEvent::now(
                    report.outcome,
                    report.elapsed.as_micros() as u64,
                    event_message,
                ),
            );
            // Apply outcome.
            if report.outcome.is_error() {
                if entry.spec.fail_open {
                    // Logged + recorded, but the request continues.
                    log::warn!(
                        target: "llmrails_plugin_wasm",
                        "plugin {} returned {} ({:?}) — fail_open, continuing",
                        name,
                        report.outcome.label(),
                        report.decision
                    );
                    continue;
                }
                return HookResult {
                    headers_to_set,
                    rejection: Some(Rejection {
                        plugin: name.clone(),
                        status: 500,
                        reason: format!("plugin {name} failed: {}", report.outcome.label()),
                    }),
                };
            }
            match report.decision {
                Decision::Continue => {}
                Decision::Mutate { set_headers } => {
                    for (k, v) in set_headers {
                        headers_to_set.push((k, v));
                    }
                }
                Decision::Reject { status, reason } => {
                    return HookResult {
                        headers_to_set,
                        rejection: Some(Rejection {
                            plugin: name.clone(),
                            status,
                            reason,
                        }),
                    };
                }
            }
        }
        HookResult {
            headers_to_set,
            rejection: None,
        }
    }

    /// Snapshot the per-plugin event ring (most-recent-first).
    pub fn events(&self, name: &str) -> Vec<PluginEvent> {
        self.events.snapshot(name)
    }

    pub fn installed_names(&self) -> Vec<String> {
        let names = self.order.load();
        names.iter().cloned().collect()
    }

    /// Side-effect-free single-plugin invocation, for the admin UI's
    /// "test plugin" panel. Does **not** push events into the ring or
    /// record metrics — operators want to probe without polluting the
    /// production telemetry. Returns `None` if the plugin isn't
    /// installed (or is disabled).
    pub async fn test_invoke(
        &self,
        name: &str,
        envelope: &RequestEnvelope<'_>,
    ) -> Option<TestInvokeReport> {
        let entry = self.plugins.get(name).map(|slot| slot.load_full())?;
        if !entry.spec.enabled {
            return Some(TestInvokeReport {
                decision: Decision::Continue,
                outcome: PluginOutcome::NotConfigured,
                elapsed_us: 0,
            });
        }
        let timeout = if entry.spec.timeout.is_zero() {
            self.cfg.default_timeout
        } else {
            entry.spec.timeout
        };
        let report = self
            .run_one(&entry, envelope, timeout, HOOK_ON_REQUEST_RECEIVED)
            .await;
        Some(TestInvokeReport {
            decision: report.decision,
            outcome: report.outcome,
            elapsed_us: report.elapsed.as_micros() as u64,
        })
    }

    fn rebuild_order(&self) {
        let mut names: Vec<String> = self.plugins.iter().map(|e| e.key().clone()).collect();
        names.sort();
        self.order.store(Arc::new(names));
    }

    async fn run_one(
        &self,
        entry: &Arc<CompiledPlugin>,
        envelope: &RequestEnvelope<'_>,
        timeout: std::time::Duration,
        hook: &'static str,
    ) -> InvokeReport {
        let start = std::time::Instant::now();
        // Acquire the per-plugin permit before we serialize the
        // envelope so a saturated plugin doesn't waste work.
        let permit = match self.pool.acquire(&entry.spec.name, timeout).await {
            Ok(p) => p,
            Err(_) => {
                return InvokeReport {
                    decision: Decision::Continue,
                    outcome: PluginOutcome::Saturated,
                    elapsed: start.elapsed(),
                };
            }
        };

        // Build the envelope JSON with the plugin's `config` patched in.
        // Re-serialize per call: the envelope reads request-bound fields
        // (path, headers, etc.) by reference, no clones.
        let envelope_with_config = serde_json::to_vec(&EnvelopeWithConfig {
            inner: envelope,
            config: &entry.spec.config,
        });
        let input = match envelope_with_config {
            Ok(bytes) => bytes,
            Err(_) => {
                drop(permit);
                return InvokeReport {
                    decision: Decision::Continue,
                    outcome: PluginOutcome::BadResponse,
                    elapsed: start.elapsed(),
                };
            }
        };
        if input.len() > self.cfg.max_io_bytes {
            drop(permit);
            return InvokeReport {
                decision: Decision::Continue,
                outcome: PluginOutcome::Oversize,
                elapsed: start.elapsed(),
            };
        }

        let engine = self.engine.engine().clone();
        let module = entry.module.clone();
        let cfg = self.cfg.clone();
        let epoch_ticks = timeout.as_millis().max(1) as u64;

        let blocking = tokio::task::spawn_blocking(move || {
            invoke_once(&engine, &module, &cfg, epoch_ticks, hook, &input)
        });
        let result =
            match tokio::time::timeout(timeout + std::time::Duration::from_millis(10), blocking)
                .await
            {
                Ok(Ok(r)) => r,
                Ok(Err(_join)) => Err(crate::invoke::InvokeError::Trap("worker join".into())),
                Err(_elapsed) => Err(crate::invoke::InvokeError::Timeout),
            };
        drop(permit);
        report_from(result, start)
    }
}

/// Wraps a [`RequestEnvelope`] in a struct that emits the plugin's
/// per-spec `config` alongside the inner fields. Kept private — the
/// only consumer is the wasm host above.
#[derive(serde::Serialize)]
struct EnvelopeWithConfig<'a, 'b> {
    #[serde(flatten)]
    inner: &'a RequestEnvelope<'b>,
    config: &'a serde_json::Value,
}

fn compile_outcome_label(err: &LoadError) -> &'static str {
    match err {
        LoadError::Fetch(_) | LoadError::FetchStatus(_) => "fetch_failed",
        LoadError::Oversize { .. } => "oversize",
        LoadError::Sha256Mismatch { .. } => "sha_mismatch",
        LoadError::Compile(_) => "validate_failed",
        LoadError::Join(_) => "validate_failed",
    }
}

// Keep clippy happy: BTreeMap is imported via re-export for downstream tests.
#[allow(dead_code)]
fn _btree_marker(_: BTreeMap<String, String>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PluginSource;

    fn continue_wat() -> Vec<u8> {
        let wat = r#"
            (module
              (memory (export "memory") 1)
              (data (i32.const 256) "{\"decision\":\"continue\"}")
              (func (export "alloc") (param i32) (result i32) i32.const 0)
              (func (export "on_request_received") (param i32 i32) (result i64)
                i64.const 1099511627799))
        "#;
        wat::parse_str(wat).expect("wat")
    }

    fn reject_wat() -> Vec<u8> {
        // Returns {"decision":"reject","status":429,"reason":"no"} → 44 bytes at 256.
        let json = r#"{"decision":"reject","status":429,"reason":"no"}"#;
        let len = json.len() as u64;
        let packed = (256u64 << 32) | len;
        let wat = format!(
            r#"
            (module
              (memory (export "memory") 1)
              (data (i32.const 256) "{escaped}")
              (func (export "alloc") (param i32) (result i32) i32.const 0)
              (func (export "on_request_received") (param i32 i32) (result i64)
                i64.const {packed}))
            "#,
            escaped = json.replace('"', "\\\""),
        );
        wat::parse_str(&wat).expect("wat")
    }

    fn empty_envelope<'a>() -> RequestEnvelope<'a> {
        RequestEnvelope {
            method: "POST",
            path: "/v1/chat/completions",
            headers: &[],
            model: None,
            api_key_id: None,
            now_unix: 0,
            config: &serde_json::Value::Null,
        }
    }

    fn spec_for(name: &str, wasm: Vec<u8>) -> PluginSpec {
        PluginSpec {
            name: name.into(),
            source: PluginSource::Bytes(wasm),
            enabled: true,
            timeout: std::time::Duration::from_millis(50),
            fail_open: true,
            required: false,
            config: serde_json::json!({}),
        }
    }

    #[tokio::test]
    async fn empty_pipeline_returns_default() {
        let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
        let env = empty_envelope();
        let r = p.on_request_received(&env).await;
        assert!(r.rejection.is_none());
        assert!(r.headers_to_set.is_empty());
    }

    #[tokio::test]
    async fn continue_decision_passes_request_through() {
        let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
        p.install(spec_for("ok", continue_wat())).await.unwrap();
        let env = empty_envelope();
        let r = p.on_request_received(&env).await;
        assert!(r.rejection.is_none());
    }

    #[tokio::test]
    async fn reject_decision_short_circuits() {
        let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
        p.install(spec_for("no", reject_wat())).await.unwrap();
        let env = empty_envelope();
        let r = p.on_request_received(&env).await;
        let rej = r.rejection.expect("expected rejection");
        assert_eq!(rej.plugin, "no");
        assert_eq!(rej.status, 429);
        assert_eq!(rej.reason, "no");
    }

    #[tokio::test]
    async fn remove_drops_plugin_from_chain() {
        let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
        p.install(spec_for("no", reject_wat())).await.unwrap();
        p.remove("no");
        let env = empty_envelope();
        let r = p.on_request_received(&env).await;
        assert!(r.rejection.is_none());
    }

    #[tokio::test]
    async fn disabled_plugin_skipped() {
        let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
        let mut s = spec_for("no", reject_wat());
        s.enabled = false;
        p.install(s).await.unwrap();
        let env = empty_envelope();
        let r = p.on_request_received(&env).await;
        assert!(r.rejection.is_none());
    }

    #[tokio::test]
    async fn events_recorded() {
        let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
        p.install(spec_for("ok", continue_wat())).await.unwrap();
        for _ in 0..3 {
            let env = empty_envelope();
            let _ = p.on_request_received(&env).await;
        }
        let events = p.events("ok");
        assert_eq!(events.len(), 3);
        assert!(
            events
                .iter()
                .all(|e| matches!(e.outcome, PluginOutcome::Ok))
        );
    }
}
