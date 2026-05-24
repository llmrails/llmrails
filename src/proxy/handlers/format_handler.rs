use std::{convert::Infallible, time::Duration};

use axum::{
    Json,
    extract::State,
    response::{
        IntoResponse, Response,
        sse::{Event as SseEvent, Sse},
    },
};
use fastrace::prelude::{Event as TraceEvent, Span};
use llmrails_core::error::ProviderErrorClass;
use log::error;
use reqwest::Url;
use serde::Serialize;
use tokio::{
    sync::{oneshot, oneshot::error::TryRecvError},
    time::error::Elapsed,
};
use uuid::Uuid;

use llmrails_core::provider_instance::ProviderInstance;

use crate::{
    cache::{
        CacheKeyConfig, CacheKeyScope, CachedResponse, ResponseCache, build_cache_key,
        singleflight::{Acquired, LeaderGuard},
    },
    config::entities::{ApiKey, CacheScope, Model, ResourceEntry, Route, RouteRetryPolicy},
    events::{
        CapturedRequestBody, CapturedResponseBody, IdempotencyKey, LogCaptureConfig, LogSampleFlag,
    },
    gateway::{
        error::GatewayError,
        traits::{ChatFormat, ProviderCapabilities},
        types::{
            common::Usage,
            response::{ChatResponse, ChatResponseStream},
        },
    },
    guardrails::{self, Action as GuardrailAction, Direction as GuardrailDirection},
    mcp::ResolvedTool,
    proxy::{
        AppState, PromptTokenEstimate, RequestContext,
        plugin::{AuthorizationError, PluginRejection, RateLimitError},
        provider::create_provider_instance,
        utils::trace::{
            policy::TelemetryPolicy,
            span_attributes::{apply_span_properties, usage_span_properties},
        },
    },
    utils::future::{WithSpan, maybe_timeout},
};

use crate::proxy::context::{GuardrailRedactionCount, inject_redaction_header};

type AdapterFormat<A> = <A as FormatHandlerAdapter>::Format;
type AdapterRequest<A> = <A as FormatHandlerAdapter>::Request;
type AdapterResponse<A> = <A as FormatHandlerAdapter>::Response;
type AdapterCollector<A> = <A as FormatHandlerAdapter>::Collector;

/// Upper bound for honoring an upstream `Retry-After` hint between
/// same-provider retry attempts. Providers can return values in the
/// tens of seconds; sleeping that long inside a client request would
/// hold a connection open well past most client-side timeouts. 5s is
/// long enough to clear short burst rate-limits without becoming a
/// liveness hazard.
const RETRY_AFTER_CAP: Duration = Duration::from_secs(5);

/// One tool call extracted from a model response, ready for dispatch.
#[derive(Debug, Clone)]
pub struct PendingToolCall {
    /// Opaque id assigned by the model; round-tripped back into the
    /// tool-result message so the model can correlate.
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// Result of dispatching one [`PendingToolCall`]. Maps 1:1 by index.
#[derive(Debug, Clone)]
pub struct ToolCallOutcome {
    pub call_id: String,
    pub content: String,
    pub is_error: bool,
}

/// Per-request ceiling on tool-call iterations. Operators rarely want
/// the model spinning past this — most agentic flows converge in 1–4.
pub(crate) const MAX_TOOL_ITERATIONS: usize = 8;

/// Distinguishes the two cache-hit paths so the `x-llmrails-cache`
/// response header reports `hit` (exact body+key match) vs `semantic`
/// (embedding-similarity match above the route's threshold). Semantic
/// hits additionally carry the matched cosine score in
/// `x-llmrails-cache-similarity` so operators can correlate the
/// histogram against the user-visible behaviour.
#[derive(Debug, Clone, Copy)]
enum CacheHitKind {
    Exact,
    Semantic { similarity: f32 },
}

/// Caller-supplied parameters telling [`handle_stream_response`] to
/// capture the streamed chunks and write them to the response cache
/// when the stream completes cleanly. `None` disables stream caching
/// for the request (cache disabled on the route, or this is a hit
/// replay path).
#[derive(Clone)]
struct StreamCacheSpec {
    key: String,
    ttl: Duration,
    source_id: Option<String>,
    /// Per-route semantic-cache context plumbed through to the
    /// stream-finish hook. When `Some` AND the captured frames
    /// flushed successfully, `record_semantic_store` runs against
    /// `embedding` to keep the route's `SemanticIndex` in sync with
    /// the new entry. `None` when:
    /// * Semantic was disabled / failed / recursion-skipped on the
    ///   lookup side (no embedding to append), or
    /// * Route didn't opt in (`cache.semantic` is None / disabled).
    semantic: Option<StreamSemanticSpec>,
}

/// Stream-store-side semantic context — mirrors the fields the
/// non-streaming store path threads directly. Boxed so adding it
/// doesn't bloat `StreamCacheSpec` for the (large) majority of
/// streaming routes that aren't opted into semantic caching.
#[derive(Clone)]
struct StreamSemanticSpec {
    registry: std::sync::Arc<crate::cache::SemanticRegistry>,
    route_id: String,
    cfg: crate::config::entities::routes::SemanticConfig,
    embedding: Vec<f32>,
    principal_key_id: Option<String>,
}

/// Streaming-aware output gating state (3.B.3 Phase 2B). Populated
/// when the route has output guardrails + a non-zero
/// `stream_window_chars`; `None` disables mid-stream gating. The
/// dispatch loop pushes each adapter-extracted chunk text into the
/// window and scans on every push.
struct StreamGating {
    window: guardrails::StreamWindow,
    rules: Vec<guardrails::BuiltRule>,
}

pub(crate) trait FormatHandlerAdapter: Send + Sync + 'static {
    type Format: ChatFormat<
            Request = Self::Request,
            Response = Self::Response,
            StreamChunk = Self::StreamChunk,
        >;
    // Send + 'static on Request lets the streaming passthrough loop
    // move the request body into a spawned tokio task — chunk-level
    // tool-call execution needs to own + mutate it across upstream
    // legs. All current adapter Request types are plain structs of
    // owned data, so the bound is satisfied for free.
    type Request: Serialize + serde::de::DeserializeOwned + Send + Sync + 'static;
    type Response: Serialize + Send + 'static;
    type StreamChunk: Serialize + Send + 'static;
    type Error: IntoResponse
        + From<AuthorizationError>
        + From<RateLimitError>
        + From<PluginRejection>
        + From<GatewayError>
        + From<Elapsed>;
    type Collector: Default + Send + 'static;

    fn span_name() -> &'static str;

    fn missing_model_error() -> Self::Error;

    fn set_model(request: &mut Self::Request, model: String);

    /// Pre-dispatch hook: if the inbound request carries a `prompt`
    /// reference, look it up in `prompts`, render the template with
    /// the supplied variables, and splice the result into the
    /// adapter's native request shape — typically by prepending a
    /// `system` message and removing the now-consumed `prompt`
    /// field so it doesn't leak upstream.
    ///
    /// Default: no-op. Adapters that don't yet honour the prompt
    /// repository (messages / responses today) just pass through —
    /// callers can still send their own pre-rendered prompt inline.
    /// Returns the resolved metadata for logging on the happy path;
    /// `None` when no prompt was referenced. Errors land as a
    /// 400-shaped [`PluginRejection::BadRequest`] so the handler
    /// converts to a clean envelope.
    // PluginRejection is intentionally chunky (it wraps the
    // upstream-friendly error variants). The size cost is already
    // paid throughout the plugin pipeline; suppressing the lint here
    // keeps the adapter trait flat instead of forcing a
    // `Box<PluginRejection>` on every override.
    #[allow(clippy::result_large_err)]
    fn resolve_prompt_ref<'a>(
        request: &'a mut Self::Request,
        prompts: &'a crate::config::entities::prompts::PromptsStore,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<Option<crate::prompts::ResolvedPrompt>, PluginRejection>,
                > + Send
                + 'a,
        >,
    > {
        let _ = (request, prompts);
        Box::pin(async { Ok(None) })
    }

