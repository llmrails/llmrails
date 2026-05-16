use std::borrow::Cow;

use anyhow::{Context, Result};
use fastrace::collector::Config as FastraceConfig;
use fastrace_opentelemetry::OpenTelemetryReporter;
use log::error;
use logforth::{
    append::{FastraceEvent, Stdout},
    diagnostic::FastraceDiagnostic,
    filter::env_filter::EnvFilterBuilder,
    layout::{JsonLayout, TextLayout},
};
use metrics_exporter_otel::OpenTelemetryRecorder;
use opentelemetry::{InstrumentationScope, metrics::MeterProvider};
use opentelemetry_otlp::{MetricExporter, SpanExporter};
use opentelemetry_sdk::{
    Resource,
    metrics::{
        Aggregation, Instrument, SdkMeterProvider, Stream,
        periodic_reader_with_async_runtime::PeriodicReader,
    },
};
use tokio::{runtime::Handle, sync::oneshot, task::JoinHandle};

use crate::utils;

pub const INSTRUMENTATION_NAME: &str = "llmrails";

pub fn shutdown_handler<F, Fut>(f: F) -> (oneshot::Sender<()>, tokio::task::JoinHandle<()>)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = oneshot::channel::<()>();
    let shutdown_handle = tokio::spawn(async move {
        let _ = rx.await;
        f().await;
    });
    (tx, shutdown_handle)
}

/// Initialize observability logging.
///
/// Default output is structured JSON on stdout, enriched on every
/// record with `trace_id`/`span_id`/`sampled` pulled from the active
/// fastrace `SpanContext`. Log shippers (Loki, Datadog, Splunk) can
/// then pivot from a request log line straight to its distributed
/// trace without sidecar grep.
///
/// Set `LLMRAILS_LOG_FORMAT=text` to fall back to the human-readable
/// layout — useful for `cargo run` against a TTY where JSON is
/// noise. Any other value (or unset) keeps JSON.
pub fn init_observability_log() -> Result<(oneshot::Sender<()>, JoinHandle<()>)> {
    let want_text = std::env::var("LLMRAILS_LOG_FORMAT")
        .map(|v| v.eq_ignore_ascii_case("text"))
        .unwrap_or(false);
    logforth::starter_log::builder()
        .dispatch(|d| {
            let d = d
                .filter(EnvFilterBuilder::from_default_env_or("info,opentelemetry_sdk=off").build())
                .diagnostic(FastraceDiagnostic::default());
            if want_text {
                d.append(Stdout::default().with_layout(TextLayout::default()))
            } else {
                d.append(Stdout::default().with_layout(JsonLayout::default()))
            }
        })
        .dispatch(|d| {
            d.filter(EnvFilterBuilder::from_default_env_or("info").build())
                .append(FastraceEvent::default())
        })
        .apply();

    Ok(shutdown_handler(|| async move {
        logforth::core::default_logger().flush();
        logforth::core::default_logger().exit();
    }))
}

/// Initialize observability tracing.
pub fn init_observability_trace(
    span_exporter: Option<SpanExporter>,
    config: Option<FastraceConfig>,
) -> Result<(oneshot::Sender<()>, JoinHandle<()>)> {
    let handle = Handle::current();
    let reporter = OpenTelemetryReporter::new(
        match span_exporter {
            Some(exporter) => exporter,
            None => SpanExporter::builder()
                .build()
                .context("failed to initialize otlp exporter")?,
        },
        Cow::Owned(get_resource()),
        InstrumentationScope::builder(INSTRUMENTATION_NAME)
            .with_version(env!("CARGO_PKG_VERSION"))
            .build(),
    )
    .with_block_on(move |fut| handle.block_on(fut));
    fastrace::set_reporter(reporter, config.unwrap_or_default());

    Ok(shutdown_handler(|| async move { fastrace::flush() }))
}

/// Latency histograms whose default OTel buckets (top out at 10s) are
/// useless for LLM workloads — reasoning models routinely take tens of
/// seconds, batch flows can run for minutes. Replaced with buckets
/// spanning 100ms → 5min so p99 alerts on `o1`/`opus`/`claude-3-5-sonnet`
/// flows actually mean something.
const LATENCY_HISTOGRAM_NAMES: &[&str] = &[
    "llmrails_request_latency",
    "llmrails_core_latency",
    "llmrails_core_first_token_latency",
    "llmrails_core_inter_token_latency",
    "llmrails_proxy_overhead",
];

/// Bucket upper bounds in **milliseconds**. Coverage rationale:
/// - 100ms / 500ms: cache hits, embeddings on warm pool
/// - 1s / 2s: typical non-streaming chat
/// - 5s / 10s: longer chat, first-token for reasoning models
/// - 30s / 60s: reasoning models full response, batch endpoints
/// - 2min / 5min: pathological tail, vision inference, long batches
const LATENCY_BUCKETS_MS: &[f64] = &[
    100.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 30000.0, 60000.0, 120000.0, 300000.0,
];

