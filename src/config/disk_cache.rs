//! Last-known-good on-disk cache for the etcd config provider.
//!
//! Two roles:
//!
//! 1. **Snapshot writer.** Every successful `get_all_raw(prefix)`
//!    against etcd serializes the raw entries to a single JSON file
//!    on disk. Live-mode operation is unchanged otherwise — the disk
//!    write happens *after* the data has already been served, so a
//!    slow filesystem can't push back on the admin API.
//!
//! 2. **Boot fallback reader.** When the gateway boots and the etcd
//!    connect retries exhaust, the provider checks for a snapshot.
//!    If one is present, the gateway transitions to "degraded" mode:
//!    reads are served from the snapshot, writes are rejected with a
//!    stable error string the admin API turns into a 5xx. This keeps
//!    the proxy hot path serving traffic during an etcd outage that
//!    happens to coincide with a pod restart — the most common
//!    real-world failure shape we want to defend against.
//!
//! Disk layout (under the operator-supplied `disk_cache_dir`):
//!
//! ```text
//! disk_cache_dir/
//! ├── manifest.json           — version stamp, last-write timestamp
//! └── snapshots/
//!     ├── <safe-prefix-1>.json  — Vec<DiskEntry>
//!     ├── <safe-prefix-2>.json
//!     └── …
//! ```
//!
//! The prefix is sanitised to a stable filename so the same prefix
//! always lands on the same file across boots. Atomic replace via
//! tempfile + rename so a crash mid-write leaves the previous
//! snapshot intact.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD as B64};
use serde::{Deserialize, Serialize};

use crate::config::GetEntry;

/// Bumped whenever the on-disk layout changes incompatibly. The
/// loader rejects a snapshot whose version doesn't match — better to
/// re-fail-fast at boot than to silently misinterpret stale data.
const CURRENT_VERSION: u32 = 1;

/// Filename for the manifest the loader checks before consuming any
/// snapshot file. Keeps version drift detection in one place.
const MANIFEST_FILE: &str = "manifest.json";
/// Subdirectory holding the per-prefix entry files.
const SNAPSHOTS_SUBDIR: &str = "snapshots";

/// On-disk envelope written next to every snapshot subfolder.
/// Allows the loader to reject mismatched layouts cleanly.
#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    version: u32,
    /// Wall-clock unix seconds at which the most recent snapshot was
    /// written. Surfaces via the admin observability summary so
    /// operators can see how stale the degraded-mode data is.
    updated_unix: u64,
}

/// One entry in a snapshot. Mirrors [`GetEntry<Vec<u8>>`] but
/// base64-encodes the raw value so the on-disk JSON survives values
/// that aren't valid UTF-8. Etcd values are arbitrary bytes — most
/// of llmrails's entities are JSON, but the schema is per-entity, so
/// the cache layer treats them as opaque.
#[derive(Debug, Serialize, Deserialize, Clone)]
struct DiskEntry {
    key: String,
    /// Base64-encoded raw value bytes.
    value_b64: String,
    create_revision: i64,
    mod_revision: i64,
}

impl DiskEntry {
    fn from_get_entry(entry: &GetEntry<Vec<u8>>) -> Self {
        Self {
            key: entry.key.clone(),
            value_b64: B64.encode(&entry.value),
            create_revision: entry.create_revision,
            mod_revision: entry.mod_revision,
        }
    }

    fn into_get_entry(self) -> Result<GetEntry<Vec<u8>>> {
        let value = B64.decode(&self.value_b64).with_context(|| {
            format!("base64 decode failed for snapshot entry key={}", self.key)
        })?;
        Ok(GetEntry {
            key: self.key,
            value,
            create_revision: self.create_revision,
            mod_revision: self.mod_revision,
        })
    }
}

/// Translate an etcd prefix (which may contain slashes and other
/// path-hostile characters) into a stable filename. The mapping is
/// deterministic so subsequent snapshots overwrite the same file.
fn sanitise_prefix(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + 5);
    if prefix.is_empty() {
        out.push_str("__root__");
    } else {
        for c in prefix.chars() {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                out.push(c);
            } else {
                out.push('_');
            }
        }
        // Strip leading underscores so an etcd prefix like
        // `/llmrails/models/` doesn't become `_llmrails_models_`
        // which has a few too many low-information characters at
        // the front.
        let trimmed = out.trim_start_matches('_');
        if trimmed.is_empty() {
            out = "__root__".to_string();
        } else {
            out = trimmed.to_string();
        }
    }
    out.push_str(".json");
    out
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join(MANIFEST_FILE)
}

