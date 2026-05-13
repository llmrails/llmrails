//! Provider health-probe contract.
//!
//! Phase-0 deliverable: just the types. Concrete probe implementations
//! per provider, plus the circuit-breaker that consumes the probe
//! signal, land with the routing/fallback work in Phase 1.
//!
//! Design points:
//!
//! * [`HealthStatus`] is intentionally small (three states with an
//!   optional reason). Downstream consumers — dashboards, the future
//!   circuit-breaker, alerting — only need to act on "is this provider
//!   safe to send to right now?", not on a fine-grained taxonomy.
//! * [`ProviderHealth::probe`] defaults to [`HealthStatus::Healthy`].
//!   Providers opt in by overriding the method; the rest are treated
//!   as always-healthy until they're updated. This means adding the
//!   trait is non-breaking for the existing `ProviderMeta` impls.
//! * The trait is intentionally object-safe so the circuit breaker can
//!   keep a `Arc<dyn ProviderHealth>` keyed by provider id without
//!   tying itself to specific provider types.

use std::{borrow::Cow, time::Duration};

use async_trait::async_trait;

/// One observation of provider liveness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthStatus {
    /// Provider is reachable and responding within expected bounds.
    Healthy,
    /// Provider is responding but in a degraded mode (elevated error
    /// rate, raised latency, partial outage). Still safe to route to,
    /// but a routing layer may prefer alternatives when available.
    Degraded(Cow<'static, str>),
    /// Provider is unreachable or returning fatal errors. The routing
    /// layer should avoid sending traffic until a subsequent probe
    /// reports otherwise.
    Down(Cow<'static, str>),
}

impl HealthStatus {
    /// `true` only when the status is [`HealthStatus::Healthy`].
    pub fn is_healthy(&self) -> bool {
        matches!(self, Self::Healthy)
    }

    /// `true` when the provider is safe to route to. Degraded
    /// providers are still usable as a fallback; only [`Self::Down`]
    /// excludes them.
    pub fn is_usable(&self) -> bool {
        !matches!(self, Self::Down(_))
    }

    /// Human-readable reason attached to non-healthy statuses, suitable
    /// for diagnostics or admin-UI display. `None` for healthy.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Healthy => None,
            Self::Degraded(r) | Self::Down(r) => Some(r),
        }
    }

    /// Convenience for `Degraded` with a borrowed static reason.
    pub fn degraded_static(reason: &'static str) -> Self {
        Self::Degraded(Cow::Borrowed(reason))
    }

    /// Convenience for `Down` with a borrowed static reason.
    pub fn down_static(reason: &'static str) -> Self {
        Self::Down(Cow::Borrowed(reason))
    }
}

impl std::fmt::Display for HealthStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Healthy => f.write_str("healthy"),
            Self::Degraded(r) => write!(f, "degraded: {r}"),
            Self::Down(r) => write!(f, "down: {r}"),
        }
    }
}

/// Reports a provider's current liveness.
///
/// Implementations should make `probe` cheap and bounded — the
/// circuit-breaker calls it on a background interval, not on the
/// request hot path. Typical implementations issue a short-timeout
/// GET against the provider's model-list or health endpoint.
#[async_trait]
pub trait ProviderHealth: Send + Sync {
    /// Stable identifier used in logs / metric labels for this prober.
    /// Default returns `"unknown"`; per-provider impls override with
    /// the canonical name (`"openai"`, `"anthropic"`, …).
    fn prober_name(&self) -> &'static str {
        "unknown"
    }

    /// Probe the provider and return the current liveness status.
    ///
    /// Default implementation returns [`HealthStatus::Healthy`] — i.e.
    /// "assume up until proven otherwise". Concrete provider clients
    /// override this with a real check.
    async fn probe(&self) -> HealthStatus {
        HealthStatus::Healthy
    }
}

/// Generic HTTP prober that hits `<base_url>/models` (or a configured
/// path) with a short timeout and classifies the outcome.
///
/// Suitable for every OpenAI-compatible provider; Bedrock and other
/// providers with no GET-style health endpoint can either skip
/// probing or implement [`ProviderHealth`] themselves with a custom
/// strategy.
#[derive(Debug, Clone)]
pub struct HttpProbe {
    name: &'static str,
    base_url: String,
    path: &'static str,
    timeout: Duration,
    auth_header: Option<(http::HeaderName, http::HeaderValue)>,
}

impl HttpProbe {
    /// Probe `<base_url>/models` with the default 3-second timeout.
    pub fn for_openai_compatible(name: &'static str, base_url: impl Into<String>) -> Self {
        Self {
            name,
            base_url: base_url.into(),
            path: "/models",
            timeout: Duration::from_secs(3),
            auth_header: None,
        }
    }

