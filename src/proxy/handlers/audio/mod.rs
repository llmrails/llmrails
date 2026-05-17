//! `/v1/audio/{transcriptions,translations,speech}` handlers.
//!
//! Three endpoints with two distinct shapes:
//! * transcriptions + translations — multipart in, JSON out
//! * speech — JSON in, binary audio out
//!
//! All three share the same provider auth + base URL + plugin
//! pipeline. The handler parses what it needs out of the request body
//! shape, hands a model-keyed identifier to plugins, and forwards.
//!
//! Caching is intentionally not wired for any audio endpoint in v1:
//! transcription bodies are too large to hash cheaply and rarely
//! reposted, and the cache layer doesn't yet store binary payloads
//! (which speech needs). Add a separate audio-cache plugin once a
//! customer asks.

mod types;

use std::time::Duration;

use axum::{
    Json,
    body::Body,
    extract::{Multipart, State},
    http::header::CONTENT_TYPE,
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use fastrace::prelude::*;
use llmrails_core::{
    error::ProviderErrorClass,
    types::{
        audio::{
            AudioFileBlob, AudioMultipartRequest, AudioSpeechRequest, AudioTranscriptionRequest,
        },
        common::Usage,
    },
};
use log::error;
pub use types::AudioError;
use uuid::Uuid;

use crate::{
    cache::{CacheKeyConfig, CacheKeyScope, CachedBinaryBody, CachedResponse, build_cache_key},
    config::entities::{ApiKey, CacheScope, Model, ResourceEntry, RouteRetryPolicy},
    gateway::error::GatewayError,
    proxy::{AppState, RequestContext, provider::create_provider_instance},
    utils::future::{WithSpan, maybe_timeout},
};

/// Per-entry size cap on the `/v1/audio/speech` cache. The in-memory
/// `ResponseCache` backend has no global memory ceiling today;
/// individual TTS responses can be hundreds of KB to a few MB. 5 MB
/// is generous for normal prompts (~5 min of mp3) and small enough
/// that an operator hitting 1000 cached entries stays under 5 GB RAM.
/// Oversized responses bypass the cache (live path still returns
/// them) with a log warning.
const SPEECH_CACHE_MAX_ENTRY_BYTES: usize = 5 * 1024 * 1024;

pub async fn transcriptions(
    state: State<AppState>,
    request_ctx: RequestContext,
    multipart: Multipart,
) -> Result<Response, AudioError> {
    audio_multipart_inner(state, request_ctx, multipart, false).await
}

pub async fn translations(
    state: State<AppState>,
    request_ctx: RequestContext,
    multipart: Multipart,
) -> Result<Response, AudioError> {
    audio_multipart_inner(state, request_ctx, multipart, true).await
}

async fn parse_multipart(mut multipart: Multipart) -> Result<AudioMultipartRequest, AudioError> {
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut file: Option<AudioFileBlob> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AudioError::MultipartParse(e.to_string()))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            let filename = field.file_name().unwrap_or("audio").to_string();
            let content_type = field
                .content_type()
                .unwrap_or("application/octet-stream")
                .to_string();
            let bytes = field
                .bytes()
                .await
                .map_err(|e| AudioError::MultipartParse(e.to_string()))?;
            file = Some(AudioFileBlob {
                filename,
                content_type,
                bytes,
            });
        } else {
            let value = field
                .text()
                .await
                .map_err(|e| AudioError::MultipartParse(e.to_string()))?;
            fields.push((name, value));
        }
    }
    let file = file.ok_or_else(|| AudioError::MissingField("file".into()))?;
    Ok(AudioMultipartRequest { fields, file })
}

// `AudioError` is large (carries an axum `Response` via the
// `RateLimitError::Raw` variant) so clippy flags the `Err` size on
// any fallible helper. This function is called once per request on
// a multipart-only path; the size cost is acceptable.
#[allow(clippy::result_large_err)]
fn build_transcription_request(
    parsed: &AudioMultipartRequest,
) -> Result<AudioTranscriptionRequest, AudioError> {
    let mut model: Option<String> = None;
    let mut language: Option<String> = None;
    let mut prompt: Option<String> = None;
    let mut response_format: Option<String> = None;
    let mut temperature: Option<f32> = None;
    let mut timestamp_granularities: Vec<String> = Vec::new();
    let mut include: Vec<String> = Vec::new();
    for (k, v) in &parsed.fields {
        match k.as_str() {
            "model" => model = Some(v.clone()),
            "language" => language = Some(v.clone()),
            "prompt" => prompt = Some(v.clone()),
            "response_format" => response_format = Some(v.clone()),
            "temperature" => temperature = v.parse().ok(),
            "timestamp_granularities[]" => timestamp_granularities.push(v.clone()),
            "include[]" => include.push(v.clone()),
            _ => {}
        }
    }
    let model = model.ok_or_else(|| AudioError::MissingField("model".into()))?;
    Ok(AudioTranscriptionRequest {
        model,
        language,
        prompt,
        response_format,
        temperature,
        timestamp_granularities: if timestamp_granularities.is_empty() {
            None
        } else {
            Some(timestamp_granularities)
        },
        include: if include.is_empty() {
            None
        } else {
            Some(include)
        },
    })
}

