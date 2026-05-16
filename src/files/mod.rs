//! Gateway-owned file storage backing the OpenAI-compatible
//! `/v1/files` endpoints.
//!
//! Architecture:
//! * Files are stored **by the gateway**, not forwarded to any
//!   provider. The endpoint surface matches OpenAI's wire shape so
//!   clients can use it as a drop-in, but the IDs are llmrails-issued
//!   (`file-<uuid>`) and the bytes never leave the operator's
//!   environment unless an explicit feature (batches, fine-tuning,
//!   …) pushes them upstream later.
//! * Single `FileStore` trait so a future S3 / GCS / Azure-Blob
//!   adapter can swap in by changing one line in `lib.rs`.
//! * Local-filesystem implementation ([`LocalFileStore`]) keeps each
//!   file at `<root>/<id>` with a sibling `<id>.meta.json` carrying
//!   the [`FileObject`] envelope.
//!
//! Out of scope for v1:
//! * Expiration / TTL / GC — operators rotate the FS root manually.
//! * Quotas / per-key budgets — wire through plugin layer when a
//!   customer asks.
//! * Cross-endpoint integration (referencing a stored file from a
//!   batch or fine-tune request) — those features land separately
//!   and decide whether to passthrough-upload to the upstream.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use async_trait::async_trait;
use bytes::Bytes;
use llmrails_core::types::files::FileObject;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum FileStoreError {
    #[error("file not found: {0}")]
    NotFound(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("metadata corrupt for file {id}: {message}")]
    MetadataCorrupt { id: String, message: String },
    #[error("invalid file id: {0}")]
    InvalidId(String),
    #[error("object-store error: {0}")]
    Backend(String),
}

#[cfg(feature = "s3-files")]
pub mod s3;
#[cfg(feature = "s3-files")]
pub use s3::S3FileStore;

/// Trait every file-storage backend implements.
#[async_trait]
pub trait FileStore: Send + Sync {
    /// Store a new blob and return the issued [`FileObject`] with a
    /// freshly generated id. `api_key_id` is recorded on the sidecar
    /// for per-key quota accounting; pass `None` for uploads not
    /// authenticated by an ApiKey (legacy admin path).
    async fn put(
        &self,
        filename: String,
        purpose: String,
        bytes: Bytes,
        api_key_id: Option<String>,
    ) -> Result<FileObject, FileStoreError>;

    /// Return the metadata for `id`.
    async fn get(&self, id: &str) -> Result<FileObject, FileStoreError>;

    /// Return the raw bytes for `id`.
    async fn content(&self, id: &str) -> Result<Bytes, FileStoreError>;

    /// List every stored file, optionally filtered by `purpose`.
    async fn list(&self, purpose: Option<&str>) -> Result<Vec<FileObject>, FileStoreError>;

    /// Delete the blob + metadata for `id`. Returns `true` if it
    /// existed before this call.
    async fn delete(&self, id: &str) -> Result<bool, FileStoreError>;

    /// Total bytes currently stored under `api_key_id`. Used by the
    /// per-key quota check on `POST /v1/files`. Default impl scans
    /// every entry; backends with their own bookkeeping can override
    /// for O(1) lookup. Returns 0 when no entries match.
    async fn usage_for_api_key(&self, api_key_id: &str) -> Result<u64, FileStoreError> {
        let all = self.list(None).await?;
        Ok(all
            .into_iter()
            .filter(|f| f.created_by_api_key_id.as_deref() == Some(api_key_id))
            .map(|f| f.bytes)
            .sum())
    }
}

/// Filesystem-backed [`FileStore`]. `root` must be an absolute path
/// owned by the gateway process.
pub struct LocalFileStore {
    root: PathBuf,
}

