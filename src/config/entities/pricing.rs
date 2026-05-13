//! Custom pricing override entity.
//!
//! Lets operators override the LiteLLM-baked pricing table for
//! specific upstream models — useful for self-hosted models with no
//! public pricing, negotiated enterprise rates, or proprietary
//! pre-launch models. Look-up sits in front of `Pricing::embedded`
//! in the observability plugin's cost computation.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ConfigProvider, EntityStore, IndexFn, ResourceEntry};
use crate::utils::jsonschema::format_evaluation_error;

static SCHEMA: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("pricing-schema.json"))
        .expect("Invalid JSON document for PricingOverride schema")
});
pub static SCHEMA_VALIDATOR: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    jsonschema::validator_for(&SCHEMA).expect("Invalid JSON schema for PricingOverride")
});

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PricingOverride {
    /// Upstream model identifier this row overrides. Matches the
    /// `Model.model` field (i.e. what gets sent to the provider, not
    /// the gateway-side alias). E.g. `gpt-4o-mini`, `claude-opus-4-7`,
    /// `meta-llama/Llama-3.1-70B-Instruct`.
    pub model: String,
    /// USD per 1 000 000 input (prompt) tokens.
    pub input_per_1m_usd: f64,
    /// USD per 1 000 000 output (completion) tokens.
    pub output_per_1m_usd: f64,
    /// USD per 1 000 000 cache-read tokens. Defaults to
    /// `input_per_1m_usd` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_per_1m_usd: Option<f64>,
    /// USD per 1 000 000 cache-write tokens (Anthropic-style). Defaults
    /// to `input_per_1m_usd` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_per_1m_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl PricingOverride {
    /// Per-token cost in USD (divides per-1M into per-1).
    #[inline]
    pub fn input_per_token(&self) -> f64 {
        self.input_per_1m_usd / 1_000_000.0
    }
    #[inline]
    pub fn output_per_token(&self) -> f64 {
        self.output_per_1m_usd / 1_000_000.0
    }
    #[inline]
    pub fn cache_read_per_token(&self) -> f64 {
        self.cache_read_per_1m_usd
            .unwrap_or(self.input_per_1m_usd)
            / 1_000_000.0
    }
    #[inline]
    pub fn cache_write_per_token(&self) -> f64 {
        self.cache_write_per_1m_usd
            .unwrap_or(self.input_per_1m_usd)
            / 1_000_000.0
    }
}

fn validate(key: &str, value: &PricingOverride) -> Result<(), String> {
    let evaluation = SCHEMA_VALIDATOR.evaluate(
        &serde_json::to_value(value).map_err(|e| format!("{e}"))?,
    );
    if !evaluation.flag().valid {
        return Err(format!(
            r#"JSON schema validation error on pricing override "{key}": {}"#,
            format_evaluation_error(&evaluation)
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct PricingOverridesStore {
    store: EntityStore<PricingOverride>,
}

static INDEX_FNS: &[IndexFn<PricingOverride>] =
    &[("by_model", |p: &PricingOverride| Some(p.model.clone()))];

impl PricingOverridesStore {
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        Self {
            store: EntityStore::new(
                provider,
                "/pricing/",
                "pricing",
                Some(validate),
                INDEX_FNS,
            )
            .await,
        }
    }

    pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<PricingOverride>>> {
        self.store.list()
    }

    /// Look up an override by the upstream model string. This is the
    /// hot-path call from the cost computation — must stay cheap.
    pub fn get_by_model(&self, model: &str) -> Option<ResourceEntry<PricingOverride>> {
        self.store.get_by_secondary("by_model", model)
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
        let v: PricingOverride = serde_json::from_value(serde_json::json!({
            "model": "gpt-4o-mini",
            "input_per_1m_usd": 0.15,
            "output_per_1m_usd": 0.60
        }))
        .unwrap();
        assert_eq!(v.model, "gpt-4o-mini");
        assert!(v.cache_read_per_1m_usd.is_none());
    }

    #[test]
    fn per_token_conversion() {
        let v = PricingOverride {
            model: "x".into(),
            input_per_1m_usd: 5.0,
            output_per_1m_usd: 15.0,
            cache_read_per_1m_usd: None,
            cache_write_per_1m_usd: None,
            description: None,
        };
        assert!((v.input_per_token() - 0.000_005).abs() < 1e-12);
        assert!((v.output_per_token() - 0.000_015).abs() < 1e-12);
        // Cache defaults to input.
        assert!((v.cache_read_per_token() - 0.000_005).abs() < 1e-12);
    }

    #[test]
    fn rejects_negative_price() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "model": "x",
            "input_per_1m_usd": -1.0,
            "output_per_1m_usd": 0.0
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn rejects_missing_required() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "model": "x"
        }));
        assert!(!e.flag().valid);
    }
}
