//! Per-invocation latency benchmark for the WASM plugin pipeline.
//!
//! Targets:
//!
//! - **warm**: install once, run on_request_received in a tight loop.
//!   Expect < 200 µs on a modern x86 laptop; serves as a CI gate.
//! - **cold**: install + one invocation; measures end-to-end first-call
//!   cost (compile + instantiate + invoke).
//! - **1 KiB envelope**: same as warm but with a non-trivial input
//!   buffer; sanity-checks that envelope serialization isn't a hidden
//!   hot spot.

use std::{sync::Arc, time::Duration};

use llmrails_plugin_wasm::{
    PipelineConfig, PluginPipeline, PluginSource, PluginSpec, RequestEnvelope,
};
use criterion::{Criterion, criterion_group, criterion_main};
use serde_json::json;
use tokio::runtime::Runtime;

fn continue_module() -> Vec<u8> {
    // Data segment is at offset 4096 so it doesn't collide with input
    // bytes the host writes from offset 0 upward.
    let json = r#"{"decision":"continue"}"#;
    let offset: u32 = 4096;
    let packed = ((offset as u64) << 32) | (json.len() as u64);
    let escaped = json.replace('"', "\\\"");
    let src = format!(
        r#"
        (module
          (memory (export "memory") 1)
          (data (i32.const {offset}) "{escaped}")
          (func (export "alloc") (param i32) (result i32) i32.const 0)
          (func (export "on_request_received") (param i32 i32) (result i64)
            i64.const {packed}))
        "#
    );
    wat::parse_str(&src).expect("parse wat")
}

fn spec(name: &str) -> PluginSpec {
    PluginSpec {
        name: name.into(),
        source: PluginSource::Bytes(continue_module()),
        enabled: true,
        timeout: Duration::from_millis(500),
        fail_open: false,
        required: false,
        config: json!({}),
    }
}

fn empty_envelope<'a>() -> RequestEnvelope<'a> {
    RequestEnvelope {
        method: "POST",
        path: "/v1/chat/completions",
        headers: &[],
        model: None,
        api_key_id: None,
        now_unix: 0,
        config: &serde_json::Value::Null,
    }
}

fn warm_invocation(c: &mut Criterion) {
    let rt = Runtime::new().expect("runtime");
    let pipeline = rt.block_on(async {
        let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
        p.install(spec("warm")).await.unwrap();
        Arc::new(p)
    });
    c.bench_function("warm_invocation/no_op", |b| {
        b.to_async(&rt).iter(|| {
            let p = pipeline.clone();
            async move {
                let env = empty_envelope();
                let r = p.on_request_received(&env).await;
                assert!(r.rejection.is_none());
            }
        });
    });
}

fn one_kib_envelope_invocation(c: &mut Criterion) {
    let rt = Runtime::new().expect("runtime");
    let pipeline = rt.block_on(async {
        let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
        p.install(spec("1kib")).await.unwrap();
        Arc::new(p)
    });
    // Build ~1 KiB of header data in advance.
    let pad = "x".repeat(900);
    let headers = vec![
        ("x-tenant".to_string(), "acme".to_string()),
        ("x-bulk".to_string(), pad),
    ];
    c.bench_function("warm_invocation/1kib_envelope", |b| {
        b.to_async(&rt).iter(|| {
            let p = pipeline.clone();
            let headers = headers.clone();
            async move {
                let env = RequestEnvelope {
                    method: "POST",
                    path: "/v1/chat/completions",
                    headers: &headers,
                    model: None,
                    api_key_id: Some("k_test"),
                    now_unix: 1_737_000_000,
                    config: &serde_json::Value::Null,
                };
                let r = p.on_request_received(&env).await;
                assert!(r.rejection.is_none());
            }
        });
    });
}

fn cold_install_then_invoke(c: &mut Criterion) {
    let rt = Runtime::new().expect("runtime");
    c.bench_function("cold_install_then_invoke/no_op", |b| {
        b.to_async(&rt).iter(|| async {
            let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
            p.install(spec("cold")).await.unwrap();
            let env = empty_envelope();
            let r = p.on_request_received(&env).await;
            assert!(r.rejection.is_none());
        });
    });
}

criterion_group!(
    benches,
    warm_invocation,
    one_kib_envelope_invocation,
    cold_install_then_invoke
);
criterion_main!(benches);