impl LocalFileStore {
    /// Build a store rooted at `root`. Creates the directory if it
    /// doesn't exist. Returns an error if the path exists but isn't a
    /// directory.
    pub fn new(root: impl Into<PathBuf>) -> std::io::Result<Self> {
        let root = root.into();
        std::fs::create_dir_all(&root)?;
        if !root.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                format!("file store root {} is not a directory", root.display()),
            ));
        }
        Ok(Self { root })
    }

    fn data_path(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.meta.json"))
    }

    /// Guard against path traversal — IDs are gateway-issued so we
    /// know they're shaped like `file-<uuid>`. Anything else is an
    /// invalid id, even if it would resolve to a real file on disk.
    fn validate_id(id: &str) -> Result<(), FileStoreError> {
        if !id.starts_with("file-") || id.contains('/') || id.contains("..") {
            return Err(FileStoreError::InvalidId(id.to_string()));
        }
        Ok(())
    }

    fn read_meta(&self, id: &str) -> Result<FileObject, FileStoreError> {
        let path = self.meta_path(id);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(FileStoreError::NotFound(id.to_string()));
            }
            Err(e) => return Err(FileStoreError::Io(e)),
        };
        serde_json::from_slice(&bytes).map_err(|e| FileStoreError::MetadataCorrupt {
            id: id.to_string(),
            message: e.to_string(),
        })
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[async_trait]
impl FileStore for LocalFileStore {
    async fn put(
        &self,
        filename: String,
        purpose: String,
        bytes: Bytes,
        api_key_id: Option<String>,
    ) -> Result<FileObject, FileStoreError> {
        let id = format!("file-{}", Uuid::new_v4().simple());
        let bytes_len = bytes.len() as u64;
        // Write blob first; if metadata write fails afterwards we'd
        // leak an orphan blob, but that's recoverable by re-running a
        // sweeper. Writing metadata first would leak a metadata
        // without bytes — worse, since downloads would 500.
        let data_path = self.data_path(&id);
        let meta_path = self.meta_path(&id);
        tokio::fs::write(&data_path, &bytes).await?;

        let object = FileObject {
            id: id.clone(),
            object: "file".into(),
            bytes: bytes_len,
            created_at: now_unix(),
            filename,
            purpose,
            status: "processed".into(),
            status_details: None,
            created_by_api_key_id: api_key_id,
        };
        let meta = serde_json::to_vec(&object).map_err(|e| FileStoreError::MetadataCorrupt {
            id: id.clone(),
            message: e.to_string(),
        })?;
        tokio::fs::write(&meta_path, meta).await?;
        Ok(object)
    }

    async fn get(&self, id: &str) -> Result<FileObject, FileStoreError> {
        Self::validate_id(id)?;
        tokio::task::block_in_place(|| self.read_meta(id))
    }

    async fn content(&self, id: &str) -> Result<Bytes, FileStoreError> {
        Self::validate_id(id)?;
        let path = self.data_path(id);
        let bytes = match tokio::fs::read(&path).await {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(FileStoreError::NotFound(id.to_string()));
            }
            Err(e) => return Err(FileStoreError::Io(e)),
        };
        Ok(Bytes::from(bytes))
    }

    async fn list(&self, purpose: Option<&str>) -> Result<Vec<FileObject>, FileStoreError> {
        let root = self.root.clone();
        let purpose = purpose.map(str::to_owned);
        tokio::task::block_in_place(move || list_blocking(&root, purpose.as_deref()))
    }

    async fn delete(&self, id: &str) -> Result<bool, FileStoreError> {
        Self::validate_id(id)?;
        let data_path = self.data_path(id);
        let meta_path = self.meta_path(id);
        let existed = tokio::fs::try_exists(&meta_path).await.unwrap_or(false);
        // Best-effort delete: ignore NotFound on either path so a
        // half-cleaned state still leaves us in a consistent place.
        let _ = tokio::fs::remove_file(&data_path).await;
        let _ = tokio::fs::remove_file(&meta_path).await;
        Ok(existed)
    }
}

fn list_blocking(root: &Path, purpose: Option<&str>) -> Result<Vec<FileObject>, FileStoreError> {
    let mut out: Vec<FileObject> = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.ends_with(".meta.json") {
            continue;
        }
        let bytes = match std::fs::read(entry.path()) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let Ok(obj) = serde_json::from_slice::<FileObject>(&bytes) else {
            continue;
        };
        if purpose.is_some_and(|p| p != obj.purpose) {
            continue;
        }
        out.push(obj);
    }
    out.sort_by_key(|o| std::cmp::Reverse(o.created_at));
    Ok(out)
}

