//! Vendored pricing table and per-request cost computation.
//!
//! Source of truth is BerriAI/litellm's `model_prices_and_context_window.json`
//! (vendored at `data/pricing.json`; refresh with `scripts/update-pricing.sh`).
//! That file enumerates ~2700 models across ~80 LiteLLM providers, with
//! per-token input/output rates plus optional cached-read / cache-write
//! tiers.
//!
//! Rates in the file are **per token** (e.g. `0.0000025` for $2.50/1M).
//! `compute_cost` multiplies straight through; no extra division.
//!
//! ## Lookup semantics
//!
//! llmrails's provider identifiers (`provider_type()` on `ProviderConfig`) are
//! mapped to one or more LiteLLM provider names via [`litellm_providers_for`].
//! For each candidate provider, lookup tries in order:
//!
//! 1. Exact match on the model string as given.
//! 2. Exact match with the LiteLLM-style `<provider>/<model>` prefix added.
//! 3. Longest matching prefix on the model string.
//!
//! A miss returns `None` so callers can distinguish "unknown" from "$0.00".

use std::{
    collections::HashMap,
    sync::OnceLock,
};

use serde::Deserialize;

use crate::types::common::Usage;

const EMBEDDED_PRICING_JSON: &str = include_str!("../data/pricing.json");
const SAMPLE_KEY: &str = "sample_spec";

/// Per-token rates for a single model row from the LiteLLM file.
///
/// All cost fields are optional because the upstream schema is sparse:
/// embedding rows have no `output_cost_per_token`, audio rows have
/// `input_cost_per_audio_token` instead, etc. Missing fields are treated
/// as zero by [`compute_cost_for`].
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct ModelPricing {
    pub litellm_provider: Option<String>,
    pub mode: Option<String>,
    pub input_cost_per_token: Option<f64>,
    pub output_cost_per_token: Option<f64>,
    pub cache_read_input_token_cost: Option<f64>,
    pub cache_creation_input_token_cost: Option<f64>,
    pub max_input_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
}

/// Read-mostly pricing index. Built once at startup from the embedded JSON.
#[derive(Debug)]
pub struct Pricing {
    /// Exact `(litellm_provider, key)` lookup, where `key` is the model
    /// string both with and without the `<provider>/` prefix.
    exact: HashMap<(String, String), ModelPricing>,
    /// Per-LiteLLM-provider list of rows, sorted by descending model-key
    /// length so that prefix matches prefer the more specific row.
    by_provider: HashMap<String, Vec<(String, ModelPricing)>>,
}

impl Pricing {
    /// Parse the LiteLLM-style JSON document into an index.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        // Two-step parse: the file's `sample_spec` row uses descriptive
        // strings ("max input tokens, if the provider specifies it…") in
        // numeric slots, so a direct `HashMap<_, ModelPricing>` deser
        // fails on the very first row alphabetically. Take the raw Value
        // first, drop sample_spec, then deserialize the remaining rows.
        let raw: HashMap<String, serde_json::Value> = serde_json::from_str(json)?;

        let mut exact: HashMap<(String, String), ModelPricing> = HashMap::new();
        let mut by_provider: HashMap<String, Vec<(String, ModelPricing)>> = HashMap::new();

        for (key, value) in raw {
            if key == SAMPLE_KEY {
                continue;
            }
            let row: ModelPricing = match serde_json::from_value(value) {
                Ok(r) => r,
                // Skip any malformed rows rather than fail the whole load.
                // Worst case the row is "cost unknown", which is the
                // same as if it weren't in the file at all.
                Err(_) => continue,
            };
            let Some(provider) = row.litellm_provider.as_deref() else {
                continue;
            };
            if provider.is_empty() {
                continue;
            }
            let provider = provider.to_string();

            // LiteLLM keys are sometimes prefixed (`gemini/gemini-2.5-pro`)
            // and sometimes not (`gpt-4o`). Index both forms so callers
            // don't have to guess which one their configured upstream
            // model uses.
            let stripped = key
                .strip_prefix(&format!("{provider}/"))
                .map(|s| s.to_string());

            exact.insert((provider.clone(), key.clone()), row.clone());
            if let Some(ref s) = stripped {
                exact.insert((provider.clone(), s.clone()), row.clone());
            }

            let bucket = by_provider.entry(provider).or_default();
            bucket.push((key, row.clone()));
            if let Some(s) = stripped {
                bucket.push((s, row));
            }
        }

        for rows in by_provider.values_mut() {
            rows.sort_by_key(|row| std::cmp::Reverse(row.0.len()));
        }

