use crate::config::entities::RuntimeSettings;

/// Per-request policy for what may be attached to telemetry spans.
///
/// Prompt bodies, completion bodies, embedding inputs/outputs, tool
/// schemas, and the end-user-supplied `user` identifier all default to
/// **off** because trace backends typically store span attributes in
/// plaintext. Operators that have explicitly accepted the risk
/// (typically because their traces never leave a tenant boundary) can
/// enable capture via the `observability.capture.*` runtime settings.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TelemetryPolicy {
    /// Attach the input messages, output messages, tool definitions,
    /// embedding input/output, and assembled streaming text to spans.
    pub(crate) capture_prompts: bool,
    /// Attach the request-supplied end-user identifier (OTel
    /// `gen_ai.user.id`) to spans.
    pub(crate) capture_user_id: bool,
}

impl TelemetryPolicy {
    /// Resolve the policy from the current runtime settings snapshot.
    pub(crate) fn from_runtime(settings: &RuntimeSettings) -> Self {
        Self {
            capture_prompts: settings.observability.capture.prompts_to_traces,
            capture_user_id: settings.observability.capture.user_id_to_traces,
        }
    }

    /// Construct a policy that captures everything. Tests only.
    #[cfg(test)]
    pub(crate) fn capture_all() -> Self {
        Self {
            capture_prompts: true,
            capture_user_id: true,
        }
    }
}
