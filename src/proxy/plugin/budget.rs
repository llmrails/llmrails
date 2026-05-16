//! Budget enforcement plugin.
//!
//! In `pre_upstream`, the plugin walks all [`Budget`] entries that
//! apply to the current request (key / model / provider scopes) and
//! compares their `limit_usd` against the spend the
//! [`SpendAggregator`] reports for the budget's period. When the
//! limit is at or above the cap and the budget's action is
//! [`BudgetAction::Block`], the request is rejected.
//!
//! The plugin only checks **already-recorded** spend. A single
//! request that pushes the cumulative total above the cap is allowed
//! to complete; the next request to the same scope is rejected. This
//! "lagging budget" semantics is intentional — pre-flight cost
//! estimation requires an accurate input-token count which we don't
//! have until we hit the provider. It bounds overshoot to one
//! in-flight request per scope, which is acceptable for v1.
//!
//! [`Budget`]: crate::config::entities::Budget
//! [`BudgetAction`]: crate::config::entities::BudgetAction
//! [`SpendAggregator`]: crate::spend::SpendAggregator

use std::{sync::Arc, time::SystemTime};

use async_trait::async_trait;
use axum::{
    Json,
    body::Body,
    response::{IntoResponse, Response},
};
use http::StatusCode;
use log::warn;
use metrics::counter;
use serde_json::json;
use thiserror::Error;

use crate::{
    config::entities::{ApiKey, Budget, BudgetAction, Model, ResourceEntry},
    proxy::{
        context::RequestContext,
        plugin::{
            rate_limit::RateLimitError,
            types::{Plugin, PluginRejection},
        },
    },
    spend::{ScopeKind, SpendAggregator},
    webhooks::WebhookDispatcher,
};

/// HTTP-level error returned when a `Block` budget rejects a request.
#[derive(Debug, Error)]
#[error("Budget '{budget_name}' exceeded for scope {scope_kind}:{scope_id}")]
pub struct BudgetExceededError {
    pub budget_name: String,
    pub scope_kind: String,
    pub scope_id: String,
}

impl IntoResponse for BudgetExceededError {
    fn into_response(self) -> Response {
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            [("x-llmrails-budget-exceeded", self.budget_name.as_str())],
            Json(json!({
                "error": {
                    "message": format!(
                        "Budget '{}' exceeded for {} '{}'",
                        self.budget_name, self.scope_kind, self.scope_id
                    ),
                    "type": "billing_error",
                    "code": "budget_exceeded"
                }
            })),
        )
            .into_response();
        // Promote the body shape to RateLimitError::Raw later for
        // PluginRejection plumbing; here we just want the Response
        // ready for direct emission.
        resp.extensions_mut().insert(());
        resp
    }
}

/// Pre-upstream budget enforcement.
pub struct BudgetPlugin {
    spend: Arc<SpendAggregator>,
    webhooks: Option<WebhookDispatcher>,
}

impl std::fmt::Debug for BudgetPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BudgetPlugin").finish()
    }
}

impl BudgetPlugin {
    pub fn new(spend: Arc<SpendAggregator>) -> Self {
        Self {
            spend,
            webhooks: None,
        }
    }

    pub fn with_webhooks(mut self, dispatcher: WebhookDispatcher) -> Self {
        self.webhooks = Some(dispatcher);
        self
    }

