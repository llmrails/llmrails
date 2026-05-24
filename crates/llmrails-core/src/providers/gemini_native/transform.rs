//! Translator between OpenAI ChatCompletion and Gemini's native
//! `:generateContent` shape.
//!
//! Phase 3a scope is intentionally narrow:
//!
//! * **Chat** — system / user / assistant turns map onto Gemini
//!   `systemInstruction` + `contents[]`.
//! * **Multimodal images** — `ContentPart::ImageUrl` carrying a
//!   `data:` URL (which by the time this runs has been inlined by
//!   the proxy's [`crate::multimodal`] / Phase 1b / 2b machinery)
//!   maps onto `GeminiPart::InlineData`.
//! * **No streaming** — translator rejects `stream: true` requests
//!   with a clear "fall back to the `gemini` OpenAI-compat shim"
//!   message.
//! * **No tool calling** — same shape of rejection.

use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use crate::error::{GatewayError, Result};
use crate::types::{
    gemini::{
        GeminiContent, GeminiGenerateContentRequest, GeminiGenerateContentResponse,
        GeminiGenerationConfig, GeminiInlineData, GeminiPart,
    },
    openai::{
        ChatCompletionChoice, ChatCompletionRequest, ChatCompletionResponse, ChatCompletionUsage,
        ChatMessage, ContentPart, MessageContent,
    },
};

/// Translate an OpenAI ChatCompletion request body into Gemini's
/// native `:generateContent` request body. Returns a
/// [`GatewayError::Bridge`] for shapes the Phase-3a translator
/// doesn't yet support (`n > 1`, `tools`, `stream`, unsupported
/// image media types).
pub(super) fn openai_to_gemini_request(
    request: &ChatCompletionRequest,
) -> Result<GeminiGenerateContentRequest> {
    if let Some(n) = request.n
        && n != 1
    {
        return Err(GatewayError::Bridge(
            "gemini-native: n > 1 not supported".into(),
        ));
    }
    if request
        .tools
        .as_ref()
        .is_some_and(|tools| !tools.is_empty())
    {
        return Err(GatewayError::Bridge(
            "gemini-native: function-calling tool use not yet supported — fall back \
             to the `gemini` OpenAI-compat provider until Phase 3a follow-up lands"
                .into(),
        ));
    }
    if request.stream.unwrap_or(false) {
        return Err(GatewayError::Bridge(
            "gemini-native: streaming not yet supported — fall back to the `gemini` \
             OpenAI-compat provider until Phase 3a follow-up lands"
                .into(),
        ));
    }

    let mut system_texts: Vec<String> = Vec::new();
    let mut contents: Vec<GeminiContent> = Vec::new();

    for message in &request.messages {
        match message.role.as_str() {
            "system" | "developer" => {
                // Multiple system messages concatenate with a blank
                // line so the joined text reads naturally.
                let text = text_only(message.content.as_ref(), message.role.as_str())?;
                if !text.is_empty() {
                    system_texts.push(text);
                }
            }
            "user" => {
                contents.push(GeminiContent {
                    role: Some("user".into()),
                    parts: parts_from_message(message.content.as_ref(), "user")?,
                });
            }
            "assistant" => {
                contents.push(GeminiContent {
                    role: Some("model".into()),
                    parts: parts_from_message(message.content.as_ref(), "assistant")?,
                });
            }
            "tool" => {
                // Tool-result messages can't arrive here without
                // `tools` being set on the request, which we already
                // rejected. Defensive arm errors with a clear
                // message in case the future drifts.
                return Err(GatewayError::Bridge(
                    "gemini-native: tool-result messages not yet supported".into(),
                ));
            }
            other => {
                return Err(GatewayError::Bridge(format!(
                    "gemini-native does not support message role {other}"
                )));
            }
        }
    }

    let system_instruction = (!system_texts.is_empty()).then(|| GeminiContent {
        role: None,
        parts: vec![GeminiPart::Text {
            text: system_texts.join("\n\n"),
        }],
    });

    Ok(GeminiGenerateContentRequest {
        contents,
        system_instruction,
        generation_config: build_generation_config(request),
    })
}

