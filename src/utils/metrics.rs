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

pub const EVENT_BUS_QUEUE_DEPTH_KEY: &str = "llmrails_event_bus_queue_depth";

pub const GAUGE_METRICS: [MetricDef; 2] = [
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

pub const COUNTER_METRICS: [MetricDef; 8] = [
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
];

pub const HISTOGRAM_METRICS: [MetricDef; 6] = [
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
