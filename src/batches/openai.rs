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

    // End-to-end integration: spin up an in-process mock that
    // imitates OpenAI's batch + files surface, point an
    // `OpenAiBatchAdapter` at it, and exercise the full
    // upload → submit → poll → cancel sequence. Verifies the
    // adapter's HTTP request/response shape against a real-world
    // OpenAI-compatible server contract rather than just the JSON
    // parsing helpers.
    mod e2e {
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicU32, Ordering},
        };

        use axum::{
            Json, Router,
            extract::Path as AxumPath,
            http::HeaderMap,
            routing::{get, post},
        };
        use http::HeaderValue;
        use llmrails_core::{
            gateway::Gateway, provider_instance::ProviderAuth, providers::default_provider_registry,
        };
        use reqwest::Url;
        use serde_json::json;
        use tokio::{net::TcpListener, task::JoinHandle};

        use super::*;
        use crate::batches::types::{BatchEndpoint, CompletionWindow, RequestCounts};

        struct MockState {
            uploaded_filename: Mutex<Option<String>>,
            uploaded_bytes: Mutex<Option<Vec<u8>>>,
            seen_auth: Mutex<Option<String>>,
            batch_submitted: Mutex<Option<serde_json::Value>>,
            poll_calls: AtomicU32,
        }

        impl MockState {
            fn new() -> Arc<Self> {
                Arc::new(Self {
                    uploaded_filename: Mutex::new(None),
                    uploaded_bytes: Mutex::new(None),
                    seen_auth: Mutex::new(None),
                    batch_submitted: Mutex::new(None),
                    poll_calls: AtomicU32::new(0),
                })
            }
        }

        async fn spawn_mock_openai() -> (Url, JoinHandle<()>, Arc<MockState>) {
            let state = MockState::new();
            let s1 = state.clone();
            let s2 = state.clone();
            let s3 = state.clone();
            let s4 = state.clone();
            let router = Router::new()
                .route(
                    "/v1/files",
                    post(move |headers: HeaderMap, mut multipart: axum::extract::Multipart| {
                        let st = s1.clone();
                        async move {
                            if let Some(v) = headers.get("authorization") {
                                *st.seen_auth.lock().unwrap() =
                                    v.to_str().ok().map(|s| s.to_string());
                            }
                            while let Some(field) = multipart.next_field().await.unwrap() {
                                if field.name() == Some("file") {
                                    *st.uploaded_filename.lock().unwrap() =
                                        field.file_name().map(|s| s.to_string());
                                    *st.uploaded_bytes.lock().unwrap() =
                                        Some(field.bytes().await.unwrap().to_vec());
                                } else {
                                    let _ = field.bytes().await;
                                }
                            }
                            Json(json!({
                                "id": "file-upstream-abc",
                                "object": "file",
                                "purpose": "batch",
                                "filename": "input.jsonl",
                                "bytes": 0,
                                "created_at": 0,
                                "status": "processed"
                            }))
                        }
                    }),
                )
                .route(
                    "/v1/batches",
                    post(move |Json(body): Json<serde_json::Value>| {
                        let st = s2.clone();
                        async move {
                            *st.batch_submitted.lock().unwrap() = Some(body);
                            Json(json!({
                                "id": "batch_xyz",
                                "object": "batch",
                                "endpoint": "/v1/chat/completions",
                                "status": "validating",
                                "input_file_id": "file-upstream-abc",
                                "completion_window": "24h",
                                "created_at": 0,
                                "expires_at": 0,
                                "request_counts": { "total": 2, "completed": 0, "failed": 0 }
                            }))
                        }
                    }),
                )
                .route(
                    "/v1/batches/{id}",
                    get(move |AxumPath(_id): AxumPath<String>| {
                        let st = s3.clone();
                        async move {
                            let n = st.poll_calls.fetch_add(1, Ordering::SeqCst);
                            // First poll: in_progress. Second: completed.
                            let (status, output) = if n == 0 {
                                ("in_progress", None)
                            } else {
                                ("completed", Some("file-upstream-out"))
                            };
                            let mut resp = json!({
                                "id": "batch_xyz",
                                "object": "batch",
                                "endpoint": "/v1/chat/completions",
                                "status": status,
                                "input_file_id": "file-upstream-abc",
                                "completion_window": "24h",
                                "created_at": 0,
                                "expires_at": 0,
                                "request_counts": { "total": 2, "completed": if n == 0 { 0 } else { 2 }, "failed": 0 }
                            });
                            if let Some(out) = output {
                                resp.as_object_mut()
                                    .unwrap()
                                    .insert("output_file_id".into(), json!(out));
                            }
                            Json(resp)
                        }
                    }),
                )
                .route(
                    "/v1/batches/{id}/cancel",
                    post(move |AxumPath(_id): AxumPath<String>| {
                        let _ = s4.clone();
                        async move {
                            Json(json!({
                                "id": "batch_xyz",
                                "object": "batch",
                                "endpoint": "/v1/chat/completions",
                                "status": "cancelling",
                                "input_file_id": "file-upstream-abc",
                                "completion_window": "24h",
                                "created_at": 0,
                                "expires_at": 0,
                                "request_counts": { "total": 2, "completed": 0, "failed": 0 }
                            }))
                        }
                    }),
                );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap();
            });
            let base = Url::parse(&format!("http://{addr}")).unwrap();
            (base, server, state)
        }

        fn build_gateway_and_instance(
            base_url: Url,
        ) -> (
            Arc<Gateway>,
            llmrails_core::provider_instance::ProviderInstance,
        ) {
            let gateway = Arc::new(Gateway::new(
                default_provider_registry().expect("default provider registry"),
            ));
            let def = gateway
                .registry()
                .get("openai")
                .expect("openai provider registered")
                .clone();
            let instance = llmrails_core::provider_instance::ProviderInstance {
                def,
                auth: ProviderAuth::ApiKey("sk-test".into()),
                base_url_override: Some(base_url),
                custom_headers: HeaderMap::new(),
            };
            (gateway, instance)
        }

        fn sample_job(input_file_id: &str) -> BatchJob {
            let now = std::time::SystemTime::UNIX_EPOCH;
            BatchJob {
                id: "llmrails-batch-test".into(),
                upstream_id: None,
                provider: "openai".into(),
                api_key_id: "key-1".into(),
                endpoint: BatchEndpoint::ChatCompletions,
                completion_window: CompletionWindow::default(),
                input_file_id: input_file_id.into(),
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

        #[tokio::test]
        async fn end_to_end_openai_upload_submit_poll_cancel() {
            let (base_url, server, mock_state) = spawn_mock_openai().await;
            let (gateway, instance) = build_gateway_and_instance(base_url);
            let adapter = OpenAiBatchAdapter::new(gateway, instance);

            // 1. Upload — bridges gateway-managed bytes to upstream.
            let upstream_file_id = adapter
                .upload_input_file(
                    "input.jsonl",
                    bytes::Bytes::from_static(b"{\"custom_id\":\"a\"}\n"),
                )
                .await
                .expect("upload succeeds");
            assert_eq!(upstream_file_id, "file-upstream-abc");
            // Verify the mock saw the right shape.
            assert_eq!(
                mock_state.uploaded_filename.lock().unwrap().clone(),
                Some("input.jsonl".to_string())
            );
            assert_eq!(
                mock_state.uploaded_bytes.lock().unwrap().clone(),
                Some(b"{\"custom_id\":\"a\"}\n".to_vec())
            );
            assert_eq!(
                mock_state.seen_auth.lock().unwrap().clone(),
                Some("Bearer sk-test".to_string())
            );

            // 2. Submit — uses the upstream file id.
            let mut job = sample_job(&upstream_file_id);
            let outcome = adapter.submit(&job).await.expect("submit succeeds");
            assert_eq!(outcome.upstream_id, "batch_xyz");
            assert_eq!(outcome.status, BatchStatus::Validating);
            assert_eq!(outcome.request_counts.total, 2);
            // The mock recorded the gateway's submit payload.
            let submitted = mock_state.batch_submitted.lock().unwrap().clone().unwrap();
            assert_eq!(submitted["input_file_id"], "file-upstream-abc");
            assert_eq!(submitted["endpoint"], "/v1/chat/completions");

            // 3. Poll — first call returns in_progress, second returns
            //    completed with output_file_id.
            job.upstream_id = Some(outcome.upstream_id);
            let p1 = adapter.poll(&job).await.unwrap();
            assert_eq!(p1.status, BatchStatus::InProgress);
            assert!(p1.output_file_id.is_none());
            let p2 = adapter.poll(&job).await.unwrap();
            assert_eq!(p2.status, BatchStatus::Completed);
            assert_eq!(p2.output_file_id.as_deref(), Some("file-upstream-out"));
            assert_eq!(p2.request_counts.completed, 2);

            // 4. Cancel — returns Ok.
            adapter.cancel(&job).await.expect("cancel succeeds");

            // Cleanup.
            server.abort();
            // Touch HeaderValue to keep the unused-import lint quiet.
            let _ = HeaderValue::from_static("ok");
        }
    }
}
