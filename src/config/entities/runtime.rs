//! Hot-reloadable runtime settings singleton.
//!
//! Stored at the etcd key `/llmrails/settings/runtime` as a single JSON
//! object. On boot, the gateway loads it (or falls back to defaults
//! when missing), wraps it in an `ArcSwap`, and spawns a watch task
//! that swaps in new values whenever the entity changes.
//!
//! Integration points (logging, audit, webhook dispatcher, health
//! monitor) read the current snapshot on every relevant call — no
//! restart needed to change these knobs.

use std::sync::Arc;

use arc_swap::ArcSwap;
use log::{info, warn};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use tokio::task::JoinHandle;
use utoipa::ToSchema;

use crate::{
    config::{ConfigEvent, ConfigProvider},
    utils::jsonschema::format_evaluation_error,
};

pub const RUNTIME_KEY: &str = "/settings/runtime";

static SCHEMA: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("runtime-schema.json"))
        .expect("Invalid JSON document for RuntimeSettings schema")
});
pub static SCHEMA_VALIDATOR: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    jsonschema::validator_for(&SCHEMA).expect("Invalid JSON schema for RuntimeSettings")
});

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LoggingSettings {
    #[serde(default = "default_ring_capacity")]
    pub ring_capacity: u64,
    #[serde(default = "default_sample_rate")]
    pub sample_rate: f64,
    #[serde(default = "default_audit_ring_capacity")]
    pub audit_ring_capacity: u64,
}

impl Default for LoggingSettings {
    fn default() -> Self {
        Self {
            ring_capacity: default_ring_capacity(),
            sample_rate: default_sample_rate(),
            audit_ring_capacity: default_audit_ring_capacity(),
        }
    }
}

fn default_ring_capacity() -> u64 {
    10_000
}
fn default_sample_rate() -> f64 {
    0.0
}
fn default_audit_ring_capacity() -> u64 {
    2_000
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OperationsSettings {
    #[serde(default = "default_webhook_max_retries")]
    pub webhook_max_retries: u32,
    #[serde(default = "default_webhook_backoff_max_secs")]
    pub webhook_backoff_max_secs: u32,
    #[serde(default = "default_health_probe_interval_secs")]
    pub health_probe_interval_secs: u64,
}

impl Default for OperationsSettings {
    fn default() -> Self {
        Self {
            webhook_max_retries: default_webhook_max_retries(),
            webhook_backoff_max_secs: default_webhook_backoff_max_secs(),
            health_probe_interval_secs: default_health_probe_interval_secs(),
        }
    }
}

fn default_webhook_max_retries() -> u32 {
    3
}
fn default_webhook_backoff_max_secs() -> u32 {
    60
}
fn default_health_probe_interval_secs() -> u64 {
    30
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
pub struct ObservabilitySettings {
    #[serde(default)]
    pub capture: CaptureSettings,
}

/// What span-attached payload kinds may be emitted to trace backends.
///
/// All capture toggles default to `false` because span attributes are
/// typically persisted unredacted by trace backends (Jaeger, Tempo,
/// Honeycomb, etc.). Operators that explicitly accept the storage and
/// access risk can enable capture per axis.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CaptureSettings {
    /// Attach prompt/completion bodies, tool definitions, embedding
    /// inputs/outputs, and assembled streaming text to spans.
    #[serde(default = "default_capture_prompts_to_traces")]
    pub prompts_to_traces: bool,
    /// Attach the request-supplied end-user identifier (`user` field /
    /// Anthropic `metadata.user_id`) to spans as OTel `gen_ai.user.id`.
    #[serde(default = "default_capture_user_id_to_traces")]
    pub user_id_to_traces: bool,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            prompts_to_traces: default_capture_prompts_to_traces(),
            user_id_to_traces: default_capture_user_id_to_traces(),
        }
    }
}

