pub(crate) mod context;
mod handlers;
mod middlewares;
mod plugin;
pub(crate) mod provider;
mod utils;

pub use context::{PromptTokenEstimate, RequestContext, UpstreamCallElapsed};
pub use plugin::ratelimit_cluster;
pub use plugin::ratelimit_peek;
#[allow(unused_imports)]
pub use plugin::set_rate_limiter;
#[allow(unused_imports)]
pub use plugin::{
    AuthorizationError, CircuitBreakerPlugin, DEFAULT_PROBE_INTERVAL, PluginRegistry,
    PluginRejection, RateLimitError, default_registry_with_breaker, spawn_health_monitor,
};
#[cfg(feature = "distributed-ratelimit-dragonfly")]
#[allow(unused_imports)]
pub use plugin::{DragonflyRateLimiter, DragonflyRateLimiterConfig, dragonfly_config_from_env};
#[cfg(feature = "wasm-plugins")]
#[allow(unused_imports)]
pub use plugin::{
    ProxyRequestMeta, WasmPluginAdapter, default_registry_with_breaker_and_wasm, entity_to_spec,
    reconcile_wasm_plugins, spawn_wasm_bridge,
};

use std::sync::Arc;

use anyhow::Result;
use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware::{from_fn, from_fn_with_state},
    routing::{get, post},
};

use crate::{
    batches::{BatchRuntime, BatchStore},
    cache::{ResponseCache, SemanticRegistry, singleflight::Singleflight},
    config::{
        Config, ConfigProvider,
        entities::{ResourceRegistry, RuntimeStore},
    },
    events::EventBus,
    files::FileStore,
    gateway::Gateway,
    mcp::McpManager,
};

#[derive(Clone)]
pub struct AppState {
    #[allow(dead_code)]
    config: Arc<Config>,
    config_provider: Arc<dyn ConfigProvider>,
    resources: Arc<ResourceRegistry>,
    gateway: Arc<Gateway>,
    events: EventBus,
    plugins: PluginRegistry,
    cache: Arc<dyn ResponseCache>,
    singleflight: Arc<Singleflight>,
    mcp: Arc<McpManager>,
    runtime: Arc<RuntimeStore>,
    files: Arc<dyn FileStore>,
    batches: Option<Arc<BatchStore>>,
    batch_runtime: Option<Arc<BatchRuntime>>,
    // Wired in Phase 3 of Item 2 (handler integration). Phase 1
    // ships the infrastructure; the field stays plumbed-but-inert
    // until format_handler learns about it.
    #[allow(dead_code)]
    semantic: Option<Arc<SemanticRegistry>>,
    /// SSRF-hardened fetcher for `http(s)://` image URLs when the
    /// resolved provider can't fetch them server-side (Bedrock).
    /// `None` keeps the inline-step a pure no-op — behaviour
    /// identical to pre-Phase-2b releases.
    external_fetcher: Option<Arc<crate::multimodal::ExternalFetcher>>,
    /// Gemini Files API client + per-key upload cache (Phase 3b).
    /// `None` skips the oversized-file fallback path; existing
    /// TooLarge rejection stays the surface for callers.
    gemini_files_client: Option<Arc<crate::multimodal::GeminiFilesClient>>,
    gemini_files_cache: Option<Arc<crate::multimodal::GeminiFilesCache>>,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Arc<Config>,
        config_provider: Arc<dyn ConfigProvider>,
        resources: Arc<ResourceRegistry>,
        gateway: Arc<Gateway>,
        events: EventBus,
        plugins: PluginRegistry,
        cache: Arc<dyn ResponseCache>,
        singleflight: Arc<Singleflight>,
        mcp: Arc<McpManager>,
        runtime: Arc<RuntimeStore>,
        files: Arc<dyn FileStore>,
    ) -> Self {
        Self {
            config,
            config_provider,
            resources,
            gateway,
            events,
            plugins,
            cache,
            singleflight,
            mcp,
            runtime,
            files,
            batches: None,
            batch_runtime: None,
            semantic: None,
            external_fetcher: None,
            gemini_files_client: None,
            gemini_files_cache: None,
        }
    }

    /// Attach a SSRF-hardened external fetcher so the multimodal
    /// pre-dispatch step can inline `http(s)://` image URLs for
    /// providers that can't fetch them server-side. When absent the
    /// adapters leave external URLs untouched.
    pub fn with_external_fetcher(
        mut self,
        fetcher: Arc<crate::multimodal::ExternalFetcher>,
    ) -> Self {
        self.external_fetcher = Some(fetcher);
        self
    }

    pub fn external_fetcher(&self) -> Option<&Arc<crate::multimodal::ExternalFetcher>> {
        self.external_fetcher.as_ref()
    }

    /// Attach a [`crate::multimodal::GeminiFilesClient`] +
    /// [`crate::multimodal::GeminiFilesCache`] so the Phase 3b
    /// oversized-file fallback path is active. Both are required —
    /// absence of either disables the fallback (the adapter still
    /// errors with `TooLarge` for oversized references on
    /// `gemini-native`).
    pub fn with_gemini_files(
        mut self,
        client: Arc<crate::multimodal::GeminiFilesClient>,
        cache: Arc<crate::multimodal::GeminiFilesCache>,
    ) -> Self {
        self.gemini_files_client = Some(client);
        self.gemini_files_cache = Some(cache);
        self
    }

    pub fn gemini_files_client(&self) -> Option<&Arc<crate::multimodal::GeminiFilesClient>> {
        self.gemini_files_client.as_ref()
    }

    pub fn gemini_files_cache(&self) -> Option<&Arc<crate::multimodal::GeminiFilesCache>> {
        self.gemini_files_cache.as_ref()
    }

    /// Attach a [`BatchStore`] so the `/v1/batches` handlers mirror
    /// state locally. When absent the handlers stay pure passthroughs —
    /// behaviour identical to pre-Tier-4 releases.
    pub fn with_batches(mut self, store: Arc<BatchStore>) -> Self {
        self.batches = Some(store);
        self
    }

    /// Attach a [`BatchRuntime`] so the create handler hands new
    /// jobs to a supervised poller. Caller is expected to have
    /// already called `with_batches`; the runtime always operates
    /// on a `BatchStore`.
    pub fn with_batch_runtime(mut self, runtime: Arc<BatchRuntime>) -> Self {
        self.batch_runtime = Some(runtime);
        self
    }

    pub fn batches(&self) -> Option<&Arc<BatchStore>> {
        self.batches.as_ref()
    }

    pub fn batch_runtime(&self) -> Option<&Arc<BatchRuntime>> {
        self.batch_runtime.as_ref()
    }

    /// Attach a [`SemanticRegistry`] so opt-in routes can perform
    /// semantic-similarity lookups on cache miss. When absent the
    /// semantic step is skipped entirely — behaviour identical to
    /// pre-Item-2 releases. (Wired in Phase 3.)
    #[allow(dead_code)]
    pub fn with_semantic(mut self, registry: Arc<SemanticRegistry>) -> Self {
        self.semantic = Some(registry);
        self
    }

    #[allow(dead_code)]
    pub fn semantic(&self) -> Option<&Arc<SemanticRegistry>> {
        self.semantic.as_ref()
    }

    pub fn config_provider(&self) -> &Arc<dyn ConfigProvider> {
        &self.config_provider
    }

    pub fn files(&self) -> &Arc<dyn FileStore> {
        &self.files
    }

    pub fn resources(&self) -> Arc<ResourceRegistry> {
        self.resources.clone()
    }

    pub fn gateway(&self) -> Arc<Gateway> {
        self.gateway.clone()
    }

    pub fn events(&self) -> &EventBus {
        &self.events
    }

    pub fn plugins(&self) -> &PluginRegistry {
        &self.plugins
    }

    pub fn cache(&self) -> &Arc<dyn ResponseCache> {
        &self.cache
    }

    pub fn singleflight(&self) -> &Arc<Singleflight> {
        &self.singleflight
    }

    pub fn mcp(&self) -> &Arc<McpManager> {
        &self.mcp
    }

    pub fn runtime(&self) -> &Arc<RuntimeStore> {
        &self.runtime
    }
}

