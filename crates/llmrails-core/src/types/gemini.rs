//! Wire types for the Gemini native API
//! (`POST /v1beta/models/{model}:generateContent`).
//!
//! These mirror the JSON shape Google documents at
//! <https://ai.google.dev/api/generate-content>. Field renames map
//! camelCase JSON to snake_case Rust idents; the
//! [`GeminiPart`] enum is `#[serde(untagged)]` so the three legal
//! part shapes (`text`, `inlineData`, `fileData`) round-trip without
//! a discriminator tag.
//!
//! Phase 3a (Tier 4 Item 3) ships chat + inline-image multimodal;
//! the `FileData` variant lands now so wire deserialisation handles
//! responses that may carry mixed shapes in future API versions, but
//! the Phase-3a translator never *emits* `FileData` — Phase 3b is
//! the PR that uses Gemini's Files API to upload oversized images
//! and substitute `fileData` parts.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiGenerateContentRequest {
    pub contents: Vec<GeminiContent>,
    #[serde(rename = "systemInstruction", skip_serializing_if = "Option::is_none")]
    pub system_instruction: Option<GeminiContent>,
    #[serde(rename = "generationConfig", skip_serializing_if = "Option::is_none")]
    pub generation_config: Option<GeminiGenerationConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<GeminiTool>>,
    #[serde(rename = "toolConfig", skip_serializing_if = "Option::is_none")]
    pub tool_config: Option<GeminiToolConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiTool {
    #[serde(rename = "functionDeclarations")]
    pub function_declarations: Vec<GeminiFunctionDeclaration>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiFunctionDeclaration {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parameters: serde_json::Value,
}

/// Function-calling control surface. Mirrors the OpenAI
/// `tool_choice` field but lives at a different position in the
/// Gemini request body.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiToolConfig {
    #[serde(rename = "functionCallingConfig")]
    pub function_calling_config: GeminiFunctionCallingConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiFunctionCallingConfig {
    /// One of `"AUTO" | "ANY" | "NONE"`. AUTO lets the model decide;
    /// ANY requires the model to call one of the available tools
    /// (or a specific tool when `allowed_function_names` is set);
    /// NONE disables tool calling.
    pub mode: String,
    #[serde(
        rename = "allowedFunctionNames",
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_function_names: Option<Vec<String>>,
}

/// Function call emitted by the model. Args is arbitrary JSON the
/// model produced; the OpenAI `tool_calls.function.arguments` field
/// is a JSON string, so the translator serialises this when going
/// upstream.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiFunctionCall {
    pub name: String,
    pub args: serde_json::Value,
}

/// Function response sent by the caller (a "tool" role message in
/// OpenAI shape). The translator wraps the caller's textual
/// content in a JSON object when it isn't already structured.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiFunctionResponse {
    pub name: String,
    pub response: serde_json::Value,
}

/// One turn in the contents array (or the system_instruction).
/// Gemini calls the assistant `"model"`; user is `"user"`. The
/// system_instruction field carries a Content with no role.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiContent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub parts: Vec<GeminiPart>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum GeminiPart {
    Text {
        text: String,
    },
    InlineData {
        #[serde(rename = "inlineData")]
        inline_data: GeminiInlineData,
    },
    FileData {
        #[serde(rename = "fileData")]
        file_data: GeminiFileData,
    },
    FunctionCall {
        #[serde(rename = "functionCall")]
        function_call: GeminiFunctionCall,
    },
    FunctionResponse {
        #[serde(rename = "functionResponse")]
        function_response: GeminiFunctionResponse,
    },
}

/// Base64-encoded inline content. `mime_type` selects the decoder
/// upstream; Gemini Vision accepts `image/png`, `image/jpeg`,
/// `image/gif`, `image/webp` (plus heic/heif and PDF — Phase 3a's
/// translator restricts to the first four for portability).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GeminiInlineData {
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    /// Base64-encoded payload bytes.
    pub data: String,
}

