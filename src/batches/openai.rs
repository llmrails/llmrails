//! OpenAI batch adapter.
//!
//! Forwards each batch operation to the upstream's `/v1/batches/*`
//! endpoint through [`Gateway::passthrough_json`]. The wire shape is
//! 1:1 with our public surface (we *are* the OpenAI batch shape) so
//! this adapter is mostly a thin URL+method bookkeeping layer.

use std::sync::Arc;

use async_trait::async_trait;
use http::Method;
use llmrails_core::provider_instance::ProviderInstance;
use serde_json::Value;

use super::adapter::{BatchAdapter, BatchAdapterError, BatchResults, PollOutcome, SubmitOutcome};
use super::types::{BatchInputError, BatchJob, BatchStatus, RequestCounts};
use crate::gateway::Gateway;

pub struct OpenAiBatchAdapter {
    gateway: Arc<Gateway>,
    instance: ProviderInstance,
}

impl OpenAiBatchAdapter {
    pub fn new(gateway: Arc<Gateway>, instance: ProviderInstance) -> Self {
        Self { gateway, instance }
    }

    /// Upload a JSONL blob to the upstream's `/v1/files` endpoint
    /// with `purpose=batch`. Used by the batches handler to bridge
    /// gateway-managed file ids into upstream-managed ones before
    /// submitting the batch.
    ///
    /// Returns the upstream-issued file id (`file-...`). The shape
    /// matches OpenAI's documented response; we only need the `id`
    /// field, the rest is upstream-bookkeeping.
    pub async fn upload_input_file(
        &self,
        filename: &str,
        bytes: bytes::Bytes,
    ) -> Result<String, BatchAdapterError> {
        let (status, value) = self
            .gateway
            .passthrough_multipart_file(
                &self.instance,
                "/v1/files",
                "file",
                filename,
                "application/jsonl",
                bytes,
                &[("purpose", "batch")],
            )
            .await
            .map_err(|e| BatchAdapterError::Transient(e.to_string()))?;
        if !status.is_success() {
            // 4xx is hard (caller error), 5xx is transient — same
            // bucketing as the rest of the adapter.
            return Err(if status.is_server_error() {
                BatchAdapterError::Transient(format!("file upload {status}: {value}"))
            } else {
                BatchAdapterError::Hard(format!("file upload {status}: {value}"))
            });
        }
        value
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                BatchAdapterError::Hard(format!("file upload: upstream omitted id: {value}"))
            })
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
                "upstream {} returned {status}: {value}",
                self.instance.def.name()
            )))
        } else {
            Err(BatchAdapterError::Hard(format!(
                "upstream {} returned {status}: {value}",
                self.instance.def.name()
            )))
        }
    }
}

#[async_trait]
impl BatchAdapter for OpenAiBatchAdapter {
    async fn submit(&self, job: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError> {
        let body = serde_json::json!({
            "input_file_id": job.input_file_id,
            "endpoint": job.endpoint.as_wire(),
            "completion_window": job.completion_window.0,
            "metadata": job.metadata,
        });
        let value = self.call(Method::POST, "/v1/batches", Some(&body)).await?;
        parse_outcome(&value)
    }

    async fn poll(&self, job: &BatchJob) -> Result<PollOutcome, BatchAdapterError> {
        let upstream_id = job
            .upstream_id
            .as_deref()
            .ok_or_else(|| BatchAdapterError::Hard("poll: missing upstream_id".into()))?;
        let value = self
            .call(Method::GET, &format!("/v1/batches/{upstream_id}"), None)
            .await?;
        parse_poll(&value)
    }

    async fn cancel(&self, job: &BatchJob) -> Result<(), BatchAdapterError> {
        let upstream_id = job
            .upstream_id
            .as_deref()
            .ok_or_else(|| BatchAdapterError::Hard("cancel: missing upstream_id".into()))?;
        let _ = self
            .call(
                Method::POST,
                &format!("/v1/batches/{upstream_id}/cancel"),
                None,
            )
            .await?;
        Ok(())
    }

    async fn fetch_results(&self, _job: &BatchJob) -> Result<BatchResults, BatchAdapterError> {
        // For OpenAI the output/error file ids are already on the
        // poll response and the runtime can dereference them through
        // /v1/files. We don't implement an inline fetch here — the
        // runtime falls back to file-based delivery.
        Err(BatchAdapterError::Unsupported)
    }
}

fn parse_outcome(value: &Value) -> Result<SubmitOutcome, BatchAdapterError> {
    let upstream_id = value
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| BatchAdapterError::Hard(format!("submit: missing id in {value}")))?
        .to_string();
    let status = parse_status(value.get("status"))?;
    let request_counts = parse_counts(value.get("request_counts"));
    let errors = parse_errors(value.get("errors"));
    Ok(SubmitOutcome {
        upstream_id,
        status,
        errors,
        request_counts,
    })
}