pub fn create_router(state: AppState) -> Result<Router> {
    let mut router = Router::new()
        .merge(Router::new().route("/v1/models", get(handlers::models::list_models)))
        .route(
            "/v1/chat/completions",
            post(
                handlers::format_handler::format_handler::<
                    handlers::chat_completions::ChatCompletionsAdapter,
                >,
            ),
        )
        .route(
            "/v1/messages",
            post(handlers::format_handler::format_handler::<handlers::messages::MessagesAdapter>)
                .layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/v1/responses",
            post(handlers::format_handler::format_handler::<handlers::responses::ResponsesAdapter>),
        )
        .route("/v1/embeddings", post(handlers::embeddings::embeddings))
        .route(
            "/v1/images/generations",
            post(handlers::images::image_generations),
        )
        // Image edits + variations: multipart in, image PNG ≤ 4 MB
        // per OpenAI, plus optional mask + text fields. 8 MB body
        // limit gives headroom for both the image and the mask.
        .route(
            "/v1/images/edits",
            post(handlers::images::image_edits).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/v1/images/variations",
            post(handlers::images::image_variations).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        // Audio endpoints. OpenAI caps audio uploads at 25 MB on
        // Whisper / gpt-4o-transcribe — match that ceiling so we
        // bounce oversize requests at the gateway instead of letting
        // them traverse the upstream connection only to fail.
        .route(
            "/v1/audio/transcriptions",
            post(handlers::audio::transcriptions).layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route(
            "/v1/audio/translations",
            post(handlers::audio::translations).layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route("/v1/audio/speech", post(handlers::audio::speech))
        // Files API — multipart upload allowed up to 512 MB, matching
        // OpenAI's per-file ceiling. Other routes (list / get /
        // delete / content) inherit the smaller default body limit
        // because they don't carry uploads.
        .route(
            "/v1/files",
            post(handlers::files::upload)
                .layer(DefaultBodyLimit::max(512 * 1024 * 1024))
                .get(handlers::files::list),
        )
        .route(
            "/v1/files/{id}",
            get(handlers::files::get).delete(handlers::files::delete),
        )
        .route("/v1/files/{id}/content", get(handlers::files::content))
        // Batches passthrough — forwards to the first openai-typed
        // provider (override with `x-llmrails-provider` header).
        .route(
            "/v1/batches",
            post(handlers::batches::create).get(handlers::batches::list),
        )
        .route("/v1/batches/{id}", get(handlers::batches::get))
        .route("/v1/batches/{id}/cancel", post(handlers::batches::cancel))
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
        .layer(from_fn_with_state(state.clone(), middlewares::auth))
        .layer(from_fn(middlewares::trace));

    // Health probe routes — added AFTER the auth + trace layers so
    // they bypass both. Probes run at high frequency from kubelet and
    // carry no credentials; tracing them would only add per-second
    // span noise, and auth-checking them would deadlock readiness
    // during a startup window where the auth-config provider is still
    // booting.
    router = router
        .route("/healthz", get(handlers::health::healthz))
        .route("/readyz", get(handlers::health::readyz));

    let cors = &state.config.server.proxy.cors;
    if cors.enabled {
        router = router.layer(cors.to_cors_layer()?)
    };

    Ok(router.with_state(state))
}
