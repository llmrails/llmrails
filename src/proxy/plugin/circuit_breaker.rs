//! Circuit breaker plugin: stops sending traffic to a provider/model
//! pair once its error rate over a sliding window crosses a threshold,
//! and probes it back to health after a cool-down.
//!
//! State machine, per (provider_id, model_id):
//!
//! * **Closed** — traffic flows. Every error increments a counter; the
//!   breaker opens when the rolling window has at least
//!   [`Config::min_requests`] observations and the failure rate is at
//!   or above [`Config::failure_threshold`].
//! * **Open** — pre_upstream rejects immediately for
//!   [`Config::cool_down`]. The handler's fallback loop is expected
//!   to pick this up and try the next attempt instead.
//! * **HalfOpen** — after the cool-down, the next request is allowed
//!   through as a probe. Success → Closed. Failure → re-Open.
//!
//! The breaker is intentionally per (provider, model). A bad
//! deployment of one model on an otherwise healthy provider should
//! not take the whole provider offline.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use dashmap::DashMap;
use http::StatusCode;
use llmrails_core::{error::ProviderErrorClass, health::HealthStatus};
use serde_json::json;
use thiserror::Error;

use crate::{
    config::entities::{Model, ResourceEntry},
    gateway::types::common::Usage,
    proxy::{
        context::RequestContext,
        plugin::types::{Plugin, PluginRejection},
    },
};

/// Tunables for the circuit breaker. The defaults are conservative
/// (slow to open, fast to recover) — appropriate for an AI gateway
/// where provider hiccups are common and one-off retries usually
/// succeed.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Length of the rolling observation window.
    pub window: Duration,
    /// Minimum observations in the window before the breaker is
    /// allowed to open.
    pub min_requests: u32,
    /// Failure rate (0.0..=1.0) that trips the breaker once
    /// `min_requests` is met.
    pub failure_threshold: f32,
    /// Time the breaker stays Open before promoting to HalfOpen for a
    /// probe.
    pub cool_down: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(30),
            min_requests: 20,
            failure_threshold: 0.5,
            cool_down: Duration::from_secs(30),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Closed = 0,
    Open = 1,
    HalfOpen = 2,
}

impl State {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Open,
            2 => Self::HalfOpen,
            _ => Self::Closed,
        }
    }
}

#[derive(Debug)]
struct Bucket {
    state: AtomicU8,
    /// Successes in the current rolling window.
    successes: AtomicU64,
    /// Failures in the current rolling window.
    failures: AtomicU64,
    /// Window start (monotonic instant, encoded as nanos since plugin
    /// startup).
    window_start_ns: AtomicU64,
    /// When the breaker transitioned to Open (encoded the same way).
    opened_at_ns: AtomicU64,
    /// HalfOpen probe slot: `true` means the slot is free and the
    /// next pre_upstream call may claim it. Once claimed, subsequent
    /// pre_upstream calls in the HalfOpen state see `false` and are
    /// rejected.
    probe_available: AtomicBool,
}

impl Bucket {
    fn new(now_ns: u64) -> Self {
        Self {
            state: AtomicU8::new(State::Closed as u8),
            successes: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            window_start_ns: AtomicU64::new(now_ns),
            opened_at_ns: AtomicU64::new(0),
            probe_available: AtomicBool::new(false),
        }
    }

    fn maybe_roll_window(&self, now_ns: u64, window_ns: u64) {
        let start = self.window_start_ns.load(Ordering::Relaxed);
        if now_ns.saturating_sub(start) >= window_ns {
            // Race: multiple threads may try to roll. CAS to win once.
            if self
                .window_start_ns
                .compare_exchange(start, now_ns, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                self.successes.store(0, Ordering::Relaxed);
                self.failures.store(0, Ordering::Relaxed);
            }
        }
    }
}

#[derive(Debug, Error)]
#[error("Circuit breaker open for {provider_id}:{model_id}")]
pub struct CircuitOpenError {
    pub provider_id: String,
    pub model_id: String,
}

impl IntoResponse for CircuitOpenError {
    fn into_response(self) -> Response {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": {
                    "message": format!(
                        "Upstream temporarily unavailable: circuit open for model '{}'",
                        self.model_id
                    ),
                    "type": "server_error",
                    "code": "upstream_unavailable"
                }
            })),
        )
            .into_response()
    }
}

/// Circuit-breaker plugin.
///
/// Holds two pieces of state per provider/model pair:
///
/// * **Buckets** keyed by `(provider_id, model_id)` — track real
///   request failures and drive the local Closed/Open/HalfOpen state
///   machine.
/// * **Provider health** keyed by `provider_id` — last reported
///   [`HealthStatus`] from the background [`HealthMonitor`]. A
///   `Down` status causes pre_upstream to reject for every model
///   pointing at that provider, even before any in-flight failures
///   have been observed.
#[derive(Debug)]
pub struct CircuitBreakerPlugin {
    config: Config,
    buckets: DashMap<String, Arc<Bucket>>,
    provider_health: DashMap<String, HealthStatus>,
    started: Instant,
}