fn parse_poll(value: &Value) -> Result<PollOutcome, BatchAdapterError> {
    let status = parse_status(value.get("status"))?;
    let request_counts = parse_counts(value.get("request_counts"));
    let output_file_id = value
        .get("output_file_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let error_file_id = value
        .get("error_file_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(PollOutcome {
        status,
        request_counts,
        output_file_id,
        error_file_id,
    })
}

fn parse_status(value: Option<&Value>) -> Result<BatchStatus, BatchAdapterError> {
    let s = value
        .and_then(Value::as_str)
        .ok_or_else(|| BatchAdapterError::Hard("missing status in upstream response".into()))?;
    serde_json::from_value(Value::String(s.to_string()))
        .map_err(|e| BatchAdapterError::Hard(format!("unknown batch status {s}: {e}")))
}

fn parse_counts(value: Option<&Value>) -> RequestCounts {
    let v = match value {
        Some(v) => v,
        None => return RequestCounts::default(),
    };
    RequestCounts {
        total: v.get("total").and_then(Value::as_u64).unwrap_or(0),
        completed: v.get("completed").and_then(Value::as_u64).unwrap_or(0),
        failed: v.get("failed").and_then(Value::as_u64).unwrap_or(0),
    }
}

fn parse_errors(value: Option<&Value>) -> Vec<BatchInputError> {
    let data = value
        .and_then(|v| v.get("data"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    data.into_iter()
        .filter_map(|v| {
            Some(BatchInputError {
                code: v.get("code").and_then(Value::as_str)?.to_string(),
                message: v.get("message").and_then(Value::as_str)?.to_string(),
                param: v.get("param").and_then(Value::as_str).map(str::to_string),
                line: v.get("line").and_then(Value::as_u64),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_submit_response_with_all_fields() {
        let v = serde_json::json!({
            "id": "batch_abc",
            "status": "validating",
            "request_counts": { "total": 10, "completed": 0, "failed": 0 },
            "errors": null,
        });
        let outcome = parse_outcome(&v).unwrap();
        assert_eq!(outcome.upstream_id, "batch_abc");
        assert_eq!(outcome.status, BatchStatus::Validating);
        assert_eq!(outcome.request_counts.total, 10);
        assert!(outcome.errors.is_empty());
    }

    #[test]
    fn parse_submit_response_missing_id_is_hard_error() {
        let v = serde_json::json!({ "status": "validating" });
        match parse_outcome(&v) {
            Err(BatchAdapterError::Hard(msg)) => assert!(msg.contains("missing id")),
            other => panic!("expected Hard, got {other:?}"),
        }
    }

    #[test]
    fn parse_submit_response_with_errors_array() {
        let v = serde_json::json!({
            "id": "batch_x",
            "status": "failed",
            "errors": {
                "object": "list",
                "data": [
                    { "code": "invalid_request", "message": "missing model", "line": 3 }
                ]
            }
        });
        let outcome = parse_outcome(&v).unwrap();
        assert_eq!(outcome.status, BatchStatus::Failed);
        assert_eq!(outcome.errors.len(), 1);
        assert_eq!(outcome.errors[0].code, "invalid_request");
        assert_eq!(outcome.errors[0].line, Some(3));
    }

    #[test]
    fn parse_poll_response_populates_file_ids() {
        let v = serde_json::json!({
            "status": "completed",
            "request_counts": { "total": 5, "completed": 5, "failed": 0 },
            "output_file_id": "file-out",
            "error_file_id": null
        });
        let outcome = parse_poll(&v).unwrap();
        assert_eq!(outcome.status, BatchStatus::Completed);
        assert_eq!(outcome.output_file_id.as_deref(), Some("file-out"));
        assert!(outcome.error_file_id.is_none());
        assert_eq!(outcome.request_counts.total, 5);
    }
}
