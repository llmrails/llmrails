//! Anthropic Message Batches adapter.
//!
//! Anthropic's batch surface differs from OpenAI's in two important
//! ways:
//!
//! 1. **Inline submission** — there's no separate `/v1/files` upload.
//!    Instead the batch is submitted with `{ requests: [{custom_id,
//!    params}, ...] }` inline. We translate the gateway's JSONL input
//!    file (the OpenAI Batch input format) into that shape on the
//!    submit path.
//!
//! 2. **Different status enum** — Anthropic exposes a single
//!    `processing_status` field (`in_progress` / `canceling` /
//!    `ended`) plus a `request_counts` breakdown
//!    (`processing/succeeded/errored/canceled/expired`). We translate
//!    that into the gateway's OpenAI-compatible `BatchStatus`.
//!
//! Results are fetched from `/v1/messages/batches/{id}/results` as a
//! JSONL stream. The runtime treats this as a Phase-3b follow-up —
//! today the poller observes the terminal state and surfaces it; the
//! gateway-side output-file materialisation is a separate sub-task.
//!
//! Phase 3 in-scope:
//! * `submit` — translates JSONL bytes → Anthropic `requests` array.
//! * `poll` — maps `processing_status` + history fields to BatchStatus.
//! * `cancel` — POSTs the cancel endpoint.
//!
//! Phase 3b (deferred): output-file materialisation via the
//! `results_url` field. Until then, terminal jobs surface
//! `request_counts` accurately but `output_file_id` stays `None`.

use std::sync::Arc;

use async_trait::async_trait;
use http::Method;
use llmrails_core::provider_instance::ProviderInstance;
use serde_json::Value;

use super::adapter::{
    BatchAdapter, BatchAdapterError, BatchResultLine, BatchResults, PollOutcome, SubmitOutcome,
};
use super::types::{BatchInputError, BatchJob, BatchStatus, RequestCounts};
use crate::gateway::Gateway;

pub struct AnthropicMessageBatchesAdapter {
    gateway: Arc<Gateway>,
    instance: ProviderInstance,
    /// Optional bytes for the gateway-managed input file. The handler
    /// passes these in on construction when bridging an
    /// `input_file_id` — submit then parses them into the Anthropic
    /// `requests` shape. When `None`, submit reports a clear error:
    /// Anthropic doesn't expose a separate file API we can fall
    /// back to.
    input_bytes: Option<bytes::Bytes>,
}

impl AnthropicMessageBatchesAdapter {
    pub fn new(gateway: Arc<Gateway>, instance: ProviderInstance) -> Self {
        Self {
            gateway,
            instance,
            input_bytes: None,
        }
    }

    /// Attach the bytes of the input JSONL file. Required before
    /// `submit` is called; without it the adapter rejects submission
    /// with a clear error.
    pub fn with_input_bytes(mut self, bytes: bytes::Bytes) -> Self {
        self.input_bytes = Some(bytes);
        self
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, BatchAdapterError> {
        let (status, value) = self
            .gateway
            .passthrough_json(&self.instance, method, path, body)
            .await
            .map_err(|e| BatchAdapterError::Transient(e.to_string()))?;
        if status.is_success() {
            Ok(value)
        } else if status.is_server_error() {
            Err(BatchAdapterError::Transient(format!(
                "anthropic {status}: {value}"
            )))
        } else {
            Err(BatchAdapterError::Hard(format!(
                "anthropic {status}: {value}"
            )))
        }
    }
}

#[async_trait]
impl BatchAdapter for AnthropicMessageBatchesAdapter {
    async fn submit(&self, _job: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError> {
        let bytes = self.input_bytes.as_ref().ok_or_else(|| {
            BatchAdapterError::Hard(
                "anthropic batches require an inline input; \
                 supply a gateway-managed input_file_id and the handler will read the bytes"
                    .into(),
            )
        })?;
        let requests = parse_jsonl_to_anthropic_requests(bytes)?;
        let total = requests.len() as u64;
        let body = serde_json::json!({ "requests": requests });
        let value = self
            .call(Method::POST, "/v1/messages/batches", Some(&body))
            .await?;
        let upstream_id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BatchAdapterError::Hard(format!("anthropic submit: missing id in {value}"))
            })?
            .to_string();
        let status = anthropic_status_from_value(&value);
        Ok(SubmitOutcome {
            upstream_id,
            status,
            errors: Vec::new(),
            request_counts: RequestCounts {
                total,
                completed: 0,
                failed: 0,
            },
        })
    }

