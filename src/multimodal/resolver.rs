//! Per-request resolver for `file:<id>` references and external URL
//! fetches.
//!
//! Sits between the proxy handlers and the format translators in
//! [`crate::proxy::handlers::format_handler`]. The handler walks the
//! incoming OpenAI ChatCompletion request, calls
//! [`FileResolver::resolve_file`] for each `file:<id>` reference (and
//! optionally [`FileResolver::resolve_external`] for each external
//! `http(s)://` URL when the downstream provider can't fetch them),
//! and rewrites `image_url.url` to a `data:` URL in place. Subsequent
//! translation runs through the existing sync `transform_request`
//! path with no further changes.
//!
//! ## Invariants
//!
//! * **Per-key isolation** — a `file:<id>` only resolves if its
//!   metadata records `created_by_api_key_id == principal`. Cross-
//!   key access lands on [`MultimodalError::Forbidden`].
//! * **Per-request ceiling** — the running total of inlined bytes is
//!   tracked on the resolver. Crossing
//!   `max_inline_bytes_per_request` short-circuits with
//!   [`MultimodalError::TooLarge`]; the offending blob is **not**
//!   added to the cache.
//! * **De-dup within a request** — the same `file:<id>` referenced
//!   twice in one request is read once. The cache key is the
//!   normalised reference string (`file:<id>` or the verbatim URL),
//!   not the resolved bytes — different references that happen to
//!   point at the same bytes are still resolved separately.
//! * **No cross-request reuse** — the resolver is created per
//!   request and dropped when the request finishes. State here must
//!   never outlive a single in-flight call.

use std::collections::HashMap;
use std::time::Instant;

use bytes::Bytes;

use super::error::MultimodalError;
use crate::config::entities::routes::RouteMultimodal;
use crate::files::{FileStore, FileStoreError};
use crate::utils::metrics;

/// Resolved blob ready to be inlined into a provider request body.
#[derive(Debug, Clone)]
pub struct ResolvedBlob {
    /// IANA media type — `image/png`, `application/pdf`, etc. May
    /// be empty when the source didn't supply one and the resolver
    /// hasn't sniffed the bytes yet; downstream adapters typically
    /// detect via magic bytes when this happens.
    pub media_type: String,
    pub bytes: Bytes,
}

impl ResolvedBlob {
    pub fn size(&self) -> u64 {
        self.bytes.len() as u64
    }
}

/// Outcome of [`FileResolver::fetch_external_with_oversize_fallback`].
/// Routes the adapter between the inline path (small images) and
/// the Files-API upload path (oversized images on `gemini-native`).
#[derive(Debug)]
pub enum HttpFetchOutcome {
    Inline {
        bytes: bytes::Bytes,
        format: &'static str,
    },
    /// Already-composed `gemini-file:<mime>;<uri>` URL the
    /// translator emits as a `FileData` part.
    Uploaded(String),
}

/// Per-request multimodal resolution scratchpad.
pub struct FileResolver {
    policy: RouteMultimodal,
    inlined_bytes: u64,
    cache: HashMap<String, ResolvedBlob>,
}

impl FileResolver {
    /// Build a resolver bound to a route's multimodal policy. Pass
    /// the policy from the [`crate::config::entities::routes::Route`]
    /// being served. The defaults on `RouteMultimodal` preserve
    /// today's behaviour for routes that haven't opted in to file
    /// references — `allow_file_refs = true`, `allow_external_urls
    /// = true`, `max_inline_bytes_per_request = 25 MiB`.
    pub fn new(policy: RouteMultimodal) -> Self {
        Self {
            policy,
            inlined_bytes: 0,
            cache: HashMap::new(),
        }
    }

    /// Snapshot of bytes inlined so far. Used by handlers to set
    /// span attributes / counters after the request finishes.
    pub fn inlined_bytes(&self) -> u64 {
        self.inlined_bytes
    }

    pub fn policy(&self) -> &RouteMultimodal {
        &self.policy
    }