/// Reference to a file uploaded via Gemini's Files API
/// (`POST /v1beta/files`). Phase 3b populates `file_uri` from the
/// Files API response; Phase 3a only deserialises this shape
/// defensively.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GeminiFileData {
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    #[serde(rename = "fileUri")]
    pub file_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiGenerationConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(rename = "maxOutputTokens", skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(rename = "topP", skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(rename = "topK", skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(rename = "stopSequences", skip_serializing_if = "Option::is_none")]
    pub stop_sequences: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiGenerateContentResponse {
    pub candidates: Vec<GeminiCandidate>,
    #[serde(rename = "usageMetadata", skip_serializing_if = "Option::is_none")]
    pub usage_metadata: Option<GeminiUsageMetadata>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiCandidate {
    pub content: GeminiContent,
    #[serde(rename = "finishReason", skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GeminiUsageMetadata {
    #[serde(rename = "promptTokenCount", default)]
    pub prompt_token_count: u32,
    #[serde(rename = "candidatesTokenCount", default)]
    pub candidates_token_count: u32,
    #[serde(rename = "totalTokenCount", default)]
    pub total_token_count: u32,
}

#[cfg(test)]
mod tests {
    //! Round-trip coverage for the wire shapes. The `GeminiPart`
    //! enum uses `#[serde(untagged)]` so we lock the discrimination
    //! table by deserialising each canonical payload and asserting
    //! the variant it routes to.
    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn text_part_roundtrips_canonical_json() {
        let part = GeminiPart::Text {
            text: "hello".into(),
        };
        let value = serde_json::to_value(&part).unwrap();
        assert_eq!(value, json!({ "text": "hello" }));
        let decoded: GeminiPart = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, part);
    }

    #[test]
    fn inline_data_part_roundtrips_canonical_json() {
        let part = GeminiPart::InlineData {
            inline_data: GeminiInlineData {
                mime_type: "image/png".into(),
                data: "AAA=".into(),
            },
        };
        let value = serde_json::to_value(&part).unwrap();
        assert_eq!(
            value,
            json!({ "inlineData": { "mimeType": "image/png", "data": "AAA=" } })
        );
        let decoded: GeminiPart = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, part);
    }

    #[test]
    fn file_data_part_roundtrips_canonical_json() {
        let part = GeminiPart::FileData {
            file_data: GeminiFileData {
                mime_type: "image/jpeg".into(),
                file_uri: "https://generativelanguage.googleapis.com/v1beta/files/abc".into(),
            },
        };
        let value = serde_json::to_value(&part).unwrap();
        assert_eq!(
            value,
            json!({
                "fileData": {
                    "mimeType": "image/jpeg",
                    "fileUri": "https://generativelanguage.googleapis.com/v1beta/files/abc"
                }
            })
        );
        let decoded: GeminiPart = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, part);
    }

    #[test]
    fn generation_config_omits_none_fields() {
        let cfg = GeminiGenerationConfig {
            temperature: Some(0.7),
            max_output_tokens: None,
            top_p: None,
            top_k: None,
            stop_sequences: None,
        };
        let value = serde_json::to_value(&cfg).unwrap();
        // Only the populated field should survive serialisation.
        assert_eq!(value, json!({ "temperature": 0.7 }));
    }

    #[test]
    fn untagged_part_dispatch_is_unambiguous() {
        for (label, value, want) in [
            ("text", json!({ "text": "x" }), "text"),
            (
                "inlineData",
                json!({ "inlineData": { "mimeType": "image/png", "data": "AAA=" } }),
                "inline",
            ),
            (
                "fileData",
                json!({ "fileData": { "mimeType": "image/png", "fileUri": "u" } }),
                "file",
            ),
            (
                "functionCall",
                json!({ "functionCall": { "name": "get_weather", "args": {"city": "Tokyo"} } }),
                "function_call",
            ),
            (
                "functionResponse",
                json!({ "functionResponse": { "name": "get_weather", "response": {"t": 24} } }),
                "function_response",
            ),
        ] {
            let decoded: GeminiPart = serde_json::from_value(value)
                .unwrap_or_else(|err| panic!("{label} payload must decode: {err}"));
            let got = match decoded {
                GeminiPart::Text { .. } => "text",
                GeminiPart::InlineData { .. } => "inline",
                GeminiPart::FileData { .. } => "file",
                GeminiPart::FunctionCall { .. } => "function_call",
                GeminiPart::FunctionResponse { .. } => "function_response",
            };
            assert_eq!(got, want, "{label} payload routed to wrong variant");
        }
    }

    #[test]
    fn function_call_part_roundtrips_canonical_json() {
        let part = GeminiPart::FunctionCall {
            function_call: GeminiFunctionCall {
                name: "get_weather".into(),
                args: json!({ "city": "Tokyo" }),
            },
        };
        let value = serde_json::to_value(&part).unwrap();
        assert_eq!(
            value,
            json!({ "functionCall": { "name": "get_weather", "args": { "city": "Tokyo" } } })
        );
        let decoded: GeminiPart = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, part);
    }

    #[test]
    fn function_response_part_roundtrips_canonical_json() {
        let part = GeminiPart::FunctionResponse {
            function_response: GeminiFunctionResponse {
                name: "get_weather".into(),
                response: json!({ "temperature": 24 }),
            },
        };
        let value = serde_json::to_value(&part).unwrap();
        assert_eq!(
            value,
            json!({ "functionResponse": { "name": "get_weather", "response": { "temperature": 24 } } })
        );
        let decoded: GeminiPart = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, part);
    }

    #[test]
    fn tools_and_tool_config_roundtrip_camelcase() {
        let tools = vec![GeminiTool {
            function_declarations: vec![GeminiFunctionDeclaration {
                name: "get_weather".into(),
                description: Some("Get the weather".into()),
                parameters: json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } }
                }),
            }],
        }];
        let cfg = GeminiToolConfig {
            function_calling_config: GeminiFunctionCallingConfig {
                mode: "ANY".into(),
                allowed_function_names: Some(vec!["get_weather".into()]),
            },
        };
        let value = serde_json::to_value(&tools).unwrap();
        assert_eq!(
            value,
            json!([{
                "functionDeclarations": [{
                    "name": "get_weather",
                    "description": "Get the weather",
                    "parameters": {
                        "type": "object",
                        "properties": { "city": { "type": "string" } }
                    }
                }]
            }])
        );
        let value = serde_json::to_value(&cfg).unwrap();
        assert_eq!(
            value,
            json!({
                "functionCallingConfig": {
                    "mode": "ANY",
                    "allowedFunctionNames": ["get_weather"]
                }
            })
        );
    }

    #[test]
    fn request_with_tools_omits_when_none() {
        let req = GeminiGenerateContentRequest {
            contents: vec![GeminiContent {
                role: Some("user".into()),
                parts: vec![GeminiPart::Text { text: "hi".into() }],
            }],
            system_instruction: None,
            generation_config: None,
            tools: None,
            tool_config: None,
        };
        let value = serde_json::to_value(&req).unwrap();
        // tools / toolConfig should be absent on the wire, not null.
        let obj = value.as_object().unwrap();
        assert!(!obj.contains_key("tools"));
        assert!(!obj.contains_key("toolConfig"));
    }

    #[test]
    fn request_response_roundtrip_smoke() {
        // Full request roundtrip with system + user + multimodal user
        // turn. Locks the wire shape in case a rename slips later.
        let req = GeminiGenerateContentRequest {
            contents: vec![GeminiContent {
                role: Some("user".into()),
                parts: vec![
                    GeminiPart::Text {
                        text: "describe".into(),
                    },
                    GeminiPart::InlineData {
                        inline_data: GeminiInlineData {
                            mime_type: "image/png".into(),
                            data: "AAA=".into(),
                        },
                    },
                ],
            }],
            system_instruction: Some(GeminiContent {
                role: None,
                parts: vec![GeminiPart::Text {
                    text: "be concise".into(),
                }],
            }),
            generation_config: Some(GeminiGenerationConfig {
                temperature: Some(0.2),
                max_output_tokens: Some(128),
                top_p: None,
                top_k: None,
                stop_sequences: None,
            }),
            tools: None,
            tool_config: None,
        };
        let value = serde_json::to_value(&req).unwrap();
        let decoded: GeminiGenerateContentRequest = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, req);

        let response_json = json!({
            "candidates": [{
                "content": { "role": "model", "parts": [{ "text": "a cat" }] },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 12,
                "candidatesTokenCount": 3,
                "totalTokenCount": 15
            }
        });
        let resp: GeminiGenerateContentResponse = serde_json::from_value(response_json).unwrap();
        assert_eq!(resp.candidates.len(), 1);
        assert_matches!(
            &resp.candidates[0].content.parts[0],
            GeminiPart::Text { text } if text == "a cat"
        );
        assert_eq!(resp.usage_metadata.as_ref().unwrap().total_token_count, 15);
    }
}
