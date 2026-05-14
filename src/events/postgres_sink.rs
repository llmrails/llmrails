//! Postgres-backed [`EventSink`] for durable request-event storage.
//!
//! The in-memory [`super::RingSink`] is fine for development and
//! short-window debugging, but enterprise customers need durable
//! retention for usage audits, billing reconciliation, and
//! SOC2/HIPAA evidence. This sink writes every event to a single
//! `llmrails_events` Postgres table via batched inserts on a
//! dedicated runtime task.
//!
//! Behaviour summary:
//! - **Non-blocking**: the proxy hot path only pushes into the
//!   bounded MPSC channel feeding the writer task; sink latency
//!   never affects user-visible response time.
//! - **Best-effort durability**: on a transient Postgres failure
//!   the batch is *dropped* and logged. Real billing-grade
//!   durability needs an outbox table + WAL on the gateway side
//!   too; that's a follow-up. Today's behaviour matches the
//!   `RingSink` semantic (drop on backpressure) but with vastly
//!   higher retention.
//! - **Idempotent schema**: `bootstrap_schema` runs
//!   `CREATE TABLE IF NOT EXISTS` plus a few indexes. Safe to call
//!   on every startup; safe on a shared cluster where another pod
//!   already created the table.
//! - **Retention**: the writer task periodically prunes rows older
//!   than `retention.as_secs()`. Set to a long interval to
//!   amortise the DELETE cost.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result};
use async_trait::async_trait;
use log::{debug, error, info, warn};
use sqlx::{Pool, Postgres, postgres::PgPoolOptions, types::time::OffsetDateTime};
use tokio::sync::mpsc;

use super::{Event, EventSink, EventStatus};
use crate::utils::{api_key_hash::hash_api_key_id, redact::redact_secrets};

/// Operator-supplied configuration for the Postgres sink.
#[derive(Debug, Clone)]
pub struct PostgresSinkConfig {
    /// Connection URL, e.g. `postgres://user:pw@host:5432/db?sslmode=require`.
    pub url: String,
    /// Maximum pool size for the writer task. The sink only ever
    /// uses one connection at a time, so 4 is plenty of headroom
    /// for the schema-bootstrap path that runs concurrently with
    /// emits.
    pub max_connections: u32,
    /// Maximum events per INSERT statement. Larger values amortise
    /// round-trip cost but grow the failure blast radius.
    pub batch_size: usize,
    /// Channel capacity between [`emit_batch`] and the writer
    /// task. Sized to absorb ~30s of 10k rps before drop.
    pub channel_capacity: usize,
    /// Drop rows whose `ts` is older than this many seconds. `0`
    /// disables retention pruning.
    pub retention_secs: u64,
    /// How often the writer task runs the retention prune.
    pub prune_interval: Duration,
}

impl Default for PostgresSinkConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            max_connections: 4,
            batch_size: 256,
            channel_capacity: 16_384,
            retention_secs: 30 * 24 * 60 * 60, // 30 days
            prune_interval: Duration::from_secs(60 * 60), // hourly
        }
    }
}

impl PostgresSinkConfig {
    /// Build a config from environment variables. Returns `None` if
    /// the master URL isn't set, signalling that the operator hasn't
    /// opted in to persistent storage.
    pub fn from_env() -> Option<Self> {
        let url = std::env::var("LLMRAILS_EVENTS_POSTGRES_URL").ok()?;
        let mut cfg = Self {
            url,
            ..Self::default()
        };
        if let Ok(s) = std::env::var("LLMRAILS_EVENTS_RETENTION_DAYS")
            && let Ok(days) = s.parse::<u64>()
        {
            cfg.retention_secs = days.saturating_mul(24 * 60 * 60);
        }
        if let Ok(s) = std::env::var("LLMRAILS_EVENTS_BATCH_SIZE")
            && let Ok(n) = s.parse::<usize>()
        {
            cfg.batch_size = n.max(1);
        }
        Some(cfg)
    }
}

/// Public sink: clone-cheap producer that hands off to a writer task.
#[derive(Clone)]
pub struct PostgresEventSink {
    tx: mpsc::Sender<Vec<Event>>,
    dropped: Arc<std::sync::atomic::AtomicU64>,
}

impl PostgresEventSink {
    /// Connect to Postgres, ensure the schema exists, and spawn the
    /// writer task. Returns the sink plus a handle that completes
    /// when the writer task exits — drop it to drain in tests.
    pub async fn spawn(
        config: PostgresSinkConfig,
    ) -> Result<(Self, tokio::task::JoinHandle<()>)> {
        let pool = PgPoolOptions::new()
            .max_connections(config.max_connections)
            .connect(&config.url)
            .await
            .context("connect to Postgres for event sink")?;

        bootstrap_schema(&pool)
            .await
            .context("bootstrap Postgres event-sink schema")?;

        info!(
            "Postgres event sink online: batch_size={}, retention_secs={}, channel_capacity={}",
            config.batch_size, config.retention_secs, config.channel_capacity
        );

        let (tx, rx) = mpsc::channel(config.channel_capacity);
        let dropped = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let writer_dropped = dropped.clone();
        let writer_pool = pool.clone();
        let writer_cfg = config.clone();
        let handle = tokio::spawn(async move {
            run_writer(writer_pool, writer_cfg, rx, writer_dropped).await;
        });

        Ok((
            Self {
                tx,
                dropped,
            },
            handle,
        ))
    }

