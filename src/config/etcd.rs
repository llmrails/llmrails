use std::{
    fmt::Debug,
    sync::{Arc, RwLock},
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use dashmap::{DashMap, Entry};
use etcd_client::{GetOptions, PutOptions, WatchOptions};
use log::{debug, error, info, warn};
use openssl::{
    pkey::{self, PKey},
    x509::X509,
};
use serde::{Deserialize, Deserializer, de};
use thiserror::Error;
use tokio::{
    sync::{Mutex, Notify, mpsc},
    task::JoinHandle,
    time::sleep,
};

use crate::config::{ConfigEvent, ConfigEventReceiver, ConfigProvider, GetEntry, PutEntry};

// ── TLS certificate material ──────────────────────────────────────────────────

/// Client mTLS material for connecting to etcd over HTTPS.
///
/// Stores the eagerly parsed client certificate chain and private key.
#[derive(Clone)]
pub struct EtcdMtlsConfig {
    certs: Vec<X509>,
    key: PKey<pkey::Private>,
}

impl EtcdMtlsConfig {
    /// Return the parsed client certificate chain.
    pub fn certs(&self) -> &[X509] {
        &self.certs
    }

    /// Return the parsed client private key.
    pub fn key(&self) -> &PKey<pkey::Private> {
        &self.key
    }
}

impl Debug for EtcdMtlsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EtcdTlsCertConfig")
            .field("certs", &self.certs)
            .field("key", &"***redacted***")
            .finish()
    }
}

/// TLS settings for connecting to etcd over HTTPS.
///
/// Carries an optional parsed CA certificate chain, optional client-certificate
/// material, and the `insecure_skip_verify` switch. PEM material is loaded and
/// parsed during deserialization.
#[derive(Clone, Debug, Default)]
pub struct EtcdTlsConfig {
    /// Optional parsed CA certificate chain.
    pub ca_cert: Option<Vec<X509>>,

    /// Optional client certificate material.
    pub client_cert: Option<EtcdMtlsConfig>,

    /// Skip TLS certificate verification entirely.
    ///
    /// **WARNING**: This disables all certificate validation including hostname
    /// and CA checks. Use only in development or testing environments.
    pub insecure_skip_verify: bool,
}

impl<'de> Deserialize<'de> for EtcdTlsConfig {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawEtcdTlsConfig {
            insecure_skip_verify: Option<bool>,
            ca: Option<String>,
            ca_file: Option<String>,
            cert: Option<String>,
            cert_file: Option<String>,
            key: Option<String>,
            key_file: Option<String>,
        }

        let value = RawEtcdTlsConfig::deserialize(deserializer)?;

        let ca_cert = match Self::map_err(Self::extract_pem("ca", &value.ca, &value.ca_file))? {
            Some(pem) => Some(Self::map_err(Self::parse_x509_chain("ca", &pem))?),
            _ => None,
        };

        let client_cert = match (
            Self::map_err(Self::extract_pem("cert", &value.cert, &value.cert_file))?,
            Self::map_err(Self::extract_pem("key", &value.key, &value.key_file))?,
        ) {
            (Some(cert_pem), Some(key_pem)) => Some(EtcdMtlsConfig {
                certs: Self::map_err(Self::parse_x509_chain("cert", &cert_pem))?,
                key: Self::map_err(PKey::private_key_from_pem(key_pem.as_bytes()))?,
            }),
            (None, None) => None,
            _ => {
                return Err(de::Error::custom("cert and key must both be provided"));
            }
        };

        Ok(Self {
            ca_cert,
            client_cert,
            insecure_skip_verify: value.insecure_skip_verify.unwrap_or(false),
        })
    }
}

impl EtcdTlsConfig {
    fn map_err<T, E: std::fmt::Display, D: de::Error>(
        result: std::result::Result<T, E>,
    ) -> std::result::Result<T, D> {
        result.map_err(D::custom)
    }

    fn extract_pem(
        label: &str,
        pem: &Option<String>,
        pem_file: &Option<String>,
    ) -> Result<Option<String>> {
        match (pem, pem_file) {
            (Some(_), Some(_)) => Err(anyhow!(
                "both {label} and {label}_file are set; only one must be provided"
            )),
            (Some(pem), None) => Ok(Some(pem.clone())),
            (None, Some(path)) => std::fs::read_to_string(path)
                .with_context(|| format!("failed to read {label} file from \"{path}\"",))
                .map(Some),
            _ => Ok(None),
        }
    }

    fn parse_x509_chain(label: &str, pem: &str) -> Result<Vec<X509>> {
        let certs = X509::stack_from_pem(pem.as_bytes())
            .with_context(|| format!("etcd TLS: failed to parse {label} PEM"))?;
        if certs.is_empty() {
            return Err(anyhow!("etcd TLS: failed to parse {label} PEM"));
        }
        Ok(certs)
    }
}

// ── Config validation errors ─────────────────────────────────────────────────

/// Errors produced during etcd connection-configuration validation.
#[derive(Debug, Error)]
pub enum EtcdConfigError {
    #[error("etcd host list is empty")]
    MissingHost,

    /// The host list contains a mix of `http://` and `https://` endpoints,
    /// which is unsupported.
    #[error("etcd hosts must use a single scheme (all http:// or all https://)")]
    MixedSchemes,

    /// One of the host strings is missing the `http://` or `https://` scheme
    /// prefix.
    #[error("etcd host '{0}' is missing a scheme; use the prefix http:// or https://")]
    MissingScheme(String),
}

/// Validate the connection configuration before attempting any I/O.
///
/// Returns `Ok(())` if the configuration is valid, or an [`EtcdConfigError`]
/// describing the first validation failure.
fn validate_connect_config(config: &Config) -> Result<(), EtcdConfigError> {
    if config.host.is_empty() {
        return Err(EtcdConfigError::MissingHost);
    }

    let has_https = config.host.iter().any(|h| h.starts_with("https://"));
    let has_http = config.host.iter().any(|h| h.starts_with("http://"));

    if has_http && has_https {
        return Err(EtcdConfigError::MixedSchemes);
    }
    if let Some(invalid) = config
        .host
        .iter()
        .find(|h| !h.starts_with("http://") && !h.starts_with("https://"))
    {
        return Err(EtcdConfigError::MissingScheme(invalid.clone()));
    }

    Ok(())
}

