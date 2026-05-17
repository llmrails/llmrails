mod span_attributes;
mod types;

use std::time::Duration;

use axum::{
    Json,
    extract::State,
    response::{IntoResponse, Response},
};
use fastrace::prelude::*;
use llmrails_core::error::ProviderErrorClass;
use log::error;
use span_attributes::{request_span_properties, response_span_properties};
pub use types::EmbeddingError;
use uuid::Uuid;

use crate::{
    cache::{CacheKeyConfig, CacheKeyScope, CachedResponse, build_cache_key},
    config::entities::{ApiKey, CacheScope, Model, ResourceEntry, RouteRetryPolicy},
    events::{CapturedRequestBody, CapturedResponseBody, LogCaptureConfig, LogSampleFlag},
    gateway::{
        error::GatewayError,
        types::{
            common::Usage,
            embed::{EmbeddingRequest, EmbeddingResponse},
        },
    },
    guardrails::{self, Action as GuardrailAction, Direction as GuardrailDirection},
    proxy::{
        AppState, RequestContext,
        context::inject_redaction_header,
        plugin::PluginRejection,
        provider::create_provider_instance,
        utils::trace::{policy::TelemetryPolicy, span_attributes::apply_span_properties},
    },
    utils::future::{WithSpan, maybe_timeout},
};

fn embedding_usage(response: &EmbeddingResponse) -> Usage {
    match &response.usage {
        Some(usage) => Usage {
            input_tokens: Some(usage.prompt_tokens),
            total_tokens: Some(usage.total_tokens),
            ..Default::default()
        },
        None => Usage::default(),
    }
}

