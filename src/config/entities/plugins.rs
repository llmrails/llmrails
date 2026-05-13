//! Plugin entity: a durable description of a user-authored extension
//! that hooks into the proxy lifecycle. The runtime loader lives in
//! `src/proxy/plugin/wasm_loader.rs` (added in P2); this module owns
//! only the schema, validation, and the etcd-backed store.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ConfigProvider, EntityStore, IndexFn, ResourceEntry};
use crate::utils::jsonschema::format_evaluation_error;

static SCHEMA: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("plugins-schema.json"))
        .expect("Invalid JSON document for Plugin schema")
});
pub static SCHEMA_VALIDATOR: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    jsonschema::validator_for(&SCHEMA).expect("Invalid JSON schema for Plugin")
});

/// Lifecycle hooks a plugin can implement. P1 ships only one — the
/// pre-request hook — so we get end-to-end value before committing
/// the full WIT surface. New variants must be added to the schema
/// enum at the same time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginHook {
    OnRequestReceived,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    Wasm,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginSource {
    /// Plugin binary inlined as base64 in the entity. Convenient for
    /// small (~ ≤ 1 MB) plugins; etcd stores the entity as-is.
    Bytes { bytes_base64: String },
    /// Plugin binary fetched from a URL on enable / refresh. SHA-256
    /// can be supplied to pin the artifact.
    Url {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Plugin {
    pub name: String,
    pub kind: PluginKind,
    pub source: PluginSource,
    pub hooks: Vec<PluginHook>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Free-form per-plugin configuration. Passed to the plugin as the
    /// first argument of the hook call. Schema is up to the plugin.
    #[serde(default = "default_config", skip_serializing_if = "is_empty_object")]
    pub config: serde_json::Value,
    /// Wall-clock timeout per hook invocation. Defaults to 50 ms.
    #[serde(default = "default_timeout_ms", skip_serializing_if = "is_default_timeout")]
    pub timeout_ms: u32,
    /// On plugin error or timeout: when `true` (default) the request
    /// continues. When `false`, the request is rejected.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub fail_open: bool,
    /// When `true`, the plugin must successfully load and respond on
    /// boot — refusing to start the gateway otherwise. Defaults to
    /// `false` so a misconfigured plugin can be disabled without
    /// taking the gateway down.
    #[serde(default, skip_serializing_if = "is_false")]
    pub required: bool,
}

fn default_enabled() -> bool {
    true
}
fn default_true() -> bool {
    true
}
fn default_timeout_ms() -> u32 {
    50
}
fn default_config() -> serde_json::Value {
    serde_json::json!({})
}
fn is_true(v: &bool) -> bool {
    *v
}
fn is_false(v: &bool) -> bool {
    !*v
}
fn is_default_timeout(v: &u32) -> bool {
    *v == 50
}
fn is_empty_object(v: &serde_json::Value) -> bool {
    v.as_object().map(|m| m.is_empty()).unwrap_or(false)
}

fn validate(key: &str, value: &Plugin) -> Result<(), String> {
    let evaluation = SCHEMA_VALIDATOR.evaluate(
        &serde_json::to_value(value).map_err(|e| format!("{e}"))?,
    );
    if !evaluation.flag().valid {
        return Err(format!(
            r#"JSON schema validation error on plugin "{key}": {}"#,
            format_evaluation_error(&evaluation)
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct PluginsStore {
    store: EntityStore<Plugin>,
}

static INDEX_FNS: &[IndexFn<Plugin>] = &[("by_name", |p: &Plugin| Some(p.name.clone()))];

impl PluginsStore {
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        Self {
            store: EntityStore::new(
                provider,
                "/plugins/",
                "plugins",
                Some(validate),
                INDEX_FNS,
            )
            .await,
        }
    }

    pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<Plugin>>> {
        self.store.list()
    }

    pub fn get_by_name(&self, name: &str) -> Option<ResourceEntry<Plugin>> {
        self.store.get_by_secondary("by_name", name)
    }

    pub fn latest_mod_revision(&self) -> i64 {
        self.store.latest_mod_revision()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_valid() {
        assert!(jsonschema::meta::is_valid(&SCHEMA));
    }

    #[test]
    fn minimal_bytes_source_round_trip() {
        let v: Plugin = serde_json::from_value(serde_json::json!({
            "name": "rate-by-header",
            "kind": "wasm",
            "source": { "type": "bytes", "bytes_base64": "AGFzbQE=" },
            "hooks": ["on_request_received"]
        }))
        .unwrap();
        assert_eq!(v.name, "rate-by-header");
        assert!(v.enabled);
        assert!(v.fail_open);
        assert!(!v.required);
        assert_eq!(v.timeout_ms, 50);
    }

    #[test]
    fn url_source_round_trip() {
        let v: Plugin = serde_json::from_value(serde_json::json!({
            "name": "x",
            "kind": "wasm",
            "source": {
                "type": "url",
                "url": "https://example.com/p.wasm",
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
            },
            "hooks": ["on_request_received"]
        }))
        .unwrap();
        match v.source {
            PluginSource::Url { sha256, .. } => assert!(sha256.is_some()),
            _ => panic!("expected url source"),
        }
    }

    #[test]
    fn unknown_hook_rejected() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "kind": "wasm",
            "source": { "type": "bytes", "bytes_base64": "AA==" },
            "hooks": ["post_upstream"]
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn unknown_source_type_rejected() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "kind": "wasm",
            "source": { "type": "ftp", "url": "ftp://x" },
            "hooks": ["on_request_received"]
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn timeout_capped() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "kind": "wasm",
            "source": { "type": "bytes", "bytes_base64": "AA==" },
            "hooks": ["on_request_received"],
            "timeout_ms": 99999
        }));
        assert!(!e.flag().valid);
    }
}
