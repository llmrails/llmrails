use metrics::{Counter, Unit, counter, describe_counter, describe_gauge, describe_histogram};

#[derive(Clone, Copy)]
pub struct MetricDef {
    pub key: &'static str,
    pub description: &'static str,
    pub unit: Unit,
}

pub const REQUEST_COUNT_KEY: &str = "llmrails_request_count";
pub const TOKEN_COUNT_KEY: &str = "llmrails_token_count";
pub const REQUEST_LATENCY_KEY: &str = "llmrails_request_latency";
pub const LLM_LATENCY_KEY: &str = "llmrails_core_latency";
pub const LLM_FIRST_TOKEN_LATENCY_KEY: &str = "llmrails_core_first_token_latency";
pub const LLM_INTER_TOKEN_LATENCY_KEY: &str = "llmrails_core_inter_token_latency";
pub const LLM_COST_USD_KEY: &str = "llmrails_core_request_cost_usd";
pub const PROXY_OVERHEAD_KEY: &str = "llmrails_proxy_overhead";

pub const RATELIMIT_THROTTLED_KEY: &str = "llmrails_ratelimit_throttled_total";
pub const RATELIMIT_CONSUMPTION_PCT_KEY: &str = "llmrails_ratelimit_consumption_pct";

pub const BACKGROUND_TASK_PANICS_KEY: &str = "llmrails_background_task_panics_total";
pub const GATEWAY_PROVIDER_CLIENTS_KEY: &str = "llmrails_gateway_provider_clients_total";
pub const CACHE_LOOKUP_KEY: &str = "llmrails_cache_lookup_total";
pub const CACHE_EVICTIONS_KEY: &str = "llmrails_cache_evictions_total";
pub const UPSTREAM_ATTEMPT_KEY: &str = "llmrails_upstream_attempt_total";

pub const MULTIMODAL_RESOLVE_TOTAL_KEY: &str = "llmrails_multimodal_resolve_total";
pub const MULTIMODAL_INLINED_BYTES_KEY: &str = "llmrails_multimodal_inlined_bytes_total";
pub const MULTIMODAL_RESOLVE_DURATION_KEY: &str = "llmrails_multimodal_resolve_duration_seconds";

pub const BATCH_JOBS_TOTAL_KEY: &str = "llmrails_batch_jobs_total";
pub const BATCH_JOBS_ACTIVE_KEY: &str = "llmrails_batch_jobs_active";
pub const BATCH_POLL_TOTAL_KEY: &str = "llmrails_batch_poll_total";
pub const BATCH_JOB_DURATION_KEY: &str = "llmrails_batch_job_duration_seconds";

pub const CACHE_SEMANTIC_LOOKUP_KEY: &str = "llmrails_cache_semantic_lookup_total";
pub const CACHE_SEMANTIC_SIMILARITY_KEY: &str = "llmrails_cache_semantic_similarity";
pub const CACHE_SEMANTIC_EMBED_DURATION_KEY: &str =
    "llmrails_cache_semantic_embed_duration_seconds";

/// Stable outcome label values for [`record_upstream_attempt`]. New
/// values can be added without breaking dashboards because consumers
/// always group by `outcome` rather than enumerate exhaustively.
pub const OUTCOME_SUCCESS: &str = "success";
pub const OUTCOME_TIMEOUT: &str = "timeout";

/// Record one upstream-call attempt. The four labels combine to
/// roughly `providers × models × outcomes × attempts`; in practice
/// providers (~20) × models (~100) × outcomes (~6) × attempts (~5) =
/// 60K series at the high end, well within budget for a single
/// gateway. Label string allocations are accepted per-call: the inner
/// `metrics::counter!` macro caches the registered Counter handle by
/// labels, so steady-state writes don't keep hashing.
pub fn record_upstream_attempt(
    provider: &str,
    model: &str,
    outcome: &'static str,
    attempt_idx: usize,
) {
    metrics::counter!(
        UPSTREAM_ATTEMPT_KEY,
        "provider" => provider.to_string(),
        "model" => model.to_string(),
        "outcome" => outcome,
        "attempt_idx" => attempt_idx.to_string(),
    )
    .increment(1);
}

