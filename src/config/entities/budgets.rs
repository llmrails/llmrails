//! Budget entity: a spending cap on a `(scope_kind, scope_id)` for a
//! recurring period. Enforced by [`BudgetPlugin`] in `pre_upstream`,
//! evaluated against the [`SpendAggregator`].
//!
//! [`BudgetPlugin`]: crate::proxy::plugin::BudgetPlugin
//! [`SpendAggregator`]: crate::spend::SpendAggregator

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ConfigProvider, EntityStore, IndexFn, ResourceEntry};
use crate::{
    spend::{Period, ScopeKind},
    utils::jsonschema::format_evaluation_error,
};

static SCHEMA: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("budgets-schema.json"))
        .expect("Invalid JSON document for Budget schema")
});
pub static SCHEMA_VALIDATOR: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| jsonschema::validator_for(&SCHEMA).expect("Invalid JSON schema for Budget"));

/// What the BudgetPlugin does when a request would push the scope's
/// cumulative spend past [`Budget::limit_usd`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BudgetAction {
    /// Allow the request through but emit a metric / log warning.
    Warn,
    /// Reject the request with HTTP 429 + `x-llmrails-budget-exceeded`.
    Block,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Budget {
    pub name: String,
    pub scope_kind: ScopeKind,
    pub scope_id: String,
    pub period: Period,
    /// Absolute spend cap, in USD. Inclusive — a budget of 1.00 USD
    /// blocks the request that would land cumulative spend at or
    /// above 1.00 USD.
    pub limit_usd: f64,
    pub action: BudgetAction,
}

fn validate(key: &str, value: &Budget) -> Result<(), String> {
    let evaluation = SCHEMA_VALIDATOR.evaluate(
        &serde_json::to_value(value)
            .map_err(|e| format!("Failed to serialize budget for validation: {}", e))?,
    );
    if !evaluation.flag().valid {
        return Err(format!(
            r#"JSON schema validation error on budget "{key}": {}"#,
            format_evaluation_error(&evaluation)
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct BudgetsStore {
    store: EntityStore<Budget>,
}

static INDEX_FNS: &[IndexFn<Budget>] = &[("by_name", |b: &Budget| Some(b.name.clone()))];

impl BudgetsStore {
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        Self {
            store: EntityStore::new(provider, "/budgets/", "budgets", Some(validate), INDEX_FNS)
                .await,
        }
    }

    pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<Budget>>> {
        self.store.list()
    }

    pub fn get_by_name(&self, name: &str) -> Option<ResourceEntry<Budget>> {
        self.store.get_by_secondary("by_name", name)
    }

    /// All budgets matching a particular `(scope_kind, scope_id)`,
    /// in arbitrary order. Returns an owned vec to keep the call site
    /// free of map-lock concerns.
    pub fn for_scope(&self, kind: ScopeKind, scope_id: &str) -> Vec<ResourceEntry<Budget>> {
        self.list()
            .values()
            .filter(|e| e.scope_kind == kind && e.scope_id == scope_id)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::{SCHEMA, SCHEMA_VALIDATOR, format_evaluation_error};

    #[test]
    fn schema_is_valid() {
        assert!(jsonschema::meta::is_valid(&SCHEMA));
    }

    #[rstest::rstest]
    #[case::ok_block(json!({
        "name": "key-daily-cap",
        "scope_kind": "key",
        "scope_id": "8e65fd4a-53c0-4930-80b3-5158d06d9dfd",
        "period": "daily",
        "limit_usd": 5.00,
        "action": "block"
    }), true, None)]
    #[case::ok_warn_zero(json!({
        "name": "warn-only",
        "scope_kind": "model",
        "scope_id": "m1",
        "period": "monthly",
        "limit_usd": 0,
        "action": "warn"
    }), true, None)]
    #[case::bad_scope_kind(json!({
        "name": "x",
        "scope_kind": "team",
        "scope_id": "t1",
        "period": "daily",
        "limit_usd": 1.0,
        "action": "block"
    }), false, Some(r#"property "/scope_kind" validation failed: "team" is not one of "key", "model" or "provider""#.to_string()))]
    #[case::negative_limit(json!({
        "name": "x",
        "scope_kind": "key",
        "scope_id": "k1",
        "period": "daily",
        "limit_usd": -1,
        "action": "block"
    }), false, Some(r#"property "/limit_usd" validation failed: -1 is less than the minimum of 0"#.to_string()))]
    #[case::missing_required(json!({
        "name": "x",
        "scope_kind": "key",
        "scope_id": "k1"
    }), false, Some("property \"/\" validation failed: \"period\" is a required property\nproperty \"/\" validation failed: \"limit_usd\" is a required property\nproperty \"/\" validation failed: \"action\" is a required property".to_string()))]
    fn schema_cases(
        #[case] input: serde_json::Value,
        #[case] ok: bool,
        #[case] expected_error: Option<String>,
    ) {
        let evaluation = SCHEMA_VALIDATOR.evaluate(&input);
        assert_eq!(evaluation.flag().valid, ok, "unexpected evaluation result");
        if !ok {
            assert_eq!(
                format_evaluation_error(&evaluation),
                expected_error.unwrap(),
            );
        }
    }
}