fn snapshot_path(dir: &Path, prefix: &str) -> PathBuf {
    dir.join(SNAPSHOTS_SUBDIR).join(sanitise_prefix(prefix))
}

/// Atomically write `bytes` to `target` by staging through a tempfile
/// in the same directory and renaming. Crash-safe modulo filesystem
/// rename atomicity (a property all major filesystems llmrails
/// supports — ext4, xfs, apfs, NTFS — provide for files on the same
/// device).
fn atomic_write(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create parent dir for {target:?}"))?;
    }
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp_path: PathBuf = tmp.into();
    {
        let mut f = fs::File::create(&tmp_path)
            .with_context(|| format!("open tempfile {tmp_path:?}"))?;
        f.write_all(bytes)
            .with_context(|| format!("write tempfile {tmp_path:?}"))?;
        f.sync_all().ok();
    }
    fs::rename(&tmp_path, target)
        .with_context(|| format!("rename {tmp_path:?} -> {target:?}"))?;
    Ok(())
}

/// Persist a complete `get_all_raw` result for `prefix` into the
/// cache directory. Replaces any previous snapshot for the same
/// prefix atomically. Updates the manifest's `updated_unix`.
pub fn save_snapshot(
    dir: &Path,
    prefix: &str,
    entries: &[GetEntry<Vec<u8>>],
) -> Result<()> {
    let path = snapshot_path(dir, prefix);
    let disk_entries: Vec<DiskEntry> = entries.iter().map(DiskEntry::from_get_entry).collect();
    let body = serde_json::to_vec(&disk_entries)
        .with_context(|| format!("serialize snapshot for prefix {prefix:?}"))?;
    atomic_write(&path, &body)?;

    // Refresh the manifest so the boot-time reader can prove the
    // directory is one we wrote ourselves at a known version.
    let manifest = Manifest {
        version: CURRENT_VERSION,
        updated_unix: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    };
    let manifest_bytes = serde_json::to_vec(&manifest).context("serialize manifest")?;
    atomic_write(&manifest_path(dir), &manifest_bytes)?;
    Ok(())
}

/// Load a previously-written snapshot for `prefix`. Returns
/// `Ok(None)` when no snapshot exists OR when the on-disk manifest
/// version doesn't match the current build — both are "no usable
/// cache" rather than hard errors, so the caller can surface a
/// readable failure instead.
pub fn load_snapshot(
    dir: &Path,
    prefix: &str,
) -> Result<Option<Vec<GetEntry<Vec<u8>>>>> {
    if !manifest_is_current(dir)? {
        return Ok(None);
    }
    let path = snapshot_path(dir, prefix);
    if !path.exists() {
        return Ok(None);
    }
    let body =
        fs::read(&path).with_context(|| format!("read snapshot file {path:?}"))?;
    let raw: Vec<DiskEntry> = serde_json::from_slice(&body)
        .with_context(|| format!("deserialize snapshot file {path:?}"))?;
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        out.push(entry.into_get_entry()?);
    }
    Ok(Some(out))
}

/// True when the directory holds a manifest at the current version,
/// which is the precondition for trusting any snapshot file.
fn manifest_is_current(dir: &Path) -> Result<bool> {
    let path = manifest_path(dir);
    if !path.exists() {
        return Ok(false);
    }
    let body =
        fs::read(&path).with_context(|| format!("read manifest {path:?}"))?;
    let manifest: Manifest = match serde_json::from_slice(&body) {
        Ok(m) => m,
        Err(_) => return Ok(false),
    };
    Ok(manifest.version == CURRENT_VERSION)
}

