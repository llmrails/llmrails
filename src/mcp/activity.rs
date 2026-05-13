//! MCP tool-invocation event bus + sinks.
//!
//! Every successful or failed `tools/call` (whether from the chat-
//! completions execution loop or the admin "test invoke" endpoint)
//! is emitted as one [`McpActivityEvent`] through [`McpEventBus`].
//! Subscribers — currently just the in-memory [`McpActivityRing`]
//! that powers the Activity page — receive batched events on a
//! dedicated tokio task.
//!
//! ## Why a separate bus, not the existing [`crate::events::EventBus`]
//!
//! Different volumes, different sinks, different back-pressure.
//! Sharing the chat-event bus would mean an MCP-heavy request burst
//! could drop chat events (or vice-versa), and would force every
//! MCP-only sink (e.g. the activity ring) to wade through the chat
//! `Event` type. Keeping them independent is one extra mpsc channel
//! and a clean ownership boundary.
//!
//! ## Hot-path properties
//!
//! - `McpEventBus::emit` is `try_send`-based — never blocks the
//!   request thread. Channel full → event dropped + metric bumped.
//! - `McpActivityRing::record` is a single `Mutex<VecDeque>` push;
//!   bounded capacity means no allocation in steady state.
//! - At 10K rps × an average 1 tool call / request, the bus sees
//!   ~10K events/s with channel capacity 16 384 — three orders of
//!   magnitude of headroom before drops.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use metrics::counter;
use serde::Serialize;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::task::JoinHandle;
use utoipa::ToSchema;

const DEFAULT_RING_CAPACITY: usize = 500;
const DEFAULT_CHANNEL_CAPACITY: usize = 16_384;
const DRAIN_BATCH_LIMIT: usize = 256;
const DROPPED_METRIC: &str = "llmrails_mcp_event_bus_dropped_total";

/// One MCP tool invocation, as it happened. Fields are reduced to
/// what the UI needs — full request / response payloads stay in the
/// caller's trace span, not the event.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct McpActivityEvent {
    pub unix_secs: u64,
    pub server_id: String,
    pub server_name: String,
    pub tool_name: String,
    pub duration_ms: u64,
    pub is_error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_msg: Option<String>,
    /// `"admin"` for the admin test endpoint, `"chat"` for the chat-
    /// completions execution loop, `"messages"` / `"responses"` for
    /// those adapters.
    pub source: &'static str,
}

/// Pull events off the bus and act on them. Implementations should
/// not block — the dispatcher awaits each `emit_batch` in turn, so
/// any slow sink stalls the whole pipeline for everyone behind it.
#[async_trait]
pub trait McpEventSink: Send + Sync {
    async fn emit_batch(&self, events: &[McpActivityEvent]);
}

/// In-memory bounded ring of the most recent N events. Doubles as
/// the read surface for the admin Activity endpoint and a sink the
/// bus can publish into.
pub struct McpActivityRing {
    inner: Mutex<VecDeque<McpActivityEvent>>,
    capacity: usize,
}

impl McpActivityRing {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_RING_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(VecDeque::with_capacity(capacity.max(1))),
            capacity: capacity.max(1),
        }
    }

    /// Direct insertion path — kept for tests and any cold-path
    /// caller that wants to record an event without going through
    /// the bus. The production hot path goes via [`McpEventBus::emit`].
    pub fn record(&self, event: McpActivityEvent) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        push_capped(&mut guard, self.capacity, event);
    }

    /// Newest-first snapshot. Cheap clones — events are short, ring
    /// capacity is 500 by default, so a copy fits in microseconds.
    pub fn snapshot(&self, limit: usize) -> Vec<McpActivityEvent> {
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let take = limit.min(guard.len());
        guard.iter().rev().take(take).cloned().collect()
    }
}

fn push_capped(buf: &mut VecDeque<McpActivityEvent>, capacity: usize, ev: McpActivityEvent) {
    if buf.len() >= capacity {
        buf.pop_front();
    }
    buf.push_back(ev);
}

#[async_trait]
impl McpEventSink for McpActivityRing {
    async fn emit_batch(&self, events: &[McpActivityEvent]) {
        if events.is_empty() {
            return;
        }
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        // Batch fast-path: collapse `push + pop` into a single
        // tail-trim when the batch is larger than the ring. Saves a
        // pop_front per event in the burst case.
        if events.len() >= self.capacity {
            guard.clear();
            for ev in events.iter().rev().take(self.capacity).rev() {
                guard.push_back(ev.clone());
            }
        } else {
            for ev in events {
                push_capped(&mut guard, self.capacity, ev.clone());
            }
        }
    }
}

impl Default for McpActivityRing {
    fn default() -> Self {
        Self::new()
    }
}

/// Fan-out sink. Every emitted event is delivered to each child sink
/// in declaration order. Children that panic are isolated by the
/// bus's task boundary; children that block stall the dispatcher.
pub struct TeeSink {
    children: Vec<Arc<dyn McpEventSink>>,
}

