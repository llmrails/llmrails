mod span_attributes;
mod types;

use axum::response::sse::Event as SseEvent;
use fastrace::Span;
use reqwest::Url;
use span_attributes::{
    StreamOutputCollector, chunk_span_properties, request_span_properties, response_span_properties,
};
pub use types::MessagesError;

use crate::{
    gateway::{
        error::GatewayError,
        formats::AnthropicMessagesFormat,
        traits::{ChatFormat, ProviderCapabilities},
        types::{
            anthropic::{
                AnthropicContent, AnthropicContentBlock, AnthropicMessage,
                AnthropicMessagesRequest, AnthropicMessagesResponse, AnthropicStreamEvent,
                AnthropicTool, DocumentSource, ImageSource, SystemBlock, SystemPrompt,
            },
            common::Usage,
        },
    },
    mcp::ResolvedTool,
    proxy::handlers::format_handler::{FormatHandlerAdapter, PendingToolCall, ToolCallOutcome},
};

fn anthropic_error_sse_event(message: String) -> SseEvent {
    SseEvent::default()
        .event("error")
        .data(anthropic_error_event_payload(message))
}

fn anthropic_error_event_payload(message: String) -> String {
    serde_json::json!({
        "type": "error",
        "error": {
            "type": "api_error",
            "message": message,
        }
    })
    .to_string()
}

fn serialize_stream_event(event: &AnthropicStreamEvent) -> SseEvent {
    let mut sse_event =
        SseEvent::default().data(AnthropicMessagesFormat::serialize_chunk_payload(event));

    if let Some(event_type) = AnthropicMessagesFormat::sse_event_type(event) {
        sse_event = sse_event.event(event_type);
    }

    sse_event
}

pub(crate) struct MessagesAdapter;

impl FormatHandlerAdapter for MessagesAdapter {
    type Format = AnthropicMessagesFormat;
    type Request = AnthropicMessagesRequest;
    type Response = AnthropicMessagesResponse;
    type StreamChunk = AnthropicStreamEvent;
    type Error = MessagesError;
    type Collector = StreamOutputCollector;

