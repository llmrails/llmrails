//! Gemini Files API client.
//!
//! Phase 3b uses this to upload `file:<id>` payloads that exceed the
//! route's inline ceiling, so the gemini-native translator can emit
//! a `fileData` part referencing the returned `fileUri` instead of
//! erroring with `TooLarge`.
//!
//! The client speaks Gemini's raw-upload protocol — a single HTTP
//! POST with the bytes as the body, mime type in `Content-Type`, and
//! `X-Goog-Upload-Protocol: raw` flagging the simpler upload path
//! (no resumable chunking). For the file sizes we deal with (tens
//! of MiB max, gated by the inline-bytes route policy) this is
//! sufficient.

use std::time::{Duration, SystemTime};

use bytes::Bytes;
use serde::Deserialize;

use super::error::MultimodalError;

const UPLOAD_URL: &str = "https://generativelanguage.googleapis.com/upload/v1beta/files";

/// Per-process Gemini Files API client. Holds a reqwest::Client
/// tuned for upload-style traffic (30s timeout; no special DNS
/// hardening — Gemini's public endpoint is in DNS and the request
/// only goes to it).
pub struct GeminiFilesClient {
    client: reqwest::Client,
    upload_url: String,
}

impl GeminiFilesClient {
    pub fn new() -> Result<Self, MultimodalError> {
        Self::with_upload_url(UPLOAD_URL.to_string())
    }

