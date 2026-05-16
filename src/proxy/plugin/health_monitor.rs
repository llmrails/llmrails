//! Background task that probes every configured [`Provider`] on an
//! interval and reports the outcome to the [`CircuitBreakerPlugin`].
//!
//! Today we ship a generic OpenAI-compatible HTTP prober — it works
//! for every provider whose API exposes a `/models` endpoint at the
//! configured base URL. Bedrock has no usable GET-style health
//! endpoint and is skipped here; its breaker still trips from real
//! request failures.
//!
//! [`Provider`]: crate::config::entities::Provider

use std::{sync::Arc, time::Duration};

use llmrails_core::health::{HttpProbe, ProviderHealth};
use log::{debug, warn};
use tokio::task::JoinHandle;

use crate::{
    config::entities::{Provider, ResourceRegistry},
    proxy::plugin::circuit_breaker::CircuitBreakerPlugin,
    webhooks::WebhookDispatcher,
};

/// How often each provider is probed by the background task.
pub const DEFAULT_PROBE_INTERVAL: Duration = Duration::from_secs(30);

/// Build an [`HttpProbe`] for the provider, or `None` when the
/// provider variant has no usable HTTP health endpoint (e.g. Bedrock).
fn prober_for(provider: &Provider) -> Option<HttpProbe> {
    if !provider.provider.is_openai_compatible() {
        // Anthropic, Gemini, Azure, and Bedrock have different shapes;
        // skip for v1. Their breakers still react to real failures.
        return None;
    }
    let base_url = provider.provider.api_base()?;
    if base_url.is_empty() {
        return None;
    }
    let mut probe = HttpProbe::for_openai_compatible(provider.provider_type(), base_url);
    if let Some(token) = provider.provider.api_key() {
        probe = probe.with_bearer(token);
    }
    Some(probe)
}

/// Spawn a background task that polls each provider every
/// `interval_dur` (or the value in `runtime.operations.health_probe_interval_secs`
/// when `runtime` is supplied — re-read at each iteration so admins
/// can speed up / slow down probing without restart) and feeds the
/// outcome into `breaker`. The returned handle keeps the loop alive
/// for the process lifetime — drop the handle or call `.abort()` to
/// stop probing.
pub fn spawn(
    resources: Arc<ResourceRegistry>,
    breaker: Arc<CircuitBreakerPlugin>,
    webhooks: WebhookDispatcher,
    interval_dur: Duration,
    runtime: Option<Arc<crate::config::entities::RuntimeStore>>,
) -> JoinHandle<()> {
    // Supervised: the probe loop only references `Arc`s, so we can
    // rebuild a fresh future on panic and keep monitoring instead of
    // silently going blind to provider health.
    crate::utils::supervisor::spawn_supervised("health_monitor", move || {
        let resources = resources.clone();
        let breaker = breaker.clone();
        let webhooks = webhooks.clone();
        let runtime = runtime.clone();
        async move {
            loop {
                let cadence = match &runtime {
                    Some(rs) => Duration::from_secs(
                        rs.current().operations.health_probe_interval_secs,
                    ),
                    None => interval_dur,
                };
                tokio::time::sleep(cadence).await;
                let snapshot = resources.providers.list();
                for entry in snapshot.values() {
                    let Some(probe) = prober_for(entry) else {
                        continue;
                    };
                    let provider_id = entry.id.clone();
                    let breaker = breaker.clone();
                    let webhooks = webhooks.clone();
                    tokio::spawn(async move {
                        let prior = breaker.provider_health(&provider_id);
                        let status = probe.probe().await;
                        debug!(
                            "health probe {prober}={status} for provider {provider_id}",
                            prober = probe.prober_name(),
                        );
                        if !status.is_usable() {
                            warn!(
                                "provider {provider_id} reported as {status} — opening circuit",
                            );
                        }
                        // Edge-triggered webhook: fire on transitions only,
                        // not every tick. Considers `prior` (the previous
                        // recorded status) to decide direction.
                        let was_usable = prior.as_ref().is_none_or(|p| p.is_usable());
                        let now_usable = status.is_usable();
                        if was_usable && !now_usable {
                            webhooks.emit(
                                crate::config::entities::webhooks::events::PROVIDER_DOWN,
                                &serde_json::json!({
                                    "provider_id": provider_id,
                                    "reason": status.reason(),
                                }),
                            );
                        } else if !was_usable && now_usable {
                            webhooks.emit(
                                crate::config::entities::webhooks::events::PROVIDER_RECOVERED,
                                &serde_json::json!({ "provider_id": provider_id }),
                            );
                        }
                        breaker.report_provider_health(&provider_id, status);
                    });
                }
            }
        }
    })
}
