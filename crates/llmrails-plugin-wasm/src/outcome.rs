//! Per-invocation outcome classifier — used as a metric label and
//! recorded in the per-plugin event ring buffer.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginOutcome {
    /// Plugin returned `decision: continue`.
    Ok,
    /// Plugin returned `decision: reject`.
    Reject,
    /// Plugin returned `decision: mutate`.
    Mutate,
    /// Wasmtime fuel exhausted before the plugin returned.
    Fuel,
    /// Epoch-interrupt-driven timeout, or the host's tokio timeout
    /// elapsed before the worker returned.
    Timeout,
    /// Plugin trapped (panic, OOB memory, etc.) for any reason that
    /// wasn't fuel or epoch interrupt.
    Trap,
    /// Input or output exceeded the configured byte cap.
    Oversize,
    /// Output was within the size cap but did not parse as a valid
    /// `Decision`.
    BadResponse,
    /// Per-plugin concurrency cap was at maximum and the wait
    /// exceeded the plugin's timeout.
    Saturated,
    /// Plugin spec was disabled or never installed when the host
    /// asked for it.
    NotConfigured,
}

impl PluginOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Reject => "reject",
            Self::Mutate => "mutate",
            Self::Fuel => "fuel",
            Self::Timeout => "timeout",
            Self::Trap => "trap",
            Self::Oversize => "oversize",
            Self::BadResponse => "bad_response",
            Self::Saturated => "saturated",
            Self::NotConfigured => "not_configured",
        }
    }

    /// `true` if this outcome represents a host-side rejection that
    /// `fail_open=true` should mask. `Ok`, `Reject`, and `Mutate` are
    /// authoritative plugin outputs and never masked.
    pub fn is_error(&self) -> bool {
        !matches!(self, Self::Ok | Self::Reject | Self::Mutate)
    }
}