    /// Evaluate all budgets attached to `scope` and decide whether
    /// the request is allowed through. Returns the first budget that
    /// breaches with action=Block; emits a `warn`-level log entry for
    /// every budget that breaches with action=Warn but doesn't gate.
    ///
    /// `projected_usd` is the upper-bound cost of the in-flight
    /// request (prompt + max completion, priced via the same overrides
    /// the observability layer uses post-upstream). It is added to the
    /// recorded spend before the comparison so a single oversized
    /// request can't blow past the cap when there is small remaining
    /// headroom. `0.0` collapses to the pre-change "lagging budget"
    /// behaviour, which is what we use when no token estimate is
    /// available or pricing data is missing.
    fn evaluate_scope(
        &self,
        kind: ScopeKind,
        scope_id: &str,
        budgets: &[Budget],
        now: SystemTime,
        projected_usd: f64,
    ) -> Option<BudgetExceededError> {
        for budget in budgets {
            if budget.scope_kind != kind || budget.scope_id != scope_id {
                continue;
            }
            // Cluster-aware: sums local + peer-pod snapshots so a
            // budget configured globally stays enforced even when
            // the spend lands on a different pod than the request.
            let spent = self
                .spend
                .cost_in_period_aggregated(budget.period, kind, scope_id, now)
                + projected_usd;
            if spent < budget.limit_usd {
                continue;
            }
            match budget.action {
                BudgetAction::Block => {
                    counter!(
                        BUDGET_EXCEEDED_METRIC,
                        "action" => "block",
                        "scope_kind" => kind_label(kind),
                    )
                    .increment(1);
                    if let Some(dispatch) = &self.webhooks {
                        dispatch.emit(
                            crate::config::entities::webhooks::events::BUDGET_EXCEEDED,
                            &serde_json::json!({
                                "budget": budget.name,
                                "scope_kind": kind_label(kind),
                                "scope_id": scope_id,
                                "limit_usd": budget.limit_usd,
                                "spent_usd": spent,
                            }),
                        );
                    }
                    return Some(BudgetExceededError {
                        budget_name: budget.name.clone(),
                        scope_kind: kind_label(kind).to_string(),
                        scope_id: scope_id.to_string(),
                    });
                }
                BudgetAction::Warn => {
                    counter!(
                        BUDGET_EXCEEDED_METRIC,
                        "action" => "warn",
                        "scope_kind" => kind_label(kind),
                    )
                    .increment(1);
                    warn!(
                        "budget '{}' exceeded ({:.4} USD >= {:.4} USD) for {}:{} — warn mode, allowing through",
                        budget.name,
                        spent,
                        budget.limit_usd,
                        kind_label(kind),
                        scope_id,
                    );
                    if let Some(dispatch) = &self.webhooks {
                        dispatch.emit(
                            crate::config::entities::webhooks::events::BUDGET_WARN,
                            &serde_json::json!({
                                "budget": budget.name,
                                "scope_kind": kind_label(kind),
                                "scope_id": scope_id,
                                "limit_usd": budget.limit_usd,
                                "spent_usd": spent,
                            }),
                        );
                    }
                }
            }
        }
        None
    }
}

const BUDGET_EXCEEDED_METRIC: &str = "llmrails_budget_exceeded_total";

fn kind_label(k: ScopeKind) -> &'static str {
    match k {
        ScopeKind::Key => "key",
        ScopeKind::Model => "model",
        ScopeKind::Provider => "provider",
    }
}

#[async_trait]
impl Plugin for BudgetPlugin {
    fn name(&self) -> &'static str {
        "budget"
    }

    async fn pre_upstream(&self, ctx: &mut RequestContext) -> Result<(), PluginRejection> {
        let (model, key, estimate) = {
            let ext = ctx.extensions().await;
            let m = ext.get::<ResourceEntry<Model>>().cloned();
            let k = ext.get::<ResourceEntry<ApiKey>>().cloned();
            let e = ext.get::<crate::proxy::PromptTokenEstimate>().cloned();
            match (m, k) {
                (Some(m), Some(k)) => (m, k, e),
                _ => return Ok(()),
            }
        };

        let budgets = ctx.app_state().resources().budgets.list();
        if budgets.is_empty() {
            return Ok(());
        }
        // Snapshot the budget values into a plain `Vec<Budget>`. The
        // resource ids are not needed by enforcement and dropping the
        // wrapper keeps evaluate_scope easily unit-testable.
        let all: Vec<Budget> = budgets.values().map(|e| (**e).clone()).collect();
        let now = SystemTime::now();
        let projected_usd = estimate
            .as_ref()
            .map(|e| project_request_cost(e, ctx.app_state()))
            .unwrap_or(0.0);

        // Walk all three scopes: key, model, provider. The first
        // Block budget that fires wins; Warns log but don't gate.
        for (kind, scope_id) in [
            (ScopeKind::Key, key.id.as_str()),
            (ScopeKind::Model, model.id.as_str()),
            (ScopeKind::Provider, model.provider_id.as_str()),
        ] {
            if let Some(err) = self.evaluate_scope(kind, scope_id, &all, now, projected_usd) {
                let resp = err.into_response();
                let (parts, body) = resp.into_parts();
                return Err(PluginRejection::RateLimit(RateLimitError::Raw(Response::<
                    Body,
                >::from_parts(
                    parts, body,
                ))));
            }
        }

        Ok(())
    }
}

