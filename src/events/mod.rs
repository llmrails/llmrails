//! Structured request-event pipeline.
//!
//! Hooks (currently just observability) emit one [`Event`] per completed
//! upstream call. The event flows through an [`EventBus`] — a non-blocking
//! `mpsc` channel — to a background task that calls into an [`EventSink`]
//! implementation. The proxy's hot path never awaits the sink, so sink
//! latency or backpressure cannot delay user-visible responses.
//!
//! When the channel is full, events are dropped and counted via
//! `llmrails_event_bus_dropped_total`. The default capacity is sized for
//! 60 seconds of sustained 10k rps with a slow sink; tune via
//! [`EventBus::with_capacity`] for unusual workloads.
//!
//! Sinks implemented here:
//!
//! * [`NoopSink`] — drops every event. The default until logging or a
//!   persistent backend is wired up.
//! * [`LogSink`] — emits each event as a JSON line at info level on the
//!   `llmrails::events` target. Handy for local development and as a fall-back
//!   when a real store isn't configured.
//!
//! Production sinks (ClickHouse, file rotation, OTel-logs) will live next
//! to these in follow-up work.

use std::{sync::Arc, time::SystemTime};

use async_trait::async_trait;
use metrics::{counter, gauge};
use serde::{Deserialize, Serialize, Serializer, ser::SerializeStruct};
use tokio::{
    sync::mpsc::{self, error::TrySendError},
    task::JoinHandle,
};
use utoipa::ToSchema;

use crate::utils::{api_key_hash::hash_api_key_id, redact::redact_secrets};

#[cfg(feature = "persistent-events-postgres")]
pub mod postgres_sink;

pub mod outbox;

/// Marker stashed in `RequestContext::extensions` by
/// [`ObservabilityPlugin::on_request_received`] to communicate the
/// sampling decision to the handler. The handler reads this and
/// either serializes request/response bodies or skips the cost.
#[derive(Clone, Copy, Debug)]
pub struct LogSampleFlag(pub bool);

/// Per-request idempotency key. Stamped at request entry and
/// forwarded as a vendor header on every upstream attempt so a
/// retry doesn't double-charge / double-send.
#[derive(Clone, Debug)]
pub struct IdempotencyKey(pub String);

/// Captured request payload, owned, JSON-encoded. Inserted by the
/// handler in the success path so observability can stamp it onto
/// the emitted [`Event`].
#[derive(Clone, Debug)]
pub struct CapturedRequestBody(pub String);

/// Captured response payload. Populated for non-streaming responses
/// only; streaming responses leave [`Event::response_body`] as
/// `None`.
#[derive(Clone, Debug)]
pub struct CapturedResponseBody(pub String);

/// Top-level outcome of a request, for use in dashboards and audit views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventStatus {
    /// Upstream responded successfully and tokens were billed.
    Ok,
    /// Request was rejected or upstream returned an error after the
    /// authentication+rate-limit checks passed.
    Error,
}

/// One completed request, captured for telemetry and billing.
///
/// Fields are `Option` only where the producing site cannot guarantee a
/// value today (e.g. an `error` reason on `Ok`, or pricing for an
/// uncovered provider). All token counts default to zero rather than
/// `None` because zero is the natural value for missing usage rows.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Event {
    /// UUID assigned at the start of the request. Stable for the lifetime
    /// of the request, propagates through the span.
    pub request_id: String,

    /// Wall clock instant at which the event was assembled (i.e. just
    /// after the upstream call completed).
    #[serde(
        serialize_with = "serialize_system_time",
        deserialize_with = "deserialize_system_time"
    )]
    #[schema(value_type = f64)]
    pub ts: SystemTime,

    /// End-to-end gateway latency in milliseconds. For streaming
    /// responses this is total stream duration.
    pub latency_ms: u64,

    /// Resource id of the calling api key (etcd UUID, not the secret).
    pub key_id: String,

    /// The identifier the caller asked for in the request body. May be
    /// a [`Route`] name (in which case `model_name` is the attempt
    /// that actually served the response) or a [`Model`] name (in
    /// which case the two are equal).
    ///
    /// [`Route`]: crate::config::entities::Route
    /// [`Model`]: crate::config::entities::Model
    pub requested_model: String,

    /// Configured model resource id and name of the attempt that
    /// actually served (or attempted to serve) this request.
    pub model_id: String,
    pub model_name: String,

    /// Upstream model string actually sent to the provider.
    pub upstream_model: String,

    /// Provider resource id and type identifier
    /// (`openai`, `anthropic`, …).
    pub provider_id: String,
    pub provider_type: String,

    /// Whether the response was delivered as a stream.
    pub streamed: bool,

    pub input_tokens: u32,
    pub output_tokens: u32,
    pub total_tokens: u32,
    pub cache_read_input_tokens: u32,
    pub cache_creation_input_tokens: u32,

    /// USD cost computed from the vendored pricing table, or `None` when
    /// the provider has no pricing data.
    pub cost_usd: Option<f64>,

    pub status: EventStatus,

    /// On [`EventStatus::Error`], a coarse class string from
    /// `ProviderErrorClass::as_str`. `None` for successful requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,

    /// Upstream HTTP status when the failure carried one (e.g. 429,
    /// 500). `None` for non-HTTP failures (timeouts, decode errors) and
    /// for successful requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,

    /// Captured request body, JSON-serialized and truncated to
    /// `max_body_bytes` (set by [`LogCaptureConfig`]). `None` when
    /// capture was disabled or the request was sampled out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_body: Option<String>,

    /// Captured response body. Currently populated only for
    /// non-streaming responses. Streaming responses leave this as
    /// `None`; the per-adapter SSE collector hook needed to
    /// materialize the assembled stream lands in a follow-up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_body: Option<String>,
}

