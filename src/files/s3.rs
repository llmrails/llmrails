//! S3-compatible object-store backend for `/v1/files`.
//!
//! Works with AWS S3, MinIO, Cloudflare R2, Google Cloud Storage
//! (via its S3-compat shim), and any other endpoint that speaks
//! the S3 wire protocol. Credentials come from the standard AWS
//! chain (env vars / IAM role / SSO / EC2 metadata service).
//!
//! Layout under the configured prefix:
//!
//! ```text
//! s3://<bucket>/<prefix>/<id>                 # raw blob
//! s3://<bucket>/<prefix>/<id>.meta.json       # FileObject JSON
//! ```
//!
//! Sidecar JSON (vs. S3 user metadata headers) because S3 user
//! metadata has a 2 KiB total cap + restricted character set —
//! `filename` and `status_details` can carry arbitrary text.
//!
//! v1 limitations:
//! * `list(None)` is the one paginated call most operators need;
//!   `list(Some(purpose))` does the same scan and filters client-
//!   side. Acceptable up to ~10 K files per gateway instance.
//! * `usage_for_api_key` falls back to the trait's default impl,
//!   which does `list(None)` + sum. For larger buckets, override
//!   with a counter sidecar or DynamoDB lookup.
//! * No automatic blob expiration. Operators wanting TTL should
//!   configure S3 lifecycle rules on the bucket directly.

use async_trait::async_trait;
use aws_sdk_s3::{
    Client as S3Client,
    primitives::ByteStream,
    types::{Delete, ObjectIdentifier},
};
use bytes::Bytes;
use llmrails_core::types::files::FileObject;
use uuid::Uuid;

use super::{FileStore, FileStoreError};

/// Configuration for the S3-backed file store. All fields come
/// from env vars at startup so the chart can wire them via the
/// standard `extraEnv` block:
///
/// * `LLMRAILS_FILES_S3_BUCKET` (required) — the bucket name.
/// * `LLMRAILS_FILES_S3_PREFIX` (optional, default `llmrails-files`) —
///   key prefix inside the bucket. Lets multiple gateway instances
///   share one bucket safely.
/// * `LLMRAILS_FILES_S3_REGION` (optional, falls back to AWS_REGION
///   or the SDK's region resolver).
/// * `LLMRAILS_FILES_S3_ENDPOINT_URL` (optional, for MinIO / R2 /
///   GCS S3-compat shims). Falls back to AWS's regional endpoint.
#[derive(Debug, Clone)]
pub struct S3FileStoreConfig {
    pub bucket: String,
    pub prefix: String,
    pub region: Option<String>,
    pub endpoint_url: Option<String>,
}

impl S3FileStoreConfig {
    /// Load config from `LLMRAILS_FILES_S3_*` env vars. Returns
    /// `None` if `LLMRAILS_FILES_S3_BUCKET` is unset (the
    /// caller decides whether that's fatal — usually it means the
    /// operator didn't opt into the S3 backend).
    pub fn from_env() -> Option<Self> {
        let bucket = std::env::var("LLMRAILS_FILES_S3_BUCKET").ok()?;
        if bucket.is_empty() {
            return None;
        }
        let prefix = std::env::var("LLMRAILS_FILES_S3_PREFIX")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "llmrails-files".to_string());
        let region = std::env::var("LLMRAILS_FILES_S3_REGION")
            .ok()
            .filter(|s| !s.is_empty());
        let endpoint_url = std::env::var("LLMRAILS_FILES_S3_ENDPOINT_URL")
            .ok()
            .filter(|s| !s.is_empty());
        Some(Self {
            bucket,
            prefix,
            region,
            endpoint_url,
        })
    }
}

pub struct S3FileStore {
    client: S3Client,
    cfg: S3FileStoreConfig,
}

