//! Bridge between the in-process [`Plugin`] trait and the user-authored
//! WebAssembly plugins managed by [`llmrails_plugin_wasm::PluginPipeline`].
//!
//! On every request the adapter:
//!
//! 1. Reads request meta (method, path, headers) stashed in the
//!    request context by [`super::super::context::RequestContext`].
//! 2. Builds a [`RequestEnvelope`] for the pipeline.
//! 3. Runs all configured WASM plugins, short-circuiting on the first
//!    `Reject` decision and accumulating `Mutate` headers.
//! 4. Stashes any pending response headers into the context for
//!    [`inject_response_headers`] to emit.

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use llmrails_plugin_wasm::{
    PluginPipeline, PluginSource, PluginSpec, RequestEnvelope, Rejection,
};
use anyhow::Context as _;
use async_trait::async_trait;
use base64::Engine as _;
use http::HeaderMap;
use thiserror::Error;
use tokio::task::JoinHandle;

use crate::{
    config::entities::{Plugin as PluginEntity, ResourceRegistry},
    proxy::{
        context::RequestContext,
        plugin::types::{Plugin, PluginRejection},
    },
};

/// Captured at the proxy entry middleware so plugins have HTTP-level
/// detail without having to clone the full request. Stored in
/// [`RequestContext`] under its concrete type.
#[derive(Clone)]
pub struct ProxyRequestMeta {
    pub method: http::Method,
    pub path: String,
    pub headers: HeaderMap,
}

/// Drained at `inject_response_headers` time. Each entry is appended
/// to the response.
#[derive(Clone)]
struct PendingResponseHeaders(Vec<(String, String)>);

/// Plugin that runs the WASM pipeline as one node in the in-process
/// plugin chain. Insert into the registry between authorization and
/// rate-limit. Holds an [`Arc<PluginPipeline>`] so the etcd watch
/// bridge (P2.9) can [`install`]/[`remove`] without notifying the
/// registry.
#[derive(Clone)]
pub struct WasmPluginAdapter {
    pipeline: Arc<PluginPipeline>,
}

impl WasmPluginAdapter {
    pub fn new(pipeline: Arc<PluginPipeline>) -> Self {
        Self { pipeline }
    }

    /// Surface the underlying pipeline for the admin endpoints (P3:
    /// events drawer, test panel) and integration tests.
    #[allow(dead_code)]
    pub fn pipeline(&self) -> Arc<PluginPipeline> {
        Arc::clone(&self.pipeline)
    }
}

impl std::fmt::Debug for WasmPluginAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmPluginAdapter").finish()
    }
}

#[async_trait]
impl Plugin for WasmPluginAdapter {
    fn name(&self) -> &'static str {
        "wasm_plugins"
    }

    async fn on_request_received(
        &self,
        ctx: &mut RequestContext,
    ) -> Result<(), PluginRejection> {
        let meta = {
            let ext = ctx.extensions().await;
            ext.get::<ProxyRequestMeta>().cloned()
        };
        let Some(meta) = meta else {
            // wasm-plugins feature is enabled but the entry middleware
            // didn't capture meta — let traffic through rather than
            // erroring loudly. This is the same fail-open behaviour
            // operators get from an empty plugin set.
            return Ok(());
        };

        let api_key_id = {
            let ext = ctx.extensions().await;
            ext.get::<crate::config::entities::ResourceEntry<crate::config::entities::ApiKey>>()
                .map(|k| k.id.clone())
        };

        let headers_flat: Vec<(String, String)> = meta
            .headers
            .iter()
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|v| (name.as_str().to_string(), v.to_string()))
            })
            .collect();

        let envelope = RequestEnvelope {
            method: meta.method.as_str(),
            path: &meta.path,
            headers: &headers_flat,
            model: None,
            api_key_id: api_key_id.as_deref(),
            now_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            config: &serde_json::Value::Null,
        };

        let result = self.pipeline.on_request_received(&envelope).await;
        if !result.headers_to_set.is_empty() {
            let mut ext = ctx.extensions_mut().await;
            ext.insert(PendingResponseHeaders(result.headers_to_set));
        }
        if let Some(rej) = result.rejection {
            return Err(PluginRejection::Guardrail(format_reject(&rej)));
        }
        Ok(())
    }

    async fn inject_response_headers(
        &self,
        ctx: &mut RequestContext,
        headers: &mut HeaderMap,
    ) {
        let pending = {
            let mut ext = ctx.extensions_mut().await;
            ext.remove::<PendingResponseHeaders>()
        };
        let Some(PendingResponseHeaders(items)) = pending else {
            return;
        };
        for (name, value) in items {
            let Ok(hname) = http::HeaderName::try_from(name.as_str()) else {
                continue;
            };
            let Ok(hval) = http::HeaderValue::try_from(value.as_str()) else {
                continue;
            };
            headers.insert(hname, hval);
        }
    }
}