        Ok(Self {
            exact,
            by_provider,
        })
    }

    /// The vendored pricing table that ships with the binary.
    pub fn embedded() -> &'static Pricing {
        static EMBEDDED: OnceLock<Pricing> = OnceLock::new();
        EMBEDDED.get_or_init(|| {
            Pricing::from_json(EMBEDDED_PRICING_JSON)
                .expect("embedded pricing.json must parse at build time")
        })
    }

    /// Resolve a pricing row for `(llmrails_provider, model)`. See module docs.
    pub fn lookup(&self, llmrails_provider: &str, model: &str) -> Option<&ModelPricing> {
        for litellm_provider in litellm_providers_for(llmrails_provider) {
            if let Some(row) = self
                .exact
                .get(&(litellm_provider.to_string(), model.to_string()))
            {
                return Some(row);
            }
            let prefixed = format!("{litellm_provider}/{model}");
            if let Some(row) = self
                .exact
                .get(&(litellm_provider.to_string(), prefixed))
            {
                return Some(row);
            }

            if let Some(rows) = self.by_provider.get(*litellm_provider) {
                for (candidate_key, row) in rows {
                    if model.starts_with(candidate_key) || candidate_key.starts_with(model) {
                        return Some(row);
                    }
                }
            }
        }
        None
    }

    /// Compute the USD cost of a request, returning `None` when the model
    /// can't be resolved.
    pub fn compute_cost(
        &self,
        llmrails_provider: &str,
        model: &str,
        usage: &Usage,
    ) -> Option<f64> {
        let row = self.lookup(llmrails_provider, model)?;
        Some(compute_cost_for(row, usage))
    }
}

/// Translate an llmrails provider identifier into the corresponding LiteLLM
/// provider names. Some llmrails providers (regional variants) map to the
/// same LiteLLM vendor; some (modelscope, siliconflow, stepfun, zhipuai)
/// have no LiteLLM coverage today and return an empty slice.
fn litellm_providers_for(llmrails_provider: &str) -> &'static [&'static str] {
    match llmrails_provider {
        "openai" => &["openai"],
        "anthropic" => &["anthropic"],
        "gemini" => &["gemini"],
        "deepseek" => &["deepseek"],
        "openrouter" => &["openrouter"],
        "cohere" => &["cohere", "cohere_chat"],
        "fireworks-ai" => &["fireworks_ai"],
        "groq" => &["groq"],
        "xai" => &["xai"],
        "mistral" => &["mistral"],
        "moonshotai" | "moonshotai-cn" => &["moonshot"],
        "azure" => &["azure", "azure_ai", "azure_text"],
        "bedrock" => &["bedrock", "bedrock_converse"],
        // Providers without a LiteLLM mapping today. Cost telemetry is
        // simply absent for these until either LiteLLM adds them or we
        // ship our own rows.
        "modelscope" | "modelscope-cn" | "siliconflow" | "siliconflow-cn"
        | "stepfun" | "zhipuai" => &[],
        _ => &[],
    }
}

