//! Per-provider batch adapter trait + OpenAI passthrough implementation.
//!
//! Batch is **not** request/response — it's a long-lived job with
//! external state. We don't extend `FormatHandlerAdapter` (which is
//! built for sync chat-style requests). The trait below carves out
//! the four side-effecting operations a runtime needs: submit, poll,
//! cancel, fetch results.
//!
//! Phase 1 only wires the OpenAI adapter, which is the cheapest
//! upstream to implement (the wire shape matches our public surface
//! verbatim). Anthropic Message Batches and Bedrock S3-staged jobs
//! land in Phase 3 + 4 of the Tier 4 plan.

use async_trait::async_trait;

use super::types::{BatchInputError, BatchJob, BatchStatus, RequestCounts};

/// Result of a `submit` call. The provider returns its own id which
/// we store on the row so subsequent polls/cancels know what to
/// reference upstream.
#[derive(Debug, Clone)]
pub struct SubmitOutcome {
    pub upstream_id: String,
    /// Provider's view of the job's status immediately after submit.
    /// Most providers return `validating`/`in_progress` here.
    pub status: BatchStatus,
    /// Pre-validation errors discovered during submit (e.g. malformed
    /// lines in the input file). When non-empty the job moves to
    /// `failed` and the errors land in the public `Batch.errors` field.
    pub errors: Vec<BatchInputError>,
    /// Best-effort count of total lines in the input file. Some
    /// providers (OpenAI) don't populate this until later in the job
    /// life cycle; pass 0 if unknown.
    pub request_counts: RequestCounts,
}

/// Result of a `poll` call. Wraps the upstream's view of the job into
/// terms the runtime can map onto our state machine.
#[derive(Debug, Clone)]
pub struct PollOutcome {
    pub status: BatchStatus,
    pub request_counts: RequestCounts,
    /// Set once the upstream has produced a result file.
    pub output_file_id: Option<String>,
    /// Set once the upstream has produced an error file.
    pub error_file_id: Option<String>,
}

/// One sub-request's result, parsed out of the per-line output JSONL
/// that the upstream returns when a batch completes.
#[derive(Debug, Clone)]
pub struct BatchResultLine {
    pub custom_id: String,
    pub response_status: u16,
    pub response_body: serde_json::Value,
    pub error: Option<BatchInputError>,
}

/// Bundle returned by `fetch_results`. Holds the gateway-readable
/// view of the upstream's output + error files. The runtime is
/// responsible for materialising these into gateway-issued `/v1/files`
/// blobs.
#[derive(Debug, Clone, Default)]
pub struct BatchResults {
    pub output: Vec<BatchResultLine>,
    pub errors: Vec<BatchInputError>,
}

/// Trait every provider's batch backend implements.
///
/// Implementations must be cheap to clone (used inside `Arc`) and
/// idempotent on calls — the poller may re-issue the same `poll` after
/// a partial network failure, and the runtime treats duplicated
/// observations as the same observation.
#[async_trait]
pub trait BatchAdapter: Send + Sync {
    /// Submit a freshly-validated job. The runtime has already
    /// resolved `input_file_id` to bytes and written them upstream
    /// (or, for passthrough providers, left them upstream-managed) —
    /// `job.input_file_id` is whatever the upstream understands.
    async fn submit(&self, job: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError>;

    /// Refresh the status of an in-flight job. The runtime calls
    /// this on the poller's cadence (capped exponential backoff,
    /// 5s → 120s).
    async fn poll(&self, job: &BatchJob) -> Result<PollOutcome, BatchAdapterError>;

    /// Request cancellation. Some providers ack synchronously
    /// (`cancelling` → next poll observes terminal); some refuse if
    /// the job is too far along. Treat refusal as a non-error here
    /// and surface the provider's response to the caller.
    async fn cancel(&self, job: &BatchJob) -> Result<(), BatchAdapterError>;

    /// Fetch the output + error files when the job reaches a terminal
    /// state. Optional for adapters that stream results inline; the
    /// runtime falls back to file-based delivery when this returns
    /// `Unsupported`.
    async fn fetch_results(&self, job: &BatchJob) -> Result<BatchResults, BatchAdapterError>;
}

#[derive(Debug, thiserror::Error)]
pub enum BatchAdapterError {
    #[error("transient upstream failure: {0}")]
    Transient(String),
    #[error("hard upstream failure: {0}")]
    Hard(String),
    #[error("operation unsupported by this adapter")]
    Unsupported,
}

impl BatchAdapterError {
    /// Whether a poller should keep retrying or give up. Hard
    /// failures move the job to `failed` immediately; transient
    /// failures bump the attempt counter and back off.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Transient(_))
    }
}
