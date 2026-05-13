//! Metric registration + emission helpers.
//!
//! Cardinality:
//! - `plugin` label is the etcd-stored plugin name. Bounded by config.
//! - `outcome` label is one of the [`PluginOutcome::label`] strings.
//!
//! The metric crate's macros allocate label strings; we copy the
//! plugin name once per invocation, which is acceptable at the
//! configured request rates (the gateway runs hundreds of metric
//! emissions per request from other plugins already).

use std::time::Duration;

use crate::outcome::PluginOutcome;

pub const COUNTER_INVOCATIONS: &str = "llmrails_plugin_invocations_total";
pub const HISTOGRAM_LATENCY_MS: &str = "llmrails_plugin_latency_ms";
pub const COUNTER_COMPILE: &str = "llmrails_plugin_compile_total";

pub fn record_invocation(plugin: &str, outcome: PluginOutcome, elapsed: Duration) {
    metrics::counter!(
        COUNTER_INVOCATIONS,
        "plugin" => plugin.to_string(),
        "outcome" => outcome.label(),
    )
    .increment(1);
    metrics::histogram!(
        HISTOGRAM_LATENCY_MS,
        "plugin" => plugin.to_string(),
    )
    .record(elapsed.as_secs_f64() * 1000.0);
}

pub fn record_compile(plugin: &str, outcome: &'static str) {
    metrics::counter!(
        COUNTER_COMPILE,
        "plugin" => plugin.to_string(),
        "outcome" => outcome,
    )
    .increment(1);
}
