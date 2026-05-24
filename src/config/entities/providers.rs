use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ConfigProvider, EntityStore, ResourceEntry};
use crate::{
    gateway::providers::{configs, identifiers},
    utils::jsonschema::format_evaluation_error,
};

static SCHEMA: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("providers-schema.json"))
        .expect("Invalid JSON document for Provider schema")
});
pub static SCHEMA_VALIDATOR: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| jsonschema::validator_for(&SCHEMA).expect("Invalid JSON schema for Provider"));

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", content = "config")]
pub enum ProviderConfig {
    #[serde(rename = "anthropic")]
    Anthropic(configs::AnthropicProviderConfig),
    #[serde(rename = "azure")]
    Azure(configs::AzureProviderConfig),
    #[serde(rename = "bedrock")]
    Bedrock(configs::BedrockProviderConfig),
    #[serde(rename = "cohere")]
    Cohere(configs::CohereProviderConfig),
    #[serde(rename = "deepseek")]
    DeepSeek(configs::DeepSeekProviderConfig),
    #[serde(rename = "fireworks-ai")]
    FireworksAi(configs::FireworksAiProviderConfig),
    #[serde(rename = "gemini")]
    Gemini(configs::GeminiProviderConfig),
    #[serde(rename = "gemini-native")]
    GeminiNative(configs::GeminiNativeProviderConfig),
    #[serde(rename = "groq")]
    Groq(configs::GroqProviderConfig),
    #[serde(rename = "xai")]
    Xai(configs::XaiProviderConfig),
    #[serde(rename = "mistral")]
    Mistral(configs::MistralProviderConfig),
    #[serde(rename = "modelscope")]
    ModelScope(configs::ModelScopeProviderConfig),
    #[serde(rename = "modelscope-cn")]
    ModelScopeCn(configs::ModelScopeCnProviderConfig),
    #[serde(rename = "siliconflow")]
    SiliconFlow(configs::SiliconFlowProviderConfig),
    #[serde(rename = "siliconflow-cn")]
    SiliconFlowCn(configs::SiliconFlowCnProviderConfig),
    #[serde(rename = "stepfun")]
    StepFun(configs::StepFunProviderConfig),
    #[serde(rename = "moonshotai")]
    MoonshotAi(configs::MoonshotAiProviderConfig),
    #[serde(rename = "moonshotai-cn")]
    MoonshotAiCn(configs::MoonshotAiCnProviderConfig),
    #[serde(rename = "openai")]
    OpenAI(configs::OpenAIProviderConfig),
    #[serde(rename = "openrouter")]
    OpenRouter(configs::OpenRouterProviderConfig),
    #[serde(rename = "zhipuai")]
    ZhipuAi(configs::ZhipuAiProviderConfig),
}