    async fn poll(&self, job: &BatchJob) -> Result<PollOutcome, BatchAdapterError> {
        let upstream_id = job
            .upstream_id
            .as_deref()
            .ok_or_else(|| BatchAdapterError::Hard("poll: missing upstream_id".into()))?;
        let value = self
            .call(
                Method::GET,
                &format!("/v1/messages/batches/{upstream_id}"),
                None,
            )
            .await?;
        Ok(PollOutcome {
            status: anthropic_status_from_value(&value),
            request_counts: anthropic_counts_from_value(&value),
            // Phase 3b deferred: parse `results_url` and materialise
            // into a gateway-managed output file. Until then we
            // surface no output_file_id; callers needing the
            // per-request results can fetch the `results_url` directly
            // from the upstream Anthropic response.
            output_file_id: None,
            error_file_id: None,
        })
    }

    async fn cancel(&self, job: &BatchJob) -> Result<(), BatchAdapterError> {
        let upstream_id = job
            .upstream_id
            .as_deref()
            .ok_or_else(|| BatchAdapterError::Hard("cancel: missing upstream_id".into()))?;
        let _ = self
            .call(
                Method::POST,
                &format!("/v1/messages/batches/{upstream_id}/cancel"),
                None,
            )
            .await?;
        Ok(())
    }

    async fn fetch_results(&self, job: &BatchJob) -> Result<BatchResults, BatchAdapterError> {
        // Anthropic publishes a `results_url` on the batch object
        // when processing ends. The convention is a same-host path
        // (`/v1/messages/batches/{id}/results`); we resolve the
        // batch first to read the URL, then fetch it as JSONL.
        let upstream_id = job
            .upstream_id
            .as_deref()
            .ok_or_else(|| BatchAdapterError::Hard("fetch_results: missing upstream_id".into()))?;
        let value = self
            .call(
                Method::GET,
                &format!("/v1/messages/batches/{upstream_id}"),
                None,
            )
            .await?;
        let results_url = value
            .get("results_url")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BatchAdapterError::Hard(format!(
                    "fetch_results: batch {upstream_id} has no results_url; \
                     job may not be terminal yet"
                ))
            })?;
        // Strip any scheme/host prefix to feed back into
        // passthrough_bytes which appends to the provider base url.
        // Defensive: real responses use a same-host absolute URL.
        let path = if let Some(rest) = results_url.split_once("://") {
            match rest.1.find('/') {
                Some(i) => &rest.1[i..],
                None => "/",
            }
        } else {
            results_url
        };
        let (status, bytes) = self
            .gateway
            .passthrough_bytes(&self.instance, Method::GET, path, None)
            .await
            .map_err(|e| BatchAdapterError::Transient(e.to_string()))?;
        if !status.is_success() {
            let msg = String::from_utf8_lossy(&bytes);
            return Err(if status.is_server_error() {
                BatchAdapterError::Transient(format!("anthropic results {status}: {msg}"))
            } else {
                BatchAdapterError::Hard(format!("anthropic results {status}: {msg}"))
            });
        }
        parse_anthropic_results_jsonl(&bytes)
    }
}

