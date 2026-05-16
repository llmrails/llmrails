//! `/v1/files` endpoints. Backed by [`crate::files::FileStore`] —
//! when the operator hasn't enabled a backend, all routes return 501
//! cleanly.

use axum::{
    Extension, Json,
    body::Body,
    extract::{Multipart, Path, Query, State},
    http::{HeaderMap, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};
use http::StatusCode;
use llmrails_core::types::files::{FileDeleteResponse, FileListResponse, FileObject};
use serde::Deserialize;

use crate::{
    config::entities::{ApiKey, ResourceEntry},
    files::FileStoreError,
    proxy::AppState,
};

#[derive(Deserialize, Default)]
pub struct ListQuery {
    purpose: Option<String>,
}

pub async fn upload(
    State(state): State<AppState>,
    // The auth middleware inserts the resolved ApiKey into request
    // extensions for every authenticated request, so `Extension`
    // succeeds in all reachable paths. If it's missing the auth
    // middleware would already have 401'd before this handler ran.
    Extension(api_key): Extension<ResourceEntry<ApiKey>>,
    mut multipart: Multipart,
) -> Result<Response, FilesError> {
    let mut filename: Option<String> = None;
    let mut purpose: Option<String> = None;
    let mut bytes: Option<bytes::Bytes> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| FilesError::Multipart(e.to_string()))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                filename = Some(field.file_name().unwrap_or("file").to_string());
                bytes = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|e| FilesError::Multipart(e.to_string()))?,
                );
            }
            "purpose" => {
                purpose = Some(
                    field
                        .text()
                        .await
                        .map_err(|e| FilesError::Multipart(e.to_string()))?,
                );
            }
            _ => {
                // Drain unknown fields so the body fully reads.
                let _ = field.bytes().await;
            }
        }
    }
    let filename = filename.ok_or(FilesError::MissingField("file"))?;
    let purpose = purpose.ok_or(FilesError::MissingField("purpose"))?;
    let bytes = bytes.ok_or(FilesError::MissingField("file"))?;

    // Pre-upload quota check. `files_quota_bytes = None` means
    // unlimited (legacy v0.2.x default). Sum is computed lazily by
    // the FileStore — O(N) scan today; backends with bookkeeping
    // override `usage_for_api_key` for O(1).
    if let Some(limit) = api_key.files_quota_bytes {
        let used = state.files().usage_for_api_key(&api_key.id).await?;
        let attempted = used.saturating_add(bytes.len() as u64);
        if attempted > limit {
            return Err(FilesError::QuotaExceeded {
                used,
                attempted,
                limit,
            });
        }
    }

    let obj = state
        .files()
        .put(filename, purpose, bytes, Some(api_key.id.clone()))
        .await?;
    Ok(Json(obj).into_response())
}

pub async fn list(
    State(state): State<AppState>,
    Query(q): Query<ListQuery>,
) -> Result<Response, FilesError> {
    let items = state.files().list(q.purpose.as_deref()).await?;
    Ok(Json(FileListResponse {
        object: "list".into(),
        data: items,
    })
    .into_response())
}

pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, FilesError> {
    let obj: FileObject = state.files().get(&id).await?;
    Ok(Json(obj).into_response())
}

pub async fn delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, FilesError> {
    let existed = state.files().delete(&id).await?;
    Ok(Json(FileDeleteResponse {
        id,
        object: "file".into(),
        deleted: existed,
    })
    .into_response())
}

pub async fn content(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, FilesError> {
    let bytes = state.files().content(&id).await?;
    // We don't store the original content-type alongside the blob in
    // v1; serve as application/octet-stream and let clients infer.
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, "application/octet-stream".parse().unwrap());
    let mut resp = Response::new(Body::from(bytes));
    *resp.headers_mut() = headers;
    Ok(resp)
}

#[derive(Debug, thiserror::Error)]
pub enum FilesError {
    #[error("missing required field: {0}")]
    MissingField(&'static str),
    #[error("multipart parse error: {0}")]
    Multipart(String),
    #[error("store error: {0}")]
    Store(#[from] FileStoreError),
    #[error("files quota exceeded: used {used}/{limit} bytes, request would push to {attempted}")]
    QuotaExceeded {
        used: u64,
        attempted: u64,
        limit: u64,
    },
}

impl IntoResponse for FilesError {
    fn into_response(self) -> Response {
        match self {
            FilesError::MissingField(name) => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": {
                        "message": format!("missing required field: {name}"),
                        "type": "invalid_request_error",
                        "code": "missing_field"
                    }
                })),
            )
                .into_response(),
            FilesError::Multipart(msg) => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": {
                        "message": format!("multipart parse error: {msg}"),
                        "type": "invalid_request_error",
                        "code": "multipart_parse_error"
                    }
                })),
            )
                .into_response(),
            FilesError::QuotaExceeded {
                used,
                attempted,
                limit,
            } => (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(serde_json::json!({
                    "error": {
                        "message": format!(
                            "files quota exceeded: used {used} bytes of {limit}; \
                             this upload would push to {attempted}"
                        ),
                        "type": "invalid_request_error",
                        "code": "files_quota_exceeded",
                        "used": used,
                        "attempted": attempted,
                        "limit": limit
                    }
                })),
            )
                .into_response(),
            FilesError::Store(err) => match err {
                FileStoreError::NotFound(id) => (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({
                        "error": {
                            "message": format!("file {id} not found"),
                            "type": "invalid_request_error",
                            "code": "file_not_found"
                        }
                    })),
                )
                    .into_response(),
                FileStoreError::InvalidId(_) => (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": {
                            "message": "invalid file id",
                            "type": "invalid_request_error",
                            "code": "invalid_file_id"
                        }
                    })),
                )
                    .into_response(),
                FileStoreError::Io(_)
                | FileStoreError::MetadataCorrupt { .. }
                | FileStoreError::Backend(_) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": {
                            "message": "files backend error",
                            "type": "server_error",
                            "code": "files_backend_error"
                        }
                    })),
                )
                    .into_response(),
            },
        }
    }
}
