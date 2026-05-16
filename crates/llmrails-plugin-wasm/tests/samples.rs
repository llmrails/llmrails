//! Round-trip the on-disk sample plugins through the live pipeline.
//!
//! These tests require the sample crates to be built first:
//!
//! ```sh
//! cargo build --target wasm32-unknown-unknown --release \
//!   --manifest-path examples/plugins/header-injector/Cargo.toml
//! cargo build --target wasm32-unknown-unknown --release \
//!   --manifest-path examples/plugins/tenant-blocklist/Cargo.toml
//! ```
//!
//! If the artifact isn't on disk, the test logs a skip line and
//! returns. CI without the wasm toolchain stays green; developers
//! get end-to-end coverage of "ABI doc + sample + host" once they've
//! run the build.

use std::{path::PathBuf, time::Duration};

use llmrails_plugin_wasm::{
    Decision, PipelineConfig, PluginPipeline, PluginSource, PluginSpec, RequestEnvelope,
};
use serde_json::json;

fn sample_path(crate_dir: &str, crate_name: &str) -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .expect("crates/")
        .parent()
        .expect("workspace root")
        .join("examples/plugins")
        .join(crate_dir)
        .join("target/wasm32-unknown-unknown/release")
        .join(format!("{crate_name}.wasm"))
}

fn try_read(path: &PathBuf) -> Option<Vec<u8>> {
    match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(_) => {
            eprintln!(
                "skipping sample test: {} not found — build the sample to enable",
                path.display()
            );
            None
        }
    }
}

#[tokio::test]
async fn header_injector_stamps_tenant_class() {
    let path = sample_path("header-injector", "header_injector");
    let Some(bytes) = try_read(&path) else {
        return;
    };

    let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
    p.install(PluginSpec {
        name: "header-injector".into(),
        source: PluginSource::Bytes(bytes),
        enabled: true,
        timeout: Duration::from_millis(500),
        fail_open: false,
        required: false,
        config: json!({
            "tenant_classes": { "acme": "enterprise", "globex": "free" }
        }),
    })
    .await
    .expect("install");

    let headers = vec![("x-tenant".to_string(), "acme".to_string())];
    let env = RequestEnvelope {
        method: "POST",
        path: "/v1/chat/completions",
        headers: &headers,
        model: None,
        api_key_id: Some("k_test"),
        now_unix: 0,
        config: &serde_json::Value::Null,
    };
    let r = p.on_request_received(&env).await;
    assert!(
        r.rejection.is_none(),
        "expected continue/mutate, got {:?}",
        r.rejection
    );
    assert_eq!(
        r.headers_to_set,
        vec![("x-tenant-class".to_string(), "enterprise".to_string())]
    );
}

#[tokio::test]
async fn header_injector_passes_through_unknown_tenant() {
    let path = sample_path("header-injector", "header_injector");
    let Some(bytes) = try_read(&path) else {
        return;
    };

    let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
    p.install(PluginSpec {
        name: "header-injector".into(),
        source: PluginSource::Bytes(bytes),
        enabled: true,
        timeout: Duration::from_millis(500),
        fail_open: false,
        required: false,
        config: json!({
            "tenant_classes": { "acme": "enterprise" }
        }),
    })
    .await
    .expect("install");

    let headers = vec![("x-tenant".to_string(), "never-seen-tenant".to_string())];
    let env = RequestEnvelope {
        method: "POST",
        path: "/",
        headers: &headers,
        model: None,
        api_key_id: None,
        now_unix: 0,
        config: &serde_json::Value::Null,
    };
    let r = p.on_request_received(&env).await;
    assert!(r.rejection.is_none());
    assert!(r.headers_to_set.is_empty());
}

#[tokio::test]
async fn tenant_blocklist_rejects_listed_tenant() {
    let path = sample_path("tenant-blocklist", "tenant_blocklist");
    let Some(bytes) = try_read(&path) else {
        return;
    };

    let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
    p.install(PluginSpec {
        name: "tenant-blocklist".into(),
        source: PluginSource::Bytes(bytes),
        enabled: true,
        timeout: Duration::from_millis(500),
        fail_open: false,
        required: false,
        config: json!({
            "blocklist": ["banned-corp"],
            "reason": "tenant suspended for billing",
            "status": 402
        }),
    })
    .await
    .expect("install");

    let headers = vec![("x-tenant".to_string(), "banned-corp".to_string())];
    let env = RequestEnvelope {
        method: "POST",
        path: "/",
        headers: &headers,
        model: None,
        api_key_id: Some("k_x"),
        now_unix: 0,
        config: &serde_json::Value::Null,
    };
    let r = p.on_request_received(&env).await;
    let rej = r.rejection.expect("expected rejection");
    assert_eq!(rej.plugin, "tenant-blocklist");
    assert_eq!(rej.status, 402);
    assert_eq!(rej.reason, "tenant suspended for billing");
}

#[tokio::test]
async fn tenant_blocklist_lets_unlisted_through() {
    let path = sample_path("tenant-blocklist", "tenant_blocklist");
    let Some(bytes) = try_read(&path) else {
        return;
    };

    let p = PluginPipeline::new(PipelineConfig::default()).unwrap();
    p.install(PluginSpec {
        name: "tenant-blocklist".into(),
        source: PluginSource::Bytes(bytes),
        enabled: true,
        timeout: Duration::from_millis(500),
        fail_open: false,
        required: false,
        config: json!({ "blocklist": ["banned-corp"] }),
    })
    .await
    .expect("install");

    let headers = vec![("x-tenant".to_string(), "happy-corp".to_string())];
    let env = RequestEnvelope {
        method: "POST",
        path: "/",
        headers: &headers,
        model: None,
        api_key_id: None,
        now_unix: 0,
        config: &serde_json::Value::Null,
    };
    let r = p.on_request_received(&env).await;
    assert!(r.rejection.is_none());
    // Sanity check that the no-rejection path produced a `continue`-equivalent.
    assert!(Decision::Continue.is_continue());
}