/// Translate a Gemini `:generateContent` response into an OpenAI
/// `ChatCompletionResponse`. Concatenates all `Text` parts from the
/// first candidate; non-text parts (the rare InlineData / FileData
/// in image-generation models) are skipped with a debug log so the
/// happy path stays clean.
pub(super) fn gemini_to_openai_response(
    request: &ChatCompletionRequest,
    response: GeminiGenerateContentResponse,
) -> Result<ChatCompletionResponse> {
    let candidate = response.candidates.into_iter().next().ok_or_else(|| {
        GatewayError::Bridge(
            "gemini-native response carried zero candidates — upstream gave us nothing".into(),
        )
    })?;
    let mut text = String::new();
    for part in candidate.content.parts {
        // Non-text parts (rare InlineData / FileData in image-
        // generation responses) are dropped silently — Phase 3a
        // returns assistant text only. The translator staying total
        // here keeps the happy path robust even when Gemini surfaces
        // unexpected response shapes.
        if let GeminiPart::Text { text: t } = part {
            text.push_str(&t);
        }
    }

    let finish_reason = candidate.finish_reason.as_deref().map(map_finish_reason);

    let usage = response.usage_metadata.map(|u| ChatCompletionUsage {
        prompt_tokens: u.prompt_token_count,
        completion_tokens: u.candidates_token_count,
        total_tokens: u.total_token_count,
        prompt_tokens_details: None,
        completion_tokens_details: None,
    });

    Ok(ChatCompletionResponse {
        id: format!("gemini-native-{}", Uuid::new_v4()),
        object: "chat.completion".into(),
        created: current_unix_timestamp()?,
        model: request.model.clone(),
        choices: vec![ChatCompletionChoice {
            index: 0,
            message: ChatMessage {
                role: "assistant".into(),
                content: (!text.is_empty()).then_some(MessageContent::Text(text)),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
            finish_reason,
        }],
        usage,
        system_fingerprint: None,
    })
}

fn text_only(content: Option<&MessageContent>, role: &str) -> Result<String> {
    let Some(content) = content else {
        return Ok(String::new());
    };
    match content {
        MessageContent::Text(text) => Ok(text.clone()),
        MessageContent::Parts(parts) => {
            let mut buf = String::new();
            for part in parts {
                match part {
                    ContentPart::Text { text } => buf.push_str(text),
                    ContentPart::ImageUrl { .. } => {
                        return Err(GatewayError::Bridge(format!(
                            "gemini-native {role} messages do not support image content"
                        )));
                    }
                }
            }
            Ok(buf)
        }
    }
}

fn parts_from_message(content: Option<&MessageContent>, role: &str) -> Result<Vec<GeminiPart>> {
    let Some(content) = content else {
        return Err(GatewayError::Bridge(format!(
            "gemini-native {role} messages require content"
        )));
    };
    match content {
        MessageContent::Text(text) => Ok(vec![GeminiPart::Text { text: text.clone() }]),
        MessageContent::Parts(parts) => parts
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => Ok(GeminiPart::Text { text: text.clone() }),
                ContentPart::ImageUrl { image_url } => {
                    // Phase 3b: `gemini-file:<mime>;<uri>` URLs come
                    // from the proxy's Files-API upload fallback for
                    // oversized blobs. Emit a FileData part rather
                    // than re-decoding the URL as a data: URL.
                    if let Some((mime_type, file_uri)) = parse_gemini_file_url(&image_url.url) {
                        validate_gemini_mime_type(mime_type)?;
                        return Ok(GeminiPart::FileData {
                            file_data: crate::types::gemini::GeminiFileData {
                                mime_type: mime_type.to_string(),
                                file_uri: file_uri.to_string(),
                            },
                        });
                    }
                    let (mime_type, data) = decode_data_url(&image_url.url, role)?;
                    validate_gemini_mime_type(&mime_type)?;
                    Ok(GeminiPart::InlineData {
                        inline_data: GeminiInlineData { mime_type, data },
                    })
                }
            })
            .collect(),
    }
}

/// Parse a `gemini-file:<mime>;<file_uri>` URL. Returns `None` if
/// the prefix is missing — leaves the caller free to fall through
/// to the `data:` URL path. When the prefix is present but the body
/// shape is malformed the function still returns `None`; the caller
/// then errors with the existing `decode_data_url` defense-in-depth
/// message which is the right shape for "this URL didn't come from
/// our pre-translation step".
fn parse_gemini_file_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("gemini-file:")?;
    let (mime, uri) = rest.split_once(';')?;
    if mime.is_empty() || uri.is_empty() {
        return None;
    }
    Some((mime, uri))
}

