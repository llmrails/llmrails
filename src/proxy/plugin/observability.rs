//! Observability plugin: stamps the request id and start instant,
//! records metrics (latency, tokens, first-token, cost), and emits
//! structured request events on completion or failure.
//!
//! This plugin replaces the legacy `hooks::observability::*` free
//! functions; all of that logic now lives in lifecycle methods on the
//! [`ObservabilityPlugin`] type.

use std::{
    sync::Arc,
    time::{Instant, SystemTime},
};

use async_trait::async_trait;
use llmrails_core::{error::ProviderErrorClass, pricing::Pricing};
use metrics::{counter, histogram};
use uuid::Uuid;

use crate::{
    config::entities::{ApiKey, Model, Provider, ResourceEntry},
    events::{
        CapturedRequestBody, CapturedResponseBody, Event, EventStatus, IdempotencyKey,
        LogCaptureConfig, LogSampleFlag,
    },
    gateway::types::common::Usage,
    proxy::{
        context::RequestContext,
        plugin::{
            auth::RequestModel,
            types::{Plugin, PluginRejection},
        },
    },
    spend::{ScopeKind, SpendAggregator},
};

/// Wall-clock start instant, stamped on `on_request_received` and used
/// for latency histograms and event timestamps.
#[derive(Clone)]
struct StartTime(Instant);

/// UUID assigned at the start of the request; included in every emitted
/// [`Event`] so metrics and events can be correlated.
#[derive(Clone)]
struct RequestId(String);

#[derive(Debug)]
pub struct ObservabilityPlugin {
    spend: Arc<SpendAggregator>,
    capture: LogCaptureConfig,
    /// Optional live-read of the sample rate from runtime settings;
    /// when set, overrides `capture.sample_rate` on each request.
    runtime: Option<Arc<crate::config::entities::RuntimeStore>>,
}

impl ObservabilityPlugin {
    pub fn new(spend: Arc<SpendAggregator>) -> Self {
        Self {
            spend,
            capture: LogCaptureConfig::default(),
            runtime: None,
        }
    }

    pub fn with_capture(mut self, capture: LogCaptureConfig) -> Self {
        self.capture = capture;
        self
    }

    pub fn with_runtime(mut self, runtime: Arc<crate::config::entities::RuntimeStore>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    fn effective_sample_rate(&self) -> f64 {
        if let Some(rs) = &self.runtime {
            rs.current().logging.sample_rate
        } else {
            self.capture.sample_rate
        }
    }
}

#[async_trait]
impl Plugin for ObservabilityPlugin {
    fn name(&self) -> &'static str {
        "observability"
    }

    async fn on_request_received(&self, ctx: &mut RequestContext) -> Result<(), PluginRejection> {
        // Sampling decision is made once per request, before any
        // attempt runs, so retries within the same request observe
        // the same decision. Sample rate is re-read from runtime
        // settings on every request when a RuntimeStore is wired.
        let rate = self.effective_sample_rate();
        let sampled = if !self.capture.enabled {
            false
        } else if rate >= 1.0 {
            true
        } else if rate <= 0.0 {
            false
        } else {
            // Cheap PRNG, good enough for sampling decisions. Use the
            // Uuid we're about to stamp as the entropy source so we
            // don't pull in `rand` for this path.
            let bits = Uuid::new_v4().as_u128();
            ((bits & 0xFFFF) as f64 / 65_535.0) < rate
        };

        let mut ext = ctx.extensions_mut().await;
        ext.insert(StartTime(Instant::now()));
        ext.insert(RequestId(Uuid::new_v4().to_string()));
        ext.insert(LogSampleFlag(sampled));
        ext.insert(self.capture);
        ext.insert(IdempotencyKey(Uuid::new_v4().to_string()));
        Ok(())
    }

    async fn on_first_token(&self, ctx: &mut RequestContext) {
        let model_name = get_request_model_name(ctx).await;
        histogram!(
            crate::utils::metrics::LLM_FIRST_TOKEN_LATENCY_KEY,
            "model" => model_name,
        )
        .record(start_time_elapsed_ms(ctx).await as f64);
    }

    async fn post_upstream(&self, ctx: &mut RequestContext, usage: &Usage, streamed: bool) {
        record_completion(ctx, usage, streamed, &self.spend).await;
    }

    async fn on_error(
        &self,
        ctx: &mut RequestContext,
        class: ProviderErrorClass,
        http_status: Option<u16>,
    ) {
        record_error(ctx, class, http_status).await;
    }
}

async fn get_request_model_name(ctx: &RequestContext) -> String {
    ctx.extensions()
        .await
        .get::<RequestModel>()
        .expect("RequestModel should be in context")
        .0
        .clone()
}