    /// Pre-dispatch hook: walk the request's multimodal content and
    /// resolve every gateway-managed reference (`file:<id>` URLs in
    /// `image_url.url` fields; native `file_id` fields where the
    /// format has one) into inline base64. Runs between
    /// `resolve_prompt_ref` and input guardrails so guardrails and the
    /// cache key both see the resolved payload.
    ///
    /// `resolver` is owned by the caller so the byte-ceiling tally
    /// accumulates across the whole walk; the caller emits
    /// `multimodal_inlined_bytes_total` once after the call using
    /// [`crate::multimodal::FileResolver::inlined_bytes`].
    ///
    /// Default: no-op. Adapters that don't accept multimodal input
    /// (or that haven't been ported yet) keep today's behaviour —
    /// `file:<id>` references just flow through to upstream, where
    /// they'll be rejected.
    #[allow(clippy::result_large_err, clippy::too_many_arguments)]
    fn resolve_multimodal<'a>(
        request: &'a mut Self::Request,
        resolver: &'a mut crate::multimodal::FileResolver,
        files: &'a std::sync::Arc<dyn crate::files::FileStore>,
        fetcher: Option<&'a std::sync::Arc<crate::multimodal::ExternalFetcher>>,
        files_api_uploader: Option<&'a std::sync::Arc<crate::multimodal::GeminiFilesClient>>,
        files_api_cache: Option<&'a std::sync::Arc<crate::multimodal::GeminiFilesCache>>,
        provider_api_key: Option<&'a str>,
        principal_api_key_id: &'a str,
        needs_external_inline: bool,
        supports_files_api_fallback: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), PluginRejection>> + Send + 'a>>
    {
        let _ = (
            request,
            resolver,
            files,
            fetcher,
            files_api_uploader,
            files_api_cache,
            provider_api_key,
            principal_api_key_id,
            needs_external_inline,
            supports_files_api_fallback,
        );
        Box::pin(async { Ok(()) })
    }

    /// Merge a list of MCP-resolved tools into the request, in the
    /// format-native shape. Implementations should be additive — if
    /// the caller has already specified tools, the MCP tools are
    /// appended; collisions on name resolve in favour of the caller's
    /// entry. Default: no-op (adapter doesn't expose MCP tools to its
    /// upstream).
    fn inject_mcp_tools(_request: &mut Self::Request, _tools: &[crate::mcp::ResolvedTool]) {}

    /// Inspect a non-streamed response. If the model emitted tool
    /// calls the gateway should execute, return the list of pending
    /// calls AND mutate the request so the assistant turn (with its
    /// `tool_calls` block) is recorded in the message history — every
    /// follow-up call requires it. Empty list signals "stop, return
    /// response as-is". Default: no execution.
    fn extract_and_record_tool_calls(
        _request: &mut Self::Request,
        _response: &Self::Response,
    ) -> Vec<PendingToolCall> {
        Vec::new()
    }

    /// Append tool-result messages to the request so the upstream can
    /// see them on the next turn. The position in `results` matches
    /// `extract_and_record_tool_calls`'s return — i.e. element N
    /// answers `calls[N].id`. Default: no-op.
    fn append_tool_results(_request: &mut Self::Request, _results: &[ToolCallOutcome]) {}

    /// Whether the adapter implements the streaming-passthrough
    /// methods below. Adapters that return `false` here will be
    /// downgraded by [`format_handler`] regardless of the route's
    /// `mcp_streaming_passthrough` flag. Default `false` so the
    /// downgrade path stays the safe fallback for unported adapters.
    fn streaming_passthrough_supported() -> bool {
        false
    }

    /// Canonical request text for the semantic cache (Tier 4 Item 2).
    ///
    /// Returns the natural-language portion of the request that an
    /// embedding model should map to a vector — typically user + system
    /// message text, concatenated in encounter order, truncated to
    /// `crate::cache::SEMANTIC_TRUNCATE_CHARS`.
    ///
    /// Returning `None` signals "skip the semantic step for this
    /// request." Adapters return `None` when:
    /// * The request carries a `tools` field (tool args are orthogonal
    ///   to natural-language paraphrase).
    /// * No meaningful natural-language portion exists (e.g. an
    ///   image-only or document-only request).
    ///
    /// Default: `None`. Adapters that haven't been ported to semantic
    /// caching just skip — behaviour identical to pre-Item-2 releases.
    #[allow(dead_code)] // wired in P3c (handler integration)
    fn canonical_text(_request: &Self::Request) -> Option<String> {
        None
    }

    /// True when the streaming collector saw a complete `tool_calls`
    /// turn (finish_reason="tool_calls" + at least one assembled
    /// call). Drives the loop's "iterate or end" decision. Default
    /// `false` so adapters without passthrough always stop after one
    /// upstream call.
    fn finished_with_tool_calls(_collector: &Self::Collector) -> bool {
        false
    }

    /// Drain the accumulated tool_calls from `collector` and
    /// simultaneously append the corresponding assistant turn to the
    /// request's message history. Implementations must clear the
    /// collector's tool-call state so the next iteration's chunks
    /// accumulate cleanly. Default: empty (paired with the false
    /// `finished_with_tool_calls`).
    fn drain_tool_calls_into_request(
        _request: &mut Self::Request,
        _collector: &mut Self::Collector,
    ) -> Vec<PendingToolCall> {
        Vec::new()
    }

    /// Whether the request asks for an SSE / streaming response.
    /// Default `false` keeps adapters that don't support streaming
    /// from accidentally claiming they do; per-adapter overrides
    /// inspect the format-specific field.
    fn is_streaming(_request: &Self::Request) -> bool {
        false
    }

    /// Toggle the request's streaming flag. Used by the MCP downgrade
    /// path: when an MCP-enabled route receives a streaming request,
    /// the upstream is asked for a complete response (so the gateway
    /// can run the tool loop), then the final response is replayed as
    /// SSE for the client. Default: no-op (adapter has no streaming
    /// toggle worth flipping).
    fn set_streaming(_request: &mut Self::Request, _streaming: bool) {}

    fn request_span_properties(
        request: &Self::Request,
        provider: &dyn ProviderCapabilities,
        base_url: Option<&Url>,
        policy: TelemetryPolicy,
    ) -> Vec<(String, String)>;

    fn response_span_properties(
        response: &Self::Response,
        usage: &Usage,
        policy: TelemetryPolicy,
    ) -> Vec<(String, String)>;

    fn apply_chunk_span_properties(span: &Span, chunk: &Self::StreamChunk, is_first_item: bool);

    fn starts_output(chunk: &Self::StreamChunk) -> bool;

    fn record_stream_item(collector: &mut Self::Collector, chunk: &Self::StreamChunk);

    /// Pull the textual content out of a single streaming chunk for
    /// the streaming-aware guardrail dispatcher to feed into a
    /// sliding window. Default `None` means "this adapter doesn't
    /// participate in mid-stream gating" — `handle_stream_response`
    /// skips the window-push when None comes back, so messages /
    /// responses adapters (which haven't been wired yet) cleanly
    /// no-op. The override on chat-completions returns the
    /// `choices[0].delta.content` text.
    fn chunk_text(_chunk: &Self::StreamChunk) -> Option<String> {
        None
    }

    /// SSE event the streaming-aware gater emits as the terminal
    /// frame when an output guardrail blocks a stream mid-flight.
    /// Adapter-specific because each provider's SDK looks for its
    /// own error-frame shape. Default returns `None` — adapters
    /// that don't override see a stream that just stops emitting
    /// chunks (the cache write below already skips when the stream
    /// closed abnormally).
    fn guardrail_intercept_event(_reason: &str) -> Option<SseEvent> {
        None
    }

    fn output_message_span_properties(
        collector: &Self::Collector,
        policy: TelemetryPolicy,
    ) -> Vec<(String, String)>;

    /// Plain-text dump of the assembled streaming response, used to
    /// populate `Event::response_body` for streamed requests. Each
    /// adapter implements this against its concrete
    /// `StreamOutputCollector`. Default `None` keeps capture off for
    /// adapters that don't opt in.
    fn assembled_response_text(_collector: &Self::Collector) -> Option<String> {
        None
    }

    /// Convert a previously-cached non-stream response body into a
    /// sequence of stream chunks to replay on a streaming cache hit.
    /// Default `None` means the adapter doesn't support streaming
    /// cache replay (the cache is bypassed for streaming requests).
    fn replay_cached_chunks(_response_body: &serde_json::Value) -> Option<Vec<SseEvent>> {
        None
    }

    fn serialize_stream_item(chunk: &Self::StreamChunk) -> SseEvent {
        let mut event =
            SseEvent::default().data(<Self::Format as ChatFormat>::serialize_chunk_payload(chunk));

        if let Some(event_type) = <Self::Format as ChatFormat>::sse_event_type(chunk) {
            event = event.event(event_type);
        }

        event
    }

    fn stream_error_event(_error: &GatewayError) -> Option<SseEvent> {
        None
    }

    fn end_of_stream_event(_saw_item: bool) -> Option<SseEvent> {
        None
    }
}