    fn span_name() -> &'static str {
        "llmrails.llm.messages"
    }

    fn missing_model_error() -> Self::Error {
        MessagesError::MissingModelInContext
    }

    fn set_model(request: &mut Self::Request, model: String) {
        request.model = model;
    }

    fn resolve_multimodal<'a>(
        request: &'a mut Self::Request,
        resolver: &'a mut crate::multimodal::FileResolver,
        files: &'a std::sync::Arc<dyn crate::files::FileStore>,
        fetcher: Option<&'a std::sync::Arc<crate::multimodal::ExternalFetcher>>,
        files_api_uploader: Option<&'a std::sync::Arc<crate::multimodal::GeminiFilesClient>>,
        files_api_cache: Option<&'a std::sync::Arc<crate::multimodal::GeminiFilesCache>>,
        provider_api_key: Option<&'a str>,
        principal_api_key_id: &'a str,
        needs_external_inline: bool,
        supports_files_api_fallback: bool,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(), crate::proxy::plugin::PluginRejection>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            for msg in request.messages.iter_mut() {
                let AnthropicContent::Blocks(blocks) = &mut msg.content else {
                    continue;
                };
                for block in blocks.iter_mut() {
                    match block {
                        AnthropicContentBlock::Image { source, .. } => {
                            let ImageSource::Url { url } = source else {
                                continue;
                            };
                            let scheme = crate::multimodal::parse_image_url_scheme(url)?;
                            let rewritten: Option<ImageSource> = match scheme {
                                crate::multimodal::ImageUrlScheme::File(id) => {
                                    match resolver
                                        .resolve_file(id, principal_api_key_id, files.as_ref())
                                        .await
                                    {
                                        Ok(blob) => {
                                            let mt = if blob.media_type.is_empty() {
                                                "application/octet-stream".to_string()
                                            } else {
                                                blob.media_type.clone()
                                            };
                                            use base64::Engine as _;
                                            Some(ImageSource::Base64 {
                                                media_type: mt,
                                                data: base64::engine::general_purpose::STANDARD
                                                    .encode(&blob.bytes),
                                            })
                                        }
                                        Err(crate::multimodal::MultimodalError::TooLarge {
                                            ..
                                        }) if supports_files_api_fallback => {
                                            // Anthropic Messages routed to
                                            // gemini-native bridges through
                                            // OpenAI ChatCompletion hub
                                            // shape; an ImageSource::Url
                                            // carrying our gemini-file:
                                            // scheme threads through that
                                            // bridge and the gemini-native
                                            // translator picks it up.
                                            let owned_id = id.to_string();
                                            let uri = resolver
                                                .upload_to_files_api(
                                                    &owned_id,
                                                    principal_api_key_id,
                                                    files.as_ref(),
                                                    files_api_uploader,
                                                    files_api_cache,
                                                    provider_api_key,
                                                )
                                                .await?;
                                            Some(ImageSource::Url { url: uri })
                                        }
                                        Err(e) => return Err(e.into()),
                                    }
                                }
                                crate::multimodal::ImageUrlScheme::Http(url_str)
                                    if needs_external_inline =>
                                {
                                    let owned = url_str.to_string();
                                    if supports_files_api_fallback {
                                        let outcome = resolver
                                            .fetch_external_with_oversize_fallback(
                                                &owned,
                                                fetcher,
                                                25 * 1024 * 1024,
                                                principal_api_key_id,
                                                files_api_uploader,
                                                files_api_cache,
                                                provider_api_key,
                                            )
                                            .await?;
                                        match outcome {
                                            crate::multimodal::resolver::HttpFetchOutcome::Inline {
                                                bytes,
                                                format,
                                            } => {
                                                use base64::Engine as _;
                                                Some(ImageSource::Base64 {
                                                    media_type: format!("image/{format}"),
                                                    data:
                                                        base64::engine::general_purpose::STANDARD
                                                            .encode(&bytes),
                                                })
                                            }
                                            crate::multimodal::resolver::HttpFetchOutcome::Uploaded(
                                                url,
                                            ) => Some(ImageSource::Url { url }),
                                        }
                                    } else {
                                        let (bytes, fmt) =
                                            resolver.fetch_external(&owned, fetcher).await?;
                                        use base64::Engine as _;
                                        Some(ImageSource::Base64 {
                                            media_type: format!("image/{fmt}"),
                                            data: base64::engine::general_purpose::STANDARD
                                                .encode(&bytes),
                                        })
                                    }
                                }
                                _ => None,
                            };
                            if let Some(new_source) = rewritten {
                                *source = new_source;
                            }
                        }
                        AnthropicContentBlock::Document { source, .. } => {
                            let DocumentSource::Url { url } = source else {
                                continue;
                            };
                            // Documents only resolve gateway-managed
                            // file: refs today. http(s):// document
                            // URLs are passed through (Anthropic fetches
                            // server-side); no Bedrock document support
                            // either. Phase 2c may extend this.
                            let crate::multimodal::ImageUrlScheme::File(id) =
                                crate::multimodal::parse_image_url_scheme(url)?
                            else {
                                continue;
                            };
                            let blob = resolver
                                .resolve_file(id, principal_api_key_id, files.as_ref())
                                .await?;
                            let media_type = if blob.media_type.is_empty() {
                                log::debug!(
                                    "document source for {id} has no detected media \
                                     type; falling back to application/octet-stream"
                                );
                                "application/octet-stream".to_string()
                            } else {
                                blob.media_type.clone()
                            };
                            use base64::Engine as _;
                            let encoded =
                                base64::engine::general_purpose::STANDARD.encode(&blob.bytes);
                            *source = DocumentSource::Base64 {
                                media_type,
                                data: encoded,
                            };
                        }
                        _ => {}
                    }
                }
            }
            Ok(())
        })
    }

    fn resolve_prompt_ref<'a>(
        request: &'a mut Self::Request,
        prompts: &'a crate::config::entities::prompts::PromptsStore,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        Option<crate::prompts::ResolvedPrompt>,
                        crate::proxy::plugin::PluginRejection,
                    >,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let Some(raw) = request.prompt.take() else {
                return Ok(None);
            };
            let prompt_ref: crate::prompts::PromptRef =
                serde_json::from_value(raw).map_err(|err| {
                    crate::proxy::plugin::PluginRejection::BadRequest(format!(
                        "invalid `prompt` field: {err}"
                    ))
                })?;
            let resolved = crate::prompts::resolve(prompts, &prompt_ref)
                .await
                .map_err(|err| {
                    crate::proxy::plugin::PluginRejection::BadRequest(err.to_string())
                })?;
            request.system = Some(match request.system.take() {
                None => SystemPrompt::Text(resolved.rendered.clone()),
                Some(SystemPrompt::Text(existing)) => {
                    SystemPrompt::Text(format!("{}\n\n{}", resolved.rendered, existing))
                }
                Some(SystemPrompt::Blocks(mut blocks)) => {
                    blocks.insert(
                        0,
                        SystemBlock {
                            r#type: "text".into(),
                            text: resolved.rendered.clone(),
                            cache_control: None,
                        },
                    );
                    SystemPrompt::Blocks(blocks)
                }
            });
            Ok(Some(resolved))
        })
    }

    fn is_streaming(request: &Self::Request) -> bool {
        request.stream.unwrap_or(false)
    }

    fn set_streaming(request: &mut Self::Request, streaming: bool) {
        request.stream = Some(streaming);
    }

    fn inject_mcp_tools(request: &mut Self::Request, tools: &[ResolvedTool]) {
        if tools.is_empty() {
            return;
        }
        let existing_names: std::collections::HashSet<String> = request
            .tools
            .as_deref()
            .map(|ts| ts.iter().map(|t| t.name.clone()).collect())
            .unwrap_or_default();
        let mut bag = request.tools.take().unwrap_or_default();
        for r in tools {
            if existing_names.contains(&r.tool.name) {
                continue;
            }
            // Anthropic requires input_schema as an object; fall back
            // to an empty schema when the MCP server didn't publish
            // one (rare but spec-legal).
            let input_schema = r
                .tool
                .input_schema
                .clone()
                .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));
            bag.push(AnthropicTool {
                name: r.tool.name.clone(),
                description: r.tool.description.clone(),
                input_schema,
            });
        }
        request.tools = Some(bag);
    }

    fn extract_and_record_tool_calls(
        request: &mut Self::Request,
        response: &Self::Response,
    ) -> Vec<PendingToolCall> {
        let tool_uses: Vec<PendingToolCall> = response
            .content
            .iter()
            .filter_map(|block| match block {
                AnthropicContentBlock::ToolUse {
                    id, name, input, ..
                } => Some(PendingToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: input.clone(),
                }),
                _ => None,
            })
            .collect();
        if tool_uses.is_empty() {
            return Vec::new();
        }
        // Append the assistant turn — full content (text + tool_use
        // blocks) — to the message history so the next upstream call
        // sees the conversation properly threaded.
        request.messages.push(AnthropicMessage {
            role: "assistant".to_string(),
            content: AnthropicContent::Blocks(response.content.clone()),
        });
        tool_uses
    }

    fn append_tool_results(request: &mut Self::Request, results: &[ToolCallOutcome]) {
        // Anthropic batches every tool_result block from a turn into a
        // single user message — one message per multi-tool turn, not
        // one per tool.
        let blocks: Vec<AnthropicContentBlock> = results
            .iter()
            .map(|r| AnthropicContentBlock::ToolResult {
                tool_use_id: r.call_id.clone(),
                content: Some(AnthropicContent::Text(r.content.clone())),
                is_error: if r.is_error { Some(true) } else { None },
                cache_control: None,
            })
            .collect();
        request.messages.push(AnthropicMessage {
            role: "user".to_string(),
            content: AnthropicContent::Blocks(blocks),
        });
    }

    fn canonical_text(request: &Self::Request) -> Option<String> {
        if request.tools.as_ref().is_some_and(|t| !t.is_empty()) {
            return None;
        }
        let mut buf = String::new();
        // System prompt comes first when present — it shapes the
        // conversation and should weigh toward similarity.
        match request.system.as_ref() {
            Some(SystemPrompt::Text(s)) => buf.push_str(s),
            Some(SystemPrompt::Blocks(blocks)) => {
                for b in blocks {
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(&b.text);
                }
            }
            None => {}
        }
        for msg in &request.messages {
            if msg.role != "user" {
                continue;
            }
            match &msg.content {
                AnthropicContent::Text(s) => {
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(s);
                }
                AnthropicContent::Blocks(blocks) => {
                    for block in blocks {
                        // Text blocks contribute; Image/Document/
                        // ToolUse/ToolResult are dropped — non-text
                        // content can't share an embedding model with
                        // the prose part.
                        if let AnthropicContentBlock::Text { text, .. } = block {
                            if !buf.is_empty() {
                                buf.push('\n');
                            }
                            buf.push_str(text);
                        }
                    }
                }
            }
        }
        if buf.is_empty() {
            None
        } else {
            Some(crate::cache::truncate_canonical(&buf))
        }
    }

    fn request_span_properties(
        request: &Self::Request,
        provider: &dyn ProviderCapabilities,
        base_url: Option<&Url>,
        policy: crate::proxy::utils::trace::policy::TelemetryPolicy,
    ) -> Vec<(String, String)> {
        request_span_properties(request, provider, base_url, policy)
    }

    fn response_span_properties(
        response: &Self::Response,
        usage: &Usage,
        policy: crate::proxy::utils::trace::policy::TelemetryPolicy,
    ) -> Vec<(String, String)> {
        response_span_properties(response, usage, policy)
    }

    fn apply_chunk_span_properties(span: &Span, chunk: &Self::StreamChunk, _is_first_item: bool) {
        span.add_properties(|| chunk_span_properties(chunk));
    }

    fn starts_output(chunk: &Self::StreamChunk) -> bool {
        matches!(chunk, AnthropicStreamEvent::ContentBlockStart { .. })
    }

    fn record_stream_item(collector: &mut Self::Collector, chunk: &Self::StreamChunk) {
        collector.record_event(chunk);
    }

    fn chunk_text(chunk: &Self::StreamChunk) -> Option<String> {
        // Anthropic streams emit content as `content_block_delta`
        // events carrying `ContentDelta::TextDelta { text }`.
        // `input_json_delta` (tool-call argument assembly) flows
        // through the post-stream eval path and is excluded so
        // the gating window only sees user-visible text.
        use crate::gateway::types::anthropic::ContentDelta;
        match chunk {
            AnthropicStreamEvent::ContentBlockDelta {
                delta: ContentDelta::TextDelta { text },
                ..
            } if !text.is_empty() => Some(text.clone()),
            _ => None,
        }
    }

    fn guardrail_intercept_event(reason: &str) -> Option<SseEvent> {
        // Anthropic's mid-stream error frame is `event: error\n
        // data: {"type": "error", "error": {...}}`. The existing
        // `anthropic_error_sse_event` helper renders that shape;
        // we just synthesise the guardrail-block message.
        Some(anthropic_error_sse_event(format!(
            "Guardrail blocked stream: {reason}"
        )))
    }

    fn output_message_span_properties(
        collector: &Self::Collector,
        policy: crate::proxy::utils::trace::policy::TelemetryPolicy,
    ) -> Vec<(String, String)> {
        if !policy.capture_prompts {
            return Vec::new();
        }
        collector.output_message_span_properties()
    }

    fn assembled_response_text(collector: &Self::Collector) -> Option<String> {
        collector.assembled_text()
    }

    fn serialize_stream_item(chunk: &Self::StreamChunk) -> SseEvent {
        serialize_stream_event(chunk)
    }

    fn stream_error_event(error: &GatewayError) -> Option<SseEvent> {
        Some(anthropic_error_sse_event(error.to_string()))
    }

    /// Replay a complete `AnthropicMessagesResponse` as the canonical
    /// `message_start` → `content_block_*` → `message_delta` →
    /// `message_stop` event sequence. Used by:
    ///   1. The MCP M3c downgrade path so streaming-MCP requests on
    ///      `/v1/messages` get native SSE instead of a JSON fallback.
    ///   2. Future response-cache replay for `/v1/messages` (parity
    ///      with chat-completions cache-replay).
    ///
    /// Each content block expands to start → single full-payload delta
    /// → stop so existing client parsers see "exactly one delta per
    /// block, then close" — equivalent to receiving the upstream's
    /// final assembled state in one shot.
    fn replay_cached_chunks(response_body: &serde_json::Value) -> Option<Vec<SseEvent>> {
        let response: AnthropicMessagesResponse =
            serde_json::from_value(response_body.clone()).ok()?;
        let events = build_messages_replay_events(&response);
        Some(events.iter().map(serialize_stream_event).collect())
    }
}