#[derive(Clone, Deserialize)]
pub struct Config {
    pub host: Vec<String>,
    pub prefix: String,
    pub timeout: u32,
    pub user: Option<String>,
    pub password: Option<String>,
    /// Optional TLS settings used when etcd endpoints use `https://`.
    pub tls: Option<EtcdTlsConfig>,
    /// Path to the on-disk last-known-good cache directory. When
    /// set, successful etcd reads are snapshotted there. When etcd
    /// is unreachable at boot AND a snapshot exists, the gateway
    /// enters degraded read-only mode instead of failing to start.
    #[serde(default)]
    pub disk_cache_dir: Option<std::path::PathBuf>,
}

impl Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("prefix", &self.prefix)
            .field("timeout", &self.timeout)
            .field("user", &self.user)
            .field(
                "password",
                &self.password.as_deref().map(|_| "***redacted***"),
            )
            .field("tls", &self.tls)
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: vec!["http://127.0.0.1:2379".to_string()],
            prefix: "/llmrails".to_string(),
            timeout: 5,
            user: None,
            password: None,
            tls: None,
            disk_cache_dir: None,
        }
    }
}

/// Stable prefix on the error string the provider returns when an
/// admin write hits the provider while it is in degraded
/// (etcd-unreachable, serving from disk cache) mode. The admin
/// router maps this prefix to a 503 + a stable JSON body so the UI
/// can show a clear "control plane offline" banner.
pub const DEGRADED_WRITE_ERROR_PREFIX: &str = "etcd config provider is in degraded mode";

pub struct EtcdConfigProvider {
    /// Active etcd client. `None` in degraded mode (boot fallback
    /// from disk cache); reads route through the on-disk snapshot
    /// and writes return [`DEGRADED_WRITE_ERROR_PREFIX`].
    ///
    /// Wrapped in `Arc<RwLock<...>>` so the reconnect task can
    /// atomically swap `None` → `Some(client)` once etcd becomes
    /// reachable. Read sites snapshot the `Option<Client>` out of
    /// the guard (the etcd_client `Client` is itself a cheap clone)
    /// and drop the guard before awaiting, so reconnect's brief
    /// write-lock never contends with in-flight requests.
    client: Arc<RwLock<Option<etcd_client::Client>>>,
    prefix: String,
    /// Per-call deadline applied to admin-driven gets / puts /
    /// deletes. Mirrors `config.timeout`; defended against etcd
    /// partitions where a stuck call would otherwise hang an admin
    /// request indefinitely.
    request_timeout: Duration,
    /// On-disk snapshot directory. Live mode writes through it on
    /// every successful `get_all_raw`; degraded mode reads from it.
    /// `None` when the operator hasn't opted in.
    disk_cache_dir: Option<std::path::PathBuf>,
    txs: Arc<DashMap<String, mpsc::Sender<ConfigEvent>>>,
    /// Signals the watch supervisor loop to stop. `notify_one()` is
    /// race-free for a single waiter (the supervisor) — see the
    /// supervisor's `tokio::select!` on `.notified()`. The reconnect
    /// loop has its own [`shutdown_reconnect`] signal so the two
    /// long-running tasks never compete for the same permit.
    shutdown: Arc<Notify>,
    /// Handle to the watch supervisor task; taken on shutdown.
    /// `None` in degraded mode until the reconnect loop succeeds
    /// and spawns the supervisor — this field is the slot the
    /// reconnect task writes into on transition to live mode.
    supervisor_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    /// Dedicated shutdown signal for the reconnect loop (only
    /// alive in degraded mode). Separated from [`shutdown`] so a
    /// single `notify_one` can't be consumed by the wrong waiter
    /// during the brief window where both tasks coexist on the
    /// degraded→live transition.
    shutdown_reconnect: Arc<Notify>,
    /// Handle to the reconnect task. `Some` while we're degraded
    /// and the loop is retrying; the task exits (and clears its
    /// stored handle is left as-is for shutdown to join) once
    /// connectivity is restored.
    reconnect_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
}

/// Maximum backoff delay between reconnect attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Initial backoff delay.
const INITIAL_BACKOFF: Duration = Duration::from_secs(1);

impl EtcdConfigProvider {
    pub async fn new(config: Config) -> Result<Self> {
        validate_connect_config(&config)?;

        // Exponential backoff capped at MAX_BACKOFF rather than the
        // previous 5×5s constant. The shorter early delays speed up
        // recovery when etcd is briefly unreachable at boot (DNS
        // flapping, sidecar still starting); the cap prevents a long
        // outage from being mistaken for a permanent failure too
        // quickly. Jitter spreads reconnects so a fleet restart
        // doesn't synchronise onto etcd.
        let backoff = ExponentialBuilder::default()
            .with_min_delay(INITIAL_BACKOFF)
            .with_max_delay(MAX_BACKOFF)
            .with_factor(2.0)
            .with_jitter()
            .with_max_times(8);

        let connect_result: Result<etcd_client::Client> = (|| Self::connect_client(&config))
            .retry(backoff)
            .notify(|err, dur| error!("failed to connect to etcd: {err}, retrying after {:?}", dur))
            .await
            .context("failed to connect to etcd and retry exhausted");

        let txs = Arc::new(DashMap::<String, mpsc::Sender<ConfigEvent>>::new());
        let shutdown = Arc::new(Notify::new());
        let shutdown_reconnect = Arc::new(Notify::new());
        let client_slot: Arc<RwLock<Option<etcd_client::Client>>> =
            Arc::new(RwLock::new(None));
        let supervisor_handle: Arc<Mutex<Option<JoinHandle<()>>>> =
            Arc::new(Mutex::new(None));
        let reconnect_handle: Arc<Mutex<Option<JoinHandle<()>>>> =
            Arc::new(Mutex::new(None));

        match connect_result {
            Ok(client) => {
                let handle = Self::spawn_supervisor(
                    client.clone(),
                    config.prefix.clone(),
                    txs.clone(),
                    shutdown.clone(),
                );
                *client_slot.write().expect("client lock poisoned") = Some(client);
                *supervisor_handle.lock().await = Some(handle);

                Ok(Self {
                    client: client_slot,
                    prefix: config.prefix.clone(),
                    request_timeout: Duration::from_secs(config.timeout.max(1) as u64),
                    disk_cache_dir: config.disk_cache_dir.clone(),
                    txs,
                    shutdown,
                    supervisor_handle,
                    shutdown_reconnect,
                    reconnect_handle,
                })
            }
            Err(err) => {
                // Etcd is unreachable. If the operator has opted in
                // to the disk cache and a usable snapshot exists,
                // boot in degraded read-only mode AND spawn the
                // background reconnect loop. The proxy hot path can
                // keep serving traffic against the last-known-good
                // config; when etcd comes back the reconnect loop
                // lifts the degraded mode without a process
                // restart.
                let Some(cache_dir) = config.disk_cache_dir.clone() else {
                    return Err(err);
                };
                match crate::config::disk_cache::load_snapshot(&cache_dir, &config.prefix)
                {
                    Ok(Some(_)) => {
                        log::warn!(
                            "etcd unreachable at boot; entering DEGRADED mode and serving config from disk cache at {:?}. \
                             A background reconnect loop will keep retrying — the gateway lifts degraded mode automatically once etcd is reachable.",
                            cache_dir
                        );
                        let reconnect = Self::spawn_reconnect_loop(
                            client_slot.clone(),
                            supervisor_handle.clone(),
                            txs.clone(),
                            shutdown.clone(),
                            shutdown_reconnect.clone(),
                            config.clone(),
                        );
                        *reconnect_handle.lock().await = Some(reconnect);
                        Ok(Self {
                            client: client_slot,
                            prefix: config.prefix.clone(),
                            request_timeout: Duration::from_secs(
                                config.timeout.max(1) as u64,
                            ),
                            disk_cache_dir: Some(cache_dir),
                            txs,
                            shutdown,
                            supervisor_handle,
                            shutdown_reconnect,
                            reconnect_handle,
                        })
                    }
                    Ok(None) => {
                        log::error!(
                            "etcd unreachable at boot and no usable disk-cache snapshot at {:?}; refusing to start",
                            cache_dir
                        );
                        Err(err)
                    }
                    Err(load_err) => {
                        log::error!(
                            "etcd unreachable at boot and disk-cache load failed at {:?}: {load_err:#}; refusing to start",
                            cache_dir
                        );
                        Err(err)
                    }
                }
            }
        }
    }