    /// Resolve a `file:<id>` reference against the gateway's
    /// FileStore. The first call for a given id reads the bytes;
    /// subsequent calls within the same request return the cached
    /// blob without touching the store again.
    pub async fn resolve_file(
        &mut self,
        file_id: &str,
        principal_api_key_id: &str,
        files: &dyn FileStore,
    ) -> Result<ResolvedBlob, MultimodalError> {
        if !self.policy.allow_file_refs {
            metrics::record_multimodal_resolve("file_id", "refs_disabled");
            return Err(MultimodalError::FileRefsDisabled);
        }
        let cache_key = format!("file:{file_id}");
        if let Some(b) = self.cache.get(&cache_key) {
            metrics::record_multimodal_resolve("file_id", "cache_hit");
            return Ok(b.clone());
        }
        let start = Instant::now();
        let obj = match files.get(file_id).await {
            Ok(o) => o,
            Err(FileStoreError::NotFound(_)) => {
                metrics::record_multimodal_resolve("file_id", "not_found");
                return Err(MultimodalError::NotFound(file_id.to_string()));
            }
            Err(e) => {
                metrics::record_multimodal_resolve("file_id", "storage_error");
                return Err(MultimodalError::Storage(e.to_string()));
            }
        };
        // Per-key isolation. Files without an owner (legacy admin
        // uploads) are treated as forbidden from a proxy-key
        // principal — proxy traffic never originated them.
        if obj.created_by_api_key_id.as_deref() != Some(principal_api_key_id) {
            metrics::record_multimodal_resolve("file_id", "forbidden");
            return Err(MultimodalError::Forbidden(file_id.to_string()));
        }
        let bytes = files.content(file_id).await.map_err(|e| {
            metrics::record_multimodal_resolve("file_id", "storage_error");
            MultimodalError::Storage(e.to_string())
        })?;
        let blob = ResolvedBlob {
            media_type: media_type_from_file_object(&obj),
            bytes,
        };
        self.charge_against_ceiling(blob.size())?;
        metrics::observe_multimodal_resolve_duration("file_id", start.elapsed().as_secs_f64());
        metrics::record_multimodal_resolve("file_id", "success");
        self.cache.insert(cache_key, blob.clone());
        Ok(blob)
    }

    /// Upload an oversized `file:<id>` to the upstream provider's
    /// Files API (Phase 3b's gemini-native fallback) and return the
    /// composed `gemini-file:<mime>;<file_uri>` URL the translator
    /// recognises.
    ///
    /// Looks up the per-key cache first; on miss, reads bytes
    /// uncharged, hashes them, uploads, records the entry, returns
    /// the composed URL. All four ancillary handles (uploader,
    /// cache, provider key) must be `Some(_)` — `None` indicates a
    /// boot-time wiring gap and surfaces as
    /// [`MultimodalError::FilesApiUploadFailed`].
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_to_files_api(
        &mut self,
        file_id: &str,
        principal_api_key_id: &str,
        files: &dyn FileStore,
        uploader: Option<&std::sync::Arc<super::GeminiFilesClient>>,
        cache: Option<&std::sync::Arc<super::GeminiFilesCache>>,
        provider_api_key: Option<&str>,
    ) -> Result<String, MultimodalError> {
        let blob = self
            .read_uncharged(file_id, principal_api_key_id, files)
            .await?;
        let mime_type = if blob.media_type.is_empty() {
            "application/octet-stream".to_string()
        } else {
            blob.media_type.clone()
        };

        use sha2::{Digest, Sha256};
        let hash: [u8; 32] = Sha256::digest(&blob.bytes).into();

        if let Some(cache) = cache
            && let Some(cached) = cache.lookup(principal_api_key_id, &hash)
        {
            return Ok(format!(
                "gemini-file:{};{}",
                cached.mime_type, cached.file_uri
            ));
        }

        let uploader = uploader.ok_or_else(|| {
            MultimodalError::FilesApiUploadFailed(
                "files api uploader not wired (boot config gap)".into(),
            )
        })?;
        let api_key = provider_api_key.ok_or_else(|| {
            MultimodalError::FilesApiUploadFailed(
                "upstream provider api key missing for files api upload".into(),
            )
        })?;
        let result = uploader.upload(api_key, &mime_type, blob.bytes).await?;
        if let Some(cache) = cache {
            cache.record(principal_api_key_id, hash, &result);
        }
        Ok(format!(
            "gemini-file:{};{}",
            result.mime_type, result.file_uri
        ))
    }

