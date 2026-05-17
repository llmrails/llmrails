//! `/v1/images/generations` handler.
//!
//! Same plugin pipeline as the chat / embeddings handlers — plugins
//! run on the request as a model-keyed flow without needing to look
//! at chat-specific signals. Cache key is the SHA-256 of the
//! normalized request body, so a repeat `(model, prompt, size, n)`
//! tuple hits cache without going upstream.
//!
//! Streaming variant doesn't exist for image generation in any
//! upstream we support today — OpenAI and Azure OpenAI both return
//! the full image set in a single JSON response.

mod types;

use std::time::Duration;

use axum::{
    Json,
    extract::{Multipart, State},
    response::{IntoResponse, Response},
};
use fastrace::prelude::*;
use llmrails_core::{
    error::ProviderErrorClass,
    types::{
        common::Usage,
        image::{
            ImageEditRequest, ImageFileBlob, ImageGenerationRequest, ImageGenerationResponse,
            ImageVariationRequest,
        },
    },
};
use log::error;
pub use types::ImageError;
use uuid::Uuid;

use crate::{
    cache::{CacheKeyConfig, CacheKeyScope, CachedResponse, build_cache_key},
    config::entities::{ApiKey, CacheScope, Model, ResourceEntry, RouteRetryPolicy},
    events::{CapturedRequestBody, CapturedResponseBody, LogCaptureConfig, LogSampleFlag},
    gateway::error::GatewayError,
    guardrails::{self, Action as GuardrailAction, Direction as GuardrailDirection},
    proxy::{
        AppState, RequestContext, plugin::PluginRejection, provider::create_provider_instance,
        utils::trace::policy::TelemetryPolicy,
    },
    utils::future::{WithSpan, maybe_timeout},
};

fn usage_from_image(response: &ImageGenerationResponse) -> Usage {
    // Most image models bill per-image, not per-token. We surface the
    // model-reported usage when present (gpt-image-1) and leave it
    // default otherwise — downstream cost calculation in
    // observability uses the pricing table's per-image bucket when
    // tokens are zero.
    match &response.usage {
        Some(u) => Usage {
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
            total_tokens: Some(u.total_tokens),
            ..Default::default()
        },
        None => Usage::default(),
    }
}

pub async fn image_generations(
    State(state): State<AppState>,
    mut request_ctx: RequestContext,
    Json(mut request_data): Json<ImageGenerationRequest>,
) -> Result<Response, ImageError> {
    let plugins = state.plugins().clone();
    // Telemetry policy is held for future use (capture toggles); pull
    // it here so the same span properties API is one edit away when
    // we wire it through.
    let _telemetry_policy = TelemetryPolicy::from_runtime(state.runtime().current().as_ref());

    plugins.on_request_received(&mut request_ctx).await?;
    capture_request_body_if_sampled(&mut request_ctx, &request_data).await;

    let identifier = request_data.model.clone();
    plugins.on_authorize(&mut request_ctx, &identifier).await?;

    let route_seed = Uuid::new_v4().to_string();
    let resources = state.resources();
    let resolved = resources
        .resolve_attempts(&identifier, &route_seed)
        .ok_or(ImageError::MissingModelInContext)?;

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
    // rationale; this is the parallel wire-up for /v1/images/*.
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

    // Cache lookup with singleflight dedup — same pattern as
    // format_handler / embeddings. /v1/images/generations is the
    // only image endpoint that caches; edits + variations are
    // multipart and skip the cache entirely.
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
                }
            }
        }
    } else {
        crate::cache::record_lookup(crate::cache::CACHE_RESULT_SKIP);
        None
    };

    let gateway = state.gateway();
    let mut last_error: Option<ImageError> = None;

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
                return Err(ImageError::GatewayError(GatewayError::Internal(format!(
                    "provider {} not found",
                    model_entry.provider_id
                ))));
            }
        };
        let provider_instance = match create_provider_instance(gateway.as_ref(), &provider) {
            Ok(p) => p,
            Err(err) => return Err(err.into()),
        };

        let span = Span::enter_with_local_parent("llmrails.llm.image_generation");
        span.add_property(|| ("llmrails.route.attempt_idx", idx.to_string()));
        if let Some(route) = resolved.route.as_ref() {
            span.add_property(|| ("llmrails.route.name", route.name.clone()));
        }
        span.add_property(|| ("llmrails.model", model_entry.model.clone()));
        span.add_property(|| {
            (
                "llmrails.provider",
                provider_instance.def.name().to_string(),
            )
        });

        let upstream_call_start = std::time::Instant::now();
        let (response, span) = (WithSpan {
            inner: maybe_timeout(
                timeout,
                gateway.image_generation(&request_data, &provider_instance),
            ),
            span: Some(span),
        })
        .await;
        let upstream_elapsed = upstream_call_start.elapsed();
        request_ctx
            .extensions_mut()
            .await
            .insert(crate::proxy::UpstreamCallElapsed(upstream_elapsed));

        crate::utils::metrics::record_upstream_attempt(
            &model_entry.provider_id,
            &model_entry.model,
            match &response {
                Ok(Ok(_)) => crate::utils::metrics::OUTCOME_SUCCESS,
                Ok(Err(err)) => err.error_class().as_str(),
                Err(_) => crate::utils::metrics::OUTCOME_TIMEOUT,
            },
            idx,
        );

        match response {
            Ok(Ok(response)) => {
                let usage = usage_from_image(&response);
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
                crate::proxy::context::inject_redaction_header(
                    &mut request_ctx,
                    resp.headers_mut(),
                )
                .await;
                return Ok(resp);
            }
            Ok(Err(err)) => {
                span.add_property(|| ("error.type", "gateway_error"));
                error!("Error generating image: {err}");
                let class = err.error_class();
                let http_status = if let GatewayError::Provider { status, .. } = &err {
                    Some(status.as_u16())
                } else {
                    None
                };
                plugins.on_error(&mut request_ctx, class, http_status).await;
                if has_next_attempt && retry_on.iter().any(|s| s == class.as_str()) {
                    last_error = Some(ImageError::GatewayError(err));
                    continue;
                }
                return Err(ImageError::GatewayError(err));
            }
            Err(elapsed) => {
                span.add_property(|| ("error.type", "timeout"));
                plugins
                    .on_error(&mut request_ctx, ProviderErrorClass::Timeout, None)
                    .await;
                if has_next_attempt && retry_on.iter().any(|s| s == "timeout") {
                    last_error = Some(ImageError::Timeout(elapsed));
                    continue;
                }
                return Err(ImageError::Timeout(elapsed));
            }
        }
    }

    Err(last_error.unwrap_or(ImageError::MissingModelInContext))
}