async fn start_time_elapsed_ms(ctx: &RequestContext) -> u128 {
    ctx.extensions()
        .await
        .get::<StartTime>()
        .expect("StartTime should be in context")
        .0
        .elapsed()
        .as_millis()
}

async fn get_request_id(ctx: &RequestContext) -> Option<String> {
    ctx.extensions()
        .await
        .get::<RequestId>()
        .map(|r| r.0.clone())
}

async fn captured_bodies_from(ctx: &RequestContext) -> (Option<String>, Option<String>) {
    let ext = ctx.extensions().await;
    let sampled = ext.get::<LogSampleFlag>().is_some_and(|s| s.0);
    if !sampled {
        return (None, None);
    }
    let req = ext.get::<CapturedRequestBody>().map(|b| b.0.clone());
    let resp = ext.get::<CapturedResponseBody>().map(|b| b.0.clone());
    (req, resp)
}

async fn record_completion(
    ctx: &mut RequestContext,
    usage: &Usage,
    streamed: bool,
    spend: &SpendAggregator,
) {
    let model_name = get_request_model_name(ctx).await;
    let latency_ms = start_time_elapsed_ms(ctx).await as u64;

    histogram!(
        crate::utils::metrics::LLM_LATENCY_KEY,
        "model" => model_name.clone(),
    )
    .record(latency_ms as f64);

    // Proxy overhead = total request window minus upstream call wall
    // time, as captured by the format handler. Absent on paths that
    // never invoked an upstream (cache hit) — in which case there's no
    // meaningful proxy_overhead to emit.
    if let Some(upstream) = ctx
        .extensions()
        .await
        .get::<crate::proxy::UpstreamCallElapsed>()
        .copied()
    {
        let upstream_ms = upstream.0.as_millis() as u64;
        let overhead_ms = latency_ms.saturating_sub(upstream_ms);
        histogram!(
            crate::utils::metrics::PROXY_OVERHEAD_KEY,
            "model" => model_name.clone(),
        )
        .record(overhead_ms as f64);
    }

    record_token_usage(&model_name, usage);

    let resources = ctx.app_state().resources();
    let resolved = {
        let ext = ctx.extensions().await;
        let model_entry = ext.get::<ResourceEntry<Model>>().cloned();
        let key_entry = ext.get::<ResourceEntry<ApiKey>>().cloned();
        model_entry.zip(key_entry)
    };

    let Some((model_entry, key_entry)) = resolved else {
        return;
    };
    let Some(provider_entry) = model_entry.provider(&resources) else {
        return;
    };

    // Cost resolution: operator-configured override beats the baked
    // LiteLLM table. Overrides are looked up by the upstream model
    // identifier (`Model.model`) — the same string we send to the
    // provider — so naming a self-hosted or contractually-priced
    // model in /custom-pricing is enough to start computing real
    // cost without rebuilding the gateway.
    let cost = resources
        .pricing_overrides
        .get_by_model(&model_entry.model)
        .map(|ovr| cost_from_override(&ovr, usage))
        .or_else(|| {
            Pricing::embedded().compute_cost(
                provider_entry.provider_type(),
                &model_entry.model,
                usage,
            )
        });

    if let Some(c) = cost {
        histogram!(
            crate::utils::metrics::LLM_COST_USD_KEY,
            "model" => model_entry.name.clone(),
            "provider" => provider_entry.provider_type(),
        )
        .record(c);

        // Record into the in-process spend aggregator so the budget
        // plugin sees this cost on the next request.
        let now = SystemTime::now();
        let input_tokens = u64::from(usage.input_tokens.unwrap_or(0));
        let output_tokens = u64::from(usage.output_tokens.unwrap_or(0));
        spend.record(
            ScopeKind::Key,
            &key_entry.id,
            c,
            input_tokens,
            output_tokens,
            now,
        );
        spend.record(
            ScopeKind::Model,
            &model_entry.id,
            c,
            input_tokens,
            output_tokens,
            now,
        );
        spend.record(
            ScopeKind::Provider,
            &provider_entry.id,
            c,
            input_tokens,
            output_tokens,
            now,
        );
    }

    let request_id = get_request_id(ctx)
        .await
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let (request_body, response_body) = captured_bodies_from(ctx).await;

    let event = build_event(
        request_id,
        latency_ms,
        streamed,
        &model_name,
        &key_entry,
        &model_entry,
        &provider_entry,
        usage,
        cost,
        EventStatus::Ok,
        None,
        None,
        request_body,
        response_body,
    );
    ctx.app_state().events().emit(event);
}

