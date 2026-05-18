//! Per-job poller + boot replay.
//!
//! Each in-flight batch gets its own tokio task that polls the
//! upstream on capped-exponential backoff, applies the observed
//! state transitions to the store, and exits when the job reaches a
//! terminal state.
//!
//! Shutdown: a `watch::Sender<bool>` is shared across every per-job
//! task. Flipping it from `false` to `true` causes every parked
//! `select-on-sleep` to wake immediately via `Receiver::changed()`.
//! The flag is a watched current-value (not a fire-and-forget
//! notify), so a task that spawns after shutdown was requested still
//! short-circuits on its first `*shutdown_rx.borrow()` check —
//! protecting the same race the gateway's main shutdown path
//! defuses with the same pattern.
//!
//! Crash recovery: the boot path calls [`BatchRuntime::replay_pending`]
//! which loads every non-terminal row from the store and spawns a
//! poller for each. Upstream is the source of truth — even after a
//! several-hour outage, the poller picks up the upstream's current
//! view and the gateway re-mirrors it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use log::{error, info, warn};
use tokio::sync::{Mutex, watch};

use super::adapter::{BatchAdapter, BatchAdapterError};
use super::store::BatchStore;
use super::types::{BatchJob, BatchStatus};
use crate::files::FileStore;
use crate::utils::metrics;

/// First poll-attempt delay. Subsequent delays double until
/// [`MAX_POLL_INTERVAL`].
pub const INITIAL_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Ceiling on per-attempt poll backoff once the job is in_progress.
pub const MAX_POLL_INTERVAL: Duration = Duration::from_secs(120);

/// Hook the runtime uses to materialise a per-provider adapter on
/// demand. The default impl is [`ProviderRegistryFactory`] which
/// pulls from `ResourceRegistry`; tests substitute a `MockFactory`.
pub trait AdapterFactory: Send + Sync {
    fn create(&self, provider: &str) -> Result<Arc<dyn BatchAdapter>, AdapterFactoryError>;
}

/// Outcome of one [`BatchRuntime::poll_once`] step. Exposed so tests
/// can drive the state machine without depending on `tokio::time`
/// paused-clock semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollStep {
    /// Loop should sleep and call `poll_once` again. `reset_attempt`
    /// signals whether to reset backoff (after a successful poll) or
    /// extend it (after a transient failure).
    Continue { reset_attempt: bool },
    /// Loop should exit and the poller unregister itself.
    Exit,
    /// Loop should exit; the job already reached a terminal state and
    /// has been unregistered.
    ExitTerminal,
}

#[derive(Debug, thiserror::Error)]
pub enum AdapterFactoryError {
    #[error("no provider matching {0:?} is configured for batches")]
    NoSuchProvider(String),
    #[error("provider {0:?} is not batch-capable")]
    Unsupported(String),
    #[error("failed to build provider instance for {0:?}: {1}")]
    Build(String, String),
}

/// Backoff schedule the poller follows on a sequence of poll attempts.
/// Attempt 0 → INITIAL_POLL_INTERVAL; each subsequent attempt doubles
/// up to MAX_POLL_INTERVAL.
pub fn poll_backoff(attempt: u32) -> Duration {
    let secs = INITIAL_POLL_INTERVAL.as_secs();
    // Cap shift at 31 so we never overflow u64. In practice attempt
    // is clamped to a much smaller number by the caller.
    let shift = attempt.min(20);
    let scaled = secs.saturating_mul(1u64 << shift);
    let candidate = Duration::from_secs(scaled);
    candidate.min(MAX_POLL_INTERVAL)
}

/// Per-job poller registry + boot-replay orchestrator.
#[derive(Clone)]
pub struct BatchRuntime {
    inner: Arc<RuntimeInner>,
}

struct RuntimeInner {
    store: Arc<BatchStore>,
    factory: Arc<dyn AdapterFactory>,
    /// Optional gateway-side blob store. Set means terminal jobs that
    /// don't carry an upstream-issued `output_file_id` (Anthropic /
    /// Bedrock) get their results pulled via `fetch_results` and
    /// materialised into a gateway-issued file id. `None` skips
    /// materialisation — useful for tests and for the OpenAI
    /// passthrough path where upstream owns the file id.
    files: Option<Arc<dyn FileStore>>,
    handles: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    shutdown_tx: watch::Sender<bool>,
    provider_active_counts: Mutex<HashMap<String, u64>>,
}

impl BatchRuntime {
    pub fn new(store: Arc<BatchStore>, factory: Arc<dyn AdapterFactory>) -> Self {
        Self::with_file_store(store, factory, None)
    }

