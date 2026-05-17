//! Prompt template entity. Pure savings system today — stored in
//! etcd at `/llmrails/prompts/{id}`, surfaced via the admin UI and
//! `/admin/prompts` CRUD. Future commits can wire it into the
//! playground, route-level injection, or per-key defaults.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ConfigProvider, EntityStore, IndexFn, ResourceEntry};
use crate::utils::jsonschema::format_evaluation_error;

static SCHEMA: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("prompts-schema.json"))
        .expect("Invalid JSON document for Prompt schema")
});
pub static SCHEMA_VALIDATOR: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| jsonschema::validator_for(&SCHEMA).expect("Invalid JSON schema for Prompt"));

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PromptVariable {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Prompt {
    /// Stable, human-readable identifier. Doubles as the lookup key
    /// for "use prompt X in the playground"-style references.
    pub name: String,
    /// Mustache-style `{{variable}}` placeholders are supported and
    /// substituted by the proxy when a request references this
    /// prompt via `PromptRef`.
    pub body: String,
    /// Monotonically-increasing version stamp. Operators bump this
    /// on each meaningful content change so request-side pinning
    /// (`{"prompt": {"id": "...", "version": N}}`) can target a
    /// specific revision later. Today the proxy stores only the
    /// current version; immutable past-version retention is a
    /// follow-up. Defaults to 1 for backwards compatibility with
    /// prompts written before this field existed.
    #[serde(default = "default_version")]
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<PromptVariable>,
}

fn default_version() -> u64 {
    1
}

fn validate(key: &str, value: &Prompt) -> Result<(), String> {
    let evaluation =
        SCHEMA_VALIDATOR.evaluate(&serde_json::to_value(value).map_err(|e| format!("{e}"))?);
    if !evaluation.flag().valid {
        return Err(format!(
            r#"JSON schema validation error on prompt "{key}": {}"#,
            format_evaluation_error(&evaluation)
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct PromptsStore {
    store: EntityStore<Prompt>,
    /// Kept alongside the in-memory store so the resolver can do
    /// pin-to-old-version reads against `/prompt_versions/{id}/{N}`
    /// without re-plumbing the provider through every call site.
    /// `ConfigProvider: Send + Sync` is part of the trait so the
    /// trait object is implicitly Send + Sync — no need for the
    /// explicit `+ Send + Sync` bound that would break method
    /// resolution against `impl dyn ConfigProvider`.
    provider: Arc<dyn ConfigProvider>,
}

static INDEX_FNS: &[IndexFn<Prompt>] = &[("by_name", |p: &Prompt| Some(p.name.clone()))];

impl PromptsStore {
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        Self {
            store: EntityStore::new(
                provider.clone(),
                "/prompts/",
                "prompts",
                Some(validate),
                INDEX_FNS,
            )
            .await,
            provider,
        }
    }

    pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<Prompt>>> {
        self.store.list()
    }

    /// Fetch a prompt at a specific past version from the
    /// `/prompt_versions/{id}/{N}` audit trail written by the admin
    /// PUT handler. Returns `None` when the version doesn't exist
    /// (either it was pruned past the retention cap or the
    /// pinned version is newer than what's stored). Errors from
    /// the provider are logged and swallowed — the caller treats
    /// "no result" as "version not found" so a flaky etcd doesn't
    /// surface as a confusing 500.
    pub async fn get_versioned(&self, id: &str, version: u64) -> Option<Prompt> {
        let key = format!("/prompt_versions/{id}/{version}");
        match self.provider.get::<Prompt>(&key).await {
            Ok(Some(entry)) => Some(entry.value),
            Ok(None) => None,
            Err(err) => {
                log::warn!("prompts: get_versioned({id}, {version}) failed: {err}; returning None",);
                None
            }
        }
    }

    pub fn get_by_name(&self, name: &str) -> Option<ResourceEntry<Prompt>> {
        self.store.get_by_secondary("by_name", name)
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
    fn minimal_round_trip() {
        let v: Prompt = serde_json::from_value(serde_json::json!({
            "name": "summarise-article",
            "body": "Summarise the following article in 3 bullet points:\n{{article}}"
        }))
        .unwrap();
        assert_eq!(v.name, "summarise-article");
        assert!(v.tags.is_empty());
        assert!(v.variables.is_empty());
    }

    #[test]
    fn rejects_empty_body() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "body": ""
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn rejects_invalid_variable_name() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "body": "hi",
            "variables": [{ "name": "1-bad" }]
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn rejects_oversize_body() {
        let body = "a".repeat(70_000);
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "body": body
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn version_defaults_to_one_when_absent() {
        let v: Prompt = serde_json::from_value(serde_json::json!({
            "name": "hello",
            "body": "hi"
        }))
        .unwrap();
        assert_eq!(v.version, 1);
    }

    #[test]
    fn version_round_trips_explicit_value() {
        let v: Prompt = serde_json::from_value(serde_json::json!({
            "name": "hello",
            "body": "hi",
            "version": 7
        }))
        .unwrap();
        assert_eq!(v.version, 7);
        // Round-trip back to JSON keeps the version visible.
        let back = serde_json::to_value(&v).unwrap();
        assert_eq!(back["version"], 7);
    }

    #[test]
    fn rejects_version_zero() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "body": "hi",
            "version": 0
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn accepts_full_payload() {
        let v: Prompt = serde_json::from_value(serde_json::json!({
            "name": "translate",
            "body": "Translate {{text}} to {{target_lang}}",
            "description": "Bilingual rewrite",
            "tags": ["translation", "i18n"],
            "variables": [
                { "name": "text", "required": true },
                { "name": "target_lang", "description": "ISO 639-1", "default": "en" }
            ]
        }))
        .unwrap();
        assert_eq!(v.variables.len(), 2);
        assert_eq!(v.tags, vec!["translation", "i18n"]);
    }
}