/// Pure event-list builder — same logic as `replay_cached_chunks` but
/// returns the typed events. Kept separate so the sequence shape is
/// testable without round-tripping through SseEvent. Visibility is
/// crate-local; outside callers should go through `replay_cached_chunks`.
fn build_messages_replay_events(response: &AnthropicMessagesResponse) -> Vec<AnthropicStreamEvent> {
    use crate::gateway::types::anthropic::{
        DeltaUsage, MessageDelta, MessageStartPayload, MessageStartUsage,
    };

    let mut events: Vec<AnthropicStreamEvent> = Vec::with_capacity(3 + response.content.len() * 3);

    let cache_creation = if response.usage.cache_creation_input_tokens > 0 {
        Some(response.usage.cache_creation_input_tokens)
    } else {
        None
    };
    let cache_read = if response.usage.cache_read_input_tokens > 0 {
        Some(response.usage.cache_read_input_tokens)
    } else {
        None
    };

    events.push(AnthropicStreamEvent::MessageStart {
        message: MessageStartPayload {
            id: response.id.clone(),
            r#type: response.r#type.clone(),
            role: response.role.clone(),
            model: response.model.clone(),
            usage: MessageStartUsage {
                input_tokens: Some(response.usage.input_tokens),
                output_tokens: Some(response.usage.output_tokens),
                cache_creation_input_tokens: cache_creation,
                cache_read_input_tokens: cache_read,
                cache_creation: response.usage.cache_creation.clone(),
            },
        },
    });

    for (idx, block) in response.content.iter().enumerate() {
        push_block_replay(&mut events, idx, block);
    }

    events.push(AnthropicStreamEvent::MessageDelta {
        delta: MessageDelta {
            stop_reason: response.stop_reason.clone(),
            stop_sequence: response.stop_sequence.clone(),
        },
        usage: DeltaUsage {
            output_tokens: Some(response.usage.output_tokens),
            input_tokens: Some(response.usage.input_tokens),
            cache_creation_input_tokens: cache_creation,
            cache_read_input_tokens: cache_read,
        },
    });
    events.push(AnthropicStreamEvent::MessageStop);

    events
}