    /// Constructor that overrides the upload URL. Used by unit tests
    /// to point the client at an axum mock server.
    pub fn with_upload_url(upload_url: String) -> Result<Self, MultimodalError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("llmrails-gemini-files/1.0")
            .build()
            .map_err(|err| MultimodalError::FilesApiUploadFailed(format!("build client: {err}")))?;
        Ok(Self { client, upload_url })
    }

    /// Upload `bytes` of `mime_type` using the upstream provider's
    /// API key. Returns the canonical `fileUri` (the form
    /// `:generateContent` expects in `fileData.file_uri`) plus the
    /// echoed mime type and an `uploaded_at` timestamp for the
    /// cache TTL calculation.
    pub async fn upload(
        &self,
        api_key: &str,
        mime_type: &str,
        bytes: Bytes,
    ) -> Result<GeminiUploadResult, MultimodalError> {
        let response = self
            .client
            .post(&self.upload_url)
            .header("x-goog-api-key", api_key)
            .header("X-Goog-Upload-Protocol", "raw")
            .header("Content-Type", mime_type)
            .body(bytes)
            .send()
            .await
            .map_err(|err| MultimodalError::FilesApiUploadFailed(format!("post failed: {err}")))?;

        let status = response.status();
        if !status.is_success() {
            // Try to capture the upstream error body so the
            // operator sees Gemini's reason in the logs.
            let body = response.text().await.unwrap_or_default();
            let snippet = body.chars().take(256).collect::<String>();
            return Err(MultimodalError::FilesApiUploadFailed(format!(
                "upstream returned {status}: {snippet}"
            )));
        }

        let body: GeminiFilesApiResponse = response.json().await.map_err(|err| {
            MultimodalError::FilesApiUploadFailed(format!("decode response: {err}"))
        })?;
        let file = body.file;
        let file_uri = file.uri.ok_or_else(|| {
            MultimodalError::FilesApiUploadFailed("upstream response missing file.uri".into())
        })?;
        let mime_echo = file.mime_type.unwrap_or_else(|| mime_type.to_string());

        Ok(GeminiUploadResult {
            file_uri,
            mime_type: mime_echo,
            uploaded_at: SystemTime::now(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct GeminiUploadResult {
    pub file_uri: String,
    pub mime_type: String,
    pub uploaded_at: SystemTime,
}

#[derive(Debug, Deserialize)]
struct GeminiFilesApiResponse {
    file: GeminiFilesApiFile,
}

#[derive(Debug, Deserialize)]
struct GeminiFilesApiFile {
    uri: Option<String>,
    #[serde(rename = "mimeType")]
    mime_type: Option<String>,
}

#[cfg(test)]
mod tests {
    use axum::{Router, extract::Request, http::HeaderMap, routing::post};
    use bytes::Bytes;

    use super::*;

    /// Spawn an axum mock that records the inbound headers + body,
    /// returns a canned upload response. Lives until the
    /// `JoinHandle` is dropped.
    async fn spawn_mock_upload(
        canned_status: axum::http::StatusCode,
        canned_body: serde_json::Value,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<MockState>>,
        tokio::task::JoinHandle<()>,
    ) {
        use axum::response::Response;

        let state = std::sync::Arc::new(std::sync::Mutex::new(MockState::default()));
        let state_for_handler = state.clone();
        let router = Router::new().route(
            "/upload/v1beta/files",
            post(move |req: Request| {
                let state = state_for_handler.clone();
                let canned_body = canned_body.clone();
                async move {
                    let (parts, body) = req.into_parts();
                    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                    {
                        let mut guard = state.lock().unwrap();
                        guard.headers = parts.headers.clone();
                        guard.body = bytes.to_vec();
                        guard.call_count += 1;
                    }
                    Response::builder()
                        .status(canned_status)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(canned_body.to_string()))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/upload/v1beta/files");
        let h = tokio::spawn(async move {
            axum::serve(listener, router.into_make_service())
                .await
                .unwrap();
        });
        (url, state, h)
    }

    #[derive(Default, Debug)]
    struct MockState {
        headers: HeaderMap,
        body: Vec<u8>,
        call_count: usize,
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn upload_success_returns_file_uri_and_mime() {
        let (url, _state, _h) = spawn_mock_upload(
            axum::http::StatusCode::OK,
            serde_json::json!({
                "file": {
                    "uri": "https://generativelanguage.googleapis.com/v1beta/files/abc123",
                    "mimeType": "image/png",
                    "name": "files/abc123",
                    "state": "ACTIVE"
                }
            }),
        )
        .await;
        let client = GeminiFilesClient::with_upload_url(url).unwrap();
        let result = client
            .upload("k-1", "image/png", Bytes::from_static(b"\x89PNG"))
            .await
            .unwrap();
        assert_eq!(
            result.file_uri,
            "https://generativelanguage.googleapis.com/v1beta/files/abc123"
        );
        assert_eq!(result.mime_type, "image/png");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn upload_non_2xx_errors_with_status_in_message() {
        let (url, _state, _h) = spawn_mock_upload(
            axum::http::StatusCode::BAD_REQUEST,
            serde_json::json!({"error": {"message": "invalid mime"}}),
        )
        .await;
        let client = GeminiFilesClient::with_upload_url(url).unwrap();
        let err = client
            .upload("k-1", "image/png", Bytes::from_static(b"x"))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("400") && msg.contains("invalid mime"),
            "error must include status + reason snippet: {msg}"
        );
        assert!(matches!(err, MultimodalError::FilesApiUploadFailed(_)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn upload_network_failure_maps_to_files_api_upload_failed() {
        // No mock server — connection-refused on a closed port.
        let client =
            GeminiFilesClient::with_upload_url("http://127.0.0.1:1/upload/v1beta/files".into())
                .unwrap();
        let err = client
            .upload("k-1", "image/png", Bytes::from_static(b"x"))
            .await
            .unwrap_err();
        assert!(matches!(err, MultimodalError::FilesApiUploadFailed(_)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn upload_sends_x_goog_api_key_header() {
        let (url, state, _h) = spawn_mock_upload(
            axum::http::StatusCode::OK,
            serde_json::json!({
                "file": {"uri": "https://generativelanguage.googleapis.com/v1beta/files/x"}
            }),
        )
        .await;
        let client = GeminiFilesClient::with_upload_url(url).unwrap();
        client
            .upload("super-secret-key", "image/png", Bytes::from_static(b"x"))
            .await
            .unwrap();
        let guard = state.lock().unwrap();
        assert_eq!(guard.headers["x-goog-api-key"], "super-secret-key");
        assert_eq!(guard.headers["x-goog-upload-protocol"], "raw");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn upload_sends_correct_content_type_and_body() {
        let (url, state, _h) = spawn_mock_upload(
            axum::http::StatusCode::OK,
            serde_json::json!({
                "file": {"uri": "https://generativelanguage.googleapis.com/v1beta/files/x"}
            }),
        )
        .await;
        let client = GeminiFilesClient::with_upload_url(url).unwrap();
        let payload = Bytes::from_static(b"\x89PNG payload");
        client
            .upload("k-1", "image/png", payload.clone())
            .await
            .unwrap();
        let guard = state.lock().unwrap();
        assert_eq!(guard.headers["content-type"], "image/png");
        assert_eq!(&guard.body[..], payload.as_ref());
    }
}