/// Capture knobs that control whether request/response bodies appear
/// in [`Event::request_body`] / [`Event::response_body`]. Read once
/// from env vars at startup; live re-tune via admin API is a follow-up.
#[derive(Debug, Clone, Copy)]
pub struct LogCaptureConfig {
    /// Master switch. Defaults to `false` — capturing prompts and
    /// completions is a privacy decision that operators should opt in
    /// to explicitly.
    pub enabled: bool,
    /// Probability in `0.0..=1.0` that any given request gets its
    /// body captured. `1.0` captures everything; `0.0` captures
    /// nothing.
    pub sample_rate: f64,
    /// Captured bodies are truncated at this many bytes. Defaults to
    /// 8 KiB.
    pub max_body_bytes: usize,
}

impl Default for LogCaptureConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            sample_rate: 1.0,
            max_body_bytes: 8 * 1024,
        }
    }
}

impl LogCaptureConfig {
    /// Read config from the environment.
    ///
    /// * `LLMRAILS_REQUEST_LOG_SAMPLE` — float in `[0.0, 1.0]`. Any value
    ///   strictly greater than 0 enables capture and sets the rate.
    /// * `LLMRAILS_REQUEST_LOG_MAX_BYTES` — integer, overrides the 8 KiB
    ///   default.
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(s) = std::env::var("LLMRAILS_REQUEST_LOG_SAMPLE")
            && let Ok(rate) = s.parse::<f64>()
        {
            let clamped = rate.clamp(0.0, 1.0);
            if clamped > 0.0 {
                cfg.enabled = true;
                cfg.sample_rate = clamped;
            }
        }
        if let Ok(s) = std::env::var("LLMRAILS_REQUEST_LOG_MAX_BYTES")
            && let Ok(bytes) = s.parse::<usize>()
        {
            cfg.max_body_bytes = bytes;
        }
        cfg
    }

    /// Truncate `body` to at most `self.max_body_bytes`, on a UTF-8
    /// boundary. Cheap when the body already fits.
    pub fn truncate_body(&self, mut body: String) -> String {
        if body.len() <= self.max_body_bytes {
            return body;
        }
        let mut cut = self.max_body_bytes;
        while cut > 0 && !body.is_char_boundary(cut) {
            cut -= 1;
        }
        body.truncate(cut);
        body.push_str("…[truncated]");
        body
    }
}

fn serialize_system_time<S>(ts: &SystemTime, ser: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let secs = ts
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    ser.serialize_f64(secs)
}

fn deserialize_system_time<'de, D>(de: D) -> Result<SystemTime, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let secs = f64::deserialize(de)?;
    if secs.is_finite() && secs >= 0.0 {
        Ok(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs_f64(secs))
    } else {
        Ok(SystemTime::UNIX_EPOCH)
    }
}

/// Consumer side of the event stream. Implementations should be quick to
/// return — the background task that drives them processes one batch at
/// a time, and a slow sink causes events to back up and eventually drop.
#[async_trait]
pub trait EventSink: Send + Sync {
    /// Process a batch of events. Implementations should not panic; any
    /// internal failure should be logged and swallowed.
    async fn emit_batch(&self, events: &[Event]);
}

/// Sink that drops every event. The default when nothing else is wired up.
pub struct NoopSink;

#[async_trait]
impl EventSink for NoopSink {
    async fn emit_batch(&self, _events: &[Event]) {}
}

/// In-memory ring buffer sink. Newest events at the back; oldest
/// evicted when the buffer is full. Read via [`RingSink::snapshot`]
/// from the admin API.
///
/// Capacity should be sized for "enough recent context to debug
/// what's happening" — for a low-volume gateway 10k is fine. For
/// real production retention use a persistent sink (ClickHouse,
/// rotation-to-disk) — this is the development / single-node
/// default.
#[derive(Debug)]
pub struct RingSink {
    buf: std::sync::Mutex<std::collections::VecDeque<Event>>,
    cap_source: RingCapacity,
    lifetime: LifetimeStats,
}

/// Capacity source for [`RingSink`]. `Fixed` is what tests and the
/// single-node default use; `Dynamic` re-reads from the runtime
/// settings snapshot on every emit so operators can resize the ring
/// at runtime via PUT `/admin/settings/runtime`.
#[derive(Debug, Clone)]
pub enum RingCapacity {
    Fixed(usize),
    Dynamic(Arc<crate::config::entities::RuntimeStore>),
}

