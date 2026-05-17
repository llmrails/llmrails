//! Bedrock `CreateModelInvocationJob` batch adapter.
//!
//! Bedrock's batch surface is shaped very differently from
//! OpenAI's and Anthropic's:
//!
//! 1. **S3-staged**, not inline. Every job references customer-owned
//!    S3 buckets — the gateway PUTs input JSONL to `s3_input_bucket`
//!    before calling `CreateModelInvocationJob`, and Bedrock writes
//!    per-record output JSONL into `s3_output_bucket`. The gateway
//!    fetches that back when the job terminates.
//!
//! 2. **Model-typed line format**. Each input line is
//!    `{"recordId": ..., "modelInput": <model-native body>}`; the
//!    gateway's `{custom_id, body}` shape is translated on submit.
//!    `recordId` mirrors `custom_id` 1:1.
//!
//! 3. **No upstream-managed input file**. The Anthropic adapter can
//!    accept inline `requests`; the OpenAI adapter passes the
//!    gateway's `file_id` through. Bedrock requires an S3 PUT, so
//!    submission always needs the file *bytes* available locally —
//!    the handler reads them from the `FileStore` and hands them in
//!    via [`with_input_bytes`].
//!
//! The adapter uses SigV4 directly (matching the Bedrock guardrail
//! pattern in [`crate::guardrails::bedrock`]) so the control-plane
//! and S3 calls don't depend on the larger AWS SDK runtime. Two
//! services are signed: `bedrock` for the control plane and `s3` for
//! object upload/download.
//!
//! Phase 4 scope (this file):
//! * `submit` — JSONL → S3 PUT → `POST /model-invocation-jobs`.
//! * `poll`   — `GET /model-invocation-jobs/{jobIdentifier}`.
//! * `cancel` — `POST /model-invocation-jobs/{jobIdentifier}/stop`.
//! * `fetch_results` — S3 GET on the output object.
//!
//! Deferred follow-ups (Phase 4b):
//! * Cross-format model translation (OpenAI ChatCompletion → Bedrock
//!   Converse-shaped `modelInput`). Today the gateway forwards the
//!   line's body verbatim into `modelInput` and lets Bedrock reject
//!   if the operator's input file isn't already model-native.
//! * `s3_role_arn` is wired into the `CreateModelInvocationJob`
//!   request as Bedrock's read/write principal; the gateway itself
//!   does not assume the role — operators provision the trust
//!   relationship out-of-band.

use std::time::SystemTime;

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_sigv4::{
    http_request::{SignableBody, SignableRequest, SigningSettings, sign},
    sign::v4,
};
use aws_smithy_runtime_api::client::identity::Identity;
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, header::CONTENT_TYPE};
use llmrails_core::provider_instance::{AwsStaticCredentials, ProviderInstance};
use llmrails_core::providers::bedrock::BedrockBatchConfig;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use reqwest::Url;
use serde_json::Value;

use super::adapter::{BatchAdapter, BatchAdapterError, BatchResults, PollOutcome, SubmitOutcome};
use super::types::{BatchInputError, BatchJob, BatchStatus, RequestCounts};

/// Path-segment safe set. Matches the guardrail file's set so behavior
/// is consistent across Bedrock signing sites.
const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'/');

const DEFAULT_INPUT_PREFIX: &str = "llmrails/batches/input/";
const DEFAULT_OUTPUT_PREFIX: &str = "llmrails/batches/output/";

pub struct BedrockBatchAdapter {
    creds: AwsStaticCredentials,
    config: BedrockBatchConfig,
    http: reqwest::Client,
    input_bytes: Option<Bytes>,
}

