//! End-to-end pipeline smoke tests. Uses hand-written .wat fixtures
//! compiled inline so CI doesn't depend on a wasm toolchain.

use std::time::Duration;

use llmrails_plugin_wasm::{
    Decision, PipelineConfig, PluginPipeline, PluginSource, PluginSpec, Rejection, RequestEnvelope,
};
use serde_json::json;

fn wat(s: &str) -> Vec<u8> {
    wat::parse_str(s).expect("parse wat")
}

fn spec(name: &str, wasm: Vec<u8>) -> PluginSpec {
    PluginSpec {
        name: name.into(),
        source: PluginSource::Bytes(wasm),
        enabled: true,
        timeout: Duration::from_millis(50),
        fail_open: true,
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

fn continue_module() -> Vec<u8> {
    wat(r#"
        (module
          (memory (export "memory") 1)
          (data (i32.const 256) "{\"decision\":\"continue\"}")
          (func (export "alloc") (param i32) (result i32) i32.const 0)
          (func (export "on_request_received") (param i32 i32) (result i64)
            i64.const 1099511627799))
    "#)
}

fn mutate_module() -> Vec<u8> {
    // Returns {"decision":"mutate","set_headers":[["x-tag","ok"]]}
    let json = r#"{"decision":"mutate","set_headers":[["x-tag","ok"]]}"#;
    let len = json.len() as u64;
    let packed = (256u64 << 32) | len;
    let escaped = json.replace('"', "\\\"");
    let src = format!(
        r#"
        (module
          (memory (export "memory") 1)
          (data (i32.const 256) "{escaped}")
          (func (export "alloc") (param i32) (result i32) i32.const 0)
          (func (export "on_request_received") (param i32 i32) (result i64)
            i64.const {packed}))
        "#
    );
    wat(&src)
}

#[tokio::test]
async fn install_then_continue() {
    let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
    p.install(spec("noop", continue_module())).await.unwrap();
    let env = empty_envelope();
    let r = p.on_request_received(&env).await;
    assert!(r.rejection.is_none());
    assert!(r.headers_to_set.is_empty());
}

#[tokio::test]
async fn mutate_collects_headers() {
    let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
    p.install(spec("hdr", mutate_module())).await.unwrap();
    let env = empty_envelope();
    let r = p.on_request_received(&env).await;
    assert!(r.rejection.is_none());
    assert_eq!(r.headers_to_set, vec![("x-tag".into(), "ok".into())]);
}

#[tokio::test]
async fn multiple_plugins_run_in_order_until_reject() {
    let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
    // Sorted alphabetically: continue ("a-pass"), mutate ("b-mutate"), reject ("c-reject")
    p.install(spec("a-pass", continue_module())).await.unwrap();
    p.install(spec("b-mutate", mutate_module())).await.unwrap();

    let reject_json = r#"{"decision":"reject","status":429,"reason":"halt"}"#;
    let len = reject_json.len() as u64;
    let packed = (256u64 << 32) | len;
    let escaped = reject_json.replace('"', "\\\"");
    let src = format!(
        r#"
        (module
          (memory (export "memory") 1)
          (data (i32.const 256) "{escaped}")
          (func (export "alloc") (param i32) (result i32) i32.const 0)
          (func (export "on_request_received") (param i32 i32) (result i64)
            i64.const {packed}))
        "#
    );
    p.install(spec("c-reject", wat(&src))).await.unwrap();

    let env = empty_envelope();
    let r = p.on_request_received(&env).await;
    let Some(Rejection {
        plugin,
        status,
        reason,
    }) = r.rejection
    else {
        panic!("expected rejection from c-reject");
    };
    assert_eq!(plugin, "c-reject");
    assert_eq!(status, 429);
    assert_eq!(reason, "halt");
    // mutate ran before reject, so its headers are preserved on the
    // way out. The caller can still emit them with the rejection.
    assert_eq!(r.headers_to_set, vec![("x-tag".into(), "ok".into())]);
}

#[tokio::test]
async fn install_is_hot_swappable() {
    let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
    p.install(spec("swap", continue_module())).await.unwrap();

    // Verify continue first.
    let env = empty_envelope();
    let r = p.on_request_received(&env).await;
    assert!(r.rejection.is_none());

    // Replace with a reject module under the same name.
    let reject_json = r#"{"decision":"reject","status":403,"reason":"swapped"}"#;
    let len = reject_json.len() as u64;
    let packed = (256u64 << 32) | len;
    let escaped = reject_json.replace('"', "\\\"");
    let src = format!(
        r#"
        (module
          (memory (export "memory") 1)
          (data (i32.const 256) "{escaped}")
          (func (export "alloc") (param i32) (result i32) i32.const 0)
          (func (export "on_request_received") (param i32 i32) (result i64)
            i64.const {packed}))
        "#
    );
    p.install(spec("swap", wat(&src))).await.unwrap();

    let env = empty_envelope();
    let r = p.on_request_received(&env).await;
    let rej = r.rejection.expect("expected reject after swap");
    assert_eq!(rej.status, 403);
    assert_eq!(rej.reason, "swapped");
}

#[tokio::test]
async fn fail_open_masks_trap() {
    let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
    // Returns 0xFFFFFFFF as len → oversize → outcome error
    let oversize_src = r#"
        (module
          (memory (export "memory") 1)
          (func (export "alloc") (param i32) (result i32) i32.const 0)
          (func (export "on_request_received") (param i32 i32) (result i64)
            i64.const 4294967295))
    "#;
    let mut s = spec("bad", wat(oversize_src));
    s.fail_open = true;
    p.install(s).await.unwrap();

    let env = empty_envelope();
    let r = p.on_request_received(&env).await;
    assert!(
        r.rejection.is_none(),
        "fail_open=true should mask plugin errors"
    );

    let events = p.events("bad");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].outcome.label(), "oversize");
}

#[tokio::test]
async fn fail_open_false_propagates() {
    let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
    let oversize_src = r#"
        (module
          (memory (export "memory") 1)
          (func (export "alloc") (param i32) (result i32) i32.const 0)
          (func (export "on_request_received") (param i32 i32) (result i64)
            i64.const 4294967295))
    "#;
    let mut s = spec("bad", wat(oversize_src));
    s.fail_open = false;
    p.install(s).await.unwrap();

    let env = empty_envelope();
    let r = p.on_request_received(&env).await;
    let rej = r.rejection.expect("fail_open=false should reject");
    assert_eq!(rej.plugin, "bad");
    assert_eq!(rej.status, 500);
}

#[tokio::test]
async fn decision_is_continue_helper() {
    let d = Decision::Continue;
    assert!(d.is_continue());
}