/// Parse Anthropic's `results_url` JSONL body.
///
/// Each line is `{"custom_id": ..., "result": {...}}` where `result`
/// is one of:
/// * `{"type": "succeeded", "message": {...}}` — folded into
///   [`BatchResultLine`] with the message body as the response.
/// * `{"type": "errored" | "canceled" | "expired", "error": {...}}` —
///   surfaced as a [`BatchInputError`] (Anthropic's "errored" carries
///   `{"type": "...", "error": {...}}`).
pub(crate) fn parse_anthropic_results_jsonl(
    bytes: &[u8],
) -> Result<BatchResults, BatchAdapterError> {
    let s = std::str::from_utf8(bytes)
        .map_err(|e| BatchAdapterError::Hard(format!("anthropic results not utf-8: {e}")))?;
    let mut out = BatchResults::default();
    for (line_no, line) in s.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = serde_json::from_str(trimmed).map_err(|e| {
            BatchAdapterError::Hard(format!(
                "anthropic results line {} not JSON: {e}",
                line_no + 1
            ))
        })?;
        let custom_id = parsed
            .get("custom_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let result = parsed.get("result");
        let kind = result
            .and_then(|r| r.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        match kind {
            "succeeded" => {
                let message = result
                    .and_then(|r| r.get("message"))
                    .cloned()
                    .unwrap_or(Value::Null);
                out.output.push(BatchResultLine {
                    custom_id,
                    response_status: 200,
                    response_body: message,
                    error: None,
                });
            }
            "errored" | "canceled" | "expired" => {
                let err_obj = result.and_then(|r| r.get("error"));
                let code = err_obj
                    .and_then(|e| e.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or(kind)
                    .to_string();
                let message = err_obj
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                out.errors.push(BatchInputError {
                    code,
                    message,
                    param: Some(custom_id),
                    line: Some((line_no + 1) as u64),
                });
            }
            _ => {
                // Unknown shape — fold into errors so we don't lose it.
                out.errors.push(BatchInputError {
                    code: "unknown_result_type".to_string(),
                    message: trimmed.to_string(),
                    param: Some(custom_id),
                    line: Some((line_no + 1) as u64),
                });
            }
        }
    }
    Ok(out)
}

/// Translate an Anthropic batch status payload into the gateway's
/// OpenAI-compatible `BatchStatus`. Pure function so tests can lock
/// in the mapping table without a runtime.
pub(crate) fn anthropic_status_from_value(value: &Value) -> BatchStatus {
    let processing_status = value
        .get("processing_status")
        .and_then(Value::as_str)
        .unwrap_or("in_progress");
    match processing_status {
        "in_progress" => BatchStatus::InProgress,
        "canceling" => BatchStatus::Cancelling,
        "ended" => {
            // Anthropic doesn't have a single terminal label —
            // we infer from the lifecycle timestamps. Cancel takes
            // precedence over expiry (operator-initiated state wins
            // over wall-clock).
            if value
                .get("cancel_initiated_at")
                .map(|v| !v.is_null())
                .unwrap_or(false)
            {
                BatchStatus::Cancelled
            } else if value
                .get("ended_at")
                .and_then(Value::as_str)
                .zip(value.get("expires_at").and_then(Value::as_str))
                .map(|(ended, expires)| ended >= expires)
                .unwrap_or(false)
            {
                BatchStatus::Expired
            } else {
                BatchStatus::Completed
            }
        }
        _ => BatchStatus::InProgress,
    }
}

/// Translate Anthropic's 5-bucket `request_counts` into the OpenAI
/// 3-bucket shape (total, completed, failed). `completed` maps to
/// `succeeded`; `failed` aggregates `errored + canceled + expired`
/// so the OpenAI-compatible "didn't succeed" count is accurate.
pub(crate) fn anthropic_counts_from_value(value: &Value) -> RequestCounts {
    let rc = value.get("request_counts");
    let n = |k: &str| -> u64 {
        rc.and_then(|v| v.get(k))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let processing = n("processing");
    let succeeded = n("succeeded");
    let errored = n("errored");
    let canceled = n("canceled");
    let expired = n("expired");
    RequestCounts {
        total: processing + succeeded + errored + canceled + expired,
        completed: succeeded,
        failed: errored + canceled + expired,
    }
}

/// Parse the gateway's JSONL input file into the Anthropic
/// `requests` array shape.
///
/// Accepts two line shapes (per the gateway's cross-format goal):
///
/// 1. **Anthropic native** — `{custom_id, params}` where `params` is
///    an AnthropicMessagesRequest. Passed through verbatim.
/// 2. **OpenAI batch** — `{custom_id, method, url, body}` where
///    `body` is treated opaquely. We forward `body` as `params` and
///    let the upstream reject if the shape doesn't match.
///    (Cross-shape translation — OpenAI ChatCompletion → Anthropic
///    Messages — is a Phase-3 follow-up; today we surface a clean
///    400 from Anthropic instead of double-transforming.)
pub(crate) fn parse_jsonl_to_anthropic_requests(
    bytes: &[u8],
) -> Result<Vec<Value>, BatchAdapterError> {
    let s = std::str::from_utf8(bytes)
        .map_err(|e| BatchAdapterError::Hard(format!("anthropic batch input is not utf-8: {e}")))?;
    let mut out = Vec::new();
    for (line_no, line) in s.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = serde_json::from_str(trimmed).map_err(|e| {
            BatchAdapterError::Hard(format!(
                "anthropic batch input line {} is not valid JSON: {e}",
                line_no + 1
            ))
        })?;
        let custom_id = parsed
            .get("custom_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BatchAdapterError::Hard(format!(
                    "anthropic batch input line {}: missing custom_id",
                    line_no + 1
                ))
            })?
            .to_string();
        let params = if let Some(p) = parsed.get("params") {
            p.clone()
        } else if let Some(b) = parsed.get("body") {
            b.clone()
        } else {
            return Err(BatchAdapterError::Hard(format!(
                "anthropic batch input line {}: missing params/body",
                line_no + 1
            )));
        };
        out.push(serde_json::json!({
            "custom_id": custom_id,
            "params": params,
        }));
    }
    if out.is_empty() {
        return Err(BatchAdapterError::Hard(
            "anthropic batch input is empty".into(),
        ));
    }
    Ok(out)
}