impl ProviderConfig {
    pub fn provider_type(&self) -> &'static str {
        match self {
            Self::Anthropic(_) => identifiers::ANTHROPIC,
            Self::Azure(_) => identifiers::AZURE,
            Self::Bedrock(_) => identifiers::BEDROCK,
            Self::Cohere(_) => identifiers::COHERE,
            Self::DeepSeek(_) => identifiers::DEEPSEEK,
            Self::FireworksAi(_) => identifiers::FIREWORKS_AI,
            Self::Gemini(_) => identifiers::GEMINI,
            Self::GeminiNative(_) => identifiers::GEMINI_NATIVE,
            Self::Groq(_) => identifiers::GROQ,
            Self::Xai(_) => identifiers::XAI,
            Self::Mistral(_) => identifiers::MISTRAL,
            Self::ModelScope(_) => identifiers::MODELSCOPE,
            Self::ModelScopeCn(_) => identifiers::MODELSCOPE_CN,
            Self::SiliconFlow(_) => identifiers::SILICONFLOW,
            Self::SiliconFlowCn(_) => identifiers::SILICONFLOW_CN,
            Self::StepFun(_) => identifiers::STEPFUN,
            Self::MoonshotAi(_) => identifiers::MOONSHOT_AI,
            Self::MoonshotAiCn(_) => identifiers::MOONSHOT_AI_CN,
            Self::OpenAI(_) => identifiers::OPENAI,
            Self::OpenRouter(_) => identifiers::OPENROUTER,
            Self::ZhipuAi(_) => identifiers::ZHIPUAI,
        }
    }

    /// Bearer token to send on probe requests. Returns `None` for
    /// providers that authenticate differently (Bedrock IAM, etc.).
    pub fn api_key(&self) -> Option<&str> {
        match self {
            Self::OpenAI(c) => Some(c.api_key.as_str()),
            Self::OpenRouter(c) => Some(c.api_key.as_str()),
            Self::DeepSeek(c) => Some(c.api_key.as_str()),
            Self::Cohere(c) => Some(c.api_key.as_str()),
            Self::FireworksAi(c) => Some(c.api_key.as_str()),
            Self::Groq(c) => Some(c.api_key.as_str()),
            Self::Xai(c) => Some(c.api_key.as_str()),
            Self::Mistral(c) => Some(c.api_key.as_str()),
            Self::ModelScope(c) => Some(c.api_key.as_str()),
            Self::ModelScopeCn(c) => Some(c.api_key.as_str()),
            Self::SiliconFlow(c) => Some(c.api_key.as_str()),
            Self::SiliconFlowCn(c) => Some(c.api_key.as_str()),
            Self::StepFun(c) => Some(c.api_key.as_str()),
            Self::MoonshotAi(c) => Some(c.api_key.as_str()),
            Self::MoonshotAiCn(c) => Some(c.api_key.as_str()),
            Self::ZhipuAi(c) => Some(c.api_key.as_str()),
            Self::Anthropic(c) => Some(c.api_key.as_str()),
            Self::Gemini(c) => Some(c.api_key.as_str()),
            Self::GeminiNative(c) => Some(c.api_key.as_str()),
            Self::Azure(c) => Some(c.api_key.as_str()),
            Self::Bedrock(_) => None,
        }
    }

    /// Override base URL the user configured (without the default
    /// vendor URL applied). `None` means the provider's default URL.
    pub fn api_base(&self) -> Option<&str> {
        match self {
            Self::OpenAI(c) => c.api_base.as_deref(),
            Self::OpenRouter(c) => c.api_base.as_deref(),
            Self::DeepSeek(c) => c.api_base.as_deref(),
            Self::Cohere(c) => c.api_base.as_deref(),
            Self::FireworksAi(c) => c.api_base.as_deref(),
            Self::Groq(c) => c.api_base.as_deref(),
            Self::Xai(c) => c.api_base.as_deref(),
            Self::Mistral(c) => c.api_base.as_deref(),
            Self::ModelScope(c) => c.api_base.as_deref(),
            Self::ModelScopeCn(c) => c.api_base.as_deref(),
            Self::SiliconFlow(c) => c.api_base.as_deref(),
            Self::SiliconFlowCn(c) => c.api_base.as_deref(),
            Self::StepFun(c) => c.api_base.as_deref(),
            Self::MoonshotAi(c) => c.api_base.as_deref(),
            Self::MoonshotAiCn(c) => c.api_base.as_deref(),
            Self::ZhipuAi(c) => c.api_base.as_deref(),
            Self::Anthropic(c) => c.api_base.as_deref(),
            Self::Gemini(c) => c.api_base.as_deref(),
            Self::GeminiNative(c) => c.api_base.as_deref(),
            Self::Azure(c) => Some(c.api_base.as_str()),
            Self::Bedrock(_) => None,
        }
    }

    /// True for variants that look like an OpenAI-shaped HTTP API
    /// (i.e. have a `/models` endpoint suitable for the generic
    /// HttpProbe).
    pub fn is_openai_compatible(&self) -> bool {
        matches!(
            self,
            Self::OpenAI(_)
                | Self::OpenRouter(_)
                | Self::DeepSeek(_)
                | Self::Cohere(_)
                | Self::FireworksAi(_)
                | Self::Groq(_)
                | Self::Xai(_)
                | Self::Mistral(_)
                | Self::ModelScope(_)
                | Self::ModelScopeCn(_)
                | Self::SiliconFlow(_)
                | Self::SiliconFlowCn(_)
                | Self::StepFun(_)
                | Self::MoonshotAi(_)
                | Self::MoonshotAiCn(_)
                | Self::ZhipuAi(_)
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Provider {
    pub name: String,

    #[serde(flatten)]
    #[schema(inline)]
    pub provider: ProviderConfig,
}

impl Provider {
    pub fn provider_type(&self) -> &'static str {
        self.provider.provider_type()
    }

    /// Whether the upstream API can fetch `http(s)://` image URLs
    /// server-side. Defaults to true; Bedrock returns false because
    /// Converse only accepts inline base64 bytes.
    ///
    /// `format_handler` calls this against every route attempt to
    /// decide whether the multimodal pre-dispatch step should
    /// pre-fetch external URLs via the SSRF-hardened
    /// [`crate::multimodal::ExternalFetcher`].
    pub fn accepts_external_image_urls(&self) -> bool {
        !matches!(
            self.provider_type(),
            identifiers::BEDROCK | identifiers::GEMINI_NATIVE
        )
    }

    /// Whether the upstream API supports a Files-API-style upload
    /// path for oversized image bytes. Defaults to `false`;
    /// `gemini-native` returns `true`. When `true`, the multimodal
    /// adapter falls back to uploading bytes to the provider's
    /// Files API (rather than erroring with
    /// [`crate::multimodal::MultimodalError::TooLarge`]) for
    /// `file:<id>` references that exceed
    /// `RouteMultimodal::max_inline_bytes_per_request`.
    ///
    /// Other providers (Bedrock, OpenAI vision, Anthropic, ...)
    /// either don't expose a Files-API equivalent or accept inline
    /// base64 only — for them the existing TooLarge rejection
    /// remains the correct outcome.
    pub fn supports_files_api_uploads(&self) -> bool {
        matches!(self.provider_type(), identifiers::GEMINI_NATIVE)
    }
}

fn validate(key: &str, value: &Provider) -> Result<(), String> {
    let evaluation = SCHEMA_VALIDATOR.evaluate(
        &serde_json::to_value(value)
            .map_err(|e| format!("Failed to serialize provider for validation: {}", e))?,
    );
    if !evaluation.flag().valid {
        return Err(format!(
            r#"JSON schema validation error on provider "{key}": {}"#,
            format_evaluation_error(&evaluation)
        ));
    }

    Ok(())
}

#[derive(Clone)]
pub struct ProvidersStore {
    store: EntityStore<Provider>,
}

impl ProvidersStore {
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        Self {
            store: EntityStore::new(provider, "/providers/", "providers", Some(validate), &[])
                .await,
        }
    }

    pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<Provider>>> {
        self.store.list()
    }

    pub fn get_by_id(&self, id: &str) -> Option<ResourceEntry<Provider>> {
        self.store.get(id)
    }
}