impl BedrockBatchAdapter {
    /// Construct from a [`ProviderInstance`] (carries SigV4 creds and
    /// the chat-runtime endpoint) and the per-provider
    /// [`BedrockBatchConfig`] read from the provider entry's
    /// `batch` field. Submission additionally requires
    /// [`with_input_bytes`]; poll/cancel/fetch don't.
    pub fn try_from_instance(
        instance: &ProviderInstance,
        config: BedrockBatchConfig,
    ) -> Result<Self, BatchAdapterError> {
        let creds = instance
            .auth
            .aws_static_credentials()
            .map_err(|e| BatchAdapterError::Hard(format!("bedrock batch: {e}")))?
            .clone();
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| {
                BatchAdapterError::Hard(format!("bedrock batch: build http client: {e}"))
            })?;
        Ok(Self {
            creds,
            config,
            http,
            input_bytes: None,
        })
    }

    pub fn with_input_bytes(mut self, bytes: Bytes) -> Self {
        self.input_bytes = Some(bytes);
        self
    }

    fn control_base(&self) -> String {
        self.config
            .control_endpoint
            .clone()
            .unwrap_or_else(|| format!("https://bedrock.{}.amazonaws.com", self.creds.region))
    }

    fn s3_url(&self, bucket: &str, key: &str) -> Result<Url, BatchAdapterError> {
        // Override form (tests): operator points at a path-style
        // endpoint that already encodes the bucket
        // (`http://localhost:9000/<bucket>`); we just append the key.
        // Default form: virtual-hosted-style host with the key as
        // the only path segment.
        let base = self.config.s3_endpoint.clone().unwrap_or_else(|| {
            format!("https://{bucket}.s3.{}.amazonaws.com", self.creds.region)
        });
        let url = format!(
            "{base}/{}",
            utf8_percent_encode(key, PATH_SEGMENT_ENCODE_SET)
        );
        Url::parse(&url)
            .map_err(|e| BatchAdapterError::Hard(format!("bedrock batch: bad s3 url: {e}")))
    }

    fn input_prefix(&self) -> &str {
        self.config
            .s3_input_prefix
            .as_deref()
            .unwrap_or(DEFAULT_INPUT_PREFIX)
    }

    fn output_prefix(&self) -> &str {
        self.config
            .s3_output_prefix
            .as_deref()
            .unwrap_or(DEFAULT_OUTPUT_PREFIX)
    }

    fn input_key(&self, job_id: &str) -> String {
        format!("{}{}.jsonl", self.input_prefix(), job_id)
    }

    fn output_prefix_key(&self, job_id: &str) -> String {
        format!("{}{}/", self.output_prefix(), job_id)
    }

    fn output_object_key(&self, job_id: &str, input_key: &str) -> String {
        // Bedrock writes one `<input-object-name>.out` per input
        // object under the configured prefix.
        let base = std::path::Path::new(input_key)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("input.jsonl");
        format!("{}{}/{}.out", self.output_prefix(), job_id, base)
    }

    async fn sigv4_send(
        &self,
        method: Method,
        url: &Url,
        body: Bytes,
        service: &str,
        extra_headers: HeaderMap,
    ) -> Result<(http::StatusCode, Bytes), BatchAdapterError> {
        let signed = self
            .sign_request(method.clone(), url, body.as_ref(), service, &extra_headers)
            .map_err(BatchAdapterError::Hard)?;
        let resp = self
            .http
            .request(method, signed.url)
            .headers(signed.headers)
            .body(body)
            .send()
            .await
            .map_err(|e| BatchAdapterError::Transient(format!("bedrock batch send: {e}")))?;
        let status = resp.status();
        let body = resp
            .bytes()
            .await
            .map_err(|e| BatchAdapterError::Transient(format!("bedrock batch read: {e}")))?;
        Ok((status, body))
    }

    fn sign_request(
        &self,
        method: Method,
        url: &Url,
        body: &[u8],
        service: &str,
        extra: &HeaderMap,
    ) -> Result<SignedRequest, String> {
        let mut headers = HeaderMap::new();
        for (n, v) in extra {
            headers.insert(n.clone(), v.clone());
        }
        if matches!(method, Method::POST | Method::PUT)
            && !headers.contains_key(CONTENT_TYPE)
            && service != "s3"
        {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        let header_pairs = headers
            .iter()
            .map(|(name, value)| {
                let v = value
                    .to_str()
                    .map_err(|e| format!("non-utf8 header {name}: {e}"))?;
                Ok::<_, String>((name.as_str().to_owned(), v.to_owned()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let identity: Identity = Credentials::new(
            self.creds.access_key_id.clone(),
            self.creds.secret_access_key.clone(),
            self.creds.session_token.clone(),
            None,
            "llmrails-bedrock-batch-static",
        )
        .into();
        let signing_params = v4::SigningParams::builder()
            .identity(&identity)
            .region(self.creds.region.as_str())
            .name(service)
            .time(SystemTime::now())
            .settings(SigningSettings::default())
            .build()
            .map_err(|e| e.to_string())?
            .into();
        let method_str = method.as_str().to_owned();
        let signable = SignableRequest::new(
            &method_str,
            url.as_str(),
            header_pairs.iter().map(|(n, v)| (n.as_str(), v.as_str())),
            SignableBody::Bytes(body),
        )
        .map_err(|e| e.to_string())?;
        let mut req_builder = Request::builder().method(method).uri(url.as_str());
        for (name, value) in &headers {
            req_builder = req_builder.header(name, value);
        }
        let mut req = req_builder.body(()).map_err(|e| e.to_string())?;
        let (instructions, _sig) = sign(signable, &signing_params)
            .map_err(|e| e.to_string())?
            .into_parts();
        instructions.apply_to_request_http1x(&mut req);
        Ok(SignedRequest {
            url: Url::parse(&req.uri().to_string()).map_err(|e| e.to_string())?,
            headers: req.headers().clone(),
        })
    }
}

struct SignedRequest {
    url: Url,
    headers: HeaderMap,
}

#[async_trait]
impl BatchAdapter for BedrockBatchAdapter {
    async fn submit(&self, job: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError> {
        let bytes = self.input_bytes.clone().ok_or_else(|| {
            BatchAdapterError::Hard(
                "bedrock batch: submit requires input_bytes; \
                 the handler must read the gateway-managed input file before construction"
                    .into(),
            )
        })?;
        let translated = translate_jsonl_to_bedrock(bytes.as_ref())?;
        let total = translated.line_count;

        // 1) S3 PUT the translated JSONL.
        let input_key = self.input_key(&job.id);
        let s3_url = self.s3_url(&self.config.s3_input_bucket, &input_key)?;
        let (status, body) = self
            .sigv4_send(
                Method::PUT,
                &s3_url,
                Bytes::from(translated.bytes),
                "s3",
                HeaderMap::new(),
            )
            .await?;
        if !status.is_success() {
            return Err(map_s3_error(status, &body, "input PUT"));
        }

        // 2) POST CreateModelInvocationJob.
        let job_body = serde_json::json!({
            "jobName": job.id,
            "roleArn": self.config.s3_role_arn,
            "modelId": self.config.model_id,
            "clientRequestToken": job.id,
            "inputDataConfig": {
                "s3InputDataConfig": {
                    "s3Uri": format!("s3://{}/{input_key}", self.config.s3_input_bucket),
                    "s3InputFormat": "JSONL",
                }
            },
            "outputDataConfig": {
                "s3OutputDataConfig": {
                    "s3Uri": format!(
                        "s3://{}/{}",
                        self.config.s3_output_bucket,
                        self.output_prefix_key(&job.id),
                    ),
                }
            },
        });
        let url = Url::parse(&format!("{}/model-invocation-jobs", self.control_base()))
            .map_err(|e| BatchAdapterError::Hard(format!("bedrock batch: bad control url: {e}")))?;
        let body_bytes = serde_json::to_vec(&job_body).map_err(|e| {
            BatchAdapterError::Hard(format!("bedrock batch: serialize submit body: {e}"))
        })?;
        let (status, resp_body) = self
            .sigv4_send(
                Method::POST,
                &url,
                Bytes::from(body_bytes),
                "bedrock",
                HeaderMap::new(),
            )
            .await?;
        if !status.is_success() {
            return Err(map_bedrock_error(status, &resp_body, "submit"));
        }
        let value: Value = serde_json::from_slice(&resp_body).map_err(|e| {
            BatchAdapterError::Hard(format!("bedrock batch: submit response not JSON: {e}"))
        })?;
        let job_arn = value
            .get("jobArn")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BatchAdapterError::Hard(format!(
                    "bedrock batch: submit response missing jobArn: {value}"
                ))
            })?
            .to_string();
        Ok(SubmitOutcome {
            upstream_id: job_arn,
            status: BatchStatus::InProgress,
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
            .ok_or_else(|| BatchAdapterError::Hard("bedrock poll: missing upstream_id".into()))?;
        let url = Url::parse(&format!(
            "{}/model-invocation-jobs/{}",
            self.control_base(),
            utf8_percent_encode(upstream_id, PATH_SEGMENT_ENCODE_SET)
        ))
        .map_err(|e| BatchAdapterError::Hard(format!("bedrock poll: bad url: {e}")))?;
        let (status, body) = self
            .sigv4_send(Method::GET, &url, Bytes::new(), "bedrock", HeaderMap::new())
            .await?;
        if !status.is_success() {
            return Err(map_bedrock_error(status, &body, "poll"));
        }
        let value: Value = serde_json::from_slice(&body).map_err(|e| {
            BatchAdapterError::Hard(format!("bedrock poll: response not JSON: {e}"))
        })?;
        Ok(PollOutcome {
            status: bedrock_status_from_value(&value),
            request_counts: job.request_counts.clone(),
            // Bedrock writes output as one file per input object
            // under the configured prefix; the runtime materialises
            // the gateway-issued output_file_id in `fetch_results`.
            // The poller doesn't surface it directly — that's
            // handled by the runtime once the job hits a terminal
            // state.
            output_file_id: None,
            error_file_id: None,
        })
    }

    async fn cancel(&self, job: &BatchJob) -> Result<(), BatchAdapterError> {
        let upstream_id = job
            .upstream_id
            .as_deref()
            .ok_or_else(|| BatchAdapterError::Hard("bedrock cancel: missing upstream_id".into()))?;
        let url = Url::parse(&format!(
            "{}/model-invocation-jobs/{}/stop",
            self.control_base(),
            utf8_percent_encode(upstream_id, PATH_SEGMENT_ENCODE_SET)
        ))
        .map_err(|e| BatchAdapterError::Hard(format!("bedrock cancel: bad url: {e}")))?;
        let (status, body) = self
            .sigv4_send(
                Method::POST,
                &url,
                Bytes::from_static(b"{}"),
                "bedrock",
                HeaderMap::new(),
            )
            .await?;
        if !status.is_success() {
            return Err(map_bedrock_error(status, &body, "cancel"));
        }
        Ok(())
    }

    async fn fetch_results(&self, job: &BatchJob) -> Result<BatchResults, BatchAdapterError> {
        // Bedrock emits one output object per input under the
        // configured output prefix. We derive the canonical name and
        // S3 GET it. If the operator has customised the prefix or the
        // S3 layout doesn't match the convention, this returns a
        // clear `Hard` error rather than silently swallowing a
        // mismatch.
        let input_key = self.input_key(&job.id);
        let output_key = self.output_object_key(&job.id, &input_key);
        let url = self.s3_url(&self.config.s3_output_bucket, &output_key)?;
        let (status, body) = self
            .sigv4_send(Method::GET, &url, Bytes::new(), "s3", HeaderMap::new())
            .await?;
        if !status.is_success() {
            return Err(map_s3_error(status, &body, "output GET"));
        }
        parse_bedrock_output_jsonl(body.as_ref())
    }
}

fn map_s3_error(status: http::StatusCode, body: &[u8], op: &str) -> BatchAdapterError {
    let msg = String::from_utf8_lossy(body);
    if status.is_server_error() {
        BatchAdapterError::Transient(format!("bedrock s3 {op} {status}: {msg}"))
    } else {
        BatchAdapterError::Hard(format!("bedrock s3 {op} {status}: {msg}"))
    }
}

fn map_bedrock_error(status: http::StatusCode, body: &[u8], op: &str) -> BatchAdapterError {
    let msg = String::from_utf8_lossy(body);
    if status.is_server_error() || status.as_u16() == 429 {
        BatchAdapterError::Transient(format!("bedrock {op} {status}: {msg}"))
    } else {
        BatchAdapterError::Hard(format!("bedrock {op} {status}: {msg}"))
    }
}

/// Map Bedrock's `status` string to the gateway's OpenAI-compatible
/// `BatchStatus`. Pure function so tests lock the table in without a
/// live AWS dependency.
///
/// Bedrock states observed in the wild:
/// `Submitted`, `Validating`, `Scheduled`, `InProgress`, `Stopping`,
/// `Stopped`, `Completed`, `PartiallyCompleted`, `Failed`, `Expired`.
pub(crate) fn bedrock_status_from_value(value: &Value) -> BatchStatus {
    match value.get("status").and_then(Value::as_str).unwrap_or("") {
        "Submitted" | "Validating" | "Scheduled" | "InProgress" => BatchStatus::InProgress,
        "Stopping" => BatchStatus::Cancelling,
        "Stopped" => BatchStatus::Cancelled,
        "Completed" | "PartiallyCompleted" => BatchStatus::Completed,
        "Failed" => BatchStatus::Failed,
        "Expired" => BatchStatus::Expired,
        _ => BatchStatus::InProgress,
    }
}

#[derive(Debug)]
pub(crate) struct TranslatedJsonl {
    pub bytes: Vec<u8>,
    pub line_count: u64,
}

/// Translate the gateway's batch JSONL into Bedrock's
/// `{recordId, modelInput}` shape.
///
/// Accepts three input shapes:
///
/// 1. Bedrock-native — `{recordId, modelInput}`. Passed through.
/// 2. Gateway/OpenAI — `{custom_id, method, url, body}`. `body`
///    becomes `modelInput`; `custom_id` becomes `recordId`.
/// 3. Anthropic-style — `{custom_id, params}`. `params` becomes
///    `modelInput`.
///
/// In every case `recordId` must be present (or derivable from
/// `custom_id`). Missing line shapes are surfaced as hard errors with
/// the line number — same contract as the Anthropic adapter so
/// per-format guardrails stay symmetric.
pub(crate) fn translate_jsonl_to_bedrock(
    bytes: &[u8],
) -> Result<TranslatedJsonl, BatchAdapterError> {
    let s = std::str::from_utf8(bytes)
        .map_err(|e| BatchAdapterError::Hard(format!("bedrock batch: input is not utf-8: {e}")))?;
    let mut out_buf: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut line_count: u64 = 0;
    for (line_no, line) in s.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = serde_json::from_str(trimmed).map_err(|e| {
            BatchAdapterError::Hard(format!(
                "bedrock batch: line {} is not valid JSON: {e}",
                line_no + 1
            ))
        })?;
        let (record_id, model_input) = if let (Some(rid), Some(mi)) = (
            parsed.get("recordId").and_then(Value::as_str),
            parsed.get("modelInput"),
        ) {
            (rid.to_string(), mi.clone())
        } else {
            let custom_id = parsed
                .get("custom_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    BatchAdapterError::Hard(format!(
                        "bedrock batch: line {}: missing recordId/custom_id",
                        line_no + 1
                    ))
                })?
                .to_string();
            let model_input = if let Some(p) = parsed.get("params") {
                p.clone()
            } else if let Some(b) = parsed.get("body") {
                b.clone()
            } else {
                return Err(BatchAdapterError::Hard(format!(
                    "bedrock batch: line {}: missing modelInput/params/body",
                    line_no + 1
                )));
            };
            (custom_id, model_input)
        };
        let translated = serde_json::json!({
            "recordId": record_id,
            "modelInput": model_input,
        });
        serde_json::to_writer(&mut out_buf, &translated).map_err(|e| {
            BatchAdapterError::Hard(format!(
                "bedrock batch: line {}: encode failed: {e}",
                line_no + 1
            ))
        })?;
        out_buf.push(b'\n');
        line_count += 1;
    }
    if line_count == 0 {
        return Err(BatchAdapterError::Hard(
            "bedrock batch: input is empty".into(),
        ));
    }
    Ok(TranslatedJsonl {
        bytes: out_buf,
        line_count,
    })
}

/// Parse Bedrock's per-record output JSONL.
///
/// Bedrock writes one line per input record:
/// `{"recordId": ..., "modelOutput": {...}, "error": {...}?}`.
/// Lines with `error` populate [`BatchResults::errors`]; lines with
/// `modelOutput` populate [`BatchResults::output`]. Malformed lines
/// are surfaced as a hard error with the line number so the operator
/// can locate the offending record in S3.
pub(crate) fn parse_bedrock_output_jsonl(bytes: &[u8]) -> Result<BatchResults, BatchAdapterError> {
    let s = std::str::from_utf8(bytes)
        .map_err(|e| BatchAdapterError::Hard(format!("bedrock batch: output not utf-8: {e}")))?;
    let mut results = BatchResults::default();
    for (line_no, line) in s.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = serde_json::from_str(trimmed).map_err(|e| {
            BatchAdapterError::Hard(format!(
                "bedrock batch: output line {} not JSON: {e}",
                line_no + 1
            ))
        })?;
        let record_id = parsed
            .get("recordId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(err) = parsed.get("error") {
            let code = err
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("bedrock_error")
                .to_string();
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            results.errors.push(BatchInputError {
                code,
                message,
                param: Some(record_id),
                line: Some((line_no + 1) as u64),
            });
            continue;
        }
        let model_output = parsed.get("modelOutput").cloned().unwrap_or(Value::Null);
        results.output.push(super::adapter::BatchResultLine {
            custom_id: record_id,
            response_status: 200,
            response_body: model_output,
            error: None,
        });
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_inflight_when_submitted_validating_scheduled_inprogress() {
        for s in ["Submitted", "Validating", "Scheduled", "InProgress"] {
            let v = json!({ "status": s });
            assert_eq!(
                bedrock_status_from_value(&v),
                BatchStatus::InProgress,
                "{s} should map to InProgress"
            );
        }
    }

    #[test]
    fn status_cancel_path_maps() {
        assert_eq!(
            bedrock_status_from_value(&json!({"status":"Stopping"})),
            BatchStatus::Cancelling
        );
        assert_eq!(
            bedrock_status_from_value(&json!({"status":"Stopped"})),
            BatchStatus::Cancelled
        );
    }

    #[test]
    fn status_terminal_maps() {
        assert_eq!(
            bedrock_status_from_value(&json!({"status":"Completed"})),
            BatchStatus::Completed
        );
        // PartiallyCompleted is still "we have outputs" — gateway
        // surfaces request_counts.failed > 0 separately so clients
        // see the breakdown.
        assert_eq!(
            bedrock_status_from_value(&json!({"status":"PartiallyCompleted"})),
            BatchStatus::Completed
        );
        assert_eq!(
            bedrock_status_from_value(&json!({"status":"Failed"})),
            BatchStatus::Failed
        );
        assert_eq!(
            bedrock_status_from_value(&json!({"status":"Expired"})),
            BatchStatus::Expired
        );
    }

    #[test]
    fn status_unknown_defaults_to_inprogress() {
        // Defensive: don't crash on a new AWS status we haven't
        // mapped yet; the next poll either resolves or fails cleanly.
        let v = json!({ "status": "WhatIsThis" });
        assert_eq!(bedrock_status_from_value(&v), BatchStatus::InProgress);
    }

    #[test]
    fn translate_jsonl_bedrock_native_passthrough() {
        let input = br#"{"recordId":"a","modelInput":{"messages":[]}}
"#;
        let t = translate_jsonl_to_bedrock(input).unwrap();
        assert_eq!(t.line_count, 1);
        let parsed: Value = serde_json::from_slice(&t.bytes[..t.bytes.len() - 1]).unwrap();
        assert_eq!(parsed["recordId"], "a");
        assert_eq!(
            parsed["modelInput"]["messages"].as_array().unwrap().len(),
            0
        );
    }

    #[test]
    fn translate_jsonl_openai_shape_uses_body() {
        let input =
            br#"{"custom_id":"b","method":"POST","url":"/v1/chat/completions","body":{"model":"x"}}
"#;
        let t = translate_jsonl_to_bedrock(input).unwrap();
        assert_eq!(t.line_count, 1);
        let parsed: Value = serde_json::from_slice(&t.bytes[..t.bytes.len() - 1]).unwrap();
        assert_eq!(parsed["recordId"], "b");
        assert_eq!(parsed["modelInput"]["model"], "x");
    }

    #[test]
    fn translate_jsonl_anthropic_shape_uses_params() {
        let input = br#"{"custom_id":"c","params":{"messages":[{"role":"user","content":"hi"}]}}
"#;
        let t = translate_jsonl_to_bedrock(input).unwrap();
        let parsed: Value = serde_json::from_slice(&t.bytes[..t.bytes.len() - 1]).unwrap();
        assert_eq!(parsed["recordId"], "c");
        assert_eq!(parsed["modelInput"]["messages"][0]["role"], "user");
    }

    #[test]
    fn translate_jsonl_rejects_empty_input() {
        let err = translate_jsonl_to_bedrock(b"").unwrap_err();
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn translate_jsonl_rejects_missing_record_id() {
        let input = br#"{"modelInput":{}}
"#;
        let err = translate_jsonl_to_bedrock(input).unwrap_err();
        assert!(err.to_string().contains("missing recordId"));
    }

    #[test]
    fn translate_jsonl_rejects_missing_body_and_params() {
        let input = br#"{"custom_id":"a"}
"#;
        let err = translate_jsonl_to_bedrock(input).unwrap_err();
        assert!(err.to_string().contains("missing modelInput"));
    }

    #[test]
    fn translate_jsonl_skips_blank_lines() {
        let input = br#"{"recordId":"a","modelInput":{}}

{"recordId":"b","modelInput":{}}
"#;
        let t = translate_jsonl_to_bedrock(input).unwrap();
        assert_eq!(t.line_count, 2);
    }

    #[test]
    fn translate_jsonl_rejects_non_utf8() {
        let input: &[u8] = &[0xff, 0xfe, 0xfd];
        let err = translate_jsonl_to_bedrock(input).unwrap_err();
        assert!(err.to_string().contains("not utf-8"));
    }

    #[test]
    fn parse_output_collects_success_lines() {
        let input = br#"{"recordId":"a","modelOutput":{"content":[{"text":"hi"}]}}
{"recordId":"b","modelOutput":{"content":[{"text":"yo"}]}}
"#;
        let r = parse_bedrock_output_jsonl(input).unwrap();
        assert_eq!(r.output.len(), 2);
        assert_eq!(r.errors.len(), 0);
        assert_eq!(r.output[0].custom_id, "a");
        assert_eq!(r.output[0].response_body["content"][0]["text"], "hi");
    }

    #[test]
    fn parse_output_collects_error_lines_with_record_id() {
        let input = br#"{"recordId":"a","error":{"code":"InternalServerError","message":"boom"}}
{"recordId":"b","modelOutput":{"x":1}}
"#;
        let r = parse_bedrock_output_jsonl(input).unwrap();
        assert_eq!(r.output.len(), 1);
        assert_eq!(r.errors.len(), 1);
        assert_eq!(r.errors[0].code, "InternalServerError");
        assert_eq!(r.errors[0].param.as_deref(), Some("a"));
        // Line number is 1-indexed so a fault report points at the
        // human-readable line in S3.
        assert_eq!(r.errors[0].line, Some(1));
    }

    #[test]
    fn parse_output_skips_blank_lines() {
        let input = br#"{"recordId":"a","modelOutput":{}}

{"recordId":"b","modelOutput":{}}
"#;
        let r = parse_bedrock_output_jsonl(input).unwrap();
        assert_eq!(r.output.len(), 2);
    }

    #[test]
    fn parse_output_rejects_malformed_line() {
        let input = b"not json\n";
        let err = parse_bedrock_output_jsonl(input).unwrap_err();
        assert!(err.to_string().contains("output line"));
    }

    #[test]
    fn s3_error_4xx_is_hard_5xx_is_transient() {
        let body = b"<Error/>";
        match map_s3_error(http::StatusCode::FORBIDDEN, body, "PUT") {
            BatchAdapterError::Hard(_) => {}
            _ => panic!("403 must be Hard"),
        }
        match map_s3_error(http::StatusCode::INTERNAL_SERVER_ERROR, body, "PUT") {
            BatchAdapterError::Transient(_) => {}
            _ => panic!("500 must be Transient"),
        }
    }

    #[test]
    fn bedrock_error_429_is_transient() {
        // AWS API throttling lands on the poller — bumping the
        // attempt counter (not failing the job) is the right move.
        let body = b"{\"message\":\"Rate exceeded\"}";
        match map_bedrock_error(http::StatusCode::TOO_MANY_REQUESTS, body, "poll") {
            BatchAdapterError::Transient(_) => {}
            _ => panic!("429 must be Transient"),
        }
    }

    #[test]
    fn input_key_uses_default_prefix() {
        let cfg = sample_config();
        let adapter = adapter_with_config(cfg);
        let k = adapter.input_key("llmrails-batch-abc");
        assert_eq!(k, "llmrails/batches/input/llmrails-batch-abc.jsonl");
    }

    #[test]
    fn input_key_respects_custom_prefix() {
        let mut cfg = sample_config();
        cfg.s3_input_prefix = Some("tenant-a/in/".into());
        let adapter = adapter_with_config(cfg);
        let k = adapter.input_key("llmrails-batch-abc");
        assert_eq!(k, "tenant-a/in/llmrails-batch-abc.jsonl");
    }

    #[test]
    fn output_object_key_appends_dot_out() {
        let cfg = sample_config();
        let adapter = adapter_with_config(cfg);
        let input_key = adapter.input_key("job-1");
        let k = adapter.output_object_key("job-1", &input_key);
        // Bedrock appends `.out` to the input file name and places it
        // under `<output_prefix>/<job_id>/`.
        assert_eq!(k, "llmrails/batches/output/job-1/job-1.jsonl.out");
    }

    #[test]
    fn control_base_defaults_to_region_host() {
        let cfg = sample_config();
        let adapter = adapter_with_config(cfg);
        assert_eq!(
            adapter.control_base(),
            "https://bedrock.us-east-1.amazonaws.com"
        );
    }

    #[test]
    fn control_base_respects_override() {
        let mut cfg = sample_config();
        cfg.control_endpoint = Some("http://localhost:8081".into());
        let adapter = adapter_with_config(cfg);
        assert_eq!(adapter.control_base(), "http://localhost:8081");
    }

    fn sample_config() -> BedrockBatchConfig {
        BedrockBatchConfig {
            s3_input_bucket: "in-bucket".into(),
            s3_output_bucket: "out-bucket".into(),
            s3_role_arn: "arn:aws:iam::000000000000:role/bedrock".into(),
            model_id: "anthropic.claude-3-sonnet-20240229-v1:0".into(),
            s3_input_prefix: None,
            s3_output_prefix: None,
            control_endpoint: None,
            s3_endpoint: None,
        }
    }

    fn adapter_with_config(config: BedrockBatchConfig) -> BedrockBatchAdapter {
        BedrockBatchAdapter {
            creds: AwsStaticCredentials {
                access_key_id: "AKIAEXAMPLE".into(),
                secret_access_key: "secret".into(),
                session_token: None,
                region: "us-east-1".into(),
            },
            config,
            http: reqwest::Client::new(),
            input_bytes: None,
        }
    }
}
