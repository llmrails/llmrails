//! Verify that fanned-out invocations against one plugin all succeed
//! and don't cross-contaminate state (fresh Store per call).

use std::time::Duration;

use llmrails_plugin_wasm::{
    PipelineConfig, PluginPipeline, PluginSource, PluginSpec, RequestEnvelope,
};
use serde_json::json;

fn continue_module() -> Vec<u8> {
    wat::parse_str(
        r#"
        (module
          (memory (export "memory") 1)
          (data (i32.const 256) "{\"decision\":\"continue\"}")
          (func (export "alloc") (param i32) (result i32) i32.const 0)
          (func (export "on_request_received") (param i32 i32) (result i64)
            i64.const 1099511627799))
    "#,
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_hundred_concurrent_invocations_all_succeed() {
    let cfg = PipelineConfig {
        max_concurrency: 16,
        ..PipelineConfig::default()
    };
    let p = std::sync::Arc::new(PluginPipeline::new(cfg).unwrap());
    p.install(PluginSpec {
        name: "fan".into(),
        source: PluginSource::Bytes(continue_module()),
        enabled: true,
        timeout: Duration::from_millis(500),
        fail_open: false,
        required: false,
        config: json!({}),
    })
    .await
    .unwrap();

    let mut handles = Vec::new();
    for _ in 0..100 {
        let p = p.clone();
        handles.push(tokio::spawn(async move {
            let env = RequestEnvelope {
                method: "POST",
                path: "/x",
                headers: &[],
                model: None,
                api_key_id: None,
                now_unix: 0,
                config: &serde_json::Value::Null,
            };
            let r = p.on_request_received(&env).await;
            assert!(r.rejection.is_none(), "expected continue");
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    let events = p.events("fan");
    assert_eq!(events.len(), 100);
    assert!(events.iter().all(|e| e.outcome.label() == "ok"));
}
