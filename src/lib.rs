mod admin;
pub mod audit;
pub mod batches;
pub mod cache;
pub mod config;
pub mod events;
pub mod files;
pub mod guardrails;
pub mod mcp;
pub mod multimodal;
pub mod prompts;
mod proxy;
pub mod spend;
pub mod utils;
pub mod webhooks;

pub mod gateway {
    pub use llmrails_core::*;
}

use std::{fmt::Debug, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow};
use axum::Router;
use clap::Parser;
use log::{error, info, warn};
use tokio::{select, sync::oneshot};

use crate::utils::observability::init_observability;

/// Git hash of the llmrails core at build time.
pub const GIT_HASH: &str = env!("VERGEN_GIT_SHA");

fn long_version() -> &'static str {
    concat!(env!("CARGO_PKG_VERSION"), " (", env!("VERGEN_GIT_SHA"), ")",)
}

/// Command-line arguments for the llmrails core binary.
#[derive(Parser, Debug)]
#[command(version = env!("CARGO_PKG_VERSION"), long_version = long_version())]
pub struct Args {
    /// Path to the configuration file
    #[arg(short, long)]
    pub config: Option<String>,
}

/// Run the full llmrails gateway with the given config file path.
///
/// Initialises observability, loads config, starts proxy and admin servers,
/// and blocks until a signal is received or a server error occurs.
pub async fn run(config_file: Option<String>) -> Result<()> {
    let (ob_shutdown_signal, ob_shutdown_task) =
        init_observability().context("failed to initialize observability")?;

    let config = match config::load(config_file).context("failed to load configuration") {
        Ok(c) => Arc::new(c),
        Err(e) => {
            let _ = ob_shutdown_signal.send(());
            let _ = ob_shutdown_task.await;
            return Err(e);
        }
    };
    run_with_config(config, ob_shutdown_signal, ob_shutdown_task).await
}

/// Run the full llmrails gateway with a pre-built [`config::Config`].
///
/// This variant is intended for embedders that need to modify the configuration
/// (e.g. override etcd hosts from environment variables) before starting the
/// gateway.  Observability must already be initialised by the caller.
pub async fn run_with_config(
    config: Arc<config::Config>,
    ob_shutdown_signal: oneshot::Sender<()>,
    ob_shutdown_task: tokio::task::JoinHandle<()>,
) -> Result<()> {
    let config_provider = config::create_provider(&config)
        .await
        .context("failed to create config provider")?;
    run_with_provider(
        config,
        config_provider,
        ob_shutdown_signal,
        ob_shutdown_task,
    )
    .await
}

