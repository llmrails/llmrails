//! Batch job types + state machine.
//!
//! OpenAI Batch API shape: the public wire format is exactly
//! OpenAI's `Batch` object so existing client libraries (openai-python,
//! openai-node, ...) work unchanged. Internally we mirror per-job state
//! to a SQLite store so a future cross-provider runtime can poll status,
//! resume after crash, and route to non-OpenAI batch APIs.
//!
//! State machine — strings mirror OpenAI verbatim so clients don't need
//! a shim:
//!
//! ```text
//! validating → in_progress → finalizing → completed
//!                          ↘ failed
//!                          ↘ cancelling → cancelled
//!                          ↘ expired
//! ```
//!
//! `validating` is gateway-side only (input file lookup, JSONL parse).
//! The moment we hand off to upstream we move to `in_progress` and the
//! poller takes over.

use std::collections::BTreeMap;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

/// Public OpenAI-compatible batch status. The discriminant strings
/// are the wire values OpenAI clients expect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchStatus {
    Validating,
    InProgress,
    Finalizing,
    Completed,
    Failed,
    Cancelling,
    Cancelled,
    Expired,
}

impl BatchStatus {
    /// Wire string matching the snake_case serde rename. Used by the
    /// SQLite store's denormalised `status` column so a future
    /// migration query can filter by string without round-tripping
    /// through serde.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Validating => "validating",
            Self::InProgress => "in_progress",
            Self::Finalizing => "finalizing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelling => "cancelling",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }

    /// Terminal statuses no longer transition. The poller drops jobs
    /// in terminal state from its work set.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Expired
        )
    }

    /// Validate a transition before applying it. Catches programming
    /// errors (poller writing `Completed` over a `Cancelled` job, etc.)
    /// at the boundary instead of letting it through.
    pub fn can_transition_to(self, next: Self) -> bool {
        use BatchStatus::*;
        match (self, next) {
            (a, b) if a == b => true,
            (Validating, InProgress | Failed | Cancelled) => true,
            (InProgress, Finalizing | Failed | Cancelling | Expired) => true,
            (Finalizing, Completed | Failed | Expired) => true,
            (Cancelling, Cancelled | Completed) => true,
            // Terminal states are absorbing.
            (Completed | Failed | Cancelled | Expired, _) => false,
            _ => false,
        }
    }
}

/// Per-line outcome breakdown. Mirrors OpenAI's `request_counts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RequestCounts {
    pub total: u64,
    pub completed: u64,
    pub failed: u64,
}

/// Endpoint this batch's requests target. The gateway accepts only
/// the endpoints it actually supports through the format adapters.
/// `Other` keeps the door open for upstream-only endpoints without
/// failing the deserialise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatchEndpoint {
    #[serde(rename = "/v1/chat/completions")]
    ChatCompletions,
    #[serde(rename = "/v1/embeddings")]
    Embeddings,
    #[serde(rename = "/v1/completions")]
    Completions,
    #[serde(untagged)]
    Other(String),
}

impl BatchEndpoint {
    pub fn as_wire(&self) -> &str {
        match self {
            Self::ChatCompletions => "/v1/chat/completions",
            Self::Embeddings => "/v1/embeddings",
            Self::Completions => "/v1/completions",
            Self::Other(s) => s,
        }
    }
}

/// Completion window. OpenAI's only documented value is `24h`. We
/// accept any string and let the upstream reject if it's not honoured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CompletionWindow(pub String);

impl Default for CompletionWindow {
    fn default() -> Self {
        Self("24h".to_string())
    }
}

/// `POST /v1/batches` request body. OpenAI shape verbatim.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateBatchRequest {
    pub input_file_id: String,
    pub endpoint: BatchEndpoint,
    #[serde(default)]
    pub completion_window: CompletionWindow,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
}

/// `Batch` object — the public response shape. OpenAI compatible.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchObject {
    pub id: String,
    pub object: &'static str,
    pub endpoint: String,
    pub errors: Option<BatchObjectErrors>,
    pub input_file_id: String,
    pub completion_window: String,
    pub status: BatchStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_file_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_file_id: Option<String>,
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_progress_at: Option<u64>,
    pub expires_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finalizing_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expired_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelling_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled_at: Option<u64>,
    pub request_counts: RequestCounts,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
}

