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
use crate::traits::{ChatStreamState, ToolCallAccumulator};
use crate::types::{
    gemini::{
        GeminiContent, GeminiFunctionCall, GeminiFunctionCallingConfig, GeminiFunctionDeclaration,
        GeminiFunctionResponse, GeminiGenerateContentRequest, GeminiGenerateContentResponse,
        GeminiGenerationConfig, GeminiInlineData, GeminiPart, GeminiTool, GeminiToolConfig,
    },
    openai::{
        ChatCompletionChoice, ChatCompletionChunk, ChatCompletionChunkChoice,
        ChatCompletionChunkDelta, ChatCompletionRequest, ChatCompletionResponse,
        ChatCompletionUsage, ChatMessage, ChunkFunctionCall, ChunkToolCall, ContentPart,
        FunctionCall, MessageContent, ToolCall, ToolChoice,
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
                // Assistant turn carries text + emitted tool_calls.
                // Both fold into a single contents[] entry with
                // role="model" so the upstream sees them in order.
                let mut parts = parts_from_message(message.content.as_ref(), "assistant")?;
                if let Some(tool_calls) = message.tool_calls.as_ref() {
                    for tc in tool_calls {
                        let args: serde_json::Value = serde_json::from_str(&tc.function.arguments)
                            .unwrap_or(serde_json::Value::Object(Default::default()));
                        parts.push(GeminiPart::FunctionCall {
                            function_call: GeminiFunctionCall {
                                name: tc.function.name.clone(),
                                args,
                            },
                        });
                    }
                }
                contents.push(GeminiContent {
                    role: Some("model".into()),
                    parts,
                });
            }
            "tool" => {
                // OpenAI tool-result message: role="tool",
                // tool_call_id=<previous call's id>, content=<json
                // or text response>. Gemini matches by function
                // name (not id), so we pull the name from the most
                // recent assistant tool_call with that id; if we
                // can't find one we fall back to msg.name or empty.
                let response = tool_response_value(message);
                let name = lookup_tool_name(&contents, message);
                contents.push(GeminiContent {
                    // Gemini's spec uses "user" role on function-
                    // response turns; the chronological order
                    // (model emits functionCall, user replies with
                    // functionResponse) is what matters.
                    role: Some("user".into()),
                    parts: vec![GeminiPart::FunctionResponse {
                        function_response: GeminiFunctionResponse { name, response },
                    }],
                });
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

    let tools = build_tools(request);
    let tool_config = build_tool_config(request);

    Ok(GeminiGenerateContentRequest {
        contents,
        system_instruction,
        generation_config: build_generation_config(request),
        tools,
        tool_config,
    })
}

fn build_tools(request: &ChatCompletionRequest) -> Option<Vec<GeminiTool>> {
    let openai_tools = request.tools.as_ref()?;
    if openai_tools.is_empty() {
        return None;
    }
    let function_declarations: Vec<GeminiFunctionDeclaration> = openai_tools
        .iter()
        .map(|tool| GeminiFunctionDeclaration {
            name: tool.function.name.clone(),
            description: tool.function.description.clone(),
            parameters: tool
                .function
                .parameters
                .clone()
                .unwrap_or_else(|| serde_json::json!({ "type": "object", "properties": {} })),
        })
        .collect();
    Some(vec![GeminiTool {
        function_declarations,
    }])
}

fn build_tool_config(request: &ChatCompletionRequest) -> Option<GeminiToolConfig> {
    // No tool_config when there are no tools — Gemini rejects the
    // combination "tools absent + toolConfig present".
    request.tools.as_ref()?;
    let (mode, allowed) = match request.tool_choice.as_ref() {
        None => ("AUTO", None),
        Some(ToolChoice::Mode(m)) => match m.as_str() {
            "required" => ("ANY", None),
            "none" => ("NONE", None),
            _ => ("AUTO", None),
        },
        Some(ToolChoice::Function { function, .. }) => ("ANY", Some(vec![function.name.clone()])),
    };
    Some(GeminiToolConfig {
        function_calling_config: GeminiFunctionCallingConfig {
            mode: mode.into(),
            allowed_function_names: allowed,
        },
    })
}

/// Pull the function name for a `role:"tool"` OpenAI message.
/// OpenAI carries the response in `content` and references the
/// originating call via `tool_call_id`. Gemini matches by `name`,
/// so we walk the prior `contents` looking for a FunctionCall part
/// whose embedded args produced the matching id — but since
/// OpenAI doesn't propagate the function name on the tool message
/// itself in canonical shape, we fall back to `msg.name` (also
/// canonical; provided by some SDKs) before defaulting to an
/// empty string. An empty name flows to Gemini and upstream will
/// reject, which is the correct shape — the caller should have
/// supplied a name.
fn lookup_tool_name(prior_contents: &[GeminiContent], msg: &ChatMessage) -> String {
    if let Some(name) = msg.name.as_ref() {
        return name.clone();
    }
    // Best-effort: the most recent assistant turn's last
    // FunctionCall.name. Catches the common single-tool flow.
    for content in prior_contents.iter().rev() {
        if content.role.as_deref() == Some("model") {
            for part in content.parts.iter().rev() {
                if let GeminiPart::FunctionCall { function_call } = part {
                    return function_call.name.clone();
                }
            }
        }
    }
    String::new()
}

/// Extract the tool-message content as a structured JSON value.
/// OpenAI specifies the content can be a string or an array of
/// content parts; we try to JSON-parse a string first (the usual
/// shape callers send) and fall back to wrapping the raw string
/// under a `result` key.
fn tool_response_value(msg: &ChatMessage) -> serde_json::Value {
    let content = msg.content.as_ref();
    let Some(content) = content else {
        return serde_json::json!({});
    };
    match content {
        MessageContent::Text(text) => match serde_json::from_str(text) {
            Ok(value) => value,
            Err(_) => serde_json::json!({ "result": text }),
        },
        MessageContent::Parts(parts) => {
            let combined: String = parts
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    ContentPart::ImageUrl { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("");
            match serde_json::from_str::<serde_json::Value>(&combined) {
                Ok(value) => value,
                Err(_) => serde_json::json!({ "result": combined }),
            }
        }
    }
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
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    for part in candidate.content.parts {
        match part {
            GeminiPart::Text { text: t } => text.push_str(&t),
            GeminiPart::FunctionCall { function_call } => {
                tool_calls.push(ToolCall {
                    id: format!("call_{}", Uuid::new_v4().simple()),
                    r#type: "function".into(),
                    function: FunctionCall {
                        name: function_call.name,
                        arguments: serde_json::to_string(&function_call.args)
                            .unwrap_or_else(|_| "{}".into()),
                    },
                });
            }
            // Other part types (InlineData / FileData /
            // FunctionResponse) don't appear in assistant
            // responses on the chat path — drop defensively.
            _ => {}
        }
    }

    let mut finish_reason = candidate.finish_reason.as_deref().map(map_finish_reason);
    // When the model emitted tool_calls without a finishReason
    // override (Gemini returns "STOP" even on tool-call responses),
    // the OpenAI convention is "tool_calls". Map only when STOP
    // came through and the response actually carries calls.
    if !tool_calls.is_empty() && finish_reason.as_deref() == Some("stop") {
        finish_reason = Some("tool_calls".into());
    }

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
                tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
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
        // Assistant messages can legitimately have None content
        // when the turn carries only tool_calls (the caller is
        // expected to inject those via the assistant arm below).
        // User messages require content; absence there is a
        // caller error.
        if role == "assistant" {
            return Ok(Vec::new());
        }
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

/// Translate a single Gemini `:streamGenerateContent` SSE event
/// (one complete `GenerateContentResponse` JSON payload — the
/// `data:` prefix has already been stripped by the SSE reader)
/// into zero or more OpenAI `ChatCompletionChunk`s.
///
/// Gemini emits **partial** text per event (each event carries the
/// next chunk generated, not the cumulative buffer), so a one-to-
/// one mapping at the chunk level works. Tool calls appear as full
/// `functionCall` parts in a single event; the translator emits
/// them as a complete `ChunkToolCall` (name + arguments populated
/// in one go) rather than streaming the JSON-argument bytes as
/// deltas the way Bedrock does.
///
/// The first event seeds `state.response_id` / `state.response_created`
/// and emits a leading chunk with `delta.role = "assistant"` so
/// downstream consumers see the canonical OpenAI chunk sequence.
pub(super) fn parse_gemini_stream_to_openai(
    raw: &str,
    state: &mut ChatStreamState,
) -> Result<Vec<ChatCompletionChunk>> {
    let event: GeminiGenerateContentResponse =
        serde_json::from_str(raw).map_err(|err| GatewayError::Transform(err.to_string()))?;

    let mut chunks: Vec<ChatCompletionChunk> = Vec::new();

    // First event: seed state + emit role chunk.
    let first = state.response_id.is_none();
    if first {
        state.response_id = Some(format!("gemini-native-{}", Uuid::new_v4()));
        state.response_created = Some(current_unix_timestamp()?);
        chunks.push(build_gemini_stream_chunk(
            state,
            ChatCompletionChunkDelta {
                role: Some("assistant".into()),
                content: None,
                tool_calls: None,
            },
            None,
            None,
        )?);
    }

    let Some(candidate) = event.candidates.into_iter().next() else {
        // No candidate: still emit a usage chunk if usageMetadata
        // is present (Gemini sometimes splits the final usage
        // event from the content events).
        if let Some(usage) = event.usage_metadata {
            state.input_tokens = Some(usage.prompt_token_count);
            state.output_tokens = Some(usage.candidates_token_count);
            chunks.push(build_gemini_stream_chunk(
                state,
                ChatCompletionChunkDelta::default(),
                None,
                Some(ChatCompletionUsage {
                    prompt_tokens: usage.prompt_token_count,
                    completion_tokens: usage.candidates_token_count,
                    total_tokens: usage.total_token_count,
                    prompt_tokens_details: None,
                    completion_tokens_details: None,
                }),
            )?);
        }
        return Ok(chunks);
    };

    // Walk the candidate's parts, emitting deltas for text +
    // function calls. Multiple parts in one event produce multiple
    // chunks for clarity (clients accumulate by index).
    for part in candidate.content.parts {
        match part {
            GeminiPart::Text { text } if !text.is_empty() => {
                chunks.push(build_gemini_stream_chunk(
                    state,
                    ChatCompletionChunkDelta {
                        role: None,
                        content: Some(text),
                        tool_calls: None,
                    },
                    None,
                    None,
                )?);
            }
            GeminiPart::Text { .. } => {}
            GeminiPart::FunctionCall { function_call } => {
                let tool_index = state.tool_call_accumulators.len();
                let id = format!("call_{}", Uuid::new_v4().simple());
                let args_json =
                    serde_json::to_string(&function_call.args).unwrap_or_else(|_| "{}".into());
                state.tool_call_accumulators.insert(
                    (0, tool_index),
                    ToolCallAccumulator {
                        id: Some(id.clone()),
                        kind: Some("function".into()),
                        name: Some(function_call.name.clone()),
                        arguments: args_json.clone(),
                    },
                );
                chunks.push(build_gemini_stream_chunk(
                    state,
                    ChatCompletionChunkDelta {
                        role: None,
                        content: None,
                        tool_calls: Some(vec![ChunkToolCall {
                            index: tool_index,
                            id: Some(id),
                            r#type: Some("function".into()),
                            function: Some(ChunkFunctionCall {
                                name: Some(function_call.name),
                                arguments: Some(args_json),
                            }),
                        }]),
                    },
                    None,
                    None,
                )?);
            }
            // Other variants (InlineData / FileData /
            // FunctionResponse) don't appear in assistant
            // responses on the chat path — drop defensively.
            _ => {}
        }
    }

    // Finish reason: emit a terminal chunk so clients see the
    // OpenAI-style `finish_reason: stop/tool_calls/...` framing.
    if let Some(reason) = candidate.finish_reason.as_deref() {
        let mut mapped = map_finish_reason(reason);
        // STOP + tool_calls present → "tool_calls" per OpenAI
        // convention.
        if mapped == "stop" && !state.tool_call_accumulators.is_empty() {
            mapped = "tool_calls".into();
        }
        chunks.push(build_gemini_stream_chunk(
            state,
            ChatCompletionChunkDelta::default(),
            Some(mapped),
            None,
        )?);
    }

    // Usage metadata: emit a usage chunk with the running totals.
    if let Some(usage) = event.usage_metadata {
        state.input_tokens = Some(usage.prompt_token_count);
        state.output_tokens = Some(usage.candidates_token_count);
        chunks.push(build_gemini_stream_chunk(
            state,
            ChatCompletionChunkDelta::default(),
            None,
            Some(ChatCompletionUsage {
                prompt_tokens: usage.prompt_token_count,
                completion_tokens: usage.candidates_token_count,
                total_tokens: usage.total_token_count,
                prompt_tokens_details: None,
                completion_tokens_details: None,
            }),
        )?);
    }

    Ok(chunks)
}

fn build_gemini_stream_chunk(
    state: &ChatStreamState,
    delta: ChatCompletionChunkDelta,
    finish_reason: Option<String>,
    usage: Option<ChatCompletionUsage>,
) -> Result<ChatCompletionChunk> {
    Ok(ChatCompletionChunk {
        id: state.response_id.clone().ok_or_else(|| {
            GatewayError::Stream("gemini-native stream emitted a delta before id was seeded".into())
        })?,
        object: "chat.completion.chunk".into(),
        created: state.response_created.ok_or_else(|| {
            GatewayError::Stream("gemini-native stream missing response_created".into())
        })?,
        model: state.response_model.clone().unwrap_or_default(),
        choices: vec![ChatCompletionChunkChoice {
            index: 0,
            delta,
            finish_reason,
        }],
        usage,
        system_fingerprint: None,
    })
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
    fn streaming_flag_is_no_longer_rejected_at_translator() {
        // Phase 3c: streaming flag passes through the translator;
        // SSE chunks are translated downstream by
        // `transform_stream_chunk`. The translator doesn't itself
        // inspect `stream` — the gateway dispatches the
        // streaming-vs-non-streaming path based on the flag.
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true
        }))
        .unwrap();
        let body = openai_to_gemini_request(&req).unwrap();
        assert_eq!(body.contents.len(), 1);
    }

    #[test]
    fn tools_request_maps_to_function_declarations() {
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Get current weather",
                    "parameters": {
                        "type": "object",
                        "properties": {"city": {"type": "string"}}
                    }
                }
            }]
        }))
        .unwrap();
        let body = openai_to_gemini_request(&req).unwrap();
        let tools = body.tools.as_ref().expect("tools should be set");
        assert_eq!(tools.len(), 1);
        let decls = &tools[0].function_declarations;
        assert_eq!(decls.len(), 1);
        assert_eq!(decls[0].name, "get_weather");
        assert_eq!(decls[0].description.as_deref(), Some("Get current weather"));
        // Default tool_choice is AUTO.
        let cfg = body
            .tool_config
            .as_ref()
            .expect("tool_config when tools set");
        assert_eq!(cfg.function_calling_config.mode, "AUTO");
        assert!(cfg.function_calling_config.allowed_function_names.is_none());
    }

    #[test]
    fn tool_choice_required_maps_to_any_mode() {
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "f", "parameters": {}}}],
            "tool_choice": "required"
        }))
        .unwrap();
        let body = openai_to_gemini_request(&req).unwrap();
        let cfg = body.tool_config.as_ref().unwrap();
        assert_eq!(cfg.function_calling_config.mode, "ANY");
    }

    #[test]
    fn tool_choice_none_maps_to_none_mode() {
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "f", "parameters": {}}}],
            "tool_choice": "none"
        }))
        .unwrap();
        let body = openai_to_gemini_request(&req).unwrap();
        let cfg = body.tool_config.as_ref().unwrap();
        assert_eq!(cfg.function_calling_config.mode, "NONE");
    }

    #[test]
    fn tool_choice_specific_function_constrains_allowed_names() {
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"type": "function", "function": {"name": "get_weather", "parameters": {}}},
                {"type": "function", "function": {"name": "get_news", "parameters": {}}}
            ],
            "tool_choice": {"type": "function", "function": {"name": "get_weather"}}
        }))
        .unwrap();
        let body = openai_to_gemini_request(&req).unwrap();
        let cfg = body.tool_config.as_ref().unwrap();
        assert_eq!(cfg.function_calling_config.mode, "ANY");
        assert_eq!(
            cfg.function_calling_config
                .allowed_function_names
                .as_deref(),
            Some(&["get_weather".to_string()] as &[String])
        );
    }

    #[test]
    fn tool_message_role_maps_to_function_response_part() {
        // Caller's history: user asks, assistant emits tool_call,
        // caller replies with tool message. Gemini receives all
        // three turns; the tool message becomes a user-role
        // FunctionResponse turn matching the assistant's
        // FunctionCall by name.
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [
                {"role": "user", "content": "what's the weather in Tokyo?"},
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_abc",
                        "type": "function",
                        "function": {
                            "name": "get_weather",
                            "arguments": "{\"city\": \"Tokyo\"}"
                        }
                    }]
                },
                {
                    "role": "tool",
                    "tool_call_id": "call_abc",
                    "content": "{\"temperature\": 24}"
                }
            ],
            "tools": [{
                "type": "function",
                "function": {"name": "get_weather", "parameters": {}}
            }]
        }))
        .unwrap();
        let body = openai_to_gemini_request(&req).unwrap();
        assert_eq!(body.contents.len(), 3);

        // Assistant turn carries one FunctionCall part.
        let assistant = &body.contents[1];
        assert_eq!(assistant.role.as_deref(), Some("model"));
        assert_matches!(
            &assistant.parts[0],
            GeminiPart::FunctionCall { function_call }
                if function_call.name == "get_weather"
                && function_call.args["city"] == "Tokyo"
        );

        // Tool turn becomes a user-role FunctionResponse.
        let tool = &body.contents[2];
        assert_eq!(tool.role.as_deref(), Some("user"));
        assert_matches!(
            &tool.parts[0],
            GeminiPart::FunctionResponse { function_response }
                if function_response.name == "get_weather"
                && function_response.response["temperature"] == 24
        );
    }

    #[test]
    fn assistant_with_tool_calls_no_content_translates() {
        // Assistant turn with no `content` but populated tool_calls
        // should not error — it produces a model-role turn with
        // FunctionCall parts only.
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-flash",
            "messages": [
                {"role": "user", "content": "hi"},
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_x",
                        "type": "function",
                        "function": {"name": "ping", "arguments": "{}"}
                    }]
                }
            ],
            "tools": [{"type": "function", "function": {"name": "ping", "parameters": {}}}]
        }))
        .unwrap();
        let body = openai_to_gemini_request(&req).unwrap();
        let assistant = &body.contents[1];
        assert_eq!(assistant.role.as_deref(), Some("model"));
        assert_eq!(assistant.parts.len(), 1);
        assert_matches!(
            &assistant.parts[0],
            GeminiPart::FunctionCall { function_call } if function_call.name == "ping"
        );
    }

    #[test]
    fn gemini_function_call_response_maps_to_openai_tool_calls() {
        let req = user_request(json!([{"role": "user", "content": "weather?"}]));
        let response: GeminiGenerateContentResponse = serde_json::from_value(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "functionCall": { "name": "get_weather", "args": { "city": "Tokyo" } } }
                    ]
                },
                "finishReason": "STOP"
            }]
        }))
        .unwrap();
        let openai = gemini_to_openai_response(&req, response).unwrap();
        let choice = &openai.choices[0];
        let calls = choice.message.tool_calls.as_ref().expect("tool_calls set");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "get_weather");
        // Args round-trip as JSON string.
        let parsed: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(parsed["city"], "Tokyo");
        assert!(calls[0].id.starts_with("call_"));
        // STOP → tool_calls when tool_calls present (matches OpenAI convention).
        assert_eq!(choice.finish_reason.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn mixed_text_and_function_call_response_emits_both() {
        let req = user_request(json!([{"role": "user", "content": "x"}]));
        let response: GeminiGenerateContentResponse = serde_json::from_value(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "text": "looking up..." },
                        { "functionCall": { "name": "lookup", "args": { "q": "x" } } }
                    ]
                },
                "finishReason": "STOP"
            }]
        }))
        .unwrap();
        let openai = gemini_to_openai_response(&req, response).unwrap();
        let choice = &openai.choices[0];
        assert_matches!(
            choice.message.content.as_ref().unwrap(),
            MessageContent::Text(t) if t == "looking up..."
        );
        let calls = choice.message.tool_calls.as_ref().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "lookup");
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

    // ── Phase 3c: streaming tests ──

    fn seed_state() -> ChatStreamState {
        ChatStreamState {
            response_model: Some("gemini-2.5-flash".into()),
            ..Default::default()
        }
    }

    #[test]
    fn streaming_first_event_emits_role_chunk_and_seeds_state() {
        let mut state = seed_state();
        let raw = json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "Hello"}]}
            }]
        })
        .to_string();
        let chunks = parse_gemini_stream_to_openai(&raw, &mut state).unwrap();
        // First call emits role + text chunks.
        assert_eq!(chunks.len(), 2);
        assert_eq!(
            chunks[0].choices[0].delta.role.as_deref(),
            Some("assistant")
        );
        assert!(
            state
                .response_id
                .as_deref()
                .unwrap()
                .starts_with("gemini-native-")
        );
        assert!(state.response_created.is_some());
        // Second call doesn't re-emit role.
        let chunks2 = parse_gemini_stream_to_openai(&raw, &mut state).unwrap();
        assert_eq!(chunks2.len(), 1);
        assert!(chunks2[0].choices[0].delta.role.is_none());
    }

    #[test]
    fn streaming_text_part_emits_content_delta() {
        let mut state = seed_state();
        let raw = json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "Hello world"}]}
            }]
        })
        .to_string();
        let chunks = parse_gemini_stream_to_openai(&raw, &mut state).unwrap();
        // Role chunk + content chunk.
        let content = chunks
            .iter()
            .find_map(|c| c.choices[0].delta.content.clone())
            .expect("content delta");
        assert_eq!(content, "Hello world");
    }

    #[test]
    fn streaming_function_call_part_emits_tool_call_delta() {
        let mut state = seed_state();
        let raw = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "name": "get_weather",
                            "args": { "city": "Tokyo" }
                        }
                    }]
                }
            }]
        })
        .to_string();
        let chunks = parse_gemini_stream_to_openai(&raw, &mut state).unwrap();
        // Role chunk + tool_call chunk.
        let tool_call_chunk = chunks
            .iter()
            .find(|c| c.choices[0].delta.tool_calls.is_some())
            .expect("tool_call chunk");
        let calls = tool_call_chunk.choices[0]
            .delta
            .tool_calls
            .as_ref()
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].index, 0);
        let fc = calls[0].function.as_ref().unwrap();
        assert_eq!(fc.name.as_deref(), Some("get_weather"));
        let args: serde_json::Value =
            serde_json::from_str(fc.arguments.as_deref().unwrap()).unwrap();
        assert_eq!(args["city"], "Tokyo");
        // State should now carry one accumulator entry.
        assert_eq!(state.tool_call_accumulators.len(), 1);
    }

    #[test]
    fn streaming_finish_reason_emits_terminal_chunk() {
        let mut state = seed_state();
        let raw = json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "done"}]},
                "finishReason": "STOP"
            }]
        })
        .to_string();
        let chunks = parse_gemini_stream_to_openai(&raw, &mut state).unwrap();
        let terminal = chunks
            .iter()
            .find(|c| c.choices[0].finish_reason.is_some())
            .expect("terminal chunk");
        assert_eq!(terminal.choices[0].finish_reason.as_deref(), Some("stop"));

        // STOP + tool_calls in state should map to "tool_calls".
        let mut state2 = seed_state();
        state2.tool_call_accumulators.insert(
            (0, 0),
            crate::traits::ToolCallAccumulator {
                id: Some("call_x".into()),
                kind: Some("function".into()),
                name: Some("f".into()),
                arguments: "{}".into(),
            },
        );
        let raw2 = json!({
            "candidates": [{
                "content": {"role": "model", "parts": []},
                "finishReason": "STOP"
            }]
        })
        .to_string();
        let chunks2 = parse_gemini_stream_to_openai(&raw2, &mut state2).unwrap();
        let terminal2 = chunks2
            .iter()
            .find(|c| c.choices[0].finish_reason.is_some())
            .unwrap();
        assert_eq!(
            terminal2.choices[0].finish_reason.as_deref(),
            Some("tool_calls")
        );
    }

    #[test]
    fn streaming_usage_metadata_writes_state_tokens() {
        let mut state = seed_state();
        let raw = json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "x"}]}
            }],
            "usageMetadata": {
                "promptTokenCount": 5,
                "candidatesTokenCount": 3,
                "totalTokenCount": 8
            }
        })
        .to_string();
        let chunks = parse_gemini_stream_to_openai(&raw, &mut state).unwrap();
        assert_eq!(state.input_tokens, Some(5));
        assert_eq!(state.output_tokens, Some(3));
        let usage_chunk = chunks
            .iter()
            .find(|c| c.usage.is_some())
            .expect("usage chunk");
        let usage = usage_chunk.usage.as_ref().unwrap();
        assert_eq!(usage.prompt_tokens, 5);
        assert_eq!(usage.completion_tokens, 3);
        assert_eq!(usage.total_tokens, 8);
    }
}