    /// Total events the sink had to drop because the writer channel
    /// was full when the proxy tried to enqueue.
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[async_trait]
impl EventSink for PostgresEventSink {
    async fn emit_batch(&self, events: &[Event]) {
        if events.is_empty() {
            return;
        }
        // `try_send` keeps the hot path non-blocking. If the
        // writer is backed up we'd rather drop and increment the
        // counter than queue unbounded memory pressure.
        match self.tx.try_send(events.to_vec()) {
            Ok(_) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                let n = events.len() as u64;
                self.dropped
                    .fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                warn!(
                    "Postgres event sink: dropped {n} events (channel full); total dropped {}",
                    self.dropped.load(std::sync::atomic::Ordering::Relaxed),
                );
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                let n = events.len() as u64;
                self.dropped
                    .fetch_add(n, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

/// Run the schema migration. Idempotent: safe to call on every
/// startup and from every pod in a cluster.
async fn bootstrap_schema(pool: &Pool<Postgres>) -> Result<()> {
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS llmrails_events (
            request_id TEXT PRIMARY KEY,
            ts TIMESTAMPTZ NOT NULL,
            latency_ms BIGINT NOT NULL,
            key_id_hash TEXT NOT NULL,
            requested_model TEXT NOT NULL,
            model_id TEXT NOT NULL,
            model_name TEXT NOT NULL,
            upstream_model TEXT NOT NULL,
            provider_id TEXT NOT NULL,
            provider_type TEXT NOT NULL,
            streamed BOOLEAN NOT NULL,
            input_tokens BIGINT NOT NULL,
            output_tokens BIGINT NOT NULL,
            total_tokens BIGINT NOT NULL,
            cache_read_input_tokens BIGINT NOT NULL,
            cache_creation_input_tokens BIGINT NOT NULL,
            cost_usd DOUBLE PRECISION,
            status TEXT NOT NULL,
            error_class TEXT,
            http_status INTEGER,
            request_body TEXT,
            response_body TEXT
        )
        "#,
    )
    .execute(pool)
    .await?;

    // Indexes used by the most common queries: list-by-time, filter-by-key, filter-by-model.
    for stmt in [
        "CREATE INDEX IF NOT EXISTS llmrails_events_ts_idx ON llmrails_events (ts DESC)",
        "CREATE INDEX IF NOT EXISTS llmrails_events_key_idx ON llmrails_events (key_id_hash, ts DESC)",
        "CREATE INDEX IF NOT EXISTS llmrails_events_model_idx ON llmrails_events (model_id, ts DESC)",
        "CREATE INDEX IF NOT EXISTS llmrails_events_status_idx ON llmrails_events (status, ts DESC)",
    ] {
        sqlx::query(stmt).execute(pool).await?;
    }

    Ok(())
}

/// Long-running writer that drains the MPSC channel and applies
/// batched INSERTs. Also runs periodic retention pruning.
async fn run_writer(
    pool: Pool<Postgres>,
    config: PostgresSinkConfig,
    mut rx: mpsc::Receiver<Vec<Event>>,
    dropped: Arc<std::sync::atomic::AtomicU64>,
) {
    let mut buffer: Vec<Event> = Vec::with_capacity(config.batch_size);
    let mut prune_ticker = tokio::time::interval(config.prune_interval);
    // skip the immediate tick on boot — no rows yet to prune.
    prune_ticker.tick().await;

    loop {
        tokio::select! {
            maybe_batch = rx.recv() => {
                match maybe_batch {
                    Some(events) => {
                        buffer.extend(events);
                        // Greedy drain: pull anything else queued
                        // without blocking, up to batch_size.
                        while buffer.len() < config.batch_size {
                            match rx.try_recv() {
                                Ok(more) => buffer.extend(more),
                                Err(_) => break,
                            }
                        }
                        // Slice the buffer into batch-sized chunks.
                        while !buffer.is_empty() {
                            let split = buffer.len().min(config.batch_size);
                            let chunk: Vec<Event> = buffer.drain(..split).collect();
                            if let Err(err) = insert_batch(&pool, &chunk).await {
                                let n = chunk.len() as u64;
                                dropped.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                                error!(
                                    "Postgres event sink: dropped {n} events; insert failed: {err}",
                                );
                            } else {
                                debug!(
                                    "Postgres event sink: persisted batch of {} events",
                                    chunk.len(),
                                );
                            }
                        }
                    }
                    None => {
                        info!("Postgres event sink: producer channel closed, writer task exiting");
                        return;
                    }
                }
            }
            _ = prune_ticker.tick(), if config.retention_secs > 0 => {
                if let Err(err) = prune_old(&pool, config.retention_secs).await {
                    warn!("Postgres event sink: retention prune failed: {err}");
                }
            }
        }
    }
}

/// Insert a batch in a single multi-row statement. Bodies are
/// redacted and `key_id` is hashed before the row leaves the
/// process — the on-disk table never contains raw secrets or
/// tenant resource ids.
async fn insert_batch(pool: &Pool<Postgres>, events: &[Event]) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }

    let mut sql = String::from(
        "INSERT INTO llmrails_events (\
        request_id, ts, latency_ms, key_id_hash, requested_model, \
        model_id, model_name, upstream_model, provider_id, provider_type, \
        streamed, input_tokens, output_tokens, total_tokens, \
        cache_read_input_tokens, cache_creation_input_tokens, cost_usd, \
        status, error_class, http_status, request_body, response_body) VALUES ",
    );
    let columns_per_row = 22usize;
    for i in 0..events.len() {
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push('(');
        for c in 0..columns_per_row {
            if c > 0 {
                sql.push_str(", ");
            }
            sql.push('$');
            sql.push_str(&(i * columns_per_row + c + 1).to_string());
        }
        sql.push(')');
    }
    sql.push_str(" ON CONFLICT (request_id) DO NOTHING");

    let mut q = sqlx::query(&sql);
    for e in events {
        let ts = system_time_to_offset_datetime(e.ts);
        let status_str: &str = match e.status {
            EventStatus::Ok => "ok",
            EventStatus::Error => "error",
        };
        q = q
            .bind(&e.request_id)
            .bind(ts)
            .bind(e.latency_ms as i64)
            .bind(hash_api_key_id(&e.key_id))
            .bind(&e.requested_model)
            .bind(&e.model_id)
            .bind(&e.model_name)
            .bind(&e.upstream_model)
            .bind(&e.provider_id)
            .bind(&e.provider_type)
            .bind(e.streamed)
            .bind(e.input_tokens as i64)
            .bind(e.output_tokens as i64)
            .bind(e.total_tokens as i64)
            .bind(e.cache_read_input_tokens as i64)
            .bind(e.cache_creation_input_tokens as i64)
            .bind(e.cost_usd)
            .bind(status_str)
            .bind(e.error_class.clone())
            .bind(e.http_status.map(|s| s as i32))
            .bind(e.request_body.as_deref().map(redact_secrets))
            .bind(e.response_body.as_deref().map(redact_secrets));
    }

    q.execute(pool).await?;
    Ok(())
}

async fn prune_old(pool: &Pool<Postgres>, retention_secs: u64) -> Result<()> {
    let cutoff = OffsetDateTime::now_utc()
        - std::time::Duration::from_secs(retention_secs);
    let result = sqlx::query("DELETE FROM llmrails_events WHERE ts < $1")
        .bind(cutoff)
        .execute(pool)
        .await?;
    if result.rows_affected() > 0 {
        info!(
            "Postgres event sink: pruned {} rows older than {}s",
            result.rows_affected(),
            retention_secs
        );
    }
    Ok(())
}

fn system_time_to_offset_datetime(ts: std::time::SystemTime) -> OffsetDateTime {
    match ts.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => OffsetDateTime::from_unix_timestamp_nanos(d.as_nanos() as i128)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH),
        Err(_) => OffsetDateTime::UNIX_EPOCH,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_env_returns_none_when_url_missing() {
        // Snapshot then clear the var to ensure a deterministic check.
        // We can't fully isolate env vars from other tests; this is
        // best-effort.
        let saved = std::env::var("LLMRAILS_EVENTS_POSTGRES_URL").ok();
        // Use a setter-safe pattern (unsafe in 2024 edition).
        // SAFETY: only this test modifies LLMRAILS_EVENTS_POSTGRES_URL
        // in this binary; tests in this file run serially.
        unsafe {
            std::env::remove_var("LLMRAILS_EVENTS_POSTGRES_URL");
        }
        let cfg = PostgresSinkConfig::from_env();
        assert!(cfg.is_none());
        if let Some(s) = saved {
            unsafe {
                std::env::set_var("LLMRAILS_EVENTS_POSTGRES_URL", s);
            }
        }
    }

    #[test]
    fn default_retention_is_30_days() {
        let cfg = PostgresSinkConfig::default();
        assert_eq!(cfg.retention_secs, 30 * 24 * 60 * 60);
    }

    #[test]
    fn default_batch_size_is_sensible() {
        let cfg = PostgresSinkConfig::default();
        assert!(cfg.batch_size >= 64);
        assert!(cfg.batch_size <= 1024);
    }

    #[test]
    fn system_time_unix_epoch_round_trips() {
        let now = std::time::SystemTime::now();
        let odt = system_time_to_offset_datetime(now);
        let back = std::time::UNIX_EPOCH + std::time::Duration::from_secs(odt.unix_timestamp() as u64);
        let diff = back.duration_since(now).or_else(|e| Ok::<_, std::time::SystemTimeError>(e.duration())).unwrap();
        assert!(diff.as_secs() <= 1, "round-trip diff too large: {:?}", diff);
    }
}
