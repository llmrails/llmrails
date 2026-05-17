mod transform;

use std::{borrow::Cow, fmt, time::SystemTime};

use aws_credential_types::Credentials;
use aws_sigv4::{
    http_request::{SignableBody, SignableRequest, SigningSettings, sign},
    sign::v4,
};
use aws_smithy_runtime_api::client::identity::Identity;
use http::{HeaderMap, Request};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    error::{GatewayError, Result},
    provider_instance::ProviderAuth,
    traits::{
        ChatStreamState, ChatTransform, PreparedRequest, ProviderCapabilities, ProviderMeta,
        ProviderSemanticConventions, StreamReaderKind, provider::encode_path_segment,
    },
    types::openai::{ChatCompletionChunk, ChatCompletionRequest, ChatCompletionResponse},
};

/// Provider registry identifier for AWS Bedrock-compatible models.
pub const IDENTIFIER: &str = "bedrock";

const DEFAULT_BASE_URL: &str = "https://bedrock-runtime.us-east-1.amazonaws.com";

/// Provider metadata and request preparation for AWS Bedrock chat models.
pub struct BedrockDef;

#[derive(Clone, Serialize, Deserialize, utoipa::ToSchema)]
/// Static AWS credentials and endpoint settings used to access Bedrock.
pub struct BedrockProviderConfig {
    /// AWS region used for SigV4 signing and the default runtime endpoint.
    pub region: String,

    /// AWS access key ID used for Bedrock request signing.
    pub access_key_id: String,

    /// AWS secret access key used for Bedrock request signing.
    pub secret_access_key: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// Optional AWS session token for temporary credentials.
    pub session_token: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// Optional Bedrock runtime endpoint override.
    pub endpoint: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional batch-mode configuration. Boxed so the enclosing
    /// `ProviderConfig` enum doesn't grow past the
    /// `clippy::large_enum_variant` threshold — most provider configs
    /// don't carry batch settings and we shouldn't pay for the
    /// inlined size in every variant.
    ///
    /// Required to expose this provider through `/v1/batches`;
    /// missing means the provider is chat/embeddings-only and batch
    /// submissions targeting it fail fast with a clear error.
    pub batch: Option<Box<BedrockBatchConfig>>,
}

/// Per-provider config required to translate gateway batches into
/// Bedrock `CreateModelInvocationJob` calls.
///
/// Bedrock's batch API doesn't have an inline input — every job
/// references a customer-owned S3 bucket. The gateway streams the
/// gateway-managed input file to `s3_input_bucket` under a derived
/// key, then submits a job referencing it; output lands in
/// `s3_output_bucket` and is fetched back when the job terminates.
/// Bedrock itself reaches S3 by assuming `s3_role_arn` — the gateway
/// never grants it; the operator must wire the trust relationship
/// out-of-band.
#[derive(Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct BedrockBatchConfig {
    /// S3 bucket the gateway PUTs input JSONL into. The bucket must
    /// live in the same region as the Bedrock job.
    pub s3_input_bucket: String,

    /// S3 bucket Bedrock writes the per-record output JSONL into.
    /// May equal `s3_input_bucket`; the gateway uses distinct
    /// prefixes to avoid collisions.
    pub s3_output_bucket: String,

    /// ARN of the IAM role Bedrock assumes to read inputs and write
    /// outputs. The role must have `s3:GetObject` on the input bucket
    /// + prefix and `s3:PutObject` on the output bucket + prefix.
    pub s3_role_arn: String,

    /// Bedrock model id used for the job (e.g. `anthropic.claude-3-sonnet-20240229-v1:0`).
    /// The gateway's `BatchJob.endpoint` only routes to a format;
    /// Bedrock additionally needs to know which model to run the
    /// inputs against, so this is provided in config.
    pub model_id: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional prefix (no leading slash) under the input bucket
    /// where the gateway PUTs input objects. Defaults to
    /// `llmrails/batches/input/`.
    pub s3_input_prefix: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional prefix (no leading slash) under the output bucket
    /// where Bedrock writes outputs. Defaults to
    /// `llmrails/batches/output/`.
    pub s3_output_prefix: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional control-plane endpoint override. Defaults to
    /// `https://bedrock.<region>.amazonaws.com`. Used only by tests
    /// today; production should leave this `None`.
    pub control_endpoint: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional S3 endpoint override. Defaults to virtual-hosted-
    /// style `https://<bucket>.s3.<region>.amazonaws.com`. Used only
    /// by tests today.
    pub s3_endpoint: Option<String>,
}

impl fmt::Debug for BedrockBatchConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const REDACTED: &str = "[REDACTED]";
        f.debug_struct("BedrockBatchConfig")
            .field("s3_input_bucket", &self.s3_input_bucket)
            .field("s3_output_bucket", &self.s3_output_bucket)
            .field("s3_role_arn", &REDACTED)
            .field("model_id", &self.model_id)
            .field("s3_input_prefix", &self.s3_input_prefix)
            .field("s3_output_prefix", &self.s3_output_prefix)
            .field("control_endpoint", &self.control_endpoint)
            .field("s3_endpoint", &self.s3_endpoint)
            .finish()
    }
}