#[cfg(test)]
mod tests {
    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::{SCHEMA, SCHEMA_VALIDATOR, format_evaluation_error};

    #[test]
    fn test_valid_jsonschema() {
        assert!(jsonschema::meta::is_valid(&SCHEMA));
    }

    #[rstest::rstest]
    #[case::openai_ok(json!({
        "name": "openai-primary",
        "type": "openai",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::azure_ok(json!({
        "name": "azure-primary",
        "type": "azure",
        "config": {
            "api_key": "test_key",
            "api_base": "https://example-resource.openai.azure.com"
        }
    }), true, None)]
    #[case::bedrock_ok(json!({
        "name": "bedrock-primary",
        "type": "bedrock",
        "config": {
            "region": "us-east-1",
            "access_key_id": "AKIA123",
            "secret_access_key": "secret"
        }
    }), true, None)]
    #[case::cohere_ok(json!({
        "name": "cohere-primary",
        "type": "cohere",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::fireworks_ai_ok(json!({
        "name": "fireworks-primary",
        "type": "fireworks-ai",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::openrouter_ok(json!({
        "name": "openrouter-primary",
        "type": "openrouter",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::groq_ok(json!({
        "name": "groq-primary",
        "type": "groq",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::xai_ok(json!({
        "name": "xai-primary",
        "type": "xai",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::mistral_ok(json!({
        "name": "mistral-primary",
        "type": "mistral",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::modelscope_ok(json!({
        "name": "modelscope-primary",
        "type": "modelscope",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::modelscope_cn_ok(json!({
        "name": "modelscope-cn-primary",
        "type": "modelscope-cn",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::siliconflow_ok(json!({
        "name": "siliconflow-primary",
        "type": "siliconflow",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::siliconflow_cn_ok(json!({
        "name": "siliconflow-cn-primary",
        "type": "siliconflow-cn",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::stepfun_ok(json!({
        "name": "stepfun-primary",
        "type": "stepfun",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::moonshotai_ok(json!({
        "name": "moonshot-primary",
        "type": "moonshotai",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::moonshotai_cn_ok(json!({
        "name": "moonshot-cn-primary",
        "type": "moonshotai-cn",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::zhipuai_ok(json!({
        "name": "zhipu-primary",
        "type": "zhipuai",
        "config": { "api_key": "test_key" }
    }), true, None)]
    #[case::missing_type(json!({
        "name": "openai-primary",
        "config": { "api_key": "test_key" }
    }), false, Some(r#"property "/" validation failed: "type" is a required property"#.to_string()))]
    #[case::invalid_openai_config(json!({
        "name": "openai-primary",
        "type": "openai",
        "config": {}
    }), false, Some(r#"property "/config" validation failed: "api_key" is a required property"#.to_string()))]
    #[case::invalid_azure_config(json!({
        "name": "azure-primary",
        "type": "azure",
        "config": { "api_key": "test_key" }
    }), false, Some(r#"property "/config" validation failed: "api_base" is a required property"#.to_string()))]
    #[case::invalid_bedrock_config(json!({
        "name": "bedrock-primary",
        "type": "bedrock",
        "config": {
            "access_key_id": "AKIA123",
            "secret_access_key": "secret"
        }
    }), false, Some(r#"property "/config" validation failed: "region" is a required property"#.to_string()))]
    fn schemas(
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
                "unexpected error message"
            );
        }
    }

    #[test]
    fn deserialize_provider_preserves_type_information() {
        let provider: super::Provider = serde_json::from_value(json!({
            "name": "openai-primary",
            "type": "openai",
            "config": {
                "api_key": "test_key",
                "api_base": "https://api.openai.com/v1"
            }
        }))
        .unwrap();

        assert_eq!(provider.name, "openai-primary");
        assert_eq!(provider.provider_type(), "openai");
        assert_matches!(provider.provider, super::ProviderConfig::OpenAI(_));
    }
}
