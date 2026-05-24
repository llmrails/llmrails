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
        ] {
            let decoded: GeminiPart = serde_json::from_value(value)
                .unwrap_or_else(|err| panic!("{label} payload must decode: {err}"));
            let got = match decoded {
                GeminiPart::Text { .. } => "text",
                GeminiPart::InlineData { .. } => "inline",
                GeminiPart::FileData { .. } => "file",
            };
            assert_eq!(got, want, "{label} payload routed to wrong variant");
        }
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