/// Upper-bound USD cost for the in-flight request, mirroring the
/// override-then-embedded precedence the observability layer uses
/// when it records the *actual* cost post-upstream. Returns `0.0`
/// when no pricing row matches — the request is allowed through
/// (no projection ⇒ no extra gating), matching the pre-change
/// "lagging budget" semantics.
fn project_request_cost(
    estimate: &crate::proxy::PromptTokenEstimate,
    state: &crate::proxy::AppState,
) -> f64 {
    let prompt = f64::from(estimate.prompt_tokens);
    let completion = f64::from(estimate.max_completion_tokens.unwrap_or(0));
    if prompt == 0.0 && completion == 0.0 {
        return 0.0;
    }
    let resources = state.resources();
    if let Some(over) = resources.pricing_overrides.get_by_model(&estimate.model_id) {
        return prompt * over.input_per_token() + completion * over.output_per_token();
    }
    if let Some(row) = llmrails_core::pricing::Pricing::embedded()
        .lookup(&estimate.provider_type, &estimate.model_id)
    {
        let input_rate = row.input_cost_per_token.unwrap_or(0.0);
        let output_rate = row.output_cost_per_token.unwrap_or(0.0);
        return prompt * input_rate + completion * output_rate;
    }
    0.0
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::config::entities::Budget;
    use crate::spend::Period;

    fn budget(
        name: &str,
        kind: ScopeKind,
        scope_id: &str,
        limit: f64,
        action: BudgetAction,
    ) -> Budget {
        Budget {
            name: name.into(),
            scope_kind: kind,
            scope_id: scope_id.into(),
            period: Period::Daily,
            limit_usd: limit,
            action,
        }
    }

    fn at_2026_05_11() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(20_584 * 86_400)
    }

    #[test]
    fn under_limit_allows() {
        let spend = Arc::new(SpendAggregator::new());
        spend.record(ScopeKind::Key, "k1", 0.50, 0, 0, at_2026_05_11());
        let plug = BudgetPlugin::new(spend);

        let b = budget("cap", ScopeKind::Key, "k1", 1.00, BudgetAction::Block);
        let err = plug.evaluate_scope(ScopeKind::Key, "k1", &[b], at_2026_05_11(), 0.0);
        assert!(err.is_none());
    }

    #[test]
    fn over_limit_blocks() {
        let spend = Arc::new(SpendAggregator::new());
        spend.record(ScopeKind::Key, "k1", 2.00, 0, 0, at_2026_05_11());
        let plug = BudgetPlugin::new(spend);

        let b = budget("cap", ScopeKind::Key, "k1", 1.00, BudgetAction::Block);
        let err = plug.evaluate_scope(ScopeKind::Key, "k1", &[b], at_2026_05_11(), 0.0);
        let err = err.expect("expected block");
        assert_eq!(err.budget_name, "cap");
        assert_eq!(err.scope_kind, "key");
        assert_eq!(err.scope_id, "k1");
    }

    #[test]
    fn warn_action_does_not_block() {
        let spend = Arc::new(SpendAggregator::new());
        spend.record(ScopeKind::Key, "k1", 99.00, 0, 0, at_2026_05_11());
        let plug = BudgetPlugin::new(spend);

        let b = budget("loud", ScopeKind::Key, "k1", 1.00, BudgetAction::Warn);
        let err = plug.evaluate_scope(ScopeKind::Key, "k1", &[b], at_2026_05_11(), 0.0);
        assert!(err.is_none(), "warn action must let traffic through");
    }

    #[test]
    fn budget_for_other_scope_is_ignored() {
        let spend = Arc::new(SpendAggregator::new());
        spend.record(ScopeKind::Key, "k1", 100.00, 0, 0, at_2026_05_11());
        let plug = BudgetPlugin::new(spend);

        // Budget is for a *different* scope; same plugin call should
        // not match.
        let b = budget("other", ScopeKind::Key, "k2", 1.00, BudgetAction::Block);
        let err = plug.evaluate_scope(ScopeKind::Key, "k1", &[b], at_2026_05_11(), 0.0);
        assert!(err.is_none());
    }

    #[test]
    fn projection_tips_block_below_recorded() {
        // 0.80 already recorded + 0.30 projected = 1.10, over the
        // 1.00 cap → block, even though the recorded spend alone
        // (0.80) is under the limit.
        let spend = Arc::new(SpendAggregator::new());
        spend.record(ScopeKind::Key, "k1", 0.80, 0, 0, at_2026_05_11());
        let plug = BudgetPlugin::new(spend);

        let b = budget("cap", ScopeKind::Key, "k1", 1.00, BudgetAction::Block);
        let err = plug.evaluate_scope(ScopeKind::Key, "k1", &[b], at_2026_05_11(), 0.30);
        assert!(err.is_some(), "projected spend must tip the budget");
    }

    #[test]
    fn zero_projection_matches_legacy_behaviour() {
        // Regression: a `0.0` projection must behave identically to
        // the pre-change `evaluate_scope` signature so requests
        // without a token estimate aren't gated on hypothetical cost.
        let spend = Arc::new(SpendAggregator::new());
        spend.record(ScopeKind::Key, "k1", 0.50, 0, 0, at_2026_05_11());
        let plug = BudgetPlugin::new(spend);

        let b = budget("cap", ScopeKind::Key, "k1", 1.00, BudgetAction::Block);
        let err = plug.evaluate_scope(ScopeKind::Key, "k1", &[b], at_2026_05_11(), 0.0);
        assert!(err.is_none());
    }
}