impl RingCapacity {
    fn current(&self) -> usize {
        match self {
            Self::Fixed(n) => (*n).max(1),
            Self::Dynamic(rs) => (rs.current().logging.ring_capacity as usize).max(1),
        }
    }
}

/// Lock-free running totals updated by every `emit_batch` call.
/// Exposed by [`RingSink::lifetime`] for the admin observability
/// summary endpoint. Survives ring eviction — that's the whole point.
#[derive(Debug, Default)]
pub struct LifetimeStats {
    pub start_unix: std::sync::atomic::AtomicU64,
    pub total_requests: std::sync::atomic::AtomicU64,
    pub total_errors: std::sync::atomic::AtomicU64,
    pub total_input_tokens: std::sync::atomic::AtomicU64,
    pub total_output_tokens: std::sync::atomic::AtomicU64,
    /// Cost in micro-USD (cost_usd * 1_000_000) to keep the running
    /// sum integral and atomic-friendly.
    pub total_cost_usd_micro: std::sync::atomic::AtomicU64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LifetimeSnapshot {
    pub up_since_unix: u64,
    pub uptime_secs: u64,
    pub total_requests: u64,
    pub total_errors: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cost_usd: f64,
}

impl RingSink {
    /// Fixed-capacity ring. Use for tests and simple deployments
    /// that don't want hot-reload.
    pub fn new(cap: usize) -> Self {
        Self::with_capacity_source(RingCapacity::Fixed(cap))
    }

    /// Ring whose capacity is read from the runtime settings on
    /// every push, so admins can resize it without restart.
    pub fn with_runtime(runtime: Arc<crate::config::entities::RuntimeStore>) -> Self {
        Self::with_capacity_source(RingCapacity::Dynamic(runtime))
    }

    fn with_capacity_source(cap_source: RingCapacity) -> Self {
        let initial_cap = cap_source.current();
        let lifetime = LifetimeStats::default();
        lifetime.start_unix.store(
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            std::sync::atomic::Ordering::Relaxed,
        );
        Self {
            buf: std::sync::Mutex::new(std::collections::VecDeque::with_capacity(
                initial_cap.min(64),
            )),
            cap_source,
            lifetime,
        }
    }

    /// Snapshot of currently-retained events, oldest first.
    pub fn snapshot(&self) -> Vec<Event> {
        self.buf
            .lock()
            .map(|g| g.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
    }

    /// Lifetime aggregate stats. Updated by every `emit_batch` call;
    /// not reset when ring entries evict. Use for "since process
    /// start" tiles.
    pub fn lifetime(&self) -> LifetimeSnapshot {
        use std::sync::atomic::Ordering::Relaxed;
        let now = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let start = self.lifetime.start_unix.load(Relaxed);
        LifetimeSnapshot {
            up_since_unix: start,
            uptime_secs: now.saturating_sub(start),
            total_requests: self.lifetime.total_requests.load(Relaxed),
            total_errors: self.lifetime.total_errors.load(Relaxed),
            total_input_tokens: self.lifetime.total_input_tokens.load(Relaxed),
            total_output_tokens: self.lifetime.total_output_tokens.load(Relaxed),
            total_cost_usd: (self.lifetime.total_cost_usd_micro.load(Relaxed) as f64)
                / 1_000_000.0,
        }
    }

    /// Current capacity (re-read from the source on each call so
    /// admin UIs reflect the live runtime setting).
    pub fn capacity(&self) -> usize {
        self.cap_source.current()
    }
}

#[async_trait]
impl EventSink for RingSink {
    async fn emit_batch(&self, events: &[Event]) {
        use std::sync::atomic::Ordering::Relaxed;
        for e in events {
            self.lifetime.total_requests.fetch_add(1, Relaxed);
            if matches!(e.status, EventStatus::Error) {
                self.lifetime.total_errors.fetch_add(1, Relaxed);
            }
            self.lifetime
                .total_input_tokens
                .fetch_add(e.input_tokens as u64, Relaxed);
            self.lifetime
                .total_output_tokens
                .fetch_add(e.output_tokens as u64, Relaxed);
            if let Some(cost) = e.cost_usd {
                let micro = (cost * 1_000_000.0).max(0.0) as u64;
                self.lifetime
                    .total_cost_usd_micro
                    .fetch_add(micro, Relaxed);
            }
        }
        // Re-read the capacity ceiling on each batch so a shrink via
        // the admin endpoint takes effect on the next push.
        let cap = self.cap_source.current();
        if let Ok(mut buf) = self.buf.lock() {
            for e in events {
                while buf.len() >= cap {
                    buf.pop_front();
                }
                buf.push_back(e.clone());
            }
        }
    }
}

/// Fan-out sink. Every emitted event is delivered to each child sink
/// in order. A slow child does not block the others on the same
/// batch (each `emit_batch` is awaited in turn, but the event bus
/// already isolates this from the request path).
pub struct TeeSink {
    children: Vec<Arc<dyn EventSink>>,
}

impl TeeSink {
    pub fn new(children: Vec<Arc<dyn EventSink>>) -> Self {
        Self { children }
    }
}

#[async_trait]
impl EventSink for TeeSink {
    async fn emit_batch(&self, events: &[Event]) {
        for child in &self.children {
            child.emit_batch(events).await;
        }
    }
}

/// Sink that writes one JSON line per event at `info` level on the
/// `llmrails::events` log target.
///
/// Events shipped via `LogSink` typically leave the process — log
/// aggregators (stdout collectors, Loki, Datadog) forward them to
/// systems with broader read access than the in-process ring buffer.
/// The raw `key_id` is replaced with `key_id_hash` in this sink so
/// shared trace/log backends cannot correlate requests back to a
/// specific tenant by resource id.
pub struct LogSink;

#[async_trait]
impl EventSink for LogSink {
    async fn emit_batch(&self, events: &[Event]) {
        for event in events {
            let sanitized = SanitizedEvent(event);
            match serde_json::to_string(&sanitized) {
                Ok(line) => log::info!(target: "llmrails::events", "{line}"),
                Err(err) => log::warn!(
                    target: "llmrails::events",
                    "failed to serialize event {}: {err}", event.request_id,
                ),
            }
        }
    }
}

/// Serialize wrapper that emits `key_id_hash` (truncated SHA-256 of the
/// raw resource id) in place of `key_id`. Used by `LogSink` to keep
/// tenant identifiers out of externally-shipped logs.
struct SanitizedEvent<'a>(&'a Event);

impl<'a> Serialize for SanitizedEvent<'a> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let e = self.0;
        // Match the field count of `Event`'s derived Serialize so
        // downstream JSON consumers see the same shape minus the
        // key_id → key_id_hash swap. Optional fields skip when None
        // (parity with `#[serde(skip_serializing_if = "Option::is_none")]`).
        let mut field_count = 18; // required fields including key_id_hash
        if e.error_class.is_some() {
            field_count += 1;
        }
        if e.http_status.is_some() {
            field_count += 1;
        }
        if e.request_body.is_some() {
            field_count += 1;
        }
        if e.response_body.is_some() {
            field_count += 1;
        }