impl Default for CircuitBreakerPlugin {
    fn default() -> Self {
        Self::with_config(Config::default())
    }
}

impl CircuitBreakerPlugin {
    pub fn with_config(config: Config) -> Self {
        Self {
            config,
            buckets: DashMap::new(),
            provider_health: DashMap::new(),
            started: Instant::now(),
        }
    }

    /// Record the result of a background health probe. `None` clears
    /// any previously recorded status for that provider.
    pub fn report_provider_health(&self, provider_id: &str, status: HealthStatus) {
        self.provider_health.insert(provider_id.to_string(), status);
    }

    /// Current health for a provider, if any has been reported.
    pub fn provider_health(&self, provider_id: &str) -> Option<HealthStatus> {
        self.provider_health.get(provider_id).map(|s| s.clone())
    }

    /// Snapshot of `(provider_id, status)` for every provider the
    /// health monitor has ever reported on. Used by admin UIs to
    /// render circuit-breaker dashboards.
    pub fn provider_health_snapshot(&self) -> Vec<(String, HealthStatus)> {
        self.provider_health
            .iter()
            .map(|kv| (kv.key().clone(), kv.value().clone()))
            .collect()
    }

    fn now_ns(&self) -> u64 {
        self.started.elapsed().as_nanos() as u64
    }

    fn bucket_for(&self, key: &str) -> Arc<Bucket> {
        if let Some(b) = self.buckets.get(key) {
            return b.clone();
        }
        let new = Arc::new(Bucket::new(self.now_ns()));
        // Insert if still missing — race-safe via DashMap entry.
        self.buckets
            .entry(key.to_string())
            .or_insert_with(|| new.clone())
            .clone()
    }

    fn key(model: &ResourceEntry<Model>) -> String {
        format!("{}:{}", model.provider_id, model.id)
    }

    fn record_success(&self, bucket: &Bucket) {
        let window_ns = self.config.window.as_nanos() as u64;
        bucket.maybe_roll_window(self.now_ns(), window_ns);
        bucket.successes.fetch_add(1, Ordering::Relaxed);
        // A success in HalfOpen closes the breaker.
        if bucket.state.load(Ordering::Acquire) == State::HalfOpen as u8 {
            bucket.state.store(State::Closed as u8, Ordering::Release);
        }
    }

    fn record_failure(&self, bucket: &Bucket) {
        let window_ns = self.config.window.as_nanos() as u64;
        bucket.maybe_roll_window(self.now_ns(), window_ns);
        let failures = bucket.failures.fetch_add(1, Ordering::Relaxed) + 1;
        let successes = bucket.successes.load(Ordering::Relaxed);
        let total = failures + successes;
        let state = bucket.state.load(Ordering::Acquire);

        // HalfOpen + failure → re-Open immediately.
        if state == State::HalfOpen as u8 {
            self.transition_to_open(bucket);
            return;
        }

        if state == State::Closed as u8
            && total >= u64::from(self.config.min_requests)
            && (failures as f32 / total as f32) >= self.config.failure_threshold
        {
            self.transition_to_open(bucket);
        }
    }

    fn transition_to_open(&self, bucket: &Bucket) {
        bucket.state.store(State::Open as u8, Ordering::Release);
        bucket.opened_at_ns.store(self.now_ns(), Ordering::Release);
        bucket.probe_available.store(false, Ordering::Release);
    }

    /// Check whether the bucket allows a request through right now.
    /// Returns `true` for Closed and for the single half-open probe.
    /// Mutates state to promote Open→HalfOpen when the cool-down has
    /// elapsed.
    fn try_pass(&self, bucket: &Bucket) -> bool {
        let state = bucket.state.load(Ordering::Acquire);
        match State::from_u8(state) {
            State::Closed => true,
            State::Open => {
                let elapsed = self
                    .now_ns()
                    .saturating_sub(bucket.opened_at_ns.load(Ordering::Acquire));
                if elapsed >= self.config.cool_down.as_nanos() as u64 {
                    // Try to claim the half-open transition.
                    if bucket
                        .state
                        .compare_exchange(
                            State::Open as u8,
                            State::HalfOpen as u8,
                            Ordering::AcqRel,
                            Ordering::Relaxed,
                        )
                        .is_ok()
                    {
                        bucket.probe_available.store(true, Ordering::Release);
                    }
                    // Now in HalfOpen — claim the probe slot.
                    bucket.probe_available.swap(false, Ordering::AcqRel)
                } else {
                    false
                }
            }
            State::HalfOpen => bucket.probe_available.swap(false, Ordering::AcqRel),
        }
    }

    #[cfg(test)]
    fn force_state(&self, key: &str, state: State) {
        let b = self.bucket_for(key);
        b.state.store(state as u8, Ordering::Release);
        if matches!(state, State::Open) {
            b.opened_at_ns.store(self.now_ns(), Ordering::Release);
            b.probe_available.store(false, Ordering::Release);
        }
    }
}