    /// Fetch an `http(s)://` URL with a raised cap and decide
    /// between inline (size ≤ inline-ceiling) and Files-API upload
    /// (size > inline-ceiling) based on the resolved bytes' size.
    ///
    /// Returns `Either::Left((bytes, format))` for the inline path
    /// and `Either::Right(gemini_file_url)` for the upload path.
    /// Used by Phase 3c's `http(s)://` oversized fallback on
    /// `gemini-native` routes.
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_external_with_oversize_fallback(
        &mut self,
        url: &str,
        fetcher: Option<&std::sync::Arc<super::ExternalFetcher>>,
        oversize_cap: usize,
        principal_api_key_id: &str,
        uploader: Option<&std::sync::Arc<super::GeminiFilesClient>>,
        cache: Option<&std::sync::Arc<super::GeminiFilesCache>>,
        provider_api_key: Option<&str>,
    ) -> Result<HttpFetchOutcome, MultimodalError> {
        if !self.policy.allow_external_urls {
            metrics::record_multimodal_resolve("http_url", "blocked");
            return Err(MultimodalError::ExternalUrlBlocked(
                "external URL inlining is disabled on this route".into(),
            ));
        }
        let fetcher = fetcher.ok_or_else(|| {
            MultimodalError::Storage(
                "external image fetch requested but no fetcher is wired (boot config gap)".into(),
            )
        })?;
        let inline_ceiling = self.policy.max_inline_bytes_per_request as usize;
        let (bytes, format) = fetcher.fetch_with_cap(url, Some(oversize_cap)).await?;
        if bytes.len() <= inline_ceiling {
            // Charge against the running inline tally so subsequent
            // file:<id> resolutions in the same request still see
            // the ceiling.
            self.charge_against_ceiling(bytes.len() as u64)?;
            metrics::record_multimodal_resolve("http_url", "success");
            return Ok(HttpFetchOutcome::Inline { bytes, format });
        }
        // Oversized: upload via the Files API instead.
        let mime_type = format!("image/{format}");
        let url_out = self
            .upload_fetched_bytes(
                bytes,
                &mime_type,
                principal_api_key_id,
                uploader,
                cache,
                provider_api_key,
            )
            .await?;
        metrics::record_multimodal_resolve("http_url", "success_uploaded");
        Ok(HttpFetchOutcome::Uploaded(url_out))
    }