/// Expand one content block into its start/delta/stop replay events.
/// Text and tool_use blocks emit a single delta carrying the full
/// payload; image blocks emit no delta (the block shell already holds
/// the source) — matches what callers see for upstream streams that
/// happen to ship an image in one shot.
fn push_block_replay(
    events: &mut Vec<AnthropicStreamEvent>,
    idx: usize,
    block: &AnthropicContentBlock,
) {
    use crate::gateway::types::anthropic::ContentDelta;

    match block {
        AnthropicContentBlock::Text {
            text,
            cache_control,
        } => {
            // Start with an empty text shell so the delta is the only
            // place text shows up — same shape upstreams use.
            events.push(AnthropicStreamEvent::ContentBlockStart {
                index: idx,
                content_block: AnthropicContentBlock::Text {
                    text: String::new(),
                    cache_control: cache_control.clone(),
                },
            });
            events.push(AnthropicStreamEvent::ContentBlockDelta {
                index: idx,
                delta: ContentDelta::TextDelta { text: text.clone() },
            });
            events.push(AnthropicStreamEvent::ContentBlockStop { index: idx });
        }
        AnthropicContentBlock::ToolUse {
            id,
            name,
            input,
            cache_control,
        } => {
            events.push(AnthropicStreamEvent::ContentBlockStart {
                index: idx,
                content_block: AnthropicContentBlock::ToolUse {
                    id: id.clone(),
                    name: name.clone(),
                    input: serde_json::Value::Object(Default::default()),
                    cache_control: cache_control.clone(),
                },
            });
            // input_json_delta carries the serialized args as a single
            // partial_json string. Clients reassemble by string-concat
            // across all deltas — one delta = the whole thing.
            if let Ok(partial_json) = serde_json::to_string(input) {
                events.push(AnthropicStreamEvent::ContentBlockDelta {
                    index: idx,
                    delta: ContentDelta::InputJsonDelta { partial_json },
                });
            }
            events.push(AnthropicStreamEvent::ContentBlockStop { index: idx });
        }
        // Image / tool_result blocks are never in an *assistant*
        // response in practice. Emit the block as-is via start/stop
        // so a future caller doesn't get silently dropped.
        other => {
            events.push(AnthropicStreamEvent::ContentBlockStart {
                index: idx,
                content_block: other.clone(),
            });
            events.push(AnthropicStreamEvent::ContentBlockStop { index: idx });
        }
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    use crate::gateway::types::anthropic::{AnthropicCacheCreation, AnthropicUsage, ContentDelta};

    fn base_response() -> AnthropicMessagesResponse {
        AnthropicMessagesResponse {
            id: "msg_1".into(),
            r#type: "message".into(),
            role: "assistant".into(),
            content: vec![],
            model: "claude-sonnet-4-6".into(),
            stop_reason: Some("end_turn".into()),
            stop_sequence: None,
            usage: AnthropicUsage {
                input_tokens: 7,
                output_tokens: 11,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                cache_creation: None,
            },
        }
    }

    #[test]
    fn replay_emits_canonical_sequence_for_text_only_response() {
        let mut resp = base_response();
        resp.content = vec![AnthropicContentBlock::Text {
            text: "hello world".into(),
            cache_control: None,
        }];
        let events = build_messages_replay_events(&resp);
        assert_eq!(events.len(), 6, "start + start/delta/stop + delta + stop");
        assert!(matches!(
            events[0],
            AnthropicStreamEvent::MessageStart { .. }
        ));
        assert!(matches!(
            events[1],
            AnthropicStreamEvent::ContentBlockStart { index: 0, .. }
        ));
        match &events[2] {
            AnthropicStreamEvent::ContentBlockDelta {
                index: 0,
                delta: ContentDelta::TextDelta { text },
            } => assert_eq!(text, "hello world"),
            other => panic!("expected text delta at 2, got {other:?}"),
        }
        assert!(matches!(
            events[3],
            AnthropicStreamEvent::ContentBlockStop { index: 0 }
        ));
        assert!(matches!(
            events[4],
            AnthropicStreamEvent::MessageDelta { .. }
        ));
        assert!(matches!(events[5], AnthropicStreamEvent::MessageStop));
    }

    #[test]
    fn replay_includes_message_delta_with_stop_reason() {
        let resp = base_response();
        let events = build_messages_replay_events(&resp);
        // Empty content → start, message_delta, stop.
        assert_eq!(events.len(), 3);
        match &events[1] {
            AnthropicStreamEvent::MessageDelta { delta, usage } => {
                assert_eq!(delta.stop_reason.as_deref(), Some("end_turn"));
                assert_eq!(usage.input_tokens, Some(7));
                assert_eq!(usage.output_tokens, Some(11));
            }
            other => panic!("expected message_delta at 1, got {other:?}"),
        }
    }

    #[test]
    fn replay_tool_use_block_emits_input_json_delta() {
        let mut resp = base_response();
        resp.content = vec![AnthropicContentBlock::ToolUse {
            id: "tu_1".into(),
            name: "get_weather".into(),
            input: serde_json::json!({"city": "SF"}),
            cache_control: None,
        }];
        let events = build_messages_replay_events(&resp);
        // start + (start, delta, stop) + delta + stop
        assert_eq!(events.len(), 6);
        // Shell carries the tool id+name but empty input.
        match &events[1] {
            AnthropicStreamEvent::ContentBlockStart {
                index: 0,
                content_block:
                    AnthropicContentBlock::ToolUse {
                        id, name, input, ..
                    },
            } => {
                assert_eq!(id, "tu_1");
                assert_eq!(name, "get_weather");
                assert_eq!(input, &serde_json::json!({}));
            }
            other => panic!("expected tool_use shell at 1, got {other:?}"),
        }
        // Delta carries the full input as a single partial_json string.
        match &events[2] {
            AnthropicStreamEvent::ContentBlockDelta {
                index: 0,
                delta: ContentDelta::InputJsonDelta { partial_json },
            } => {
                let parsed: serde_json::Value = serde_json::from_str(partial_json).unwrap();
                assert_eq!(parsed, serde_json::json!({"city": "SF"}));
            }
            other => panic!("expected input_json_delta at 2, got {other:?}"),
        }
    }

    #[test]
    fn replay_propagates_cache_token_counts() {
        let mut resp = base_response();
        resp.usage.cache_creation_input_tokens = 3;
        resp.usage.cache_read_input_tokens = 5;
        resp.usage.cache_creation = Some(AnthropicCacheCreation {
            ephemeral_5m_input_tokens: Some(3),
            ephemeral_1h_input_tokens: None,
        });
        let events = build_messages_replay_events(&resp);
        match &events[0] {
            AnthropicStreamEvent::MessageStart { message } => {
                assert_eq!(message.usage.cache_creation_input_tokens, Some(3));
                assert_eq!(message.usage.cache_read_input_tokens, Some(5));
                assert!(message.usage.cache_creation.is_some());
            }
            other => panic!("expected message_start at 0, got {other:?}"),
        }
    }

    #[test]
    fn replay_via_replay_cached_chunks_round_trip() {
        let resp = base_response();
        let body = serde_json::to_value(&resp).unwrap();
        let chunks = MessagesAdapter::replay_cached_chunks(&body).expect("Some");
        // 3 events (start + delta + stop) → 3 SSE chunks.
        assert_eq!(chunks.len(), 3);
    }
}

#[cfg(test)]
mod prompt_resolution_tests {
    //! Mirrors the chat-completions adapter coverage. Anthropic
    //! has a separate `system` top-level field, so the splice
    //! semantics differ slightly from chat — the resolved
    //! template populates `system` (or prepends when the caller
    //! already provided one).

    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::*;
    use crate::config::entities::prompts::PromptsStore;
    use crate::config::{ConfigEvent, ConfigEventReceiver, ConfigProvider, GetEntry, PutEntry};
    use crate::proxy::plugin::PluginRejection;

    struct InMemoryProvider {
        data: Vec<(String, Vec<u8>)>,
        watch_rx: Mutex<Option<ConfigEventReceiver>>,
    }

    impl InMemoryProvider {
        fn with_prompts(prompts: &[serde_json::Value]) -> Arc<Self> {
            let (_tx, rx) = mpsc::channel::<ConfigEvent>(8);
            let data = prompts
                .iter()
                .map(|p| {
                    let key = format!("/prompts/{}", p["name"].as_str().expect("fixture has name"));
                    (key, serde_json::to_vec(p).expect("fixture serialises"))
                })
                .collect();
            Arc::new(Self {
                data,
                watch_rx: Mutex::new(Some(rx)),
            })
        }
    }

    #[async_trait]
    impl ConfigProvider for InMemoryProvider {
        async fn get_all_raw(
            &self,
            _prefix: Option<&str>,
        ) -> Result<Vec<GetEntry<Vec<u8>>>, String> {
            Ok(self
                .data
                .iter()
                .enumerate()
                .map(|(i, (k, v))| GetEntry {
                    key: k.clone(),
                    value: v.clone(),
                    create_revision: i as i64 + 1,
                    mod_revision: i as i64 + 1,
                })
                .collect())
        }
        async fn get_raw(&self, _: &str) -> Result<Option<GetEntry<Vec<u8>>>, String> {
            Ok(None)
        }
        async fn put_raw(&self, _: &str, _: Vec<u8>) -> Result<PutEntry<Vec<u8>>, String> {
            Ok(PutEntry::Created)
        }
        async fn delete(&self, _: &str) -> Result<i64, String> {
            Ok(0)
        }
        async fn watch(&self, _: Option<&str>) -> anyhow::Result<ConfigEventReceiver> {
            Ok(self.watch_rx.lock().unwrap().take().expect("watch once"))
        }
        async fn shutdown(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    async fn store_with(value: serde_json::Value) -> PromptsStore {
        let provider = InMemoryProvider::with_prompts(&[value]);
        PromptsStore::new(provider).await
    }

    fn empty_request() -> AnthropicMessagesRequest {
        AnthropicMessagesRequest {
            model: "claude-3-5-sonnet".into(),
            messages: Vec::new(),
            max_tokens: 1024,
            cache_control: None,
            system: None,
            temperature: None,
            top_p: None,
            top_k: None,
            stop_sequences: None,
            stream: None,
            metadata: None,
            tools: None,
            tool_choice: None,
            prompt: None,
        }
    }

    #[tokio::test]
    async fn populates_system_when_caller_omitted_it() {
        let store = store_with(json!({
            "name": "be-precise",
            "body": "Be precise and quote sources.",
            "version": 1
        }))
        .await;
        let mut req = empty_request();
        req.prompt = Some(json!("be-precise"));

        let resolved = MessagesAdapter::resolve_prompt_ref(&mut req, &store)
            .await
            .unwrap();
        assert!(resolved.is_some());
        assert!(
            matches!(req.system, Some(SystemPrompt::Text(ref s)) if s == "Be precise and quote sources.")
        );
        // Gateway-only field stripped before forwarding to Anthropic.
        assert!(req.prompt.is_none());
    }

    #[tokio::test]
    async fn prepends_resolved_prompt_to_existing_text_system() {
        let store = store_with(json!({
            "name": "be-precise",
            "body": "Be precise.",
            "version": 1
        }))
        .await;
        let mut req = empty_request();
        req.system = Some(SystemPrompt::Text("Caller-supplied instructions.".into()));
        req.prompt = Some(json!("be-precise"));

        MessagesAdapter::resolve_prompt_ref(&mut req, &store)
            .await
            .unwrap();
        let Some(SystemPrompt::Text(combined)) = req.system else {
            panic!("expected Text variant");
        };
        // Resolved template goes FIRST (model attends to leading
        // system text more), then a blank-line separator, then the
        // caller's own instructions.
        assert_eq!(combined, "Be precise.\n\nCaller-supplied instructions.");
    }

    #[tokio::test]
    async fn prepends_block_into_existing_blocks_system() {
        let store = store_with(json!({
            "name": "be-precise",
            "body": "Be precise.",
            "version": 1
        }))
        .await;
        let mut req = empty_request();
        req.system = Some(SystemPrompt::Blocks(vec![SystemBlock {
            r#type: "text".into(),
            text: "Original block".into(),
            cache_control: None,
        }]));
        req.prompt = Some(json!("be-precise"));

        MessagesAdapter::resolve_prompt_ref(&mut req, &store)
            .await
            .unwrap();
        let Some(SystemPrompt::Blocks(blocks)) = req.system else {
            panic!("expected Blocks variant");
        };
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text, "Be precise.");
        assert_eq!(blocks[1].text, "Original block");
    }

    #[tokio::test]
    async fn missing_required_variable_returns_bad_request() {
        let store = store_with(json!({
            "name": "p",
            "body": "Hi {{name}}",
            "variables": [{ "name": "name", "required": true }]
        }))
        .await;
        let mut req = empty_request();
        req.prompt = Some(json!("p"));

        let err = MessagesAdapter::resolve_prompt_ref(&mut req, &store)
            .await
            .unwrap_err();
        assert!(matches!(err, PluginRejection::BadRequest(_)));
    }

    #[tokio::test]
    async fn no_prompt_field_is_a_noop() {
        let store = store_with(json!({ "name": "x", "body": "hi" })).await;
        let mut req = empty_request();
        let resolved = MessagesAdapter::resolve_prompt_ref(&mut req, &store)
            .await
            .unwrap();
        assert!(resolved.is_none());
        assert!(req.system.is_none());
    }
}

#[cfg(test)]
mod multimodal_resolution_tests {
    //! Phase 1b coverage for the Anthropic Messages adapter's
    //! `resolve_multimodal` override. Walks `messages[].content`
    //! blocks; for Image / Document blocks with `Url { url: "file:..." }`
    //! sources, swaps in `Base64` sources containing the resolved bytes.
    use std::sync::Arc;

    use base64::Engine as _;
    use bytes::Bytes;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::config::entities::routes::RouteMultimodal;
    use crate::files::{FileStore, LocalFileStore};
    use crate::multimodal::{FileResolver, MultimodalError};
    use crate::proxy::plugin::PluginRejection;

    async fn upload(
        store: &dyn FileStore,
        filename: &str,
        bytes: &[u8],
        api_key_id: Option<&str>,
    ) -> String {
        store
            .put(
                filename.to_string(),
                "vision".to_string(),
                Bytes::copy_from_slice(bytes),
                api_key_id.map(String::from),
            )
            .await
            .unwrap()
            .id
    }

    fn policy_with_ceiling(bytes: u64) -> RouteMultimodal {
        RouteMultimodal {
            enabled: true,
            max_inline_bytes_per_request: bytes,
            allow_external_urls: true,
            allow_file_refs: true,
        }
    }

    fn empty_request() -> AnthropicMessagesRequest {
        AnthropicMessagesRequest {
            model: "claude-3-5-sonnet".into(),
            messages: Vec::new(),
            max_tokens: 1024,
            cache_control: None,
            system: None,
            temperature: None,
            top_p: None,
            top_k: None,
            stop_sequences: None,
            stream: None,
            metadata: None,
            tools: None,
            tool_choice: None,
            prompt: None,
        }
    }

    fn image_request_with_url(url: &str) -> AnthropicMessagesRequest {
        let mut req = empty_request();
        req.messages.push(AnthropicMessage {
            role: "user".into(),
            content: AnthropicContent::Blocks(vec![AnthropicContentBlock::Image {
                source: ImageSource::Url { url: url.into() },
                cache_control: None,
            }]),
        });
        req
    }

    fn document_request_with_url(url: &str) -> AnthropicMessagesRequest {
        let mut req = empty_request();
        req.messages.push(AnthropicMessage {
            role: "user".into(),
            content: AnthropicContent::Blocks(vec![AnthropicContentBlock::Document {
                source: DocumentSource::Url { url: url.into() },
                cache_control: None,
            }]),
        });
        req
    }

    fn extract_image_source(req: &AnthropicMessagesRequest) -> &ImageSource {
        match &req.messages[0].content {
            AnthropicContent::Blocks(blocks) => match &blocks[0] {
                AnthropicContentBlock::Image { source, .. } => source,
                other => panic!("expected Image, got {other:?}"),
            },
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    fn extract_document_source(req: &AnthropicMessagesRequest) -> &DocumentSource {
        match &req.messages[0].content {
            AnthropicContent::Blocks(blocks) => match &blocks[0] {
                AnthropicContentBlock::Document { source, .. } => source,
                other => panic!("expected Document, got {other:?}"),
            },
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn file_url_inlined_to_base64_source() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "cat.png", b"\x89PNG bytes", Some("key-1")).await;

        let mut req = image_request_with_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            None,
            None,
            None,
            "key-1",
            false,
            false,
        )
        .await
        .unwrap();

        let expected = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG bytes");
        match extract_image_source(&req) {
            ImageSource::Base64 { media_type, data } => {
                assert_eq!(media_type, "image/png");
                assert_eq!(data, &expected);
            }
            other => panic!("expected Base64 source, got {other:?}"),
        }
        assert_eq!(resolver.inlined_bytes(), 10);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cross_key_resolves_to_403_via_forbidden() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "secret.pdf", b"%PDF", Some("key-owner")).await;
        let mut req = image_request_with_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        let err = MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            None,
            None,
            None,
            "key-attacker",
            false,
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            PluginRejection::Multimodal(MultimodalError::Forbidden(_))
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn over_ceiling_resolves_to_413_via_too_large() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "big.png", b"0123456789", Some("key-1")).await;
        let mut req = image_request_with_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(8));
        let err = MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            None,
            None,
            None,
            "key-1",
            false,
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            PluginRejection::Multimodal(MultimodalError::TooLarge { .. })
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_id_resolves_to_404_via_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let mut req = image_request_with_url("file:file-does-not-exist");
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        let err = MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            None,
            None,
            None,
            "key-1",
            false,
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            PluginRejection::Multimodal(MultimodalError::NotFound(_))
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_url_preserved_verbatim_including_query_string() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let signed = "https://bucket.s3.example.com/key.png?X-Signature=xyz&Expires=1700000000";
        let mut req = image_request_with_url(signed);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            None,
            None,
            None,
            "key-1",
            false,
            false,
        )
        .await
        .unwrap();
        match extract_image_source(&req) {
            ImageSource::Url { url } => assert_eq!(url, signed),
            other => panic!("Url source must round-trip untouched, got {other:?}"),
        }
        assert_eq!(resolver.inlined_bytes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn base64_source_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let mut req = empty_request();
        req.messages.push(AnthropicMessage {
            role: "user".into(),
            content: AnthropicContent::Blocks(vec![AnthropicContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "iVBORw0KGgo=".into(),
                },
                cache_control: None,
            }]),
        });
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            None,
            None,
            None,
            "key-1",
            false,
            false,
        )
        .await
        .unwrap();
        match extract_image_source(&req) {
            ImageSource::Base64 { media_type, data } => {
                assert_eq!(media_type, "image/png");
                assert_eq!(data, "iVBORw0KGgo=");
            }
            other => panic!("Base64 source must round-trip untouched, got {other:?}"),
        }
        assert_eq!(resolver.inlined_bytes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn document_block_with_file_url_inlines() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "report.pdf", b"%PDF-1.4", Some("key-1")).await;
        let mut req = document_request_with_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            None,
            None,
            None,
            "key-1",
            false,
            false,
        )
        .await
        .unwrap();
        match extract_document_source(&req) {
            DocumentSource::Base64 { media_type, data } => {
                assert_eq!(media_type, "application/pdf");
                assert_eq!(
                    data,
                    &base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4")
                );
            }
            other => panic!("expected Base64, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn document_inline_falls_back_to_octet_stream() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        // No extension → media_type_from_file_object() returns empty,
        // adapter falls back to application/octet-stream.
        let id = upload(store.as_ref(), "unlabelled", b"opaque", Some("key-1")).await;
        let mut req = document_request_with_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            None,
            None,
            None,
            "key-1",
            false,
            false,
        )
        .await
        .unwrap();
        match extract_document_source(&req) {
            DocumentSource::Base64 { media_type, .. } => {
                assert_eq!(media_type, "application/octet-stream");
            }
            other => panic!("expected Base64, got {other:?}"),
        }
    }

    // ── Phase 2b: http(s):// external-URL inline tests ──

    fn png_fixture() -> bytes::Bytes {
        bytes::Bytes::from_static(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRtrailing")
    }

    async fn spawn_image_mock() -> (String, tokio::task::JoinHandle<()>) {
        use axum::{Router, routing::get};
        let router = Router::new().route(
            "/cat.png",
            get(|| async { (axum::http::StatusCode::OK, png_fixture()) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let h = tokio::spawn(async move {
            axum::serve(listener, router.into_make_service())
                .await
                .unwrap();
        });
        (base, h)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn external_url_inlined_when_provider_needs_it() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let (base, _h) = spawn_image_mock().await;
        let url = format!("{base}/cat.png");
        let mut req = image_request_with_url(&url);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        let fetcher = Arc::new(crate::multimodal::ExternalFetcher::for_tests(1024 * 1024).unwrap());
        MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            Some(&fetcher),
            None,
            None,
            None,
            "key-1",
            true,
            false,
        )
        .await
        .unwrap();
        let expected = base64::engine::general_purpose::STANDARD.encode(png_fixture());
        match extract_image_source(&req) {
            ImageSource::Base64 { media_type, data } => {
                assert_eq!(media_type, "image/png");
                assert_eq!(data, &expected);
            }
            other => panic!("expected Base64, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn external_url_untouched_when_provider_doesnt_need_it() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let signed = "https://bucket.s3.example.com/key.png?X-Signature=xyz&Expires=1700000000";
        let mut req = image_request_with_url(signed);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        let fetcher = Arc::new(crate::multimodal::ExternalFetcher::for_tests(1024 * 1024).unwrap());
        MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            Some(&fetcher),
            None,
            None,
            None,
            "key-1",
            false,
            false,
        )
        .await
        .unwrap();
        match extract_image_source(&req) {
            ImageSource::Url { url } => assert_eq!(url, signed),
            other => panic!("Url source must round-trip untouched, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn external_fetch_to_private_address_resolves_to_400_via_external_url_blocked() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let mut req = image_request_with_url("http://169.254.169.254/latest/meta-data/");
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        let fetcher = Arc::new(crate::multimodal::ExternalFetcher::new(1024 * 1024).unwrap());
        let err = MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            Some(&fetcher),
            None,
            None,
            None,
            "key-1",
            true,
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            PluginRejection::Multimodal(MultimodalError::ExternalUrlBlocked(_))
        ));
    }

    // ── Phase 3d: adapter-level Files API fallback integration ──

    #[derive(Default)]
    struct MockState {
        call_count: usize,
    }

    async fn spawn_files_api_mock(
        file_uri: &'static str,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<MockState>>,
        tokio::task::JoinHandle<()>,
    ) {
        use axum::{Router, response::Response, routing::post};
        let state = std::sync::Arc::new(std::sync::Mutex::new(MockState::default()));
        let state_for_handler = state.clone();
        let router = Router::new().route(
            "/upload/v1beta/files",
            post(move || {
                let state = state_for_handler.clone();
                async move {
                    state.lock().unwrap().call_count += 1;
                    Response::builder()
                        .status(axum::http::StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(
                            serde_json::json!({
                                "file": {
                                    "uri": file_uri,
                                    "mimeType": "image/png"
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}/upload/v1beta/files");
        let h = tokio::spawn(async move {
            axum::serve(listener, router.into_make_service())
                .await
                .unwrap();
        });
        (base, state, h)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oversized_file_uploads_to_gemini_files_and_emits_url_source() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(
            store.as_ref(),
            "big.png",
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR padding...",
            Some("key-1"),
        )
        .await;
        let (upload_url, mock_state, _h) =
            spawn_files_api_mock("https://generativelanguage.googleapis.com/v1beta/files/abc")
                .await;
        let uploader =
            Arc::new(crate::multimodal::GeminiFilesClient::with_upload_url(upload_url).unwrap());
        let cache = Arc::new(crate::multimodal::GeminiFilesCache::new());
        let mut req = image_request_with_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(10));
        MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            Some(&uploader),
            Some(&cache),
            Some("gemini-api-key"),
            "key-1",
            false,
            true,
        )
        .await
        .unwrap();
        // Messages adapter writes the gemini-file: URL into a Url
        // source (the bridge to ChatCompletion hub format passes it
        // through to the gemini-native translator).
        match extract_image_source(&req) {
            ImageSource::Url { url } => {
                assert_eq!(
                    url,
                    "gemini-file:image/png;https://generativelanguage.googleapis.com/v1beta/files/abc"
                );
            }
            other => panic!("expected Url source after upload, got {other:?}"),
        }
        assert_eq!(mock_state.lock().unwrap().call_count, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oversized_file_without_files_api_fallback_errors_too_large() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(
            store.as_ref(),
            "big.png",
            b"\x89PNG plenty of bytes here",
            Some("key-1"),
        )
        .await;
        let mut req = image_request_with_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(8));
        let err = MessagesAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            None,
            None,
            None,
            "key-1",
            false,
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            PluginRejection::Multimodal(MultimodalError::TooLarge { .. })
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cached_upload_skipped_on_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(
            store.as_ref(),
            "big.png",
            b"\x89PNG repeat-me-bytes",
            Some("key-1"),
        )
        .await;
        let (upload_url, mock_state, _h) =
            spawn_files_api_mock("https://generativelanguage.googleapis.com/v1beta/files/xyz")
                .await;
        let uploader =
            Arc::new(crate::multimodal::GeminiFilesClient::with_upload_url(upload_url).unwrap());
        let cache = Arc::new(crate::multimodal::GeminiFilesCache::new());

        for _ in 0..2 {
            let mut req = image_request_with_url(&format!("file:{id}"));
            let mut resolver = FileResolver::new(policy_with_ceiling(4));
            MessagesAdapter::resolve_multimodal(
                &mut req,
                &mut resolver,
                &store,
                None,
                Some(&uploader),
                Some(&cache),
                Some("gemini-api-key"),
                "key-1",
                false,
                true,
            )
            .await
            .unwrap();
        }
        assert_eq!(mock_state.lock().unwrap().call_count, 1);
    }
}

#[cfg(test)]
mod streaming_gating_tests {
    //! 3.B.3 Phase 2C coverage for the Anthropic Messages adapter
    //! overrides. The dispatch-loop integration is shared with
    //! chat completions (lives in format_handler) so we only need
    //! to confirm chunk_text picks the right variants and the
    //! intercept event uses the `event: error` Anthropic shape.

    use super::*;
    use crate::gateway::types::anthropic::{
        AnthropicStreamEvent, ContentDelta, DeltaUsage, MessageDelta,
    };
    use crate::proxy::handlers::format_handler::FormatHandlerAdapter;

    #[test]
    fn chunk_text_extracts_text_delta() {
        let chunk = AnthropicStreamEvent::ContentBlockDelta {
            index: 0,
            delta: ContentDelta::TextDelta {
                text: "hello world".into(),
            },
        };
        assert_eq!(
            MessagesAdapter::chunk_text(&chunk).as_deref(),
            Some("hello world")
        );
    }

    #[test]
    fn chunk_text_skips_input_json_delta() {
        // Tool-call argument assembly flows through a separate
        // eval path; mid-stream gating should not see it (would
        // double-count tool I/O which the post-stream eval also
        // covers).
        let chunk = AnthropicStreamEvent::ContentBlockDelta {
            index: 0,
            delta: ContentDelta::InputJsonDelta {
                partial_json: "{\"city\":".into(),
            },
        };
        assert!(MessagesAdapter::chunk_text(&chunk).is_none());
    }

    #[test]
    fn chunk_text_skips_control_frames() {
        // MessageDelta, content_block_start, ping etc. are not
        // text-bearing. The dispatch loop must skip them.
        let chunk = AnthropicStreamEvent::MessageDelta {
            delta: MessageDelta {
                stop_reason: Some("end_turn".into()),
                stop_sequence: None,
            },
            usage: DeltaUsage::default(),
        };
        assert!(MessagesAdapter::chunk_text(&chunk).is_none());
    }

    #[test]
    fn chunk_text_skips_empty_text_delta() {
        let chunk = AnthropicStreamEvent::ContentBlockDelta {
            index: 0,
            delta: ContentDelta::TextDelta { text: "".into() },
        };
        assert!(MessagesAdapter::chunk_text(&chunk).is_none());
    }

    #[test]
    fn guardrail_intercept_event_uses_anthropic_error_shape() {
        let event = MessagesAdapter::guardrail_intercept_event("topic blocked")
            .expect("messages adapter emits an intercept event");
        // SseEvent debug representation includes both the `event:`
        // type and the JSON payload — assert both fragments.
        let s = format!("{event:?}");
        assert!(s.contains("error"));
        assert!(s.contains("topic blocked"));
        assert!(s.contains("api_error"));
    }
}

#[cfg(test)]
mod canonical_text_tests {
    use llmrails_core::types::anthropic::AnthropicMessagesRequest;
    use serde_json::json;

    use super::*;
    use crate::proxy::handlers::format_handler::FormatHandlerAdapter;

    fn req_from(value: serde_json::Value) -> AnthropicMessagesRequest {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn includes_system_prompt_then_user_text() {
        let r = req_from(json!({
            "model": "claude-3-5-sonnet-latest",
            "max_tokens": 100,
            "system": "You are helpful.",
            "messages": [
                {"role": "user", "content": "What is the capital of France?"}
            ]
        }));
        let txt = MessagesAdapter::canonical_text(&r).unwrap();
        assert!(txt.contains("You are helpful."));
        assert!(txt.contains("What is the capital of France?"));
        // System should come first, exercising the system-weights-
        // first ordering that affects similarity scoring.
        assert!(txt.starts_with("You are helpful."));
    }

    #[test]
    fn system_blocks_concatenated() {
        let r = req_from(json!({
            "model": "claude-3-5-sonnet-latest",
            "max_tokens": 100,
            "system": [
                {"type": "text", "text": "Block A."},
                {"type": "text", "text": "Block B."}
            ],
            "messages": [{"role": "user", "content": "Q"}]
        }));
        let txt = MessagesAdapter::canonical_text(&r).unwrap();
        assert!(txt.contains("Block A."));
        assert!(txt.contains("Block B."));
        assert!(txt.contains("Q"));
    }

    #[test]
    fn blocks_extract_text_drops_image_and_tool_use() {
        let r = req_from(json!({
            "model": "claude-3-5-sonnet-latest",
            "max_tokens": 100,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "describe"},
                    {"type": "image", "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": "iVBOR..."
                    }}
                ]
            }]
        }));
        let txt = MessagesAdapter::canonical_text(&r).unwrap();
        assert_eq!(txt, "describe");
    }

    #[test]
    fn skips_assistant_role_messages() {
        let r = req_from(json!({
            "model": "claude-3-5-sonnet-latest",
            "max_tokens": 100,
            "messages": [
                {"role": "user", "content": "U"},
                {"role": "assistant", "content": "A"}
            ]
        }));
        let txt = MessagesAdapter::canonical_text(&r).unwrap();
        assert!(txt.contains("U"));
        assert!(!txt.contains('A'));
    }

    #[test]
    fn skips_semantic_when_tools_present() {
        let r = req_from(json!({
            "model": "claude-3-5-sonnet-latest",
            "max_tokens": 100,
            "messages": [{"role": "user", "content": "go"}],
            "tools": [{
                "name": "get_weather",
                "description": "Get weather",
                "input_schema": {"type": "object"}
            }]
        }));
        assert!(MessagesAdapter::canonical_text(&r).is_none());
    }
}
