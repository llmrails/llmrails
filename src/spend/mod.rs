//! In-process rolling spend aggregator.
//!
//! The aggregator is the source of truth for "how much has this scope
//! spent in this period". It's written by [`ObservabilityPlugin`] on
//! every successful request and read by [`BudgetPlugin`] before each
//! upstream call.
//!
//! Costs are stored as `u64` micro-USD (i.e. `cost_usd * 1_000_000`)
//! so updates can use lock-free `fetch_add`. 1 e-6 USD precision is
//! more than enough — even an embedding at the cheapest tier per
//! call is a few hundred micro-USD.
//!
//! Period rollover: keys are derived from the UTC calendar (Howard
//! Hinnant's `civil_from_days`). Old keys simply stop being read —
//! they remain in the map until [`SpendAggregator::prune_before`]
//! is called from a maintenance task, which the binary will wire on
//! a cheap interval in a future patch.
//!
//! [`ObservabilityPlugin`]: crate::proxy::plugin::ObservabilityPlugin
//! [`BudgetPlugin`]: crate::proxy::plugin::BudgetPlugin

pub mod cluster;

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

const MICRO_PER_USD: u64 = 1_000_000;

/// Resolution of a spend bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Period {
    Daily,
    Monthly,
}

impl Period {
    /// Stable, sortable label for the period containing `at`. Daily =
    /// `"YYYY-MM-DD"`, monthly = `"YYYY-MM"`.
    pub fn label(self, at: SystemTime) -> String {
        let secs = at
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
        match self {
            Self::Daily => format!("{y:04}-{m:02}-{d:02}"),
            Self::Monthly => format!("{y:04}-{m:02}"),
        }
    }
}

/// Which kind of resource the spend bucket is attributed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    Key,
    Model,
    Provider,
}

impl ScopeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Model => "model",
            Self::Provider => "provider",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BucketKey {
    period: Period,
    label: String,
    kind: ScopeKind,
    scope_id: String,
}

impl BucketKey {
    /// Stable string form used as the DashMap key. Cheap because
    /// hashing a `String` is fast and the map otherwise needs custom
    /// equality work.
    fn as_string(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            match self.period {
                Period::Daily => "d",
                Period::Monthly => "m",
            },
            self.label,
            self.kind.as_str(),
            self.scope_id
        )
    }
}

#[derive(Debug, Default)]
struct Bucket {
    micro_usd: AtomicU64,
    input_tokens: AtomicU64,
    output_tokens: AtomicU64,
    requests: AtomicU64,
}

/// Snapshot of one spend bucket, returned by reads.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ScopeSpend {
    pub period: Period,
    pub period_label: String,
    pub scope_kind: ScopeKind,
    pub scope_id: String,
    pub cost_usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub requests: u64,
}

/// Plain snapshot of a single bucket — used for cross-pod sync and
/// for the admin snapshot endpoint. Stable wire shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BucketSnapshot {
    pub micro_usd: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub requests: u64,
}

/// Wire payload written to etcd at `/llmrails/spend-pod/{pod_id}`.
/// Maps the same key-string used internally to per-bucket totals.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PodSpendSnapshot {
    pub buckets: std::collections::HashMap<String, BucketSnapshot>,
}

/// In-memory peer entry — last-synced timestamp lives alongside the
/// snapshot so [`SpendAggregator::prune_stale_peers`] can evict
/// pods that stopped writing.
#[derive(Debug, Clone)]
pub struct PeerEntry {
    pub last_synced_unix: u64,
    pub snapshot: PodSpendSnapshot,
}

/// Shared in-process spend tracker.
#[derive(Debug, Default)]
pub struct SpendAggregator {
    buckets: DashMap<String, Bucket>,
    /// Per-pod snapshots written into etcd by peers, watched into
    /// this map. Empty in single-node deployments. Reads are
    /// lock-free (DashMap shard read).
    peers: DashMap<String, std::sync::Arc<PeerEntry>>,
}

impl SpendAggregator {
    pub fn new() -> Self {
        Self::default()
    }

    fn key_string(period: Period, kind: ScopeKind, scope_id: &str, at: SystemTime) -> String {
        BucketKey {
            period,
            label: period.label(at),
            kind,
            scope_id: scope_id.to_string(),
        }
        .as_string()
    }