fn default_capture_prompts_to_traces() -> bool {
    false
}
fn default_capture_user_id_to_traces() -> bool {
    false
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
pub struct RuntimeSettings {
    #[serde(default)]
    pub logging: LoggingSettings,
    #[serde(default)]
    pub operations: OperationsSettings,
    #[serde(default)]
    pub observability: ObservabilitySettings,
}

impl RuntimeSettings {
    pub fn validate_json(value: &serde_json::Value) -> Result<(), String> {
        let evaluation = SCHEMA_VALIDATOR.evaluate(value);
        if !evaluation.flag().valid {
            return Err(format!(
                "JSON schema validation error: {}",
                format_evaluation_error(&evaluation)
            ));
        }
        Ok(())
    }
}

/// Shared snapshot wrapper. Reads are lock-free (`arc_swap::ArcSwap`
/// lookup); writes happen only from the watch task and the admin PUT.
#[derive(Debug)]
pub struct RuntimeStore {
    snapshot: Arc<ArcSwap<RuntimeSettings>>,
    /// Background watch task. Held so we can drop it on shutdown.
    _watch: Option<JoinHandle<()>>,
}

impl RuntimeStore {
    /// Load the current settings (or fall back to defaults) and start
    /// a watch task that updates the snapshot whenever the entity is
    /// modified.
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        let initial = match provider.get_raw(RUNTIME_KEY).await {
            Ok(Some(entry)) => match serde_json::from_slice::<RuntimeSettings>(&entry.value) {
                Ok(v) => v,
                Err(err) => {
                    warn!(
                        "Discarded malformed runtime settings on boot ({err}); using defaults"
                    );
                    RuntimeSettings::default()
                }
            },
            Ok(None) => {
                info!(
                    "Runtime settings not found at {RUNTIME_KEY}; using defaults"
                );
                RuntimeSettings::default()
            }
            Err(err) => {
                warn!("Failed to load runtime settings ({err}); using defaults");
                RuntimeSettings::default()
            }
        };

        let snapshot = Arc::new(ArcSwap::from_pointee(initial));
        let watch_handle = {
            let snapshot = snapshot.clone();
            let provider = provider.clone();
            let join = tokio::spawn(async move {
                if let Err(err) = run_watch(provider, snapshot).await {
                    warn!("Runtime settings watch loop ended: {err}");
                }
            });
            Some(join)
        };

        Self {
            snapshot,
            _watch: watch_handle,
        }
    }

    /// Cheap, lock-free snapshot read.
    pub fn current(&self) -> Arc<RuntimeSettings> {
        self.snapshot.load_full()
    }

    /// Replace the snapshot directly. Used by the admin PUT path after
    /// a successful etcd write to make the change visible without
    /// waiting for the watch event round-trip.
    pub fn replace(&self, next: RuntimeSettings) {
        self.snapshot.store(Arc::new(next));
    }
}

async fn run_watch(
    provider: Arc<dyn ConfigProvider + Send + Sync>,
    snapshot: Arc<ArcSwap<RuntimeSettings>>,
) -> Result<(), String> {
    let mut rx = provider
        .watch(Some(RUNTIME_KEY))
        .await
        .map_err(|e| e.to_string())?;
    while let Some(evt) = rx.recv().await {
        match evt {
            ConfigEvent::Put((_, value, _)) => {
                match serde_json::from_slice::<RuntimeSettings>(&value) {
                    Ok(next) => {
                        snapshot.store(Arc::new(next));
                    }
                    Err(err) => {
                        warn!("Discarded malformed runtime settings update: {err}");
                    }
                }
            }
            ConfigEvent::Delete(_) => {
                snapshot.store(Arc::new(RuntimeSettings::default()));
            }
            ConfigEvent::Resync => {
                if let Ok(Some(entry)) = provider.get_raw(RUNTIME_KEY).await
                    && let Ok(parsed) =
                        serde_json::from_slice::<RuntimeSettings>(&entry.value)
                {
                    snapshot.store(Arc::new(parsed));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_valid() {
        assert!(jsonschema::meta::is_valid(&SCHEMA));
    }

    #[test]
    fn defaults_round_trip() {
        let v: RuntimeSettings = serde_json::from_value(serde_json::json!({}))
            .expect("empty object accepted");
        assert_eq!(v.logging.ring_capacity, 10_000);
        assert_eq!(v.logging.sample_rate, 0.0);
        assert_eq!(v.operations.webhook_max_retries, 3);
    }

    #[test]
    fn rejects_out_of_range_sample_rate() {
        let v = serde_json::json!({ "logging": { "sample_rate": 1.5 } });
        assert!(RuntimeSettings::validate_json(&v).is_err());
    }

    #[test]
    fn rejects_negative_capacity() {
        let v = serde_json::json!({ "logging": { "ring_capacity": 0 } });
        assert!(RuntimeSettings::validate_json(&v).is_err());
    }

    #[test]
    fn rejects_unknown_top_level_section() {
        let v = serde_json::json!({ "unknown": {} });
        assert!(RuntimeSettings::validate_json(&v).is_err());
    }

    #[test]
    fn webhook_retries_capped() {
        let v = serde_json::json!({ "operations": { "webhook_max_retries": 100 } });
        assert!(RuntimeSettings::validate_json(&v).is_err());
    }

    #[test]
    fn observability_capture_defaults_to_false() {
        let v: RuntimeSettings = serde_json::from_value(serde_json::json!({}))
            .expect("empty object accepted");
        assert!(!v.observability.capture.prompts_to_traces);
        assert!(!v.observability.capture.user_id_to_traces);
    }

    #[test]
    fn observability_capture_round_trips() {
        let v: RuntimeSettings = serde_json::from_value(serde_json::json!({
            "observability": { "capture": { "prompts_to_traces": true, "user_id_to_traces": true } }
        }))
        .expect("capture round-trip parses");
        assert!(v.observability.capture.prompts_to_traces);
        assert!(v.observability.capture.user_id_to_traces);
    }

    #[test]
    fn observability_capture_partial_object_uses_defaults_for_missing_flags() {
        let v: RuntimeSettings = serde_json::from_value(serde_json::json!({
            "observability": { "capture": { "prompts_to_traces": true } }
        }))
        .expect("partial capture parses");
        assert!(v.observability.capture.prompts_to_traces);
        assert!(!v.observability.capture.user_id_to_traces);
    }

    #[test]
    fn observability_rejects_unknown_capture_field() {
        let v = serde_json::json!({
            "observability": { "capture": { "unknown_field": true } }
        });
        assert!(RuntimeSettings::validate_json(&v).is_err());
    }
}
