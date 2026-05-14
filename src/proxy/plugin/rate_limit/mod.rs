//! Rate-limit plugin: enforces RPM/RPD/TPM/TPD windows plus concurrent
//! request limits, both per api-key and per model. Sits as the last
//! gate in front of the upstream call so successful pre-checks reflect
//! the actual cost about to be incurred.

pub mod cluster;
mod concurrent;
mod ratelimit;

#[cfg(feature = "distributed-ratelimit-dragonfly")]
pub use ratelimit::dragonfly::{DragonflyRateLimiter, DragonflyRateLimiterConfig};
#[cfg(feature = "distributed-ratelimit-dragonfly")]
pub fn dragonfly_config_from_env() -> Option<DragonflyRateLimiterConfig> {
    DragonflyRateLimiterConfig::from_env()
}
pub use ratelimit::set_rate_limiter;

pub use peek::{peek_concurrent, peek_ratelimit};

mod peek {
    //! Read-only snapshots of the live limiters for the admin stats
    //! endpoint. Never mutates state.

    use super::{concurrent::get_concurrency_limiter, ratelimit::{RateLimitRule, get_rate_limiter}};

    #[derive(Debug, Clone, Copy)]
    pub struct PeekInfo {
        #[allow(dead_code)]
        pub limit: u64,
        pub remaining: u64,
    }

    /// Read-only RPM/TPM/RPD/TPD check — calls the limiter with
    /// commit=false so the counter is untouched. Cost is 0 so the
    /// remaining figure reflects the current window state without
    /// the caller's request weight applied.
    pub async fn peek_ratelimit(key: &str, limit: u64, window_secs: u64) -> PeekInfo {
        let limiter = get_rate_limiter();
        match limiter
            .incoming(key, RateLimitRule::new(limit, window_secs), 0, false)
            .await
        {
            Ok(info) => PeekInfo {
                limit: info.limit,
                remaining: info.remaining,
            },
            // Internal error or "exceeded" both report 0 remaining;
            // we never want this endpoint to fail because the limiter
            // disagrees with the configured limit during a brief race.
            Err(_) => PeekInfo { limit, remaining: 0 },
        }
    }

    pub fn peek_concurrent(key: &str) -> u64 {
        get_concurrency_limiter().current(key)
    }
}

use async_trait::async_trait;
use axum::{
    body::Body,
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use concurrent::{
    ConcurrencyPermits,
    utils::{ConcurrencyLimitResponse, ConcurrencyState, run_concurrency_check},
};
use fastrace::local::LocalSpan;
use log::error;
use metrics::counter;
use ratelimit::{
    RateLimitError as InnerRateLimitError,
    utils::{CheckPhase, RateLimitResponse, RateLimitState, run_check},
};
use thiserror::Error;

use crate::{
    config::entities::types::RateLimitMetric,
    utils::metrics::RATELIMIT_THROTTLED_KEY,
};

use crate::{
    config::entities::{ApiKey, Model, ResourceEntry},
    gateway::types::common::Usage,
    proxy::{
        context::RequestContext,
        plugin::types::{Plugin, PluginRejection},
    },
};

#[derive(Debug, Error)]
pub enum RateLimitError {
    #[error("Rate limit exceeded")]
    Raw(Response<Body>),
}

impl IntoResponse for RateLimitError {
    fn into_response(self) -> Response {
        match self {
            RateLimitError::Raw(resp) => resp,
        }
    }
}

fn metric_label(m: &RateLimitMetric) -> &'static str {
    match m {
        RateLimitMetric::RPM => "rpm",
        RateLimitMetric::RPD => "rpd",
        RateLimitMetric::TPM => "tpm",
        RateLimitMetric::TPD => "tpd",
        RateLimitMetric::Concurrency => "concurrency",
    }
}

fn record_throttle(scope: &'static str, metric: &'static str) {
    counter!(
        RATELIMIT_THROTTLED_KEY,
        "scope" => scope,
        "metric" => metric,
    )
    .increment(1);
    LocalSpan::add_property(|| ("llmrails.ratelimit.throttled", "true"));
    LocalSpan::add_property(|| ("llmrails.ratelimit.scope", scope));
    LocalSpan::add_property(|| ("llmrails.ratelimit.metric", metric));
}

#[derive(Debug, Default)]
pub struct RateLimitPlugin;