async fn prepare_attempt_context(ctx: &mut RequestContext, model: &ResourceEntry<Model>) {
    let mut ext = ctx.extensions_mut().await;
    ext.insert(model.clone());
    crate::proxy::plugin::rate_limit::drop_attempt_state(&mut ext);
}

async fn run_input_guardrails(
    request: &ImageGenerationRequest,
    rules: &[guardrails::BuiltRule],
) -> Option<guardrails::BlockOutcome> {
    if rules.is_empty() {
        return None;
    }
    // Image endpoints have no tool I/O. The full prompt is the
    // only text-classifiable surface. scope=tool_io rules see an
    // empty string and naturally no-op.
    let prompt = request.prompt.clone();
    let tool_io = String::new();
    for built in rules {
        let text = guardrails::pick_scoped_text(built.scope, &prompt, &tool_io, &prompt);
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
    response: &ImageGenerationResponse,
    rules: &[guardrails::BuiltRule],
) -> Option<guardrails::BlockOutcome> {
    if rules.is_empty() {
        return None;
    }
    let mut prompt = String::new();
    for entry in &response.data {
        if let Some(rp) = &entry.revised_prompt {
            if !prompt.is_empty() {
                prompt.push('\n');
            }
            prompt.push_str(rp);
        }
    }
    if prompt.is_empty() {
        return None;
    }
    let tool_io = String::new();
    for built in rules {
        let text = guardrails::pick_scoped_text(built.scope, &prompt, &tool_io, &prompt);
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

async fn capture_request_body_if_sampled(
    ctx: &mut RequestContext,
    request: &ImageGenerationRequest,
) {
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

async fn capture_response_body_if_sampled(
    ctx: &mut RequestContext,
    response: &ImageGenerationResponse,
) {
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

// ─── Edits + variations (multipart in, JSON out) ────────────────────────

#[derive(Default)]
struct EditMultipart {
    fields: Vec<(String, String)>,
    image: Option<ImageFileBlob>,
    mask: Option<ImageFileBlob>,
}

async fn parse_edit_multipart(mut multipart: Multipart) -> Result<EditMultipart, ImageError> {
    let mut out = EditMultipart::default();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ImageError::MultipartParse(e.to_string()))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "image" | "mask" => {
                let filename = field.file_name().unwrap_or("image.png").to_string();
                let content_type = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_string();
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|e| ImageError::MultipartParse(e.to_string()))?;
                let blob = ImageFileBlob {
                    filename,
                    content_type,
                    bytes,
                };
                if name == "image" {
                    out.image = Some(blob);
                } else {
                    out.mask = Some(blob);
                }
            }
            _ => {
                let value = field
                    .text()
                    .await
                    .map_err(|e| ImageError::MultipartParse(e.to_string()))?;
                out.fields.push((name, value));
            }
        }
    }
    Ok(out)
}

#[allow(clippy::result_large_err)]
fn build_edit_request(parsed: &EditMultipart) -> Result<ImageEditRequest, ImageError> {
    let mut model: Option<String> = None;
    let mut prompt: Option<String> = None;
    let mut n: Option<u32> = None;
    let mut size: Option<String> = None;
    let mut response_format: Option<String> = None;
    let mut user: Option<String> = None;
    for (k, v) in &parsed.fields {
        match k.as_str() {
            "model" => model = Some(v.clone()),
            "prompt" => prompt = Some(v.clone()),
            "n" => n = v.parse().ok(),
            "size" => size = Some(v.clone()),
            "response_format" => response_format = Some(v.clone()),
            "user" => user = Some(v.clone()),
            _ => {}
        }
    }
    Ok(ImageEditRequest {
        // `model` defaults to dall-e-2 on OpenAI; require it
        // explicitly here so routing always has a model to resolve.
        model: model.ok_or_else(|| ImageError::MissingField("model".into()))?,
        prompt: prompt.ok_or_else(|| ImageError::MissingField("prompt".into()))?,
        n,
        size,
        response_format,
        user,
    })
}

#[allow(clippy::result_large_err)]
fn build_variation_request(parsed: &EditMultipart) -> Result<ImageVariationRequest, ImageError> {
    let mut model: Option<String> = None;
    let mut n: Option<u32> = None;
    let mut size: Option<String> = None;
    let mut response_format: Option<String> = None;
    let mut user: Option<String> = None;
    for (k, v) in &parsed.fields {
        match k.as_str() {
            "model" => model = Some(v.clone()),
            "n" => n = v.parse().ok(),
            "size" => size = Some(v.clone()),
            "response_format" => response_format = Some(v.clone()),
            "user" => user = Some(v.clone()),
            _ => {}
        }
    }
    Ok(ImageVariationRequest {
        model: model.ok_or_else(|| ImageError::MissingField("model".into()))?,
        n,
        size,
        response_format,
        user,
    })
}

pub async fn image_edits(
    State(state): State<AppState>,
    mut request_ctx: RequestContext,
    multipart: Multipart,
) -> Result<Response, ImageError> {
    let plugins = state.plugins().clone();
    plugins.on_request_received(&mut request_ctx).await?;

    let parsed = parse_edit_multipart(multipart).await?;
    let image = parsed
        .image
        .as_ref()
        .ok_or_else(|| ImageError::MissingField("image".into()))?;
    let mask = parsed.mask.as_ref();
    let mut request_data = build_edit_request(&parsed)?;

    let identifier = request_data.model.clone();
    plugins.on_authorize(&mut request_ctx, &identifier).await?;

    let resources = state.resources();
    let resolved = resources
        .resolve_attempts(&identifier, &Uuid::new_v4().to_string())
        .ok_or(ImageError::MissingModelInContext)?;
    let model_entry = resolved
        .attempts
        .first()
        .ok_or(ImageError::MissingModelInContext)?
        .clone();
    prepare_attempt_context(&mut request_ctx, &model_entry).await;
    request_data.model = model_entry.model.clone();

    if let Err(rej) = plugins.pre_upstream(&mut request_ctx).await {
        return Err(rej.into());
    }

    let timeout = model_entry.timeout.map(Duration::from_millis);
    let provider = match model_entry.provider(resources.as_ref()) {
        Some(p) => p,
        None => {
            return Err(ImageError::GatewayError(GatewayError::Internal(format!(
                "provider {} not found",
                model_entry.provider_id
            ))));
        }
    };
    let provider_instance = match create_provider_instance(state.gateway().as_ref(), &provider) {
        Ok(p) => p,
        Err(err) => return Err(err.into()),
    };

    let span = Span::enter_with_local_parent("llmrails.images.edits");
    span.add_property(|| ("llmrails.model", model_entry.model.clone()));

    let upstream_call_start = std::time::Instant::now();
    let (response, _span) = (WithSpan {
        inner: maybe_timeout(
            timeout,
            state
                .gateway()
                .image_edit(&request_data, image, mask, &provider_instance),
        ),
        span: Some(span),
    })
    .await;
    request_ctx
        .extensions_mut()
        .await
        .insert(crate::proxy::UpstreamCallElapsed(
            upstream_call_start.elapsed(),
        ));

    crate::utils::metrics::record_upstream_attempt(
        &model_entry.provider_id,
        &model_entry.model,
        match &response {
            Ok(Ok(_)) => crate::utils::metrics::OUTCOME_SUCCESS,
            Ok(Err(err)) => err.error_class().as_str(),
            Err(_) => crate::utils::metrics::OUTCOME_TIMEOUT,
        },
        0,
    );

    match response {
        Ok(Ok(resp)) => {
            let usage = Usage::default();
            let mut http_resp = Json(resp).into_response();
            plugins.post_upstream(&mut request_ctx, &usage, false).await;
            plugins
                .inject_response_headers(&mut request_ctx, http_resp.headers_mut())
                .await;
            Ok(http_resp)
        }
        Ok(Err(err)) => {
            let class = err.error_class();
            let http_status = if let GatewayError::Provider { status, .. } = &err {
                Some(status.as_u16())
            } else {
                None
            };
            plugins.on_error(&mut request_ctx, class, http_status).await;
            Err(ImageError::GatewayError(err))
        }
        Err(elapsed) => {
            plugins
                .on_error(&mut request_ctx, ProviderErrorClass::Timeout, None)
                .await;
            Err(ImageError::Timeout(elapsed))
        }
    }
}

pub async fn image_variations(
    State(state): State<AppState>,
    mut request_ctx: RequestContext,
    multipart: Multipart,
) -> Result<Response, ImageError> {
    let plugins = state.plugins().clone();
    plugins.on_request_received(&mut request_ctx).await?;

    let parsed = parse_edit_multipart(multipart).await?;
    let image = parsed
        .image
        .as_ref()
        .ok_or_else(|| ImageError::MissingField("image".into()))?;
    let mut request_data = build_variation_request(&parsed)?;

    let identifier = request_data.model.clone();
    plugins.on_authorize(&mut request_ctx, &identifier).await?;

    let resources = state.resources();
    let resolved = resources
        .resolve_attempts(&identifier, &Uuid::new_v4().to_string())
        .ok_or(ImageError::MissingModelInContext)?;
    let model_entry = resolved
        .attempts
        .first()
        .ok_or(ImageError::MissingModelInContext)?
        .clone();
    prepare_attempt_context(&mut request_ctx, &model_entry).await;
    request_data.model = model_entry.model.clone();

    if let Err(rej) = plugins.pre_upstream(&mut request_ctx).await {
        return Err(rej.into());
    }

    let timeout = model_entry.timeout.map(Duration::from_millis);
    let provider = match model_entry.provider(resources.as_ref()) {
        Some(p) => p,
        None => {
            return Err(ImageError::GatewayError(GatewayError::Internal(format!(
                "provider {} not found",
                model_entry.provider_id
            ))));
        }
    };
    let provider_instance = match create_provider_instance(state.gateway().as_ref(), &provider) {
        Ok(p) => p,
        Err(err) => return Err(err.into()),
    };

    let span = Span::enter_with_local_parent("llmrails.images.variations");
    span.add_property(|| ("llmrails.model", model_entry.model.clone()));

    let upstream_call_start = std::time::Instant::now();
    let (response, _span) = (WithSpan {
        inner: maybe_timeout(
            timeout,
            state
                .gateway()
                .image_variation(&request_data, image, &provider_instance),
        ),
        span: Some(span),
    })
    .await;
    request_ctx
        .extensions_mut()
        .await
        .insert(crate::proxy::UpstreamCallElapsed(
            upstream_call_start.elapsed(),
        ));

    crate::utils::metrics::record_upstream_attempt(
        &model_entry.provider_id,
        &model_entry.model,
        match &response {
            Ok(Ok(_)) => crate::utils::metrics::OUTCOME_SUCCESS,
            Ok(Err(err)) => err.error_class().as_str(),
            Err(_) => crate::utils::metrics::OUTCOME_TIMEOUT,
        },
        0,
    );

    match response {
        Ok(Ok(resp)) => {
            let usage = Usage::default();
            let mut http_resp = Json(resp).into_response();
            plugins.post_upstream(&mut request_ctx, &usage, false).await;
            plugins
                .inject_response_headers(&mut request_ctx, http_resp.headers_mut())
                .await;
            Ok(http_resp)
        }
        Ok(Err(err)) => {
            let class = err.error_class();
            let http_status = if let GatewayError::Provider { status, .. } = &err {
                Some(status.as_u16())
            } else {
                None
            };
            plugins.on_error(&mut request_ctx, class, http_status).await;
            Err(ImageError::GatewayError(err))
        }
        Err(elapsed) => {
            plugins
                .on_error(&mut request_ctx, ProviderErrorClass::Timeout, None)
                .await;
            Err(ImageError::Timeout(elapsed))
        }
    }
}