impl fmt::Debug for BedrockProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const REDACTED: &str = "[REDACTED]";

        f.debug_struct("BedrockProviderConfig")
            .field("region", &self.region)
            .field("access_key_id", &REDACTED)
            .field("secret_access_key", &REDACTED)
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| REDACTED),
            )
            .field("endpoint", &self.endpoint)
            .finish()
    }
}

impl ProviderMeta for BedrockDef {
    fn name(&self) -> &'static str {
        IDENTIFIER
    }

    fn default_base_url(&self) -> &'static str {
        DEFAULT_BASE_URL
    }

    fn semantic_conventions(&self) -> ProviderSemanticConventions {
        ProviderSemanticConventions {
            gen_ai_provider_name: "aws.bedrock",
            llm_system: "amazon",
            llm_provider: Some("aws"),
        }
    }

    fn chat_endpoint_path(&self, model: &str) -> Cow<'static, str> {
        Cow::Owned(format!("/model/{}/converse", encode_path_segment(model)))
    }

    fn stream_reader_kind(&self) -> StreamReaderKind {
        StreamReaderKind::AwsEventStream
    }

    fn prepare_request(
        &self,
        mut request: PreparedRequest,
        auth: &ProviderAuth,
    ) -> Result<PreparedRequest> {
        if request.stream {
            let mut path = request.url.path().to_string();
            let Some(prefix) = path.strip_suffix("/converse") else {
                return Err(GatewayError::Validation(format!(
                    "provider {} expected a converse path before stream signing, got {}",
                    self.name(),
                    path
                )));
            };
            path = format!("{prefix}/converse-stream");
            request.url.set_path(&path);
        }

        let aws = auth.aws_static_credentials_for(self.name())?;
        let header_pairs = request
            .headers
            .iter()
            .map(|(name, value)| {
                let value = value.to_str().map_err(|error| {
                    GatewayError::Validation(format!(
                        "provider {} produced non-utf8 header {}: {}",
                        self.name(),
                        name,
                        error
                    ))
                })?;
                Ok((name.as_str().to_owned(), value.to_owned()))
            })
            .collect::<Result<Vec<_>>>()?;

        let identity: Identity = Credentials::new(
            aws.access_key_id.clone(),
            aws.secret_access_key.clone(),
            aws.session_token.clone(),
            None,
            "llmrails-bedrock-static",
        )
        .into();
        let signing_params = v4::SigningParams::builder()
            .identity(&identity)
            .region(aws.region.as_str())
            .name("bedrock")
            .time(SystemTime::now())
            .settings(SigningSettings::default())
            .build()
            .map_err(|error| GatewayError::Internal(error.to_string()))?
            .into();
        let signable_request = SignableRequest::new(
            request.method.as_str(),
            request.url.as_str(),
            header_pairs
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
            SignableBody::Bytes(&request.body),
        )
        .map_err(|error| GatewayError::Internal(error.to_string()))?;
        let mut signed_request = Request::builder()
            .method(request.method.clone())
            .uri(request.url.as_str());

        for (name, value) in &request.headers {
            signed_request = signed_request.header(name, value);
        }

        let mut signed_request = signed_request
            .body(())
            .map_err(|error| GatewayError::Internal(error.to_string()))?;
        let (instructions, _signature) = sign(signable_request, &signing_params)
            .map_err(|error| GatewayError::Internal(error.to_string()))?
            .into_parts();
        instructions.apply_to_request_http1x(&mut signed_request);

        request.url = reqwest::Url::parse(&signed_request.uri().to_string())
            .map_err(|error| GatewayError::Internal(error.to_string()))?;
        request.headers = signed_request.headers().clone();
        Ok(request)
    }

    fn build_auth_headers(&self, _auth: &ProviderAuth) -> Result<HeaderMap> {
        Ok(HeaderMap::new())
    }
}

impl ChatTransform for BedrockDef {
    fn transform_request(&self, request: &ChatCompletionRequest) -> Result<Value> {
        serde_json::to_value(transform::openai_to_bedrock_request(request)?)
            .map_err(|error| GatewayError::Transform(error.to_string()))
    }

    fn transform_response(&self, _body: Value) -> Result<ChatCompletionResponse> {
        Err(GatewayError::Transform(
            "bedrock transform_response requires request context".into(),
        ))
    }

    fn transform_response_with_request(
        &self,
        request: &ChatCompletionRequest,
        body: Value,
    ) -> Result<ChatCompletionResponse> {
        let response = serde_json::from_value(body)
            .map_err(|error| GatewayError::Transform(error.to_string()))?;
        transform::bedrock_to_openai_response(request, response)
    }

