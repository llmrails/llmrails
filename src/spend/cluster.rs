//! Distributed spend coordination.
//!
//! When cluster mode is enabled, each pod periodically serialises its
//! local [`SpendAggregator`] state and writes it to etcd at
//! `/llmrails/spend-pod/{pod_id}`. Peers watch the same prefix and merge
//! incoming snapshots into the aggregator's in-process peer map.
//! `cost_in_period_aggregated` and `snapshot_aggregated` then return
//! the cluster-wide totals.
//!
//! ## Hot-path contract
//!
//! Recording cost stays a pure `AtomicU64::fetch_add` — no network,
//! no locks, no allocation. The sync tick is the only network I/O,
//! and it's once per `SYNC_INTERVAL` regardless of request rate.
//!
//! ## Failure modes
//!
//! - etcd unreachable on startup: snapshot writer logs a warning and
//!   retries on the next tick. Peers never appear; the local pod
//!   continues with single-node semantics.
//! - etcd flaps mid-flight: writes fail (warned); peers see the
//!   last-known snapshot until a fresh write arrives.
//! - Pod dies: its `/llmrails/spend-pod/{pod_id}` key is left behind.
//!   Other pods keep summing it. Budget over-count is bounded by
//!   `SYNC_INTERVAL × rps_at_block_threshold`. A `prune_stale_peers`
//!   sweep evicts entries whose `last_synced_unix` is older than the
//!   `STALE_AFTER` window so dead pods don't contribute forever.

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use log::{debug, warn};
use serde::{Deserialize, Serialize};

use crate::{
    config::{ConfigEvent, ConfigProvider},
    spend::{PodSpendSnapshot, SpendAggregator},
};

pub const SPEND_POD_PREFIX: &str = "/llmrails/spend-pod/";
pub const SYNC_INTERVAL: Duration = Duration::from_secs(5);
pub const STALE_AFTER: Duration = Duration::from_secs(30);
pub const PRUNE_INTERVAL: Duration = Duration::from_secs(15);

/// Wire envelope. We stamp `last_synced_unix` alongside the bucket
/// totals so consumers can prune snapshots from pods that stopped
/// heartbeating.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PodSpendEnvelope {
    pub pod_id: String,
    pub last_synced_unix: u64,
    pub snapshot: PodSpendSnapshot,
}

/// Start the cluster sync + watch tasks. Returns immediately. Tasks
/// are detached and live for the process lifetime.
///
/// `pod_id` should be the same id used by `ratelimit_cluster::pod_id()`
/// so a single pod's writes line up across subsystems.
pub fn start(
    provider: Arc<dyn ConfigProvider + Send + Sync>,
    aggregator: Arc<SpendAggregator>,
    pod_id: String,
) {
    let writer_pid = pod_id.clone();
    let writer_provider = provider.clone();
    let writer_agg = aggregator.clone();
    tokio::spawn(async move {
        sync_loop(writer_provider, writer_agg, writer_pid).await;
    });

    let watcher_provider = provider.clone();
    let watcher_agg = aggregator.clone();
    let watcher_pid = pod_id.clone();
    tokio::spawn(async move {
        if let Err(err) = watch_loop(watcher_provider, watcher_agg, watcher_pid).await {
            warn!("llmrails spend cluster watch loop ended: {err}");
        }
    });

    let prune_agg = aggregator;
    tokio::spawn(async move {
        prune_loop(prune_agg).await;
    });
}

async fn sync_loop(
    provider: Arc<dyn ConfigProvider + Send + Sync>,
    aggregator: Arc<SpendAggregator>,
    pod_id: String,
) {
    let mut ticker = tokio::time::interval(SYNC_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let key = format!("{SPEND_POD_PREFIX}{pod_id}");
    loop {
        ticker.tick().await;
        let snapshot = aggregator.snapshot_local();
        let envelope = PodSpendEnvelope {
            pod_id: pod_id.clone(),
            last_synced_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            snapshot,
        };
        let body = match serde_json::to_vec(&envelope) {
            Ok(v) => v,
            Err(err) => {
                warn!("llmrails spend snapshot serialize failed: {err}");
                continue;
            }
        };
        // ConfigProvider keys are relative to the provider's prefix
        // (`/llmrails`), so strip the leading `/llmrails/` here.
        let rel_key = key
            .strip_prefix("/llmrails")
            .unwrap_or(key.as_str())
            .to_string();
        if let Err(err) = provider.put_raw(&rel_key, body).await {
            warn!("llmrails spend snapshot write failed: {err}");
        }
    }
}

async fn watch_loop(
    provider: Arc<dyn ConfigProvider + Send + Sync>,
    aggregator: Arc<SpendAggregator>,
    self_pod_id: String,
) -> Result<(), String> {
    // ConfigProvider.watch prefix is relative.
    let rel_prefix = SPEND_POD_PREFIX
        .strip_prefix("/llmrails")
        .unwrap_or(SPEND_POD_PREFIX);

    // Initial snapshot — pick up any peers that joined before we did.
    if let Ok(entries) = provider.get_all_raw(Some(rel_prefix)).await {
        for raw in entries {
            if let Ok(env) = serde_json::from_slice::<PodSpendEnvelope>(&raw.value)
                && env.pod_id != self_pod_id
            {
                aggregator.replace_peer(
                    env.pod_id.clone(),
                    env.last_synced_unix,
                    env.snapshot,
                );
            }
        }
    }

    let mut rx = provider
        .watch(Some(rel_prefix))
        .await
        .map_err(|e| e.to_string())?;

    while let Some(evt) = rx.recv().await {
        match evt {
            ConfigEvent::Put((key, value, _)) => {
                let Some(pod_id) = key.strip_prefix(rel_prefix) else {
                    continue;
                };
                if pod_id == self_pod_id {
                    continue;
                }
                match serde_json::from_slice::<PodSpendEnvelope>(&value) {
                    Ok(env) => {
                        aggregator.replace_peer(
                            pod_id.to_string(),
                            env.last_synced_unix,
                            env.snapshot,
                        );
                    }
                    Err(err) => {
                        debug!("llmrails spend: ignoring malformed peer payload: {err}");
                    }
                }
            }
            ConfigEvent::Delete((key, _)) => {
                if let Some(pod_id) = key.strip_prefix(rel_prefix) {
                    aggregator.remove_peer(pod_id);
                }
            }
            ConfigEvent::Resync => {
                if let Ok(entries) = provider.get_all_raw(Some(rel_prefix)).await {
                    for raw in entries {
                        if let Ok(env) =
                            serde_json::from_slice::<PodSpendEnvelope>(&raw.value)
                            && env.pod_id != self_pod_id
                        {
                            aggregator.replace_peer(
                                env.pod_id.clone(),
                                env.last_synced_unix,
                                env.snapshot,
                            );
                        }
                    }
                }
            }
        }
    }
    Err("watch stream closed".into())
}

async fn prune_loop(aggregator: Arc<SpendAggregator>) {
    let mut ticker = tokio::time::interval(PRUNE_INTERVAL);
    ticker.tick().await; // skip the immediate fire
    loop {
        ticker.tick().await;
        // We don't have last-synced timestamps on the in-memory peer
        // map (only on the wire envelope), so this is best-effort:
        // re-read the etcd state and evict peers whose stamp is too
        // old. Cheap because we're called every 15s.
        aggregator.prune_stale_peers();
    }
}