/// Counter incremented every time a supervised background task panics.
/// Label `task` carries the supervisor-assigned name so dashboards can
/// alert on per-subsystem failure rate. Cardinality is bounded to the
/// fixed set of names defined at the call sites — currently 4.
pub fn background_task_panics_total(task: &'static str) -> Counter {
    counter!(BACKGROUND_TASK_PANICS_KEY, "task" => task)
}

/// One multimodal resolution attempt — `file:<id>` lookup or external
/// URL fetch. `kind` is bounded at the call site
/// (`file_id` | `http_url`) and `result` is one of:
/// `success` | `cache_hit` | `not_found` | `forbidden` | `too_large`
/// | `blocked` | `fetch_failed` | `storage_error` | `refs_disabled`.
/// Cardinality: 2 × 9 = 18, fixed.
pub fn record_multimodal_resolve(kind: &'static str, result: &'static str) {
    metrics::counter!(
        MULTIMODAL_RESOLVE_TOTAL_KEY,
        "kind" => kind,
        "result" => result,
    )
    .increment(1);
}

/// Increment the terminal-status counter for a batch job. Called by
/// the poller exactly once per job, on the transition into a terminal
/// state. `provider` cardinality is bounded by the configured
/// provider set (~5); `terminal_status` cardinality is fixed at 4.
pub fn record_batch_terminal(provider: &str, terminal_status: &'static str) {
    metrics::counter!(
        BATCH_JOBS_TOTAL_KEY,
        "provider" => provider.to_string(),
        "terminal_status" => terminal_status,
    )
    .increment(1);
}

/// Increment the per-poll observation counter. `result` is bounded:
/// `success` | `transient_failure` | `hard_failure` | `unsupported`.
pub fn record_batch_poll(provider: &str, result: &'static str) {
    metrics::counter!(
        BATCH_POLL_TOTAL_KEY,
        "provider" => provider.to_string(),
        "result" => result,
    )
    .increment(1);
}

/// Record one semantic-cache lookup outcome. `result` is bounded to
/// the constants in `cache::semantic_handler::RESULT_*` so cardinality
/// stays at 8 series total. The label vocabulary captures every
/// branch of the lookup state machine — adversarial-rollout dashboards
/// can compute hit-rate from `hit / (hit + below_threshold + empty)`
/// and surface `embed_failed` / `recursion` as alertable conditions.
pub fn record_cache_semantic_lookup(result: &'static str) {
    metrics::counter!(
        CACHE_SEMANTIC_LOOKUP_KEY,
        "result" => result,
    )
    .increment(1);
}

/// Add `bytes` to the per-provider cumulative inlined-bytes counter.
/// `provider` cardinality is bounded by the configured provider set
/// (~5 in practice). Called after a successful resolution.
pub fn add_multimodal_inlined_bytes(provider: &str, bytes: u64) {
    metrics::counter!(
        MULTIMODAL_INLINED_BYTES_KEY,
        "provider" => provider.to_string(),
    )
    .increment(bytes);
}

/// Histogram of resolve latency, labelled by kind only. The store
/// backend latency dominates here so per-provider splitting wouldn't
/// add signal worth the cardinality.
pub fn observe_multimodal_resolve_duration(kind: &'static str, duration_seconds: f64) {
    metrics::histogram!(
        MULTIMODAL_RESOLVE_DURATION_KEY,
        "kind" => kind,
    )
    .record(duration_seconds);
}

/// Set the active-jobs gauge for `provider`. Called by the runtime
/// after every add/remove from its poller registry.
pub fn set_batch_jobs_active(provider: &str, count: u64) {
    metrics::gauge!(
        BATCH_JOBS_ACTIVE_KEY,
        "provider" => provider.to_string(),
    )
    .set(count as f64);
}

/// Record a terminal-status wall-time observation. `duration_seconds`
/// is the gap between `created_at` and the terminal-state timestamp.
pub fn observe_batch_job_duration(
    provider: &str,
    terminal_status: &'static str,
    duration_seconds: f64,
) {
    metrics::histogram!(
        BATCH_JOB_DURATION_KEY,
        "provider" => provider.to_string(),
        "terminal_status" => terminal_status,
    )
    .record(duration_seconds);
}