fn build_generation_config(request: &ChatCompletionRequest) -> Option<GeminiGenerationConfig> {
    let max_output_tokens = request.max_completion_tokens.or(request.max_tokens);
    let stop_sequences = request.stop.as_ref().map(|stop| match stop {
        crate::types::openai::StopCondition::Single(s) => vec![s.clone()],
        crate::types::openai::StopCondition::Multiple(v) => v.clone(),
    });
    let cfg = GeminiGenerationConfig {
        temperature: request.temperature,
        max_output_tokens,
        top_p: request.top_p,
        top_k: None,
        stop_sequences,
    };
    let all_none = cfg.temperature.is_none()
        && cfg.max_output_tokens.is_none()
        && cfg.top_p.is_none()
        && cfg.top_k.is_none()
        && cfg.stop_sequences.is_none();
    (!all_none).then_some(cfg)
}

/// Parse a `data:<media>;base64,<payload>` URL. Errors with
/// [`GatewayError::Bridge`] when the URL isn't a base64 data URL —
/// by the time the translator runs, [`crate::multimodal::FileResolver`]
/// (Phase 1b) has inlined every `file:<id>` reference and the
/// proxy's external-URL fetcher (Phase 2b) has inlined every
/// `http(s)://` URL Gemini-native can't reach (which is all of them,
/// since `accepts_external_image_urls` is `false`). Anything else
/// here is a caller error or a gateway bug.
fn decode_data_url(url: &str, role: &str) -> Result<(String, String)> {
    let Some(rest) = url.strip_prefix("data:") else {
        return Err(GatewayError::Bridge(format!(
            "gemini-native {role} messages received non-data: image URL — \
             gateway-side multimodal inlining should have rewritten this"
        )));
    };
    let (preamble, payload) = rest.split_once(',').ok_or_else(|| {
        GatewayError::Bridge(format!(
            "gemini-native {role} image URL missing comma separator"
        ))
    })?;
    if !preamble.contains(";base64") {
        return Err(GatewayError::Bridge(format!(
            "gemini-native {role} image URL must be base64-encoded"
        )));
    }
    let media_type = preamble.split(';').next().unwrap_or("").to_string();
    if media_type.is_empty() {
        return Err(GatewayError::Bridge(format!(
            "gemini-native {role} image URL missing media type"
        )));
    }
    Ok((media_type, payload.to_string()))
}

fn validate_gemini_mime_type(media_type: &str) -> Result<()> {
    match media_type {
        "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp" => Ok(()),
        other => Err(GatewayError::Bridge(format!(
            "gemini-native does not support image media type {other:?} \
             (allowed: image/png, image/jpeg, image/gif, image/webp)"
        ))),
    }
}

fn map_finish_reason(reason: &str) -> String {
    match reason {
        "STOP" => "stop".into(),
        "MAX_TOKENS" => "length".into(),
        "SAFETY" | "RECITATION" => "content_filter".into(),
        // OTHER + unrecognised → "stop". Gemini emits OTHER for
        // unspecified termination; treating it as "stop" matches the
        // OpenAI conventions clients expect.
        _ => "stop".into(),
    }
}

fn current_unix_timestamp() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|e| GatewayError::Internal(e.to_string()))
}

#[cfg(test)]
mod tests {
    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::types::openai::ChatCompletionRequest;