pub(crate) async fn format_handler<A>(
    State(state): State<AppState>,
    mut request_ctx: RequestContext,
    Json(mut request_data): Json<AdapterRequest<A>>,
) -> Result<Response, A::Error>
where
    A: FormatHandlerAdapter,
{
    let plugins = state.plugins().clone();
    let telemetry_policy = TelemetryPolicy::from_runtime(state.runtime().current().as_ref());

    plugins.on_request_received(&mut request_ctx).await?;

    // Capture the request body now, before A::set_model rewrites
    // the model name to the resolved upstream value. Only happens
    // when sampling said yes on this request.
    capture_request_body_if_sampled(&mut request_ctx, &request_data).await;

    let identifier = <AdapterFormat<A> as ChatFormat>::extract_model(&request_data).to_owned();
    plugins.on_authorize(&mut request_ctx, &identifier).await?;

    // Stable per-request seed for weighted route selection. The seed is
    // generated once outside the attempt loop so retries of the same
    // request pick the same primary attempt.
    let route_seed = Uuid::new_v4().to_string();

    let resources = state.resources();
    let resolved = resources
        .resolve_attempts(&identifier, &route_seed)
        .ok_or_else(A::missing_model_error)?;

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

    // Prompt-repository resolution: if the request body carried a
    // `prompt` reference, replace it with the rendered template
    // before input guardrails / cache key / upstream see the request.
    // Guardrails then evaluate the resolved content (not the raw
    // variables) and the cache key hashes the final messages, so a
    // re-issue of the same `prompt + variables` is a cache hit.
    if let Some(resolved_prompt) =
        A::resolve_prompt_ref(&mut request_data, &resources.prompts).await?
    {
        log::debug!(
            "resolved prompt '{}' v{} for request",
            resolved_prompt.prompt_name,
            resolved_prompt.prompt_version
        );
    }

    // Calling principal's api-key resource id. Needed by both the
    // multimodal resolver (per-key file isolation) and the cache key
    // (per-key cache scope). Falls back to None when the auth
    // middleware didn't seed an ApiKey extension; cache-key + resolver
    // both tolerate it.
    let principal_key_id: Option<String> = {
        let ext = request_ctx.extensions().await;
        ext.get::<ResourceEntry<ApiKey>>().map(|k| k.id.clone())
    };

    // Multimodal resolution: walk the request body, resolve every
    // `file:<id>` reference (and Responses' native `file_id` field)
    // into inline base64 against the gateway's FileStore. Sits between
    // prompt resolution and input guardrails so guardrails / cache
    // key / upstream all see the resolved payload — a re-issue of the
    // same `file:<id>` content hits the cache.
    let multimodal_policy = resolved
        .route
        .as_ref()
        .and_then(|r| r.multimodal.clone())
        .unwrap_or_default();
    if multimodal_policy.enabled {
        let provider_label = resolved
            .attempts
            .first()
            .and_then(|m| m.provider(resources.as_ref()))
            .map(|p| p.provider_type().to_string())
            .unwrap_or_default();
        // Pre-inline `http(s)://` URLs only when at least one route
        // attempt's provider can't fetch them server-side (Bedrock).
        // Anthropic-primary / Bedrock-fallback routes inline too;
        // Anthropic accepts `data:` URLs, so the wasted-on-primary
        // fetch cost is the price of fallback safety.
        let needs_external_inline = resolved.attempts.iter().any(|m| {
            m.provider(resources.as_ref())
                .is_some_and(|p| !p.accepts_external_image_urls())
        });
        // Phase 3b: when any attempt's provider supports a Files-API
        // upload path (currently just gemini-native), oversized
        // `file:<id>` references fall back to upload instead of
        // erroring with TooLarge. The first such attempt's provider
        // API key is what the upload uses — for routes with multiple
        // gemini-native attempts the first one's key wins.
        let files_api_provider = resolved
            .attempts
            .iter()
            .find_map(|m| m.provider(resources.as_ref()))
            .filter(|p| p.supports_files_api_uploads());
        let supports_files_api_fallback = files_api_provider.is_some();
        let provider_api_key = files_api_provider
            .as_ref()
            .and_then(|p| p.provider.api_key())
            .map(str::to_string);
        let mut resolver = crate::multimodal::FileResolver::new(multimodal_policy);
        let pk = principal_key_id.as_deref().unwrap_or("");
        let fetcher = state.external_fetcher();
        let files_api_uploader = state.gemini_files_client();
        let files_api_cache = state.gemini_files_cache();
        A::resolve_multimodal(
            &mut request_data,
            &mut resolver,
            state.files(),
            fetcher,
            files_api_uploader,
            files_api_cache,
            provider_api_key.as_deref(),
            pk,
            needs_external_inline,
            supports_files_api_fallback,
        )
        .await?;
        if resolver.inlined_bytes() > 0 {
            crate::utils::metrics::add_multimodal_inlined_bytes(
                &provider_label,
                resolver.inlined_bytes(),
            );
        }
    }

    // Build the route-scoped guardrail rule set up front. Compiling
    // regexes on every request is fine for v1; if the cost shows up
    // in profiles, cache compiled rules on Route.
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

    // PII redaction in-place. The shared helper handles the
    // serialize → walk → deserialize round-trip and short-circuits
    // when no rule is a redactor.
    let input_redactions = guardrails::maybe_redact_request_body(&input_rules, &mut request_data);
    if input_redactions > 0 {
        request_ctx
            .extensions_mut()
            .await
            .insert(GuardrailRedactionCount(input_redactions));
    }

    // Cache lookup happens after authorization + guardrails so that
    // unauthorized callers can't probe cache state and toxic prompts
    // can't be re-served from cache. Streaming hits replay through
    // the adapter's `replay_cached_chunks` hook when the adapter
    // supports it; adapters that don't override that method fall
    // through to a real upstream call.
    let streaming = A::is_streaming(&request_data);
    let cache_active = resolved
        .route
        .as_ref()
        .and_then(|r| r.cache.as_ref())
        .is_some_and(|c| c.enabled);
    let cache_key = if cache_active {
        Some(compute_cache_key::<A>(
            &identifier,
            &request_data,
            &resolved.route,
            principal_key_id.as_deref(),
        ))
    } else {
        None
    };
    // Cache lookup, with singleflight de-duplication of concurrent
    // first-fires on the same key. On a miss the caller either becomes
    // the leader (and proceeds to fetch upstream) or a follower (and
    // waits until the leader either populates the cache or fails).
    // The returned guard lives for the rest of the handler scope so
    // that a successful store *or* a panic-on-the-way path both
    // release waiters correctly.
    // Pre-loop semantic step state. Populated on the FIRST cache
    // miss inside the loop below; carried forward to the store path
    // so we don't re-embed the same canonical text.
    let mut semantic_attempt: crate::cache::SemanticAttempt =
        crate::cache::SemanticAttempt::default();
    let semantic_canonical = A::canonical_text(&request_data);
    let mut first_iteration = true;
    let _sf_leader_guard: Option<LeaderGuard> = if let Some(key) = cache_key.as_deref() {
        loop {
            if let Some(response) = serve_cache_hit_if_present::<A>(
                state.cache(),
                key,
                CacheHitKind::Exact,
                streaming,
                resolved.attempts.first(),
                &mut request_ctx,
                &plugins,
                &output_rules,
            )
            .await?
            {
                crate::cache::record_lookup(crate::cache::CACHE_RESULT_HIT);
                metrics::counter!(
                    "llmrails_cache_singleflight_total",
                    "role" => "follower_hit"
                )
                .increment(1);
                return Ok(response);
            }
            // Semantic step — exact-miss-on-first-iteration only.
            // Subsequent iterations (after follower wait) skip:
            // either the leader populated the exact key (caught by
            // the re-lookup above) or its upstream failed and we
            // re-contest leadership, in which case the semantic
            // result we already computed is still valid for the
            // store side.
            if first_iteration {
                first_iteration = false;
                if let Some(response) = try_semantic_serve::<A>(
                    &state,
                    &resolved,
                    semantic_canonical.as_deref(),
                    principal_key_id.as_deref(),
                    &mut semantic_attempt,
                    streaming,
                    resolved.attempts.first(),
                    &mut request_ctx,
                    &plugins,
                    &output_rules,
                )
                .await?
                {
                    return Ok(response);
                }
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
                    // Loop: re-check cache; on hit serve, on miss
                    // contend for leadership ourselves.
                }
            }
        }
    } else {
        crate::cache::record_lookup(crate::cache::CACHE_RESULT_SKIP);
        None
    };

    // Resolve route-attached MCP tool groups to a concrete tool list
    // and inject into the request. This sits OUTSIDE the attempt loop
    // so the same tools are visible to every attempt (different
    // upstream models against the same prompt), saving repeated
    // snapshot lookups.
    let mcp_resolved: Vec<crate::mcp::ResolvedTool> = match resolved.route.as_ref() {
        Some(route_entry) if !route_entry.mcp_tool_groups.is_empty() => {
            let tools =
                crate::mcp::resolve_tools(&resources, state.mcp(), &route_entry.mcp_tool_groups);
            if !tools.is_empty() {
                A::inject_mcp_tools(&mut request_data, &tools);
            }
            tools
        }
        _ => Vec::new(),
    };

    // MCP + streaming: either passthrough (route opted in AND adapter
    // supports it) or downgrade-and-replay. Passthrough keeps the
    // upstream streaming — chunks flow to the client as they arrive,
    // tool dispatch runs in-band between turns. Downgrade flips the
    // upstream to non-streaming and re-serialises the final response
    // as SSE — correct on every adapter but costs TTFB.
    let route_wants_passthrough = resolved
        .route
        .as_ref()
        .is_some_and(|r| r.mcp_streaming_passthrough);
    let mcp_streaming_passthrough = streaming
        && !mcp_resolved.is_empty()
        && route_wants_passthrough
        && A::streaming_passthrough_supported();
    let mcp_downgrade_stream = streaming && !mcp_resolved.is_empty() && !mcp_streaming_passthrough;
    if mcp_downgrade_stream {
        A::set_streaming(&mut request_data, false);
    }

    let gateway = state.gateway();
    let mut last_error: Option<A::Error> = None;

    for (idx, model_entry) in resolved.attempts.iter().take(max_attempts).enumerate() {
        prepare_attempt_context(&mut request_ctx, model_entry).await;
        A::set_model(&mut request_data, model_entry.model.clone());
        estimate_prompt_tokens::<A>(
            &mut request_ctx,
            &request_data,
            model_entry,
            resources.as_ref(),
        )
        .await;

        let has_next_attempt = idx + 1 < resolved.attempts.len() && idx + 1 < max_attempts;

        if let Err(rej) = plugins.pre_upstream(&mut request_ctx).await {
            if rej.is_attempt_local() && has_next_attempt {
                // Circuit-open or similar attempt-local rejection:
                // skip this attempt and try the next one in the
                // route's attempt list.
                last_error = Some(rej.into());
                continue;
            }
            return Err(rej.into());
        }

        let timeout = model_entry.timeout.map(Duration::from_millis);
        let provider = match model_entry.provider(resources.as_ref()) {
            Some(p) => p,
            None => {
                return Err(GatewayError::Internal(format!(
                    "provider {} not found",
                    model_entry.provider_id
                ))
                .into());
            }
        };
        let mut provider_instance = match create_provider_instance(gateway.as_ref(), &provider) {
            Ok(p) => p,
            Err(err) => return Err(err.into()),
        };
        // Forward our per-request idempotency key on every attempt so
        // retries against the upstream (when the provider supports
        // it) don't double-bill.
        if let Some(key) = request_ctx
            .extensions()
            .await
            .get::<IdempotencyKey>()
            .map(|k| k.0.clone())
            && let Ok(v) = http::HeaderValue::from_str(&key)
        {
            provider_instance
                .custom_headers
                .insert(http::HeaderName::from_static("idempotency-key"), v);
        }
        let provider_base_url = provider_instance.effective_base_url().ok();

        let span = Span::enter_with_local_parent(A::span_name());
        apply_span_properties(
            &span,
            A::request_span_properties(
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

        let upstream_call_start = std::time::Instant::now();
        let (response, span) = (WithSpan {
            inner: maybe_timeout(
                timeout,
                gateway.chat::<AdapterFormat<A>>(&request_data, &provider_instance),
            ),
            span: Some(span),
        })
        .await;
        // Record the chat() call's wall time so post_upstream can
        // derive `proxy_overhead = total - upstream`. For non-streaming
        // this is the full upstream RPC; for streaming it's the
        // setup-to-first-byte, with stream draining attributed to
        // "proxy overhead" downstream — documented limitation.
        let upstream_elapsed = upstream_call_start.elapsed();
        request_ctx
            .extensions_mut()
            .await
            .insert(crate::proxy::UpstreamCallElapsed(upstream_elapsed));

        match response {
            Ok(Ok(ChatResponse::Complete { response, usage })) => {
                crate::utils::metrics::record_upstream_attempt(
                    &model_entry.provider_id,
                    &model_entry.model,
                    crate::utils::metrics::OUTCOME_SUCCESS,
                    idx,
                );
                let (response, usage) = run_tool_loop::<A>(
                    &state,
                    &provider_instance,
                    timeout,
                    &mut request_data,
                    response,
                    usage,
                    &mcp_resolved,
                )
                .await?;
                span.add_properties(|| {
                    A::response_span_properties(&response, &usage, telemetry_policy)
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
                                key.clone(),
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
                        // Append into the per-route semantic index when
                        // the lookup-side embedding succeeded. No-op if
                        // semantic disabled / embed failed / recursion
                        // skipped.
                        if let (Some(registry), Some(route), Some(cfg)) = (
                            state.semantic(),
                            resolved.route.as_ref(),
                            resolved
                                .route
                                .as_ref()
                                .and_then(|r| r.cache.as_ref())
                                .and_then(|c| c.semantic.as_ref())
                                .filter(|s| s.enabled),
                        ) {
                            crate::cache::record_semantic_store(
                                registry,
                                &route.name,
                                cfg,
                                key,
                                &semantic_attempt,
                                principal_key_id.clone(),
                            );
                        }
                    }
                }
                if mcp_downgrade_stream {
                    return handle_downgraded_stream_response::<A>(
                        response,
                        usage,
                        &mut request_ctx,
                        &plugins,
                        model_entry,
                    )
                    .await;
                }
                return handle_regular_response::<A>(response, usage, &mut request_ctx, &plugins)
                    .await;
            }
            Ok(Ok(ChatResponse::Stream { stream, usage_rx })) => {
                crate::utils::metrics::record_upstream_attempt(
                    &model_entry.provider_id,
                    &model_entry.model,
                    crate::utils::metrics::OUTCOME_SUCCESS,
                    idx,
                );
                // The upstream call has already started producing tokens
                // for the client — fallback is no longer safe.
                if mcp_streaming_passthrough {
                    return crate::proxy::handlers::mcp_passthrough::handle_streaming_passthrough_response::<A>(
                        state.clone(),
                        request_ctx.clone(),
                        request_data,
                        provider_instance.clone(),
                        timeout,
                        mcp_resolved.clone(),
                        stream,
                        usage_rx,
                        span,
                    )
                    .await;
                }
                let cache_spec = cache_key.clone().map(|k| {
                    let ttl_secs = resolved
                        .route
                        .as_ref()
                        .and_then(|r| r.cache.as_ref())
                        .map(|c| c.ttl_seconds)
                        .unwrap_or(300);
                    // Capture semantic context once for the
                    // stream-finish hook. Five gates must align:
                    // semantic registry attached, route present,
                    // semantic cfg present + enabled, and the lookup
                    // side actually produced an embedding (vs.
                    // disabled / failed / recursion-skipped).
                    let semantic =
                        if let (Some(registry), Some(route), Some(cfg), Some(embedding)) = (
                            state.semantic(),
                            resolved.route.as_ref(),
                            resolved
                                .route
                                .as_ref()
                                .and_then(|r| r.cache.as_ref())
                                .and_then(|c| c.semantic.as_ref())
                                .filter(|s| s.enabled),
                            semantic_attempt.embedding.as_ref(),
                        ) {
                            Some(StreamSemanticSpec {
                                registry: registry.clone(),
                                route_id: route.name.clone(),
                                cfg: cfg.clone(),
                                embedding: embedding.clone(),
                                principal_key_id: principal_key_id.clone(),
                            })
                        } else {
                            None
                        };
                    StreamCacheSpec {
                        key: k,
                        ttl: Duration::from_secs(ttl_secs),
                        source_id: resolved.route.as_ref().map(|r| r.name.clone()),
                        semantic,
                    }
                });
                // Build the streaming-aware guardrail gater when the
                // route has output rules AND a non-zero
                // `stream_window_chars`. Skip the allocation when
                // either is missing — most routes don't enable it.
                let gating: Option<StreamGating> = resolved
                    .route
                    .as_ref()
                    .and_then(|r| r.guardrails.as_ref())
                    .filter(|g| g.stream_window_chars > 0)
                    .map(|g| {
                        // We can't re-clone the already-built
                        // `output_rules` (BuiltRule contains a
                        // `Box<dyn Guardrail>` which is not Clone),
                        // so rebuild from config. Cheap since this
                        // path only runs on streaming routes with
                        // gating explicitly enabled.
                        let rules = guardrails::build_rules(&g.output, Some(resources.as_ref()));
                        StreamGating {
                            window: guardrails::StreamWindow::new(g.stream_window_chars as usize),
                            rules,
                        }
                    });
                return handle_stream_response::<A>(
                    stream,
                    usage_rx,
                    &mut request_ctx,
                    span,
                    &plugins,
                    telemetry_policy,
                    cache_spec,
                    gating,
                )
                .await;
            }
            Ok(Err(err)) => {
                span.add_property(|| ("error.type", "gateway_error"));
                let class = err.error_class();
                crate::utils::metrics::record_upstream_attempt(
                    &model_entry.provider_id,
                    &model_entry.model,
                    class.as_str(),
                    idx,
                );
                let http_status = if let GatewayError::Provider { status, .. } = &err {
                    Some(status.as_u16())
                } else {
                    None
                };
                plugins.on_error(&mut request_ctx, class, http_status).await;
                if has_next_attempt && retry_on.iter().any(|s| s == class.as_str()) {
                    // Honor `Retry-After` from the upstream — but only
                    // when the next attempt targets the same provider,
                    // since the hint is provider-scoped. Capped at
                    // RETRY_AFTER_CAP to keep the client's wait
                    // bounded; providers occasionally return values in
                    // the tens of seconds that would otherwise pin a
                    // request open.
                    if let GatewayError::Provider {
                        retry_after: Some(hint),
                        provider: ref errp,
                        ..
                    } = err
                    {
                        let next = &resolved.attempts[idx + 1];
                        if next.provider_id.as_str() == errp.as_str() {
                            let sleep = hint.min(RETRY_AFTER_CAP);
                            if !sleep.is_zero() {
                                tokio::time::sleep(sleep).await;
                            }
                        }
                    }
                    last_error = Some(err.into());
                    continue;
                }
                return Err(err.into());
            }
            Err(elapsed) => {
                span.add_property(|| ("error.type", "timeout"));
                crate::utils::metrics::record_upstream_attempt(
                    &model_entry.provider_id,
                    &model_entry.model,
                    crate::utils::metrics::OUTCOME_TIMEOUT,
                    idx,
                );
                plugins
                    .on_error(&mut request_ctx, ProviderErrorClass::Timeout, None)
                    .await;
                if has_next_attempt && retry_on.iter().any(|s| s == "timeout") {
                    last_error = Some(elapsed.into());
                    continue;
                }
                return Err(elapsed.into());
            }
        }
    }

    Err(last_error.unwrap_or_else(A::missing_model_error))
}

/// Reset per-attempt state in the request context before invoking a
/// new attempt. The freshly-stamped [`ResourceEntry<Model>`] replaces
/// any prior attempt's, and rate-limit / concurrency state owned by
/// the prior attempt is dropped so the plugin chain rebuilds it.
async fn prepare_attempt_context(ctx: &mut RequestContext, model: &ResourceEntry<Model>) {
    let mut ext = ctx.extensions_mut().await;
    ext.insert(model.clone());
    // The prior attempt's prompt-token estimate is for a different
    // upstream tokenizer/model; drop it so a stale value can't leak
    // into this attempt's pre-flight guards.
    ext.remove::<PromptTokenEstimate>();
    // Dropping the prior permit set releases the underlying semaphore
    // slots; the rate-limit plugin will acquire fresh permits for the
    // current attempt's model in its pre_upstream hook.
    crate::proxy::plugin::rate_limit::drop_attempt_state(&mut ext);
}

/// Tokenize the prompt once per attempt and stash a
/// [`PromptTokenEstimate`] for the pre-flight guards (rate-limit TPM,
/// budget pre-estimate, context-window 413). Failure is silent — every
/// consumer treats a missing estimate as "skip this check" so an
/// unflattenable request or a missing provider entry never breaks the
/// request path.
async fn estimate_prompt_tokens<A: FormatHandlerAdapter>(
    ctx: &mut RequestContext,
    request: &AdapterRequest<A>,
    model_entry: &ResourceEntry<Model>,
    resources: &crate::config::entities::ResourceRegistry,
) {
    let Some(provider_entry) = model_entry.provider(resources) else {
        return;
    };
    let Ok((hub_req, _bridge)) = <AdapterFormat<A> as ChatFormat>::to_hub(request) else {
        return;
    };
    let provider_type = provider_entry.provider_type().to_string();
    let tokenizer =
        llmrails_core::tokenizers::for_provider_and_model(&provider_type, &model_entry.model);
    let prompt = tokenizer.count_openai_chat_messages(&hub_req.messages);
    let estimate = PromptTokenEstimate {
        prompt_tokens: u32::try_from(prompt).unwrap_or(u32::MAX),
        max_completion_tokens: hub_req.max_tokens,
        provider_type,
        model_id: model_entry.model.clone(),
    };
    ctx.extensions_mut().await.insert(estimate);
}

/// Serialize the request and stash it in the context as
/// [`CapturedRequestBody`], but only when the observability plugin
/// flagged the request as sampled. Capture failures are silent —
/// telemetry must never break the request path.
async fn capture_request_body_if_sampled<T: Serialize>(ctx: &mut RequestContext, request: &T) {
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

/// Build a cache key for the request using the route's
/// `ignore_fields` + `scope` config (if any). When the route's scope
/// is per-api-key (the default), `principal_key_id` is folded into
/// the hash so cache hits never cross tenant boundaries. Returns a
/// fingerprint string (SHA-256 hex). Stable across process restarts.
fn compute_cache_key<A: FormatHandlerAdapter>(
    identifier: &str,
    request: &A::Request,
    route: &Option<Route>,
    principal_key_id: Option<&str>,
) -> String {
    let body = serde_json::to_value(request).unwrap_or(serde_json::Value::Null);
    let cache_cfg = route.as_ref().and_then(|r| r.cache.as_ref());
    let ignore = cache_cfg
        .map(|c| c.ignore_fields.clone())
        .unwrap_or_default();
    let scope = cache_cfg
        .map(|c| route_scope_to_cache_scope(c.scope))
        .unwrap_or_default();
    let cfg = CacheKeyConfig {
        ignore_fields: ignore,
        scope,
    };
    build_cache_key(identifier, &body, &cfg, principal_key_id)
}

fn route_scope_to_cache_scope(scope: CacheScope) -> CacheKeyScope {
    match scope {
        CacheScope::PerApiKey => CacheKeyScope::PerApiKey,
        CacheScope::Global => CacheKeyScope::Global,
    }
}

/// Apply input guardrails to a serialized request. Returns the
/// block reason on the first Block; `Mask` results are ignored on
/// input for v1 (masking the prompt would require rewriting the
/// request payload, which we don't do until the adapter hook lands).
async fn run_input_guardrails<R: Serialize>(
    request: &R,
    rules: &[guardrails::BuiltRule],
) -> Option<guardrails::BlockOutcome> {
    if rules.is_empty() {
        return None;
    }
    let body = serde_json::to_value(request).unwrap_or(serde_json::Value::Null);
    let (prompt, tool_io) = guardrails::partition_scoped(&body);
    let all = if tool_io.is_empty() {
        prompt.clone()
    } else if prompt.is_empty() {
        tool_io.clone()
    } else {
        format!("{prompt}\n{tool_io}")
    };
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

/// Apply output guardrails to a successful response. Same caveat:
/// Mask results are not yet applied back to the response payload;
/// only Block is honored. Documented limitation — full pipeline lands
/// when per-adapter response-rewrite hooks ship.
async fn run_output_guardrails<R: Serialize>(
    response: &R,
    rules: &[guardrails::BuiltRule],
) -> Option<guardrails::BlockOutcome> {
    if rules.is_empty() {
        return None;
    }
    let body = serde_json::to_value(response).unwrap_or(serde_json::Value::Null);
    let (prompt, tool_io) = guardrails::partition_scoped(&body);
    let all = if tool_io.is_empty() {
        prompt.clone()
    } else if prompt.is_empty() {
        tool_io.clone()
    } else {
        format!("{prompt}\n{tool_io}")
    };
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

/// Build a synthetic SSE response from pre-rendered chunks for a
/// streaming cache hit. Same observability/spend behaviour as the
/// non-streaming hit path so the cached chunks are accounted for.
/// Render a non-streamed response as SSE for a client that asked for
/// streaming but landed on an MCP-enabled route (M3c downgrade). The
/// adapter's `replay_cached_chunks` does the JSON → events conversion
/// — the same hook used by the response cache for streaming hits, so
/// the chunk shape exactly matches what the client would have seen
/// without MCP in the loop.
///
/// If the adapter doesn't implement `replay_cached_chunks`, the
/// fallback is the plain JSON response — the client gets the full
/// answer, just not as a stream. Better than failing the request.
async fn handle_downgraded_stream_response<A: FormatHandlerAdapter>(
    response: AdapterResponse<A>,
    usage: Usage,
    request_ctx: &mut RequestContext,
    plugins: &crate::proxy::PluginRegistry,
    model_entry: &ResourceEntry<Model>,
) -> Result<Response, A::Error> {
    let body_value = serde_json::to_value(&response)
        .map_err(|e| GatewayError::Internal(format!("response serialize: {e}")))?;
    let Some(events) = A::replay_cached_chunks(&body_value) else {
        // Adapter doesn't know how to emit SSE for this response shape
        // — fall back to JSON, which is still correct, just not chunked.
        return handle_regular_response::<A>(response, usage, request_ctx, plugins).await;
    };

    prepare_attempt_context(request_ctx, model_entry).await;
    plugins.post_upstream(request_ctx, &usage, false).await;

    let stream = futures::stream::iter(events.into_iter().map(Ok::<SseEvent, Infallible>));
    let mut response = Sse::new(stream).into_response();
    response
        .headers_mut()
        .insert("x-llmrails-mcp", http::HeaderValue::from_static("loop"));
    plugins
        .inject_response_headers(request_ctx, response.headers_mut())
        .await;
    Ok(response)
}

/// Look up `key` in the response cache and, on a usable hit, serve
/// the cached response through the appropriate per-shape helper
/// (`cache_hit_stream_response` for streaming requests with replayable
/// content, `cache_hit_response` for non-streaming requests). Returns
/// `Ok(None)` on cache miss *or* on a hit the current request shape
/// can't replay (e.g. streaming request but the entry has no captured
/// frames and the adapter can't reconstruct them). Callers proceed to
/// the upstream-fetch path in those cases.
///
/// Shared between the initial lookup and the singleflight follower
/// re-lookup so both paths emit byte-identical responses for the same
/// cached entry.
#[allow(clippy::too_many_arguments)]
async fn serve_cache_hit_if_present<A: FormatHandlerAdapter>(
    cache: &std::sync::Arc<dyn ResponseCache>,
    key: &str,
    kind: CacheHitKind,
    streaming: bool,
    primary: Option<&ResourceEntry<Model>>,
    request_ctx: &mut RequestContext,
    plugins: &crate::proxy::PluginRegistry,
    output_rules: &[guardrails::BuiltRule],
) -> Result<Option<Response>, A::Error> {
    let Some(hit) = cache.lookup(key).await else {
        return Ok(None);
    };
    let Some(primary) = primary else {
        // No resolved attempts to anchor `prepare_attempt_context`
        // against; treat as miss and let the upstream loop bubble up
        // its own "no attempts" error.
        return Ok(None);
    };
    if streaming {
        if let Some(frames) = hit.stream_frames.as_ref() {
            let events: Vec<SseEvent> = frames
                .iter()
                .map(|f| {
                    let mut ev = SseEvent::default().data(f.data.clone());
                    if let Some(name) = &f.event {
                        ev = ev.event(name.clone());
                    }
                    ev
                })
                .collect();
            return Ok(Some(
                cache_hit_stream_response::<A>(
                    events,
                    hit.usage.clone(),
                    kind,
                    request_ctx,
                    plugins,
                    primary,
                )
                .await?,
            ));
        }
        if let Some(events) = A::replay_cached_chunks(&hit.body) {
            return Ok(Some(
                cache_hit_stream_response::<A>(
                    events,
                    hit.usage.clone(),
                    kind,
                    request_ctx,
                    plugins,
                    primary,
                )
                .await?,
            ));
        }
        // Entry exists but the streaming request can't replay it
        // (non-stream-captured + adapter has no replay hook). Caller
        // falls through to a real upstream call.
        return Ok(None);
    }
    Ok(Some(
        cache_hit_response::<A>(hit, kind, request_ctx, plugins, primary, output_rules).await?,
    ))
}

/// Stamp `x-llmrails-cache` (and, for semantic hits, the
/// `x-llmrails-cache-similarity` companion) on a hit response.
/// Factored out so the body + stream paths render identical headers.
fn stamp_cache_hit_headers(headers: &mut http::HeaderMap, kind: CacheHitKind) {
    match kind {
        CacheHitKind::Exact => {
            headers.insert("x-llmrails-cache", http::HeaderValue::from_static("hit"));
        }
        CacheHitKind::Semantic { similarity } => {
            headers.insert(
                "x-llmrails-cache",
                http::HeaderValue::from_static("semantic"),
            );
            // 4 sig-figs covers operator threshold-tuning precision
            // without flooding the header with noise. `from_str`
            // could fail on weird f32 values (NaN renders as "NaN"
            // which is valid for HeaderValue); we still guard.
            let rendered = format!("{:.4}", similarity);
            if let Ok(v) = http::HeaderValue::from_str(&rendered) {
                headers.insert("x-llmrails-cache-similarity", v);
            }
        }
    }
}

/// Per-request semantic-cache attempt: resolve the embed provider,
/// compute (or reuse-cached) the canonical-text embedding, scan the
/// per-route `SemanticIndex`, and — on a match above threshold AND
/// not in shadow mode — try to serve the matched cache key.
///
/// Returns:
/// * `Ok(Some(response))` — semantic hit served (the matched key
///   resolved to a valid `CachedResponse`).
/// * `Ok(None)` — no hit (any of: semantic disabled / no canonical
///   text / no embed provider configured / index miss / threshold
///   below cut / shadow mode / matched key no longer present in
///   exact cache). Caller proceeds to upstream.
/// * `Err(...)` — upstream-style failure propagated from
///   `serve_cache_hit_if_present`.
///
/// `semantic_attempt` is mutated to carry the computed embedding
/// (when one was produced) for the store path. Even on a clean miss
/// the embedding is preserved so the upstream-fetch path can append
/// `(embedding, cache_key)` to the route's index after storing the
/// response.
#[allow(clippy::too_many_arguments)]
async fn try_semantic_serve<A: FormatHandlerAdapter>(
    state: &AppState,
    resolved: &crate::config::entities::RouteResolution,
    canonical_text: Option<&str>,
    principal_key_id: Option<&str>,
    semantic_attempt: &mut crate::cache::SemanticAttempt,
    streaming: bool,
    primary: Option<&ResourceEntry<Model>>,
    request_ctx: &mut RequestContext,
    plugins: &crate::proxy::PluginRegistry,
    output_rules: &[guardrails::BuiltRule],
) -> Result<Option<Response>, A::Error> {
    // Five gates must pass before we'd pay an embed call. Any of
    // them missing -> clean miss + record `disabled` metric.
    let Some(route) = resolved.route.as_ref() else {
        return Ok(None);
    };
    let Some(cache_cfg) = route.cache.as_ref() else {
        return Ok(None);
    };
    let Some(semantic_cfg) = cache_cfg.semantic.as_ref().filter(|s| s.enabled) else {
        return Ok(None);
    };
    let Some(registry) = state.semantic() else {
        return Ok(None);
    };
    let Some(canonical) = canonical_text.filter(|s| !s.is_empty()) else {
        // Adapter said "skip semantic for this request" (e.g. tools
        // present, image-only). Don't emit a metric — the trait
        // already represented this as a per-request opt-out.
        return Ok(None);
    };

    // Resolve embed provider entry. The route's `embedding_provider`
    // is a name/id lookup against the shared resource registry.
    let providers = state.resources().providers.list();
    let Some(provider_entry) = providers
        .values()
        .find(|p| {
            p.id == semantic_cfg.embedding_provider || p.name == semantic_cfg.embedding_provider
        })
        .cloned()
    else {
        log::warn!(
            "semantic cache: route '{}' references unknown embedding_provider '{}'; \
             falling open",
            route.name,
            semantic_cfg.embedding_provider,
        );
        crate::utils::metrics::record_cache_semantic_lookup(
            crate::cache::semantic_handler::RESULT_DISABLED,
        );
        return Ok(None);
    };
    let gateway = state.gateway();
    let Ok(embed_instance) =
        crate::proxy::provider::create_provider_instance(gateway.as_ref(), &provider_entry)
    else {
        crate::utils::metrics::record_cache_semantic_lookup(
            crate::cache::semantic_handler::RESULT_DISABLED,
        );
        return Ok(None);
    };

    let index = registry.get_or_create(&route.name, semantic_cfg.max_index_size as usize);
    *semantic_attempt = crate::cache::try_semantic_lookup(
        gateway.as_ref(),
        &embed_instance,
        &semantic_cfg.embedding_provider,
        semantic_cfg,
        &index,
        registry.embed_cache(),
        canonical,
        principal_key_id,
    )
    .await;

    // Shadow mode: never serve, even on a confirmed match. Metrics
    // already recorded inside `try_semantic_lookup`.
    if semantic_cfg.shadow {
        return Ok(None);
    }
    let Some(matched) = semantic_attempt.matched.as_ref() else {
        return Ok(None);
    };

    // Try to serve the matched cache key. If the entry was evicted
    // between the index scan and now (rare but possible under high
    // eviction churn), fall through to upstream as a clean miss.
    serve_cache_hit_if_present::<A>(
        state.cache(),
        &matched.cache_key,
        CacheHitKind::Semantic {
            similarity: matched.similarity,
        },
        streaming,
        primary,
        request_ctx,
        plugins,
        output_rules,
    )
    .await
}

async fn cache_hit_stream_response<A: FormatHandlerAdapter>(
    events: Vec<SseEvent>,
    usage: Usage,
    kind: CacheHitKind,
    request_ctx: &mut RequestContext,
    plugins: &crate::proxy::PluginRegistry,
    primary: &ResourceEntry<Model>,
) -> Result<Response, A::Error> {
    prepare_attempt_context(request_ctx, primary).await;
    plugins.post_upstream(request_ctx, &usage, true).await;

    let stream = futures::stream::iter(events.into_iter().map(Ok::<SseEvent, Infallible>));
    let mut response = Sse::new(stream).into_response();
    stamp_cache_hit_headers(response.headers_mut(), kind);
    plugins
        .inject_response_headers(request_ctx, response.headers_mut())
        .await;
    Ok(response)
}

/// Build the synthetic 200 response for a cache hit and run the
/// observability post_upstream pipeline so spend / events / metrics
/// see the served request just like any other.
async fn cache_hit_response<A: FormatHandlerAdapter>(
    hit: CachedResponse,
    kind: CacheHitKind,
    request_ctx: &mut RequestContext,
    plugins: &crate::proxy::PluginRegistry,
    primary: &ResourceEntry<Model>,
    output_rules: &[guardrails::BuiltRule],
) -> Result<Response, A::Error> {
    // Use the primary attempt as the "served" model — fallbacks
    // never happen for a cache hit, so this is accurate.
    prepare_attempt_context(request_ctx, primary).await;

    // Re-validate the cached body against current output guardrails
    // so an operator can tighten policy without invalidating caches.
    if let Some(reason) = run_output_guardrails(&hit.body, output_rules).await {
        return Err(PluginRejection::Guardrail(reason).into());
    }

    plugins.post_upstream(request_ctx, &hit.usage, false).await;

    let mut response = Json(hit.body).into_response();
    stamp_cache_hit_headers(response.headers_mut(), kind);
    plugins
        .inject_response_headers(request_ctx, response.headers_mut())
        .await;
    Ok(response)
}

/// Same as [`capture_request_body_if_sampled`] but for the
/// successful response payload. Currently only called from the
/// non-streaming path; streaming response capture requires a
/// per-adapter assembler hook and lands in a follow-up.
async fn capture_response_body_if_sampled<T: Serialize>(ctx: &mut RequestContext, response: &T) {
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

async fn handle_regular_response<A>(
    response: AdapterResponse<A>,
    usage: Usage,
    request_ctx: &mut RequestContext,
    plugins: &crate::proxy::PluginRegistry,
) -> Result<Response, A::Error>
where
    A: FormatHandlerAdapter,
{
    // Capture response BEFORE the post_upstream call so observability
    // sees the body when it stamps the Event.
    capture_response_body_if_sampled(request_ctx, &response).await;

    plugins.post_upstream(request_ctx, &usage, false).await;

    let mut response = Json(response).into_response();
    plugins
        .inject_response_headers(request_ctx, response.headers_mut())
        .await;
    inject_redaction_header(request_ctx, response.headers_mut()).await;

    Ok(response)
}

fn spawn_stream_usage_observer(
    request_ctx: RequestContext,
    plugins: crate::proxy::PluginRegistry,
    usage_rx: oneshot::Receiver<Usage>,
) {
    tokio::spawn(async move {
        let mut request_ctx = request_ctx;

        match usage_rx.await {
            Ok(usage) => {
                plugins.post_upstream(&mut request_ctx, &usage, true).await;
            }
            Err(err) => {
                error!("Failed to receive streaming usage from gateway: {}", err);
            }
        }
    });
}

async fn finalize_stream_usage(
    request_ctx: &mut RequestContext,
    plugins: &crate::proxy::PluginRegistry,
    usage_rx: &mut Option<oneshot::Receiver<Usage>>,
    span: &Span,
    output_message_properties: Vec<(String, String)>,
    assembled_text: Option<String>,
) {
    span.add_properties(|| output_message_properties);

    // Stash assembled response text for the LLM-logs viewer when
    // capture is enabled. Truncation honours the sampling config.
    if let Some(text) = assembled_text {
        let (sampled, capture) = {
            let ext = request_ctx.extensions().await;
            let s = ext.get::<LogSampleFlag>().is_some_and(|s| s.0);
            let c = ext.get::<LogCaptureConfig>().copied().unwrap_or_default();
            (s, c)
        };
        if sampled {
            request_ctx
                .extensions_mut()
                .await
                .insert(CapturedResponseBody(capture.truncate_body(text)));
        }
    }

    if let Some(mut usage_rx) = usage_rx.take() {
        match usage_rx.try_recv() {
            Ok(usage) => {
                plugins.post_upstream(request_ctx, &usage, true).await;
                span.add_properties(|| usage_span_properties(&usage));
            }
            Err(TryRecvError::Empty) => {
                spawn_stream_usage_observer(request_ctx.clone(), plugins.clone(), usage_rx);
            }
            Err(TryRecvError::Closed) => {
                error!("Failed to receive streaming usage from gateway: channel closed");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_stream_response<A>(
    stream: ChatResponseStream<AdapterFormat<A>>,
    usage_rx: oneshot::Receiver<Usage>,
    request_ctx: &mut RequestContext,
    span: Span,
    plugins: &crate::proxy::PluginRegistry,
    telemetry_policy: TelemetryPolicy,
    cache_spec: Option<StreamCacheSpec>,
    gating: Option<StreamGating>,
) -> Result<Response, A::Error>
where
    A: FormatHandlerAdapter,
{
    use futures::stream::StreamExt;

    let stream_request_ctx = request_ctx.clone();
    let stream_plugins = plugins.clone();
    let model_name_for_ttbt = {
        let ext = stream_request_ctx.extensions().await;
        ext.get::<crate::proxy::plugin::RequestModel>()
            .map(|m| m.0.clone())
            .unwrap_or_else(|| "unknown".to_string())
    };
    let sse_stream = futures::stream::unfold(
        (
            stream,
            span,
            stream_request_ctx,
            stream_plugins,
            false,
            false,
            Some(usage_rx),
            AdapterCollector::<A>::default(),
            false,
            None::<std::time::Instant>,
            model_name_for_ttbt,
            cache_spec,
            Vec::<crate::cache::CachedSseFrame>::new(),
            gating,
        ),
        move |(
            mut stream,
            span,
            mut request_ctx,
            plugins,
            should_terminate,
            saw_item,
            mut usage_rx,
            mut output_collector,
            mut first_output_arrived,
            mut last_chunk_at,
            model_name,
            cache_spec,
            mut captured_frames,
            mut gating,
        )| async move {
            if should_terminate {
                drop(span);
                return None;
            }

            match stream.next().await {
                Some(Ok(chunk)) => {
                    A::record_stream_item(&mut output_collector, &chunk);

                    let now_starts_output = !first_output_arrived && A::starts_output(&chunk);
                    if now_starts_output {
                        first_output_arrived = true;
                        plugins.on_first_token(&mut request_ctx).await;
                        span.add_event(
                            TraceEvent::new("first token arrived")
                                .with_property(|| ("kind", "first_token_arrived")),
                        );
                    }

                    // Inter-token (time-to-between-tokens) histogram.
                    // Sampled only on chunks that actually carry output
                    // tokens — control frames (role / start-of-message)
                    // are noise for this measurement.
                    let now = std::time::Instant::now();
                    if A::starts_output(&chunk)
                        && let Some(prev) = last_chunk_at
                    {
                        let gap_ms = now.duration_since(prev).as_millis() as f64;
                        metrics::histogram!(
                            crate::utils::metrics::LLM_INTER_TOKEN_LATENCY_KEY,
                            "model" => model_name.clone(),
                        )
                        .record(gap_ms);
                    }
                    if A::starts_output(&chunk) {
                        last_chunk_at = Some(now);
                    }

                    A::apply_chunk_span_properties(&span, &chunk, !saw_item);

                    // Capture the frame for cache write at EOS. Only
                    // bother when a cache spec is active — saves the
                    // allocation on uncached routes (the common case
                    // today).
                    if cache_spec.is_some() {
                        let data =
                            <AdapterFormat<A> as ChatFormat>::serialize_chunk_payload(&chunk);
                        let event = <AdapterFormat<A> as ChatFormat>::sse_event_type(&chunk)
                            .map(|e| e.to_string());
                        captured_frames.push(crate::cache::CachedSseFrame { data, event });
                    }

                    // Streaming-aware output gating (3.B.3 Phase 2B).
                    // Push this chunk's text into the sliding window
                    // and scan; if a rule fires, terminate the
                    // stream with the adapter's
                    // `guardrail_intercept_event`. Adapters that
                    // haven't wired `chunk_text` see `None` here and
                    // skip the dispatch entirely.
                    if let Some(g) = gating.as_mut()
                        && let Some(chunk_text) = A::chunk_text(&chunk)
                    {
                        g.window.push_chunk(&chunk_text);
                        if let Some(outcome) = g.window.scan(&g.rules).await {
                            span.add_property(|| ("error.type", "guardrail_block"));
                            let intercept = A::guardrail_intercept_event(&outcome.reason);
                            finalize_stream_usage(
                                &mut request_ctx,
                                &plugins,
                                &mut usage_rx,
                                &span,
                                A::output_message_span_properties(
                                    &output_collector,
                                    telemetry_policy,
                                ),
                                A::assembled_response_text(&output_collector),
                            )
                            .await;
                            metrics::counter!(
                                "llmrails_guardrail_stream_intercepts_total",
                                "code" => outcome.code.clone().unwrap_or_else(|| "guardrail_violation".to_string()),
                            )
                            .increment(1);
                            if let Some(event) = intercept {
                                return Some((
                                    Ok::<SseEvent, Infallible>(event),
                                    (
                                        stream,
                                        span,
                                        request_ctx,
                                        plugins,
                                        true,
                                        true,
                                        usage_rx,
                                        output_collector,
                                        first_output_arrived,
                                        last_chunk_at,
                                        model_name,
                                        cache_spec,
                                        captured_frames,
                                        gating,
                                    ),
                                ));
                            }
                            drop(span);
                            return None;
                        }
                    }

                    Some((
                        Ok::<SseEvent, Infallible>(A::serialize_stream_item(&chunk)),
                        (
                            stream,
                            span,
                            request_ctx,
                            plugins,
                            false,
                            true,
                            usage_rx,
                            output_collector,
                            first_output_arrived,
                            last_chunk_at,
                            model_name,
                            cache_spec,
                            captured_frames,
                            gating,
                        ),
                    ))
                }
                Some(Err(err)) => {
                    error!("Gateway stream error: {}", err);
                    span.add_property(|| ("error.type", "stream_error"));
                    let class = err.error_class();
                    let http_status = if let GatewayError::Provider { status, .. } = &err {
                        Some(status.as_u16())
                    } else {
                        None
                    };
                    plugins.on_error(&mut request_ctx, class, http_status).await;
                    finalize_stream_usage(
                        &mut request_ctx,
                        &plugins,
                        &mut usage_rx,
                        &span,
                        A::output_message_span_properties(&output_collector, telemetry_policy),
                        A::assembled_response_text(&output_collector),
                    )
                    .await;

                    if let Some(event) = A::stream_error_event(&err) {
                        Some((
                            Ok(event),
                            (
                                stream,
                                span,
                                request_ctx,
                                plugins,
                                true,
                                saw_item,
                                usage_rx,
                                output_collector,
                                first_output_arrived,
                                last_chunk_at,
                                model_name,
                                cache_spec,
                                captured_frames,
                                gating,
                            ),
                        ))
                    } else {
                        drop(span);
                        None
                    }
                }
                None => {
                    finalize_stream_usage(
                        &mut request_ctx,
                        &plugins,
                        &mut usage_rx,
                        &span,
                        A::output_message_span_properties(&output_collector, telemetry_policy),
                        A::assembled_response_text(&output_collector),
                    )
                    .await;

                    // Clean stream EOS — write the captured frames to
                    // cache so subsequent identical streaming requests
                    // can be served as cached replay. Mid-stream errors
                    // hit `Some(Err(...))` instead, so we never cache a
                    // partial stream.
                    //
                    // Usage on the cache entry is `default()`: the
                    // captured chunks themselves carry usage values
                    // (Anthropic in `message_delta`, OpenAI in the
                    // final chunk's `usage` field). Replayed clients
                    // see the wire-level usage; the cache-entry field
                    // is reserved for non-stream entries where there's
                    // no in-band carrier.
                    if let Some(spec) = cache_spec.as_ref()
                        && !captured_frames.is_empty()
                    {
                        let state = request_ctx.app_state();
                        state
                            .cache()
                            .store(
                                spec.key.clone(),
                                crate::cache::CachedResponse {
                                    body: serde_json::Value::Null,
                                    usage: Usage::default(),
                                    stored_at: std::time::Instant::now(),
                                    ttl: spec.ttl,
                                    source_id: spec.source_id.clone(),
                                    stream_frames: Some(std::mem::take(&mut captured_frames)),
                                    bytes_body: None,
                                },
                            )
                            .await;
                        // Mirror the non-streaming store: when the
                        // lookup-side embedding succeeded AND the
                        // route's semantic config is active, append
                        // the new entry to the per-route index so
                        // future paraphrase queries can match.
                        if let Some(s) = spec.semantic.as_ref() {
                            let attempt = crate::cache::SemanticAttempt {
                                embedding: Some(s.embedding.clone()),
                                matched: None,
                                top_score: None,
                            };
                            crate::cache::record_semantic_store(
                                &s.registry,
                                &s.route_id,
                                &s.cfg,
                                spec.key.clone(),
                                &attempt,
                                s.principal_key_id.clone(),
                            );
                        }
                    }

                    if let Some(event) = A::end_of_stream_event(saw_item) {
                        Some((
                            Ok(event),
                            (
                                stream,
                                span,
                                request_ctx,
                                plugins,
                                true,
                                saw_item,
                                usage_rx,
                                output_collector,
                                first_output_arrived,
                                last_chunk_at,
                                model_name,
                                cache_spec,
                                captured_frames,
                                gating,
                            ),
                        ))
                    } else {
                        drop(span);
                        None
                    }
                }
            }
        },
    );

    let mut response = Sse::new(sse_stream).into_response();
    plugins
        .inject_response_headers(request_ctx, response.headers_mut())
        .await;
    Ok(response)
}

/// In-gateway MCP tool execution loop. If the upstream returned a
/// response with `tool_calls`, dispatch them through the MCP manager,
/// append the results to the request, and call the upstream again.
/// Bounded by [`MAX_TOOL_ITERATIONS`] so a misbehaving model can't
/// pin the request.
///
/// Reuses the SAME provider instance across iterations — switching
/// model mid-conversation breaks tool-call ↔ tool-result correlation
/// on most providers and confuses the model's context.
///
/// Streaming responses are *not* tool-executed by this loop; M3c will
/// hook into the stream assembler to support that. For now, streamed
/// requests skip MCP execution entirely (tools are still injected
/// pre-upstream so the client can execute them locally).
async fn run_tool_loop<A>(
    state: &AppState,
    provider_instance: &ProviderInstance,
    timeout: Option<Duration>,
    request_data: &mut AdapterRequest<A>,
    initial_response: AdapterResponse<A>,
    initial_usage: Usage,
    resolved_tools: &[ResolvedTool],
) -> Result<(AdapterResponse<A>, Usage), A::Error>
where
    A: FormatHandlerAdapter,
{
    let mut current_response = initial_response;
    let mut accumulated_usage = initial_usage;

    if resolved_tools.is_empty() {
        return Ok((current_response, accumulated_usage));
    }

    for _iter in 0..MAX_TOOL_ITERATIONS {
        let pending = A::extract_and_record_tool_calls(request_data, &current_response);
        if pending.is_empty() {
            return Ok((current_response, accumulated_usage));
        }
        // Dispatch each tool call sequentially. Parallel dispatch is
        // a nice-to-have optimisation but introduces interleaving
        // bugs (e.g. one call's failure cancelling siblings) that
        // are easier to layer in once the sequential path is stable.
        let mut outcomes: Vec<ToolCallOutcome> = Vec::with_capacity(pending.len());
        for call in &pending {
            let owning_server = resolved_tools
                .iter()
                .find(|r| r.tool.name == call.name)
                .map(|r| r.server_id.clone());
            let (content, is_error) = match owning_server {
                Some(sid) => {
                    match state
                        .mcp()
                        .invoke_tool(&sid, &call.name, call.arguments.clone())
                        .await
                    {
                        Ok(res) => (tool_content_to_string(&res.content), res.is_error),
                        Err(err) => (format!("tool invocation failed: {err}"), true),
                    }
                }
                None => (
                    format!(
                        "tool '{}' is not available in the route's tool groups",
                        call.name
                    ),
                    true,
                ),
            };
            outcomes.push(ToolCallOutcome {
                call_id: call.id.clone(),
                content,
                is_error,
            });
        }
        A::append_tool_results(request_data, &outcomes);

        // Re-invoke the upstream. Reuses provider_instance so the
        // conversation lands on the same model that started the tool
        // dance.
        let span = Span::enter_with_local_parent(A::span_name());
        let gateway = state.gateway();
        let (next, _span) = (WithSpan {
            inner: maybe_timeout(
                timeout,
                gateway.chat::<AdapterFormat<A>>(request_data, provider_instance),
            ),
            span: Some(span),
        })
        .await;
        match next {
            Ok(Ok(ChatResponse::Complete { response, usage })) => {
                merge_usage(&mut accumulated_usage, &usage);
                current_response = response;
            }
            Ok(Ok(ChatResponse::Stream { .. })) => {
                // Upstream upgraded to streaming mid-conversation; we
                // don't support that yet (M3c). Return the
                // last-known-good response instead of erroring.
                return Ok((current_response, accumulated_usage));
            }
            Ok(Err(err)) => return Err(err.into()),
            Err(elapsed) => return Err(elapsed.into()),
        }
    }
    Ok((current_response, accumulated_usage))
}

/// Flatten an MCP `tools/call` result `content` payload into the
/// plain-text body OpenAI's tool message expects. MCP returns an
/// array of content blocks (`text`, `image`, `resource`); for M3b we
/// concatenate the text blocks and stub the rest. The model gets
/// enough to act on; future polish can structure the rendering.
pub(crate) fn tool_content_to_string(content: &serde_json::Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    if let Some(arr) = content.as_array() {
        let mut buf = String::new();
        for item in arr {
            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(text);
            }
        }
        if !buf.is_empty() {
            return buf;
        }
    }
    // Fallback: opaque JSON. The model can usually parse JSON.
    content.to_string()
}

/// Sum token counters so the request as a whole bills for every leg
/// of the tool loop. Spend + observability already use the aggregate.
pub(crate) fn merge_usage(acc: &mut Usage, leg: &Usage) {
    add_opt(&mut acc.input_tokens, leg.input_tokens);
    add_opt(&mut acc.output_tokens, leg.output_tokens);
    add_opt(&mut acc.total_tokens, leg.total_tokens);
    add_opt(
        &mut acc.cache_creation_input_tokens,
        leg.cache_creation_input_tokens,
    );
    add_opt(
        &mut acc.cache_read_input_tokens,
        leg.cache_read_input_tokens,
    );
}

fn add_opt(acc: &mut Option<u32>, leg: Option<u32>) {
    if let Some(v) = leg {
        *acc = Some(acc.unwrap_or(0) + v);
    }
}