fn format_reject(rej: &Rejection) -> String {
    format!(
        "plugin {} rejected request (status={}): {}",
        rej.plugin, rej.status, rej.reason
    )
}

#[derive(Debug, Error)]
pub enum SpecTranslationError {
    #[error("invalid base64 in plugin source: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("invalid sha256 hex: expected 64 lowercase hex chars")]
    Sha256Hex,
}

/// Translate the durable etcd-stored [`PluginEntity`] into the runtime
/// [`PluginSpec`] consumed by the pipeline. Bytes-source plugins are
/// base64-decoded here; URL-source plugins keep their sha256 pin
/// parsed into a `[u8; 32]`.
pub fn entity_to_spec(entity: &PluginEntity) -> Result<PluginSpec, SpecTranslationError> {
    use crate::config::entities::plugins::PluginSource as EntitySource;
    let source = match &entity.source {
        EntitySource::Bytes { bytes_base64 } => PluginSource::Bytes(
            base64::engine::general_purpose::STANDARD.decode(bytes_base64)?,
        ),
        EntitySource::Url { url, sha256 } => PluginSource::Url {
            url: url.clone(),
            sha256: match sha256 {
                Some(hex_str) => Some(parse_sha256(hex_str)?),
                None => None,
            },
        },
    };
    Ok(PluginSpec {
        name: entity.name.clone(),
        source,
        enabled: entity.enabled,
        timeout: Duration::from_millis(entity.timeout_ms as u64),
        fail_open: entity.fail_open,
        required: entity.required,
        config: entity.config.clone(),
    })
}

/// Reconcile installed plugins against the durable etcd-stored set.
/// Idempotent — safe to invoke at boot and on every watch event.
pub async fn reconcile(
    pipeline: &PluginPipeline,
    resources: &ResourceRegistry,
    bail_on_required_failure: bool,
) -> anyhow::Result<()> {
    let snapshot = resources.plugins.list();
    let mut desired_names: HashSet<String> = HashSet::with_capacity(snapshot.len());

    for entry in snapshot.values() {
        let entity: &PluginEntity = entry;
        let name = entity.name.clone();
        let required = entity.required;
        desired_names.insert(name.clone());

        let spec = match entity_to_spec(entity) {
            Ok(s) => s,
            Err(e) => {
                let msg = format!("plugin {name}: translate spec failed: {e}");
                if required && bail_on_required_failure {
                    return Err(anyhow::anyhow!(msg));
                }
                log::warn!(target: "llmrails_plugin_wasm", "{msg}");
                continue;
            }
        };
        if let Err(e) = pipeline.install(spec).await {
            let msg = format!("plugin {name}: install failed: {e}");
            if required && bail_on_required_failure {
                return Err(anyhow::anyhow!(msg));
            }
            log::warn!(target: "llmrails_plugin_wasm", "{msg}");
        }
    }

    for name in pipeline.installed_names() {
        if !desired_names.contains(&name) {
            pipeline.remove(&name);
        }
    }
    Ok(())
}

