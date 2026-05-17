//! AWS Bedrock Guardrails integration.
//!
//! Sends captured text to Bedrock's `ApplyGuardrail` endpoint and
//! maps the response to a [`super::Action`]. The local `Guardrail`
//! trait passes a single flattened `&str` per call, so we send one
//! content block per request — message-level granularity from the
//! upstream API is collapsed.
//!
//! Credentials are taken inline from the rule config. The current
//! `format_handler` integration treats `Action::Mask` the same as
//! `Action::Allow`, so `GUARDRAIL_INTERVENED` rewrites flow through
//! without substitution today; the rewritten text is still returned
//! so a future integration can pick it up.

use std::{fmt, time::Duration, time::SystemTime};

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_sigv4::{
    http_request::{SignableBody, SignableRequest, SigningSettings, sign},
    sign::v4,
};
use aws_smithy_runtime_api::client::identity::Identity;
use http::{HeaderMap, HeaderValue, Method, Request, header::CONTENT_TYPE};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{Action, BlockOutcome, Direction, Guardrail};

const DEFAULT_OUTPUT_SCOPE: &str = "INTERVENTIONS";
const DEFAULT_RUNTIME_HOST_PREFIX: &str = "https://bedrock-runtime.";
const DEFAULT_RUNTIME_HOST_SUFFIX: &str = ".amazonaws.com";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'/');

/// Config for the `bedrock` guardrail rule. Credentials are inlined;
/// `Debug` redacts them, but they round-trip through `Serialize` so
/// the admin API can read the config back.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct BedrockGuardrailConfig {
    pub identifier: String,
    pub version: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

impl fmt::Debug for BedrockGuardrailConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const REDACTED: &str = "[REDACTED]";
        f.debug_struct("BedrockGuardrailConfig")
            .field("identifier", &self.identifier)
            .field("version", &self.version)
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

#[derive(Debug)]
pub(super) struct BedrockRule {
    client: Client,
    config: BedrockGuardrailConfig,
}

impl BedrockRule {
    pub(super) fn build(config: BedrockGuardrailConfig) -> Result<Self, String> {
        let client = Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .build()
            .map_err(|e| format!("failed to build bedrock http client: {e}"))?;
        Ok(Self { client, config })
    }

    fn apply_url(&self) -> Result<Url, String> {
        let base = self.config.endpoint.clone().unwrap_or_else(|| {
            format!(
                "{DEFAULT_RUNTIME_HOST_PREFIX}{}{DEFAULT_RUNTIME_HOST_SUFFIX}",
                self.config.region
            )
        });
        let path = format!(
            "/guardrail/{}/version/{}/apply",
            encode_path_segment(&self.config.identifier),
            encode_path_segment(&self.config.version),
        );
        build_url_for_endpoint(&base, &path)
    }

    fn sign_request(
        &self,
        url: &Url,
        body: &[u8],
        time: SystemTime,
    ) -> Result<SignedRequest, String> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let header_pairs = headers
            .iter()
            .map(|(name, value)| {
                let v = value
                    .to_str()
                    .map_err(|e| format!("non-utf8 header {name}: {e}"))?;
                Ok::<_, String>((name.as_str().to_owned(), v.to_owned()))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let identity: Identity = Credentials::new(
            self.config.access_key_id.clone(),
            self.config.secret_access_key.clone(),
            self.config.session_token.clone(),
            None,
            "llmrails-bedrock-guardrail-static",
        )
        .into();
        let signing_params = v4::SigningParams::builder()
            .identity(&identity)
            .region(self.config.region.as_str())
            .name("bedrock")
            .time(time)
            .settings(SigningSettings::default())
            .build()
            .map_err(|e| e.to_string())?
            .into();
        let signable = SignableRequest::new(
            Method::POST.as_str(),
            url.as_str(),
            header_pairs.iter().map(|(n, v)| (n.as_str(), v.as_str())),
            SignableBody::Bytes(body),
        )
        .map_err(|e| e.to_string())?;

        let mut req_builder = Request::builder().method(Method::POST).uri(url.as_str());
        for (name, value) in &headers {
            req_builder = req_builder.header(name, value);
        }
        let mut req = req_builder.body(()).map_err(|e| e.to_string())?;
        let (instructions, _sig) = sign(signable, &signing_params)
            .map_err(|e| e.to_string())?
            .into_parts();
        instructions.apply_to_request_http1x(&mut req);

        Ok(SignedRequest {
            url: Url::parse(&req.uri().to_string()).map_err(|e| e.to_string())?,
            headers: req.headers().clone(),
        })
    }
}

#[async_trait]
impl Guardrail for BedrockRule {
    fn name(&self) -> &'static str {
        "bedrock"
    }

