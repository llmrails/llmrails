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
pub const LLM_COST_USD_KEY: &str = "llmrails_core_request_cost_usd";

pub const RATELIMIT_THROTTLED_KEY: &str = "llmrails_ratelimit_throttled_total";
pub const RATELIMIT_CONSUMPTION_PCT_KEY: &str = "llmrails_ratelimit_consumption_pct";

pub const BACKGROUND_TASK_PANICS_KEY: &str = "llmrails_background_task_panics_total";
pub const GATEWAY_PROVIDER_CLIENTS_KEY: &str = "llmrails_gateway_provider_clients_total";

/// Counter incremented every time a supervised background task panics.
/// Label `task` carries the supervisor-assigned name so dashboards can
/// alert on per-subsystem failure rate. Cardinality is bounded to the
/// fixed set of names defined at the call sites — currently 4.
pub fn background_task_panics_total(task: &'static str) -> Counter {
    counter!(BACKGROUND_TASK_PANICS_KEY, "task" => task)
}

pub const GAUGE_METRICS: [MetricDef; 1] = [MetricDef {
    key: RATELIMIT_CONSUMPTION_PCT_KEY,
    description: "Current ratelimit consumption (0-100) per (scope, metric). Sampled when the admin stats endpoint is hit; otherwise stale.",
    unit: Unit::Percent,
}];

pub const COUNTER_METRICS: [MetricDef; 5] = [
    MetricDef {
        key: BACKGROUND_TASK_PANICS_KEY,
        description: "Total panics in supervised long-running background tasks, by `task` label. Should normally be 0 — any increase points to a bug worth investigating.",
        unit: Unit::Count,
    },
    MetricDef {
        key: GATEWAY_PROVIDER_CLIENTS_KEY,
        description: "Number of distinct upstream reqwest::Clients the gateway has lazily built, by `provider` label. Each client owns its own connection pool — separate counts means bulkheaded providers.",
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

pub const HISTOGRAM_METRICS: [MetricDef; 4] = [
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
