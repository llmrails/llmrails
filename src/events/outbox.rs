//! SQLite-backed local outbox for the event bus.
//!
//! The bus drain task persists every batch of [`Event`]s to this
//! outbox *before* fan-out, so a process crash between hand-off and
//! sink-emit does not lose events. On boot, the bus replays anything
//! still in the outbox before resuming normal operation.
//!
//! The outbox is local to the process — each pod has its own SQLite
//! file. Multi-pod analytics still flow through the terminal
//! `PostgresEventSink`; this layer protects only the bus→sink
//! hand-off.
//!
//! Durability semantics: `journal_mode=WAL` + `synchronous=NORMAL`.
//! Committed transactions survive process crash (kernel buffers
//! flushed on commit) but not a disk-loss or kernel-panic between
//! commit and the next checkpoint. That's billing-grade, not
//! banking-grade, which matches the rest of the gateway's posture.
//!
//! `rusqlite::Connection` is `Send + !Sync`, so the connection is
//! wrapped in `Arc<Mutex<...>>` and every operation runs inside
//! `spawn_blocking`. The drain task is the only caller, so the
//! mutex sees no contention in steady state.
//!
//! Wire-up note: this module currently provides the storage layer
//! only. The bus rewrite that calls `push` → fan-out → `delete` and
//! replays on boot lands in B.2.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::{Context, Result};
use rusqlite::{Connection, params_from_iter};

use super::Event;

/// One row read out of the outbox.
///
/// `attempts` counts how many times the drain task has tried to fan
/// this entry out without successfully clearing it. Useful for
/// surfacing stuck rows in admin tooling and as the hook for
/// exponential-backoff in a follow-up.
#[derive(Debug, Clone)]
pub struct PendingEntry {
    pub id: i64,
    pub event: Event,
    pub attempts: u32,
}

/// Local crash-durable outbox. Cheap to clone; clones share one
/// underlying SQLite connection serialized by a mutex.
#[derive(Clone)]
pub struct Outbox {
    inner: Arc<Mutex<Connection>>,
}