    async fn evaluate(&self, direction: Direction, text: &str) -> Action {
        if text.is_empty() {
            return Action::Allow;
        }

        let source = match direction {
            Direction::Input => "INPUT",
            Direction::Output => "OUTPUT",
        };
        let body = ApplyGuardrailRequest {
            content: vec![ApplyGuardrailContentBlock {
                text: ApplyGuardrailTextBlock {
                    text: text.to_owned(),
                },
            }],
            output_scope: Some(DEFAULT_OUTPUT_SCOPE),
            source,
        };
        let body_bytes = match serde_json::to_vec(&body) {
            Ok(b) => b,
            Err(e) => {
                log::warn!("bedrock guardrail: encode failed: {e}");
                return Action::Allow;
            }
        };

        let url = match self.apply_url() {
            Ok(u) => u,
            Err(e) => {
                log::warn!("bedrock guardrail: bad url: {e}");
                return Action::Allow;
            }
        };
        let signed = match self.sign_request(&url, &body_bytes, SystemTime::now()) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("bedrock guardrail: sign failed: {e}");
                return Action::Allow;
            }
        };

        let resp = match self
            .client
            .post(signed.url)
            .headers(signed.headers)
            .body(body_bytes)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                // Fail-open on network errors so an outage doesn't
                // black-hole every request. Pair with a regex rule
                // as a backstop.
                log::warn!("bedrock guardrail: request failed: {e}");
                return Action::Allow;
            }
        };

        let status = resp.status();
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                log::warn!("bedrock guardrail: read body failed: {e}");
                return Action::Allow;
            }
        };
        if !status.is_success() {
            log::warn!(
                "bedrock guardrail: HTTP {status} body={}",
                String::from_utf8_lossy(&bytes),
            );
            return Action::Allow;
        }

        let parsed: ApplyGuardrailResponse = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("bedrock guardrail: decode failed: {e}");
                return Action::Allow;
            }
        };
        outcome_from_response(parsed)
    }
}

#[derive(Debug, Clone)]
struct SignedRequest {
    url: Url,
    headers: HeaderMap,
}

#[derive(Debug, Serialize)]
struct ApplyGuardrailRequest {
    content: Vec<ApplyGuardrailContentBlock>,
    #[serde(rename = "outputScope", skip_serializing_if = "Option::is_none")]
    output_scope: Option<&'static str>,
    source: &'static str,
}

#[derive(Debug, Serialize)]
struct ApplyGuardrailContentBlock {
    text: ApplyGuardrailTextBlock,
}

#[derive(Debug, Serialize)]
struct ApplyGuardrailTextBlock {
    text: String,
}

#[derive(Debug, Deserialize)]
struct ApplyGuardrailResponse {
    action: String,
    #[serde(rename = "actionReason")]
    action_reason: Option<String>,
    #[serde(default)]
    outputs: Vec<ApplyGuardrailOutput>,
    /// Per-policy assessment details. We only deserialise enough to
    /// surface the *first* triggered policy name as the envelope
    /// `error.code`; the full Bedrock payload has substantially more
    /// detail than we currently expose. Operators can correlate
    /// via the policy name they configured in the guardrail console.
    #[serde(default)]
    assessments: Vec<ApplyGuardrailAssessment>,
}

#[derive(Debug, Deserialize)]
struct ApplyGuardrailOutput {
    text: String,
}

/// Subset of Bedrock's per-policy assessment shape. We extract the
/// human-named policy categories that triggered (e.g.
/// `topicPolicy`, `contentPolicy`, `sensitiveInformationPolicy`).
/// Each policy's specifics live in its own nested object — for v1
/// of the code-surfacing we only need to know *that* it triggered.
#[derive(Debug, Deserialize, Default)]
struct ApplyGuardrailAssessment {
    #[serde(default, rename = "topicPolicy")]
    topic_policy: Option<serde_json::Value>,
    #[serde(default, rename = "contentPolicy")]
    content_policy: Option<serde_json::Value>,
    #[serde(default, rename = "wordPolicy")]
    word_policy: Option<serde_json::Value>,
    #[serde(default, rename = "sensitiveInformationPolicy")]
    sensitive_information_policy: Option<serde_json::Value>,
    #[serde(default, rename = "contextualGroundingPolicy")]
    contextual_grounding_policy: Option<serde_json::Value>,
}