async fn audio_multipart_inner(
    State(state): State<AppState>,
    mut request_ctx: RequestContext,
    multipart: Multipart,
    translate: bool,
) -> Result<Response, AudioError> {
    let plugins = state.plugins().clone();
    plugins.on_request_received(&mut request_ctx).await?;

    let parsed = parse_multipart(multipart).await?;
    let mut request_data = build_transcription_request(&parsed)?;

    let identifier = request_data.model.clone();
    plugins.on_authorize(&mut request_ctx, &identifier).await?;

    let route_seed = Uuid::new_v4().to_string();
    let resources = state.resources();
    let resolved = resources
        .resolve_attempts(&identifier, &route_seed)
        .ok_or(AudioError::MissingModelInContext)?;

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

    let gateway = state.gateway();
    let mut last_error: Option<AudioError> = None;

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
                return Err(AudioError::GatewayError(GatewayError::Internal(format!(
                    "provider {} not found",
                    model_entry.provider_id
                ))));
            }
        };
        let provider_instance = match create_provider_instance(gateway.as_ref(), &provider) {
            Ok(p) => p,
            Err(err) => return Err(err.into()),
        };

        let span_name = if translate {
            "llmrails.audio.translations"
        } else {
            "llmrails.audio.transcriptions"
        };
        let span = Span::enter_with_local_parent(span_name);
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
                gateway.audio_transcription(
                    &request_data,
                    &parsed.file,
                    translate,
                    &provider_instance,
                ),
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
            Ok(Ok(value)) => {
                let usage = Usage::default();
                let mut resp = Json(value).into_response();
                plugins.post_upstream(&mut request_ctx, &usage, false).await;
                plugins
                    .inject_response_headers(&mut request_ctx, resp.headers_mut())
                    .await;
                return Ok(resp);
            }
            Ok(Err(err)) => {
                span.add_property(|| ("error.type", "gateway_error"));
                error!("Audio upstream error: {err}");
                let class = err.error_class();
                let http_status = if let GatewayError::Provider { status, .. } = &err {
                    Some(status.as_u16())
                } else {
                    None
                };
                plugins.on_error(&mut request_ctx, class, http_status).await;
                if has_next_attempt && retry_on.iter().any(|s| s == class.as_str()) {
                    last_error = Some(AudioError::GatewayError(err));
                    continue;
                }
                return Err(AudioError::GatewayError(err));
            }
            Err(elapsed) => {
                span.add_property(|| ("error.type", "timeout"));
                plugins
                    .on_error(&mut request_ctx, ProviderErrorClass::Timeout, None)
                    .await;
                if has_next_attempt && retry_on.iter().any(|s| s == "timeout") {
                    last_error = Some(AudioError::Timeout(elapsed));
                    continue;
                }
                return Err(AudioError::Timeout(elapsed));
            }
        }
    }

    Err(last_error.unwrap_or(AudioError::MissingModelInContext))
}