impl TeeSink {
    pub fn new(children: Vec<Arc<dyn McpEventSink>>) -> Self {
        Self { children }
    }
}

#[async_trait]
impl McpEventSink for TeeSink {
    async fn emit_batch(&self, events: &[McpActivityEvent]) {
        for child in &self.children {
            child.emit_batch(events).await;
        }
    }
}

/// Producer-side handle. Clone freely; clones share the same channel.
#[derive(Clone)]
pub struct McpEventBus {
    tx: mpsc::Sender<McpActivityEvent>,
}

impl McpEventBus {
    /// Build a bus wired to `sink` with the default channel capacity.
    pub fn new(sink: Arc<dyn McpEventSink>) -> Self {
        Self::with_capacity(sink, DEFAULT_CHANNEL_CAPACITY).0
    }

    /// Build with explicit capacity; returns the bus + the dispatcher
    /// task handle for orderly-shutdown tests.
    pub fn with_capacity(
        sink: Arc<dyn McpEventSink>,
        capacity: usize,
    ) -> (Self, JoinHandle<()>) {
        let capacity = capacity.max(1);
        let (tx, mut rx) = mpsc::channel::<McpActivityEvent>(capacity);

        let handle = tokio::spawn(async move {
            let mut batch: Vec<McpActivityEvent> = Vec::with_capacity(DRAIN_BATCH_LIMIT);
            loop {
                let Some(first) = rx.recv().await else {
                    return; // all producers dropped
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
            }
        });

        (Self { tx }, handle)
    }

    /// Hand off an event to the background dispatcher. Never blocks.
    /// On a full channel, drops the event and bumps the metric.
    pub fn emit(&self, event: McpActivityEvent) {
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

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evt(name: &str, err: bool) -> McpActivityEvent {
        McpActivityEvent {
            unix_secs: 0,
            server_id: "s".into(),
            server_name: "s".into(),
            tool_name: name.into(),
            duration_ms: 1,
            is_error: err,
            error_msg: if err { Some("x".into()) } else { None },
            source: "chat",
        }
    }

    #[test]
    fn snapshot_returns_newest_first() {
        let ring = McpActivityRing::with_capacity(8);
        ring.record(evt("a", false));
        ring.record(evt("b", false));
        ring.record(evt("c", false));
        let snap = ring.snapshot(10);
        assert_eq!(snap.len(), 3);
        assert_eq!(snap[0].tool_name, "c");
        assert_eq!(snap[2].tool_name, "a");
    }

    #[test]
    fn ring_drops_oldest_when_full() {
        let ring = McpActivityRing::with_capacity(2);
        ring.record(evt("a", false));
        ring.record(evt("b", false));
        ring.record(evt("c", false));
        let snap = ring.snapshot(10);
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].tool_name, "c");
        assert_eq!(snap[1].tool_name, "b");
    }

    #[test]
    fn snapshot_limit_clamps() {
        let ring = McpActivityRing::with_capacity(8);
        for n in 0..5 {
            ring.record(evt(&format!("t{n}"), false));
        }
        let snap = ring.snapshot(3);
        assert_eq!(snap.len(), 3);
    }

    #[tokio::test]
    async fn ring_sink_emit_batch_appends_in_order() {
        let ring = McpActivityRing::with_capacity(8);
        ring.emit_batch(&[evt("a", false), evt("b", false)]).await;
        let snap = ring.snapshot(10);
        assert_eq!(snap.len(), 2);
        // Newest-first → "b" then "a".
        assert_eq!(snap[0].tool_name, "b");
        assert_eq!(snap[1].tool_name, "a");
    }

    #[tokio::test]
    async fn ring_sink_oversized_batch_keeps_only_tail() {
        let ring = McpActivityRing::with_capacity(2);
        ring.emit_batch(&[
            evt("a", false),
            evt("b", false),
            evt("c", false),
            evt("d", false),
        ])
        .await;
        let snap = ring.snapshot(10);
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].tool_name, "d");
        assert_eq!(snap[1].tool_name, "c");
    }

    #[tokio::test]
    async fn bus_round_trip_into_ring() {
        let ring = Arc::new(McpActivityRing::with_capacity(8));
        let bus = McpEventBus::new(ring.clone());
        for n in 0..3 {
            bus.emit(evt(&format!("t{n}"), false));
        }
        // Yield until the dispatcher has drained.
        for _ in 0..50 {
            if ring.snapshot(10).len() == 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        let snap = ring.snapshot(10);
        assert_eq!(snap.len(), 3);
        assert_eq!(snap[0].tool_name, "t2");
        assert_eq!(snap[2].tool_name, "t0");
    }

    #[tokio::test]
    async fn tee_sink_fanouts_to_every_child() {
        let a = Arc::new(McpActivityRing::with_capacity(8));
        let b = Arc::new(McpActivityRing::with_capacity(8));
        let tee = TeeSink::new(vec![a.clone(), b.clone()]);
        tee.emit_batch(&[evt("x", false)]).await;
        assert_eq!(a.snapshot(10).len(), 1);
        assert_eq!(b.snapshot(10).len(), 1);
    }
}