    /// Construct a runtime with a gateway-side `FileStore`. Terminal
    /// jobs whose adapter doesn't surface an upstream-issued
    /// `output_file_id` will have their results pulled via
    /// `fetch_results` and the parsed JSONL written into `files`.
    pub fn with_file_store(
        store: Arc<BatchStore>,
        factory: Arc<dyn AdapterFactory>,
        files: Option<Arc<dyn FileStore>>,
    ) -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            inner: Arc::new(RuntimeInner {
                store,
                factory,
                files,
                handles: Mutex::new(HashMap::new()),
                shutdown_tx,
                provider_active_counts: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Number of in-flight pollers. Used by admin/metrics surface and
    /// tests that need to know when the runtime has drained.
    pub async fn active(&self) -> usize {
        self.inner.handles.lock().await.len()
    }

    /// Hand a freshly-inserted job to the runtime so it starts
    /// polling. The job is expected to be persisted to the store
    /// already; the caller is the create handler.
    pub async fn track(&self, job: &BatchJob) {
        if job.status.is_terminal() {
            // Already terminal — emit the metric once and skip.
            metrics::record_batch_terminal(&job.provider, job.status.as_str());
            return;
        }
        self.spawn_poller(job.id.clone(), job.provider.clone())
            .await;
    }

    /// Walk the store's active set and spawn a poller for each. Idempotent:
    /// re-attaching to a job that's already being polled is a no-op.
    pub async fn replay_pending(&self) -> anyhow::Result<usize> {
        let active = self.inner.store.list_active().await?;
        let mut spawned = 0usize;
        for job in &active {
            // We never re-spawn a poller for an id we're already
            // tracking. The `track` method guards against this via
            // the handles map.
            let already = self.inner.handles.lock().await.contains_key(&job.id);
            if already {
                continue;
            }
            self.spawn_poller(job.id.clone(), job.provider.clone())
                .await;
            spawned += 1;
        }
        Ok(spawned)
    }

    /// Coordinated shutdown. Sets a watched flag that every per-job
    /// task observes both inside its select-on-sleep AND on
    /// re-entry — so even tasks that spawn racily after this call
    /// short-circuit on the next poll iteration. Returns once all
    /// existing handles have completed. Idempotent.
    pub async fn shutdown(&self) {
        // Permanent flip — the watch channel remembers the current
        // value so even tasks polling for the first time after this
        // call see `true`.
        let _ = self.inner.shutdown_tx.send(true);
        let handles: Vec<_> = self.inner.handles.lock().await.drain().collect();
        for (_, h) in handles {
            // We do not propagate panics — the supervisor inside the
            // poller already accounts for them via the
            // background_task_panics_total counter.
            let _ = h.await;
        }
    }

    async fn spawn_poller(&self, job_id: String, provider: String) {
        let mut handles = self.inner.handles.lock().await;
        if handles.contains_key(&job_id) {
            return;
        }
        // Bump the active gauge for this provider.
        let mut counts = self.inner.provider_active_counts.lock().await;
        let entry = counts.entry(provider.clone()).or_insert(0);
        *entry = entry.saturating_add(1);
        metrics::set_batch_jobs_active(&provider, *entry);
        drop(counts);

        let runtime = self.clone();
        let job_for_task = job_id.clone();
        let handle = tokio::spawn(async move {
            runtime.poll_loop(job_for_task).await;
        });
        handles.insert(job_id, handle);
    }

    async fn poll_loop(&self, job_id: String) {
        let mut attempt: u32 = 0;
        let mut shutdown_rx = self.inner.shutdown_tx.subscribe();
        // Short-circuit if shutdown was already requested before this
        // task got polled for the first time.
        if *shutdown_rx.borrow() {
            self.unregister(&job_id, None).await;
            return;
        }
        loop {
            let delay = poll_backoff(attempt);
            // Wait for either the backoff or shutdown.
            tokio::select! {
                _ = tokio::time::sleep(delay) => {},
                _ = shutdown_rx.changed() => {
                    self.unregister(&job_id, None).await;
                    return;
                }
            }
            if *shutdown_rx.borrow() {
                self.unregister(&job_id, None).await;
                return;
            }
            match self.poll_once(&job_id).await {
                PollStep::Continue { reset_attempt } => {
                    if reset_attempt {
                        attempt = 0;
                    } else {
                        attempt = attempt.saturating_add(1);
                    }
                }
                PollStep::Exit => {
                    self.unregister(&job_id, None).await;
                    return;
                }
                PollStep::ExitTerminal => return,
            }
        }
    }

    /// One step of the poll loop, factored out so tests can drive
    /// the state machine deterministically without depending on
    /// `tokio::time` paused-clock semantics. Returns the loop's
    /// follow-up action.
    pub async fn poll_once(&self, job_id: &str) -> PollStep {
        // Re-load the job each iteration so a Cancelling intent
        // written by the cancel handler races cleanly.
        let job = match self.inner.store.get(job_id).await {
            Ok(Some(j)) => j,
            Ok(None) => {
                warn!("batch poller: job {job_id} vanished from store; dropping task");
                return PollStep::Exit;
            }
            Err(err) => {
                error!("batch poller: store get failed for {job_id}: {err:#}");
                return PollStep::Continue {
                    reset_attempt: false,
                };
            }
        };
        if job.status.is_terminal() {
            self.unregister(job_id, Some(&job)).await;
            return PollStep::ExitTerminal;
        }
        let adapter = match self.inner.factory.create(&job.provider) {
            Ok(a) => a,
            Err(err) => {
                error!(
                    "batch poller: no adapter for provider {provider:?}: {err}; \
                     marking job {job_id} failed",
                    provider = job.provider
                );
                if let Err(e) = self.fail_job(job.clone(), err.to_string()).await {
                    error!("batch poller: failed to persist fail-transition for {job_id}: {e:#}");
                }
                return PollStep::Exit;
            }
        };
        match adapter.poll(&job).await {
            Ok(outcome) => {
                metrics::record_batch_poll(&job.provider, "success");
                if let Err(err) = self.apply_outcome(job, outcome).await {
                    error!("batch poller: failed to persist outcome for {job_id}: {err:#}");
                }
                // After apply_outcome the job may have moved to
                // terminal; re-check by polling the store. We avoid
                // the extra get by inspecting the in-memory copy
                // returned from apply_outcome — but it consumed it.
                // Cheap fallback: peek again.
                if let Ok(Some(j)) = self.inner.store.get(job_id).await
                    && j.status.is_terminal()
                {
                    return PollStep::ExitTerminal;
                }
                PollStep::Continue {
                    reset_attempt: true,
                }
            }
            Err(BatchAdapterError::Transient(msg)) => {
                metrics::record_batch_poll(&job.provider, "transient_failure");
                warn!("batch poller: transient failure on {job_id}: {msg}");
                PollStep::Continue {
                    reset_attempt: false,
                }
            }
            Err(BatchAdapterError::Hard(msg)) => {
                metrics::record_batch_poll(&job.provider, "hard_failure");
                error!("batch poller: hard failure on {job_id}: {msg}");
                if let Err(err) = self.fail_job(job.clone(), msg).await {
                    error!("batch poller: failed to persist hard-fail for {job_id}: {err:#}");
                }
                PollStep::Exit
            }
            Err(BatchAdapterError::Unsupported) => {
                // Adapter can't poll this job — exit so we don't
                // pin a tokio task forever spinning on Unsupported.
                metrics::record_batch_poll(&job.provider, "unsupported");
                info!("batch poller: poll unsupported by adapter for {job_id}; detaching");
                PollStep::Exit
            }
        }
    }

    async fn apply_outcome(
        &self,
        mut job: BatchJob,
        outcome: super::adapter::PollOutcome,
    ) -> anyhow::Result<()> {
        let provider = job.provider.clone();
        let job_id = job.id.clone();
        let previous_status = job.status;
        job.request_counts = outcome.request_counts;
        if let Some(out) = outcome.output_file_id {
            job.output_file_id = Some(out);
        }
        if let Some(err) = outcome.error_file_id {
            job.error_file_id = Some(err);
        }
        if outcome.status != previous_status {
            // transition() rejects illegal moves. Bubble the
            // mismatch so observability sees it but don't kill the
            // poller — next iteration may observe a legal status.
            if let Err(e) = job.transition(outcome.status, SystemTime::now()) {
                warn!(
                    "batch poller: upstream status {observed:?} not reachable from {previous:?} on {job_id}: {e}",
                    observed = outcome.status,
                    previous = previous_status,
                );
                return Ok(());
            }
        } else {
            job.updated_at = SystemTime::now();
        }
        // Materialise outputs for terminal jobs whose adapter doesn't
        // surface an upstream-issued output_file_id (Anthropic /
        // Bedrock). OpenAI passthrough leaves output_file_id set on
        // the outcome — skip when that's already present.
        if job.status == BatchStatus::Completed
            && job.output_file_id.is_none()
            && self.inner.files.is_some()
            && let Err(e) = self.materialise_outputs(&mut job).await
        {
            warn!(
                "batch poller: materialise outputs failed for {job_id}: {e:#}; \
                 keeping job terminal without an output_file_id"
            );
        }
        self.inner.store.update(job.clone()).await?;
        if job.status.is_terminal() {
            self.unregister(&job_id, Some(&job)).await;
        }
        // Touch a no-op so `provider` participates in the borrow
        // hierarchy without unused-variable lint.
        let _ = provider;
        Ok(())
    }

    /// Pull the upstream results via the adapter and write them into
    /// the gateway's blob store, populating `job.output_file_id` and
    /// (if present) `job.error_file_id`. Best-effort: a failure here
    /// leaves the job in `Completed` without an output id but doesn't
    /// poison the row.
    async fn materialise_outputs(&self, job: &mut BatchJob) -> anyhow::Result<()> {
        let Some(files) = self.inner.files.clone() else {
            return Ok(());
        };
        let adapter =
            self.inner.factory.create(&job.provider).map_err(|e| {
                anyhow::anyhow!("materialise: build adapter for {}: {e}", job.provider)
            })?;
        let results = match adapter.fetch_results(job).await {
            Ok(r) => r,
            Err(BatchAdapterError::Unsupported) => return Ok(()),
            Err(e) => return Err(anyhow::anyhow!("fetch_results: {e}")),
        };
        // Render outputs as JSONL — one line per BatchResultLine, in
        // the gateway's `{custom_id, response, error?}` shape. Keeps
        // the on-disk format consistent across adapters.
        let mut out = Vec::new();
        for line in &results.output {
            let envelope = serde_json::json!({
                "custom_id": line.custom_id,
                "response": {
                    "status_code": line.response_status,
                    "body": line.response_body,
                },
            });
            serde_json::to_writer(&mut out, &envelope)?;
            out.push(b'\n');
        }
        if !out.is_empty() {
            let obj = files
                .put(
                    format!("{}-output.jsonl", job.id),
                    "batch_output".to_string(),
                    bytes::Bytes::from(out),
                    Some(job.api_key_id.clone()),
                )
                .await
                .map_err(|e| anyhow::anyhow!("write output blob: {e}"))?;
            job.output_file_id = Some(obj.id);
        }
        if !results.errors.is_empty() {
            let mut errs = Vec::new();
            for e in &results.errors {
                serde_json::to_writer(&mut errs, e)?;
                errs.push(b'\n');
            }
            let obj = files
                .put(
                    format!("{}-errors.jsonl", job.id),
                    "batch_output".to_string(),
                    bytes::Bytes::from(errs),
                    Some(job.api_key_id.clone()),
                )
                .await
                .map_err(|e| anyhow::anyhow!("write error blob: {e}"))?;
            job.error_file_id = Some(obj.id);
        }
        Ok(())
    }

    async fn fail_job(&self, mut job: BatchJob, _msg: String) -> anyhow::Result<()> {
        let now = SystemTime::now();
        let _ = job.transition(BatchStatus::Failed, now);
        self.inner.store.update(job).await
    }

    /// Drop a job from the poller registry and emit terminal metrics
    /// if the job actually finished. `job` is `Some` when the caller
    /// has a fresh view; `None` when the job vanished or we're
    /// shutting down without a final observation.
    async fn unregister(&self, job_id: &str, job: Option<&BatchJob>) {
        let mut handles = self.inner.handles.lock().await;
        handles.remove(job_id);
        drop(handles);
        // Lookup provider — prefer the passed-in job (avoids a store
        // round-trip); fall back to the store; fall back to skipping
        // the gauge update if neither is available.
        let provider_opt = match job {
            Some(j) => Some(j.provider.clone()),
            None => self
                .inner
                .store
                .get(job_id)
                .await
                .ok()
                .flatten()
                .map(|j| j.provider),
        };
        if let Some(provider) = provider_opt.clone() {
            let mut counts = self.inner.provider_active_counts.lock().await;
            let count = counts.entry(provider.clone()).or_insert(0);
            *count = count.saturating_sub(1);
            metrics::set_batch_jobs_active(&provider, *count);
        }
        if let (Some(j), Some(provider)) = (job, provider_opt)
            && j.status.is_terminal()
        {
            metrics::record_batch_terminal(&provider, j.status.as_str());
            if let Ok(elapsed) = j
                .updated_at
                .duration_since(j.created_at)
                .map(|d| d.as_secs_f64())
            {
                metrics::observe_batch_job_duration(&provider, j.status.as_str(), elapsed);
            }
        }
    }
}

/// Concrete [`AdapterFactory`] backed by the running gateway's
/// resource registry.
pub struct ProviderRegistryFactory {
    gateway: Arc<crate::gateway::Gateway>,
    resources: Arc<crate::config::entities::ResourceRegistry>,
}

impl ProviderRegistryFactory {
    pub fn new(
        gateway: Arc<crate::gateway::Gateway>,
        resources: Arc<crate::config::entities::ResourceRegistry>,
    ) -> Self {
        Self { gateway, resources }
    }
}

/// Extract Bedrock batch config from a provider registry entry.
/// Returns `None` for non-Bedrock providers or Bedrock providers
/// without a `batch:` block. Keeps the match on `ProviderConfig`
/// localized to the batch module so adding a new batch-capable
/// provider doesn't ripple into unrelated files.
fn bedrock_batch_config_from_entry(
    entry: &crate::config::entities::ResourceEntry<crate::config::entities::providers::Provider>,
) -> Option<llmrails_core::providers::bedrock::BedrockBatchConfig> {
    use crate::config::entities::providers::ProviderConfig;
    match &entry.provider {
        // Box deref: `.batch: Option<Box<BedrockBatchConfig>>` —
        // unbox via `*` then clone the inner value so the caller
        // owns it without holding the entry borrow.
        ProviderConfig::Bedrock(c) => c.batch.as_deref().cloned(),
        _ => None,
    }
}

impl AdapterFactory for ProviderRegistryFactory {
    fn create(&self, provider: &str) -> Result<Arc<dyn BatchAdapter>, AdapterFactoryError> {
        let providers = self.resources.providers.list();
        let entry = providers
            .values()
            .find(|p| p.id == provider || p.name == provider || p.provider_type() == provider)
            .cloned()
            .ok_or_else(|| AdapterFactoryError::NoSuchProvider(provider.to_string()))?;
        let provider_type = entry.provider_type().to_string();
        let instance =
            crate::proxy::provider::create_provider_instance(self.gateway.as_ref(), &entry)
                .map_err(|e| AdapterFactoryError::Build(provider.to_string(), e.to_string()))?;
        match provider_type.as_str() {
            "openai" => Ok(Arc::new(super::openai::OpenAiBatchAdapter::new(
                self.gateway.clone(),
                instance,
            ))),
            "anthropic" => {
                // The runtime factory builds a poll/cancel-only
                // Anthropic adapter — submission needs inline bytes
                // that the handler reads from the FileStore. The
                // create handler wires its own bytes-bearing adapter
                // for the submit call; the poller calls this
                // factory-built one for status updates where input
                // isn't needed.
                Ok(Arc::new(
                    super::anthropic::AnthropicMessageBatchesAdapter::new(
                        self.gateway.clone(),
                        instance,
                    ),
                ))
            }
            "bedrock" => {
                // Bedrock additionally requires a per-provider
                // `batch:` block carrying the customer S3 buckets +
                // role ARN. Without it we can't construct the
                // adapter — `/v1/batches` calls targeting this
                // provider fail fast with a clear error so the
                // operator notices the misconfig at submit time.
                let batch_cfg = bedrock_batch_config_from_entry(&entry).ok_or_else(|| {
                    AdapterFactoryError::Build(
                        provider.to_string(),
                        "bedrock provider missing `batch` config block — set \
                         `s3_input_bucket`, `s3_output_bucket`, `s3_role_arn`, \
                         and `model_id` on the provider definition"
                            .to_string(),
                    )
                })?;
                let adapter =
                    super::bedrock::BedrockBatchAdapter::try_from_instance(&instance, batch_cfg)
                        .map_err(|e| {
                            AdapterFactoryError::Build(provider.to_string(), e.to_string())
                        })?;
                Ok(Arc::new(adapter))
            }
            other => Err(AdapterFactoryError::Unsupported(other.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use async_trait::async_trait;

    use super::*;
    use crate::batches::adapter::{BatchResults, PollOutcome, SubmitOutcome};
    use crate::batches::types::{BatchEndpoint, CompletionWindow, RequestCounts};

    #[test]
    fn backoff_doubles_then_clamps() {
        assert_eq!(poll_backoff(0), Duration::from_secs(5));
        assert_eq!(poll_backoff(1), Duration::from_secs(10));
        assert_eq!(poll_backoff(2), Duration::from_secs(20));
        assert_eq!(poll_backoff(3), Duration::from_secs(40));
        assert_eq!(poll_backoff(4), Duration::from_secs(80));
        // 5 → 160s would overshoot; clamps to MAX_POLL_INTERVAL.
        assert_eq!(poll_backoff(5), MAX_POLL_INTERVAL);
        // Very high attempts: still clamped, no overflow.
        assert_eq!(poll_backoff(50), MAX_POLL_INTERVAL);
    }

    struct ScriptedAdapter {
        observations: Vec<PollOutcome>,
        call_count: AtomicU32,
    }

    impl ScriptedAdapter {
        fn new(observations: Vec<PollOutcome>) -> Self {
            Self {
                observations,
                call_count: AtomicU32::new(0),
            }
        }
    }

    #[async_trait]
    impl BatchAdapter for ScriptedAdapter {
        async fn submit(&self, _job: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError> {
            Err(BatchAdapterError::Unsupported)
        }

        async fn poll(&self, _job: &BatchJob) -> Result<PollOutcome, BatchAdapterError> {
            let n = self.call_count.fetch_add(1, Ordering::SeqCst) as usize;
            let idx = n.min(self.observations.len().saturating_sub(1));
            Ok(self.observations[idx].clone())
        }

        async fn cancel(&self, _job: &BatchJob) -> Result<(), BatchAdapterError> {
            Ok(())
        }

        async fn fetch_results(&self, _job: &BatchJob) -> Result<BatchResults, BatchAdapterError> {
            Err(BatchAdapterError::Unsupported)
        }
    }

    struct StaticFactory(Arc<dyn BatchAdapter>);

    impl AdapterFactory for StaticFactory {
        fn create(&self, _: &str) -> Result<Arc<dyn BatchAdapter>, AdapterFactoryError> {
            Ok(self.0.clone())
        }
    }

    fn sample_job(id: &str) -> BatchJob {
        let now = SystemTime::UNIX_EPOCH;
        BatchJob {
            id: id.to_string(),
            upstream_id: Some("upstream-x".into()),
            provider: "openai".into(),
            api_key_id: "key-1".into(),
            endpoint: BatchEndpoint::ChatCompletions,
            completion_window: CompletionWindow::default(),
            input_file_id: "file-up".into(),
            output_file_id: None,
            error_file_id: None,
            status: BatchStatus::Validating,
            request_counts: RequestCounts::default(),
            metadata: None,
            created_at: now,
            updated_at: now,
            in_progress_at: None,
            finalizing_at: None,
            completed_at: None,
            failed_at: None,
            cancelling_at: None,
            cancelled_at: None,
            expired_at: None,
            expires_at: now + Duration::from_secs(86_400),
            errors: Vec::new(),
        }
    }

    #[tokio::test]
    async fn poll_once_advances_through_completion() {
        let store = Arc::new(BatchStore::open_memory().unwrap());
        let job = sample_job("job-a");
        store.insert(job.clone()).await.unwrap();

        let adapter = Arc::new(ScriptedAdapter::new(vec![
            PollOutcome {
                status: BatchStatus::InProgress,
                request_counts: RequestCounts {
                    total: 10,
                    completed: 0,
                    failed: 0,
                },
                output_file_id: None,
                error_file_id: None,
            },
            PollOutcome {
                status: BatchStatus::Finalizing,
                request_counts: RequestCounts {
                    total: 10,
                    completed: 8,
                    failed: 0,
                },
                output_file_id: None,
                error_file_id: None,
            },
            PollOutcome {
                status: BatchStatus::Completed,
                request_counts: RequestCounts {
                    total: 10,
                    completed: 10,
                    failed: 0,
                },
                output_file_id: Some("file-out".into()),
                error_file_id: None,
            },
        ]));
        let factory = Arc::new(StaticFactory(adapter.clone() as Arc<dyn BatchAdapter>));
        let runtime = BatchRuntime::new(store.clone(), factory);

        // First step: Validating -> InProgress.
        let step = runtime.poll_once("job-a").await;
        assert_eq!(
            step,
            PollStep::Continue {
                reset_attempt: true
            }
        );
        assert_eq!(
            store.get("job-a").await.unwrap().unwrap().status,
            BatchStatus::InProgress
        );

        // Second step: InProgress -> Finalizing.
        let step = runtime.poll_once("job-a").await;
        assert_eq!(
            step,
            PollStep::Continue {
                reset_attempt: true
            }
        );
        assert_eq!(
            store.get("job-a").await.unwrap().unwrap().status,
            BatchStatus::Finalizing
        );

        // Third step: Finalizing -> Completed. The poll_once helper
        // recognises the terminal outcome and returns ExitTerminal.
        let step = runtime.poll_once("job-a").await;
        assert_eq!(step, PollStep::ExitTerminal);
        let loaded = store.get("job-a").await.unwrap().unwrap();
        assert_eq!(loaded.status, BatchStatus::Completed);
        assert_eq!(loaded.output_file_id.as_deref(), Some("file-out"));
        assert_eq!(adapter.call_count.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn poll_once_exits_on_unsupported() {
        struct AlwaysUnsupported;
        #[async_trait]
        impl BatchAdapter for AlwaysUnsupported {
            async fn submit(&self, _: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
            async fn poll(&self, _: &BatchJob) -> Result<PollOutcome, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
            async fn cancel(&self, _: &BatchJob) -> Result<(), BatchAdapterError> {
                Ok(())
            }
            async fn fetch_results(&self, _: &BatchJob) -> Result<BatchResults, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
        }
        let store = Arc::new(BatchStore::open_memory().unwrap());
        let job = sample_job("job-b");
        store.insert(job.clone()).await.unwrap();
        let factory = Arc::new(StaticFactory(
            Arc::new(AlwaysUnsupported) as Arc<dyn BatchAdapter>
        ));
        let runtime = BatchRuntime::new(store.clone(), factory);
        let step = runtime.poll_once("job-b").await;
        assert_eq!(step, PollStep::Exit);
        let loaded = store.get("job-b").await.unwrap().expect("row");
        // Unsupported is not auto-fail: the job stays where it was.
        assert_eq!(loaded.status, BatchStatus::Validating);
    }

    #[tokio::test]
    async fn poll_once_marks_failed_on_hard_error() {
        struct AlwaysHard;
        #[async_trait]
        impl BatchAdapter for AlwaysHard {
            async fn submit(&self, _: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
            async fn poll(&self, _: &BatchJob) -> Result<PollOutcome, BatchAdapterError> {
                Err(BatchAdapterError::Hard("upstream said no".into()))
            }
            async fn cancel(&self, _: &BatchJob) -> Result<(), BatchAdapterError> {
                Ok(())
            }
            async fn fetch_results(&self, _: &BatchJob) -> Result<BatchResults, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
        }
        let store = Arc::new(BatchStore::open_memory().unwrap());
        // The poller can only transition into Failed from states
        // that allow it. Make the job already in_progress so we
        // exercise the in_progress→failed path explicitly.
        let mut job = sample_job("job-c");
        job.status = BatchStatus::InProgress;
        job.in_progress_at = Some(job.created_at);
        store.insert(job.clone()).await.unwrap();
        let factory = Arc::new(StaticFactory(Arc::new(AlwaysHard) as Arc<dyn BatchAdapter>));
        let runtime = BatchRuntime::new(store.clone(), factory);
        let step = runtime.poll_once("job-c").await;
        assert_eq!(step, PollStep::Exit);
        let loaded = store.get("job-c").await.unwrap().expect("row");
        assert_eq!(loaded.status, BatchStatus::Failed);
    }

    #[tokio::test]
    async fn poll_once_continues_on_transient_with_no_reset() {
        // Transient adapter errors must NOT mark the job failed —
        // the poller backs off and retries on the next iteration.
        // The PollStep returned tells the outer loop to extend the
        // backoff (reset_attempt: false) rather than start fresh.
        struct AlwaysTransient;
        #[async_trait]
        impl BatchAdapter for AlwaysTransient {
            async fn submit(&self, _: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
            async fn poll(&self, _: &BatchJob) -> Result<PollOutcome, BatchAdapterError> {
                Err(BatchAdapterError::Transient("503 from upstream".into()))
            }
            async fn cancel(&self, _: &BatchJob) -> Result<(), BatchAdapterError> {
                Ok(())
            }
            async fn fetch_results(&self, _: &BatchJob) -> Result<BatchResults, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
        }
        let store = Arc::new(BatchStore::open_memory().unwrap());
        let mut job = sample_job("job-trans");
        job.status = BatchStatus::InProgress;
        job.in_progress_at = Some(job.created_at);
        store.insert(job.clone()).await.unwrap();
        let factory = Arc::new(StaticFactory(
            Arc::new(AlwaysTransient) as Arc<dyn BatchAdapter>
        ));
        let runtime = BatchRuntime::new(store.clone(), factory);
        let step = runtime.poll_once("job-trans").await;
        assert_eq!(
            step,
            PollStep::Continue {
                reset_attempt: false
            }
        );
        // Job state must be unchanged.
        let loaded = store.get("job-trans").await.unwrap().expect("row");
        assert_eq!(loaded.status, BatchStatus::InProgress);
    }

    #[tokio::test]
    async fn replay_pending_spawns_only_for_active_rows() {
        let store = Arc::new(BatchStore::open_memory().unwrap());
        let mut a = sample_job("a");
        let mut b = sample_job("b");
        let mut c = sample_job("c");
        a.status = BatchStatus::Validating;
        b.status = BatchStatus::Completed;
        c.status = BatchStatus::InProgress;
        c.in_progress_at = Some(c.created_at);
        for j in [&a, &b, &c] {
            store.insert(j.clone()).await.unwrap();
        }
        // Adapter never resolves — replay should still spawn the
        // pollers; we verify the count of spawned tasks and rely on
        // the test runtime dropping them at end-of-scope. (Asserting
        // active drains to 0 via shutdown is covered in
        // shutdown_drains_pollers, which avoids the SleepyAdapter
        // race entirely.)
        struct SleepyAdapter;
        #[async_trait]
        impl BatchAdapter for SleepyAdapter {
            async fn submit(&self, _: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
            async fn poll(&self, _: &BatchJob) -> Result<PollOutcome, BatchAdapterError> {
                std::future::pending().await
            }
            async fn cancel(&self, _: &BatchJob) -> Result<(), BatchAdapterError> {
                Ok(())
            }
            async fn fetch_results(&self, _: &BatchJob) -> Result<BatchResults, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
        }
        let factory = Arc::new(StaticFactory(
            Arc::new(SleepyAdapter) as Arc<dyn BatchAdapter>
        ));
        let runtime = BatchRuntime::new(store.clone(), factory);
        let spawned = runtime.replay_pending().await.unwrap();
        // a + c are active; b is terminal and skipped.
        assert_eq!(spawned, 2);
        assert_eq!(runtime.active().await, 2);
    }

    #[tokio::test]
    async fn terminal_completion_materialises_outputs_into_filestore() {
        // Anthropic/Bedrock path: adapter returns Completed without
        // an upstream output_file_id; the runtime calls fetch_results
        // and writes the parsed JSONL into the FileStore.
        use crate::batches::adapter::BatchResultLine;
        struct ResultsAdapter;
        #[async_trait]
        impl BatchAdapter for ResultsAdapter {
            async fn submit(&self, _: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
            async fn poll(&self, _: &BatchJob) -> Result<PollOutcome, BatchAdapterError> {
                Ok(PollOutcome {
                    status: BatchStatus::Completed,
                    request_counts: RequestCounts {
                        total: 2,
                        completed: 2,
                        failed: 0,
                    },
                    output_file_id: None,
                    error_file_id: None,
                })
            }
            async fn cancel(&self, _: &BatchJob) -> Result<(), BatchAdapterError> {
                Ok(())
            }
            async fn fetch_results(&self, _: &BatchJob) -> Result<BatchResults, BatchAdapterError> {
                Ok(BatchResults {
                    output: vec![
                        BatchResultLine {
                            custom_id: "a".into(),
                            response_status: 200,
                            response_body: serde_json::json!({"choices": []}),
                            error: None,
                        },
                        BatchResultLine {
                            custom_id: "b".into(),
                            response_status: 200,
                            response_body: serde_json::json!({"choices": []}),
                            error: None,
                        },
                    ],
                    errors: Vec::new(),
                })
            }
        }
        let store = Arc::new(BatchStore::open_memory().unwrap());
        let mut job = sample_job("job-mat");
        // The state machine restricts Completed entries to Finalizing
        // or Cancelling sources; put the row in Finalizing so the
        // transition is legal under poll_once.
        job.status = BatchStatus::Finalizing;
        job.finalizing_at = Some(job.created_at);
        store.insert(job.clone()).await.unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let files: Arc<dyn FileStore> =
            Arc::new(crate::files::LocalFileStore::new(tmp.path()).unwrap());
        let factory = Arc::new(StaticFactory(
            Arc::new(ResultsAdapter) as Arc<dyn BatchAdapter>
        ));
        let runtime = BatchRuntime::with_file_store(store.clone(), factory, Some(files.clone()));

        let step = runtime.poll_once("job-mat").await;
        assert_eq!(step, PollStep::ExitTerminal);

        let loaded = store.get("job-mat").await.unwrap().unwrap();
        assert_eq!(loaded.status, BatchStatus::Completed);
        let file_id = loaded
            .output_file_id
            .as_deref()
            .expect("output_file_id materialised");
        // FileStore must contain the gateway-shaped JSONL with both
        // lines, in `{custom_id, response{status_code,body}}` form.
        let bytes = files.content(file_id).await.unwrap();
        let body = std::str::from_utf8(&bytes).unwrap();
        let mut lines = body.lines();
        let l1: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(l1["custom_id"], "a");
        assert_eq!(l1["response"]["status_code"], 200);
        let l2: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(l2["custom_id"], "b");
    }

    #[tokio::test]
    async fn terminal_completion_skips_materialisation_when_upstream_id_present() {
        // OpenAI passthrough path: outcome already carries
        // output_file_id (upstream-owned). The materialisation step
        // must short-circuit so we don't double-write.
        struct UpstreamFileAdapter;
        #[async_trait]
        impl BatchAdapter for UpstreamFileAdapter {
            async fn submit(&self, _: &BatchJob) -> Result<SubmitOutcome, BatchAdapterError> {
                Err(BatchAdapterError::Unsupported)
            }
            async fn poll(&self, _: &BatchJob) -> Result<PollOutcome, BatchAdapterError> {
                Ok(PollOutcome {
                    status: BatchStatus::Completed,
                    request_counts: RequestCounts {
                        total: 1,
                        completed: 1,
                        failed: 0,
                    },
                    output_file_id: Some("file-upstream-owned".into()),
                    error_file_id: None,
                })
            }
            async fn cancel(&self, _: &BatchJob) -> Result<(), BatchAdapterError> {
                Ok(())
            }
            async fn fetch_results(&self, _: &BatchJob) -> Result<BatchResults, BatchAdapterError> {
                // Should NEVER be reached on the OpenAI path.
                panic!("fetch_results must not be called when output_file_id is upstream-supplied");
            }
        }
        let store = Arc::new(BatchStore::open_memory().unwrap());
        let mut job = sample_job("job-passthrough");
        job.status = BatchStatus::Finalizing;
        job.finalizing_at = Some(job.created_at);
        store.insert(job.clone()).await.unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let files: Arc<dyn FileStore> =
            Arc::new(crate::files::LocalFileStore::new(tmp.path()).unwrap());
        let factory = Arc::new(StaticFactory(
            Arc::new(UpstreamFileAdapter) as Arc<dyn BatchAdapter>
        ));
        let runtime = BatchRuntime::with_file_store(store.clone(), factory, Some(files));
        let _ = runtime.poll_once("job-passthrough").await;
        let loaded = store.get("job-passthrough").await.unwrap().unwrap();
        assert_eq!(
            loaded.output_file_id.as_deref(),
            Some("file-upstream-owned")
        );
    }
}