impl S3FileStore {
    /// Build a store from the given config + the standard AWS
    /// credential chain. Validates connectivity by doing a
    /// `HeadBucket` — if the bucket doesn't exist or credentials
    /// are wrong, fail at boot rather than on the first request.
    pub async fn new(cfg: S3FileStoreConfig) -> Result<Self, FileStoreError> {
        let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
        if let Some(region) = &cfg.region {
            loader = loader.region(aws_config::Region::new(region.clone()));
        }
        let sdk_conf = loader.load().await;

        let mut builder = aws_sdk_s3::config::Builder::from(&sdk_conf);
        if let Some(endpoint) = &cfg.endpoint_url {
            builder = builder
                .endpoint_url(endpoint.clone())
                .force_path_style(true);
        }
        let client = S3Client::from_conf(builder.build());

        // Probe the bucket so misconfiguration surfaces at boot.
        client
            .head_bucket()
            .bucket(&cfg.bucket)
            .send()
            .await
            .map_err(|e| {
                FileStoreError::Backend(format!(
                    "head_bucket {}: {}",
                    cfg.bucket,
                    e.into_service_error()
                ))
            })?;

        Ok(Self { client, cfg })
    }

    fn data_key(&self, id: &str) -> String {
        format!("{}/{}", self.cfg.prefix, id)
    }

    fn meta_key(&self, id: &str) -> String {
        format!("{}/{}.meta.json", self.cfg.prefix, id)
    }