        let mut s = serializer.serialize_struct("Event", field_count)?;
        s.serialize_field("request_id", &e.request_id)?;
        s.serialize_field("ts", &SystemTimeSecs(e.ts))?;
        s.serialize_field("latency_ms", &e.latency_ms)?;
        s.serialize_field("key_id_hash", &hash_api_key_id(&e.key_id))?;
        s.serialize_field("requested_model", &e.requested_model)?;
        s.serialize_field("model_id", &e.model_id)?;
        s.serialize_field("model_name", &e.model_name)?;
        s.serialize_field("upstream_model", &e.upstream_model)?;
        s.serialize_field("provider_id", &e.provider_id)?;
        s.serialize_field("provider_type", &e.provider_type)?;
        s.serialize_field("streamed", &e.streamed)?;
        s.serialize_field("input_tokens", &e.input_tokens)?;
        s.serialize_field("output_tokens", &e.output_tokens)?;
        s.serialize_field("total_tokens", &e.total_tokens)?;
        s.serialize_field("cache_read_input_tokens", &e.cache_read_input_tokens)?;
        s.serialize_field(
            "cache_creation_input_tokens",
            &e.cache_creation_input_tokens,
        )?;
        s.serialize_field("cost_usd", &e.cost_usd)?;
        s.serialize_field("status", &e.status)?;
        if let Some(error_class) = &e.error_class {
            s.serialize_field("error_class", error_class)?;
        }
        if let Some(http_status) = &e.http_status {
            s.serialize_field("http_status", http_status)?;
        }
        if let Some(request_body) = &e.request_body {
            s.serialize_field("request_body", &redact_secrets(request_body))?;
        }
        if let Some(response_body) = &e.response_body {
            s.serialize_field("response_body", &redact_secrets(response_body))?;
        }
        s.end()
    }
}

/// Wrapper that mirrors `serialize_system_time` so `SanitizedEvent`
/// emits the same numeric epoch-seconds shape as a plain `Event`.
struct SystemTimeSecs(SystemTime);

impl Serialize for SystemTimeSecs {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let secs = self
            .0
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        serializer.serialize_f64(secs)
    }
}

const DEFAULT_CHANNEL_CAPACITY: usize = 16_384;
const DRAIN_BATCH_LIMIT: usize = 256;
/// Replay reads the outbox in chunks of this size before invoking the
/// sink. Larger values amortise the round-trip cost of `pending`;
/// smaller values bound peak memory while a deep backlog clears.
const REPLAY_BATCH_LIMIT: usize = 256;
const DROPPED_METRIC: &str = "llmrails_event_bus_dropped_total";
const QUEUE_DEPTH_METRIC: &str = "llmrails_event_bus_queue_depth";
const OUTBOX_PUSH_METRIC: &str = "llmrails_outbox_push_total";
const OUTBOX_REPLAY_METRIC: &str = "llmrails_outbox_replay_total";

fn emit_queue_depth_gauge_rx(rx: &mpsc::Receiver<Event>) {
    // `max_capacity - capacity` = currently occupied slots. Both are
    // semaphore-derived in tokio mpsc, so this is a cheap atomic load.
    let depth = rx.max_capacity().saturating_sub(rx.capacity());
    gauge!(QUEUE_DEPTH_METRIC).set(depth as f64);
}