impl ApplyGuardrailAssessment {
    /// Stable, low-cardinality identifier suitable for the 400
    /// envelope's `error.code` and for `metrics` labels. Returns
    /// the first present policy bucket in a deterministic order
    /// (matches AWS doc ordering).
    fn primary_code(&self) -> Option<&'static str> {
        if self.topic_policy.is_some() {
            Some("bedrock_topic_policy")
        } else if self.content_policy.is_some() {
            Some("bedrock_content_policy")
        } else if self.word_policy.is_some() {
            Some("bedrock_word_policy")
        } else if self.sensitive_information_policy.is_some() {
            Some("bedrock_sensitive_information_policy")
        } else if self.contextual_grounding_policy.is_some() {
            Some("bedrock_contextual_grounding_policy")
        } else {
            None
        }
    }
}

fn encode_path_segment(segment: &str) -> String {
    utf8_percent_encode(segment, PATH_SEGMENT_ENCODE_SET).to_string()
}

fn build_url_for_endpoint(base: &str, endpoint_path: &str) -> Result<Url, String> {
    let mut parsed = Url::parse(base).map_err(|e| e.to_string())?;

    let base_segments = parsed
        .path_segments()
        .map(|s| s.filter(|x| !x.is_empty()).collect::<Vec<_>>())
        .unwrap_or_default();
    let endpoint_segments = endpoint_path
        .split('/')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();

    let max_overlap = base_segments.len().min(endpoint_segments.len());
    let overlap = (1..=max_overlap)
        .rev()
        .find(|n| base_segments[base_segments.len() - n..] == endpoint_segments[..*n])
        .unwrap_or(0);

    let mut joined = base_segments;
    joined.extend_from_slice(&endpoint_segments[overlap..]);
    parsed.set_path(&format!("/{}", joined.join("/")));
    Ok(parsed)
}