    fn user_request(messages: serde_json::Value) -> ChatCompletionRequest {
        serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": messages,
        }))
        .unwrap()
    }

    #[test]
    fn system_messages_fold_into_system_instruction() {
        let req = user_request(json!([
            {"role": "system", "content": "be concise"},
            {"role": "user", "content": "hello"}
        ]));
        let body = openai_to_gemini_request(&req).unwrap();
        let sys = body.system_instruction.as_ref().expect("system");
        assert_eq!(sys.role, None);
        assert_matches!(
            &sys.parts[0],
            GeminiPart::Text { text } if text == "be concise"
        );
        assert_eq!(body.contents.len(), 1);
        assert_eq!(body.contents[0].role.as_deref(), Some("user"));
    }

    #[test]
    fn multiple_system_messages_concatenated_with_double_newline() {
        let req = user_request(json!([
            {"role": "system", "content": "be concise"},
            {"role": "system", "content": "answer in english"},
            {"role": "user", "content": "hi"}
        ]));
        let body = openai_to_gemini_request(&req).unwrap();
        let sys = body.system_instruction.as_ref().unwrap();
        assert_matches!(
            &sys.parts[0],
            GeminiPart::Text { text } if text == "be concise\n\nanswer in english"
        );
    }

    #[test]
    fn user_and_assistant_messages_map_role_and_text() {
        let req = user_request(json!([
            {"role": "user", "content": "ping"},
            {"role": "assistant", "content": "pong"},
            {"role": "user", "content": "again?"}
        ]));
        let body = openai_to_gemini_request(&req).unwrap();
        assert_eq!(body.contents.len(), 3);
        assert_eq!(body.contents[0].role.as_deref(), Some("user"));
        assert_eq!(body.contents[1].role.as_deref(), Some("model"));
        assert_eq!(body.contents[2].role.as_deref(), Some("user"));
        assert_matches!(
            &body.contents[1].parts[0],
            GeminiPart::Text { text } if text == "pong"
        );
    }

    #[test]
    fn data_url_image_translates_to_inline_data() {
        let req = user_request(json!([
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": "describe this"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAA="}}
                ]
            }
        ]));
        let body = openai_to_gemini_request(&req).unwrap();
        let user = &body.contents[0];
        assert_eq!(user.parts.len(), 2);
        assert_matches!(
            &user.parts[0],
            GeminiPart::Text { text } if text == "describe this"
        );
        assert_matches!(
            &user.parts[1],
            GeminiPart::InlineData { inline_data } if inline_data.mime_type == "image/png"
                && inline_data.data == "AAA="
        );
    }

    #[test]
    fn mixed_text_and_image_parts_in_one_user_turn() {
        let req = user_request(json!([
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": "before"},
                    {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,BBB="}},
                    {"type": "text", "text": "after"}
                ]
            }
        ]));
        let body = openai_to_gemini_request(&req).unwrap();
        let parts = &body.contents[0].parts;
        assert_eq!(parts.len(), 3);
        assert_matches!(&parts[0], GeminiPart::Text { text } if text == "before");
        assert_matches!(&parts[1], GeminiPart::InlineData { inline_data }
            if inline_data.mime_type == "image/jpeg");
        assert_matches!(&parts[2], GeminiPart::Text { text } if text == "after");
    }

    #[test]
    fn unsupported_mime_type_errors_with_clear_message() {
        let req = user_request(json!([
            {
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": "data:image/svg+xml;base64,PHN2Zz4="}}
                ]
            }
        ]));
        let err = openai_to_gemini_request(&req).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("image/svg+xml") && msg.contains("allowed"),
            "error must name the offending mime + the allow-list: {msg}"
        );
    }

    #[test]
    fn non_data_url_errors_with_defense_in_depth_message() {
        let req = user_request(json!([
            {
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": "https://example.test/cat.png"}}
                ]
            }
        ]));
        let err = openai_to_gemini_request(&req).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("non-data:") && msg.contains("multimodal inlining"),
            "error must point at the gateway-side step: {msg}"
        );
    }

    #[test]
    fn n_greater_than_one_rejected() {
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "n": 2
        }))
        .unwrap();
        let err = openai_to_gemini_request(&req).unwrap_err();
        assert!(err.to_string().contains("n > 1"));
    }

    #[test]
    fn streaming_request_rejected_with_helpful_error() {
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true
        }))
        .unwrap();
        let err = openai_to_gemini_request(&req).unwrap_err();
        assert!(
            err.to_string().contains("streaming") && err.to_string().contains("gemini"),
            "error should mention streaming + suggest fallback: {err}"
        );
    }

    #[test]
    fn tools_request_rejected_with_helpful_error() {
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Get weather",
                    "parameters": {
                        "type": "object",
                        "properties": {"city": {"type": "string"}}
                    }
                }
            }]
        }))
        .unwrap();
        let err = openai_to_gemini_request(&req).unwrap_err();
        assert!(
            err.to_string().contains("tool") && err.to_string().contains("gemini"),
            "error should mention tools + suggest fallback: {err}"
        );
    }

    #[test]
    fn generation_config_maps_temperature_and_max_tokens() {
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "temperature": 0.7,
            "max_completion_tokens": 128,
            "top_p": 0.9
        }))
        .unwrap();
        let body = openai_to_gemini_request(&req).unwrap();
        let cfg = body.generation_config.unwrap();
        assert_eq!(cfg.temperature, Some(0.7));
        assert_eq!(cfg.max_output_tokens, Some(128));
        assert_eq!(cfg.top_p, Some(0.9));
    }

    #[test]
    fn gemini_to_openai_response_maps_candidate_text_and_usage() {
        let req = user_request(json!([{"role": "user", "content": "hi"}]));
        let response: GeminiGenerateContentResponse = serde_json::from_value(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{"text": "hello"}, {"text": " world"}]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 5,
                "candidatesTokenCount": 7,
                "totalTokenCount": 12
            }
        }))
        .unwrap();
        let openai = gemini_to_openai_response(&req, response).unwrap();
        assert_eq!(openai.object, "chat.completion");
        assert_eq!(openai.model, "gemini-2.5-flash");
        let choice = &openai.choices[0];
        assert_eq!(choice.finish_reason.as_deref(), Some("stop"));
        assert_matches!(
            choice.message.content.as_ref().unwrap(),
            MessageContent::Text(text) if text == "hello world"
        );
        let usage = openai.usage.unwrap();
        assert_eq!(usage.prompt_tokens, 5);
        assert_eq!(usage.completion_tokens, 7);
        assert_eq!(usage.total_tokens, 12);
    }

    #[test]
    fn finish_reason_table_maps_canonical_outcomes() {
        let req = user_request(json!([{"role": "user", "content": "hi"}]));
        for (gemini, expected_openai) in [
            ("STOP", "stop"),
            ("MAX_TOKENS", "length"),
            ("SAFETY", "content_filter"),
            ("RECITATION", "content_filter"),
            ("OTHER", "stop"),
            ("FAR_OUT_NEW_REASON", "stop"),
        ] {
            let response: GeminiGenerateContentResponse = serde_json::from_value(json!({
                "candidates": [{
                    "content": {"role": "model", "parts": [{"text": "x"}]},
                    "finishReason": gemini
                }]
            }))
            .unwrap();
            let openai = gemini_to_openai_response(&req, response).unwrap();
            assert_eq!(
                openai.choices[0].finish_reason.as_deref(),
                Some(expected_openai),
                "{gemini} should map to {expected_openai}"
            );
        }
    }

    #[test]
    fn gemini_file_scheme_translates_to_file_data_part() {
        let req = user_request(json!([
            {
                "role": "user",
                "content": [
                    { "type": "text", "text": "describe this" },
                    {
                        "type": "image_url",
                        "image_url": {
                            "url": "gemini-file:image/png;https://generativelanguage.googleapis.com/v1beta/files/abc"
                        }
                    }
                ]
            }
        ]));
        let body = openai_to_gemini_request(&req).unwrap();
        let user = &body.contents[0];
        assert_eq!(user.parts.len(), 2);
        assert_matches!(
            &user.parts[1],
            GeminiPart::FileData { file_data }
                if file_data.mime_type == "image/png"
                && file_data.file_uri == "https://generativelanguage.googleapis.com/v1beta/files/abc"
        );
    }

    #[test]
    fn gemini_file_scheme_unsupported_mime_errors_with_clear_message() {
        // Mime allow-list applies to FileData parts identically — if
        // the upload was for an unsupported type the translator
        // catches it here instead of leaving Gemini to reject it.
        let req = user_request(json!([
            {
                "role": "user",
                "content": [
                    {
                        "type": "image_url",
                        "image_url": {
                            "url": "gemini-file:image/svg+xml;https://generativelanguage.googleapis.com/v1beta/files/abc"
                        }
                    }
                ]
            }
        ]));
        let err = openai_to_gemini_request(&req).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("image/svg+xml") && msg.contains("allowed"),
            "error must name the offending mime + allow-list: {msg}"
        );
    }
}