/// Producer-side handle to the event pipeline. Clone freely; all clones
/// share the same underlying channel.
#[derive(Clone)]
pub struct EventBus {
    tx: mpsc::Sender<Event>,
}

impl EventBus {
    /// Build a bus that forwards events to `sink` on a dedicated task,
    /// using the default channel capacity.
    pub fn new(sink: Arc<dyn EventSink>) -> Self {
        Self::with_capacity(sink, DEFAULT_CHANNEL_CAPACITY).0
    }

    /// Build a bus with an explicit capacity. Returns the bus plus the
    /// background task handle so callers can await orderly shutdown in
    /// tests; production callers can ignore the handle.
    pub fn with_capacity(
        sink: Arc<dyn EventSink>,
        capacity: usize,
    ) -> (Self, JoinHandle<()>) {
        let capacity = capacity.max(1);
        let (tx, mut rx) = mpsc::channel::<Event>(capacity);

        let handle = tokio::spawn(async move {
            let mut batch: Vec<Event> = Vec::with_capacity(DRAIN_BATCH_LIMIT);
            loop {
                // Sample queue depth before blocking on recv: when the
                // bus drains faster than it fills, this fires once per
                // recv cycle and the gauge reflects steady state. When
                // the bus is back-logged, the inner try_recv loop only
                // exits after emptying down to the high-water; we
                // sample again after the batch flushes. Sampled from
                // the *receiver* — holding a Sender clone here would
                // pin the channel open and prevent orderly shutdown
                // when all producer-side senders are dropped.
                emit_queue_depth_gauge_rx(&rx);
                let Some(first) = rx.recv().await else {
                    // All senders dropped; flush nothing and exit.
                    return;
                };
                batch.push(first);
                while batch.len() < DRAIN_BATCH_LIMIT {
                    match rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                sink.emit_batch(&batch).await;
                batch.clear();
                emit_queue_depth_gauge_rx(&rx);
            }
        });

        (Self { tx }, handle)
    }

    /// Like [`with_capacity`], but every batch is durably persisted to
    /// `outbox` *before* fan-out and deleted after the sink returns.
    /// A process crash between push and delete leaves the row in the
    /// outbox; the next boot must call [`replay_pending`] to drain it.
    ///
    /// On outbox push failure we still emit to the sink (events
    /// shouldn't be dropped just because the local DB is unhappy) and
    /// bump `llmrails_outbox_push_total{result="error"}`.
    ///
    /// [`with_capacity`]: Self::with_capacity
    /// [`replay_pending`]: Self::replay_pending
    pub fn with_outbox(
        sink: Arc<dyn EventSink>,
        capacity: usize,
        outbox: outbox::Outbox,
    ) -> (Self, JoinHandle<()>) {
        let capacity = capacity.max(1);
        let (tx, mut rx) = mpsc::channel::<Event>(capacity);

        let handle = tokio::spawn(async move {
            let mut batch: Vec<Event> = Vec::with_capacity(DRAIN_BATCH_LIMIT);
            loop {
                emit_queue_depth_gauge_rx(&rx);
                let Some(first) = rx.recv().await else {
                    return;
                };
                batch.push(first);
                while batch.len() < DRAIN_BATCH_LIMIT {
                    match rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }

                // Durable write before fan-out. The clone is unavoidable
                // because the sink still needs to read the batch after
                // we hand owned events to the outbox writer thread.
                let snapshot = batch.clone();
                let n = snapshot.len() as u64;
                match outbox.push(snapshot).await {
                    Ok(ids) => {
                        counter!(OUTBOX_PUSH_METRIC, "result" => "ok").increment(n);
                        sink.emit_batch(&batch).await;
                        if let Err(err) = outbox.delete(ids).await {
                            // Sink already saw the batch; the row will
                            // replay once on the next boot. That's
                            // at-least-once, the explicit semantic of
                            // this design.
                            log::warn!(
                                "outbox delete failed: {err}; replay will redeliver",
                            );
                        }
                    }
                    Err(err) => {
                        // Durable write failed. We'd rather emit
                        // without crash-safety than drop the events
                        // outright.
                        counter!(OUTBOX_PUSH_METRIC, "result" => "error").increment(n);
                        log::error!(
                            "outbox push failed: {err}; emitting batch without durability",
                        );
                        sink.emit_batch(&batch).await;
                    }
                }

                batch.clear();
                emit_queue_depth_gauge_rx(&rx);
            }
        });

        (Self { tx }, handle)
    }

    /// Drain everything currently in the outbox through `sink`, in id
    /// order, in chunks of [`REPLAY_BATCH_LIMIT`]. Call this once on
    /// startup, before constructing the bus with [`with_outbox`].
    ///
    /// Returns the number of events replayed. A row is deleted only
    /// after the sink call returns — if the sink is itself broken,
    /// rows stay put for the next boot to retry.
    pub async fn replay_pending(
        outbox: &outbox::Outbox,
        sink: &dyn EventSink,
    ) -> anyhow::Result<u64> {
        let mut total: u64 = 0;
        loop {
            let pending = outbox.pending(REPLAY_BATCH_LIMIT).await?;
            if pending.is_empty() {
                break;
            }
            let mut events = Vec::with_capacity(pending.len());
            let mut ids = Vec::with_capacity(pending.len());
            for entry in pending {
                ids.push(entry.id);
                events.push(entry.event);
            }
            sink.emit_batch(&events).await;
            let n = ids.len() as u64;
            outbox.delete(ids).await?;
            counter!(OUTBOX_REPLAY_METRIC).increment(n);
            total = total.saturating_add(n);
        }
        Ok(total)
    }

    /// Hand off an event to the background sink. Never blocks. When the
    /// channel is full, drops the event and bumps the dropped-events
    /// counter; the caller is unaware.
    pub fn emit(&self, event: Event) {
        if let Err(err) = self.tx.try_send(event) {
            match err {
                TrySendError::Full(_) => {
                    counter!(DROPPED_METRIC, "reason" => "full").increment(1);
                }
                TrySendError::Closed(_) => {
                    counter!(DROPPED_METRIC, "reason" => "closed").increment(1);
                }
            }
        }
    }
}

#[cfg(test)]
pub mod testing {
    //! Test helpers, available only when compiling with `cfg(test)`. If
    //! a downstream consumer ever needs the sink, promote this to a
    //! `test-util` feature and gate accordingly.

    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;

