//! Request-pipeline plugin framework.
//!
//! A [`Plugin`] is an implementation of a small set of lifecycle methods
//! called by the proxy at well-defined points around the upstream call.
//! Plugins replace the pre-refactor `hooks::*` modules. Today's built-in
//! plugins ([`AuthorizationPlugin`], [`RateLimitPlugin`],
//! [`ObservabilityPlugin`]) are wired in [`default_registry`]; future
//! plugins (caching, guardrails, cost budgets) plug in the same way.
//!
//! ## Lifecycle
//!
//! For a successful request the proxy calls, in order:
//!
//! 1. [`Plugin::on_request_received`] — request hit the proxy.
//! 2. [`Plugin::on_authorize`] — model name from the request body has
//!    been extracted; plugins may resolve and stash the configured
//!    model and api-key in the context, or reject.
//! 3. [`Plugin::pre_upstream`] — about to call the provider.
//! 4. The upstream call runs.
//! 5. [`Plugin::on_first_token`] — streaming only, fires on the first
//!    chunk that carries content.
//! 6. [`Plugin::post_upstream`] — provider call completed; final
//!    [`Usage`] is available.
//! 7. [`Plugin::inject_response_headers`] — last chance to add or mutate
//!    response headers.
//!
//! On a failure the proxy calls [`Plugin::on_error`] in addition to
//! whatever lifecycle methods had already fired.
//!
//! ## Ordering
//!
//! [`PluginRegistry`] runs plugins in registration order. Lifecycle
//! methods that return [`PluginRejection`] short-circuit the remainder
//! of the chain on first error.

mod auth;
mod budget;
mod circuit_breaker;
mod context_window;
mod health_monitor;
mod observability;
pub(crate) mod rate_limit;
mod rbac;
mod registry;
mod types;
#[cfg(feature = "wasm-plugins")]
pub mod wasm_adapter;

pub use auth::{AuthorizationError, AuthorizationPlugin, RequestModel};
pub use budget::BudgetPlugin;
pub use circuit_breaker::CircuitBreakerPlugin;
pub use health_monitor::{DEFAULT_PROBE_INTERVAL, spawn as spawn_health_monitor};
pub use observability::ObservabilityPlugin;
pub use rate_limit::{RateLimitError, RateLimitPlugin, set_rate_limiter};
pub use rbac::{ProxyRequestRoute, RbacPlugin};
#[cfg(feature = "distributed-ratelimit-dragonfly")]
pub use rate_limit::{DragonflyRateLimiter, DragonflyRateLimiterConfig, dragonfly_config_from_env};
#[cfg(feature = "wasm-plugins")]
pub use wasm_adapter::{
    ProxyRequestMeta, WasmPluginAdapter, entity_to_spec, reconcile as reconcile_wasm_plugins,
    spawn_bridge as spawn_wasm_bridge,
};

pub mod ratelimit_peek {
    pub use super::rate_limit::{peek_concurrent, peek_ratelimit};
}

pub mod ratelimit_cluster {
    pub use super::rate_limit::cluster::{
        ClusterRegistry, PODS_PREFIX, local_pod_id, pod_count, set_global,
    };
}
pub use registry::PluginRegistry;
pub use types::{Plugin, PluginRejection};

use std::sync::Arc;

/// Default plugin set with a shared CircuitBreakerPlugin handle so
/// the binary's health monitor can report provider status into the
/// same instance the registry uses.
///
/// Order matters:
/// 1. Observability — stamps start_time + request_id first so every
///    later plugin can correlate its work.
/// 2. Authorization — gates access before any state is mutated.
/// 3. RBAC — enforces `(Resource, Action)` policy on the calling
///    api-key's access profile. Runs immediately after authorization
///    so user plugins / breaker / budget never see traffic the
///    profile would have denied.
/// 4. WasmPluginAdapter (if any) — user plugins see authenticated
///    traffic and can short-circuit before resource-burn checks.
/// 5. CircuitBreaker — quick reject before rate-limit work for
///    upstreams that are already known to be unhealthy.
/// 6. RateLimit — last, so a request that the breaker allowed through
///    still respects RPM/TPM/concurrent budgets.
#[cfg_attr(feature = "wasm-plugins", allow(dead_code))]
pub fn default_registry_with_breaker(
    spend: Arc<crate::spend::SpendAggregator>,
    capture: crate::events::LogCaptureConfig,
    webhooks: crate::webhooks::WebhookDispatcher,
    runtime: Arc<crate::config::entities::RuntimeStore>,
) -> (PluginRegistry, Arc<CircuitBreakerPlugin>) {
    build_default(spend, capture, webhooks, runtime, Vec::new())
}

/// Variant of [`default_registry_with_breaker`] that splices the
/// [`WasmPluginAdapter`] into the chain between authorization and
/// the circuit breaker. Only available when the gateway is built with
/// the `wasm-plugins` feature.
#[cfg(feature = "wasm-plugins")]
pub fn default_registry_with_breaker_and_wasm(
    spend: Arc<crate::spend::SpendAggregator>,
    capture: crate::events::LogCaptureConfig,
    webhooks: crate::webhooks::WebhookDispatcher,
    runtime: Arc<crate::config::entities::RuntimeStore>,
    pipeline: Arc<llmrails_plugin_wasm::PluginPipeline>,
) -> (PluginRegistry, Arc<CircuitBreakerPlugin>) {
    let adapter: Arc<dyn Plugin> = Arc::new(WasmPluginAdapter::new(pipeline));
    build_default(spend, capture, webhooks, runtime, vec![adapter])
}

fn build_default(
    spend: Arc<crate::spend::SpendAggregator>,
    capture: crate::events::LogCaptureConfig,
    webhooks: crate::webhooks::WebhookDispatcher,
    runtime: Arc<crate::config::entities::RuntimeStore>,
    middle: Vec<Arc<dyn Plugin>>,
) -> (PluginRegistry, Arc<CircuitBreakerPlugin>) {
    let breaker: Arc<CircuitBreakerPlugin> = Arc::new(CircuitBreakerPlugin::default());
    let mut plugins: Vec<Arc<dyn Plugin>> = Vec::with_capacity(6 + middle.len());
    plugins.push(Arc::new(
        ObservabilityPlugin::new(spend.clone())
            .with_capture(capture)
            .with_runtime(runtime),
    ));
    plugins.push(Arc::new(AuthorizationPlugin));
    plugins.push(Arc::new(RbacPlugin));
    plugins.extend(middle);
    plugins.push(breaker.clone() as Arc<dyn Plugin>);
    plugins.push(Arc::new(BudgetPlugin::new(spend).with_webhooks(webhooks)));
    plugins.push(Arc::new(context_window::ContextWindowPlugin));
    plugins.push(Arc::new(RateLimitPlugin));
    (PluginRegistry::new(plugins), breaker)
}

