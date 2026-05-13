//! Distributed pod registry for ratelimit quota slicing.
//!
//! Each gateway pod writes `/llmrails/pods/{pod_id}` with its current
//! heartbeat timestamp every `HEARTBEAT_INTERVAL`. Peers learn the
//! pod set through the existing `ConfigProvider::watch()` (event-
//! driven) and run a defensive prune sweep every `PRUNE_INTERVAL` to
//! evict entries whose heartbeat hasn't been refreshed within
//! `STALE_AFTER`. The local pod count is exposed through an
//! `Arc<AtomicU64>` that callers can read lock-free.
//!
//! ## Slicing semantics
//!
//! When the registry is running with N live pods, callers compute
//! `effective_limit = max(1, ceil(limit / N))`. Single-pod
//! deployments and any deployment with the cluster module disabled
//! always read `pod_count() == 1`, so the math is a no-op.
//!
//! ## Failure modes
//!
//! - **etcd unreachable on startup**: registry start returns Err, the
//!   caller logs a warning and proceeds without starting it.
//!   `pod_count()` then permanently returns 1 (fail-open).
//! - **etcd unreachable mid-flight**: heartbeats fail (logged); other
//!   pods stop seeing fresh entries for this pod and prune it after
//!   `STALE_AFTER`. This pod also stops seeing peer updates and the
//!   defensive sweep eventually shrinks the local count to 1.
//! - **Watch stream resync**: the discovery loop re-snapshots via
//!   `get_all_raw` and resumes.
//!
//! ## Cost
//!
//! At N pods with the default 5 s heartbeat / 15 s stale window:
//! ~N/5 puts/sec aggregate (each pod's heartbeat fires one watch
//! event per peer). For N=100 that's 20 events/s/pod. The hot
//! path itself is one `AtomicU64::load(Relaxed)` per ratelimit
//! check — allocation-free and lock-free.