/// Run the full llmrails gateway with an already-constructed [`config::ConfigProvider`].
///
/// This variant is intended for embedders that need to supply a custom config
/// provider.  Observability must already be initialised by the caller.
pub async fn run_with_provider(
    config: Arc<config::Config>,
    config_provider: Arc<dyn config::ConfigProvider>,
    ob_shutdown_signal: oneshot::Sender<()>,
    ob_shutdown_task: tokio::task::JoinHandle<()>,
) -> Result<()> {
    let resources =
        Arc::new(config::entities::ResourceRegistry::new(config_provider.clone()).await);

    // Hot-reloadable runtime settings (logging caps, sample rate,
    // webhook retry policy, health probe cadence). Boot-loaded from
    // etcd; watch task updates the ArcSwap snapshot on edits.
    let runtime_store =
        Arc::new(config::entities::RuntimeStore::new(config_provider.clone()).await);

    // Cluster-shared rate-limit storage. When the feature is on AND
    // an URL is configured, every pod talks to the same DragonflyDB
    // (or Redis) instance and enforces the full quota globally.
    // Otherwise the gateway falls back to per-pod in-memory storage
    // sliced by `ceil(limit / pods)`.
    #[cfg(feature = "distributed-ratelimit-dragonfly")]
    if let Some(df_cfg) = proxy::dragonfly_config_from_env() {
        match proxy::DragonflyRateLimiter::connect(df_cfg).await {
            Ok(limiter) => {
                if proxy::set_rate_limiter(std::sync::Arc::new(limiter)).is_err() {
                    log::warn!(
                        "DragonflyDB rate limiter was already installed; keeping the first instance"
                    );
                } else {
                    log::info!("DragonflyDB rate limiter installed as the cluster-shared backend");
                }
            }
            Err(err) => {
                log::error!(
                    "DragonflyDB rate limiter unavailable ({err:#}); falling back to in-process MemoryStorage"
                );
            }
        }
    }

    // Distributed pod registry: only starts when explicitly enabled
    // in config. Single-node deployments skip this entirely so the
    // slice helper stays a hot-path no-op.
    let mut cluster_pod_id: Option<String> = None;
    if config.deployment.cluster.enabled {
        match proxy::ratelimit_cluster::ClusterRegistry::start(config_provider.clone()).await {
            Ok(registry) => {
                log::info!(
                    "llmrails cluster pod registry online; pod_id={}",
                    registry.pod_id()
                );
                cluster_pod_id = Some(registry.pod_id().to_string());
                proxy::ratelimit_cluster::set_global(registry);
            }
            Err(err) => {
                log::warn!(
                    "llmrails cluster mode requested but etcd registration failed: {err}; falling back to single-node ratelimit"
                );
            }
        }
    }

    let gateway = Arc::new(
        gateway::Gateway::new(
            gateway::providers::default_provider_registry()
                .context("failed to build default gateway provider registry")?,
        )
        .with_session_store(Arc::new(gateway::session::InMemorySessionStore::default())),
    );

    // Event delivery: in-memory ring buffer for the admin /logs
    // endpoint plus structured-log fan-out so operators can still
    // grep llmrails::events in the gateway log. When the
    // `persistent-events-postgres` feature is on and
    // `LLMRAILS_EVENTS_POSTGRES_URL` is set, a Postgres sink is also
    // attached for durable retention.
    let capture = events::LogCaptureConfig::from_env();
    let ring_sink = Arc::new(events::RingSink::with_runtime(runtime_store.clone()));
    #[allow(unused_mut)]
    let mut sinks: Vec<Arc<dyn events::EventSink>> = vec![
        ring_sink.clone() as Arc<dyn events::EventSink>,
        Arc::new(events::LogSink),
    ];

    #[cfg(feature = "persistent-events-postgres")]
    let _pg_sink_handle = if let Some(pg_cfg) =
        events::postgres_sink::PostgresSinkConfig::from_env()
    {
        match events::postgres_sink::PostgresEventSink::spawn(pg_cfg).await {
            Ok((pg_sink, handle)) => {
                sinks.push(Arc::new(pg_sink) as Arc<dyn events::EventSink>);
                Some(handle)
            }
            Err(err) => {
                log::error!(
                    "Postgres event sink failed to start ({err:#}); continuing without persistent storage"
                );
                None
            }
        }
    } else {
        log::info!("Postgres event sink disabled (set LLMRAILS_EVENTS_POSTGRES_URL to enable)");
        None
    };

    let composite_sink: Arc<dyn events::EventSink> = Arc::new(events::TeeSink::new(sinks));

    // Local crash-durable outbox in front of the sink fan-out. The
    // operator opts in by setting LLMRAILS_OUTBOX_PATH to a writable
    // file location (a PVC mount in k8s). When unset the bus falls
    // back to the original non-durable path — behaviour identical to
    // pre-0.2.2 releases.
    let event_bus = match std::env::var("LLMRAILS_OUTBOX_PATH") {
        Ok(path) if !path.is_empty() => match events::outbox::Outbox::open(&path) {
            Ok(outbox) => {
                match events::EventBus::replay_pending(&outbox, &*composite_sink).await {
                    Ok(0) => log::info!("event outbox online at {path}; no pending rows"),
                    Ok(n) => log::info!(
                        "event outbox online at {path}; replayed {n} events from prior run"
                    ),
                    Err(err) => log::warn!(
                        "event outbox replay at {path} failed: {err:#}; continuing — pending rows will retry next boot"
                    ),
                }
                events::EventBus::with_outbox(composite_sink, 16_384, outbox).0
            }
            Err(err) => {
                log::error!(
                    "failed to open event outbox at {path}: {err:#}; falling back to non-durable bus"
                );
                events::EventBus::new(composite_sink)
            }
        },
        _ => {
            log::info!(
                "event outbox disabled (set LLMRAILS_OUTBOX_PATH=/var/lib/llmrails/outbox.sqlite to enable crash-durable event delivery)"
            );
            events::EventBus::new(composite_sink)
        }
    };
    let spend = Arc::new(spend::SpendAggregator::new());

    // Cluster spend sync — only starts in cluster mode when the pod
    // registry came up cleanly. Single-node + etcd-down both leave
    // the aggregator running in pure local mode.
    if let Some(pid) = cluster_pod_id.as_ref() {
        spend::cluster::start(config_provider.clone(), spend.clone(), pid.clone());
        log::info!("llmrails cluster spend sync online; pod_id={pid}");
    }
    let response_cache: Arc<dyn cache::ResponseCache> = Arc::new(cache::InMemoryCache::new());
    let cache_singleflight = Arc::new(cache::singleflight::Singleflight::new());
    let audit_sink: Arc<dyn audit::AuditSink> =
        Arc::new(audit::AuditRing::with_runtime(runtime_store.clone()));

    // MCP telemetry pipeline: dispatch tool-invocation events on a
    // dedicated bus so they share back-pressure (channel-bounded,
    // drop-counter on a metric) instead of contending with the chat
    // EventBus. Only sink right now is the in-memory activity ring
    // that backs the admin Activity page; future audit/webhook sinks
    // attach via TeeSink without touching producers.
    let mcp_activity_ring = std::sync::Arc::new(mcp::McpActivityRing::new());
    let mcp_events = mcp::McpEventBus::new(mcp_activity_ring.clone());

    // MCP connection manager: opens one client per enabled MCP
    // server and runs a periodic tool-list probe. Discovery only in
    // M1; tool invocation is wired in M3.
    let mcp_manager = mcp::McpManager::new(
        resources.clone(),
        mcp_events.clone(),
        mcp_activity_ring.clone(),
    );
    mcp_manager.spawn();
    let (webhook_dispatcher, _webhook_handle) =
        webhooks::WebhookDispatcher::spawn(resources.clone(), Some(runtime_store.clone()));

    #[cfg(feature = "wasm-plugins")]
    let wasm_pipeline = std::sync::Arc::new(
        llmrails_plugin_wasm::PluginPipeline::new(Default::default())
            .context("init wasm plugin pipeline")?,
    );

    #[cfg(feature = "wasm-plugins")]
    let _wasm_bridge_handle = proxy::spawn_wasm_bridge(wasm_pipeline.clone(), resources.clone())
        .await
        .context("spawn wasm plugin bridge")?;

    #[cfg(feature = "wasm-plugins")]
    let (plugins, breaker) = proxy::default_registry_with_breaker_and_wasm(
        spend.clone(),
        capture,
        webhook_dispatcher.clone(),
        runtime_store.clone(),
        wasm_pipeline.clone(),
    );

    #[cfg(not(feature = "wasm-plugins"))]
    let (plugins, breaker) = proxy::default_registry_with_breaker(
        spend.clone(),
        capture,
        webhook_dispatcher.clone(),
        runtime_store.clone(),
    );

    // Background probe loop: every provider gets a periodic /models
    // ping that feeds into the breaker's provider-level gate.
    let _health_handle = proxy::spawn_health_monitor(
        resources.clone(),
        breaker.clone(),
        webhook_dispatcher.clone(),
        proxy::DEFAULT_PROBE_INTERVAL,
        Some(runtime_store.clone()),
    );

    // Files-API backend. Operators opt in via the
    // `LLMRAILS_FILES_ROOT` env var; when unset the gateway exposes
    // the /v1/files routes but every operation returns 501, so the
    // surface is discoverable but inert. Switching backends later
    // (S3, GCS) is a one-line swap in this block.
    let files_store: std::sync::Arc<dyn files::FileStore> = build_files_store().await;

    // Cross-provider batch runtime — Tier 4 Phase 1. Off by default;
    // operator opts in by setting LLMRAILS_BATCH_PATH to a writable
    // SQLite file (a PVC mount in k8s). When unset the /v1/batches
    // handlers stay in the pre-Tier-4 stateless-passthrough mode.
    let batch_store: Option<std::sync::Arc<batches::BatchStore>> = match std::env::var(
        "LLMRAILS_BATCH_PATH",
    ) {
        Ok(path) if !path.is_empty() => match batches::BatchStore::open(&path) {
            Ok(store) => {
                log::info!(
                    "batch runtime online at {path}; state-mirroring enabled for /v1/batches"
                );
                Some(std::sync::Arc::new(store))
            }
            Err(err) => {
                log::error!(
                    "failed to open batch store at {path}: {err:#}; falling back to stateless passthrough"
                );
                None
            }
        },
        _ => {
            log::info!(
                "batch runtime disabled (set LLMRAILS_BATCH_PATH=/var/lib/llmrails/batches.sqlite to enable crash-durable batch state)"
            );
            None
        }
    };

    let mut app_state = proxy::AppState::new(
        config.clone(),
        config_provider.clone(),
        resources.clone(),
        gateway.clone(),
        event_bus,
        plugins,
        response_cache.clone(),
        cache_singleflight,
        mcp_manager.clone(),
        runtime_store.clone(),
        files_store,
    );
    if let Some(bs) = batch_store.clone() {
        app_state = app_state.with_batches(bs.clone());
        // Construct the supervised poller and replay any rows
        // belonging to a prior process incarnation before accepting
        // new traffic — same shape as EventBus::replay_pending.
        let factory = std::sync::Arc::new(batches::ProviderRegistryFactory::new(
            gateway.clone(),
            resources.clone(),
        ));
        let batch_runtime = std::sync::Arc::new(batches::BatchRuntime::with_file_store(
            bs,
            factory,
            // Materialise Anthropic/Bedrock outputs into the gateway's
            // FileStore. OpenAI passthrough sets output_file_id from
            // upstream and the materialisation step short-circuits
            // when that field is already populated.
            Some(app_state.files().clone()),
        ));
        match batch_runtime.replay_pending().await {
            Ok(0) => log::info!("batch runtime: no in-flight jobs to replay"),
            Ok(n) => log::info!("batch runtime: replayed {n} in-flight jobs"),
            Err(err) => log::warn!(
                "batch runtime: replay_pending failed: {err:#}; pollers will start lazily on next submit"
            ),
        }
        app_state = app_state.with_batch_runtime(batch_runtime);
    }

    // Semantic cache registry — always attached, even when no route
    // has opted in. Per-route indexes are lazy: a route only
    // materialises one on its first store. Process-wide embed-vector
    // SLRU capacity is configurable via env (default 1024 entries).
    let semantic_capacity = std::env::var("LLMRAILS_SEMANTIC_EMBED_CACHE_CAPACITY")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(cache::DEFAULT_EMBED_CACHE_CAPACITY);
    let semantic_registry = std::sync::Arc::new(
        cache::SemanticRegistry::with_embed_cache_capacity(semantic_capacity),
    );
    app_state = app_state.with_semantic(semantic_registry);

    // SSRF-hardened fetcher for `http(s)://` image URLs (Bedrock-bound
    // multimodal requests). Capacity is per-request body cap; the
    // resolver's `max_inline_bytes_per_request` route policy gives the
    // larger picture, but this hard ceiling stops a single misbehaving
    // upstream from streaming gigabytes back. Env override for ops.
    let multimodal_fetcher_cap = std::env::var("LLMRAILS_MULTIMODAL_FETCHER_MAX_BYTES")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(10 * 1024 * 1024);
    match multimodal::ExternalFetcher::new(multimodal_fetcher_cap) {
        Ok(fetcher) => {
            app_state = app_state.with_external_fetcher(std::sync::Arc::new(fetcher));
        }
        Err(err) => {
            log::warn!(
                "failed to build SSRF-hardened multimodal fetcher; \
                 Bedrock-bound external image URLs will be rejected: {err}"
            );
        }
    }

    // Gemini Files API client + per-key upload cache (Phase 3b).
    // Oversized `file:<id>` references routed to `gemini-native`
    // are re-uploaded here instead of erroring with TooLarge. Cache
    // is per-process; restarts force re-uploads (acceptable given
    // Gemini's 48h side-server TTL).
    match multimodal::GeminiFilesClient::new() {
        Ok(client) => {
            let cache = std::sync::Arc::new(multimodal::GeminiFilesCache::new());
            app_state = app_state.with_gemini_files(std::sync::Arc::new(client), cache);
        }
        Err(err) => {
            log::warn!(
                "failed to build Gemini Files API client; oversized \
                 gemini-native multimodal requests will be rejected: {err}"
            );
        }
    }

    let proxy_router = proxy::create_router(app_state).context("failed to create proxy router")?;

    let admin_state = admin::AppState::new(
        config.clone(),
        config_provider.clone(),
        resources,
        spend,
        ring_sink,
        response_cache,
        audit_sink,
        Some(webhook_dispatcher),
        Some(proxy_router.clone()),
        Some(breaker.clone()),
        runtime_store,
        mcp_manager,
    );
    #[cfg(feature = "wasm-plugins")]
    let admin_state = admin_state.with_wasm_pipeline(wasm_pipeline.clone());

    // Initialise OIDC admin auth when the feature is on and the
    // operator has populated the required env vars. Missing env =
    // feature compiled in but disabled at runtime; AppState's `oidc`
    // field stays `None` and the session-cookie middleware
    // short-circuits to a no-op so the static-key path serves admin
    // traffic as before.
    #[cfg(feature = "oidc-admin")]
    let admin_state = match admin::oidc::OidcState::from_env() {
        Ok(oidc) => {
            log::info!("OIDC admin auth configured; session-cookie middleware engaged");
            admin_state.with_oidc(std::sync::Arc::new(oidc))
        }
        Err(admin::oidc::OidcConfigError::Missing(var)) => {
            log::info!(
                "OIDC admin auth feature compiled in but disabled at runtime ({} not set); \
                 falling back to static admin keys",
                var
            );
            admin_state
        }
        Err(err) => {
            log::error!("OIDC admin auth misconfigured ({err}); falling back to static admin keys");
            admin_state
        }
    };

    // Coordinated graceful shutdown. A single tokio task listens for
    // SIGINT (Ctrl-C) and, on Unix, SIGTERM. Either signal flips a
    // shared watch channel that both servers consume to initiate their
    // own drain, so k8s pod termination (SIGTERM) and interactive
    // Ctrl-C take the same code path — existing in-flight requests
    // complete (or are force-closed at the deadline) instead of being
    // RST-dropped when the process exits.
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let _shutdown_listener = tokio::spawn(async move {
        shutdown_signal().await;
        info!("Shutdown signal received; initiating graceful drain");
        let _ = shutdown_tx.send(true);
    });
    let drain_deadline = Duration::from_secs(30);

    let res = select! {
        res = serve_proxy(
            config.clone(),
            proxy_router.clone(),
            shutdown_rx.clone(),
            drain_deadline,
        ) => res.context("proxy server error"),
        res = serve_admin(
            config.clone(),
            admin_state,
            shutdown_rx.clone(),
            drain_deadline,
        ) => res.context("admin server error"),
    };

    if let Err(ref e) = res {
        error!("{e:#}");
    }

    if let Err(e) = config_provider.shutdown().await {
        let err = e.context("config provider shutdown error");
        error!("{err:#}");
    }

    info!("Stopping, see you next time!");
    let _ = ob_shutdown_signal.send(());
    ob_shutdown_task
        .await
        .context("failed to shutdown observability")?;

    res
}

