//! Lightweight observability summary endpoint.
//!
//! Returns lifetime aggregates maintained by [`RingSink`] (process
//! start, total requests / errors, total tokens, total cost). Cheap
//! to call — every field is an `AtomicU64::load(Relaxed)`. Intended
//! for the built-in dashboard "since process start" tiles; for longer
//! windows or richer breakdowns, point your OTel collector at the
//! existing Prometheus exporter.

use llmrails_core::health::HealthStatus;
use axum::{Json, extract::State, response::IntoResponse};
use utoipa::ToSchema;

use crate::{admin::AppState, events::LifetimeSnapshot};

pub const OPENAPI_TAG: &str = "Observability";

#[derive(Debug, serde::Serialize, ToSchema)]
pub struct SummaryResponse {
    pub lifetime: LifetimeSnapshot,
}

#[derive(Debug, serde::Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderState {
    Healthy,
    Degraded,
    Down,
    Unknown,
}

#[derive(Debug, serde::Serialize, ToSchema)]
pub struct ProviderHealthEntry {
    pub provider_id: String,
    pub provider_name: String,
    pub state: ProviderState,
    pub reason: Option<String>,
}

#[derive(Debug, serde::Serialize, ToSchema)]
pub struct ProvidersResponse {
    pub total: usize,
    pub list: Vec<ProviderHealthEntry>,
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/observability/summary",
    tag = OPENAPI_TAG,
    responses(
        (status = 200, description = "Process-lifetime traffic counters", body = SummaryResponse)
    )
)]
pub async fn summary(State(state): State<AppState>) -> axum::response::Response {
    Json(SummaryResponse {
        lifetime: state.ring_sink().lifetime(),
    })
    .into_response()
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/observability/providers",
    tag = OPENAPI_TAG,
    responses(
        (status = 200, description = "Per-provider health snapshot from the circuit breaker", body = ProvidersResponse)
    )
)]
pub async fn providers(State(state): State<AppState>) -> axum::response::Response {
    let providers = state.resources.providers.list();
    let snapshot = state
        .breaker()
        .map(|b| b.provider_health_snapshot())
        .unwrap_or_default();
    let by_id: std::collections::HashMap<String, HealthStatus> =
        snapshot.into_iter().collect();

    let mut list = Vec::with_capacity(providers.len());
    for entry in providers.values() {
        let id = entry.id.clone();
        let status = by_id.get(&id);
        let (state_val, reason) = match status {
            Some(HealthStatus::Healthy) => (ProviderState::Healthy, None),
            Some(HealthStatus::Degraded(r)) => (
                ProviderState::Degraded,
                Some(r.to_string()),
            ),
            Some(HealthStatus::Down(r)) => (ProviderState::Down, Some(r.to_string())),
            None => (ProviderState::Unknown, None),
        };
        list.push(ProviderHealthEntry {
            provider_id: id,
            provider_name: entry.name.clone(),
            state: state_val,
            reason,
        });
    }
    list.sort_by(|a, b| a.provider_name.cmp(&b.provider_name));

    Json(ProvidersResponse {
        total: list.len(),
        list,
    })
    .into_response()
}