impl Outbox {
    /// Open or create the outbox at `path`. Runs the idempotent
    /// schema bootstrap and enables WAL.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let conn = Connection::open(path)
            .with_context(|| format!("opening outbox at {}", path.display()))?;
        Self::bootstrap(conn, false)
    }

    /// In-memory variant for tests. Does not survive across `Outbox`
    /// instances — use [`open`] for crash-recovery testing.
    pub fn open_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("opening in-memory outbox")?;
        Self::bootstrap(conn, true)
    }

    fn bootstrap(conn: Connection, in_memory: bool) -> Result<Self> {
        // WAL is rejected on :memory: with an error; skip it there.
        // synchronous=NORMAL is the right tradeoff for an outbox: full
        // durability of committed txns across process crash, without
        // the per-write fsync cost of FULL.
        if !in_memory {
            conn.pragma_update(None, "journal_mode", "WAL")
                .context("set journal_mode=WAL")?;
        }
        conn.pragma_update(None, "synchronous", "NORMAL")
            .context("set synchronous=NORMAL")?;

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS outbox (\
                 id INTEGER PRIMARY KEY AUTOINCREMENT,\
                 payload BLOB NOT NULL,\
                 attempts INTEGER NOT NULL DEFAULT 0,\
                 created_unix_ms INTEGER NOT NULL\
             );",
        )
        .context("bootstrap outbox schema")?;

        Ok(Self {
            inner: Arc::new(Mutex::new(conn)),
        })
    }

    /// Persist a batch of events in a single transaction. Returns the
    /// rowids in insertion order so the caller can later
    /// [`delete`](Self::delete) or
    /// [`mark_attempted`](Self::mark_attempted) the exact rows it owns.
    ///
    /// Empty input short-circuits — no transaction is opened.
    pub async fn push(&self, events: Vec<Event>) -> Result<Vec<i64>> {
        if events.is_empty() {
            return Ok(Vec::new());
        }
        let inner = self.inner.clone();
        let now_ms = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        tokio::task::spawn_blocking(move || -> Result<Vec<i64>> {
            let mut conn = inner.lock().expect("outbox mutex poisoned");
            let tx = conn.transaction().context("begin outbox push tx")?;
            let mut ids = Vec::with_capacity(events.len());
            {
                let mut stmt = tx
                    .prepare("INSERT INTO outbox (payload, created_unix_ms) VALUES (?1, ?2)")
                    .context("prepare outbox insert")?;
                for event in &events {
                    let payload =
                        serde_json::to_vec(event).context("serialize event to outbox payload")?;
                    stmt.execute(rusqlite::params![payload, now_ms])
                        .context("execute outbox insert")?;
                    ids.push(tx.last_insert_rowid());
                }
            }
            tx.commit().context("commit outbox push tx")?;
            Ok(ids)
        })
        .await
        .context("outbox push join")?
    }

    /// Fetch up to `limit` oldest rows. Caller is expected to attempt
    /// fan-out and then call [`delete`](Self::delete) for the rows
    /// that emitted cleanly and [`mark_attempted`](Self::mark_attempted)
    /// for rows that failed.
    pub async fn pending(&self, limit: usize) -> Result<Vec<PendingEntry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let inner = self.inner.clone();
        let limit = limit as i64;
        tokio::task::spawn_blocking(move || -> Result<Vec<PendingEntry>> {
            let conn = inner.lock().expect("outbox mutex poisoned");
            let mut stmt = conn
                .prepare("SELECT id, payload, attempts FROM outbox ORDER BY id ASC LIMIT ?1")
                .context("prepare outbox pending select")?;
            let rows = stmt
                .query_map([limit], |row| {
                    let id: i64 = row.get(0)?;
                    let payload: Vec<u8> = row.get(1)?;
                    let attempts: i64 = row.get(2)?;
                    Ok((id, payload, attempts))
                })
                .context("query outbox pending")?
                .collect::<rusqlite::Result<Vec<_>>>()
                .context("collect outbox pending rows")?;
            let mut out = Vec::with_capacity(rows.len());
            for (id, payload, attempts) in rows {
                let event: Event = serde_json::from_slice(&payload)
                    .with_context(|| format!("decode outbox row id={id}"))?;
                out.push(PendingEntry {
                    id,
                    event,
                    attempts: attempts.max(0) as u32,
                });
            }
            Ok(out)
        })
        .await
        .context("outbox pending join")?
    }

    /// Remove rows by id. Idempotent — already-deleted ids are silently
    /// skipped (no row-count check), since the caller cannot
    /// distinguish "raced with retention" from "never existed."
    pub async fn delete(&self, ids: Vec<i64>) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let conn = inner.lock().expect("outbox mutex poisoned");
            let placeholders = vec!["?"; ids.len()].join(",");
            let sql = format!("DELETE FROM outbox WHERE id IN ({placeholders})");
            conn.execute(&sql, params_from_iter(ids.iter()))
                .context("execute outbox delete")?;
            Ok(())
        })
        .await
        .context("outbox delete join")?
    }

    /// Increment the attempt counter on rows by id. Called after a
    /// failed fan-out so admins can see how stuck a row is.
    pub async fn mark_attempted(&self, ids: Vec<i64>) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let conn = inner.lock().expect("outbox mutex poisoned");
            let placeholders = vec!["?"; ids.len()].join(",");
            let sql =
                format!("UPDATE outbox SET attempts = attempts + 1 WHERE id IN ({placeholders})");
            conn.execute(&sql, params_from_iter(ids.iter()))
                .context("execute outbox mark_attempted")?;
            Ok(())
        })
        .await
        .context("outbox mark_attempted join")?
    }

    /// Current row count. For metrics and admin surfacing.
    pub async fn len(&self) -> Result<u64> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || -> Result<u64> {
            let conn = inner.lock().expect("outbox mutex poisoned");
            let n: i64 = conn
                .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
                .context("query outbox count")?;
            Ok(n.max(0) as u64)
        })
        .await
        .context("outbox len join")?
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use tempfile::tempdir;

    use super::*;
    use crate::events::EventStatus;

    fn sample_event(id: &str) -> Event {
        Event {
            request_id: id.to_string(),
            ts: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            latency_ms: 42,
            key_id: "key-1".into(),
            requested_model: "gpt-4o-prod".into(),
            model_id: "m-1".into(),
            model_name: "gpt-4o-prod".into(),
            upstream_model: "gpt-4o".into(),
            provider_id: "p-1".into(),
            provider_type: "openai".into(),
            streamed: false,
            input_tokens: 100,
            output_tokens: 50,
            total_tokens: 150,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            cost_usd: Some(0.000_75),
            status: EventStatus::Ok,
            error_class: None,
            http_status: None,
            request_body: None,
            response_body: None,
        }
    }

    #[tokio::test]
    async fn push_and_pending_round_trip_in_id_order() {
        let ob = Outbox::open_memory().unwrap();
        let ids = ob
            .push(vec![
                sample_event("a"),
                sample_event("b"),
                sample_event("c"),
            ])
            .await
            .unwrap();
        assert_eq!(ids.len(), 3);
        // Rowids are monotonically increasing within a single connection.
        assert!(ids[0] < ids[1] && ids[1] < ids[2]);

        let pending = ob.pending(10).await.unwrap();
        assert_eq!(pending.len(), 3);
        assert_eq!(pending[0].event.request_id, "a");
        assert_eq!(pending[1].event.request_id, "b");
        assert_eq!(pending[2].event.request_id, "c");
        assert_eq!(pending[0].attempts, 0);
    }

    #[tokio::test]
    async fn pending_respects_limit() {
        let ob = Outbox::open_memory().unwrap();
        ob.push(vec![
            sample_event("a"),
            sample_event("b"),
            sample_event("c"),
        ])
        .await
        .unwrap();
        let pending = ob.pending(2).await.unwrap();
        assert_eq!(pending.len(), 2);
        // Oldest first.
        assert_eq!(pending[0].event.request_id, "a");
        assert_eq!(pending[1].event.request_id, "b");
    }

    #[tokio::test]
    async fn delete_removes_specified_rows() {
        let ob = Outbox::open_memory().unwrap();
        let ids = ob
            .push(vec![
                sample_event("a"),
                sample_event("b"),
                sample_event("c"),
            ])
            .await
            .unwrap();
        ob.delete(vec![ids[0], ids[2]]).await.unwrap();
        let pending = ob.pending(10).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event.request_id, "b");
    }

    #[tokio::test]
    async fn mark_attempted_increments_counter() {
        let ob = Outbox::open_memory().unwrap();
        let ids = ob
            .push(vec![sample_event("a"), sample_event("b")])
            .await
            .unwrap();
        ob.mark_attempted(ids.clone()).await.unwrap();
        ob.mark_attempted(vec![ids[0]]).await.unwrap();
        let pending = ob.pending(10).await.unwrap();
        assert_eq!(pending[0].attempts, 2);
        assert_eq!(pending[1].attempts, 1);
    }

    #[tokio::test]
    async fn empty_inputs_are_noops() {
        let ob = Outbox::open_memory().unwrap();
        assert!(ob.push(Vec::new()).await.unwrap().is_empty());
        ob.delete(Vec::new()).await.unwrap();
        ob.mark_attempted(Vec::new()).await.unwrap();
        assert!(ob.pending(0).await.unwrap().is_empty());
        assert_eq!(ob.len().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn len_reflects_current_row_count() {
        let ob = Outbox::open_memory().unwrap();
        assert_eq!(ob.len().await.unwrap(), 0);
        let ids = ob
            .push(vec![
                sample_event("a"),
                sample_event("b"),
                sample_event("c"),
            ])
            .await
            .unwrap();
        assert_eq!(ob.len().await.unwrap(), 3);
        ob.delete(vec![ids[0]]).await.unwrap();
        assert_eq!(ob.len().await.unwrap(), 2);
    }

    #[tokio::test]
    async fn rows_survive_close_and_reopen() {
        // The whole point of this layer: a process crash between
        // outbox push and sink emit must not lose events. We
        // approximate the crash by dropping the Outbox (and thus the
        // underlying connection) and reopening at the same path.
        let dir = tempdir().unwrap();
        let path = dir.path().join("outbox.sqlite");

        let original_ids = {
            let ob = Outbox::open(&path).unwrap();
            ob.push(vec![sample_event("a"), sample_event("b")])
                .await
                .unwrap()
        };

        let ob = Outbox::open(&path).unwrap();
        let pending = ob.pending(10).await.unwrap();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].id, original_ids[0]);
        assert_eq!(pending[1].id, original_ids[1]);
        assert_eq!(pending[0].event.request_id, "a");
        assert_eq!(pending[1].event.request_id, "b");
    }

    #[tokio::test]
    async fn reopen_continues_id_sequence() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("outbox.sqlite");

        let first_ids = {
            let ob = Outbox::open(&path).unwrap();
            ob.push(vec![sample_event("a")]).await.unwrap()
        };

        let ob = Outbox::open(&path).unwrap();
        let second_ids = ob.push(vec![sample_event("b")]).await.unwrap();
        assert!(
            second_ids[0] > first_ids[0],
            "rowids must keep increasing across reopen: first={}, second={}",
            first_ids[0],
            second_ids[0],
        );
    }
}