    fn transform_stream_chunk(
        &self,
        raw: &str,
        state: &mut ChatStreamState,
    ) -> Result<Vec<ChatCompletionChunk>> {
        transform::parse_bedrock_stream_to_openai(raw, state)
    }
}

impl ProviderCapabilities for BedrockDef {}

#[cfg(test)]
mod tests {
    use assert_matches::assert_matches;
    use bytes::Bytes;
    use http::{HeaderMap, HeaderValue, Method, header::CONTENT_TYPE};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::{BedrockDef, BedrockProviderConfig};
    use crate::{
        provider_instance::ProviderAuth,
        traits::{PreparedRequest, ProviderMeta, ProviderSemanticConventions},
    };

    #[test]
    fn bedrock_provider_config_deserializes_static_credentials() {
        let config: BedrockProviderConfig = serde_json::from_value(json!({
            "region": "us-east-1",
            "access_key_id": "AKIA123",
            "secret_access_key": "secret",
            "session_token": "token",
            "endpoint": "https://bedrock-runtime.us-east-1.amazonaws.com"
        }))
        .unwrap();

        assert_eq!(config.region, "us-east-1");
        assert_eq!(config.access_key_id, "AKIA123");
        assert_eq!(config.secret_access_key, "secret");
        assert_eq!(config.session_token.as_deref(), Some("token"));
        assert_eq!(
            config.endpoint.as_deref(),
            Some("https://bedrock-runtime.us-east-1.amazonaws.com")
        );
    }

    #[test]
    fn bedrock_provider_config_debug_redacts_credentials() {
        let config = BedrockProviderConfig {
            region: "us-east-1".into(),
            access_key_id: "AKIA123".into(),
            secret_access_key: "secret".into(),
            session_token: Some("token".into()),
            endpoint: Some("https://bedrock-runtime.us-east-1.amazonaws.com".into()),
            batch: None,
        };

        let output = format!("{config:?}");
        assert!(output.contains("[REDACTED]"));
        assert!(!output.contains("AKIA123"));
        assert!(!output.contains("secret_access_key: \"secret\""));
        assert!(!output.contains("session_token: Some(\"token\")"));
    }

    #[test]
    fn build_url_uses_overlap_handling_and_encodes_model_ids_with_slashes() {
        let provider = BedrockDef;

        assert_eq!(
            provider.semantic_conventions(),
            ProviderSemanticConventions {
                gen_ai_provider_name: "aws.bedrock",
                llm_system: "amazon",
                llm_provider: Some("aws"),
            }
        );

        let url = provider.build_url(
            "https://bedrock-runtime.us-east-1.amazonaws.com/model",
            "inference-profile/us.anthropic.claude-3-7-sonnet-20250219-v1:0",
        );

        assert_eq!(
            url,
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/inference-profile%2Fus.anthropic.claude-3-7-sonnet-20250219-v1:0/converse"
        );
    }

    #[test]
    fn build_url_percent_encodes_reserved_model_id_characters() {
        let provider = BedrockDef;

        let url = provider.build_url(
            "https://bedrock-runtime.us-east-1.amazonaws.com/model",
            "profile name/50%?blue#canary",
        );

        assert_eq!(
            url,
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/profile%20name%2F50%25%3Fblue%23canary/converse"
        );
    }

    #[test]
    fn prepare_request_rejects_non_aws_auth() {
        let provider = BedrockDef;
        let request = PreparedRequest {
            method: Method::POST,
            url: reqwest::Url::parse(
                "https://bedrock-runtime.us-east-1.amazonaws.com/model/test/converse",
            )
            .unwrap(),
            headers: {
                let mut headers = HeaderMap::new();
                headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                headers
            },
            body: Bytes::from_static(b"{}"),
            stream: false,
        };

        let error = provider
            .prepare_request(request, &ProviderAuth::ApiKey("secret".into()))
            .unwrap_err();

        assert_matches!(
            error,
            crate::error::GatewayError::Validation(message)
                if message.contains("ProviderAuth::AwsStatic")
        );
    }

    #[test]
    fn prepare_request_rewrites_stream_url_before_signing() {
        let provider = BedrockDef;
        let request = PreparedRequest {
            method: Method::POST,
            url: reqwest::Url::parse(
                "https://bedrock-runtime.us-east-1.amazonaws.com/model/test/converse",
            )
            .unwrap(),
            headers: {
                let mut headers = HeaderMap::new();
                headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                headers
            },
            body: Bytes::from_static(b"{}"),
            stream: true,
        };

        let prepared = provider
            .prepare_request(
                request,
                &ProviderAuth::AwsStatic(crate::provider_instance::AwsStaticCredentials {
                    access_key_id: "AKIA123".into(),
                    secret_access_key: "secret".into(),
                    session_token: None,
                    region: "us-east-1".into(),
                }),
            )
            .unwrap();

        assert_eq!(prepared.url.path(), "/model/test/converse-stream");
        assert!(
            prepared
                .headers
                .get(http::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("AWS4-HMAC-SHA256"))
        );
    }
}
