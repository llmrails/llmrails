//! Webhook entity: an outbound HTTP target that fires on configured
//! event categories. Pairs with the dispatcher in
//! `src/webhooks/mod.rs`.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ConfigProvider, EntityStore, IndexFn, ResourceEntry};
use crate::utils::jsonschema::format_evaluation_error;

static SCHEMA: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("webhooks-schema.json"))
        .expect("Invalid JSON document for Webhook schema")
});
pub static SCHEMA_VALIDATOR: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| jsonschema::validator_for(&SCHEMA).expect("Invalid JSON schema for Webhook"));

/// Canonical event category names. Producers (budget plugin, health
/// monitor, audit middleware) emit one of these strings; dispatcher
/// matches against subscriber lists.
pub mod events {
    pub const BUDGET_WARN: &str = "budget.warn";
    pub const BUDGET_EXCEEDED: &str = "budget.exceeded";
    pub const PROVIDER_DOWN: &str = "provider.down";
    pub const PROVIDER_RECOVERED: &str = "provider.recovered";
    pub const AUDIT_WRITE: &str = "audit.write";
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Webhook {
    pub name: String,
    pub url: String,
    pub events: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    #[serde(default = "default_enabled", skip_serializing_if = "is_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}
fn is_enabled(v: &bool) -> bool {
    *v
}

fn validate(key: &str, value: &Webhook) -> Result<(), String> {
    let evaluation = SCHEMA_VALIDATOR.evaluate(
        &serde_json::to_value(value).map_err(|e| format!("{e}"))?,
    );
    if !evaluation.flag().valid {
        return Err(format!(
            r#"JSON schema validation error on webhook "{key}": {}"#,
            format_evaluation_error(&evaluation)
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct WebhooksStore {
    store: EntityStore<Webhook>,
}

static INDEX_FNS: &[IndexFn<Webhook>] = &[("by_name", |w: &Webhook| Some(w.name.clone()))];

impl WebhooksStore {
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        Self {
            store: EntityStore::new(
                provider,
                "/webhooks/",
                "webhooks",
                Some(validate),
                INDEX_FNS,
            )
            .await,
        }
    }

    pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<Webhook>>> {
        self.store.list()
    }

    pub fn get_by_name(&self, name: &str) -> Option<ResourceEntry<Webhook>> {
        self.store.get_by_secondary("by_name", name)
    }

    /// Snapshot of every webhook subscribed to `event`. Cheap because
    /// we walk the small subscriber list — the proxy never sends an
    /// event that has zero subscribers, so the read amortises out.
    pub fn subscribers_to(&self, event: &str) -> Vec<ResourceEntry<Webhook>> {
        self.list()
            .values()
            .filter(|w| w.enabled && w.events.iter().any(|e| e == event))
            .cloned()
            .collect()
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
    fn requires_url() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "events": ["budget.warn"]
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn url_must_be_http_or_https() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "url": "ftp://bad",
            "events": ["budget.warn"]
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn unknown_event_rejected() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "url": "https://example.com",
            "events": ["custom.event"]
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn minimal_round_trip() {
        let v: Webhook = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "url": "https://hooks.example.com/llmrails",
            "events": ["budget.exceeded"]
        }))
        .unwrap();
        assert_eq!(v.name, "ops");
        assert!(v.enabled);
    }
}