#[async_trait]
impl Plugin for RateLimitPlugin {
    fn name(&self) -> &'static str {
        "rate_limit"
    }

    async fn pre_upstream(&self, ctx: &mut RequestContext) -> Result<(), PluginRejection> {
        let (api_key, model) = get_resources(ctx).await;
        let pre_cost = pre_check_cost(ctx).await;
        let api_key_rate_limit_result = run_check(&api_key, CheckPhase::Pre(pre_cost)).await;
        let model_rate_limit_result = run_check(&model, CheckPhase::Pre(pre_cost)).await;

        {
            let mut guard = ctx.extensions_mut().await;
            if guard.get::<RateLimitState>().is_none() {
                guard.insert(RateLimitState::new());
            }
            let state = guard
                .get_mut::<RateLimitState>()
                .expect("rate limit state should be initialized in context");

            match api_key_rate_limit_result {
                Ok(results) => state.store_pre_check(results),
                Err((metric, error)) => {
                    record_throttle("apikey", metric_label(&metric));
                    return Err(RateLimitError::Raw(
                        RateLimitResponse::new(api_key.id.clone(), metric, error)
                            .into_response(),
                    )
                    .into());
                }
            }

            match model_rate_limit_result {
                Ok(results) => state.store_pre_check(results),
                Err((metric, error)) => {
                    record_throttle("model", metric_label(&metric));
                    return Err(RateLimitError::Raw(
                        RateLimitResponse::new(model.id.clone(), metric, error).into_response(),
                    )
                    .into());
                }
            }
        }

        let api_key_concurrency_result = run_concurrency_check(&api_key).await;
        let model_concurrency_result = run_concurrency_check(&model).await;
        let mut permits = Vec::new();

        {
            let mut guard = ctx.extensions_mut().await;
            if guard.get::<ConcurrencyState>().is_none() {
                guard.insert(ConcurrencyState::new());
            }

            {
                let state = guard
                    .get_mut::<ConcurrencyState>()
                    .expect("concurrency state should be initialized in context");

                match api_key_concurrency_result {
                    None => {}
                    Some(Ok(permit)) => {
                        state.store_check(permit.info.clone());
                        permits.push(permit);
                    }
                    Some(Err(error)) => {
                        record_throttle("apikey", "concurrency");
                        return Err(RateLimitError::Raw(
                            ConcurrencyLimitResponse::new(api_key.id.clone(), error)
                                .into_response(),
                        )
                        .into());
                    }
                }

                match model_concurrency_result {
                    None => {}
                    Some(Ok(permit)) => {
                        state.store_check(permit.info.clone());
                        permits.push(permit);
                    }
                    Some(Err(error)) => {
                        record_throttle("model", "concurrency");
                        return Err(RateLimitError::Raw(
                            ConcurrencyLimitResponse::new(model.id.clone(), error)
                                .into_response(),
                        )
                        .into());
                    }
                }
            }

            if !permits.is_empty() {
                guard.insert(ConcurrencyPermits(permits));
            }
        }

        Ok(())
    }

    async fn post_upstream(
        &self,
        ctx: &mut RequestContext,
        usage: &Usage,
        _streamed: bool,
    ) {
        let Some(total_tokens) = usage.resolved_total_tokens().map(u64::from) else {
            error!("Rate limit post_check: usage.total_tokens is missing");
            return;
        };
        run_post_check(ctx, total_tokens).await;
    }

    async fn inject_response_headers(
        &self,
        ctx: &mut RequestContext,
        headers: &mut HeaderMap,
    ) {
        let mut guard = ctx.extensions_mut().await;
        if let Some(state) = guard.get_mut::<RateLimitState>() {
            state.add_headers(headers);
        }
        if let Some(state) = guard.get_mut::<ConcurrencyState>() {
            state.add_headers(headers);
        }
    }
}

/// Drop any rate-limit state that's bound to a single upstream
/// attempt — concurrency permits in particular hold semaphore slots
/// that need to be released before the next attempt acquires its own.
///
/// Called by the handler between fallback attempts so a stale permit
/// from a failed primary doesn't survive into the retry.
pub fn drop_attempt_state(ext: &mut http::Extensions) {
    ext.remove::<ConcurrencyPermits>();
}

async fn get_resources(ctx: &RequestContext) -> (ResourceEntry<ApiKey>, ResourceEntry<Model>) {
    let guard = ctx.extensions().await;
    let api_key = guard
        .get::<ResourceEntry<ApiKey>>()
        .cloned()
        .expect("apikey should exist in context");
    let model = guard
        .get::<ResourceEntry<Model>>()
        .cloned()
        .expect("model should exist in context");
    (api_key, model)
}

/// Worst-case TPM cost for the pre-check.
///
/// When `format_handler` tokenized the request we charge
/// `prompt + max_tokens` (post_upstream records the actual delta).
/// Without an estimate we fall back to `1` — the original probe
/// behaviour, which only fires when the bucket is literally one
/// token from full but keeps RPM/RPD checks working.
async fn pre_check_cost(ctx: &RequestContext) -> u64 {
    let Some(estimate) = ctx
        .extensions()
        .await
        .get::<crate::proxy::PromptTokenEstimate>()
        .cloned()
    else {
        return 1;
    };
    u64::from(estimate.prompt_tokens)
        + u64::from(estimate.max_completion_tokens.unwrap_or(0))
}

async fn run_post_check(ctx: &mut RequestContext, total_tokens: u64) {
    let (api_key, model) = get_resources(ctx).await;
    let api_key_result = run_check(&api_key, CheckPhase::Post(total_tokens)).await;
    let model_result = run_check(&model, CheckPhase::Post(total_tokens)).await;

    let mut guard = ctx.extensions_mut().await;
    // Cache hits and other short-circuit paths reach post_upstream
    // without having run pre_upstream — in that case RateLimitState
    // hasn't been initialised. Lazily insert here so we never panic;
    // a cache hit legitimately has no rate-limit pre-check to merge
    // results against.
    if guard.get::<RateLimitState>().is_none() {
        guard.insert(RateLimitState::new());
    }
    let state = guard
        .get_mut::<RateLimitState>()
        .expect("rate limit state was just inserted above");

    match api_key_result {
        Ok(results) => state.store_post_check(results),
        Err((metric, InnerRateLimitError::Internal(msg))) => {
            error!("Post-check error for api_key: metric={metric:?}, error={msg}");
        }
        Err(_) => {}
    }

    match model_result {
        Ok(results) => state.store_post_check(results),
        Err((metric, InnerRateLimitError::Internal(msg))) => {
            error!("Post-check error for model: metric={metric:?}, error={msg}");
        }
        Err(_) => {}
    }
}