use std::{
    collections::HashMap,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use log::{debug, warn};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::{ConfigEvent, ConfigProvider};

pub const PODS_PREFIX: &str = "/llmrails/pods/";
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
const STALE_AFTER: Duration = Duration::from_secs(15);
const PRUNE_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
struct PodEntry {
    pod_id: String,
    heartbeat_unix: u64,
}

pub struct ClusterRegistry {
    provider: Arc<dyn ConfigProvider>,
    pod_id: String,
    pod_count: Arc<AtomicU64>,
}

impl ClusterRegistry {
    /// Spawn the heartbeat + discovery tasks and return a handle. The
    /// initial pod count is `1` until the discovery snapshot lands.
    pub async fn start(provider: Arc<dyn ConfigProvider>) -> Result<Arc<Self>, String> {
        let pod_id = Uuid::new_v4().to_string();
        let registry = Arc::new(Self {
            provider: provider.clone(),
            pod_id: pod_id.clone(),
            pod_count: Arc::new(AtomicU64::new(1)),
        });

        // Best-effort initial heartbeat: surface etcd failure to the
        // caller so they can fail fast at boot.
        registry.heartbeat_once().await?;

        let hb = registry.clone();
        tokio::spawn(async move { hb.heartbeat_loop().await });

        let dl = registry.clone();
        tokio::spawn(async move { dl.discovery_loop().await });

        Ok(registry)
    }

    /// Number of live pods (always ≥ 1).
    pub fn pod_count(&self) -> u64 {
        self.pod_count.load(Ordering::Relaxed).max(1)
    }

    /// This pod's stable id (for diagnostics).
    pub fn pod_id(&self) -> &str {
        &self.pod_id
    }

    async fn heartbeat_once(&self) -> Result<(), String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let entry = PodEntry {
            pod_id: self.pod_id.clone(),
            heartbeat_unix: now,
        };
        let body = serde_json::to_vec(&entry).map_err(|e| e.to_string())?;
        let key = format!("{}{}", PODS_PREFIX, self.pod_id);
        self.provider.put_raw(&key, body).await.map(|_| ())
    }

    async fn heartbeat_loop(self: Arc<Self>) {
        let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
        ticker.tick().await; // skip immediate tick — we already heartbeat'd once
        loop {
            ticker.tick().await;
            if let Err(err) = self.heartbeat_once().await {
                warn!("llmrails cluster heartbeat failed: {}", err);
            }
        }
    }

    async fn discovery_loop(self: Arc<Self>) {
        loop {
            if let Err(err) = self.discovery_once().await {
                warn!("llmrails cluster discovery loop ended ({err}); retrying in 5s");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }

    async fn discovery_once(self: &Arc<Self>) -> Result<(), String> {
        let mut known: HashMap<String, u64> = HashMap::new();

        // Initial snapshot.
        let entries = self.provider.get_all_raw(Some(PODS_PREFIX)).await?;
        for raw in entries {
            if let Ok(parsed) = serde_json::from_slice::<PodEntry>(&raw.value) {
                known.insert(parsed.pod_id, parsed.heartbeat_unix);
            }
        }
        self.update_count(&known);

        let mut receiver = self
            .provider
            .watch(Some(PODS_PREFIX))
            .await
            .map_err(|e| format!("watch failed: {e}"))?;
        let mut prune_ticker = tokio::time::interval(PRUNE_INTERVAL);
        prune_ticker.tick().await;

        loop {
            tokio::select! {
                evt = receiver.recv() => {
                    let Some(evt) = evt else {
                        return Err("watch stream closed".into());
                    };
                    match evt {
                        ConfigEvent::Put((key, value, _)) => {
                            if let Some(pod_id) = key.strip_prefix(PODS_PREFIX)
                                && let Ok(parsed) = serde_json::from_slice::<PodEntry>(&value) {
                                known.insert(pod_id.to_string(), parsed.heartbeat_unix);
                            }
                        }
                        ConfigEvent::Delete((key, _)) => {
                            if let Some(pod_id) = key.strip_prefix(PODS_PREFIX) {
                                known.remove(pod_id);
                            }
                        }
                        ConfigEvent::Resync => {
                            return Err("resync requested".into());
                        }
                    }
                    self.update_count(&known);
                }
                _ = prune_ticker.tick() => {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    let stale_threshold = STALE_AFTER.as_secs();
                    let before = known.len();
                    known.retain(|_, ts| now.saturating_sub(*ts) <= stale_threshold);
                    if known.len() != before {
                        debug!(
                            "llmrails cluster pruned {} stale pods",
                            before - known.len()
                        );
                        self.update_count(&known);
                    }
                }
            }
        }
    }

    fn update_count(&self, known: &HashMap<String, u64>) {
        let count = (known.len() as u64).max(1);
        self.pod_count.store(count, Ordering::Relaxed);
    }
}

/// Process-wide handle. Set once by the gateway boot path; read by
/// the rate-limit fast path via `pod_count()`.
static REGISTRY: OnceLock<Arc<ClusterRegistry>> = OnceLock::new();

pub fn set_global(registry: Arc<ClusterRegistry>) {
    let _ = REGISTRY.set(registry);
}

/// Number of live pods. Always returns ≥ 1; falls back to 1 if the
/// cluster module is not running (single-node deployment or etcd
/// down at start).
#[inline]
pub fn pod_count() -> u64 {
    REGISTRY
        .get()
        .map(|r| r.pod_count())
        .unwrap_or(1)
}

/// This pod's id when the cluster registry is running, otherwise
/// `None`. Used by admin endpoints to surface "which pod am I" in
/// status pages.
pub fn local_pod_id() -> Option<String> {
    REGISTRY.get().map(|r| r.pod_id().to_string())
}

/// Compute the per-pod slice for a given globally-configured limit.
/// Always returns ≥ 1 so a limit of `1` on a cluster of 10 still
/// admits exactly one request per pod.
#[inline]
pub fn slice(limit: u64) -> u64 {
    let pods = pod_count();
    if pods <= 1 {
        return limit;
    }
    // ceil(limit / pods), saturating at 1.
    ((limit + pods - 1) / pods).max(1)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn slice_with_single_pod_is_identity() {
        // No registry set → pod_count = 1 → slice == limit.
        assert_eq!(slice(0), 0);
        assert_eq!(slice(1), 1);
        assert_eq!(slice(100), 100);
    }

    #[test]
    fn slice_ceils() {
        // We can't set the registry from a unit test (OnceLock), so
        // exercise the ceil math via the algorithm directly.
        fn s(limit: u64, pods: u64) -> u64 {
            if pods <= 1 {
                return limit;
            }
            ((limit + pods - 1) / pods).max(1)
        }
        assert_eq!(s(100, 3), 34);
        assert_eq!(s(100, 4), 25);
        assert_eq!(s(1, 10), 1); // saturates at 1 — never zero
        assert_eq!(s(10, 10), 1);
        assert_eq!(s(0, 10), 1); // zero-limit + multi-pod still admits 1 to avoid hard lock
    }
}