/// Wall-clock age of the most recent snapshot in this directory, in
/// seconds. `None` when no manifest exists. Used by the admin
/// observability endpoint to flag stale degraded-mode data.
#[allow(dead_code)]
pub fn snapshot_age_secs(dir: &Path) -> Result<Option<u64>> {
    let path = manifest_path(dir);
    if !path.exists() {
        return Ok(None);
    }
    let body = fs::read(&path)?;
    let manifest: Manifest = serde_json::from_slice(&body)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Ok(Some(now.saturating_sub(manifest.updated_unix)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir() -> tempdir_like::TempDir {
        tempdir_like::TempDir::new().unwrap()
    }

    fn make_entry(key: &str, value: &[u8], rev: i64) -> GetEntry<Vec<u8>> {
        GetEntry {
            key: key.to_string(),
            value: value.to_vec(),
            create_revision: rev,
            mod_revision: rev,
        }
    }

    #[test]
    fn round_trip_preserves_entries() {
        let dir = tmpdir();
        let entries = vec![
            make_entry("/llmrails/models/m1", b"{\"x\":1}", 5),
            make_entry("/llmrails/models/m2", &[0xff, 0xfe, 0x00, 0x01], 6),
        ];
        save_snapshot(dir.path(), "/llmrails/models/", &entries).unwrap();

        let restored = load_snapshot(dir.path(), "/llmrails/models/")
            .unwrap()
            .expect("snapshot present");
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].key, "/llmrails/models/m1");
        assert_eq!(restored[0].value, b"{\"x\":1}".to_vec());
        assert_eq!(restored[0].mod_revision, 5);
        // Non-UTF-8 bytes survive the base64 layer.
        assert_eq!(restored[1].value, vec![0xff, 0xfe, 0x00, 0x01]);
    }

    #[test]
    fn load_returns_none_for_missing_snapshot() {
        let dir = tmpdir();
        // No snapshot ever written for this prefix.
        let got = load_snapshot(dir.path(), "/never/written").unwrap();
        assert!(got.is_none());
    }

    #[test]
    fn load_returns_none_when_manifest_absent() {
        let dir = tmpdir();
        // Hand-write a snapshot file but no manifest. Should treat
        // as "no cache" so we don't trust orphan data.
        let path = snapshot_path(dir.path(), "/llmrails/models/");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"[]").unwrap();
        let got = load_snapshot(dir.path(), "/llmrails/models/").unwrap();
        assert!(got.is_none());
    }

    #[test]
    fn load_returns_none_when_manifest_version_mismatch() {
        let dir = tmpdir();
        let entries = vec![make_entry("/k", b"v", 1)];
        save_snapshot(dir.path(), "/k", &entries).unwrap();

        // Bump the manifest version on disk; loader must reject.
        let path = manifest_path(dir.path());
        fs::write(
            &path,
            serde_json::to_vec(&Manifest {
                version: CURRENT_VERSION + 1,
                updated_unix: 0,
            })
            .unwrap(),
        )
        .unwrap();

        let got = load_snapshot(dir.path(), "/k").unwrap();
        assert!(got.is_none());
    }

    #[test]
    fn save_replaces_previous_snapshot_atomically() {
        let dir = tmpdir();
        save_snapshot(dir.path(), "/k", &[make_entry("/k/a", b"v1", 1)]).unwrap();
        save_snapshot(dir.path(), "/k", &[make_entry("/k/b", b"v2", 2)]).unwrap();

        let got = load_snapshot(dir.path(), "/k").unwrap().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].key, "/k/b");

        // No `*.tmp` leftovers from the atomic-write path.
        let listing: Vec<_> = fs::read_dir(dir.path().join(SNAPSHOTS_SUBDIR))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .collect();
        assert!(
            !listing.iter().any(|n| n.to_string_lossy().ends_with(".tmp")),
            "tempfile left behind: {listing:?}"
        );
    }

    #[test]
    fn sanitise_prefix_is_stable_and_path_safe() {
        let s = sanitise_prefix("/llmrails/models/");
        assert!(!s.contains('/'));
        assert!(s.ends_with(".json"));
        // Two calls with the same prefix must produce the same name
        // — the loader relies on this to find an existing snapshot.
        assert_eq!(s, sanitise_prefix("/llmrails/models/"));
    }

    #[test]
    fn sanitise_prefix_distinguishes_different_prefixes() {
        let a = sanitise_prefix("/llmrails/models/");
        let b = sanitise_prefix("/llmrails/apikeys/");
        assert_ne!(a, b);
    }

    #[test]
    fn sanitise_prefix_handles_empty_input() {
        let s = sanitise_prefix("");
        assert_eq!(s, "__root__.json");
    }

    #[test]
    fn snapshot_age_is_small_for_recent_write() {
        let dir = tmpdir();
        save_snapshot(dir.path(), "/k", &[make_entry("/k/a", b"v", 1)]).unwrap();
        let age = snapshot_age_secs(dir.path()).unwrap().unwrap();
        assert!(age < 5, "age too large: {age}");
    }

    #[test]
    fn snapshot_age_is_none_when_no_manifest() {
        let dir = tmpdir();
        let got = snapshot_age_secs(dir.path()).unwrap();
        assert!(got.is_none());
    }
}

// Inline tempdir helper to avoid pulling a new dependency just for
// tests. Single-threaded, single-use; cleans up on drop.
#[cfg(test)]
mod tempdir_like {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    static SEQ: AtomicU64 = AtomicU64::new(0);

    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new() -> std::io::Result<Self> {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let mut p = std::env::temp_dir();
            p.push(format!(
                "llmrails-disk-cache-test-{}-{}",
                std::process::id(),
                n
            ));
            fs::create_dir_all(&p)?;
            Ok(Self(p))
        }
        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