    /// Guard against path traversal — IDs are gateway-issued so we
    /// know they're shaped like `file-<uuid>`. Same rule as
    /// `LocalFileStore::validate_id`.
    fn validate_id(id: &str) -> Result<(), FileStoreError> {
        if !id.starts_with("file-") || id.contains('/') || id.contains("..") {
            return Err(FileStoreError::InvalidId(id.to_string()));
        }
        Ok(())
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn is_not_found<E: std::fmt::Display>(err: &E) -> bool {
    let s = err.to_string();
    s.contains("NoSuchKey")
        || s.contains("NotFound")
        || s.contains("not found")
        || s.contains("404")
}

#[async_trait]
impl FileStore for S3FileStore {
    async fn put(
        &self,
        filename: String,
        purpose: String,
        bytes: Bytes,
        api_key_id: Option<String>,
    ) -> Result<FileObject, FileStoreError> {
        let id = format!("file-{}", Uuid::new_v4().simple());
        let bytes_len = bytes.len() as u64;

        // Blob first; if metadata write fails afterwards we leak
        // an orphan blob, recoverable by a sweeper. Metadata-first
        // would leak a metadata without bytes — worse, because
        // downloads would 500.
        self.client
            .put_object()
            .bucket(&self.cfg.bucket)
            .key(self.data_key(&id))
            .body(ByteStream::from(bytes.to_vec()))
            .content_length(bytes_len as i64)
            .send()
            .await
            .map_err(|e| {
                FileStoreError::Backend(format!("put blob {id}: {}", e.into_service_error()))
            })?;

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
        self.client
            .put_object()
            .bucket(&self.cfg.bucket)
            .key(self.meta_key(&id))
            .body(ByteStream::from(meta.clone()))
            .content_length(meta.len() as i64)
            .content_type("application/json")
            .send()
            .await
            .map_err(|e| {
                FileStoreError::Backend(format!("put meta {id}: {}", e.into_service_error()))
            })?;

        Ok(object)
    }

    async fn get(&self, id: &str) -> Result<FileObject, FileStoreError> {
        Self::validate_id(id)?;
        let out = self
            .client
            .get_object()
            .bucket(&self.cfg.bucket)
            .key(self.meta_key(id))
            .send()
            .await
            .map_err(|e| {
                let se = e.into_service_error();
                if is_not_found(&se) {
                    FileStoreError::NotFound(id.to_string())
                } else {
                    FileStoreError::Backend(format!("get meta {id}: {se}"))
                }
            })?;
        let bytes = out
            .body
            .collect()
            .await
            .map_err(|e| FileStoreError::Backend(format!("read meta {id}: {e}")))?
            .into_bytes();
        serde_json::from_slice(&bytes).map_err(|e| FileStoreError::MetadataCorrupt {
            id: id.to_string(),
            message: e.to_string(),
        })
    }

    async fn content(&self, id: &str) -> Result<Bytes, FileStoreError> {
        Self::validate_id(id)?;
        let out = self
            .client
            .get_object()
            .bucket(&self.cfg.bucket)
            .key(self.data_key(id))
            .send()
            .await
            .map_err(|e| {
                let se = e.into_service_error();
                if is_not_found(&se) {
                    FileStoreError::NotFound(id.to_string())
                } else {
                    FileStoreError::Backend(format!("get blob {id}: {se}"))
                }
            })?;
        let collected = out
            .body
            .collect()
            .await
            .map_err(|e| FileStoreError::Backend(format!("read blob {id}: {e}")))?;
        Ok(collected.into_bytes())
    }

    async fn list(&self, purpose: Option<&str>) -> Result<Vec<FileObject>, FileStoreError> {
        let mut out: Vec<FileObject> = Vec::new();
        let mut continuation: Option<String> = None;
        let scan_prefix = format!("{}/", self.cfg.prefix);
        loop {
            let mut req = self
                .client
                .list_objects_v2()
                .bucket(&self.cfg.bucket)
                .prefix(scan_prefix.clone());
            if let Some(token) = continuation {
                req = req.continuation_token(token);
            }
            let resp = req.send().await.map_err(|e| {
                FileStoreError::Backend(format!("list: {}", e.into_service_error()))
            })?;
            for object in resp.contents() {
                let Some(key) = object.key() else { continue };
                if !key.ends_with(".meta.json") {
                    continue;
                }
                let meta_resp = self
                    .client
                    .get_object()
                    .bucket(&self.cfg.bucket)
                    .key(key)
                    .send()
                    .await;
                let Ok(meta_resp) = meta_resp else { continue };
                let Ok(coll) = meta_resp.body.collect().await else {
                    continue;
                };
                let bytes = coll.into_bytes();
                let Ok(obj) = serde_json::from_slice::<FileObject>(&bytes) else {
                    continue;
                };
                if purpose.is_some_and(|p| p != obj.purpose) {
                    continue;
                }
                out.push(obj);
            }
            if resp.is_truncated() == Some(true)
                && let Some(token) = resp.next_continuation_token()
            {
                continuation = Some(token.to_string());
            } else {
                break;
            }
        }
        out.sort_by_key(|o| std::cmp::Reverse(o.created_at));
        Ok(out)
    }

    async fn delete(&self, id: &str) -> Result<bool, FileStoreError> {
        Self::validate_id(id)?;
        // HeadObject the meta key to figure out whether the entry
        // existed before this call — matches the LocalFileStore
        // semantics where `existed` is true when the metadata file
        // was on disk.
        let existed = self
            .client
            .head_object()
            .bucket(&self.cfg.bucket)
            .key(self.meta_key(id))
            .send()
            .await
            .is_ok();

        let objects = vec![
            ObjectIdentifier::builder()
                .key(self.data_key(id))
                .build()
                .map_err(|e| FileStoreError::Backend(format!("build delete id: {e}")))?,
            ObjectIdentifier::builder()
                .key(self.meta_key(id))
                .build()
                .map_err(|e| FileStoreError::Backend(format!("build delete id: {e}")))?,
        ];
        let delete = Delete::builder()
            .set_objects(Some(objects))
            .quiet(true)
            .build()
            .map_err(|e| FileStoreError::Backend(format!("build delete batch: {e}")))?;
        self.client
            .delete_objects()
            .bucket(&self.cfg.bucket)
            .delete(delete)
            .send()
            .await
            .map_err(|e| {
                FileStoreError::Backend(format!("delete {id}: {}", e.into_service_error()))
            })?;
        Ok(existed)
    }
}