    /// Attach a bearer token to the probe request. Some providers
    /// reject anonymous calls to `/models` with 401, which would
    /// otherwise look like a healthy response from the prober's
    /// perspective.
    pub fn with_bearer(mut self, token: impl AsRef<str>) -> Self {
        let value = format!("Bearer {}", token.as_ref());
        if let Ok(v) = http::HeaderValue::from_str(&value) {
            self.auth_header = Some((http::header::AUTHORIZATION, v));
        }
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[async_trait]
impl ProviderHealth for HttpProbe {
    fn prober_name(&self) -> &'static str {
        self.name
    }

    async fn probe(&self) -> HealthStatus {
        let url = format!(
            "{}{}",
            self.base_url.trim_end_matches('/'),
            self.path
        );
        let client = match reqwest::Client::builder().timeout(self.timeout).build() {
            Ok(c) => c,
            Err(err) => {
                return HealthStatus::Down(Cow::Owned(format!(
                    "client build failed: {err}"
                )));
            }
        };
        let mut req = client.get(&url);
        if let Some((name, value)) = &self.auth_header {
            req = req.header(name, value);
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    HealthStatus::Healthy
                } else if status.as_u16() == 401 || status.as_u16() == 403 {
                    // Auth failure on the probe doesn't mean the
                    // provider itself is down — it means our probe
                    // credentials are missing or wrong. Treat as
                    // degraded so traffic still flows.
                    HealthStatus::Degraded(Cow::Owned(format!(
                        "probe got HTTP {} (auth misconfigured?)",
                        status.as_u16()
                    )))
                } else if status.is_server_error() {
                    HealthStatus::Down(Cow::Owned(format!(
                        "probe got HTTP {}",
                        status.as_u16()
                    )))
                } else {
                    HealthStatus::Degraded(Cow::Owned(format!(
                        "probe got HTTP {}",
                        status.as_u16()
                    )))
                }
            }
            Err(err) if err.is_timeout() => HealthStatus::Down(Cow::Borrowed("timeout")),
            Err(err) => HealthStatus::Down(Cow::Owned(format!("probe error: {err}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn healthy_predicates() {
        let h = HealthStatus::Healthy;
        assert!(h.is_healthy());
        assert!(h.is_usable());
        assert_eq!(h.reason(), None);
    }

    #[test]
    fn degraded_is_usable_but_not_healthy() {
        let h = HealthStatus::degraded_static("p95 above 5s");
        assert!(!h.is_healthy());
        assert!(h.is_usable());
        assert_eq!(h.reason(), Some("p95 above 5s"));
    }

    #[test]
    fn down_is_not_usable() {
        let h = HealthStatus::down_static("dns failure");
        assert!(!h.is_healthy());
        assert!(!h.is_usable());
        assert_eq!(h.reason(), Some("dns failure"));
    }

    #[test]
    fn display_is_diagnostic_friendly() {
        assert_eq!(HealthStatus::Healthy.to_string(), "healthy");
        assert_eq!(
            HealthStatus::degraded_static("slow").to_string(),
            "degraded: slow",
        );
        assert_eq!(
            HealthStatus::down_static("connection refused").to_string(),
            "down: connection refused",
        );
    }

    #[derive(Default)]
    struct AlwaysDown;

    #[async_trait]
    impl ProviderHealth for AlwaysDown {
        fn prober_name(&self) -> &'static str {
            "test-always-down"
        }
        async fn probe(&self) -> HealthStatus {
            HealthStatus::down_static("synthetic")
        }
    }

    #[derive(Default)]
    struct DefaultProber;
    #[async_trait]
    impl ProviderHealth for DefaultProber {}

    #[tokio::test]
    async fn default_probe_is_healthy() {
        let p = DefaultProber;
        assert_eq!(p.probe().await, HealthStatus::Healthy);
        assert_eq!(p.prober_name(), "unknown");
    }

    #[tokio::test]
    async fn override_probe_returns_custom_status() {
        let p = AlwaysDown;
        assert_eq!(p.probe().await, HealthStatus::down_static("synthetic"));
        assert_eq!(p.prober_name(), "test-always-down");
    }

    #[tokio::test]
    async fn trait_is_object_safe() {
        // The circuit breaker will keep `Arc<dyn ProviderHealth>` by
        // provider id; assert here that dyn dispatch through the trait
        // compiles and works at runtime.
        let probers: Vec<std::sync::Arc<dyn ProviderHealth>> = vec![
            std::sync::Arc::new(AlwaysDown),
            std::sync::Arc::new(DefaultProber),
        ];
        let statuses: Vec<_> = futures::future::join_all(probers.iter().map(|p| p.probe())).await;
        assert!(statuses[0].matches_down());
        assert!(statuses[1].is_healthy());
    }

    impl HealthStatus {
        fn matches_down(&self) -> bool {
            matches!(self, Self::Down(_))
        }
    }
}