fn latency_view(inst: &Instrument) -> Option<Stream> {
    if !LATENCY_HISTOGRAM_NAMES.contains(&inst.name()) {
        return None;
    }
    Stream::builder()
        .with_aggregation(Aggregation::ExplicitBucketHistogram {
            boundaries: LATENCY_BUCKETS_MS.to_vec(),
            record_min_max: true,
        })
        .build()
        .ok()
}

/// Initialize observability metrics.
pub fn init_observability_metric(
    metric_exporter: Option<MetricExporter>,
) -> Result<(oneshot::Sender<()>, JoinHandle<()>)> {
    let exporter = match metric_exporter {
        Some(exporter) => exporter,
        None => MetricExporter::builder()
            .build()
            .context("failed to initialize metric exporter")?,
    };

    let meter_provider = SdkMeterProvider::builder()
        .with_reader(
            PeriodicReader::builder(exporter, opentelemetry_sdk::runtime::Tokio)
                .with_interval(std::time::Duration::from_secs(15))
                .build(),
        )
        .with_resource(get_resource())
        .with_view(latency_view)
        .build();
    let meter = meter_provider.meter(INSTRUMENTATION_NAME);

    metrics::set_global_recorder(OpenTelemetryRecorder::new(meter))
        .context("failed to initialize metric recorder")?;
    utils::metrics::describe_metrics();

    // shutting down signal handler
    Ok(shutdown_handler(|| async move {
        if let Err(e) = meter_provider.shutdown() {
            error!("Error shutting down meter provider: {}", e);
        }
    }))
}

/// Initialize observability (logging, tracing, metrics).
///
/// Logging is always initialized. OpenTelemetry traces and metrics are
/// **opt-in**: each signal initializes only when an OTLP endpoint env var
/// is set (`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` /
/// `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`, or the catch-all
/// `OTEL_EXPORTER_OTLP_ENDPOINT`). Without an endpoint there is no
/// collector to talk to, so we skip the exporter entirely rather than
/// spamming `failed to export` errors every 15 s.
///
/// Returns `(shutdown_sender, shutdown_task_handle)`.
/// Call `shutdown_sender.send(())` to flush and shut down observability.
pub fn init_observability() -> Result<(oneshot::Sender<()>, tokio::task::JoinHandle<()>)> {
    let (log_tx, log_shutdown_handle) = init_observability_log()?;

    let trace_endpoint = std::env::var("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
        .or_else(|_| std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT"))
        .ok();
    let metric_endpoint = std::env::var("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT")
        .or_else(|_| std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT"))
        .ok();

    let trace = if let Some(ep) = trace_endpoint.as_deref() {
        log::info!("observability: OpenTelemetry traces enabled (endpoint={ep})");
        Some(init_observability_trace(None, None)?)
    } else {
        log::info!(
            "observability: OpenTelemetry traces disabled (set OTEL_EXPORTER_OTLP_ENDPOINT to enable)"
        );
        None
    };
    let metric = if let Some(ep) = metric_endpoint.as_deref() {
        log::info!("observability: OpenTelemetry metrics enabled (endpoint={ep})");
        Some(init_observability_metric(None)?)
    } else {
        log::info!(
            "observability: OpenTelemetry metrics disabled (set OTEL_EXPORTER_OTLP_ENDPOINT to enable)"
        );
        None
    };

    Ok(shutdown_handler(|| async move {
        if let Some((tx, handle)) = trace {
            let _ = tx.send(());
            let _ = handle.await;
        }
        if let Some((tx, handle)) = metric {
            let _ = tx.send(());
            let _ = handle.await;
        }
        let _ = log_tx.send(());
        let _ = log_shutdown_handle.await;
    }))
}

fn get_resource() -> Resource {
    Resource::builder()
        .with_service_name(INSTRUMENTATION_NAME)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every histogram name we wire latency buckets to must also be a
    /// histogram our code actually emits — otherwise the constant
    /// silently rots.
    #[test]
    fn latency_histogram_names_match_central_metrics() {
        let known = [
            crate::utils::metrics::REQUEST_LATENCY_KEY,
            crate::utils::metrics::LLM_LATENCY_KEY,
            crate::utils::metrics::LLM_FIRST_TOKEN_LATENCY_KEY,
            crate::utils::metrics::LLM_INTER_TOKEN_LATENCY_KEY,
            crate::utils::metrics::PROXY_OVERHEAD_KEY,
        ];
        for name in LATENCY_HISTOGRAM_NAMES {
            assert!(
                known.contains(name),
                "latency view references unknown histogram '{name}' — \
                 did you rename or remove the metric?"
            );
        }
        assert_eq!(LATENCY_HISTOGRAM_NAMES.len(), known.len());
    }

    #[test]
    fn latency_buckets_are_strictly_increasing() {
        for w in LATENCY_BUCKETS_MS.windows(2) {
            assert!(
                w[0] < w[1],
                "latency buckets must be strictly increasing; got {:?}",
                LATENCY_BUCKETS_MS
            );
        }
        // OTel rejects empty / single-bucket layouts; sanity check the
        // shape so a future edit doesn't ship a degenerate config.
        assert!(LATENCY_BUCKETS_MS.len() >= 5);
    }
}