async fn record_error(
    ctx: &mut RequestContext,
    class: ProviderErrorClass,
    http_status: Option<u16>,
) {
    let resources = ctx.app_state().resources();
    let resolved = {
        let ext = ctx.extensions().await;
        let model_entry = ext.get::<ResourceEntry<Model>>().cloned();
        let key_entry = ext.get::<ResourceEntry<ApiKey>>().cloned();
        model_entry.zip(key_entry)
    };

    let Some((model_entry, key_entry)) = resolved else {
        // Pre-flight rejections (auth, rate-limit pre_check) don't have
        // a model in context yet. Skip the event — pre-flight metrics
        // already cover this and we'd otherwise emit half-populated
        // rows.
        return;
    };
    let Some(provider_entry) = model_entry.provider(&resources) else {
        return;
    };

    let request_id = get_request_id(ctx)
        .await
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let latency_ms = start_time_elapsed_ms(ctx).await as u64;
    let empty_usage = Usage::default();
    let requested_model = get_request_model_name(ctx).await;
    let (request_body, _response_body) = captured_bodies_from(ctx).await;

    let event = build_event(
        request_id,
        latency_ms,
        false,
        &requested_model,
        &key_entry,
        &model_entry,
        &provider_entry,
        &empty_usage,
        None,
        EventStatus::Error,
        Some(class.as_str().to_string()),
        http_status,
        request_body,
        None,
    );
    ctx.app_state().events().emit(event);
}

/// Apply a [`PricingOverride`] to a usage row. Mirrors the math
/// `pricing::compute_cost_for` does for the LiteLLM table, but uses
/// operator-configured rates instead of the baked-in values.
fn cost_from_override(over: &crate::config::entities::PricingOverride, usage: &Usage) -> f64 {
    let input = usage.input_tokens.unwrap_or(0) as f64;
    let output = usage.output_tokens.unwrap_or(0) as f64;
    let cache_read = usage.cache_read_input_tokens.unwrap_or(0) as f64;
    let cache_creation = usage.cache_creation_input_tokens.unwrap_or(0) as f64;
    // Cache-read tokens are usually billed at a discount and shouldn't
    // be double-charged at the input rate; subtract them out the same
    // way pricing.rs does.
    let billable_input = (input - cache_read).max(0.0);
    billable_input * over.input_per_token()
        + output * over.output_per_token()
        + cache_read * over.cache_read_per_token()
        + cache_creation * over.cache_write_per_token()
}

fn record_token_usage(model_name: &str, usage: &Usage) {
    counter!(
        crate::utils::metrics::TOKEN_COUNT_KEY,
        "type" => "prompt",
        "model" => model_name.to_string(),
    )
    .increment(usage.input_tokens.unwrap_or(0) as u64);

    counter!(
        crate::utils::metrics::TOKEN_COUNT_KEY,
        "type" => "completion",
        "model" => model_name.to_string(),
    )
    .increment(usage.output_tokens.unwrap_or(0) as u64);

    counter!(
        crate::utils::metrics::TOKEN_COUNT_KEY,
        "type" => "total",
        "model" => model_name.to_string(),
    )
    .increment(usage.resolved_total_tokens().map(u64::from).unwrap_or(0));
}

#[allow(clippy::too_many_arguments)]
fn build_event(
    request_id: String,
    latency_ms: u64,
    streamed: bool,
    requested_model: &str,
    key: &ResourceEntry<ApiKey>,
    model: &ResourceEntry<Model>,
    provider: &ResourceEntry<Provider>,
    usage: &Usage,
    cost_usd: Option<f64>,
    status: EventStatus,
    error_class: Option<String>,
    http_status: Option<u16>,
    request_body: Option<String>,
    response_body: Option<String>,
) -> Event {
    Event {
        request_id,
        ts: SystemTime::now(),
        latency_ms,
        key_id: key.id.clone(),
        requested_model: requested_model.to_string(),
        model_id: model.id.clone(),
        model_name: model.name.clone(),
        upstream_model: model.model.clone(),
        provider_id: provider.id.clone(),
        provider_type: provider.provider_type().to_string(),
        streamed,
        input_tokens: usage.input_tokens.unwrap_or(0),
        output_tokens: usage.output_tokens.unwrap_or(0),
        total_tokens: usage.resolved_total_tokens().unwrap_or(0),
        cache_read_input_tokens: usage.cache_read_input_tokens.unwrap_or(0),
        cache_creation_input_tokens: usage.cache_creation_input_tokens.unwrap_or(0),
        cost_usd,
        status,
        error_class,
        http_status,
        request_body,
        response_body,
    }
}