    /// Record cost + tokens against `scope_id` in both the daily and
    /// monthly buckets. Atomic across threads; the call site can
    /// invoke this from any context.
    pub fn record(
        &self,
        scope_kind: ScopeKind,
        scope_id: &str,
        cost_usd: f64,
        input_tokens: u64,
        output_tokens: u64,
        at: SystemTime,
    ) {
        let micro = (cost_usd.max(0.0) * MICRO_PER_USD as f64) as u64;
        for period in [Period::Daily, Period::Monthly] {
            let key = Self::key_string(period, scope_kind, scope_id, at);
            let entry = self.buckets.entry(key).or_default();
            entry.micro_usd.fetch_add(micro, Ordering::Relaxed);
            entry
                .input_tokens
                .fetch_add(input_tokens, Ordering::Relaxed);
            entry
                .output_tokens
                .fetch_add(output_tokens, Ordering::Relaxed);
            entry.requests.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Spend in USD against this scope for the period containing
    /// `at`. Returns 0.0 when no spend has been recorded — never panics.
    pub fn cost_in_period(
        &self,
        period: Period,
        scope_kind: ScopeKind,
        scope_id: &str,
        at: SystemTime,
    ) -> f64 {
        let key = Self::key_string(period, scope_kind, scope_id, at);
        self.buckets
            .get(&key)
            .map(|b| b.micro_usd.load(Ordering::Relaxed) as f64 / MICRO_PER_USD as f64)
            .unwrap_or(0.0)
    }

    /// Snapshot of all buckets for the given period containing `at`.
    /// Useful for the admin spend endpoint.
    pub fn snapshot(&self, period: Period, at: SystemTime) -> Vec<ScopeSpend> {
        let prefix = format!(
            "{}|{}|",
            match period {
                Period::Daily => "d",
                Period::Monthly => "m",
            },
            period.label(at)
        );
        let mut out = Vec::new();
        for entry in self.buckets.iter() {
            let key = entry.key();
            if !key.starts_with(&prefix) {
                continue;
            }
            let rest = &key[prefix.len()..];
            let mut parts = rest.splitn(2, '|');
            let kind_str = parts.next().unwrap_or("");
            let scope_id = parts.next().unwrap_or("").to_string();
            let kind = match kind_str {
                "key" => ScopeKind::Key,
                "model" => ScopeKind::Model,
                "provider" => ScopeKind::Provider,
                _ => continue,
            };
            let b = entry.value();
            out.push(ScopeSpend {
                period,
                period_label: period.label(at),
                scope_kind: kind,
                scope_id,
                cost_usd: b.micro_usd.load(Ordering::Relaxed) as f64 / MICRO_PER_USD as f64,
                input_tokens: b.input_tokens.load(Ordering::Relaxed),
                output_tokens: b.output_tokens.load(Ordering::Relaxed),
                requests: b.requests.load(Ordering::Relaxed),
            });
        }
        out
    }

    /// Cluster-aware spend lookup. Returns the local cost plus the
    /// last-seen cost from every peer pod for this scope+period.
    /// Reads peers via DashMap shard reads — no allocation, no locks
    /// across pods. Equal to `cost_in_period` in single-node mode
    /// (peers is empty).
    pub fn cost_in_period_aggregated(
        &self,
        period: Period,
        scope_kind: ScopeKind,
        scope_id: &str,
        at: SystemTime,
    ) -> f64 {
        let key = Self::key_string(period, scope_kind, scope_id, at);
        let mut micro: u64 = self
            .buckets
            .get(&key)
            .map(|b| b.micro_usd.load(Ordering::Relaxed))
            .unwrap_or(0);
        for peer in self.peers.iter() {
            if let Some(b) = peer.value().snapshot.buckets.get(&key) {
                micro = micro.saturating_add(b.micro_usd);
            }
        }
        micro as f64 / MICRO_PER_USD as f64
    }

    /// Snapshot the local pod's buckets into a serialisable struct
    /// that the cluster sync task writes to etcd. Called every tick,
    /// not on the hot path.
    pub fn snapshot_local(&self) -> PodSpendSnapshot {
        let mut out = std::collections::HashMap::with_capacity(self.buckets.len());
        for entry in self.buckets.iter() {
            let b = entry.value();
            out.insert(
                entry.key().clone(),
                BucketSnapshot {
                    micro_usd: b.micro_usd.load(Ordering::Relaxed),
                    input_tokens: b.input_tokens.load(Ordering::Relaxed),
                    output_tokens: b.output_tokens.load(Ordering::Relaxed),
                    requests: b.requests.load(Ordering::Relaxed),
                },
            );
        }
        PodSpendSnapshot { buckets: out }
    }

    /// Install/replace a peer pod's snapshot. Called by the watch
    /// task on every Put event. Storing as Arc keeps the read path
    /// cheap.
    pub fn replace_peer(
        &self,
        pod_id: String,
        last_synced_unix: u64,
        snapshot: PodSpendSnapshot,
    ) {
        self.peers.insert(
            pod_id,
            std::sync::Arc::new(PeerEntry {
                last_synced_unix,
                snapshot,
            }),
        );
    }

    /// Drop peers whose last reported sync is older than `max_age_secs`.
    /// Used by the cluster prune task to clear dead pods.
    pub fn prune_stale_peers(&self) {
        const MAX_AGE_SECS: u64 = 30;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.peers
            .retain(|_, v| now.saturating_sub(v.last_synced_unix) <= MAX_AGE_SECS);
    }

    /// Forget a peer pod (etcd Delete or stale prune).
    pub fn remove_peer(&self, pod_id: &str) {
        self.peers.remove(pod_id);
    }

    /// Number of peer pods currently tracked. Surfaced on the
    /// /spend UI to indicate distributed mode is live.
    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    /// Aggregated cluster-wide snapshot. Sums local + every peer
    /// bucket for the requested period. Used by /admin/spend so the
    /// UI shows true totals not just this pod's share.
    pub fn snapshot_aggregated(
        &self,
        period: Period,
        at: SystemTime,
    ) -> Vec<ScopeSpend> {
        let prefix = format!(
            "{}|{}|",
            match period {
                Period::Daily => "d",
                Period::Monthly => "m",
            },
            period.label(at)
        );
        let mut merged: std::collections::HashMap<String, BucketSnapshot> =
            std::collections::HashMap::new();
        let mut merge_bucket = |k: &str, b: &BucketSnapshot| {
            let entry = merged.entry(k.to_string()).or_insert(BucketSnapshot {
                micro_usd: 0,
                input_tokens: 0,
                output_tokens: 0,
                requests: 0,
            });
            entry.micro_usd = entry.micro_usd.saturating_add(b.micro_usd);
            entry.input_tokens = entry.input_tokens.saturating_add(b.input_tokens);
            entry.output_tokens = entry.output_tokens.saturating_add(b.output_tokens);
            entry.requests = entry.requests.saturating_add(b.requests);
        };
        for entry in self.buckets.iter() {
            let k = entry.key();
            if !k.starts_with(&prefix) {
                continue;
            }
            let b = entry.value();
            merge_bucket(
                k,
                &BucketSnapshot {
                    micro_usd: b.micro_usd.load(Ordering::Relaxed),
                    input_tokens: b.input_tokens.load(Ordering::Relaxed),
                    output_tokens: b.output_tokens.load(Ordering::Relaxed),
                    requests: b.requests.load(Ordering::Relaxed),
                },
            );
        }
        for peer in self.peers.iter() {
            for (k, b) in peer.value().snapshot.buckets.iter() {
                if !k.starts_with(&prefix) {
                    continue;
                }
                merge_bucket(k, b);
            }
        }
        let mut out = Vec::with_capacity(merged.len());
        for (k, b) in merged {
            let rest = &k[prefix.len()..];
            let mut parts = rest.splitn(2, '|');
            let kind_str = parts.next().unwrap_or("");
            let scope_id = parts.next().unwrap_or("").to_string();
            let kind = match kind_str {
                "key" => ScopeKind::Key,
                "model" => ScopeKind::Model,
                "provider" => ScopeKind::Provider,
                _ => continue,
            };
            out.push(ScopeSpend {
                period,
                period_label: period.label(at),
                scope_kind: kind,
                scope_id,
                cost_usd: b.micro_usd as f64 / MICRO_PER_USD as f64,
                input_tokens: b.input_tokens,
                output_tokens: b.output_tokens,
                requests: b.requests,
            });
        }
        out
    }

    /// Drop buckets older than `cutoff` (compared lexicographically
    /// to each bucket's period label). Intended for a periodic
    /// maintenance task; safe to call concurrently with record().
    pub fn prune_before(&self, daily_cutoff_label: &str, monthly_cutoff_label: &str) {
        self.buckets.retain(|k, _| {
            let (prefix, rest) = match k.split_once('|') {
                Some(v) => v,
                None => return true,
            };
            let label = rest.split_once('|').map(|(l, _)| l).unwrap_or(rest);
            match prefix {
                "d" => label >= daily_cutoff_label,
                "m" => label >= monthly_cutoff_label,
                _ => true,
            }
        });
    }
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 → (year,
/// month, day), proleptic Gregorian. Public-domain algorithm. Lets us
/// derive a calendar label without pulling in `chrono`/`time` for one
/// function.
fn civil_from_days(days_since_epoch: i64) -> (i32, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m, d)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    fn epoch_at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn civil_from_days_known_dates() {
        // 1970-01-01 → day 0
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        // 2000-01-01 → day 10957
        assert_eq!(civil_from_days(10_957), (2000, 1, 1));
        // 2026-05-11 → day 20585
        assert_eq!(civil_from_days(20_584), (2026, 5, 11));
        // 1969-12-31 → day -1
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn period_labels_match_calendar() {
        // 2026-05-11 00:00:00 UTC
        let at = epoch_at(20_584 * 86_400);
        assert_eq!(Period::Daily.label(at), "2026-05-11");
        assert_eq!(Period::Monthly.label(at), "2026-05");

        // Just before midnight UTC the day before
        let before = epoch_at(20_584 * 86_400 - 1);
        assert_eq!(Period::Daily.label(before), "2026-05-10");
    }

    #[test]
    fn record_then_read() {
        let agg = SpendAggregator::new();
        let at = epoch_at(20_584 * 86_400);
        agg.record(ScopeKind::Key, "k1", 0.50, 100, 50, at);
        agg.record(ScopeKind::Key, "k1", 0.25, 50, 25, at);

        assert!(
            (agg.cost_in_period(Period::Daily, ScopeKind::Key, "k1", at) - 0.75).abs() < 1e-9
        );
        assert!(
            (agg.cost_in_period(Period::Monthly, ScopeKind::Key, "k1", at) - 0.75).abs() < 1e-9
        );
    }

    #[test]
    fn scopes_isolated() {
        let agg = SpendAggregator::new();
        let at = epoch_at(20_584 * 86_400);
        agg.record(ScopeKind::Key, "k1", 1.00, 1, 1, at);
        agg.record(ScopeKind::Key, "k2", 2.00, 1, 1, at);
        agg.record(ScopeKind::Model, "k1", 5.00, 1, 1, at);

        assert_eq!(
            agg.cost_in_period(Period::Daily, ScopeKind::Key, "k1", at),
            1.00
        );
        assert_eq!(
            agg.cost_in_period(Period::Daily, ScopeKind::Key, "k2", at),
            2.00
        );
        // The 5.00 charge against the model scope must not leak into
        // the key:k1 bucket even though they share an id.
        assert_eq!(
            agg.cost_in_period(Period::Daily, ScopeKind::Model, "k1", at),
            5.00
        );
    }

    #[test]
    fn daily_periods_roll_over_at_utc_midnight() {
        let agg = SpendAggregator::new();
        let monday = epoch_at(20_584 * 86_400);
        let tuesday = epoch_at((20_584 + 1) * 86_400);
        agg.record(ScopeKind::Key, "k1", 1.00, 0, 0, monday);
        agg.record(ScopeKind::Key, "k1", 2.00, 0, 0, tuesday);
        assert_eq!(
            agg.cost_in_period(Period::Daily, ScopeKind::Key, "k1", monday),
            1.00,
            "Monday's bucket should be unaffected by Tuesday's spend",
        );
        assert_eq!(
            agg.cost_in_period(Period::Daily, ScopeKind::Key, "k1", tuesday),
            2.00,
        );
        // Both within May 2026 → monthly bucket sums them.
        assert!(
            (agg.cost_in_period(Period::Monthly, ScopeKind::Key, "k1", monday) - 3.00).abs()
                < 1e-9,
        );
    }

    #[test]
    fn snapshot_returns_all_scopes_in_period() {
        let agg = SpendAggregator::new();
        let at = epoch_at(20_584 * 86_400);
        agg.record(ScopeKind::Key, "k1", 1.0, 0, 0, at);
        agg.record(ScopeKind::Key, "k2", 2.0, 0, 0, at);
        agg.record(ScopeKind::Model, "m1", 3.0, 0, 0, at);

        let snap = agg.snapshot(Period::Daily, at);
        assert_eq!(snap.len(), 3);

        let mut total = 0.0;
        for s in &snap {
            assert_eq!(s.period_label, "2026-05-11");
            total += s.cost_usd;
        }
        assert!((total - 6.0).abs() < 1e-9);
    }

    #[test]
    fn prune_drops_old_buckets() {
        let agg = SpendAggregator::new();
        let old = epoch_at(20_584 * 86_400);
        let new = epoch_at((20_584 + 10) * 86_400);
        agg.record(ScopeKind::Key, "k1", 1.0, 0, 0, old);
        agg.record(ScopeKind::Key, "k1", 5.0, 0, 0, new);

        // Cutoff = retain buckets whose label >= "2026-05-15" (daily)
        // and >= "2026-05" (monthly). The old daily bucket falls below
        // the daily cutoff; the monthly bucket stays.
        agg.prune_before("2026-05-15", "2026-05");

        assert_eq!(
            agg.cost_in_period(Period::Daily, ScopeKind::Key, "k1", old),
            0.0,
        );
        assert_eq!(
            agg.cost_in_period(Period::Daily, ScopeKind::Key, "k1", new),
            5.0,
        );
        assert!(
            (agg.cost_in_period(Period::Monthly, ScopeKind::Key, "k1", old) - 6.0).abs() < 1e-9,
            "monthly bucket should survive prune that only targeted daily",
        );
    }
}
