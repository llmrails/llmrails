//! SQLite-backed batch job store.
//!
//! Mirrors the design of [`crate::events::outbox`]: a single
//! [`rusqlite::Connection`] behind `Arc<Mutex<_>>`, every operation
//! wrapped in `tokio::task::spawn_blocking`. `journal_mode=WAL` +
//! `synchronous=NORMAL` give the same billing-grade durability story
//! used by the event outbox — committed rows survive a process crash.
//!
//! The store is the source of truth for *gateway-issued* batch ids.
//! The provider has its own id for the same job (`upstream_id`),
//! recorded on the row so a future poller can fetch status by either.
//!
//! Scope is per-process: each pod has its own SQLite file. For
//! cluster-wide visibility a Postgres backend would slot in behind
//! the [`BatchStore`] trait — same shape as the event-sink layer.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use super::types::BatchJob;

/// Local crash-durable store for batch jobs. Cheap to clone; clones
/// share one underlying SQLite connection serialized by a mutex.
#[derive(Clone)]
pub struct BatchStore {
    inner: Arc<Mutex<Connection>>,
}

impl BatchStore {
    /// Open or create the store at `path`. Idempotent schema
    /// bootstrap; safe to call on every boot.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let conn = Connection::open(path)
            .with_context(|| format!("opening batch store at {}", path.display()))?;
        Self::bootstrap(conn, false)
    }

    /// In-memory variant for tests. Does not survive across `BatchStore`
    /// instances — use [`open`] for crash-recovery testing.
    pub fn open_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("opening in-memory batch store")?;
        Self::bootstrap(conn, true)
    }

    fn bootstrap(conn: Connection, in_memory: bool) -> Result<Self> {
        if !in_memory {
            conn.pragma_update(None, "journal_mode", "WAL")
                .context("set journal_mode=WAL")?;
        }
        conn.pragma_update(None, "synchronous", "NORMAL")
            .context("set synchronous=NORMAL")?;

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS batches (\
                 id TEXT PRIMARY KEY,\
                 api_key_id TEXT NOT NULL,\
                 provider TEXT NOT NULL,\
                 status TEXT NOT NULL,\
                 upstream_id TEXT,\
                 payload BLOB NOT NULL,\
                 created_unix_ms INTEGER NOT NULL,\
                 updated_unix_ms INTEGER NOT NULL\
             );\
             CREATE INDEX IF NOT EXISTS batches_api_key_idx ON batches(api_key_id, created_unix_ms DESC);\
             CREATE INDEX IF NOT EXISTS batches_status_idx ON batches(status);",
        )
        .context("bootstrap batch store schema")?;

        Ok(Self {
            inner: Arc::new(Mutex::new(conn)),
        })
    }

    /// Insert a freshly-created job. Returns an error if the id
    /// collides — callers should always pass a brand-new id from
    /// [`BatchJob::new_id`].
    pub async fn insert(&self, job: BatchJob) -> Result<()> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let conn = inner.lock().expect("batch store mutex poisoned");
            let payload =
                serde_json::to_vec(&job).context("serialize batch job to store payload")?;
            let created = ms(job.created_at);
            let updated = ms(job.updated_at);
            let status = job.status.as_str();
            conn.execute(
                "INSERT INTO batches (id, api_key_id, provider, status, upstream_id, payload, created_unix_ms, updated_unix_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    job.id,
                    job.api_key_id,
                    job.provider,
                    status,
                    job.upstream_id,
                    payload,
                    created,
                    updated,
                ],
            )
            .context("execute batch insert")?;
            Ok(())
        })
        .await
        .context("batch insert join")?
    }

    /// Replace an existing row. The serialised payload + denormalised
    /// columns (status, upstream_id, updated_unix_ms) are refreshed
    /// atomically so lookups by either column see a consistent row.
    /// Returns an error if no row exists for `job.id`.
    pub async fn update(&self, job: BatchJob) -> Result<()> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let conn = inner.lock().expect("batch store mutex poisoned");
            let payload =
                serde_json::to_vec(&job).context("serialize batch job to store payload")?;
            let updated = ms(job.updated_at);
            let status = job.status.as_str();
            let n = conn
                .execute(
                    "UPDATE batches SET status=?1, upstream_id=?2, payload=?3, updated_unix_ms=?4 WHERE id=?5",
                    params![status, job.upstream_id, payload, updated, job.id],
                )
                .context("execute batch update")?;
            if n == 0 {
                anyhow::bail!("batch job not found for update: {}", job.id);
            }
            Ok(())
        })
        .await
        .context("batch update join")?
    }

    /// Fetch one row by gateway-issued id. Returns `None` if absent.
    pub async fn get(&self, id: &str) -> Result<Option<BatchJob>> {
        let inner = self.inner.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || -> Result<Option<BatchJob>> {
            let conn = inner.lock().expect("batch store mutex poisoned");
            let payload: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT payload FROM batches WHERE id=?1",
                    params![id],
                    |row| row.get::<_, Vec<u8>>(0),
                )
                .optional()
                .context("query batch get")?;
            payload
                .map(|p| {
                    serde_json::from_slice(&p).with_context(|| format!("decode batch row id={id}"))
                })
                .transpose()
        })
        .await
        .context("batch get join")?
    }

    /// Paginated list scoped to a single API key. Newest first. The
    /// `after` cursor is the id of the last row of the previous page;
    /// when set we return rows strictly older than `after`'s
    /// `created_unix_ms`.
    pub async fn list(
        &self,
        api_key_id: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<BatchJob>> {
        let inner = self.inner.clone();
        let api_key_id = api_key_id.to_string();
        let after = after.map(|s| s.to_string());
        let limit = limit.clamp(1, 100) as i64;
        tokio::task::spawn_blocking(move || -> Result<Vec<BatchJob>> {
            let conn = inner.lock().expect("batch store mutex poisoned");
            let cutoff_ms: Option<i64> = match after.as_deref() {
                Some(cursor) => conn
                    .query_row(
                        "SELECT created_unix_ms FROM batches WHERE id=?1",
                        params![cursor],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()
                    .context("query cursor created_unix_ms")?,
                None => None,
            };
            let rows: Vec<Vec<u8>> = if let Some(ms) = cutoff_ms {
                let mut stmt = conn
                    .prepare(
                        "SELECT payload FROM batches WHERE api_key_id=?1 AND created_unix_ms < ?2 \
                         ORDER BY created_unix_ms DESC LIMIT ?3",
                    )
                    .context("prepare list-after")?;
                stmt.query_map(params![api_key_id, ms, limit], |row| {
                    row.get::<_, Vec<u8>>(0)
                })
                .context("query list-after")?
                .collect::<rusqlite::Result<Vec<_>>>()
                .context("collect list-after rows")?
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT payload FROM batches WHERE api_key_id=?1 \
                         ORDER BY created_unix_ms DESC LIMIT ?2",
                    )
                    .context("prepare list")?;
                stmt.query_map(params![api_key_id, limit], |row| row.get::<_, Vec<u8>>(0))
                    .context("query list")?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .context("collect list rows")?
            };
            rows.into_iter()
                .map(|p| serde_json::from_slice(&p).context("decode batch list row"))
                .collect()
        })
        .await
        .context("batch list join")?
    }

    /// Every job not in a terminal status. Used on boot by the poller
    /// to re-attach work that survived a restart.
    pub async fn list_active(&self) -> Result<Vec<BatchJob>> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<BatchJob>> {
            let conn = inner.lock().expect("batch store mutex poisoned");
            // Terminal statuses excluded explicitly so a future enum
            // variant doesn't get silently dropped from the active set
            // by an `IN` clause that drifts out of sync.
            let mut stmt = conn
                .prepare(
                    "SELECT payload FROM batches \
                     WHERE status NOT IN ('completed','failed','cancelled','expired') \
                     ORDER BY created_unix_ms ASC",
                )
                .context("prepare list_active")?;
            stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))
                .context("query list_active")?
                .collect::<rusqlite::Result<Vec<Vec<u8>>>>()
                .context("collect list_active rows")?
                .into_iter()
                .map(|p| serde_json::from_slice(&p).context("decode list_active row"))
                .collect()
        })
        .await
        .context("batch list_active join")?
    }

    /// Total row count. Metrics + admin surfacing.
    pub async fn len(&self) -> Result<u64> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || -> Result<u64> {
            let conn = inner.lock().expect("batch store mutex poisoned");
            let n: i64 = conn
                .query_row("SELECT COUNT(*) FROM batches", [], |row| row.get(0))
                .context("query batch count")?;
            Ok(n.max(0) as u64)
        })
        .await
        .context("batch len join")?
    }
}

