//! Per-key cache of Gemini Files API uploads.
//!
//! Phase 3b avoids re-uploading the same content for the same caller
//! by keying on (`principal_api_key_id`, `sha256(bytes)`). Cache
//! entries older than 47 hours are treated as stale and pruned at
//! lookup time — Gemini auto-deletes uploaded files after 48 hours,
//! so 47h gives an hour of headroom for clock drift and propagation.
//!
//! Cache key includes the caller's principal (not the upstream
//! provider) so two callers uploading the same blob don't see each
//! other's cached URIs via timing. Single-tenant deployments have
//! exactly one principal and the cache behaves identically to a
//! provider-scoped one.

use std::time::{Duration, SystemTime};

use dashmap::DashMap;

use super::gemini_files::GeminiUploadResult;

const TTL: Duration = Duration::from_secs(47 * 60 * 60);

/// Composite key — principal + content-hash. Two different callers
/// uploading identical bytes don't share the cached fileUri.
#[derive(Hash, PartialEq, Eq, Clone)]
struct CacheKey {
    principal_api_key_id: String,
    content_sha256: [u8; 32],
}

#[derive(Clone)]
struct CachedUpload {
    file_uri: String,
    mime_type: String,
    uploaded_at: SystemTime,
}

/// View returned to callers so the cache can't be mutated through
/// it. `file_uri` + `mime_type` are the only fields a caller needs
/// to substitute into a request body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedUploadView {
    pub file_uri: String,
    pub mime_type: String,
}

#[derive(Default)]
pub struct GeminiFilesCache {
    entries: DashMap<CacheKey, CachedUpload>,
}

impl GeminiFilesCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Look up a cached upload. Returns `None` on miss or on a
    /// stale entry; stale entries are evicted from the map so the
    /// next caller doesn't see them either.
    pub fn lookup(
        &self,
        principal_api_key_id: &str,
        content_sha256: &[u8; 32],
    ) -> Option<CachedUploadView> {
        let key = CacheKey {
            principal_api_key_id: principal_api_key_id.to_string(),
            content_sha256: *content_sha256,
        };
        let stale = self
            .entries
            .get(&key)
            .map(|entry| {
                let age = SystemTime::now()
                    .duration_since(entry.uploaded_at)
                    .unwrap_or(Duration::ZERO);
                age >= TTL
            })
            .unwrap_or(false);
        if stale {
            self.entries.remove(&key);
            return None;
        }
        self.entries.get(&key).map(|entry| CachedUploadView {
            file_uri: entry.file_uri.clone(),
            mime_type: entry.mime_type.clone(),
        })
    }

    pub fn record(
        &self,
        principal_api_key_id: &str,
        content_sha256: [u8; 32],
        result: &GeminiUploadResult,
    ) {
        let key = CacheKey {
            principal_api_key_id: principal_api_key_id.to_string(),
            content_sha256,
        };
        self.entries.insert(
            key,
            CachedUpload {
                file_uri: result.file_uri.clone(),
                mime_type: result.mime_type.clone(),
                uploaded_at: result.uploaded_at,
            },
        );
    }

    /// Test-only: insert an entry with a backdated `uploaded_at`.
    /// Lets stale-eviction tests exercise the TTL boundary without
    /// sleeping.
    #[cfg(test)]
    pub(crate) fn record_with_timestamp(
        &self,
        principal_api_key_id: &str,
        content_sha256: [u8; 32],
        result: &GeminiUploadResult,
        uploaded_at: SystemTime,
    ) {
        let key = CacheKey {
            principal_api_key_id: principal_api_key_id.to_string(),
            content_sha256,
        };
        self.entries.insert(
            key,
            CachedUpload {
                file_uri: result.file_uri.clone(),
                mime_type: result.mime_type.clone(),
                uploaded_at,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn sha(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    fn result(uri: &str) -> GeminiUploadResult {
        GeminiUploadResult {
            file_uri: uri.into(),
            mime_type: "image/png".into(),
            uploaded_at: SystemTime::now(),
        }
    }

    #[test]
    fn lookup_returns_fresh_entry() {
        let cache = GeminiFilesCache::new();
        let hash = sha(1);
        cache.record("p-1", hash, &result("uri-1"));
        let got = cache.lookup("p-1", &hash).unwrap();
        assert_eq!(got.file_uri, "uri-1");
        assert_eq!(got.mime_type, "image/png");
    }

    #[test]
    fn lookup_evicts_stale_entry_past_47h() {
        let cache = GeminiFilesCache::new();
        let hash = sha(2);
        let stale_ts = SystemTime::now() - Duration::from_secs(47 * 60 * 60 + 60);
        cache.record_with_timestamp("p-1", hash, &result("uri-stale"), stale_ts);
        assert!(cache.lookup("p-1", &hash).is_none());
        // Second lookup proves the eviction stuck — the entry isn't
        // sitting around waiting to surface to the next caller.
        assert!(cache.lookup("p-1", &hash).is_none());
    }

    #[test]
    fn lookup_returns_none_on_miss() {
        let cache = GeminiFilesCache::new();
        assert!(cache.lookup("p-1", &sha(99)).is_none());
    }

    #[test]
    fn record_overwrites_existing_entry() {
        let cache = GeminiFilesCache::new();
        let hash = sha(3);
        cache.record("p-1", hash, &result("uri-old"));
        cache.record("p-1", hash, &result("uri-new"));
        assert_eq!(cache.lookup("p-1", &hash).unwrap().file_uri, "uri-new");
    }

    #[test]
    fn cross_principal_isolation_no_cross_caller_hit() {
        let cache = GeminiFilesCache::new();
        let hash = sha(4);
        cache.record("alice", hash, &result("alice-uri"));
        // Same bytes, different caller — no cache hit.
        assert!(cache.lookup("bob", &hash).is_none());
        // Alice still sees her cached entry.
        assert_eq!(cache.lookup("alice", &hash).unwrap().file_uri, "alice-uri");
    }

    #[test]
    fn concurrent_lookups_safe() {
        // Smoke test: DashMap survives concurrent traffic without
        // panicking and produces consistent results.
        let cache = Arc::new(GeminiFilesCache::new());
        let hash = sha(5);
        cache.record("p-1", hash, &result("uri-1"));
        let mut handles = Vec::new();
        for _ in 0..16 {
            let cache = cache.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..200 {
                    let got = cache.lookup("p-1", &hash);
                    assert!(got.is_some(), "concurrent lookup lost the entry");
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
    }
}