#[async_trait]
impl Plugin for CircuitBreakerPlugin {
    fn name(&self) -> &'static str {
        "circuit_breaker"
    }

    async fn pre_upstream(&self, ctx: &mut RequestContext) -> Result<(), PluginRejection> {
        let model = match ctx
            .extensions()
            .await
            .get::<ResourceEntry<Model>>()
            .cloned()
        {
            Some(m) => m,
            None => return Ok(()),
        };

        // Provider-level gate first: a Down provider rejects every
        // model under it without consulting model-level state.
        if let Some(status) = self.provider_health(&model.provider_id)
            && !status.is_usable()
        {
            return Err(PluginRejection::CircuitOpen(CircuitOpenError {
                provider_id: model.provider_id.clone(),
                model_id: model.id.clone(),
            }));
        }

        let key = Self::key(&model);
        let bucket = self.bucket_for(&key);
        if self.try_pass(&bucket) {
            return Ok(());
        }
        Err(PluginRejection::CircuitOpen(CircuitOpenError {
            provider_id: model.provider_id.clone(),
            model_id: model.id.clone(),
        }))
    }

    async fn post_upstream(&self, ctx: &mut RequestContext, _usage: &Usage, _streamed: bool) {
        if let Some(model) = ctx
            .extensions()
            .await
            .get::<ResourceEntry<Model>>()
            .cloned()
        {
            let bucket = self.bucket_for(&Self::key(&model));
            self.record_success(&bucket);
        }
    }

    async fn on_error(
        &self,
        ctx: &mut RequestContext,
        class: ProviderErrorClass,
        _http_status: Option<u16>,
    ) {
        // Bad-request / auth failures are caller errors, not provider
        // health signals. Don't open the breaker on those.
        match class {
            ProviderErrorClass::BadRequest
            | ProviderErrorClass::Validation
            | ProviderErrorClass::Auth
            | ProviderErrorClass::NotImplemented
            | ProviderErrorClass::Serialization
            | ProviderErrorClass::Internal => return,
            ProviderErrorClass::RateLimited
            | ProviderErrorClass::UpstreamServerError
            | ProviderErrorClass::Network
            | ProviderErrorClass::Timeout
            | ProviderErrorClass::Stream
            | ProviderErrorClass::Unknown => {}
        }
        if let Some(model) = ctx
            .extensions()
            .await
            .get::<ResourceEntry<Model>>()
            .cloned()
        {
            let bucket = self.bucket_for(&Self::key(&model));
            self.record_failure(&bucket);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            window: Duration::from_secs(60),
            min_requests: 4,
            failure_threshold: 0.5,
            cool_down: Duration::from_millis(50),
        }
    }

    #[test]
    fn opens_after_threshold_failures() {
        let cb = CircuitBreakerPlugin::with_config(cfg());
        let bucket = cb.bucket_for("p:m");
        for _ in 0..3 {
            cb.record_failure(&bucket);
        }
        // Not enough total observations yet (min_requests=4).
        assert!(cb.try_pass(&bucket));
        cb.record_failure(&bucket); // 4th failure → 100% rate, breaker opens.
        assert!(!cb.try_pass(&bucket));
    }

    #[test]
    fn stays_closed_below_threshold() {
        let cb = CircuitBreakerPlugin::with_config(cfg());
        let bucket = cb.bucket_for("p:m");
        for _ in 0..10 {
            cb.record_success(&bucket);
        }
        for _ in 0..3 {
            cb.record_failure(&bucket);
        }
        // 3/13 ≈ 23% failure rate, threshold 50% → stays Closed.
        assert!(cb.try_pass(&bucket));
    }

    #[tokio::test]
    async fn opens_then_half_opens_after_cool_down_then_closes_on_probe_success() {
        let cb = CircuitBreakerPlugin::with_config(cfg());
        let bucket = cb.bucket_for("p:m");
        for _ in 0..4 {
            cb.record_failure(&bucket);
        }
        assert!(!cb.try_pass(&bucket), "should be Open after threshold");

        // Wait for cool_down to elapse.
        tokio::time::sleep(Duration::from_millis(60)).await;

        // First post-cool-down try should promote Open→HalfOpen and
        // claim the probe slot.
        assert!(cb.try_pass(&bucket), "probe should pass");
        // A concurrent call right after should NOT also be allowed —
        // probe slot is taken.
        assert!(!cb.try_pass(&bucket), "second probe must not pass");

        // Probe succeeds → state closes.
        cb.record_success(&bucket);
        assert!(cb.try_pass(&bucket), "should be Closed after probe success");
    }

    #[tokio::test]
    async fn probe_failure_reopens() {
        let cb = CircuitBreakerPlugin::with_config(cfg());
        let bucket = cb.bucket_for("p:m");
        for _ in 0..4 {
            cb.record_failure(&bucket);
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(cb.try_pass(&bucket));
        // Probe fails → re-Open.
        cb.record_failure(&bucket);
        assert!(!cb.try_pass(&bucket));
    }

    #[test]
    fn force_state_for_testing() {
        let cb = CircuitBreakerPlugin::with_config(cfg());
        cb.force_state("p:m", State::Open);
        let bucket = cb.bucket_for("p:m");
        assert!(!cb.try_pass(&bucket));
    }
}
