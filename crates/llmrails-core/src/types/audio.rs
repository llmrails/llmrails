//! OpenAI-compatible audio (transcription, translation, speech) types.
//!
//! Three endpoints with very different shapes:
//!
//! * **Transcription** (`POST /v1/audio/transcriptions`) — multipart
//!   in (`file`, `model`, optional params), JSON out
//!   `{"text": "...", ...}`.
//! * **Translation** (`POST /v1/audio/translations`) — same multipart
//!   shape as transcription, JSON out, but the upstream translates
//!   non-English audio into English text.
//! * **Speech** (`POST /v1/audio/speech`) — JSON in, binary audio
//!   bytes out (Content-Type tracks the requested encoding).
//!
//! The multipart shape is parsed in the proxy handler and turned
//! into [`AudioTranscriptionRequest`] for plugin / cache plumbing;
//! the binary file payload is held separately in
//! [`AudioFileBlob`] and forwarded to the upstream as-is.

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Transport body for transcription / translation requests. Carries
/// the binary file blob alongside the parsed form fields so the
/// provider transform can decide how to assemble the upstream call.
#[derive(Debug, Clone)]
pub struct AudioMultipartRequest {
    /// Form fields *other than* `file`. Includes `model`, `language`,
    /// `prompt`, `response_format`, etc. — everything the upstream
    /// expects to see verbatim.
    pub fields: Vec<(String, String)>,
    /// The audio payload itself.
    pub file: AudioFileBlob,
}

#[derive(Debug, Clone)]
pub struct AudioFileBlob {
    pub filename: String,
    pub content_type: String,
    pub bytes: Bytes,
}

/// Parsed transcription/translation request — what the plugin
/// pipeline sees. The file bytes are intentionally NOT in here so
/// guardrail / cache code doesn't accidentally serialise a 25 MB blob
/// into JSON.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AudioTranscriptionRequest {
    pub model: String,
    /// ISO-639-1 language code (transcription only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Caller-supplied bias prompt to nudge the model on domain
    /// vocabulary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// `"json" | "text" | "srt" | "verbose_json" | "vtt"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// `["word", "segment"]` (verbose_json only).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub timestamp_granularities: Option<Vec<String>>,
    /// `gpt-4o-transcribe` accepts these.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub include: Option<Vec<String>>,
}

/// Response body for transcription / translation. Modeled loosely
/// because providers vary — minimal contract is the `text` field.
/// Extra fields (segments, words, language) pass through via the
/// untyped `extra` map so verbose_json clients see everything.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AudioTranscriptionResponse {
    pub text: String,
    /// Pass-through bucket for provider-specific fields like
    /// `segments`, `words`, `language`, `duration`. Flattened on the
    /// wire so the client sees the same shape as a direct upstream
    /// response.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

/// Text-to-speech request. JSON in.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AudioSpeechRequest {
    pub model: String,
    pub input: String,
    pub voice: String,
    /// `"mp3" | "opus" | "aac" | "flac" | "pcm" | "wav"`. Default
    /// `mp3` on OpenAI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    /// 0.25 – 4.0 speed multiplier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<f32>,
    /// `gpt-4o-mini-tts` and newer accept these.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// Binary speech response. The HTTP layer carries the audio bytes;
/// this struct exists for type symmetry only — `bytes` is what the
/// handler sends, `content_type` is what it advertises.
#[derive(Debug, Clone)]
pub struct AudioSpeechResponse {
    pub bytes: Bytes,
    pub content_type: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn transcription_request_round_trip_minimal() {
        let req: AudioTranscriptionRequest = serde_json::from_value(json!({
            "model": "whisper-1"
        }))
        .unwrap();
        assert_eq!(req.model, "whisper-1");
        assert!(req.language.is_none());
        let v = serde_json::to_value(&req).unwrap();
        // No extraneous keys on the wire — OpenAI accepts optional
        // fields but doesn't require them.
        assert!(v.get("language").is_none());
    }

    #[test]
    fn transcription_response_preserves_extra_fields() {
        let resp: AudioTranscriptionResponse = serde_json::from_value(json!({
            "text": "hello world",
            "language": "english",
            "duration": 1.2,
            "segments": [{"id": 0, "text": "hello"}]
        }))
        .unwrap();
        assert_eq!(resp.text, "hello world");
        assert_eq!(
            resp.extra.get("language").and_then(|v| v.as_str()),
            Some("english")
        );
        assert!(resp.extra.contains_key("segments"));
        let back = serde_json::to_value(&resp).unwrap();
        assert_eq!(back["language"], "english");
    }

    #[test]
    fn speech_request_round_trip() {
        let req: AudioSpeechRequest = serde_json::from_value(json!({
            "model": "tts-1",
            "input": "say hi",
            "voice": "alloy",
            "response_format": "mp3",
            "speed": 1.0
        }))
        .unwrap();
        assert_eq!(req.voice, "alloy");
        assert_eq!(req.speed, Some(1.0));
    }
}