fn outcome_from_response(resp: ApplyGuardrailResponse) -> Action {
    // Pick the first triggered policy bucket as the code so the
    // 400 envelope can show *which* policy fired without surfacing
    // raw Bedrock payload internals to the caller.
    let code = resp
        .assessments
        .iter()
        .find_map(|a| a.primary_code())
        .map(|s| s.to_string());
    let reason = |default: &str| {
        resp.action_reason
            .clone()
            .unwrap_or_else(|| default.into())
    };
    match resp.action.as_str() {
        "NONE" => Action::Allow,
        "GUARDRAIL_BLOCKED" => Action::Block(BlockOutcome::new(
            reason("bedrock guardrail blocked"),
            code,
        )),
        "GUARDRAIL_INTERVENED" => {
            if let Some(first) = resp.outputs.into_iter().next() {
                Action::Mask(first.text)
            } else {
                Action::Block(BlockOutcome::new(
                    reason("bedrock guardrail intervened"),
                    code,
                ))
            }
        }
        other => {
            log::warn!("bedrock guardrail: unknown action `{other}` — allowing");
            Action::Allow
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use reqwest::Url;

    use super::{
        ApplyGuardrailAssessment, ApplyGuardrailOutput, ApplyGuardrailResponse,
        BedrockGuardrailConfig, BedrockRule, build_url_for_endpoint, outcome_from_response,
    };
    use crate::guardrails::{Action, BlockOutcome};

    fn rule() -> BedrockRule {
        BedrockRule::build(BedrockGuardrailConfig {
            identifier: "gr".into(),
            version: "DRAFT".into(),
            region: "us-east-1".into(),
            access_key_id: "AKIA123".into(),
            secret_access_key: "secret".into(),
            session_token: Some("token".into()),
            endpoint: Some("https://bedrock-runtime.us-east-1.amazonaws.com/guardrail".into()),
        })
        .unwrap()
    }

    #[test]
    fn config_debug_redacts_credentials() {
        let cfg = BedrockGuardrailConfig {
            identifier: "gr".into(),
            version: "DRAFT".into(),
            region: "us-east-1".into(),
            access_key_id: "AKIA123".into(),
            secret_access_key: "secret".into(),
            session_token: Some("token".into()),
            endpoint: None,
        };
        let out = format!("{cfg:?}");
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("AKIA123"));
        assert!(!out.contains("\"secret\""));
        assert!(!out.contains("\"token\""));
    }

    #[test]
    fn build_url_handles_overlap_and_encoding() {
        let url = build_url_for_endpoint(
            "https://bedrock-runtime.us-east-1.amazonaws.com/guardrail",
            "/guardrail/foo/version/DRAFT/apply",
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-runtime.us-east-1.amazonaws.com/guardrail/foo/version/DRAFT/apply"
        );
    }

    #[test]
    fn apply_url_percent_encodes_identifier() {
        let r = BedrockRule::build(BedrockGuardrailConfig {
            identifier: "guardrail/name".into(),
            version: "DRAFT".into(),
            region: "us-east-1".into(),
            access_key_id: "AKIA".into(),
            secret_access_key: "x".into(),
            session_token: None,
            endpoint: None,
        })
        .unwrap();
        let url = r.apply_url().unwrap();
        assert!(
            url.path()
                .ends_with("/guardrail/guardrail%2Fname/version/DRAFT/apply"),
            "got {}",
            url.path(),
        );
    }

    #[test]
    fn sign_request_adds_sigv4_authorization() {
        let r = rule();
        let signed = r
            .sign_request(
                &Url::parse(
                    "https://bedrock-runtime.us-east-1.amazonaws.com/guardrail/gr/version/1/apply",
                )
                .unwrap(),
                br#"{}"#,
                UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            )
            .unwrap();
        assert!(
            signed
                .headers
                .get(http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("AWS4-HMAC-SHA256")),
        );
    }

    fn empty_response(action: &str, reason: Option<&str>) -> ApplyGuardrailResponse {
        ApplyGuardrailResponse {
            action: action.into(),
            action_reason: reason.map(Into::into),
            outputs: vec![],
            assessments: vec![],
        }
    }

    #[test]
    fn outcome_allow_on_none() {
        let a = outcome_from_response(empty_response("NONE", None));
        assert_eq!(a, Action::Allow);
    }

    #[test]
    fn outcome_block_on_blocked() {
        let a = outcome_from_response(empty_response("GUARDRAIL_BLOCKED", Some("policy")));
        assert_eq!(a, Action::Block(BlockOutcome::new("policy", None)));
    }

    #[test]
    fn outcome_mask_on_intervened_with_output() {
        let a = outcome_from_response(ApplyGuardrailResponse {
            action: "GUARDRAIL_INTERVENED".into(),
            action_reason: None,
            outputs: vec![ApplyGuardrailOutput {
                text: "redacted".into(),
            }],
            assessments: vec![],
        });
        assert_eq!(a, Action::Mask("redacted".into()));
    }

    #[test]
    fn outcome_block_on_intervened_without_output() {
        let a =
            outcome_from_response(empty_response("GUARDRAIL_INTERVENED", Some("filtered")));
        assert_eq!(a, Action::Block(BlockOutcome::new("filtered", None)));
    }

    #[test]
    fn outcome_block_carries_policy_code_from_assessment() {
        // Bedrock's per-policy assessment payload surfaces which
        // policy bucket fired. We pluck the first triggered bucket
        // and use it as the envelope's `error.code` so dashboards
        // can graph block rates per policy type.
        let resp = ApplyGuardrailResponse {
            action: "GUARDRAIL_BLOCKED".into(),
            action_reason: Some("custom operator-authored message".into()),
            outputs: vec![],
            assessments: vec![ApplyGuardrailAssessment {
                topic_policy: Some(serde_json::json!({"topics": [{"name": "off-topic"}]})),
                ..Default::default()
            }],
        };
        let a = outcome_from_response(resp);
        let Action::Block(outcome) = a else {
            panic!("expected Block, got {a:?}");
        };
        assert_eq!(outcome.reason, "custom operator-authored message");
        assert_eq!(outcome.code.as_deref(), Some("bedrock_topic_policy"));
    }

    #[test]
    fn assessment_primary_code_picks_first_present_bucket() {
        // Order matters when multiple buckets fire — we pick the
        // first in the documented AWS ordering to keep the code
        // stable across requests.
        let a = ApplyGuardrailAssessment {
            content_policy: Some(serde_json::json!({})),
            sensitive_information_policy: Some(serde_json::json!({})),
            ..Default::default()
        };
        assert_eq!(a.primary_code(), Some("bedrock_content_policy"));
    }

    #[test]
    fn assessment_primary_code_none_when_no_bucket_present() {
        let a = ApplyGuardrailAssessment::default();
        assert_eq!(a.primary_code(), None);
    }
}