/// OpenAI's `errors` field on Batch — a flat list of per-line input
/// validation failures. The wrapper exists so the JSON shape matches
/// (`{"object": "list", "data": [...]}`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchObjectErrors {
    pub object: &'static str,
    pub data: Vec<BatchInputError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchInputError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub param: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

/// Internal job row. One per submitted batch. Persisted to SQLite.
///
/// `upstream_id` is what the provider knows the job as; the gateway
/// always answers clients with `id` (gateway-issued). Mapping the two
/// in one row keeps the lookup O(1) in either direction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchJob {
    pub id: String,
    pub upstream_id: Option<String>,
    pub provider: String,
    pub api_key_id: String,
    pub endpoint: BatchEndpoint,
    pub completion_window: CompletionWindow,
    pub input_file_id: String,
    pub output_file_id: Option<String>,
    pub error_file_id: Option<String>,
    pub status: BatchStatus,
    pub request_counts: RequestCounts,
    pub metadata: Option<BTreeMap<String, String>>,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    pub in_progress_at: Option<SystemTime>,
    pub finalizing_at: Option<SystemTime>,
    pub completed_at: Option<SystemTime>,
    pub failed_at: Option<SystemTime>,
    pub cancelling_at: Option<SystemTime>,
    pub cancelled_at: Option<SystemTime>,
    pub expired_at: Option<SystemTime>,
    pub expires_at: SystemTime,
    pub errors: Vec<BatchInputError>,
}

impl BatchJob {
    /// Generate a gateway-issued id. Distinct from OpenAI's
    /// `batch_<32-hex>` shape so a gateway id is recognisable in logs.
    pub fn new_id() -> String {
        format!("llmrails-batch-{}", uuid::Uuid::new_v4().simple())
    }

    /// Render the job as the public OpenAI `Batch` object.
    pub fn to_object(&self) -> BatchObject {
        BatchObject {
            id: self.id.clone(),
            object: "batch",
            endpoint: self.endpoint.as_wire().to_string(),
            errors: if self.errors.is_empty() {
                None
            } else {
                Some(BatchObjectErrors {
                    object: "list",
                    data: self.errors.clone(),
                })
            },
            input_file_id: self.input_file_id.clone(),
            completion_window: self.completion_window.0.clone(),
            status: self.status,
            output_file_id: self.output_file_id.clone(),
            error_file_id: self.error_file_id.clone(),
            created_at: unix(self.created_at),
            in_progress_at: self.in_progress_at.map(unix),
            expires_at: unix(self.expires_at),
            finalizing_at: self.finalizing_at.map(unix),
            completed_at: self.completed_at.map(unix),
            failed_at: self.failed_at.map(unix),
            expired_at: self.expired_at.map(unix),
            cancelling_at: self.cancelling_at.map(unix),
            cancelled_at: self.cancelled_at.map(unix),
            request_counts: self.request_counts.clone(),
            metadata: self.metadata.clone(),
        }
    }