    /// Upload pre-fetched bytes (typically from
    /// [`crate::multimodal::ExternalFetcher`]) to the upstream
    /// provider's Files API. Mirrors
    /// [`Self::upload_to_files_api`] but skips the FileStore
    /// round-trip — used by Phase 3c's `http(s)://` oversized
    /// fallback path where the bytes have already been pulled from
    /// the external URL.
    ///
    /// Cache key is `(principal_api_key_id, sha256(bytes))`.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_fetched_bytes(
        &mut self,
        bytes: bytes::Bytes,
        mime_type: &str,
        principal_api_key_id: &str,
        uploader: Option<&std::sync::Arc<super::GeminiFilesClient>>,
        cache: Option<&std::sync::Arc<super::GeminiFilesCache>>,
        provider_api_key: Option<&str>,
    ) -> Result<String, MultimodalError> {
        use sha2::{Digest, Sha256};
        let hash: [u8; 32] = Sha256::digest(&bytes).into();

        if let Some(cache) = cache
            && let Some(cached) = cache.lookup(principal_api_key_id, &hash)
        {
            return Ok(format!(
                "gemini-file:{};{}",
                cached.mime_type, cached.file_uri
            ));
        }

        let uploader = uploader.ok_or_else(|| {
            MultimodalError::FilesApiUploadFailed(
                "files api uploader not wired (boot config gap)".into(),
            )
        })?;
        let api_key = provider_api_key.ok_or_else(|| {
            MultimodalError::FilesApiUploadFailed(
                "upstream provider api key missing for files api upload".into(),
            )
        })?;
        let result = uploader.upload(api_key, mime_type, bytes).await?;
        if let Some(cache) = cache {
            cache.record(principal_api_key_id, hash, &result);
        }
        Ok(format!(
            "gemini-file:{};{}",
            result.mime_type, result.file_uri
        ))
    }

    /// Read the bytes for `file:<id>` **without** charging them
    /// against the per-request inline ceiling. Used by Phase 3b's
    /// Files-API upload fallback — when bytes are about to be
    /// uploaded out-of-band instead of inlined into the request
    /// body, the inline-bytes ceiling no longer applies. Per-key
    /// isolation + media-type detection are still performed; the
    /// returned blob doesn't enter the resolver's cache (a
    /// subsequent `resolve_file` call for the same id would re-read
    /// the store — acceptable since uploads are rare).
    pub async fn read_uncharged(
        &mut self,
        file_id: &str,
        principal_api_key_id: &str,
        files: &dyn FileStore,
    ) -> Result<ResolvedBlob, MultimodalError> {
        if !self.policy.allow_file_refs {
            metrics::record_multimodal_resolve("file_id", "refs_disabled");
            return Err(MultimodalError::FileRefsDisabled);
        }
        let obj = match files.get(file_id).await {
            Ok(o) => o,
            Err(FileStoreError::NotFound(_)) => {
                metrics::record_multimodal_resolve("file_id", "not_found");
                return Err(MultimodalError::NotFound(file_id.to_string()));
            }
            Err(e) => {
                metrics::record_multimodal_resolve("file_id", "storage_error");
                return Err(MultimodalError::Storage(e.to_string()));
            }
        };
        if obj.created_by_api_key_id.as_deref() != Some(principal_api_key_id) {
            metrics::record_multimodal_resolve("file_id", "forbidden");
            return Err(MultimodalError::Forbidden(file_id.to_string()));
        }
        let bytes = files.content(file_id).await.map_err(|e| {
            metrics::record_multimodal_resolve("file_id", "storage_error");
            MultimodalError::Storage(e.to_string())
        })?;
        Ok(ResolvedBlob {
            media_type: media_type_from_file_object(&obj),
            bytes,
        })
    }

    /// Record an externally-fetched blob as inlined and stash it in
    /// the cache keyed by URL. Phase 0 doesn't ship the SSRF-
    /// hardened fetcher — Phase 2 will, and call this method after
    /// the fetch succeeds. Exposed now so Phase-0 tests can model
    /// the policy boundary without a live fetcher.
    pub fn record_external(
        &mut self,
        url: &str,
        blob: ResolvedBlob,
    ) -> Result<ResolvedBlob, MultimodalError> {
        if !self.policy.allow_external_urls {
            metrics::record_multimodal_resolve("http_url", "blocked");
            return Err(MultimodalError::ExternalUrlBlocked(
                "external URL inlining is disabled on this route".into(),
            ));
        }
        self.charge_against_ceiling(blob.size())?;
        metrics::record_multimodal_resolve("http_url", "success");
        self.cache.insert(url.to_string(), blob.clone());
        Ok(blob)
    }

    /// Fetch an external `http(s)://` URL via the SSRF-hardened
    /// fetcher, charge the bytes against the per-request ceiling,
    /// and cache by URL for in-request dedup. Returns the raw bytes
    /// and the detected image format string (`png` / `jpeg` /
    /// `gif` / `webp`).
    ///
    /// `fetcher` is the per-process shared client; `None` (or a
    /// missing fetcher when the route allows external URLs) is a
    /// configuration error that surfaces as
    /// [`MultimodalError::Storage`] so the operator notices a
    /// missing boot-time wiring.
    pub async fn fetch_external(
        &mut self,
        url: &str,
        fetcher: Option<&std::sync::Arc<crate::multimodal::ExternalFetcher>>,
    ) -> Result<(bytes::Bytes, &'static str), MultimodalError> {
        if !self.policy.allow_external_urls {
            metrics::record_multimodal_resolve("http_url", "blocked");
            return Err(MultimodalError::ExternalUrlBlocked(
                "external URL inlining is disabled on this route".into(),
            ));
        }
        // Cached within this request? Reuse the bytes.
        if let Some(cached) = self.cache.get(url) {
            metrics::record_multimodal_resolve("http_url", "cache_hit");
            // Format is recovered from media_type since the cache
            // entry stores both. The adapter only needs the trailing
            // segment, not the full IANA type.
            let fmt = match cached.media_type.as_str() {
                "image/png" => "png",
                "image/jpeg" => "jpeg",
                "image/gif" => "gif",
                "image/webp" => "webp",
                _ => "png",
            };
            return Ok((cached.bytes.clone(), fmt));
        }
        let fetcher = fetcher.ok_or_else(|| {
            MultimodalError::Storage(
                "external image fetch requested but no fetcher is wired (boot config gap)".into(),
            )
        })?;
        let start = std::time::Instant::now();
        let (bytes, format) = fetcher.fetch(url).await?;
        let size = bytes.len() as u64;
        self.charge_against_ceiling(size)?;
        let media_type = format!("image/{format}");
        let blob = ResolvedBlob {
            media_type,
            bytes: bytes.clone(),
        };
        self.cache.insert(url.to_string(), blob);
        metrics::observe_multimodal_resolve_duration("http_url", start.elapsed().as_secs_f64());
        metrics::record_multimodal_resolve("http_url", "success");
        Ok((bytes, format))
    }

    fn charge_against_ceiling(&mut self, next: u64) -> Result<(), MultimodalError> {
        let ceiling = self.policy.max_inline_bytes_per_request;
        let projected = self.inlined_bytes.saturating_add(next);
        if projected > ceiling {
            metrics::record_multimodal_resolve("file_id", "too_large");
            return Err(MultimodalError::TooLarge {
                actual: self.inlined_bytes,
                next,
                ceiling,
            });
        }
        self.inlined_bytes = projected;
        Ok(())
    }
}

