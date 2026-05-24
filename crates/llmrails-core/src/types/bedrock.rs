use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockConverseRequest {
    pub messages: Vec<BedrockMessage>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<Vec<BedrockSystemContentBlock>>,

    #[serde(rename = "inferenceConfig", skip_serializing_if = "Option::is_none")]
    pub inference_config: Option<BedrockInferenceConfig>,

    #[serde(rename = "toolConfig", skip_serializing_if = "Option::is_none")]
    pub tool_config: Option<BedrockToolConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockMessage {
    pub role: BedrockRole,
    pub content: Vec<BedrockContentBlock>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BedrockRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockSystemContentBlock {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockInferenceConfig {
    #[serde(rename = "maxTokens", skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,

    #[serde(rename = "topP", skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,

    #[serde(rename = "stopSequences", skip_serializing_if = "Option::is_none")]
    pub stop_sequences: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockToolConfig {
    pub tools: Vec<BedrockTool>,

    #[serde(rename = "toolChoice", skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<BedrockToolChoice>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockTool {
    #[serde(rename = "toolSpec")]
    pub tool_spec: BedrockToolSpecification,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockToolSpecification {
    pub name: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    #[serde(rename = "inputSchema")]
    pub input_schema: BedrockToolInputSchema,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockToolInputSchema {
    pub json: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum BedrockToolChoice {
    Auto { auto: BedrockEmptyObject },
    Any { any: BedrockEmptyObject },
    Tool { tool: BedrockSpecificToolChoice },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct BedrockEmptyObject {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BedrockSpecificToolChoice {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum BedrockContentBlock {
    Text {
        text: String,
    },
    ToolUse {
        #[serde(rename = "toolUse")]
        tool_use: BedrockToolUseBlock,
    },
    ToolResult {
        #[serde(rename = "toolResult")]
        tool_result: BedrockToolResultBlock,
    },
    // Placed last so serde-untagged tries it after the established
    // variants — `image` is a unique disambiguator vs. text /
    // toolUse / toolResult, but tail position keeps the
    // field-walk order identical for legacy payloads.
    Image {
        image: BedrockImageBlock,
    },
}

/// Image content block in a Bedrock Converse message. Mirrors the
/// wire shape AWS documents for the `image` content variant in
/// `Converse` / `ConverseStream`:
/// `{"image": {"format": "...", "source": {"bytes": "..."}}}`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BedrockImageBlock {
    /// One of `"png"` | `"jpeg"` | `"gif"` | `"webp"`. The gateway
    /// passes through whatever the caller / the Phase-2b magic-bytes
    /// detector produces; AWS rejects unknown values.
    pub format: String,
    pub source: BedrockImageSource,
}

/// `source.bytes` is a base64-encoded image payload over the JSON
/// wire. (The AWS SDK / Smithy binding uses a `Blob` type — we
/// hand-roll the JSON in `providers/bedrock/transform.rs` and follow
/// the JSON-API convention here.)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BedrockImageSource {
    /// Base64-encoded image bytes.
    pub bytes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockToolUseBlock {
    #[serde(rename = "toolUseId")]
    pub tool_use_id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockToolResultBlock {
    #[serde(rename = "toolUseId")]
    pub tool_use_id: String,
    pub content: Vec<BedrockToolResultContentBlock>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum BedrockToolResultContentBlock {
    Json { json: Value },
    Text { text: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockConverseResponse {
    pub output: BedrockConverseOutput,

    #[serde(rename = "stopReason", skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<BedrockUsage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockConverseOutput {
    pub message: BedrockMessage,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BedrockUsage {
    #[serde(rename = "inputTokens")]
    pub input_tokens: u32,

    #[serde(rename = "outputTokens")]
    pub output_tokens: u32,

    #[serde(rename = "totalTokens")]
    pub total_tokens: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockConverseStreamFrame {
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BedrockMessageStartEvent {
    pub role: BedrockRole,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockContentBlockStartEvent {
    #[serde(rename = "contentBlockIndex")]
    pub content_block_index: usize,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<BedrockContentBlockStart>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct BedrockContentBlockStart {
    #[serde(rename = "toolUse", skip_serializing_if = "Option::is_none")]
    pub tool_use: Option<BedrockToolUseBlockStart>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BedrockToolUseBlockStart {
    #[serde(rename = "toolUseId")]
    pub tool_use_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockContentBlockDeltaEvent {
    #[serde(rename = "contentBlockIndex")]
    pub content_block_index: usize,
    pub delta: BedrockContentBlockDelta,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct BedrockContentBlockDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    #[serde(rename = "toolUse", skip_serializing_if = "Option::is_none")]
    pub tool_use: Option<BedrockToolUseBlockDelta>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BedrockToolUseBlockDelta {
    pub input: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BedrockContentBlockStopEvent {
    #[serde(rename = "contentBlockIndex")]
    pub content_block_index: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BedrockMessageStopEvent {
    #[serde(rename = "stopReason", skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,

    #[serde(
        rename = "additionalModelResponseFields",
        skip_serializing_if = "Option::is_none"
    )]
    pub additional_model_response_fields: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct BedrockConverseStreamMetadataEvent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<BedrockUsage>,
}

#[cfg(test)]
mod tests {
    //! Round-trip coverage for `BedrockContentBlock`. The enum uses
    //! `#[serde(untagged)]` discrimination, so adding the new `Image`
    //! variant (Phase 2a) requires regression coverage that text /
    //! toolUse / toolResult payloads still route to their original
    //! variants instead of being silently absorbed by `Image`.
    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn image_block_value() -> serde_json::Value {
        json!({
            "image": {
                "format": "png",
                "source": { "bytes": "AAA=" }
            }
        })
    }

    fn text_block_value() -> serde_json::Value {
        json!({ "text": "hello" })
    }

    fn tool_use_block_value() -> serde_json::Value {
        json!({
            "toolUse": {
                "toolUseId": "tu_1",
                "name": "get_weather",
                "input": { "city": "Tokyo" }
            }
        })
    }

    fn tool_result_block_value() -> serde_json::Value {
        json!({
            "toolResult": {
                "toolUseId": "tu_1",
                "content": [ { "text": "24°C" } ]
            }
        })
    }

    #[test]
    fn image_block_serializes_to_canonical_aws_shape() {
        let block = BedrockContentBlock::Image {
            image: BedrockImageBlock {
                format: "png".into(),
                source: BedrockImageSource {
                    bytes: "AAA=".into(),
                },
            },
        };
        let value = serde_json::to_value(&block).expect("serialise");
        assert_eq!(value, image_block_value());
    }

    #[test]
    fn image_block_deserializes_from_aws_shape() {
        let block: BedrockContentBlock =
            serde_json::from_value(image_block_value()).expect("deserialise");
        assert_matches!(
            block,
            BedrockContentBlock::Image {
                image: BedrockImageBlock { format, source: BedrockImageSource { bytes } }
            } if format == "png" && bytes == "AAA="
        );
    }

    #[test]
    fn text_block_still_roundtrips_after_image_added() {
        let block: BedrockContentBlock =
            serde_json::from_value(text_block_value()).expect("deserialise");
        assert_matches!(
            block,
            BedrockContentBlock::Text { ref text } if text == "hello"
        );
    }

    #[test]
    fn tool_use_block_still_roundtrips_after_image_added() {
        let block: BedrockContentBlock =
            serde_json::from_value(tool_use_block_value()).expect("deserialise");
        assert_matches!(
            block,
            BedrockContentBlock::ToolUse { ref tool_use }
                if tool_use.tool_use_id == "tu_1" && tool_use.name == "get_weather"
        );
    }

    #[test]
    fn tool_result_block_still_roundtrips_after_image_added() {
        let block: BedrockContentBlock =
            serde_json::from_value(tool_result_block_value()).expect("deserialise");
        assert_matches!(
            block,
            BedrockContentBlock::ToolResult { ref tool_result }
                if tool_result.tool_use_id == "tu_1"
        );
    }

    #[test]
    fn untagged_discrimination_is_unambiguous() {
        // Every canonical shape must route to its intended variant —
        // no silent coercion across variant boundaries.
        for (label, value, want) in [
            ("text", text_block_value(), "text"),
            ("toolUse", tool_use_block_value(), "tool_use"),
            ("toolResult", tool_result_block_value(), "tool_result"),
            ("image", image_block_value(), "image"),
        ] {
            let decoded: BedrockContentBlock = serde_json::from_value(value)
                .unwrap_or_else(|err| panic!("{label} payload must decode: {err}"));
            let got = match decoded {
                BedrockContentBlock::Text { .. } => "text",
                BedrockContentBlock::ToolUse { .. } => "tool_use",
                BedrockContentBlock::ToolResult { .. } => "tool_result",
                BedrockContentBlock::Image { .. } => "image",
            };
            assert_eq!(got, want, "{label} payload routed to wrong variant");
        }
    }
}