    /// Apply a status transition. Returns `Err(InvalidTransition)` if
    /// the source state forbids it. On success the side-effect
    /// timestamps (`in_progress_at`, `completed_at`, ...) are updated
    /// in lockstep with the status so the public object stays internally
    /// consistent.
    pub fn transition(
        &mut self,
        next: BatchStatus,
        at: SystemTime,
    ) -> Result<(), InvalidTransition> {
        if !self.status.can_transition_to(next) {
            return Err(InvalidTransition {
                from: self.status,
                to: next,
            });
        }
        self.status = next;
        self.updated_at = at;
        match next {
            BatchStatus::Validating => {}
            BatchStatus::InProgress => self.in_progress_at = Some(at),
            BatchStatus::Finalizing => self.finalizing_at = Some(at),
            BatchStatus::Completed => self.completed_at = Some(at),
            BatchStatus::Failed => self.failed_at = Some(at),
            BatchStatus::Cancelling => self.cancelling_at = Some(at),
            BatchStatus::Cancelled => self.cancelled_at = Some(at),
            BatchStatus::Expired => self.expired_at = Some(at),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("illegal batch status transition: {from:?} -> {to:?}")]
pub struct InvalidTransition {
    pub from: BatchStatus,
    pub to: BatchStatus,
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_states_absorb() {
        for terminal in [
            BatchStatus::Completed,
            BatchStatus::Failed,
            BatchStatus::Cancelled,
            BatchStatus::Expired,
        ] {
            assert!(terminal.is_terminal());
            // Self-loop is the one allowed transition (idempotent set).
            assert!(terminal.can_transition_to(terminal));
            for next in [
                BatchStatus::Validating,
                BatchStatus::InProgress,
                BatchStatus::Finalizing,
                BatchStatus::Cancelling,
            ] {
                assert!(
                    !terminal.can_transition_to(next),
                    "{terminal:?} must not transition to {next:?}",
                );
            }
        }
    }

    #[test]
    fn happy_path_validating_to_completed() {
        let mut job = sample_job();
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        job.transition(BatchStatus::InProgress, now).unwrap();
        assert_eq!(job.in_progress_at, Some(now));
        job.transition(BatchStatus::Finalizing, now).unwrap();
        assert_eq!(job.finalizing_at, Some(now));
        job.transition(BatchStatus::Completed, now).unwrap();
        assert_eq!(job.completed_at, Some(now));
        assert!(job.status.is_terminal());
    }

    #[test]
    fn cancel_path() {
        let mut job = sample_job();
        let now = SystemTime::UNIX_EPOCH;
        job.transition(BatchStatus::InProgress, now).unwrap();
        job.transition(BatchStatus::Cancelling, now).unwrap();
        assert_eq!(job.cancelling_at, Some(now));
        job.transition(BatchStatus::Cancelled, now).unwrap();
        assert_eq!(job.cancelled_at, Some(now));
        assert!(job.status.is_terminal());
    }

    #[test]
    fn cancelling_completed_race_resolves_to_completed() {
        // Provider may finish the job between our cancel call and
        // their ack. Allow Cancelling -> Completed so the row reflects
        // reality.
        let mut job = sample_job();
        let now = SystemTime::UNIX_EPOCH;
        job.transition(BatchStatus::InProgress, now).unwrap();
        job.transition(BatchStatus::Cancelling, now).unwrap();
        job.transition(BatchStatus::Completed, now).unwrap();
        assert_eq!(job.status, BatchStatus::Completed);
    }

    #[test]
    fn invalid_transition_returns_error() {
        let mut job = sample_job();
        let now = SystemTime::UNIX_EPOCH;
        // Cannot skip directly from Validating to Completed.
        let err = job.transition(BatchStatus::Completed, now).unwrap_err();
        assert_eq!(err.from, BatchStatus::Validating);
        assert_eq!(err.to, BatchStatus::Completed);
        // State must be unchanged after a rejected transition.
        assert_eq!(job.status, BatchStatus::Validating);
    }

    #[test]
    fn batch_endpoint_unknown_round_trips() {
        let raw = serde_json::json!("/v1/audio/transcriptions");
        let parsed: BatchEndpoint = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(
            parsed,
            BatchEndpoint::Other("/v1/audio/transcriptions".into())
        );
        assert_eq!(parsed.as_wire(), "/v1/audio/transcriptions");
    }

    #[test]
    fn batch_endpoint_known_round_trips() {
        let raw = serde_json::json!("/v1/chat/completions");
        let parsed: BatchEndpoint = serde_json::from_value(raw).unwrap();
        assert_eq!(parsed, BatchEndpoint::ChatCompletions);
    }

    #[test]
    fn to_object_renders_openai_shape() {
        let job = sample_job();
        let obj = job.to_object();
        assert_eq!(obj.id, job.id);
        assert_eq!(obj.object, "batch");
        assert_eq!(obj.endpoint, "/v1/chat/completions");
        assert_eq!(obj.status, BatchStatus::Validating);
        assert_eq!(obj.input_file_id, job.input_file_id);
        // No errors -> field is absent in the wire form.
        assert!(obj.errors.is_none());
    }

    fn sample_job() -> BatchJob {
        let now = SystemTime::UNIX_EPOCH;
        BatchJob {
            id: BatchJob::new_id(),
            upstream_id: None,
            provider: "openai".into(),
            api_key_id: "key-1".into(),
            endpoint: BatchEndpoint::ChatCompletions,
            completion_window: CompletionWindow::default(),
            input_file_id: "file-abc".into(),
            output_file_id: None,
            error_file_id: None,
            status: BatchStatus::Validating,
            request_counts: RequestCounts::default(),
            metadata: None,
            created_at: now,
            updated_at: now,
            in_progress_at: None,
            finalizing_at: None,
            completed_at: None,
            failed_at: None,
            cancelling_at: None,
            cancelled_at: None,
            expired_at: None,
            expires_at: now + std::time::Duration::from_secs(86_400),
            errors: Vec::new(),
        }
    }
}