pub async fn speech(
    State(state): State<AppState>,
    mut request_ctx: RequestContext,
    Json(mut request_data): Json<AudioSpeechRequest>,
) -> Result<Response, AudioError> {
    let plugins = state.plugins().clone();
    plugins.on_request_received(&mut request_ctx).await?;

    let identifier = request_data.model.clone();
    plugins.on_authorize(&mut request_ctx, &identifier).await?;

    let route_seed = Uuid::new_v4().to_string();
    let resources = state.resources();
    let resolved = resources
        .resolve_attempts(&identifier, &route_seed)
        .ok_or(AudioError::MissingModelInContext)?;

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

    // Cache machinery — same shape as the chat / embeddings / images
    // handlers. `(model, voice, input, response_format)` is fully
    // captured by the JSON body so a body-hashed cache key is correct
    // for speech without any extra normalisation.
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

    // Cache lookup with singleflight dedup. See format_handler /
    // embeddings for the long-form rationale; same shape applies
    // to /v1/audio/speech (the only audio endpoint that caches).
    // Non-binary cache entries fall through to the upstream path
    // and are treated as a miss for both the lookup metric and the
    // singleflight decision.
    use crate::cache::singleflight::{Acquired, LeaderGuard};
    let _sf_leader_guard: Option<LeaderGuard> = if let Some(key) = cache_key.as_deref() {
        loop {
            if let Some(hit) = state.cache().lookup(key).await
                && let Some(binary) = hit.bytes_body.as_ref()
            {
                crate::cache::record_lookup(crate::cache::CACHE_RESULT_HIT);
                metrics::counter!(
                    "llmrails_cache_singleflight_total",
                    "role" => "follower_hit"
                )
                .increment(1);
                if let Some(primary) = resolved.attempts.first() {
                    prepare_attempt_context(&mut request_ctx, primary).await;
                }
                plugins
                    .post_upstream(&mut request_ctx, &hit.usage, false)
                    .await;
                let mut resp = Response::builder()
                    .status(200)
                    .header(CONTENT_TYPE, binary.content_type.clone())
                    .body(Body::from(binary.bytes.clone()))
                    .map_err(|e| {
                        AudioError::GatewayError(GatewayError::Internal(format!(
                            "build audio response: {e}"
                        )))
                    })?;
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
    let mut last_error: Option<AudioError> = None;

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
                return Err(AudioError::GatewayError(GatewayError::Internal(format!(
                    "provider {} not found",
                    model_entry.provider_id
                ))));
            }
        };
        let provider_instance = match create_provider_instance(gateway.as_ref(), &provider) {
            Ok(p) => p,
            Err(err) => return Err(err.into()),
        };

        let span = Span::enter_with_local_parent("llmrails.audio.speech");
        span.add_property(|| ("llmrails.route.attempt_idx", idx.to_string()));
        if let Some(route) = resolved.route.as_ref() {
            span.add_property(|| ("llmrails.route.name", route.name.clone()));
        }
        span.add_property(|| ("llmrails.model", model_entry.model.clone()));

        let upstream_call_start = std::time::Instant::now();
        let (response, span) = (WithSpan {
            inner: maybe_timeout(
                timeout,
                gateway.audio_speech(&request_data, &provider_instance),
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
            Ok(Ok(audio)) => {
                let usage = Usage::default();
                // Cache store — skip oversized entries so the
                // in-memory backend doesn't blow up on unusual prompts.
                if let Some(key) = cache_key.clone()
                    && audio.bytes.len() <= SPEECH_CACHE_MAX_ENTRY_BYTES
                {
                    let ttl_secs = resolved
                        .route
                        .as_ref()
                        .and_then(|r| r.cache.as_ref())
                        .map(|c| c.ttl_seconds)
                        .unwrap_or(300);
                    state
                        .cache()
                        .store(
                            key,
                            CachedResponse {
                                body: serde_json::Value::Null,
                                usage: usage.clone(),
                                stored_at: std::time::Instant::now(),
                                ttl: Duration::from_secs(ttl_secs),
                                source_id: resolved.route.as_ref().map(|r| r.name.clone()),
                                stream_frames: None,
                                bytes_body: Some(CachedBinaryBody {
                                    content_type: audio.content_type.clone(),
                                    bytes: audio.bytes.clone(),
                                }),
                            },
                        )
                        .await;
                } else if cache_key.is_some() {
                    log::warn!(
                        "skipping /v1/audio/speech cache write — entry size {} > limit {}",
                        audio.bytes.len(),
                        SPEECH_CACHE_MAX_ENTRY_BYTES
                    );
                }
                let body_bytes: Bytes = audio.bytes;
                let mut resp = Response::builder()
                    .status(200)
                    .header(CONTENT_TYPE, audio.content_type)
                    .body(Body::from(body_bytes))
                    .map_err(|e| {
                        AudioError::GatewayError(GatewayError::Internal(format!(
                            "build audio response: {e}"
                        )))
                    })?;
                plugins.post_upstream(&mut request_ctx, &usage, false).await;
                plugins
                    .inject_response_headers(&mut request_ctx, resp.headers_mut())
                    .await;
                return Ok(resp);
            }
            Ok(Err(err)) => {
                span.add_property(|| ("error.type", "gateway_error"));
                error!("Audio upstream error: {err}");
                let class = err.error_class();
                let http_status = if let GatewayError::Provider { status, .. } = &err {
                    Some(status.as_u16())
                } else {
                    None
                };
                plugins.on_error(&mut request_ctx, class, http_status).await;
                if has_next_attempt && retry_on.iter().any(|s| s == class.as_str()) {
                    last_error = Some(AudioError::GatewayError(err));
                    continue;
                }
                return Err(AudioError::GatewayError(err));
            }
            Err(elapsed) => {
                span.add_property(|| ("error.type", "timeout"));
                plugins
                    .on_error(&mut request_ctx, ProviderErrorClass::Timeout, None)
                    .await;
                if has_next_attempt && retry_on.iter().any(|s| s == "timeout") {
                    last_error = Some(AudioError::Timeout(elapsed));
                    continue;
                }
                return Err(AudioError::Timeout(elapsed));
            }
        }
    }

    Err(last_error.unwrap_or(AudioError::MissingModelInContext))
}

async fn prepare_attempt_context(ctx: &mut RequestContext, model: &ResourceEntry<Model>) {
    let mut ext = ctx.extensions_mut().await;
    ext.insert(model.clone());
    crate::proxy::plugin::rate_limit::drop_attempt_state(&mut ext);
}