    async fn connect_client(config: &Config) -> Result<etcd_client::Client> {
        let mut opts = etcd_client::ConnectOptions::default()
            .with_connect_timeout(Duration::from_secs(config.timeout as u64));

        if let (Some(user), Some(password)) = (config.user.clone(), config.password.clone()) {
            opts = opts.with_user(user, password);
        }

        if config.host.iter().any(|h| h.starts_with("https://")) {
            let mut tls_cfg = etcd_client::OpenSslClientConfig::default();
            if let Some(t) = &config.tls {
                if t.insecure_skip_verify {
                    tls_cfg = tls_cfg.manually(|b| {
                        b.set_verify(openssl::ssl::SslVerifyMode::NONE);
                        Ok(())
                    });
                }

                if let Some(ca) = &t.ca_cert {
                    tls_cfg = tls_cfg.manually(move |cb| {
                        for cert in ca.iter() {
                            cb.cert_store_mut().add_cert(cert.to_owned())?;
                        }
                        Ok(())
                    });
                }

                if let Some(client_cert) = &t.client_cert {
                    let cert = client_cert.certs();
                    let key = client_cert.key();
                    tls_cfg = tls_cfg.manually(move |cb| {
                        for (i, cert) in cert.iter().enumerate() {
                            if i == 0 {
                                cb.set_certificate(cert)?;
                            } else {
                                cb.add_extra_chain_cert(cert.to_owned())?;
                            }
                        }
                        cb.set_private_key(key)?;

                        Ok(())
                    });
                }
            }
            opts = opts.with_openssl_tls(tls_cfg);
        }

        let mut client = etcd_client::Client::connect(
            config
                .host
                .iter()
                .map(|h: &String| h.as_str())
                .collect::<Vec<_>>(),
            Some(opts),
        )
        .await?;

        client.status().await?;
        Ok(client)
    }

    /// Snapshot the current client behind the RwLock so callers can
    /// drop the guard before awaiting on etcd. Returns `None` in
    /// degraded mode, in which case the caller routes to the disk
    /// cache (reads) or returns [`DEGRADED_WRITE_ERROR_PREFIX`]
    /// (writes). The etcd client is internally an `Arc`, so the
    /// `.cloned()` here is a refcount bump, not a deep copy.
    fn snapshot_client(&self) -> Option<etcd_client::Client> {
        self.client
            .read()
            .ok()
            .and_then(|g| g.as_ref().cloned())
    }

    /// Long-running task that retries [`Self::connect_client`] with
    /// exponential backoff while the provider is in degraded mode.
    /// On success it atomically swaps the new client into the slot,
    /// spawns the watch supervisor, logs the transition, and exits.
    /// On shutdown (via `shutdown_reconnect.notify_one()`) it exits
    /// immediately regardless of where in the cycle it is.
    fn spawn_reconnect_loop(
        client_slot: Arc<RwLock<Option<etcd_client::Client>>>,
        supervisor_slot: Arc<Mutex<Option<JoinHandle<()>>>>,
        txs: Arc<DashMap<String, mpsc::Sender<ConfigEvent>>>,
        shutdown_supervisor: Arc<Notify>,
        shutdown_reconnect: Arc<Notify>,
        config: Config,
    ) -> JoinHandle<()> {
        crate::utils::supervisor::spawn_panic_logged(
            "etcd_reconnect_loop",
            async move {
                let mut delay = INITIAL_BACKOFF;
                loop {
                    // Sleep before the *next* attempt — even on the
                    // first iteration. The boot path already burned
                    // its own retry budget via the `backon` chain
                    // before falling into degraded mode, so an
                    // immediate retry here would just hit the same
                    // failure mode without giving etcd time to come
                    // back. Cancellable: shutdown short-circuits.
                    tokio::select! {
                        biased;
                        _ = shutdown_reconnect.notified() => {
                            debug!("etcd reconnect loop: shutdown requested before next attempt");
                            return;
                        }
                        _ = sleep(delay) => {}
                    }

                    // Also race the connect attempt against shutdown
                    // — `connect_client` honours `config.timeout`,
                    // but for typical 30s timeouts that's too long
                    // to make the operator wait if they're tearing
                    // the provider down mid-attempt.
                    let connect_result = tokio::select! {
                        biased;
                        _ = shutdown_reconnect.notified() => {
                            debug!("etcd reconnect loop: shutdown requested during connect");
                            return;
                        }
                        r = Self::connect_client(&config) => r,
                    };

                    match connect_result {
                        Ok(client) => {
                            // Install the live client first so any
                            // request that races in *during* the
                            // supervisor spawn already hits the new
                            // client rather than the stale `None`.
                            match client_slot.write() {
                                Ok(mut g) => *g = Some(client.clone()),
                                Err(_) => {
                                    error!(
                                        "etcd reconnect: client lock poisoned; aborting reconnect loop"
                                    );
                                    return;
                                }
                            }
                            let handle = Self::spawn_supervisor(
                                client,
                                config.prefix.clone(),
                                txs.clone(),
                                shutdown_supervisor.clone(),
                            );
                            *supervisor_slot.lock().await = Some(handle);
                            // Resync any active watchers so their
                            // consumers re-load from the now-live
                            // etcd rather than serving stale state
                            // captured from the disk cache.
                            Self::broadcast(&txs, ConfigEvent::Resync).await;
                            info!(
                                "etcd connectivity restored; degraded mode lifted (provider live, watchers resynced)"
                            );
                            metrics::counter!(
                                "llmrails_etcd_reconnect_total",
                                "result" => "success"
                            )
                            .increment(1);
                            return;
                        }
                        Err(err) => {
                            metrics::counter!(
                                "llmrails_etcd_reconnect_total",
                                "result" => "failure"
                            )
                            .increment(1);
                            debug!(
                                "etcd reconnect attempt failed: {err:#}; retry in {delay:?}"
                            );
                            delay = (delay * 2).min(MAX_BACKOFF);
                        }
                    }
                }
            },
        )
    }

