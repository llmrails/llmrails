//! Per-plugin bounded event ring buffer. Surfaces the most recent N
//! invocations to the admin UI. Memory-only; the durable record of
//! plugin activity lives in the gateway's request-event ledger.

use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use dashmap::DashMap;
use serde::Serialize;

use crate::outcome::PluginOutcome;

#[derive(Debug, Clone, Serialize)]
pub struct PluginEvent {
    /// Milliseconds since the Unix epoch.
    pub at_ms: u64,
    pub outcome: PluginOutcome,
    pub elapsed_us: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl PluginEvent {
    pub fn now(outcome: PluginOutcome, elapsed_us: u64, message: Option<String>) -> Self {
        Self {
            at_ms: now_ms(),
            outcome,
            elapsed_us,
            message,
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct EventRing {
    rings: DashMap<String, Mutex<VecDeque<PluginEvent>>>,
    cap: usize,
}

impl EventRing {
    pub fn new(cap: usize) -> Self {
        Self {
            rings: DashMap::new(),
            cap: cap.max(1),
        }
    }

    pub fn push(&self, plugin: &str, event: PluginEvent) {
        let entry = self
            .rings
            .entry(plugin.to_string())
            .or_insert_with(|| Mutex::new(VecDeque::with_capacity(self.cap)));
        let mut buf = entry.lock().expect("event ring mutex poisoned");
        if buf.len() == self.cap {
            buf.pop_front();
        }
        buf.push_back(event);
    }

    /// Most-recent-first snapshot. Caller-owned, so admin endpoints
    /// can drop the lock before serializing.
    pub fn snapshot(&self, plugin: &str) -> Vec<PluginEvent> {
        let Some(entry) = self.rings.get(plugin) else {
            return Vec::new();
        };
        let buf = entry.lock().expect("event ring mutex poisoned");
        buf.iter().rev().cloned().collect()
    }

    pub fn remove(&self, plugin: &str) {
        self.rings.remove(plugin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_then_snapshot_returns_lifo() {
        let r = EventRing::new(4);
        for i in 0..3 {
            r.push(
                "p",
                PluginEvent::now(PluginOutcome::Ok, i as u64, None),
            );
        }
        let snap = r.snapshot("p");
        assert_eq!(snap.len(), 3);
        assert_eq!(snap[0].elapsed_us, 2);
        assert_eq!(snap[2].elapsed_us, 0);
    }

    #[test]
    fn ring_drops_oldest_past_cap() {
        let r = EventRing::new(2);
        for i in 0..5 {
            r.push(
                "p",
                PluginEvent::now(PluginOutcome::Ok, i as u64, None),
            );
        }
        let snap = r.snapshot("p");
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].elapsed_us, 4);
        assert_eq!(snap[1].elapsed_us, 3);
    }

    #[test]
    fn snapshot_missing_plugin_empty() {
        let r = EventRing::new(2);
        assert!(r.snapshot("nope").is_empty());
    }

    #[test]
    fn remove_clears_ring() {
        let r = EventRing::new(2);
        r.push("p", PluginEvent::now(PluginOutcome::Ok, 1, None));
        r.remove("p");
        assert!(r.snapshot("p").is_empty());
    }
}