/// Spawn the snapshot-poll -> pipeline bridge. The initial reconcile
/// is awaited synchronously so a `required=true` plugin that fails to
/// compile blocks boot; the poll loop runs in the background.
///
/// We poll rather than watch because the etcd config provider rejects
/// a second subscription to a prefix that's already watched, and the
/// PluginsStore owns the `/plugins/` watch already. The poll loop
/// short-circuits to a no-op when the entity store's mod-revision
/// hasn't moved since the last cycle, so an idle gateway pays one
/// `i64` comparison per tick.
pub async fn spawn_bridge(
    pipeline: Arc<PluginPipeline>,
    resources: Arc<ResourceRegistry>,
) -> anyhow::Result<JoinHandle<()>> {
    reconcile(&pipeline, &resources, true)
        .await
        .context("initial plugin reconcile")?;

    let task = tokio::spawn(async move {
        let mut last_rev: i64 = resources.plugins.latest_mod_revision();
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let rev = resources.plugins.latest_mod_revision();
            if rev == last_rev {
                continue;
            }
            last_rev = rev;
            if let Err(e) = reconcile(&pipeline, &resources, false).await {
                log::warn!(
                    target: "llmrails_plugin_wasm",
                    "reconcile after revision change failed: {e}"
                );
            }
        }
    });
    Ok(task)
}

fn parse_sha256(s: &str) -> Result<[u8; 32], SpecTranslationError> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(SpecTranslationError::Sha256Hex);
    }
    let mut out = [0u8; 32];
    for (i, chunk) in s.as_bytes().chunks_exact(2).enumerate() {
        let hi = (chunk[0] as char)
            .to_digit(16)
            .ok_or(SpecTranslationError::Sha256Hex)?;
        let lo = (chunk[1] as char)
            .to_digit(16)
            .ok_or(SpecTranslationError::Sha256Hex)?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::entities::plugins::{
        Plugin as PluginEntity, PluginHook, PluginKind, PluginSource as EntitySource,
    };

    fn entity_bytes(b: &[u8]) -> PluginEntity {
        PluginEntity {
            name: "t".into(),
            kind: PluginKind::Wasm,
            source: EntitySource::Bytes {
                bytes_base64: base64::engine::general_purpose::STANDARD.encode(b),
            },
            hooks: vec![PluginHook::OnRequestReceived],
            enabled: true,
            config: serde_json::json!({}),
            timeout_ms: 50,
            fail_open: true,
            required: false,
        }
    }

    #[test]
    fn translates_bytes_source() {
        let e = entity_bytes(b"\x00asm\x01\x00\x00\x00");
        let spec = entity_to_spec(&e).unwrap();
        assert_eq!(spec.name, "t");
        match spec.source {
            PluginSource::Bytes(b) => assert_eq!(b, b"\x00asm\x01\x00\x00\x00"),
            _ => panic!("wrong variant"),
        }
        assert!(spec.fail_open);
        assert_eq!(spec.timeout, Duration::from_millis(50));
    }

    #[test]
    fn translates_url_source_with_sha() {
        let e = PluginEntity {
            name: "u".into(),
            kind: PluginKind::Wasm,
            source: EntitySource::Url {
                url: "https://example.com/p.wasm".into(),
                sha256: Some(
                    "0000000000000000000000000000000000000000000000000000000000000000".into(),
                ),
            },
            hooks: vec![PluginHook::OnRequestReceived],
            enabled: true,
            config: serde_json::json!({}),
            timeout_ms: 100,
            fail_open: false,
            required: true,
        };
        let spec = entity_to_spec(&e).unwrap();
        match spec.source {
            PluginSource::Url { sha256, .. } => assert_eq!(sha256.unwrap(), [0u8; 32]),
            _ => panic!("wrong variant"),
        }
        assert!(spec.required);
        assert!(!spec.fail_open);
    }

    #[test]
    fn rejects_bad_sha256_hex() {
        let e = PluginEntity {
            name: "u".into(),
            kind: PluginKind::Wasm,
            source: EntitySource::Url {
                url: "https://example.com/p.wasm".into(),
                sha256: Some("not-hex".into()),
            },
            hooks: vec![PluginHook::OnRequestReceived],
            enabled: true,
            config: serde_json::json!({}),
            timeout_ms: 50,
            fail_open: true,
            required: false,
        };
        assert!(matches!(
            entity_to_spec(&e),
            Err(SpecTranslationError::Sha256Hex)
        ));
    }
}