async fn serve_proxy(
    config: Arc<config::Config>,
    router: Router,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
    drain_deadline: Duration,
) -> Result<()> {
    serve(
        "Proxy",
        config.server.proxy.listen,
        &config.server.proxy.tls,
        router,
        shutdown_rx,
        drain_deadline,
    )
    .await
}

async fn serve_admin(
    config: Arc<config::Config>,
    state: admin::AppState,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
    drain_deadline: Duration,
) -> Result<()> {
    serve(
        "Admin",
        config.server.admin.listen,
        &config.server.admin.tls,
        admin::create_router(state).context("failed to create admin router")?,
        shutdown_rx,
        drain_deadline,
    )
    .await
}

/// Awaits any termination signal the operating system uses to
/// indicate the process should exit cleanly. On Unix that's
/// SIGINT (Ctrl-C) **or** SIGTERM (the signal kubernetes sends on
/// pod termination); on other platforms only Ctrl-C is honored.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                error!("failed to install SIGTERM handler: {err}");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => info!("Received SIGINT"),
        _ = terminate => info!("Received SIGTERM"),
    }
}

/// Wait for the shared shutdown watch to flip to `true`, ignoring
/// the initial value. Used as the future passed to
/// `with_graceful_shutdown` / `axum_server::Handle::graceful_shutdown`.
async fn shutdown_requested(mut rx: tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

async fn serve(
    name: &str,
    addr: std::net::SocketAddr,
    tls: &config::ServerCommonTls,
    router: Router,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
    drain_deadline: Duration,
) -> Result<()> {
    if tls.enabled {
        let Some(cert) = tls.cert_file.as_deref() else {
            return Err(anyhow!(
                "{} TLS cert_file is required when TLS is enabled",
                name
            ));
        };

        if !std::path::Path::new(cert).exists() {
            return Err(anyhow!("{} TLS cert_file '{}' does not exist", name, cert));
        }

        let Some(key) = tls.key_file.as_deref() else {
            return Err(anyhow!(
                "{} TLS key_file is required when TLS is enabled",
                name
            ));
        };

        if !std::path::Path::new(key).exists() {
            return Err(anyhow!("{} TLS key_file '{}' does not exist", name, key));
        }

        info!("{} API listening on https://{}", name, addr);
        let tls_config = axum_server::tls_openssl::OpenSSLConfig::from_pem_file(cert, key)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;

        let handle = axum_server::Handle::new();
        let drain_handle = handle.clone();
        let drain_name = name.to_string();
        let drain_rx = shutdown_rx.clone();
        let _drain_task = tokio::spawn(async move {
            shutdown_requested(drain_rx).await;
            info!("{drain_name} draining (deadline {:?})...", drain_deadline);
            drain_handle.graceful_shutdown(Some(drain_deadline));
        });

        axum_server::bind_openssl(addr, tls_config)
            .handle(handle)
            .serve(router.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await?;
    } else {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        info!("{} API listening on http://{}", name, addr);

        let shutdown_future = {
            let rx = shutdown_rx.clone();
            let name_owned = name.to_string();
            async move {
                shutdown_requested(rx).await;
                info!("{name_owned} draining (deadline {:?})...", drain_deadline);
            }
        };

        let serve_fut = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown_future);

        // axum::serve waits indefinitely for in-flight connections to
        // finish after the shutdown future fires. Race it with a hard
        // deadline so the process can exit even if a streaming
        // upstream refuses to close.
        let deadline_fut = {
            let rx = shutdown_rx.clone();
            async move {
                shutdown_requested(rx).await;
                tokio::time::sleep(drain_deadline).await;
            }
        };

        tokio::select! {
            res = serve_fut => res?,
            _ = deadline_fut => {
                warn!(
                    "{name} drain deadline ({:?}) exceeded; closing remaining connections",
                    drain_deadline,
                );
            }
        }
    }

    Ok(())
}

/// Resolve which [`files::FileStore`] backend to use at boot from env.
///
/// Selection order:
/// 1. `LLMRAILS_FILES_BACKEND=s3` → S3 backend (requires the
///    `s3-files` cargo feature). Reads `LLMRAILS_FILES_S3_*`.
///    Falls back to disabled if bucket missing or init fails so
///    the rest of the gateway boots.
/// 2. `LLMRAILS_FILES_ROOT=<path>` → local filesystem backend.
/// 3. Neither set → `DisabledFileStore` (the `/v1/files` routes
///    are still registered; every call answers a 501-shaped
///    error consistent with v0.2.x behaviour).
async fn build_files_store() -> std::sync::Arc<dyn files::FileStore> {
    let backend = std::env::var("LLMRAILS_FILES_BACKEND")
        .unwrap_or_default()
        .to_lowercase();
    if backend == "s3" {
        #[cfg(feature = "s3-files")]
        {
            match files::s3::S3FileStoreConfig::from_env() {
                Some(cfg) => match files::S3FileStore::new(cfg.clone()).await {
                    Ok(s) => {
                        log::info!(
                            "files API enabled (S3 backend bucket={} prefix={})",
                            cfg.bucket,
                            cfg.prefix
                        );
                        return std::sync::Arc::new(s);
                    }
                    Err(e) => {
                        log::warn!(
                            "files API requested S3 backend but init failed: {e}; \
                             files API disabled — fix LLMRAILS_FILES_S3_* config + redeploy"
                        );
                        return files::default_store();
                    }
                },
                None => {
                    log::warn!(
                        "files API requested S3 backend but LLMRAILS_FILES_S3_BUCKET is unset; \
                         files API disabled"
                    );
                    return files::default_store();
                }
            }
        }
        #[cfg(not(feature = "s3-files"))]
        {
            log::warn!(
                "LLMRAILS_FILES_BACKEND=s3 but this binary was built without the \
                 `s3-files` cargo feature; files API disabled"
            );
            return files::default_store();
        }
    }
    match std::env::var("LLMRAILS_FILES_ROOT") {
        Ok(root) if !root.is_empty() => match files::LocalFileStore::new(root.clone()) {
            Ok(s) => {
                log::info!("files API enabled (local FS backend at {root})");
                std::sync::Arc::new(s)
            }
            Err(e) => {
                log::warn!(
                    "files API enabled in env but local backend failed to init at {root}: {e}; \
                     files API disabled"
                );
                files::default_store()
            }
        },
        _ => {
            log::info!(
                "files API disabled (set LLMRAILS_FILES_ROOT for local FS or \
                 LLMRAILS_FILES_BACKEND=s3 for object storage)"
            );
            files::default_store()
        }
    }
}

#[cfg(test)]
mod shutdown_tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::shutdown_requested;

    #[tokio::test]
    async fn shutdown_requested_returns_immediately_when_already_set() {
        let (tx, rx) = tokio::sync::watch::channel(true);
        // Even though tx has never sent a *change*, the current value
        // is already true — the helper must short-circuit.
        timeout(Duration::from_millis(100), shutdown_requested(rx))
            .await
            .expect("shutdown_requested must return immediately when watch is true");
        drop(tx);
    }

    #[tokio::test]
    async fn shutdown_requested_waits_for_flip_to_true() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        // Spurious sends of false should NOT wake the future.
        let probe = tokio::spawn(shutdown_requested(rx));
        tx.send(false).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !probe.is_finished(),
            "false flip woke the waiter prematurely"
        );

        tx.send(true).unwrap();
        timeout(Duration::from_millis(200), probe)
            .await
            .expect("flip to true must wake the waiter")
            .expect("task did not panic");
    }

    #[tokio::test]
    async fn shutdown_requested_returns_on_sender_drop() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        let probe = tokio::spawn(shutdown_requested(rx));
        drop(tx); // Mirrors a coordinator-task crash.
        // If the sender is gone the watch is permanently inert; we
        // intentionally exit so the server doesn't hang forever.
        timeout(Duration::from_millis(200), probe)
            .await
            .expect("sender drop must release the waiter")
            .expect("task did not panic");
    }
}