/// Best-effort media type extraction from a [`FileObject`].
/// `FileObject` doesn't carry an explicit Content-Type field today,
/// so we sniff from the filename extension; adapters that need a
/// definitive type will magic-bytes-detect from the bytes
/// themselves.
fn media_type_from_file_object(obj: &llmrails_core::types::files::FileObject) -> String {
    let lower = obj.filename.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png".into()
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg".into()
    } else if lower.ends_with(".gif") {
        "image/gif".into()
    } else if lower.ends_with(".webp") {
        "image/webp".into()
    } else if lower.ends_with(".pdf") {
        "application/pdf".into()
    } else {
        // Empty string is a "ask the adapter to sniff" signal.
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::LocalFileStore;
    use std::sync::Arc;

    async fn upload(
        store: &dyn FileStore,
        filename: &str,
        bytes: &[u8],
        api_key_id: Option<&str>,
    ) -> String {
        let obj = store
            .put(
                filename.to_string(),
                "vision".to_string(),
                Bytes::copy_from_slice(bytes),
                api_key_id.map(String::from),
            )
            .await
            .unwrap();
        obj.id
    }

    fn policy_with_ceiling(bytes: u64) -> RouteMultimodal {
        RouteMultimodal {
            enabled: true,
            max_inline_bytes_per_request: bytes,
            allow_external_urls: true,
            allow_file_refs: true,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_happy_path_returns_bytes_and_media_type() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "cat.png", b"\x89PNG fake", Some("key-1")).await;

        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        let blob = resolver
            .resolve_file(&id, "key-1", store.as_ref())
            .await
            .unwrap();
        assert_eq!(blob.bytes.as_ref(), b"\x89PNG fake");
        assert_eq!(blob.media_type, "image/png");
        assert_eq!(resolver.inlined_bytes(), 9);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_dedups_within_request() {
        // Same file_id read twice in one request must read the store
        // once and reuse the cached blob on the second call. We
        // assert "read once" indirectly: second call must NOT bump
        // the inlined byte counter.
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "x.png", b"\x89PNG", Some("key-1")).await;
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        let _ = resolver
            .resolve_file(&id, "key-1", store.as_ref())
            .await
            .unwrap();
        let _ = resolver
            .resolve_file(&id, "key-1", store.as_ref())
            .await
            .unwrap();
        assert_eq!(
            resolver.inlined_bytes(),
            4,
            "second call must not double-charge"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_cross_key_forbidden() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "secret.pdf", b"%PDF-1.4", Some("key-owner")).await;
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        let err = resolver
            .resolve_file(&id, "key-attacker", store.as_ref())
            .await
            .unwrap_err();
        assert!(matches!(err, MultimodalError::Forbidden(_)));
        // Forbidden must not be charged against the byte ceiling —
        // we never copied the bytes.
        assert_eq!(resolver.inlined_bytes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_missing_id_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        let err = resolver
            .resolve_file("file-does-not-exist", "key-1", store.as_ref())
            .await
            .unwrap_err();
        assert!(matches!(err, MultimodalError::NotFound(_)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_respects_ceiling_and_doesnt_charge_on_reject() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        // 10-byte payload, ceiling 8 → rejected.
        let id = upload(store.as_ref(), "big.png", b"0123456789", Some("key-1")).await;
        let mut resolver = FileResolver::new(policy_with_ceiling(8));
        let err = resolver
            .resolve_file(&id, "key-1", store.as_ref())
            .await
            .unwrap_err();
        assert!(matches!(err, MultimodalError::TooLarge { .. }));
        assert_eq!(resolver.inlined_bytes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_ceiling_accumulates_across_distinct_files() {
        // Two 6-byte files; ceiling 10 → second one trips the limit.
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let a = upload(store.as_ref(), "a.png", b"AAAAAA", Some("key-1")).await;
        let b = upload(store.as_ref(), "b.png", b"BBBBBB", Some("key-1")).await;
        let mut resolver = FileResolver::new(policy_with_ceiling(10));
        resolver
            .resolve_file(&a, "key-1", store.as_ref())
            .await
            .unwrap();
        let err = resolver
            .resolve_file(&b, "key-1", store.as_ref())
            .await
            .unwrap_err();
        assert!(matches!(err, MultimodalError::TooLarge { .. }));
        // First file's bytes are still on the running total.
        assert_eq!(resolver.inlined_bytes(), 6);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_refs_disabled_short_circuits() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "x.png", b"abc", Some("key-1")).await;
        let mut policy = policy_with_ceiling(1024);
        policy.allow_file_refs = false;
        let mut resolver = FileResolver::new(policy);
        let err = resolver
            .resolve_file(&id, "key-1", store.as_ref())
            .await
            .unwrap_err();
        assert!(matches!(err, MultimodalError::FileRefsDisabled));
        // Disabled means we never opened the file; counters
        // must stay at zero.
        assert_eq!(resolver.inlined_bytes(), 0);
    }

    #[test]
    fn record_external_respects_policy() {
        let mut policy = policy_with_ceiling(1024);
        policy.allow_external_urls = false;
        let mut resolver = FileResolver::new(policy);
        let err = resolver
            .record_external(
                "https://example.test/x.png",
                ResolvedBlob {
                    media_type: "image/png".into(),
                    bytes: Bytes::from_static(b"abc"),
                },
            )
            .unwrap_err();
        assert!(matches!(err, MultimodalError::ExternalUrlBlocked(_)));
    }

    #[test]
    fn record_external_charges_ceiling() {
        let mut resolver = FileResolver::new(policy_with_ceiling(2));
        let err = resolver
            .record_external(
                "https://example.test/x.png",
                ResolvedBlob {
                    media_type: "image/png".into(),
                    bytes: Bytes::from_static(b"abc"),
                },
            )
            .unwrap_err();
        assert!(matches!(err, MultimodalError::TooLarge { .. }));
    }

    #[test]
    fn media_type_sniffed_from_filename_extension() {
        use llmrails_core::types::files::FileObject;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let mk = |name: &str| FileObject {
            id: "file-1".into(),
            object: "file".into(),
            bytes: 0,
            created_at: now,
            filename: name.into(),
            purpose: "vision".into(),
            status: "uploaded".into(),
            status_details: None,
            created_by_api_key_id: None,
        };
        assert_eq!(media_type_from_file_object(&mk("a.PNG")), "image/png");
        assert_eq!(media_type_from_file_object(&mk("a.jpeg")), "image/jpeg");
        assert_eq!(media_type_from_file_object(&mk("a.gif")), "image/gif");
        assert_eq!(media_type_from_file_object(&mk("a.webp")), "image/webp");
        assert_eq!(media_type_from_file_object(&mk("a.pdf")), "application/pdf");
        // Unknown extensions return empty so the adapter sniffs.
        assert_eq!(media_type_from_file_object(&mk("a.bin")), "");
    }
}