/// Observe the top-candidate similarity score from a semantic
/// lookup. Emitted on every lookup that reached the scan stage
/// (hit + below_threshold), NOT on empty/embed_failed/recursion.
/// The histogram is what operators tune the threshold against.
pub fn observe_cache_semantic_similarity(score: f32) {
    metrics::histogram!(CACHE_SEMANTIC_SIMILARITY_KEY).record(score as f64);
}

/// Observe the wall-time of one embed-call within the semantic-cache
/// hot path. Includes the cache lookup attempt — a hit returns
/// near-instantly; a miss spends most of its time waiting on the
/// upstream embedding model.
pub fn observe_cache_semantic_embed_duration(duration_seconds: f64) {
    metrics::histogram!(CACHE_SEMANTIC_EMBED_DURATION_KEY).record(duration_seconds);
}

pub const EVENT_BUS_QUEUE_DEPTH_KEY: &str = "llmrails_event_bus_queue_depth";

pub const GAUGE_METRICS: [MetricDef; 3] = [
    MetricDef {
        key: BATCH_JOBS_ACTIVE_KEY,
        description: "In-flight batch jobs the poller is currently watching, labelled `provider`. Drops to zero when no jobs are pre-terminal; non-zero indicates pending upstream work.",
        unit: Unit::Count,
    },
    MetricDef {
        key: RATELIMIT_CONSUMPTION_PCT_KEY,
        description: "Current ratelimit consumption (0-100) per (scope, metric). Sampled when the admin stats endpoint is hit; otherwise stale.",
        unit: Unit::Percent,
    },
    MetricDef {
        key: EVENT_BUS_QUEUE_DEPTH_KEY,
        description: "Pending events in the in-memory event-bus mpsc channel. Sampled on every drain cycle; reflects back-pressure. Sustained values close to channel capacity precede `llmrails_event_bus_dropped_total` ramp.",
        unit: Unit::Count,
    },
];

pub const COUNTER_METRICS: [MetricDef; 13] = [
    MetricDef {
        key: BATCH_JOBS_TOTAL_KEY,
        description: "Terminal batch-job transitions, labelled `provider` and `terminal_status={completed,failed,cancelled,expired}`. Sum over time = total batches processed.",
        unit: Unit::Count,
    },
    MetricDef {
        key: BATCH_POLL_TOTAL_KEY,
        description: "Batch-poller upstream observations, labelled `provider` and `result={success,transient_failure,hard_failure,unsupported}`. Sustained transient_failure indicates upstream churn; hard_failure is a job-level fatal.",
        unit: Unit::Count,
    },
    MetricDef {
        key: CACHE_SEMANTIC_LOOKUP_KEY,
        description: "Semantic-cache lookup outcomes, labelled `result={hit,below_threshold,empty,dim_mismatch,embed_failed,recursion,disabled,shadow_hit}`. Hit rate = hit / (hit + below_threshold + empty). `embed_failed` / `recursion` are alertable conditions.",
        unit: Unit::Count,
    },
    MetricDef {
        key: BACKGROUND_TASK_PANICS_KEY,
        description: "Total panics in supervised long-running background tasks, by `task` label. Should normally be 0 — any increase points to a bug worth investigating.",
        unit: Unit::Count,
    },
    MetricDef {
        key: CACHE_EVICTIONS_KEY,
        description: "InMemoryCache evictions, by `reason={bytes,entries}`. Steady non-zero rate indicates the cache caps are tighter than working-set size — bump CacheLimits or shorten TTL.",
        unit: Unit::Count,
    },
    MetricDef {
        key: GATEWAY_PROVIDER_CLIENTS_KEY,
        description: "Number of distinct upstream reqwest::Clients the gateway has lazily built, by `provider` label. Each client owns its own connection pool — separate counts means bulkheaded providers.",
        unit: Unit::Count,
    },
    MetricDef {
        key: CACHE_LOOKUP_KEY,
        description: "Response cache lookups by `result={hit,miss,skip}`. `skip` = route has no cache config. Hit rate = hit / (hit + miss).",
        unit: Unit::Count,
    },
    MetricDef {
        key: UPSTREAM_ATTEMPT_KEY,
        description: "Total upstream call attempts, labelled `provider`, `model`, `outcome` (success | timeout | error class) and `attempt_idx` (0-based). Sum of outcomes != success approximates retry budget consumption.",
        unit: Unit::Count,
    },
    MetricDef {
        key: REQUEST_COUNT_KEY,
        description: "Total number of requests processed",
        unit: Unit::Count,
    },
    MetricDef {
        key: TOKEN_COUNT_KEY,
        description: "Total number of tokens processed",
        unit: Unit::Count,
    },
    MetricDef {
        key: RATELIMIT_THROTTLED_KEY,
        description: "Total ratelimit rejections, labelled by (scope, metric). Cardinality is bounded to {model,apikey} × {rpm,rpd,tpm,tpd,concurrency} = 10 series.",
        unit: Unit::Count,
    },
    MetricDef {
        key: MULTIMODAL_RESOLVE_TOTAL_KEY,
        description: "Multimodal file resolutions, labelled `kind ∈ {file_id, http_url}` and `result ∈ {success, cache_hit, not_found, forbidden, too_large, blocked, fetch_failed, storage_error, refs_disabled}`. Cardinality is fixed at 18 series.",
        unit: Unit::Count,
    },
    MetricDef {
        key: MULTIMODAL_INLINED_BYTES_KEY,
        description: "Cumulative bytes inlined into upstream requests after multimodal resolution, labelled by provider. Drives capacity planning for the multimodal byte ceiling.",
        unit: Unit::Bytes,
    },
];