pub async fn embeddings(
    State(state): State<AppState>,
    mut request_ctx: RequestContext,
    Json(mut request_data): Json<EmbeddingRequest>,
) -> Result<Response, EmbeddingError> {
    let plugins = state.plugins().clone();
    let telemetry_policy = TelemetryPolicy::from_runtime(state.runtime().current().as_ref());

    plugins.on_request_received(&mut request_ctx).await?;

    capture_request_body_if_sampled(&mut request_ctx, &request_data).await;

    let identifier = request_data.model.clone();
    plugins.on_authorize(&mut request_ctx, &identifier).await?;

    let route_seed = Uuid::new_v4().to_string();
    let resources = state.resources();
    let resolved = resources
        .resolve_attempts(&identifier, &route_seed)
        .ok_or(EmbeddingError::MissingModelInContext)?;

    let retry_on: Vec<String> = resolved
        .route
        .as_ref()
        .and_then(|r| r.retry_policy.as_ref())
        .map(|p| p.effective_retry_on())
        .unwrap_or_else(|| {
            RouteRetryPolicy::default_retry_on()
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        });
    let max_attempts = resolved
        .route
        .as_ref()
        .and_then(|r| r.retry_policy.as_ref())
        .and_then(|p| p.max_attempts.map(|m| m as usize))
        .unwrap_or(resolved.attempts.len())
        .min(resolved.attempts.len())
        .max(1);

    let input_rules = resolved
        .route
        .as_ref()
        .and_then(|r| r.guardrails.as_ref())
        .map(|g| guardrails::build_rules(&g.input, Some(resources.as_ref())))
        .unwrap_or_default();
    let output_rules = resolved
        .route
        .as_ref()
        .and_then(|r| r.guardrails.as_ref())
        .map(|g| guardrails::build_rules(&g.output, Some(resources.as_ref())))
        .unwrap_or_default();

    if let Some(reason) = run_input_guardrails(&request_data, &input_rules).await {
        return Err(PluginRejection::Guardrail(reason).into());
    }

    // PII redaction in-place. See format_handler for the long-form
    // rationale; this is the parallel wire-up for /v1/embeddings.
    let input_redactions = guardrails::maybe_redact_request_body(&input_rules, &mut request_data);
    if input_redactions > 0 {
        request_ctx
            .extensions_mut()
            .await
            .insert(crate::proxy::context::GuardrailRedactionCount(
                input_redactions,
            ));
    }

    let cache_active = resolved
        .route
        .as_ref()
        .and_then(|r| r.cache.as_ref())
        .is_some_and(|c| c.enabled);
    let principal_key_id: Option<String> = {
        let ext = request_ctx.extensions().await;
        ext.get::<ResourceEntry<ApiKey>>().map(|k| k.id.clone())
    };
    let cache_key = if cache_active {
        let body = serde_json::to_value(&request_data).unwrap_or(serde_json::Value::Null);
        let cache_cfg = resolved.route.as_ref().and_then(|r| r.cache.as_ref());
        let ignore = cache_cfg
            .map(|c| c.ignore_fields.clone())
            .unwrap_or_default();
        let scope = cache_cfg
            .map(|c| match c.scope {
                CacheScope::PerApiKey => CacheKeyScope::PerApiKey,
                CacheScope::Global => CacheKeyScope::Global,
            })
            .unwrap_or_default();
        let cfg = CacheKeyConfig {
            ignore_fields: ignore,
            scope,
        };
        Some(build_cache_key(
            &identifier,
            &body,
            &cfg,
            principal_key_id.as_deref(),
        ))
    } else {
        None
    };
    // Cache lookup, with singleflight de-duplication of concurrent
    // first-fires on the same key. Mirrors the format_handler pattern:
    // loop until we hit (serve and return) or become the leader for
    // the fetch. The returned guard lives for the rest of the handler
    // scope so successful store and any error path both wake waiters.
    use crate::cache::singleflight::{Acquired, LeaderGuard};
    let _sf_leader_guard: Option<LeaderGuard> = if let Some(key) = cache_key.as_deref() {
        loop {
            if let Some(hit) = state.cache().lookup(key).await
                && let Some(primary) = resolved.attempts.first()
            {
                crate::cache::record_lookup(crate::cache::CACHE_RESULT_HIT);
                metrics::counter!(
                    "llmrails_cache_singleflight_total",
                    "role" => "follower_hit"
                )
                .increment(1);
                prepare_attempt_context(&mut request_ctx, primary).await;
                plugins
                    .post_upstream(&mut request_ctx, &hit.usage, false)
                    .await;
                let mut resp = Json(hit.body).into_response();
                resp.headers_mut()
                    .insert("x-llmrails-cache", http::HeaderValue::from_static("hit"));
                plugins
                    .inject_response_headers(&mut request_ctx, resp.headers_mut())
                    .await;
                return Ok(resp);
            }
            match state.singleflight().acquire(key) {
                Acquired::Leader(guard) => {
                    crate::cache::record_lookup(crate::cache::CACHE_RESULT_MISS);
                    metrics::counter!(
                        "llmrails_cache_singleflight_total",
                        "role" => "leader"
                    )
                    .increment(1);
                    break Some(guard);
                }
                Acquired::Follower(follower) => {
                    metrics::counter!(
                        "llmrails_cache_singleflight_total",
                        "role" => "follower_wait"
                    )
                    .increment(1);
                    follower.wait().await;
                    // Loop and re-check cache; on miss contend for
                    // leadership ourselves.
                }
            }
        }
    } else {
        crate::cache::record_lookup(crate::cache::CACHE_RESULT_SKIP);
        None
    };

    let gateway = state.gateway();
    let mut last_error: Option<EmbeddingError> = None;

    for (idx, model_entry) in resolved.attempts.iter().take(max_attempts).enumerate() {
        prepare_attempt_context(&mut request_ctx, model_entry).await;
        request_data.model = model_entry.model.clone();

        let has_next_attempt = idx + 1 < resolved.attempts.len() && idx + 1 < max_attempts;

        if let Err(rej) = plugins.pre_upstream(&mut request_ctx).await {
            if rej.is_attempt_local() && has_next_attempt {
                last_error = Some(rej.into());
                continue;
            }
            return Err(rej.into());
        }

        let timeout = model_entry.timeout.map(Duration::from_millis);
        let provider = match model_entry.provider(resources.as_ref()) {
            Some(p) => p,
            None => {
                return Err(EmbeddingError::GatewayError(GatewayError::Internal(
                    format!("provider {} not found", model_entry.provider_id),
                )));
            }
        };
        let provider_instance = match create_provider_instance(gateway.as_ref(), &provider) {
            Ok(p) => p,
            Err(err) => return Err(err.into()),
        };
        let provider_base_url = provider_instance.effective_base_url().ok();

        let span = Span::enter_with_local_parent("llmrails.llm.embeddings");
        apply_span_properties(
            &span,
            request_span_properties(
                &request_data,
                provider_instance.def.as_ref(),
                provider_base_url.as_ref(),
                telemetry_policy,
            ),
        );
        span.add_property(|| ("llmrails.route.attempt_idx", idx.to_string()));
        if let Some(route) = resolved.route.as_ref() {
            span.add_property(|| ("llmrails.route.name", route.name.clone()));
        }

        let (response, span) = (WithSpan {
            inner: maybe_timeout(timeout, gateway.embed(&request_data, &provider_instance)),
            span: Some(span),
        })
        .await;

        match response {
            Ok(Ok(response)) => {
                let usage = embedding_usage(&response);
                span.add_properties(|| {
                    response_span_properties(&response, &usage, telemetry_policy)
                });
                if let Some(reason) = run_output_guardrails(&response, &output_rules).await {
                    plugins
                        .on_error(&mut request_ctx, ProviderErrorClass::Validation, None)
                        .await;
                    return Err(PluginRejection::Guardrail(reason).into());
                }
                if let Some(key) = cache_key.clone() {
                    let ttl_secs = resolved
                        .route
                        .as_ref()
                        .and_then(|r| r.cache.as_ref())
                        .map(|c| c.ttl_seconds)
                        .unwrap_or(300);
                    if let Ok(body_value) = serde_json::to_value(&response) {
                        state
                            .cache()
                            .store(
                                key,
                                CachedResponse {
                                    body: body_value,
                                    usage: usage.clone(),
                                    stored_at: std::time::Instant::now(),
                                    ttl: Duration::from_secs(ttl_secs),
                                    source_id: resolved.route.as_ref().map(|r| r.name.clone()),
                                    stream_frames: None,
                                    bytes_body: None,
                                },
                            )
                            .await;
                    }
                }
                capture_response_body_if_sampled(&mut request_ctx, &response).await;
                let mut resp = Json(response).into_response();
                plugins.post_upstream(&mut request_ctx, &usage, false).await;
                plugins
                    .inject_response_headers(&mut request_ctx, resp.headers_mut())
                    .await;
                inject_redaction_header(&mut request_ctx, resp.headers_mut()).await;
                return Ok(resp);
            }
            Ok(Err(err)) => {
                span.add_property(|| ("error.type", "gateway_error"));
                error!("Error generating embeddings: {}", err);
                let class = err.error_class();
                let http_status = if let GatewayError::Provider { status, .. } = &err {
                    Some(status.as_u16())
                } else {
                    None
                };
                plugins.on_error(&mut request_ctx, class, http_status).await;
                if has_next_attempt && retry_on.iter().any(|s| s == class.as_str()) {
                    last_error = Some(EmbeddingError::GatewayError(err));
                    continue;
                }
                return Err(EmbeddingError::GatewayError(err));
            }
            Err(elapsed) => {
                span.add_property(|| ("error.type", "timeout"));
                plugins
                    .on_error(&mut request_ctx, ProviderErrorClass::Timeout, None)
                    .await;
                if has_next_attempt && retry_on.iter().any(|s| s == "timeout") {
                    last_error = Some(EmbeddingError::Timeout(elapsed));
                    continue;
                }
                return Err(EmbeddingError::Timeout(elapsed));
            }
        }
    }

    Err(last_error.unwrap_or(EmbeddingError::MissingModelInContext))
}

