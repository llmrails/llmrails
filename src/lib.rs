mod admin;
pub mod audit;
pub mod cache;
pub mod config;
pub mod events;
pub mod guardrails;
pub mod mcp;
mod proxy;
pub mod spend;
pub mod utils;
pub mod webhooks;

pub mod gateway {
    pub use llmrails_core::*;
}

use std::{fmt::Debug, sync::Arc};

use anyhow::{Context, Result, anyhow};
use axum::Router;
use clap::Parser;
use log::{error, info};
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
    let runtime_store = Arc::new(
        config::entities::RuntimeStore::new(config_provider.clone()).await,
    );

    // Distributed pod registry: only starts when explicitly enabled
    // in config. Single-node deployments skip this entirely so the
    // slice helper stays a hot-path no-op.
    let mut cluster_pod_id: Option<String> = None;
    if config.deployment.cluster.enabled {
        match proxy::ratelimit_cluster::ClusterRegistry::start(
            config_provider.clone(),
        )
        .await
        {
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
    // grep llmrails::events in the gateway log.
    let capture = events::LogCaptureConfig::from_env();
    let ring_sink = Arc::new(events::RingSink::with_runtime(runtime_store.clone()));
    let event_bus = events::EventBus::new(Arc::new(events::TeeSink::new(vec![
        ring_sink.clone() as Arc<dyn events::EventSink>,
        Arc::new(events::LogSink),
    ])));
    let spend = Arc::new(spend::SpendAggregator::new());

    // Cluster spend sync — only starts in cluster mode when the pod
    // registry came up cleanly. Single-node + etcd-down both leave
    // the aggregator running in pure local mode.
    if let Some(pid) = cluster_pod_id.as_ref() {
        spend::cluster::start(config_provider.clone(), spend.clone(), pid.clone());
        log::info!("llmrails cluster spend sync online; pod_id={pid}");
    }
    let response_cache: Arc<dyn cache::ResponseCache> = Arc::new(cache::InMemoryCache::new());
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
    let _wasm_bridge_handle = proxy::spawn_wasm_bridge(
        wasm_pipeline.clone(),
        resources.clone(),
    )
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

    let proxy_router = proxy::create_router(proxy::AppState::new(
        config.clone(),
        resources.clone(),
        gateway,
        event_bus,
        plugins,
        response_cache.clone(),
        mcp_manager.clone(),
        runtime_store.clone(),
    ))
    .context("failed to create proxy router")?;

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

    let res = select! {
        res = tokio::signal::ctrl_c() =>
            res.context("failed to listen for shutdown signal"),
        res = serve_proxy(config.clone(), proxy_router.clone()) =>
            res.context("proxy server error"),
        res = serve_admin(config.clone(), admin_state) =>
            res.context("admin server error"),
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

async fn serve_proxy(config: Arc<config::Config>, router: Router) -> Result<()> {
    serve(
        "Proxy",
        config.server.proxy.listen,
        &config.server.proxy.tls,
        router,
    )
    .await
}

async fn serve_admin(config: Arc<config::Config>, state: admin::AppState) -> Result<()> {
    serve(
        "Admin",
        config.server.admin.listen,
        &config.server.admin.tls,
        admin::create_router(state).context("failed to create admin router")?,
    )
    .await
}

async fn serve(
    name: &str,
    addr: std::net::SocketAddr,
    tls: &config::ServerCommonTls,
    router: Router,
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
        axum_server::bind_openssl(addr, tls_config)
            .serve(router.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await?;
    } else {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        info!("{} API listening on http://{}", name, addr);
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await?;
    }

    Ok(())
}
