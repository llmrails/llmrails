//! OpenAI-compatible files API request/response types.

use serde::{Deserialize, Serialize};

/// `POST /v1/files` form payload. The actual file bytes live in
/// [`crate::types::audio::AudioFileBlob`] alongside.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileUploadFields {
    /// OpenAI-defined enum: `"assistants" | "batch" | "fine-tune" |
    /// "vision" | "user_data" | "evals"`. Stored as-is; consumers
    /// (batches, etc.) filter by it on list.
    pub purpose: String,
}

/// One file's metadata, both as returned by `POST /v1/files` and as
/// stored alongside the blob on disk.
///
/// `object` and `status` are stored as `String` (not `&'static str`)
/// so the on-disk JSON sidecar round-trips through serde without a
/// lifetime tangle. Constructors use string literals; the allocation
/// per response is irrelevant — this isn't a hot path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileObject {
    pub id: String,
    pub object: String,
    pub bytes: u64,
    pub created_at: i64,
    pub filename: String,
    pub purpose: String,
    /// `"uploaded" | "processed" | "error"`. Always `"processed"` for
    /// the v1 local-FS backend — there's no async ingestion pipeline.
    pub status: String,
    /// Optional status detail (legacy field; usually null).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_details: Option<String>,
    /// llmrails ApiKey resource id of whoever uploaded the file. Not
    /// part of the OpenAI envelope — serialised under the
    /// `llmrails.*` namespace so SDK consumers can ignore it. Used
    /// for per-key quota accounting; legacy entries from pre-quota
    /// uploads round-trip with `None`.
    #[serde(
        rename = "llmrails.created_by_api_key_id",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub created_by_api_key_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileListResponse {
    pub object: String,
    pub data: Vec<FileObject>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileDeleteResponse {
    pub id: String,
    pub object: String,
    pub deleted: bool,
}