async fn prepare_attempt_context(ctx: &mut RequestContext, model: &ResourceEntry<Model>) {
    let mut ext = ctx.extensions_mut().await;
    ext.insert(model.clone());
    crate::proxy::plugin::rate_limit::drop_attempt_state(&mut ext);
}

async fn run_input_guardrails(
    request: &EmbeddingRequest,
    rules: &[guardrails::BuiltRule],
) -> Option<guardrails::BlockOutcome> {
    if rules.is_empty() {
        return None;
    }
    let body = serde_json::to_value(request).unwrap_or(serde_json::Value::Null);
    // Embeddings have no tool I/O surface — partition_scoped folds
    // everything into `prompt`, so scope=tool_io rules see an
    // empty string and are no-ops (which is the right behaviour
    // for this endpoint).
    let (prompt, tool_io) = guardrails::partition_scoped(&body);
    let all = prompt.clone();
    for built in rules {
        let text = guardrails::pick_scoped_text(built.scope, &prompt, &tool_io, &all);
        if text.is_empty() {
            continue;
        }
        match built.rule.evaluate(GuardrailDirection::Input, text).await {
            GuardrailAction::Allow | GuardrailAction::Mask(_) => continue,
            GuardrailAction::Block(outcome) => return Some(outcome),
        }
    }
    None
}

async fn run_output_guardrails(
    response: &EmbeddingResponse,
    rules: &[guardrails::BuiltRule],
) -> Option<guardrails::BlockOutcome> {
    if rules.is_empty() {
        return None;
    }
    let body = serde_json::to_value(response).unwrap_or(serde_json::Value::Null);
    let (prompt, tool_io) = guardrails::partition_scoped(&body);
    let all = prompt.clone();
    for built in rules {
        let text = guardrails::pick_scoped_text(built.scope, &prompt, &tool_io, &all);
        if text.is_empty() {
            continue;
        }
        match built.rule.evaluate(GuardrailDirection::Output, text).await {
            GuardrailAction::Allow | GuardrailAction::Mask(_) => continue,
            GuardrailAction::Block(outcome) => return Some(outcome),
        }
    }
    None
}

async fn capture_request_body_if_sampled(ctx: &mut RequestContext, request: &EmbeddingRequest) {
    let (sampled, capture) = {
        let ext = ctx.extensions().await;
        let s = ext.get::<LogSampleFlag>().is_some_and(|s| s.0);
        let c = ext.get::<LogCaptureConfig>().copied().unwrap_or_default();
        (s, c)
    };
    if !sampled {
        return;
    }
    let Ok(body) = serde_json::to_string(request) else {
        return;
    };
    ctx.extensions_mut()
        .await
        .insert(CapturedRequestBody(capture.truncate_body(body)));
}

async fn capture_response_body_if_sampled(ctx: &mut RequestContext, response: &EmbeddingResponse) {
    let (sampled, capture) = {
        let ext = ctx.extensions().await;
        let s = ext.get::<LogSampleFlag>().is_some_and(|s| s.0);
        let c = ext.get::<LogCaptureConfig>().copied().unwrap_or_default();
        (s, c)
    };
    if !sampled {
        return;
    }
    let Ok(body) = serde_json::to_string(response) else {
        return;
    };
    ctx.extensions_mut()
        .await
        .insert(CapturedResponseBody(capture.truncate_body(body)));
}