/// Sentinel store used when the operator hasn't enabled file storage.
/// Every operation returns 501-equivalent errors so the handlers can
/// answer cleanly without conditional wiring.
pub struct DisabledFileStore;

#[async_trait]
impl FileStore for DisabledFileStore {
    async fn put(
        &self,
        _filename: String,
        _purpose: String,
        _bytes: Bytes,
        _api_key_id: Option<String>,
    ) -> Result<FileObject, FileStoreError> {
        Err(FileStoreError::Io(std::io::Error::other(
            "files API disabled — set `files_store.root` in config",
        )))
    }
    async fn get(&self, id: &str) -> Result<FileObject, FileStoreError> {
        Err(FileStoreError::NotFound(id.to_string()))
    }
    async fn content(&self, id: &str) -> Result<Bytes, FileStoreError> {
        Err(FileStoreError::NotFound(id.to_string()))
    }
    async fn list(&self, _purpose: Option<&str>) -> Result<Vec<FileObject>, FileStoreError> {
        Ok(Vec::new())
    }
    async fn delete(&self, _id: &str) -> Result<bool, FileStoreError> {
        Ok(false)
    }
}

pub fn default_store() -> Arc<dyn FileStore> {
    Arc::new(DisabledFileStore)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn put_get_content_list_delete_round_trip() {
        let tmp = tempfile_dir();
        let store = LocalFileStore::new(&tmp).unwrap();

        let obj = store
            .put(
                "hello.txt".into(),
                "user_data".into(),
                Bytes::from_static(b"hi"),
                None,
            )
            .await
            .unwrap();
        assert!(obj.id.starts_with("file-"));
        assert_eq!(obj.bytes, 2);
        assert_eq!(obj.purpose, "user_data");
        assert_eq!(obj.created_by_api_key_id, None);

        let fetched = store.get(&obj.id).await.unwrap();
        assert_eq!(fetched, obj);

        let content = store.content(&obj.id).await.unwrap();
        assert_eq!(&content[..], b"hi");

        let list = store.list(None).await.unwrap();
        assert_eq!(list.len(), 1);
        let filtered = store.list(Some("user_data")).await.unwrap();
        assert_eq!(filtered.len(), 1);
        let no_match = store.list(Some("batch")).await.unwrap();
        assert!(no_match.is_empty());

        let deleted = store.delete(&obj.id).await.unwrap();
        assert!(deleted);
        let after = store.get(&obj.id).await;
        assert!(matches!(after, Err(FileStoreError::NotFound(_))));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn usage_for_api_key_sums_only_matching_entries() {
        let tmp = tempfile_dir();
        let store = LocalFileStore::new(&tmp).unwrap();

        for (n, key) in [
            ("k-A", "akA"),
            ("k-A", "akA"),
            ("k-B", "akB"),
            ("anon", "akX"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (label, k))| (format!("{label}-{i}"), k))
        {
            let owner = if key == "akX" {
                None
            } else {
                Some(key.to_string())
            };
            store
                .put(
                    format!("{n}.bin"),
                    "user_data".into(),
                    Bytes::from(vec![0u8; 100]),
                    owner,
                )
                .await
                .unwrap();
        }
        // Two entries for akA → 200 bytes
        assert_eq!(store.usage_for_api_key("akA").await.unwrap(), 200);
        // One entry for akB → 100 bytes
        assert_eq!(store.usage_for_api_key("akB").await.unwrap(), 100);
        // No entries for an unknown key → 0
        assert_eq!(store.usage_for_api_key("unknown").await.unwrap(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rejects_path_traversal_ids() {
        let tmp = tempfile_dir();
        let store = LocalFileStore::new(&tmp).unwrap();
        let err = store.get("../etc/passwd").await.unwrap_err();
        assert!(matches!(err, FileStoreError::InvalidId(_)));
        let err2 = store.get("file-../passwd").await.unwrap_err();
        assert!(matches!(err2, FileStoreError::InvalidId(_)));
    }

    fn tempfile_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("llmrails-test-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