    /// Spawn the long-running supervisor task that manages the watch stream
    /// lifecycle: reconnects on failure, resumes from the last seen revision,
    /// and triggers a full resync when etcd compaction makes resumption
    /// impossible.
    fn spawn_supervisor(
        mut client: etcd_client::Client,
        prefix: String,
        txs: Arc<DashMap<String, mpsc::Sender<ConfigEvent>>>,
        shutdown: Arc<Notify>,
    ) -> JoinHandle<()> {
        // Panic-logged: a panic inside the watch supervisor would
        // freeze config propagation to this gateway instance — every
        // future admin write would invisibly fail to be observed.
        // The watch state can't easily be rebuilt mid-flight, so we
        // surface via the panic counter rather than auto-restart.
        crate::utils::supervisor::spawn_panic_logged("etcd_watch_supervisor", async move {
            // The revision from which the next watch attempt should start.
            // 0 means "from newest" (first connect or after resync).
            let mut start_revision: i64 = 0;
            let mut backoff = INITIAL_BACKOFF;
            let mut attempt: u32 = 0;

            'supervisor: loop {
                // Build watch options: resume from last seen revision when possible.
                let watch_opts = if start_revision > 0 {
                    WatchOptions::new()
                        .with_prefix()
                        .with_start_revision(start_revision)
                } else {
                    WatchOptions::new().with_prefix()
                };

                debug!(
                    "etcd watch: connecting (attempt={attempt}, start_revision={start_revision})"
                );

                // Establish the watch stream, with shutdown interruptibility.
                let stream_result = tokio::select! {
                    biased;
                    _ = shutdown.notified() => {
                        debug!("etcd watch supervisor: shutdown requested before stream open");
                        break 'supervisor;
                    }
                    r = client.watch(prefix.as_str(), Some(watch_opts)) => r,
                };

                let mut stream = match stream_result {
                    Ok(s) => {
                        attempt = 0;
                        backoff = INITIAL_BACKOFF;
                        debug!("etcd watch: stream established (start_revision={start_revision})");
                        s
                    }
                    Err(err) => {
                        warn!("etcd watch: failed to establish stream (attempt={attempt}): {err}");
                        attempt += 1;
                        if Self::backoff_or_shutdown(&shutdown, backoff).await {
                            break 'supervisor;
                        }
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                        continue 'supervisor;
                    }
                };

                // Consume the stream until it ends or shutdown is requested.
                loop {
                    let msg = tokio::select! {
                        biased;
                        _ = shutdown.notified() => {
                            debug!("etcd watch supervisor: shutdown requested");
                            break 'supervisor;
                        }
                        m = stream.message() => m,
                    };

                    match msg {
                        Err(err) => {
                            warn!("etcd watch: stream error, will reconnect: {err}");
                            break; // inner loop → reconnect in outer loop
                        }
                        Ok(None) => {
                            warn!("etcd watch: stream ended, will reconnect");
                            break;
                        }
                        Ok(Some(resp)) => {
                            if resp.canceled() {
                                let compact_rev = resp.compact_revision();
                                if compact_rev > 0 {
                                    debug!(
                                        "etcd watch: canceled due to compaction \
                                         (compact_revision={compact_rev}), triggering resync",
                                    );
                                    Self::broadcast(&txs, ConfigEvent::Resync).await;
                                    // After a full resync the consumer will reach the
                                    // current head; reset so the next watch starts
                                    // from newest rather than a compacted revision.
                                    start_revision = 0;
                                } else {
                                    warn!("etcd watch: canceled, will reconnect");
                                }
                                break;
                            }

                            for event in resp.events() {
                                if let Some(kv) = event.kv() {
                                    let key = match kv.key_str() {
                                        Ok(k) => k.to_string(),
                                        Err(err) => {
                                            warn!("etcd watch: failed to parse key: {err}");
                                            continue;
                                        }
                                    };

                                    let targets: Vec<mpsc::Sender<ConfigEvent>> = txs
                                        .iter()
                                        .filter(|e| key.starts_with(e.key().as_str()))
                                        .map(|e| e.value().clone())
                                        .collect();

                                    if targets.is_empty() {
                                        continue;
                                    }

                                    let payload = match event.event_type() {
                                        etcd_client::EventType::Put => ConfigEvent::Put((
                                            key,
                                            kv.value().to_vec(),
                                            kv.mod_revision(),
                                        )),
                                        etcd_client::EventType::Delete => {
                                            ConfigEvent::Delete((key, kv.mod_revision()))
                                        }
                                    };

                                    // Advance resume point past the last processed event.
                                    if let ConfigEvent::Put((_, _, rev))
                                    | ConfigEvent::Delete((_, rev)) = &payload
                                    {
                                        start_revision = rev + 1;
                                    }

                                    for tx in targets {
                                        if let Err(err) = tx.send(payload.clone()).await {
                                            warn!("etcd watch: failed to dispatch event: {err}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Back-off before reconnecting (unless shutdown was requested).
                attempt += 1;
                if Self::backoff_or_shutdown(&shutdown, backoff).await {
                    break 'supervisor;
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }

            debug!("etcd watch supervisor: exited");
        })
    }

    /// Broadcast an event to all registered subscribers.
    async fn broadcast(txs: &DashMap<String, mpsc::Sender<ConfigEvent>>, event: ConfigEvent) {
        for entry in txs.iter() {
            if let Err(err) = entry.value().send(event.clone()).await {
                warn!("etcd watch: failed to broadcast event: {}", err);
            }
        }
    }

    /// Sleep for `delay`, but return early (returning `true`) if shutdown is
    /// requested. Returns `false` when the sleep completes normally.
    async fn backoff_or_shutdown(shutdown: &Notify, delay: Duration) -> bool {
        tokio::select! {
            biased;
            _ = shutdown.notified() => true,
            _ = sleep(delay) => false,
        }
    }
}

#[async_trait]
impl ConfigProvider for EtcdConfigProvider {
    async fn get_all_raw(&self, prefix: Option<&str>) -> Result<Vec<GetEntry<Vec<u8>>>, String> {
        let full_prefix = format!("{}{}", self.prefix, prefix.unwrap_or(""));

        // Degraded mode: serve from the on-disk snapshot. The
        // snapshot is keyed by the bound `self.prefix` (the root
        // etcd prefix, not the per-request sub-prefix), which is
        // what `save_snapshot` writes during live operation.
        let Some(mut client) = self.snapshot_client() else {
            let Some(cache_dir) = self.disk_cache_dir.as_ref() else {
                return Err(
                    "etcd unreachable and no disk cache configured".to_string(),
                );
            };
            return match crate::config::disk_cache::load_snapshot(
                cache_dir,
                &self.prefix,
            ) {
                Ok(Some(entries)) => Ok(entries
                    .into_iter()
                    .filter(|e| e.key.starts_with(&full_prefix))
                    .map(|e| GetEntry {
                        key: e
                            .key
                            .strip_prefix(&self.prefix)
                            .unwrap_or(&e.key)
                            .to_string(),
                        value: e.value,
                        create_revision: e.create_revision,
                        mod_revision: e.mod_revision,
                    })
                    .collect()),
                Ok(None) => Err(format!(
                    "etcd unreachable and disk cache at {:?} has no snapshot",
                    cache_dir
                )),
                Err(err) => Err(format!("disk cache load failed: {err:#}")),
            };
        };

        let call = client.get(full_prefix.as_str(), Some(GetOptions::new().with_prefix()));
        match tokio::time::timeout(self.request_timeout, call).await {
            Ok(Ok(resp)) => {
                let mut results = Vec::new();
                // Snapshot the FULL key (with bound prefix) so the
                // degraded-mode loader sees the same layout it would
                // see querying etcd directly.
                let mut snapshot: Vec<GetEntry<Vec<u8>>> = Vec::with_capacity(resp.kvs().len());
                for kv in resp.kvs() {
                    if let Ok(key) = kv.key_str() {
                        snapshot.push(GetEntry {
                            key: key.to_string(),
                            value: kv.value().to_vec(),
                            create_revision: kv.create_revision(),
                            mod_revision: kv.mod_revision(),
                        });
                        results.push(GetEntry {
                            key: key.strip_prefix(&self.prefix).unwrap_or(key).to_string(),
                            value: kv.value().to_vec(),
                            create_revision: kv.create_revision(),
                            mod_revision: kv.mod_revision(),
                        });
                    }
                }
                if let Some(cache_dir) = self.disk_cache_dir.as_ref()
                    && let Err(err) = crate::config::disk_cache::save_snapshot(
                        cache_dir,
                        &self.prefix,
                        &snapshot,
                    )
                {
                    log::warn!(
                        "failed to snapshot etcd response to disk cache at {:?}: {err:#}",
                        cache_dir
                    );
                }
                Ok(results)
            }
            Ok(Err(err)) => Err(format!("etcd get all failed: {}", err)),
            Err(_) => Err(format!(
                "etcd get all timed out after {:?}",
                self.request_timeout
            )),
        }
    }

    async fn get_raw(&self, key: &str) -> Result<Option<GetEntry<Vec<u8>>>, String> {
        let full_key = format!("{}{}", self.prefix, key);

        let Some(mut client) = self.snapshot_client() else {
            // Degraded: scan the on-disk snapshot for an exact key
            // match. The snapshot was written with full (prefixed)
            // keys, so compare against `full_key`.
            let Some(cache_dir) = self.disk_cache_dir.as_ref() else {
                return Err("etcd unreachable and no disk cache configured".to_string());
            };
            return match crate::config::disk_cache::load_snapshot(
                cache_dir,
                &self.prefix,
            ) {
                Ok(Some(entries)) => {
                    let found = entries.into_iter().find(|e| e.key == full_key).map(|e| {
                        GetEntry {
                            key: key.to_string(),
                            value: e.value,
                            create_revision: e.create_revision,
                            mod_revision: e.mod_revision,
                        }
                    });
                    Ok(found)
                }
                Ok(None) => Ok(None),
                Err(err) => Err(format!("disk cache load failed: {err:#}")),
            };
        };

        let call = client.get(full_key.as_str(), None);
        match tokio::time::timeout(self.request_timeout, call).await {
            Ok(Ok(resp)) => {
                if let Some(kv) = resp.kvs().first() {
                    Ok(Some(GetEntry {
                        key: key.to_string(),
                        value: kv.value().to_vec(),
                        create_revision: kv.create_revision(),
                        mod_revision: kv.mod_revision(),
                    }))
                } else {
                    Ok(None)
                }
            }
            Ok(Err(err)) => Err(format!("etcd get failed: {}", err)),
            Err(_) => Err(format!(
                "etcd get timed out after {:?}",
                self.request_timeout
            )),
        }
    }

    async fn put_raw(&self, key: &str, value: Vec<u8>) -> Result<PutEntry<Vec<u8>>, String> {
        let Some(mut client) = self.snapshot_client() else {
            return Err(format!(
                "{DEGRADED_WRITE_ERROR_PREFIX}; cannot write {key}"
            ));
        };
        let full_key = format!("{}{}", self.prefix, key);

        let call = client.put(full_key, value, Some(PutOptions::new().with_prev_key()));
        match tokio::time::timeout(self.request_timeout, call).await {
            Ok(Ok(resp)) => match resp.prev_key() {
                Some(kv) => Ok(PutEntry::Updated(GetEntry {
                    key: key.to_string(),
                    value: kv.value().to_vec(),
                    create_revision: kv.create_revision(),
                    mod_revision: kv.mod_revision(),
                })),
                None => Ok(PutEntry::Created),
            },
            Ok(Err(err)) => Err(format!("etcd put failed: {}", err)),
            Err(_) => Err(format!(
                "etcd put timed out after {:?}",
                self.request_timeout
            )),
        }
    }

    async fn delete(&self, key: &str) -> Result<i64, String> {
        let Some(mut client) = self.snapshot_client() else {
            return Err(format!(
                "{DEGRADED_WRITE_ERROR_PREFIX}; cannot delete {key}"
            ));
        };
        let full_key = format!("{}{}", self.prefix, key);

        let call = client.delete(full_key, None);
        match tokio::time::timeout(self.request_timeout, call).await {
            Ok(Ok(resp)) => Ok(resp.deleted()),
            Ok(Err(err)) => Err(format!("etcd delete failed: {}", err)),
            Err(_) => Err(format!(
                "etcd delete timed out after {:?}",
                self.request_timeout
            )),
        }
    }

    async fn watch(&self, prefix: Option<&str>) -> Result<ConfigEventReceiver> {
        let full_prefix = format!("{}{}", self.prefix, prefix.unwrap_or(""));

        match self.txs.entry(full_prefix) {
            Entry::Occupied(_) => Err(anyhow!("Prefix has been watched")),
            Entry::Vacant(v) => {
                let (tx, rx) = mpsc::channel(32);
                v.insert(tx);
                Ok(rx)
            }
        }
    }

    async fn shutdown(&self) -> Result<()> {
        // Signal both background tasks to stop. The supervisor and
        // the reconnect loop each observe their own Notify, so a
        // single notify_one on either won't be consumed by the
        // wrong waiter during the brief degraded→live transition
        // window where both tasks coexist.
        self.shutdown.notify_one();
        self.shutdown_reconnect.notify_one();

        // Close all dispatch channels so consumers see channel-closed.
        self.txs.clear();

        let handle = self.supervisor_handle.lock().await.take();
        if let Some(mut h) = handle {
            match tokio::time::timeout(Duration::from_secs(10), &mut h).await {
                Ok(joined) => joined.context("failed to shutdown watch supervisor")?,
                Err(_) => {
                    return Err(anyhow!(
                        "timed out waiting for watch supervisor to shutdown"
                    ));
                }
            }
        }

        let reconnect = self.reconnect_handle.lock().await.take();
        if let Some(mut h) = reconnect {
            match tokio::time::timeout(Duration::from_secs(10), &mut h).await {
                Ok(joined) => joined.context("failed to shutdown reconnect loop")?,
                Err(_) => {
                    return Err(anyhow!(
                        "timed out waiting for etcd reconnect loop to shutdown"
                    ));
                }
            }
        }
        Ok(())
    }

    fn is_degraded(&self) -> bool {
        // Poisoned lock → treat as degraded so callers fall through
        // to the disk-cache path rather than panicking.
        self.client
            .read()
            .map(|g| g.is_none())
            .unwrap_or(true)
    }

    fn snapshot_age_secs(&self) -> Option<u64> {
        let dir = self.disk_cache_dir.as_ref()?;
        crate::config::disk_cache::snapshot_age_secs(dir)
            .ok()
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    // ── helpers ───────────────────────────────────────────────────────────────

    const CA_CERT_PEM: &str = include_str!("../../tests/fixtures/tls/ca.cer");
    const CLIENT_CERT_PEM: &str = include_str!("../../tests/fixtures/tls/client.cer");
    const CLIENT_KEY_PEM: &str = include_str!("../../tests/fixtures/tls/client.key");
    const CA_CERT_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/ca.cer");
    const CLIENT_CERT_PATH: &str =
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/client.cer");
    const CLIENT_KEY_PATH: &str =
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/client.key");
    const INVALID_PEM: &str = "not a PEM";

    fn expected_cert_chain(pem: &str) -> Vec<Vec<u8>> {
        X509::stack_from_pem(pem.as_bytes())
            .unwrap()
            .into_iter()
            .map(|cert| cert.to_der().unwrap())
            .collect()
    }

    fn assert_cert_chain_matches(actual: &[X509], expected_pem: &str) {
        let actual = actual
            .iter()
            .map(|cert| cert.to_der().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(actual, expected_cert_chain(expected_pem));
    }

    fn assert_key_matches(actual: &PKey<pkey::Private>, expected_pem: &str) {
        let expected = PKey::private_key_from_pem(expected_pem.as_bytes()).unwrap();
        assert_eq!(
            actual.private_key_to_der().unwrap(),
            expected.private_key_to_der().unwrap()
        );
    }

    fn tls_strings(ca: Option<&str>, cert: Option<&str>, key: Option<&str>) -> EtcdTlsConfig {
        assert_eq!(cert.is_some(), key.is_some());
        EtcdTlsConfig {
            ca_cert: ca.map(|ca| EtcdTlsConfig::parse_x509_chain("ca", ca).unwrap()),
            client_cert: cert.zip(key).map(|(cert, key)| EtcdMtlsConfig {
                certs: EtcdTlsConfig::parse_x509_chain("cert", cert).unwrap(),
                key: PKey::private_key_from_pem(key.as_bytes()).unwrap(),
            }),
            ..Default::default()
        }
    }

    // ── EtcdTlsConfig defaults ────────────────────────────────────────────────

    #[test]
    fn test_etcd_tls_config_default() {
        let tls = EtcdTlsConfig::default();
        assert!(tls.ca_cert.is_none());
        assert!(tls.client_cert.is_none());
        assert!(!tls.insecure_skip_verify);
    }

    #[test]
    fn test_config_default_no_tls() {
        let cfg = Config::default();
        assert!(cfg.tls.is_none());
        assert_eq!(cfg.host, vec!["http://127.0.0.1:2379"]);
    }

    // ── TLS material parsing helpers ─────────────────────────────────────────

    #[test]
    fn test_cert_config_strings_ca_pem() {
        let certs = EtcdTlsConfig::parse_x509_chain("ca", CA_CERT_PEM).unwrap();
        assert_cert_chain_matches(&certs, CA_CERT_PEM);
    }

    #[test]
    fn test_cert_config_files_reads_from_disk() {
        let pem = EtcdTlsConfig::extract_pem("ca", &None, &Some(CA_CERT_PATH.to_owned()))
            .expect("ca_file should be present")
            .unwrap();
        assert_eq!(pem, CA_CERT_PEM);
        assert_cert_chain_matches(
            &EtcdTlsConfig::parse_x509_chain("ca", &pem).unwrap(),
            CA_CERT_PEM,
        );
    }

    #[test]
    fn test_cert_config_files_missing_returns_error() {
        let cfg = serde_json::from_value::<EtcdTlsConfig>(json!({
            "ca_file": "/nonexistent/ca.pem"
        }));
        assert_matches!(
            cfg,
            Err(e) if e.to_string().contains("failed to read ca file")
        );
    }

    #[test]
    fn test_tls_config_delegates_pem_methods() {
        let tls = tls_strings(
            Some(CA_CERT_PEM),
            Some(CLIENT_CERT_PEM),
            Some(CLIENT_KEY_PEM),
        );
        assert_cert_chain_matches(tls.ca_cert.as_deref().unwrap(), CA_CERT_PEM);
        assert_cert_chain_matches(tls.client_cert.as_ref().unwrap().certs(), CLIENT_CERT_PEM);
        let key = tls.client_cert.as_ref().unwrap().key();
        assert_key_matches(key, CLIENT_KEY_PEM);
    }

    // ── TLS scheme detection ──────────────────────────────────────────────────

    #[test]
    fn test_tls_detected_from_https_host() {
        let cfg = Config {
            host: vec!["https://etcd.example.com:2379".to_string()],
            ..Config::default()
        };
        let has_https = cfg.host.iter().any(|h| h.starts_with("https://"));
        let has_http = cfg.host.iter().any(|h| h.starts_with("http://"));
        assert!(has_https);
        assert!(!has_http);
    }

    #[test]
    fn test_tls_not_detected_for_http_host() {
        let cfg = Config::default();
        let has_https = cfg.host.iter().any(|h| h.starts_with("https://"));
        assert!(!has_https);
    }

    #[test]
    fn test_mixed_http_https_hosts_detected() {
        let cfg = Config {
            host: vec![
                "http://etcd1.example.com:2379".to_string(),
                "https://etcd2.example.com:2379".to_string(),
            ],
            ..Config::default()
        };
        let has_https = cfg.host.iter().any(|h| h.starts_with("https://"));
        let has_http = cfg.host.iter().any(|h| h.starts_with("http://"));
        assert!(has_https && has_http);
    }

    // ── connect_client validation (via connect_client) ────────────────────────

    // ── validate_connect_config unit tests ───────────────────────────────────

    #[test]
    fn test_validate_rejects_mixed_schemes() {
        let cfg = Config {
            host: vec![
                "http://etcd1:2379".to_string(),
                "https://etcd2:2379".to_string(),
            ],
            ..Config::default()
        };
        assert_matches!(
            validate_connect_config(&cfg),
            Err(EtcdConfigError::MixedSchemes)
        );
    }

    #[test]
    fn test_validate_rejects_missing_scheme() {
        let cfg = Config {
            host: vec!["127.0.0.1:2379".to_string()],
            ..Config::default()
        };
        assert_matches!(
            validate_connect_config(&cfg),
            Err(EtcdConfigError::MissingScheme(h)) if h == "127.0.0.1:2379"
        );
    }

    #[test]
    fn test_validate_http_ok() {
        let cfg = Config::default();
        assert!(validate_connect_config(&cfg).is_ok());
    }

    #[test]
    fn test_validate_https_ok() {
        let cfg = Config {
            host: vec!["https://etcd:2379".to_string()],
            ..Config::default()
        };
        assert!(validate_connect_config(&cfg).is_ok());
    }

    // ── deserialization ───────────────────────────────────────────────────────

    #[test]
    fn test_tls_deserialize_files() {
        let tls: EtcdTlsConfig = serde_json::from_value(json!({
            "ca_file": CA_CERT_PATH,
            "cert_file": CLIENT_CERT_PATH,
            "key_file": CLIENT_KEY_PATH,
        }))
        .unwrap();
        assert_cert_chain_matches(tls.ca_cert.as_deref().unwrap(), CA_CERT_PEM);
        let client_cert = tls.client_cert.as_ref().unwrap();
        assert_cert_chain_matches(client_cert.certs(), CLIENT_CERT_PEM);
        let key = client_cert.key();
        assert_key_matches(key, CLIENT_KEY_PEM);
        assert!(!tls.insecure_skip_verify);
    }

    #[test]
    fn test_tls_deserialize_strings() {
        let tls: EtcdTlsConfig = serde_json::from_value(json!({
            "ca": CA_CERT_PEM,
            "cert": CLIENT_CERT_PEM,
            "key": CLIENT_KEY_PEM,
        }))
        .unwrap();
        assert_cert_chain_matches(tls.ca_cert.as_deref().unwrap(), CA_CERT_PEM);
        let client_cert = tls.client_cert.as_ref().unwrap();
        assert_cert_chain_matches(client_cert.certs(), CLIENT_CERT_PEM);
        let key = client_cert.key();
        assert_key_matches(key, CLIENT_KEY_PEM);
    }

    #[test]
    fn test_tls_deserialize_mixed_sources() {
        let tls: EtcdTlsConfig = serde_json::from_value(json!({
            "ca_file": CA_CERT_PATH,
            "cert": CLIENT_CERT_PEM,
            "key": CLIENT_KEY_PEM,
        }))
        .unwrap();
        assert_cert_chain_matches(tls.ca_cert.as_deref().unwrap(), CA_CERT_PEM);
        assert_cert_chain_matches(tls.client_cert.as_ref().unwrap().certs(), CLIENT_CERT_PEM);
        assert!(!tls.insecure_skip_verify);
    }

    #[test]
    fn test_tls_deserialize_rejects_partial_inline_mtls() {
        let tls = serde_json::from_value::<EtcdTlsConfig>(json!({
            "cert": CLIENT_CERT_PEM,
        }));
        assert_matches!(
            tls,
            Err(e) if e.to_string().contains("cert and key must both be provided")
        );
    }

    #[test]
    fn test_tls_deserialize_rejects_partial_file_mtls() {
        let tls = serde_json::from_value::<EtcdTlsConfig>(json!({
            "cert_file": CLIENT_CERT_PATH,
        }));
        assert_matches!(
            tls,
            Err(e) if e.to_string().contains("cert and key must both be provided")
        );
    }

    #[test]
    fn test_tls_deserialize_rejects_invalid_inline_pem() {
        let tls = serde_json::from_value::<EtcdTlsConfig>(json!({
            "ca": INVALID_PEM,
        }));
        assert_matches!(
            tls,
            Err(e) if e.to_string().contains("failed to parse ca PEM")
        );
    }

    #[test]
    fn test_tls_deserialize_insecure_only() {
        let tls: EtcdTlsConfig = serde_json::from_value(json!({
            "insecure_skip_verify": true,
        }))
        .unwrap();
        assert!(tls.ca_cert.is_none());
        assert!(tls.client_cert.is_none());
        assert!(tls.insecure_skip_verify);
    }

    #[test]
    fn test_tls_deserialize_empty() {
        let tls: EtcdTlsConfig = serde_json::from_value(json!({})).unwrap();
        assert!(tls.ca_cert.is_none());
        assert!(tls.client_cert.is_none());
        assert!(!tls.insecure_skip_verify);
    }

    #[test]
    fn test_config_deserialize_with_tls_files() {
        let cfg: Config = serde_json::from_value(json!({
            "host": ["https://etcd.example.com:2379"],
            "prefix": "/llmrails",
            "timeout": 30,
            "tls": {"ca_file": CA_CERT_PATH, "insecure_skip_verify": false}
        }))
        .unwrap();
        assert_eq!(cfg.host, vec!["https://etcd.example.com:2379"]);
        let tls = cfg.tls.unwrap();
        assert_cert_chain_matches(tls.ca_cert.as_deref().unwrap(), CA_CERT_PEM);
        assert!(tls.client_cert.is_none());
        assert!(!tls.insecure_skip_verify);
    }

    #[test]
    fn test_config_deserialize_without_tls() {
        let json = r#"{
            "host": ["http://127.0.0.1:2379"],
            "prefix": "/llmrails",
            "timeout": 5
        }"#;
        let cfg: Config = serde_json::from_str(json).unwrap();
        assert!(cfg.tls.is_none());
        assert!(cfg.user.is_none());
        assert!(cfg.password.is_none());
    }

    #[test]
    fn test_config_deserialize_with_tls_strings() {
        let cfg: Config = serde_json::from_value(json!({
            "host": ["https://etcd.example.com:2379"],
            "prefix": "/llmrails",
            "timeout": 30,
            "tls": {
                "ca": CA_CERT_PEM,
                "cert": CLIENT_CERT_PEM,
                "key": CLIENT_KEY_PEM,
            }
        }))
        .unwrap();
        let tls = cfg.tls.unwrap();
        assert_cert_chain_matches(tls.ca_cert.as_deref().unwrap(), CA_CERT_PEM);
        let client_cert = tls.client_cert.as_ref().unwrap();
        assert_cert_chain_matches(client_cert.certs(), CLIENT_CERT_PEM);
        let key = client_cert.key();
        assert_key_matches(key, CLIENT_KEY_PEM);
    }

    // ── reconnect-loop unit tests ─────────────────────────────────────────────
    //
    // Full degraded→live reconnect coverage needs a real etcd server
    // (covered by helm-smoke / manual ops). These tests exercise the
    // pieces we *can* prove without one: the task respects the
    // shutdown signal cleanly, and a connect failure leaves the slot
    // un-modified so subsequent admin reads still route to the disk
    // cache instead of dereferencing a partial-init state.

    fn unreachable_config() -> Config {
        Config {
            // Port 1 is reserved and never bound on a normal host →
            // connect_client returns Err quickly, without waiting on
            // a real network timeout.
            host: vec!["http://127.0.0.1:1".into()],
            prefix: "/test".into(),
            timeout: 1,
            user: None,
            password: None,
            tls: None,
            disk_cache_dir: None,
        }
    }

    #[tokio::test]
    async fn reconnect_loop_exits_on_shutdown_signal() {
        let client_slot: Arc<RwLock<Option<etcd_client::Client>>> =
            Arc::new(RwLock::new(None));
        let supervisor_slot: Arc<Mutex<Option<JoinHandle<()>>>> =
            Arc::new(Mutex::new(None));
        let txs = Arc::new(DashMap::new());
        let shutdown_supervisor = Arc::new(Notify::new());
        let shutdown_reconnect = Arc::new(Notify::new());

        let handle = EtcdConfigProvider::spawn_reconnect_loop(
            client_slot.clone(),
            supervisor_slot,
            txs,
            shutdown_supervisor,
            shutdown_reconnect.clone(),
            unreachable_config(),
        );

        // Let the loop enter its first sleep so the shutdown lands
        // while the select is actively polling .notified().
        tokio::time::sleep(Duration::from_millis(50)).await;
        shutdown_reconnect.notify_one();

        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("reconnect task did not exit within 5s of shutdown")
            .expect("reconnect task panicked");

        // Loop never connected → client slot stays None.
        assert!(
            client_slot.read().unwrap().is_none(),
            "client slot must remain None after failed reconnect attempts",
        );
    }

    #[tokio::test]
    async fn reconnect_loop_keeps_slot_none_on_connect_failure() {
        // Distinct from the shutdown test: confirms that *while* the
        // loop is running and the underlying connect is failing, the
        // client slot is never partially populated. Concurrent
        // admin reads must keep seeing degraded mode (`None`) until
        // a connect actually succeeds.
        let client_slot: Arc<RwLock<Option<etcd_client::Client>>> =
            Arc::new(RwLock::new(None));
        let supervisor_slot: Arc<Mutex<Option<JoinHandle<()>>>> =
            Arc::new(Mutex::new(None));
        let txs = Arc::new(DashMap::new());
        let shutdown_supervisor = Arc::new(Notify::new());
        let shutdown_reconnect = Arc::new(Notify::new());

        let handle = EtcdConfigProvider::spawn_reconnect_loop(
            client_slot.clone(),
            supervisor_slot,
            txs,
            shutdown_supervisor,
            shutdown_reconnect.clone(),
            unreachable_config(),
        );

        // Sample over a window that covers at least one full
        // sleep+connect cycle on the unreachable endpoint.
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert!(
                client_slot.read().unwrap().is_none(),
                "slot must stay None while connect is failing",
            );
        }

        shutdown_reconnect.notify_one();
        let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
    }
}