fn ms(t: std::time::SystemTime) -> i64 {
    t.duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use tempfile::tempdir;

    use super::*;
    use crate::batches::types::{BatchEndpoint, BatchStatus, CompletionWindow, RequestCounts};

    fn sample_job(id: &str, api_key: &str) -> BatchJob {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        BatchJob {
            id: id.to_string(),
            upstream_id: None,
            provider: "openai".into(),
            api_key_id: api_key.into(),
            endpoint: BatchEndpoint::ChatCompletions,
            completion_window: CompletionWindow::default(),
            input_file_id: "file-input".into(),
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
            expires_at: now + Duration::from_secs(86_400),
            errors: Vec::new(),
        }
    }

    #[tokio::test]
    async fn insert_then_get_round_trip() {
        let store = BatchStore::open_memory().unwrap();
        let job = sample_job("llmrails-batch-a", "key-1");
        store.insert(job.clone()).await.unwrap();
        let loaded = store.get(&job.id).await.unwrap().expect("row present");
        assert_eq!(loaded.id, job.id);
        assert_eq!(loaded.api_key_id, "key-1");
        assert_eq!(loaded.status, BatchStatus::Validating);
    }

    #[tokio::test]
    async fn get_missing_returns_none() {
        let store = BatchStore::open_memory().unwrap();
        assert!(store.get("no-such-id").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn update_replaces_status_and_payload() {
        let store = BatchStore::open_memory().unwrap();
        let mut job = sample_job("llmrails-batch-b", "key-1");
        store.insert(job.clone()).await.unwrap();
        job.transition(BatchStatus::InProgress, SystemTime::now())
            .unwrap();
        job.upstream_id = Some("batch_upstream-xyz".into());
        store.update(job.clone()).await.unwrap();
        let loaded = store.get(&job.id).await.unwrap().unwrap();
        assert_eq!(loaded.status, BatchStatus::InProgress);
        assert_eq!(loaded.upstream_id.as_deref(), Some("batch_upstream-xyz"));
        assert!(loaded.in_progress_at.is_some());
    }

    #[tokio::test]
    async fn update_unknown_id_is_error() {
        let store = BatchStore::open_memory().unwrap();
        let job = sample_job("ghost", "key-1");
        let err = store.update(job).await.unwrap_err();
        assert!(err.to_string().contains("not found"));
    }

    #[tokio::test]
    async fn list_is_per_key_and_newest_first() {
        let store = BatchStore::open_memory().unwrap();
        // Insert into both keys, with deliberately ordered created_at
        // so newest-first ordering is testable without sleep.
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (i, (id, key)) in [
            ("a-old", "key-A"),
            ("b-mid", "key-A"),
            ("c-new", "key-A"),
            ("x", "key-B"),
        ]
        .iter()
        .enumerate()
        {
            let mut job = sample_job(id, key);
            job.created_at = base + Duration::from_secs(i as u64);
            job.updated_at = job.created_at;
            store.insert(job).await.unwrap();
        }
        let listed = store.list("key-A", None, 10).await.unwrap();
        let ids: Vec<&str> = listed.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(ids, vec!["c-new", "b-mid", "a-old"]);

        // Pagination: cursor at "b-mid" returns rows strictly older.
        let page2 = store.list("key-A", Some("b-mid"), 10).await.unwrap();
        let ids2: Vec<&str> = page2.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(ids2, vec!["a-old"]);
    }

    #[tokio::test]
    async fn list_active_excludes_terminal() {
        let store = BatchStore::open_memory().unwrap();
        let mut a = sample_job("a", "key");
        let mut b = sample_job("b", "key");
        let mut c = sample_job("c", "key");
        let mut d = sample_job("d", "key");
        a.status = BatchStatus::Validating;
        b.status = BatchStatus::InProgress;
        c.status = BatchStatus::Completed;
        d.status = BatchStatus::Failed;
        for job in [&a, &b, &c, &d] {
            store.insert(job.clone()).await.unwrap();
        }
        let active = store.list_active().await.unwrap();
        let mut ids: Vec<&str> = active.iter().map(|j| j.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, vec!["a", "b"]);
    }

    #[tokio::test]
    async fn rows_survive_close_and_reopen() {
        // The crash-recovery contract: a row inserted before a fake
        // crash must reload at the original id with original status.
        let dir = tempdir().unwrap();
        let path = dir.path().join("batches.sqlite");
        let id = "llmrails-batch-persist";
        {
            let store = BatchStore::open(&path).unwrap();
            store.insert(sample_job(id, "key-1")).await.unwrap();
        }
        let reopened = BatchStore::open(&path).unwrap();
        let job = reopened.get(id).await.unwrap().expect("row reloaded");
        assert_eq!(job.api_key_id, "key-1");
        assert_eq!(job.status, BatchStatus::Validating);
    }

    #[tokio::test]
    async fn len_reflects_inserts() {
        let store = BatchStore::open_memory().unwrap();
        assert_eq!(store.len().await.unwrap(), 0);
        store.insert(sample_job("a", "k")).await.unwrap();
        store.insert(sample_job("b", "k")).await.unwrap();
        assert_eq!(store.len().await.unwrap(), 2);
    }
}
