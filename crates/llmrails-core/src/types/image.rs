//! OpenAI-compatible image-generation request / response shapes.
//!
//! Matches `POST /v1/images/generations` on the OpenAI API. The
//! gateway's bridge layer transforms this into the provider-native
//! shape (today: identical for OpenAI and Azure OpenAI; future
//! providers like Stability or Bedrock SDXL would map onto this same
//! envelope).

use serde::{Deserialize, Serialize};
use serde_json::Value;

// Reuse the multipart file blob from audio. Name carries `Audio` for
// historical reasons — it's just a byte container + metadata, valid
// for any binary-file form field.
pub use crate::types::audio::AudioFileBlob as ImageFileBlob;

/// Transport body abstractions for image-generation gateway calls.
/// Kept parallel with [`crate::types::embed::EmbedRequestBody`] so the
/// gateway's send/receive plumbing can stay endpoint-agnostic.
#[derive(Debug, Clone)]
pub enum ImageRequestBody {
    Json(Value),
}

#[derive(Debug, Clone)]
pub enum ImageResponseBody {
    Json(Value),
}

/// `POST /v1/images/generations` request payload.
///
/// Only `model` and `prompt` are required by every flavour of the API;
/// every other knob is optional and provider-specific.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageGenerationRequest {
    pub model: String,
    pub prompt: String,
    /// Number of images to generate. OpenAI accepts 1..=10 for
    /// `dall-e-2`, exactly 1 for `dall-e-3` / `gpt-image-1`. Default 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    /// Pixel size string, e.g. `"1024x1024"`. Allowed values depend on
    /// the model; provider returns an error for unsupported combos.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// `"standard" | "hd"` — `dall-e-3` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    /// `"vivid" | "natural"` — `dall-e-3` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    /// `"url" | "b64_json"`. Default depends on provider; OpenAI
    /// returns `url` unless `b64_json` is requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    /// Stable end-user identifier OpenAI uses for abuse detection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Caller-supplied stable identifier OpenAI uses for "exactly
    /// once" semantics on retries. Pass-through.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
}

/// One image returned from `POST /v1/images/generations`. Carries
/// either a URL or base64-encoded PNG payload — never both.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageGenerationData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b64_json: Option<String>,
    /// Some models (`dall-e-3`, `gpt-image-1`) echo back the
    /// provider-side rewritten prompt for observability. Optional.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revised_prompt: Option<String>,
}

/// Token-style usage for newer image models that bill on tokens
/// rather than per-image. `gpt-image-1` returns this; legacy DALL·E
/// models leave it absent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageUsage {
    pub total_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageGenerationResponse {
    pub created: i64,
    pub data: Vec<ImageGenerationData>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<ImageUsage>,
}

/// Parsed form fields for `POST /v1/images/edits`. The image (and
/// optional mask) are held separately as [`ImageFileBlob`]s and
/// forwarded to the upstream as multipart parts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageEditRequest {
    pub model: String,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// Parsed form fields for `POST /v1/images/variations`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageVariationRequest {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_round_trip_minimal() {
        let req: ImageGenerationRequest = serde_json::from_value(json!({
            "model": "dall-e-3",
            "prompt": "a friendly otter"
        }))
        .unwrap();
        assert_eq!(req.model, "dall-e-3");
        assert!(req.n.is_none());

        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["prompt"], "a friendly otter");
        // Optional fields stay absent on output, matching OpenAI's
        // wire shape.
        assert!(v.get("size").is_none());
    }

    #[test]
    fn request_round_trip_full() {
        let req: ImageGenerationRequest = serde_json::from_value(json!({
            "model": "dall-e-3",
            "prompt": "x",
            "n": 1,
            "size": "1024x1024",
            "quality": "hd",
            "style": "vivid",
            "response_format": "b64_json",
            "user": "u-1",
            "seed": 42
        }))
        .unwrap();
        assert_eq!(req.size.as_deref(), Some("1024x1024"));
        assert_eq!(req.seed, Some(42));
    }

    #[test]
    fn response_round_trip_url_form() {
        let resp: ImageGenerationResponse = serde_json::from_value(json!({
            "created": 1234,
            "data": [
                {"url": "https://cdn.example/i.png", "revised_prompt": "an otter"}
            ]
        }))
        .unwrap();
        assert_eq!(resp.data.len(), 1);
        assert_eq!(
            resp.data[0].url.as_deref(),
            Some("https://cdn.example/i.png")
        );
        assert!(resp.usage.is_none());
    }

    #[test]
    fn response_round_trip_b64_form_with_usage() {
        let resp: ImageGenerationResponse = serde_json::from_value(json!({
            "created": 1,
            "data": [{"b64_json": "iVBOR..."}],
            "usage": {"total_tokens": 256, "input_tokens": 10, "output_tokens": 246}
        }))
        .unwrap();
        assert_eq!(resp.usage.unwrap().total_tokens, 256);
        assert_eq!(resp.data[0].b64_json.as_deref(), Some("iVBOR..."));
    }
}