    use super::{Event, EventSink};

    /// Sink that stashes every event for later assertion.
    #[derive(Default, Clone)]
    pub struct CapturingSink {
        events: Arc<Mutex<Vec<Event>>>,
    }

    impl CapturingSink {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn snapshot(&self) -> Vec<Event> {
            self.events.lock().expect("sink mutex poisoned").clone()
        }

        pub fn len(&self) -> usize {
            self.events.lock().expect("sink mutex poisoned").len()
        }

        pub fn is_empty(&self) -> bool {
            self.len() == 0
        }
    }

    #[async_trait]
    impl EventSink for CapturingSink {
        async fn emit_batch(&self, events: &[Event]) {
            let mut guard = self.events.lock().expect("sink mutex poisoned");
            guard.extend_from_slice(events);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use tokio::time::timeout;

    use super::testing::CapturingSink;
    use super::*;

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

    async fn drain_until<F: Fn() -> bool>(check: F, max: Duration) {
        let deadline = std::time::Instant::now() + max;
        loop {
            if check() {
                return;
            }
            if std::time::Instant::now() >= deadline {
                panic!("condition not reached within {max:?}");
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    #[tokio::test]
    async fn emit_delivers_event_to_sink() {
        let sink = Arc::new(CapturingSink::new());
        let bus = EventBus::new(sink.clone());

        bus.emit(sample_event("a"));
        bus.emit(sample_event("b"));

        drain_until(|| sink.len() == 2, Duration::from_secs(1)).await;
        let snap = sink.snapshot();
        assert_eq!(snap[0].request_id, "a");
        assert_eq!(snap[1].request_id, "b");
    }

    #[tokio::test]
    async fn emit_never_blocks_when_full() {
        // capacity 1 + a deliberately slow sink → second emit must be
        // dropped, but the call itself returns immediately.
        struct SlowSink;
        #[async_trait]
        impl EventSink for SlowSink {
            async fn emit_batch(&self, _events: &[Event]) {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }

        let (bus, _handle) = EventBus::with_capacity(Arc::new(SlowSink), 1);
        // Prime the queue + the sink so a follow-up send finds the
        // channel full.
        bus.emit(sample_event("first"));
        // Give the drain task a moment to pick up the first event.
        tokio::time::sleep(Duration::from_millis(10)).await;

        // The sink is now busy for ~200ms. Fire 10 emits in quick
        // succession; they must all return without panicking and without
        // taking 200ms each. We measure the total wall time.
        let started = std::time::Instant::now();
        for i in 0..10 {
            bus.emit(sample_event(&format!("burst-{i}")));
        }
        assert!(
            started.elapsed() < Duration::from_millis(20),
            "emit blocked for {:?}; should be O(1)",
            started.elapsed(),
        );
    }

    #[tokio::test]
    async fn with_outbox_persists_and_clears_each_batch() {
        let sink = Arc::new(CapturingSink::new());
        let outbox = outbox::Outbox::open_memory().unwrap();
        let (bus, _handle) = EventBus::with_outbox(
            sink.clone() as Arc<dyn EventSink>,
            16,
            outbox.clone(),
        );

        bus.emit(sample_event("a"));
        bus.emit(sample_event("b"));
        bus.emit(sample_event("c"));

        drain_until(|| sink.len() == 3, Duration::from_secs(1)).await;
        let snap = sink.snapshot();
        assert_eq!(snap[0].request_id, "a");
        assert_eq!(snap[2].request_id, "c");

        // Steady state: every batch the drain task processed must
        // have been deleted from the outbox. Poll: the delete fires
        // after the sink call returns, so it can land a beat after
        // the sink length stabilises.
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            if outbox.len().await.unwrap() == 0 {
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!("outbox not drained after 1s");
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn replay_pending_drains_outbox_through_sink_in_id_order() {
        // Simulate a crash: events sit in the outbox file, the sink
        // never saw them. On boot, replay_pending must flush them
        // exactly once and leave the outbox empty.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("outbox.sqlite");

        // Pre-populate.
        {
            let outbox = outbox::Outbox::open(&path).unwrap();
            outbox
                .push(vec![
                    sample_event("a"),
                    sample_event("b"),
                    sample_event("c"),
                ])
                .await
                .unwrap();
        }

        let outbox = outbox::Outbox::open(&path).unwrap();
        let sink = Arc::new(CapturingSink::new());
        let replayed =
            EventBus::replay_pending(&outbox, &*(sink.clone() as Arc<dyn EventSink>))
                .await
                .unwrap();
        assert_eq!(replayed, 3);

        let snap = sink.snapshot();
        assert_eq!(snap.len(), 3);
        assert_eq!(snap[0].request_id, "a");
        assert_eq!(snap[1].request_id, "b");
        assert_eq!(snap[2].request_id, "c");

        assert_eq!(outbox.len().await.unwrap(), 0);

        // A second replay on the same (now-empty) outbox is a no-op.
        let again =
            EventBus::replay_pending(&outbox, &*(sink.clone() as Arc<dyn EventSink>))
                .await
                .unwrap();
        assert_eq!(again, 0);
        assert_eq!(sink.len(), 3);
    }

    #[tokio::test]
    async fn replay_then_emit_does_not_lose_or_reorder_events() {
        // Full boot-time flow: replay first, then construct the bus
        // with the same outbox and emit new events. Both buckets of
        // events must reach the sink, replayed first.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("outbox.sqlite");
        {
            let outbox = outbox::Outbox::open(&path).unwrap();
            outbox
                .push(vec![sample_event("replay-1"), sample_event("replay-2")])
                .await
                .unwrap();
        }

        let outbox = outbox::Outbox::open(&path).unwrap();
        let sink = Arc::new(CapturingSink::new());
        let sink_dyn: Arc<dyn EventSink> = sink.clone();
        let replayed = EventBus::replay_pending(&outbox, &*sink_dyn).await.unwrap();
        assert_eq!(replayed, 2);

        let (bus, _handle) = EventBus::with_outbox(sink_dyn, 16, outbox);
        bus.emit(sample_event("live-1"));
        bus.emit(sample_event("live-2"));

        drain_until(|| sink.len() == 4, Duration::from_secs(1)).await;
        let snap = sink.snapshot();
        assert_eq!(snap[0].request_id, "replay-1");
        assert_eq!(snap[1].request_id, "replay-2");
        assert_eq!(snap[2].request_id, "live-1");
        assert_eq!(snap[3].request_id, "live-2");
    }

    #[tokio::test]
    async fn closed_channel_does_not_panic() {
        let sink = Arc::new(NoopSink);
        let (bus, handle) = EventBus::with_capacity(sink, 4);
        // Drop the only sender by dropping the bus; the spawned task
        // will exit cleanly. We need a clone first to keep emitting
        // after the original is gone.
        let clone = bus.clone();
        drop(bus);

        // The clone still has a live sender; the background task is
        // still running. Now drop the clone too and verify the task
        // ends.
        drop(clone);
        timeout(Duration::from_secs(1), handle)
            .await
            .expect("task did not finish after senders dropped")
            .expect("task panicked");
    }

    #[tokio::test]
    async fn ring_sink_evicts_oldest_when_full() {
        let sink = RingSink::new(3);
        for i in 0..5 {
            sink.emit_batch(&[sample_event(&format!("e{i}"))]).await;
        }
        let snap = sink.snapshot();
        assert_eq!(snap.len(), 3);
        // Oldest evicted; only the last 3 remain in order.
        assert_eq!(snap[0].request_id, "e2");
        assert_eq!(snap[1].request_id, "e3");
        assert_eq!(snap[2].request_id, "e4");
    }

    #[tokio::test]
    async fn ring_sink_preserves_order_within_batch() {
        let sink = RingSink::new(10);
        sink.emit_batch(&[
            sample_event("a"),
            sample_event("b"),
            sample_event("c"),
        ])
        .await;
        let snap = sink.snapshot();
        assert_eq!(snap[0].request_id, "a");
        assert_eq!(snap[1].request_id, "b");
        assert_eq!(snap[2].request_id, "c");
    }

    #[tokio::test]
    async fn tee_sink_fans_out() {
        let a = Arc::new(RingSink::new(10));
        let b = Arc::new(RingSink::new(10));
        let tee = TeeSink::new(vec![a.clone(), b.clone()]);
        tee.emit_batch(&[sample_event("x")]).await;
        assert_eq!(a.snapshot().len(), 1);
        assert_eq!(b.snapshot().len(), 1);
    }

    #[test]
    fn log_capture_config_disabled_by_default() {
        let cfg = LogCaptureConfig::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.max_body_bytes, 8 * 1024);
    }

    #[test]
    fn log_capture_truncates_long_bodies_on_char_boundary() {
        let cfg = LogCaptureConfig {
            enabled: true,
            sample_rate: 1.0,
            max_body_bytes: 5,
        };
        // The body is mostly ASCII, so any byte boundary is valid.
        let out = cfg.truncate_body("abcdefghij".to_string());
        assert!(out.starts_with("abcde"));
        assert!(out.ends_with("[truncated]"));
        // No truncation when body fits.
        let same = cfg.truncate_body("ab".to_string());
        assert_eq!(same, "ab");
    }

    #[test]
    fn event_serializes_to_stable_json() {
        let line = serde_json::to_string(&sample_event("req-1")).unwrap();
        // Spot-check a few fields. We don't pin the whole shape so
        // adding fields stays a non-breaking change for downstream
        // log consumers that ignore unknown keys.
        assert!(line.contains(r#""request_id":"req-1""#));
        assert!(line.contains(r#""status":"ok""#));
        assert!(line.contains(r#""streamed":false"#));
        assert!(line.contains(r#""upstream_model":"gpt-4o""#));
    }

    #[test]
    fn raw_event_still_carries_unhashed_key_id_for_admin_api() {
        // RingSink → admin API still serves the raw resource id because
        // admin clients have already authenticated and need the join key
        // to map events back to ApiKey entities. Only externalized sinks
        // (LogSink stdout) replace it with the hash.
        let line = serde_json::to_string(&sample_event("req-1")).unwrap();
        assert!(line.contains(r#""key_id":"key-1""#));
        assert!(!line.contains("key_id_hash"));
    }

    #[test]
    fn log_sink_serializes_hashed_key_id_only() {
        let sanitized = SanitizedEvent(&sample_event("req-1"));
        let line = serde_json::to_string(&sanitized).unwrap();

        let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
        // Raw resource id must NOT appear anywhere in the externalized payload.
        assert!(parsed.get("key_id").is_none());
        assert!(!line.contains(r#""key-1""#));

        // Hashed form is present, deterministic, and 16 hex chars wide.
        let hashed = parsed
            .get("key_id_hash")
            .and_then(|v| v.as_str())
            .expect("key_id_hash field present");
        assert_eq!(hashed.len(), 16);
        assert_eq!(hashed, hash_api_key_id("key-1"));

        // Non-sensitive fields preserved.
        assert_eq!(parsed["request_id"], "req-1");
        assert_eq!(parsed["status"], "ok");
        assert_eq!(parsed["streamed"], false);
        assert_eq!(parsed["upstream_model"], "gpt-4o");
        assert_eq!(parsed["model_id"], "m-1");
        assert_eq!(parsed["provider_id"], "p-1");
        assert_eq!(parsed["latency_ms"], 42);
    }

    #[test]
    fn log_sink_preserves_optional_fields() {
        let mut event = sample_event("req-2");
        event.status = EventStatus::Error;
        event.error_class = Some("upstream_server_error".into());
        event.http_status = Some(503);
        event.request_body = Some(r#"{"prompt":"hi"}"#.into());
        event.response_body = Some(r#"{"id":"x"}"#.into());

        let line = serde_json::to_string(&SanitizedEvent(&event)).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["status"], "error");
        assert_eq!(parsed["error_class"], "upstream_server_error");
        assert_eq!(parsed["http_status"], 503);
        assert_eq!(parsed["request_body"], r#"{"prompt":"hi"}"#);
        assert_eq!(parsed["response_body"], r#"{"id":"x"}"#);
    }

    #[test]
    fn log_sink_redacts_secrets_in_captured_bodies() {
        let mut event = sample_event("req-redact");
        event.request_body = Some(
            r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"api_key":"sk-proj-aaaaaaaaaaaaaaaaaaaaaaaaaa"}"#
                .into(),
        );
        event.response_body = Some(
            r#"{"id":"chatcmpl-1","authorization":"Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIi.SflKxwRJSMeKKF2QT4fwpMeJf36"}"#
                .into(),
        );

        let line = serde_json::to_string(&SanitizedEvent(&event)).unwrap();
        // No raw secret should survive in the externalized payload.
        assert!(!line.contains("sk-proj-aaaaaaaaaaaaaaaaaaaaaaaaaa"));
        assert!(!line.contains("eyJhbGciOiJIUzI1NiJ9"));
        // The scrubber leaves a stable marker so log aggregators can
        // detect that scrubbing fired.
        assert!(line.contains("LLMRAILS_REDACTED"));
        // Non-sensitive content survives.
        let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert!(
            parsed["request_body"]
                .as_str()
                .unwrap()
                .contains(r#""model":"gpt-4o""#)
        );
    }

    #[test]
    fn log_sink_omits_optional_fields_when_none() {
        let line = serde_json::to_string(&SanitizedEvent(&sample_event("req-3"))).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
        // Mirror the `skip_serializing_if = "Option::is_none"` behavior
        // of the underlying Event so downstream consumers don't see new
        // null-bearing keys.
        assert!(parsed.get("error_class").is_none());
        assert!(parsed.get("http_status").is_none());
        assert!(parsed.get("request_body").is_none());
        assert!(parsed.get("response_body").is_none());
    }
}