pub const HISTOGRAM_METRICS: [MetricDef; 10] = [
    MetricDef {
        key: CACHE_SEMANTIC_SIMILARITY_KEY,
        description: "Top-candidate cosine similarity score (0.0–1.0) on every scan-stage semantic-cache lookup (hit + below_threshold). Surface the distribution to operators tuning `RouteCacheConfig.semantic.threshold`.",
        unit: Unit::Count,
    },
    MetricDef {
        key: CACHE_SEMANTIC_EMBED_DURATION_KEY,
        description: "Wall time for one embed call within the semantic-cache hot path, in seconds. Hits return ~instantly; misses dominate the histogram with upstream embedding-model latency.",
        unit: Unit::Seconds,
    },
    MetricDef {
        key: MULTIMODAL_RESOLVE_DURATION_KEY,
        description: "Wall time for one multimodal resolution, labelled by `kind` (file_id | http_url). Histograms split here help separate FileStore latency from external-URL fetch latency.",
        unit: Unit::Seconds,
    },
    MetricDef {
        key: BATCH_JOB_DURATION_KEY,
        description: "Batch-job wall time from validating → terminal status, in seconds. Labelled `provider` and `terminal_status`. Buckets reflect OpenAI's 24h batch window.",
        unit: Unit::Seconds,
    },
    MetricDef {
        key: PROXY_OVERHEAD_KEY,
        description: "Gateway-internal latency = request total - upstream call wall time. Streaming caveat: stream-drain time accumulates here, not in the upstream histogram, since gateway.chat() returns at first byte for streaming responses.",
        unit: Unit::Milliseconds,
    },
    MetricDef {
        key: LLM_INTER_TOKEN_LATENCY_KEY,
        description: "Time between consecutive output chunks on a streaming response, in ms. p99 tracks upstream throughput variance — alerts should fire when this regresses even if first-token latency stays flat.",
        unit: Unit::Milliseconds,
    },
    MetricDef {
        key: REQUEST_LATENCY_KEY,
        description: "Request latency",
        unit: Unit::Milliseconds,
    },
    MetricDef {
        key: LLM_LATENCY_KEY,
        description: "LLM provider latency",
        unit: Unit::Milliseconds,
    },
    MetricDef {
        key: LLM_FIRST_TOKEN_LATENCY_KEY,
        description: "LLM provider first token latency (only for streaming requests)",
        unit: Unit::Milliseconds,
    },
    MetricDef {
        key: LLM_COST_USD_KEY,
        description: "Estimated upstream cost per request in USD, computed from the vendored pricing table. Zero for unknown models; not emitted for providers without pricing data.",
        unit: Unit::Count,
    },
];

pub fn describe_metrics() {
    for metric in COUNTER_METRICS {
        describe_counter!(metric.key, metric.unit, metric.description);
    }

    for metric in HISTOGRAM_METRICS {
        describe_histogram!(metric.key, metric.unit, metric.description);
    }

    for metric in GAUGE_METRICS {
        describe_gauge!(metric.key, metric.unit, metric.description);
    }
}