// `BatchInputError` is re-exported from this file even though we
// don't emit any today — the future cross-format translator will
// surface per-line translation failures using this type.
#[allow(dead_code)]
type _BatchInputErrorAlias = BatchInputError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_in_progress_when_processing() {
        let v = serde_json::json!({ "processing_status": "in_progress" });
        assert_eq!(anthropic_status_from_value(&v), BatchStatus::InProgress);
    }

    #[test]
    fn status_cancelling_when_canceling() {
        let v = serde_json::json!({ "processing_status": "canceling" });
        assert_eq!(anthropic_status_from_value(&v), BatchStatus::Cancelling);
    }

    #[test]
    fn status_completed_when_ended_without_cancel_or_expiry() {
        let v = serde_json::json!({
            "processing_status": "ended",
            "ended_at": "2026-01-01T00:00:00Z",
            "expires_at": "2026-01-02T00:00:00Z",
            "cancel_initiated_at": null,
        });
        assert_eq!(anthropic_status_from_value(&v), BatchStatus::Completed);
    }

    #[test]
    fn status_cancelled_takes_precedence_over_expiry() {
        // Operator cancel always wins over wall-clock expiry.
        let v = serde_json::json!({
            "processing_status": "ended",
            "cancel_initiated_at": "2026-01-01T00:00:00Z",
            "ended_at": "2026-01-03T00:00:00Z",
            "expires_at": "2026-01-02T00:00:00Z",
        });
        assert_eq!(anthropic_status_from_value(&v), BatchStatus::Cancelled);
    }

    #[test]
    fn status_expired_when_ended_at_meets_or_exceeds_expires_at() {
        let v = serde_json::json!({
            "processing_status": "ended",
            "ended_at": "2026-01-02T00:00:00Z",
            "expires_at": "2026-01-02T00:00:00Z",
            "cancel_initiated_at": null,
        });
        assert_eq!(anthropic_status_from_value(&v), BatchStatus::Expired);
    }

    #[test]
    fn status_default_in_progress_for_unknown_processing_status() {
        // Defensive: if Anthropic adds a new value we don't crash —
        // the next poll either resolves or fails cleanly.
        let v = serde_json::json!({ "processing_status": "what_is_this" });
        assert_eq!(anthropic_status_from_value(&v), BatchStatus::InProgress);
    }

    #[test]
    fn counts_aggregates_5_buckets_into_3() {
        let v = serde_json::json!({
            "request_counts": {
                "processing": 10,
                "succeeded": 50,
                "errored": 5,
                "canceled": 2,
                "expired": 3,
            }
        });
        let c = anthropic_counts_from_value(&v);
        assert_eq!(c.total, 70);
        assert_eq!(c.completed, 50);
        // failed = errored + canceled + expired
        assert_eq!(c.failed, 10);
    }

    #[test]
    fn counts_defaults_zero_when_missing() {
        let v = serde_json::json!({});
        let c = anthropic_counts_from_value(&v);
        assert_eq!(c.total, 0);
        assert_eq!(c.completed, 0);
        assert_eq!(c.failed, 0);
    }

    #[test]
    fn parse_jsonl_anthropic_native() {
        let input =
            b"{\"custom_id\":\"a\",\"params\":{\"model\":\"claude-3-sonnet\",\"messages\":[]}}\n";
        let requests = parse_jsonl_to_anthropic_requests(input).unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["custom_id"], "a");
        assert_eq!(requests[0]["params"]["model"], "claude-3-sonnet");
    }

    #[test]
    fn parse_jsonl_openai_batch_shape_falls_back_to_body() {
        let input =
            b"{\"custom_id\":\"b\",\"method\":\"POST\",\"url\":\"/v1/chat/completions\",\"body\":{\"model\":\"x\"}}\n";
        let requests = parse_jsonl_to_anthropic_requests(input).unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["params"]["model"], "x");
    }

    #[test]
    fn parse_jsonl_rejects_empty_input() {
        let err = parse_jsonl_to_anthropic_requests(b"").unwrap_err();
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn parse_jsonl_rejects_missing_custom_id() {
        let input = b"{\"params\":{}}\n";
        let err = parse_jsonl_to_anthropic_requests(input).unwrap_err();
        assert!(err.to_string().contains("missing custom_id"));
    }

    #[test]
    fn parse_jsonl_rejects_missing_params_and_body() {
        let input = b"{\"custom_id\":\"a\"}\n";
        let err = parse_jsonl_to_anthropic_requests(input).unwrap_err();
        assert!(err.to_string().contains("missing params"));
    }

    #[test]
    fn parse_jsonl_skips_blank_lines() {
        let input = b"{\"custom_id\":\"a\",\"params\":{}}\n\n{\"custom_id\":\"b\",\"params\":{}}\n";
        let requests = parse_jsonl_to_anthropic_requests(input).unwrap();
        assert_eq!(requests.len(), 2);
    }

    #[test]
    fn parse_jsonl_rejects_non_utf8() {
        let input: &[u8] = &[0xff, 0xfe, 0xfd];
        let err = parse_jsonl_to_anthropic_requests(input).unwrap_err();
        assert!(err.to_string().contains("not utf-8"));
    }

    #[test]
    fn parse_results_succeeded_lines() {
        let input = br#"{"custom_id":"a","result":{"type":"succeeded","message":{"content":[{"text":"hi"}]}}}
{"custom_id":"b","result":{"type":"succeeded","message":{"content":[{"text":"yo"}]}}}
"#;
        let r = parse_anthropic_results_jsonl(input).unwrap();
        assert_eq!(r.output.len(), 2);
        assert_eq!(r.errors.len(), 0);
        assert_eq!(r.output[0].custom_id, "a");
        assert_eq!(r.output[0].response_status, 200);
        assert_eq!(r.output[0].response_body["content"][0]["text"], "hi");
    }

    #[test]
    fn parse_results_errored_lines_collected_with_code() {
        let input = br#"{"custom_id":"a","result":{"type":"errored","error":{"type":"invalid_request","message":"bad"}}}
{"custom_id":"b","result":{"type":"succeeded","message":{}}}
"#;
        let r = parse_anthropic_results_jsonl(input).unwrap();
        assert_eq!(r.output.len(), 1);
        assert_eq!(r.errors.len(), 1);
        assert_eq!(r.errors[0].code, "invalid_request");
        assert_eq!(r.errors[0].message, "bad");
        assert_eq!(r.errors[0].param.as_deref(), Some("a"));
        assert_eq!(r.errors[0].line, Some(1));
    }

    #[test]
    fn parse_results_canceled_and_expired_are_errors() {
        let input = br#"{"custom_id":"a","result":{"type":"canceled"}}
{"custom_id":"b","result":{"type":"expired"}}
"#;
        let r = parse_anthropic_results_jsonl(input).unwrap();
        assert_eq!(r.output.len(), 0);
        assert_eq!(r.errors.len(), 2);
        // Code falls back to result.type when no nested error object.
        assert_eq!(r.errors[0].code, "canceled");
        assert_eq!(r.errors[1].code, "expired");
    }

    #[test]
    fn parse_results_unknown_kind_falls_into_errors() {
        // Defensive: a future result shape we haven't mapped lands
        // in errors so the caller doesn't silently lose the record.
        let input = br#"{"custom_id":"a","result":{"type":"future_kind"}}
"#;
        let r = parse_anthropic_results_jsonl(input).unwrap();
        assert_eq!(r.errors.len(), 1);
        assert_eq!(r.errors[0].code, "unknown_result_type");
    }

    #[test]
    fn parse_results_skips_blank_lines() {
        let input = br#"{"custom_id":"a","result":{"type":"succeeded","message":{}}}

{"custom_id":"b","result":{"type":"succeeded","message":{}}}
"#;
        let r = parse_anthropic_results_jsonl(input).unwrap();
        assert_eq!(r.output.len(), 2);
    }

    #[test]
    fn parse_results_rejects_malformed_line() {
        let err = parse_anthropic_results_jsonl(b"not json\n").unwrap_err();
        assert!(err.to_string().contains("not JSON"));
    }
}
