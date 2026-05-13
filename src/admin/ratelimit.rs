//! Read-only ratelimit stats endpoint.
//!
//! Reports per-model current consumption for every metric the model
//! has configured. The endpoint is admin-only and never mutates the
//! limiter (every metric is queried with `commit=false`, the
//! concurrency counter is read via `current()` without acquiring a
//! slot). With ~50 configured models × 5 metrics that's ≤ 250 in-
//! process hashmap lookups per call; the in-memory backend keeps
//! this in the sub-millisecond range.

use axum::{
    Json,
    extract::{Query, State},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use metrics::gauge;

use crate::{
    admin::AppState,
    config::entities::types::{HasRateLimit, RateLimitMetric},
    proxy::ratelimit_peek::{peek_concurrent, peek_ratelimit},
    utils::metrics::RATELIMIT_CONSUMPTION_PCT_KEY,
};

pub const OPENAPI_TAG: &str = "RateLimit";

#[derive(Debug, Deserialize)]
pub struct StatsQuery {
    /// Scope to report on. Currently `model` is supported. `apikey`
    /// will be added in a follow-up.
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MetricStat {
    pub metric: &'static str,
    pub limit: u64,
    pub consumed: u64,
    pub remaining: u64,
    /// Window length in seconds (60 for *_per_minute, 86400 for *_per_day, 0 for concurrency).
    pub window_secs: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ScopeStats {
    pub scope: &'static str,
    /// Stable identifier (model name for `model`, api-key uuid for `apikey`).
    pub id: String,
    pub display_name: String,
    pub metrics: Vec<MetricStat>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct StatsResponse {
    pub total: usize,
    pub list: Vec<ScopeStats>,
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/ratelimit/stats",
    tag = OPENAPI_TAG,
    params(
        ("scope" = Option<String>, Query, description = "Currently only `model` is supported")
    ),
    responses(
        (status = 200, description = "Per-scope ratelimit consumption snapshot", body = StatsResponse)
    )
)]
pub async fn list_stats(
    State(state): State<AppState>,
    Query(q): Query<StatsQuery>,
) -> Response {
    let scope = q.scope.as_deref().unwrap_or("model");
    if scope != "model" {
        // Keep the endpoint open for `apikey` later. For now respond
        // with an empty list rather than 400 so the UI can pre-render.
        return Json(StatsResponse {
            total: 0,
            list: Vec::new(),
        })
        .into_response();
    }

    let snapshot = state.resources.models.list();
    let mut out = Vec::new();
    let mut max_pct: std::collections::HashMap<&'static str, f64> =
        std::collections::HashMap::new();
    for entry in snapshot.values() {
        let Some(limits) = entry.rate_limit() else {
            continue;
        };
        let mut metrics = Vec::new();

        // RPM / TPM / RPD / TPD — query each metric read-only.
        for (metric, limit_value, window_secs) in [
            (RateLimitMetric::RPM, limits.request_per_minute, 60u64),
            (RateLimitMetric::RPD, limits.request_per_day, 86400),
            (RateLimitMetric::TPM, limits.token_per_minute, 60),
            (RateLimitMetric::TPD, limits.token_per_day, 86400),
        ] {
            let Some(limit) = limit_value else { continue };
            let key = entry.rate_limit_key(metric.clone());
            let info = peek_ratelimit(&key, limit, window_secs).await;
            let consumed = limit.saturating_sub(info.remaining);
            let pct = if limit == 0 {
                0.0
            } else {
                (consumed as f64 / limit as f64) * 100.0
            };
            let label = metric_str(&metric);
            let entry_pct = max_pct.entry(label).or_insert(0.0);
            if pct > *entry_pct {
                *entry_pct = pct;
            }
            metrics.push(MetricStat {
                metric: label,
                limit,
                consumed,
                remaining: info.remaining,
                window_secs,
            });
        }

        if let Some(limit) = limits.request_concurrency {
            let key = entry.rate_limit_key(RateLimitMetric::Concurrency);
            let consumed = peek_concurrent(&key);
            let pct = if limit == 0 {
                0.0
            } else {
                (consumed as f64 / limit as f64) * 100.0
            };
            let entry_pct = max_pct.entry("concurrency").or_insert(0.0);
            if pct > *entry_pct {
                *entry_pct = pct;
            }
            metrics.push(MetricStat {
                metric: "concurrency",
                limit,
                consumed,
                remaining: limit.saturating_sub(consumed),
                window_secs: 0,
            });
        }

        if metrics.is_empty() {
            continue;
        }

        out.push(ScopeStats {
            scope: "model",
            id: entry.id.clone(),
            display_name: entry.name.clone(),
            metrics,
        });
    }

    // Stable ordering for the UI.
    out.sort_by(|a, b| a.display_name.cmp(&b.display_name));

    // Publish per-(scope, metric) max-consumption gauges. Cardinality
    // is bounded to {model,apikey} × {rpm,rpd,tpm,tpd,concurrency}; we
    // emit one series per metric we observed, never per model.
    for (metric_label, pct) in max_pct.iter() {
        gauge!(
            RATELIMIT_CONSUMPTION_PCT_KEY,
            "scope" => "model",
            "metric" => *metric_label,
        )
        .set(*pct);
    }

    Json(StatsResponse {
        total: out.len(),
        list: out,
    })
    .into_response()
}

fn metric_str(m: &RateLimitMetric) -> &'static str {
    match m {
        RateLimitMetric::RPM => "rpm",
        RateLimitMetric::RPD => "rpd",
        RateLimitMetric::TPM => "tpm",
        RateLimitMetric::TPD => "tpd",
        RateLimitMetric::Concurrency => "concurrency",
    }
}