fn compute_cost_for(row: &ModelPricing, usage: &Usage) -> f64 {
    let input_tokens = usage.input_tokens.unwrap_or(0) as f64;
    let output_tokens = usage.output_tokens.unwrap_or(0) as f64;
    let cached_read = usage.cache_read_input_tokens.unwrap_or(0) as f64;
    let cache_write = usage.cache_creation_input_tokens.unwrap_or(0) as f64;

    let input_rate = row.input_cost_per_token.unwrap_or(0.0);
    let output_rate = row.output_cost_per_token.unwrap_or(0.0);
    // Anthropic prompt caching uses a write rate higher than the input
    // rate and a read rate lower. OpenAI prompt caching reports only the
    // read rate. Fall back to the input rate where the row lacks a
    // dedicated rate so unknown caching tiers don't yield $0.
    let cached_read_rate = row.cache_read_input_token_cost.unwrap_or(input_rate);
    let cache_write_rate = row
        .cache_creation_input_token_cost
        .unwrap_or(input_rate);

    // `input_tokens` from most providers is inclusive of cached reads
    // and (for Anthropic) cache writes; subtract those to avoid
    // double-charging at the regular input rate. Clamp at zero in case
    // the vendor reports inconsistent values.
    let billable_input = (input_tokens - cached_read - cache_write).max(0.0);

    billable_input * input_rate
        + cached_read * cached_read_rate
        + cache_write * cache_write_rate
        + output_tokens * output_rate
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u32, output: u32) -> Usage {
        Usage {
            input_tokens: Some(input),
            output_tokens: Some(output),
            ..Usage::default()
        }
    }

    #[test]
    fn embedded_loads_and_has_known_models() {
        let p = Pricing::embedded();
        assert!(p.lookup("openai", "gpt-4o").is_some());
        assert!(p.lookup("anthropic", "claude-opus-4-20250514").is_some());
        assert!(p.lookup("gemini", "gemini-2.5-pro").is_some());
        assert!(p.lookup("deepseek", "deepseek-chat").is_some());
    }

    #[test]
    fn unknown_provider_returns_none() {
        let p = Pricing::embedded();
        assert!(p.lookup("never-heard-of-this", "x").is_none());
        // llmrails providers that LiteLLM doesn't cover return None too.
        assert!(p.lookup("zhipuai", "glm-4").is_none());
    }

    #[test]
    fn prefixed_and_unprefixed_keys_both_resolve() {
        let p = Pricing::embedded();
        let bare = p.lookup("gemini", "gemini-2.5-pro").unwrap();
        let with_prefix = p.lookup("gemini", "gemini/gemini-2.5-pro").unwrap();
        assert_eq!(
            bare.input_cost_per_token, with_prefix.input_cost_per_token,
            "prefixed and unprefixed lookups must yield the same row",
        );
    }

    #[test]
    fn fireworks_provider_mapping_works() {
        // llmrails uses `fireworks-ai`, LiteLLM uses `fireworks_ai`.
        let p = Pricing::embedded();
        let rows = p
            .by_provider
            .get("fireworks_ai")
            .expect("fireworks_ai bucket exists in vendored data");
        let any_key = rows[0].0.clone();
        assert!(
            p.lookup("fireworks-ai", &any_key).is_some(),
            "llmrails→litellm provider name mapping should resolve `{any_key}`",
        );
    }

    #[test]
    fn cost_matches_gpt_4o_rates_for_simple_request() {
        let p = Pricing::embedded();
        // gpt-4o snapshot: input 0.0000025/tok, output 0.00001/tok
        // 1k input + 1k output → 0.0025 + 0.01 = 0.0125
        let cost = p
            .compute_cost("openai", "gpt-4o", &usage(1_000, 1_000))
            .unwrap();
        let row = p.lookup("openai", "gpt-4o").unwrap();
        let expected = 1_000.0 * row.input_cost_per_token.unwrap_or(0.0)
            + 1_000.0 * row.output_cost_per_token.unwrap_or(0.0);
        assert!((cost - expected).abs() < 1e-12, "cost was {cost}, expected {expected}");
    }

    #[test]
    fn cost_uses_cached_read_rate_when_provided() {
        let p = Pricing::embedded();
        let row = p.lookup("openai", "gpt-4o").unwrap();
        let cached_rate = row.cache_read_input_token_cost.unwrap();
        let input_rate = row.input_cost_per_token.unwrap();
        let output_rate = row.output_cost_per_token.unwrap();

        let mut u = usage(2_000, 500);
        u.cache_read_input_tokens = Some(1_500);

        let cost = p.compute_cost("openai", "gpt-4o", &u).unwrap();
        let expected = 500.0 * input_rate + 1_500.0 * cached_rate + 500.0 * output_rate;
        assert!((cost - expected).abs() < 1e-12, "cost was {cost}, expected {expected}");
    }

    #[test]
    fn cost_uses_cache_write_rate_for_anthropic() {
        let p = Pricing::embedded();
        let row = p
            .lookup("anthropic", "claude-opus-4-20250514")
            .expect("vendored data should include claude-opus-4-20250514");
        let input_rate = row.input_cost_per_token.unwrap_or(0.0);
        let output_rate = row.output_cost_per_token.unwrap_or(0.0);
        let write_rate = row.cache_creation_input_token_cost.unwrap_or(input_rate);
        let read_rate = row.cache_read_input_token_cost.unwrap_or(input_rate);

        let mut u = usage(3_000, 100);
        u.cache_creation_input_tokens = Some(1_000);
        u.cache_read_input_tokens = Some(500);

        let cost = p
            .compute_cost("anthropic", "claude-opus-4-20250514", &u)
            .unwrap();
        let expected = 1_500.0 * input_rate
            + 1_000.0 * write_rate
            + 500.0 * read_rate
            + 100.0 * output_rate;
        assert!(
            (cost - expected).abs() < 1e-12,
            "cost was {cost}, expected {expected}",
        );
    }

    #[test]
    fn cached_tokens_higher_than_input_clamp_at_zero() {
        let p = Pricing::embedded();
        let mut u = usage(100, 0);
        u.cache_read_input_tokens = Some(1_000);
        // Must not return negative cost or panic.
        let cost = p.compute_cost("openai", "gpt-4o", &u).unwrap();
        assert!(cost >= 0.0, "cost was {cost}");
    }

    #[test]
    fn moonshot_llmrails_name_resolves_to_litellm_moonshot() {
        let p = Pricing::embedded();
        let rows = p.by_provider.get("moonshot");
        if let Some(rows) = rows
            && let Some((model_key, _)) = rows.first()
        {
            assert!(p.lookup("moonshotai", model_key).is_some());
            assert!(p.lookup("moonshotai-cn", model_key).is_some());
        }
    }
}
