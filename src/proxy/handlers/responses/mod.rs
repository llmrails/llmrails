mod span_attributes;
mod types;

use axum::response::sse::Event as SseEvent;
use fastrace::Span;
use reqwest::Url;
use span_attributes::{
    StreamOutputCollector, chunk_span_properties, event_starts_output, request_span_properties,
    response_span_properties,
};
pub use types::ResponsesError;

use crate::{
    gateway::{
        error::GatewayError,
        formats::ResponsesApiFormat,
        traits::{ChatFormat, ProviderCapabilities},
        types::{
            common::Usage,
            openai::responses::{
                ResponsesApiRequest, ResponsesApiResponse, ResponsesApiStreamEvent,
                ResponsesContent, ResponsesContentPart, ResponsesInput, ResponsesInputItem,
                ResponsesOutputContent, ResponsesOutputItem, ResponsesTool,
            },
        },
    },
    mcp::ResolvedTool,
    proxy::handlers::format_handler::{FormatHandlerAdapter, PendingToolCall, ToolCallOutcome},
};

fn serialize_stream_event(event: &ResponsesApiStreamEvent) -> SseEvent {
    let mut sse_event =
        SseEvent::default().data(ResponsesApiFormat::serialize_chunk_payload(event));

    if let Some(event_type) = ResponsesApiFormat::sse_event_type(event) {
        sse_event = sse_event.event(event_type);
    }

    sse_event
}

pub(crate) struct ResponsesAdapter;

impl FormatHandlerAdapter for ResponsesAdapter {
    type Format = ResponsesApiFormat;
    type Request = ResponsesApiRequest;
    type Response = ResponsesApiResponse;
    type StreamChunk = ResponsesApiStreamEvent;
    type Error = ResponsesError;
    type Collector = StreamOutputCollector;

    fn span_name() -> &'static str {
        "llmrails.llm.responses"
    }

    fn missing_model_error() -> Self::Error {
        ResponsesError::MissingModelInContext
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
            let ResponsesInput::Items(items) = &mut request.input else {
                return Ok(());
            };
            for item in items.iter_mut() {
                let ResponsesInputItem::Message { content, .. } = item else {
                    continue;
                };
                let ResponsesContent::Parts(parts) = content else {
                    continue;
                };
                for part in parts.iter_mut() {
                    let ResponsesContentPart::InputImage {
                        image_url, file_id, ..
                    } = part
                    else {
                        continue;
                    };
                    // file_id (OpenAI-native) wins when both fields
                    // are populated. Resolve directly against the
                    // FileStore; fall back to Files API when
                    // oversized + provider supports it.
                    if let Some(id) = file_id.clone() {
                        let rewritten = match resolver
                            .resolve_file(&id, principal_api_key_id, files.as_ref())
                            .await
                        {
                            Ok(blob) => {
                                let media_type = if blob.media_type.is_empty() {
                                    "application/octet-stream"
                                } else {
                                    blob.media_type.as_str()
                                };
                                use base64::Engine as _;
                                let encoded =
                                    base64::engine::general_purpose::STANDARD.encode(&blob.bytes);
                                format!("data:{media_type};base64,{encoded}")
                            }
                            Err(crate::multimodal::MultimodalError::TooLarge { .. })
                                if supports_files_api_fallback =>
                            {
                                resolver
                                    .upload_to_files_api(
                                        &id,
                                        principal_api_key_id,
                                        files.as_ref(),
                                        files_api_uploader,
                                        files_api_cache,
                                        provider_api_key,
                                    )
                                    .await?
                            }
                            Err(e) => return Err(e.into()),
                        };
                        *image_url = Some(rewritten);
                        *file_id = None;
                        continue;
                    }
                    let Some(url) = image_url.as_mut() else {
                        continue;
                    };
                    let scheme = crate::multimodal::parse_image_url_scheme(url)?;
                    let rewritten: Option<String> = match scheme {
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
                                    Some(format!(
                                        "data:{mt};base64,{}",
                                        base64::engine::general_purpose::STANDARD
                                            .encode(&blob.bytes)
                                    ))
                                }
                                Err(crate::multimodal::MultimodalError::TooLarge { .. })
                                    if supports_files_api_fallback =>
                                {
                                    let owned_id = id.to_string();
                                    Some(
                                        resolver
                                            .upload_to_files_api(
                                                &owned_id,
                                                principal_api_key_id,
                                                files.as_ref(),
                                                files_api_uploader,
                                                files_api_cache,
                                                provider_api_key,
                                            )
                                            .await?,
                                    )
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
                                        Some(format!(
                                            "data:image/{format};base64,{}",
                                            base64::engine::general_purpose::STANDARD
                                                .encode(&bytes)
                                        ))
                                    }
                                    crate::multimodal::resolver::HttpFetchOutcome::Uploaded(
                                        url,
                                    ) => Some(url),
                                }
                            } else {
                                let (bytes, fmt) = resolver.fetch_external(&owned, fetcher).await?;
                                use base64::Engine as _;
                                Some(format!(
                                    "data:image/{fmt};base64,{}",
                                    base64::engine::general_purpose::STANDARD.encode(&bytes)
                                ))
                            }
                        }
                        _ => None,
                    };
                    if let Some(url_str) = rewritten {
                        *url = url_str;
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
            let Some(raw) = request.llmrails_prompt.take() else {
                return Ok(None);
            };
            let prompt_ref: crate::prompts::PromptRef =
                serde_json::from_value(raw).map_err(|err| {
                    crate::proxy::plugin::PluginRejection::BadRequest(format!(
                        "invalid `llmrails_prompt` field: {err}"
                    ))
                })?;
            let resolved = crate::prompts::resolve(prompts, &prompt_ref)
                .await
                .map_err(|err| {
                    crate::proxy::plugin::PluginRejection::BadRequest(err.to_string())
                })?;
            request.instructions = Some(match request.instructions.take() {
                None => resolved.rendered.clone(),
                Some(existing) => format!("{}\n\n{}", resolved.rendered, existing),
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
            .map(|ts| {
                ts.iter()
                    .filter_map(|t| match t {
                        ResponsesTool::Function { name, .. } => Some(name.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut bag = request.tools.take().unwrap_or_default();
        for r in tools {
            if existing_names.contains(&r.tool.name) {
                continue;
            }
            bag.push(ResponsesTool::Function {
                name: r.tool.name.clone(),
                description: r.tool.description.clone(),
                parameters: r.tool.input_schema.clone(),
                strict: None,
            });
        }
        request.tools = Some(bag);
    }

    fn extract_and_record_tool_calls(
        request: &mut Self::Request,
        response: &Self::Response,
    ) -> Vec<PendingToolCall> {
        let pending: Vec<PendingToolCall> = response
            .output
            .iter()
            .filter_map(|item| match item {
                ResponsesOutputItem::FunctionCall {
                    call_id,
                    name,
                    arguments,
                    ..
                } => {
                    let args = serde_json::from_str::<serde_json::Value>(arguments)
                        .unwrap_or(serde_json::Value::Object(Default::default()));
                    Some(PendingToolCall {
                        id: call_id.clone(),
                        name: name.clone(),
                        arguments: args,
                    })
                }
                _ => None,
            })
            .collect();
        if pending.is_empty() {
            return Vec::new();
        }
        // The Responses API tracks turns as a flat list of input
        // items. Promote the existing input to Items form so the next
        // turn can append the function_call_output rows. A plain-text
        // input becomes a single user message.
        let placeholder = ResponsesInput::Text(String::new());
        let current = std::mem::replace(&mut request.input, placeholder);
        let items = match current {
            ResponsesInput::Items(v) => v,
            ResponsesInput::Text(t) if t.is_empty() => Vec::new(),
            ResponsesInput::Text(t) => vec![ResponsesInputItem::Message {
                role: "user".to_string(),
                content: crate::gateway::types::openai::responses::ResponsesContent::Text(t),
            }],
        };
        request.input = ResponsesInput::Items(items);
        pending
    }

    fn append_tool_results(request: &mut Self::Request, results: &[ToolCallOutcome]) {
        // After extract_and_record_tool_calls runs, input is always
        // Items. Push the function_call_output rows in.
        let placeholder = ResponsesInput::Text(String::new());
        let current = std::mem::replace(&mut request.input, placeholder);
        let mut items = match current {
            ResponsesInput::Items(v) => v,
            ResponsesInput::Text(t) if t.is_empty() => Vec::new(),
            ResponsesInput::Text(t) => vec![ResponsesInputItem::Message {
                role: "user".to_string(),
                content: crate::gateway::types::openai::responses::ResponsesContent::Text(t),
            }],
        };
        for r in results {
            let body = if r.is_error {
                format!("[tool error] {}", r.content)
            } else {
                r.content.clone()
            };
            items.push(ResponsesInputItem::FunctionCallOutput {
                call_id: r.call_id.clone(),
                output: body,
            });
        }
        request.input = ResponsesInput::Items(items);
    }

    fn canonical_text(request: &Self::Request) -> Option<String> {
        if request.tools.as_ref().is_some_and(|t| !t.is_empty()) {
            return None;
        }
        let mut buf = String::new();
        // `instructions` is the equivalent of a system message on
        // this surface — weight it like the messages adapter does.
        if let Some(s) = request.instructions.as_ref() {
            buf.push_str(s);
        }
        match &request.input {
            llmrails_core::types::openai::responses::ResponsesInput::Text(s) => {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(s);
            }
            llmrails_core::types::openai::responses::ResponsesInput::Items(items) => {
                for item in items {
                    if let llmrails_core::types::openai::responses::ResponsesInputItem::Message {
                        role,
                        content,
                    } = item
                    {
                        if role != "user" && role != "system" {
                            continue;
                        }
                        match content {
                            llmrails_core::types::openai::responses::ResponsesContent::Text(s) => {
                                if !buf.is_empty() {
                                    buf.push('\n');
                                }
                                buf.push_str(s);
                            }
                            llmrails_core::types::openai::responses::ResponsesContent::Parts(
                                parts,
                            ) => {
                                for part in parts {
                                    if let llmrails_core::types::openai::responses::ResponsesContentPart::InputText { text } = part {
                                        if !buf.is_empty() {
                                            buf.push('\n');
                                        }
                                        buf.push_str(text);
                                    }
                                }
                            }
                        }
                    }
                    // FunctionCallOutput items skipped: tool-result
                    // content is orthogonal to natural-language
                    // paraphrase, matching the chat-completions
                    // skip-tool-messages rule.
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
        event_starts_output(chunk)
    }

    fn record_stream_item(collector: &mut Self::Collector, chunk: &Self::StreamChunk) {
        collector.record_event(chunk);
    }

    fn chunk_text(chunk: &Self::StreamChunk) -> Option<String> {
        // Responses streams emit text content as
        // `response.output_text.delta` events with a string
        // `delta`. Other events (response.created,
        // response.completed, response.in_progress, tool-call
        // assembly deltas) are control / non-text frames and the
        // gating window skips them.
        match chunk {
            ResponsesApiStreamEvent::OutputTextDelta { delta, .. } if !delta.is_empty() => {
                Some(delta.clone())
            }
            _ => None,
        }
    }

    fn guardrail_intercept_event(reason: &str) -> Option<SseEvent> {
        // OpenAI Responses uses `event: error\ndata: {...}` for
        // mid-stream failures (the SDK surfaces it as a
        // structured exception on the streaming iterator). Shape
        // mirrors what the upstream emits; the message carries
        // the guardrail reason verbatim.
        let payload = serde_json::json!({
            "type": "error",
            "error": {
                "message": format!("Guardrail blocked stream: {reason}"),
                "type": "invalid_request_error",
                "code": "guardrail_violation",
            }
        });
        Some(SseEvent::default().event("error").data(payload.to_string()))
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
        Some(serialize_stream_event(&ResponsesApiStreamEvent::Error {
            message: error.to_string(),
        }))
    }

    /// Replay a complete `ResponsesApiResponse` as the canonical
    /// `response.created` → per-item `output_item.added` / content /
    /// `output_item.done` → `response.completed` event sequence. Used
    /// by the MCP M3c downgrade path so streaming-MCP requests on
    /// `/v1/responses` get native SSE; future response-cache replay
    /// for `/v1/responses` will use the same hook.
    fn replay_cached_chunks(response_body: &serde_json::Value) -> Option<Vec<SseEvent>> {
        let response: ResponsesApiResponse = serde_json::from_value(response_body.clone()).ok()?;
        let events = build_responses_replay_events(&response);
        Some(events.iter().map(serialize_stream_event).collect())
    }
}

/// Pure event-list builder — testable without round-tripping through
/// SseEvent. Visibility is crate-local; outside callers should go
/// through `replay_cached_chunks`.
fn build_responses_replay_events(response: &ResponsesApiResponse) -> Vec<ResponsesApiStreamEvent> {
    let in_progress = ResponsesApiResponse {
        status: "in_progress".to_string(),
        output: Vec::new(),
        ..response.clone()
    };

    let mut events: Vec<ResponsesApiStreamEvent> =
        Vec::with_capacity(3 + response.output.len() * 4 + 16);

    events.push(ResponsesApiStreamEvent::ResponseCreated {
        response: in_progress.clone(),
    });
    events.push(ResponsesApiStreamEvent::ResponseInProgress {
        response: in_progress,
    });

    for (out_idx, item) in response.output.iter().enumerate() {
        push_output_item_replay(&mut events, out_idx, item);
    }

    events.push(ResponsesApiStreamEvent::ResponseCompleted {
        response: response.clone(),
    });
    events
}

/// Expand one output item into its added/content/done replay events.
/// Messages stream a single-delta-per-content-part shape; function
/// calls stream the arguments string in one delta + done. Each item
/// is bracketed by `output_item.added` (shell with empty payload) and
/// `output_item.done` (full payload).
fn push_output_item_replay(
    events: &mut Vec<ResponsesApiStreamEvent>,
    out_idx: usize,
    item: &ResponsesOutputItem,
) {
    match item {
        ResponsesOutputItem::Message {
            id,
            role,
            content,
            status,
        } => {
            // Shell with empty content, status carried through so the
            // client sees the same lifecycle the upstream would emit.
            let shell = ResponsesOutputItem::Message {
                id: id.clone(),
                role: role.clone(),
                content: Vec::new(),
                status: "in_progress".to_string(),
            };
            events.push(ResponsesApiStreamEvent::OutputItemAdded {
                output_index: out_idx,
                item: shell,
            });

            for (c_idx, part) in content.iter().enumerate() {
                let ResponsesOutputContent::OutputText { text } = part;
                // Shell first (empty text), then the full delta, then
                // a "done" with the assembled text — exactly mirrors
                // what an upstream emits for a one-shot reply.
                events.push(ResponsesApiStreamEvent::ContentPartAdded {
                    output_index: out_idx,
                    content_index: c_idx,
                    part: ResponsesOutputContent::OutputText {
                        text: String::new(),
                    },
                });
                events.push(ResponsesApiStreamEvent::OutputTextDelta {
                    output_index: out_idx,
                    content_index: c_idx,
                    delta: text.clone(),
                });
                events.push(ResponsesApiStreamEvent::OutputTextDone {
                    output_index: out_idx,
                    content_index: c_idx,
                    text: text.clone(),
                });
                events.push(ResponsesApiStreamEvent::ContentPartDone {
                    output_index: out_idx,
                    content_index: c_idx,
                    part: part.clone(),
                });
            }

            // Done event ships the final assembled item with its
            // real status.
            events.push(ResponsesApiStreamEvent::OutputItemDone {
                output_index: out_idx,
                item: ResponsesOutputItem::Message {
                    id: id.clone(),
                    role: role.clone(),
                    content: content.clone(),
                    status: status.clone(),
                },
            });
        }
        ResponsesOutputItem::FunctionCall {
            id,
            call_id,
            name,
            arguments,
            status,
        } => {
            let shell = ResponsesOutputItem::FunctionCall {
                id: id.clone(),
                call_id: call_id.clone(),
                name: name.clone(),
                arguments: String::new(),
                status: "in_progress".to_string(),
            };
            events.push(ResponsesApiStreamEvent::OutputItemAdded {
                output_index: out_idx,
                item: shell,
            });
            // One delta carrying the entire argument string + a done
            // — clients concatenate deltas, so this is equivalent to
            // receiving the upstream's stream in one chunk.
            events.push(ResponsesApiStreamEvent::FunctionCallArgumentsDelta {
                output_index: out_idx,
                delta: arguments.clone(),
            });
            events.push(ResponsesApiStreamEvent::FunctionCallArgumentsDone {
                output_index: out_idx,
                arguments: arguments.clone(),
            });
            events.push(ResponsesApiStreamEvent::OutputItemDone {
                output_index: out_idx,
                item: ResponsesOutputItem::FunctionCall {
                    id: id.clone(),
                    call_id: call_id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                    status: status.clone(),
                },
            });
        }
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    use crate::gateway::types::openai::responses::ResponsesUsage;

    fn base_response() -> ResponsesApiResponse {
        ResponsesApiResponse {
            id: "resp_1".into(),
            object: "response".into(),
            created_at: 0,
            model: "gpt-5".into(),
            output: vec![],
            status: "completed".into(),
            usage: ResponsesUsage {
                input_tokens: 7,
                output_tokens: 11,
                total_tokens: 18,
            },
            metadata: None,
            previous_response_id: None,
        }
    }

    #[test]
    fn replay_empty_response_emits_created_inprogress_completed() {
        let resp = base_response();
        let events = build_responses_replay_events(&resp);
        assert_eq!(events.len(), 3);
        match &events[0] {
            ResponsesApiStreamEvent::ResponseCreated { response } => {
                assert_eq!(response.status, "in_progress");
                assert!(response.output.is_empty());
            }
            other => panic!("expected ResponseCreated, got {other:?}"),
        }
        assert!(matches!(
            events[1],
            ResponsesApiStreamEvent::ResponseInProgress { .. }
        ));
        match &events[2] {
            ResponsesApiStreamEvent::ResponseCompleted { response } => {
                assert_eq!(response.status, "completed");
            }
            other => panic!("expected ResponseCompleted, got {other:?}"),
        }
    }

    #[test]
    fn replay_message_item_emits_text_lifecycle() {
        let mut resp = base_response();
        resp.output = vec![ResponsesOutputItem::Message {
            id: "msg_1".into(),
            role: "assistant".into(),
            content: vec![ResponsesOutputContent::OutputText { text: "hi".into() }],
            status: "completed".into(),
        }];
        let events = build_responses_replay_events(&resp);
        // created + in_progress + (output_item.added + content_part.added + delta + done + content_part.done + output_item.done) + completed
        assert_eq!(events.len(), 9);
        // Output item shell (in_progress status, empty content).
        match &events[2] {
            ResponsesApiStreamEvent::OutputItemAdded {
                output_index: 0,
                item:
                    ResponsesOutputItem::Message {
                        content, status, ..
                    },
            } => {
                assert!(content.is_empty());
                assert_eq!(status, "in_progress");
            }
            other => panic!("expected OutputItemAdded shell, got {other:?}"),
        }
        // Text delta carries the full text.
        match &events[4] {
            ResponsesApiStreamEvent::OutputTextDelta {
                output_index: 0,
                content_index: 0,
                delta,
            } => assert_eq!(delta, "hi"),
            other => panic!("expected OutputTextDelta, got {other:?}"),
        }
        // Output item done carries the final assembled content + completed status.
        match &events[7] {
            ResponsesApiStreamEvent::OutputItemDone {
                output_index: 0,
                item:
                    ResponsesOutputItem::Message {
                        content, status, ..
                    },
            } => {
                assert_eq!(content.len(), 1);
                assert_eq!(status, "completed");
            }
            other => panic!("expected OutputItemDone, got {other:?}"),
        }
    }

    #[test]
    fn replay_function_call_emits_arguments_delta_and_done() {
        let mut resp = base_response();
        resp.output = vec![ResponsesOutputItem::FunctionCall {
            id: "fc_1".into(),
            call_id: "call_1".into(),
            name: "get_weather".into(),
            arguments: "{\"city\":\"SF\"}".into(),
            status: "completed".into(),
        }];
        let events = build_responses_replay_events(&resp);
        // created + in_progress + (added + delta + done + done) + completed
        assert_eq!(events.len(), 7);
        // Function-call shell with empty arguments.
        match &events[2] {
            ResponsesApiStreamEvent::OutputItemAdded {
                output_index: 0,
                item:
                    ResponsesOutputItem::FunctionCall {
                        arguments, status, ..
                    },
            } => {
                assert!(arguments.is_empty());
                assert_eq!(status, "in_progress");
            }
            other => panic!("expected FunctionCall shell, got {other:?}"),
        }
        match &events[3] {
            ResponsesApiStreamEvent::FunctionCallArgumentsDelta {
                output_index: 0,
                delta,
            } => assert_eq!(delta, "{\"city\":\"SF\"}"),
            other => panic!("expected FunctionCallArgumentsDelta, got {other:?}"),
        }
        match &events[4] {
            ResponsesApiStreamEvent::FunctionCallArgumentsDone {
                output_index: 0,
                arguments,
            } => assert_eq!(arguments, "{\"city\":\"SF\"}"),
            other => panic!("expected FunctionCallArgumentsDone, got {other:?}"),
        }
        // Final done carries the full arguments.
        match &events[5] {
            ResponsesApiStreamEvent::OutputItemDone {
                output_index: 0,
                item:
                    ResponsesOutputItem::FunctionCall {
                        arguments, status, ..
                    },
            } => {
                assert_eq!(arguments, "{\"city\":\"SF\"}");
                assert_eq!(status, "completed");
            }
            other => panic!("expected OutputItemDone, got {other:?}"),
        }
    }

    #[test]
    fn replay_round_trip_via_replay_cached_chunks() {
        let resp = base_response();
        let body = serde_json::to_value(&resp).unwrap();
        let chunks = ResponsesAdapter::replay_cached_chunks(&body).expect("Some");
        // 3 events (created + in_progress + completed) → 3 SSE chunks.
        assert_eq!(chunks.len(), 3);
    }
}

#[cfg(test)]
mod prompt_resolution_tests {
    //! Same coverage shape as chat-completions and messages,
    //! adapted for the Responses API's `instructions` system-
    //! prompt slot. The `llmrails_prompt` field name avoids the
    //! collision with OpenAI's own `prompt: ResponsePrompt`
    //! hosted-prompts feature.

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

    fn empty_request() -> ResponsesApiRequest {
        // Spread from a minimal value; field defaults match the
        // shape used by real callers (every Option = None).
        serde_json::from_value(json!({
            "model": "gpt-4.1",
            "input": "ignored"
        }))
        .expect("base request fixture")
    }

    #[tokio::test]
    async fn populates_instructions_when_caller_omitted_them() {
        let store = store_with(json!({
            "name": "be-concise",
            "body": "Be concise.",
            "version": 1
        }))
        .await;
        let mut req = empty_request();
        req.llmrails_prompt = Some(json!("be-concise"));

        let resolved = ResponsesAdapter::resolve_prompt_ref(&mut req, &store)
            .await
            .unwrap();
        assert!(resolved.is_some());
        assert_eq!(req.instructions.as_deref(), Some("Be concise."));
        assert!(
            req.llmrails_prompt.is_none(),
            "gateway field must be stripped"
        );
    }

    #[tokio::test]
    async fn prepends_resolved_prompt_to_existing_instructions() {
        let store = store_with(json!({
            "name": "be-concise",
            "body": "Be concise.",
            "version": 1
        }))
        .await;
        let mut req = empty_request();
        req.instructions = Some("Existing operator guidance.".into());
        req.llmrails_prompt = Some(json!("be-concise"));

        ResponsesAdapter::resolve_prompt_ref(&mut req, &store)
            .await
            .unwrap();
        assert_eq!(
            req.instructions.as_deref(),
            Some("Be concise.\n\nExisting operator guidance.")
        );
    }

    #[tokio::test]
    async fn missing_required_variable_returns_bad_request() {
        let store = store_with(json!({
            "name": "p",
            "body": "Hi {{n}}",
            "variables": [{ "name": "n", "required": true }]
        }))
        .await;
        let mut req = empty_request();
        req.llmrails_prompt = Some(json!("p"));

        let err = ResponsesAdapter::resolve_prompt_ref(&mut req, &store)
            .await
            .unwrap_err();
        assert!(matches!(err, PluginRejection::BadRequest(_)));
    }
}

#[cfg(test)]
mod multimodal_resolution_tests {
    //! Phase 1b coverage for the Responses adapter's
    //! `resolve_multimodal` override. Two distinct file-resolution
    //! paths exist:
    //!
    //! * `file_id` — OpenAI-native field on `InputImage`. Resolved
    //!   directly against the FileStore without scheme parsing,
    //!   inlined into `image_url`, and cleared.
    //! * `image_url` containing `file:<id>` — gateway-extension
    //!   scheme. Resolved via the shared parser. `data:` / `http:` urls
    //!   pass through.
    //!
    //! `file_id` takes precedence when both are present.
    use std::sync::Arc;

    use base64::Engine as _;
    use bytes::Bytes;
    use pretty_assertions::assert_eq;
    use serde_json::json;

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

    fn empty_request() -> ResponsesApiRequest {
        serde_json::from_value(json!({ "model": "gpt-4.1", "input": "ignored" })).expect("fixture")
    }

    fn request_with_input_image(
        image_url: Option<&str>,
        file_id: Option<&str>,
    ) -> ResponsesApiRequest {
        let mut req = empty_request();
        req.input = ResponsesInput::Items(vec![ResponsesInputItem::Message {
            role: "user".into(),
            content: ResponsesContent::Parts(vec![
                ResponsesContentPart::InputText {
                    text: "describe this".into(),
                },
                ResponsesContentPart::InputImage {
                    image_url: image_url.map(str::to_string),
                    file_id: file_id.map(str::to_string),
                    detail: None,
                },
            ]),
        }]);
        req
    }

    fn extract_input_image(req: &ResponsesApiRequest) -> (Option<&str>, Option<&str>) {
        match &req.input {
            ResponsesInput::Items(items) => match &items[0] {
                ResponsesInputItem::Message { content, .. } => match content {
                    ResponsesContent::Parts(parts) => match &parts[1] {
                        ResponsesContentPart::InputImage {
                            image_url, file_id, ..
                        } => (image_url.as_deref(), file_id.as_deref()),
                        other => panic!("expected InputImage, got {other:?}"),
                    },
                    other => panic!("expected Parts, got {other:?}"),
                },
                other => panic!("expected Message, got {other:?}"),
            },
            other => panic!("expected Items, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn file_url_inlined_to_data_url() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "cat.png", b"\x89PNG bytes", Some("key-1")).await;

        let mut req = request_with_input_image(Some(&format!("file:{id}")), None);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        ResponsesAdapter::resolve_multimodal(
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

        let expected = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(b"\x89PNG bytes")
        );
        let (image_url, file_id) = extract_input_image(&req);
        assert_eq!(image_url, Some(expected.as_str()));
        assert_eq!(file_id, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cross_key_resolves_to_403_via_forbidden() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "secret.pdf", b"%PDF", Some("key-owner")).await;
        let mut req = request_with_input_image(Some(&format!("file:{id}")), None);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        let err = ResponsesAdapter::resolve_multimodal(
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
        let mut req = request_with_input_image(Some(&format!("file:{id}")), None);
        let mut resolver = FileResolver::new(policy_with_ceiling(8));
        let err = ResponsesAdapter::resolve_multimodal(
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
        let mut req = request_with_input_image(Some("file:file-does-not-exist"), None);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        let err = ResponsesAdapter::resolve_multimodal(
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
        let mut req = request_with_input_image(Some(signed), None);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        ResponsesAdapter::resolve_multimodal(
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
        let (image_url, _) = extract_input_image(&req);
        assert_eq!(image_url, Some(signed));
        assert_eq!(resolver.inlined_bytes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn data_url_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let data_url = "data:image/png;base64,iVBORw0KGgo=";
        let mut req = request_with_input_image(Some(data_url), None);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        ResponsesAdapter::resolve_multimodal(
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
        let (image_url, _) = extract_input_image(&req);
        assert_eq!(image_url, Some(data_url));
        assert_eq!(resolver.inlined_bytes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_file_id_resolves_and_clears_file_id() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "diagram.png", b"PNG-bytes", Some("key-1")).await;
        let mut req = request_with_input_image(None, Some(&id));
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        ResponsesAdapter::resolve_multimodal(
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
        let (image_url, file_id) = extract_input_image(&req);
        let expected = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(b"PNG-bytes")
        );
        assert_eq!(image_url, Some(expected.as_str()));
        assert_eq!(file_id, None, "consumed file_id must be cleared");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_file_id_cross_key_resolves_to_403() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "secret.pdf", b"%PDF", Some("key-owner")).await;
        let mut req = request_with_input_image(None, Some(&id));
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        let err = ResponsesAdapter::resolve_multimodal(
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
    async fn file_id_takes_precedence_over_image_url_when_both_set() {
        // file_id resolves; image_url is overwritten by the inline
        // data: URL even if its original value would itself have been
        // valid. Mirrors the spec contract noted in the adapter.
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "winner.png", b"WINNER", Some("key-1")).await;
        let mut req = request_with_input_image(Some("https://example.test/loser.png"), Some(&id));
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        ResponsesAdapter::resolve_multimodal(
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
        let (image_url, file_id) = extract_input_image(&req);
        let expected = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(b"WINNER")
        );
        assert_eq!(image_url, Some(expected.as_str()));
        assert_eq!(file_id, None);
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
        let mut req = request_with_input_image(Some(&url), None);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        let fetcher = Arc::new(crate::multimodal::ExternalFetcher::for_tests(1024 * 1024).unwrap());
        ResponsesAdapter::resolve_multimodal(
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
        let (image_url, _) = extract_input_image(&req);
        let inlined = image_url.expect("image_url should be set after inline");
        assert!(inlined.starts_with("data:image/png;base64,"));
        let expected_payload = base64::engine::general_purpose::STANDARD.encode(png_fixture());
        assert!(
            inlined.ends_with(&expected_payload),
            "data url payload mismatch: {inlined}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn external_url_untouched_when_provider_doesnt_need_it() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let signed = "https://bucket.s3.example.com/key.png?X-Signature=xyz&Expires=1700000000";
        let mut req = request_with_input_image(Some(signed), None);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        let fetcher = Arc::new(crate::multimodal::ExternalFetcher::for_tests(1024 * 1024).unwrap());
        ResponsesAdapter::resolve_multimodal(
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
        let (image_url, _) = extract_input_image(&req);
        assert_eq!(image_url, Some(signed));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn external_fetch_to_private_address_resolves_to_400_via_external_url_blocked() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let mut req =
            request_with_input_image(Some("http://169.254.169.254/latest/meta-data/"), None);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        let fetcher = Arc::new(crate::multimodal::ExternalFetcher::new(1024 * 1024).unwrap());
        let err = ResponsesAdapter::resolve_multimodal(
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
    async fn oversized_native_file_id_uploads_via_files_api() {
        // Responses adapter has the native `file_id` field path.
        // Oversized + supports_files_api_fallback=true → upload.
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
        let mut req = request_with_input_image(None, Some(&id));
        let mut resolver = FileResolver::new(policy_with_ceiling(10));
        ResponsesAdapter::resolve_multimodal(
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
        let (image_url, file_id) = extract_input_image(&req);
        assert_eq!(
            image_url,
            Some(
                "gemini-file:image/png;https://generativelanguage.googleapis.com/v1beta/files/abc"
            )
        );
        assert_eq!(file_id, None, "consumed file_id must be cleared");
        assert_eq!(mock_state.lock().unwrap().call_count, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oversized_file_url_uploads_via_files_api() {
        // image_url field carrying `file:<id>` follows the same
        // upload-fallback path.
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(
            store.as_ref(),
            "big.png",
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR oversized payload bytes",
            Some("key-1"),
        )
        .await;
        let (upload_url, mock_state, _h) =
            spawn_files_api_mock("https://generativelanguage.googleapis.com/v1beta/files/img2")
                .await;
        let uploader =
            Arc::new(crate::multimodal::GeminiFilesClient::with_upload_url(upload_url).unwrap());
        let cache = Arc::new(crate::multimodal::GeminiFilesCache::new());
        let mut req = request_with_input_image(Some(&format!("file:{id}")), None);
        let mut resolver = FileResolver::new(policy_with_ceiling(10));
        ResponsesAdapter::resolve_multimodal(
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
        let (image_url, _) = extract_input_image(&req);
        assert!(
            image_url.unwrap().starts_with("gemini-file:image/png;"),
            "image_url should be rewritten to gemini-file: scheme"
        );
        assert_eq!(mock_state.lock().unwrap().call_count, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cached_upload_skipped_on_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(
            store.as_ref(),
            "big.png",
            b"\x89PNG cached-bytes-payload",
            Some("key-1"),
        )
        .await;
        let (upload_url, mock_state, _h) =
            spawn_files_api_mock("https://generativelanguage.googleapis.com/v1beta/files/cached")
                .await;
        let uploader =
            Arc::new(crate::multimodal::GeminiFilesClient::with_upload_url(upload_url).unwrap());
        let cache = Arc::new(crate::multimodal::GeminiFilesCache::new());

        for _ in 0..2 {
            let mut req = request_with_input_image(None, Some(&id));
            let mut resolver = FileResolver::new(policy_with_ceiling(4));
            ResponsesAdapter::resolve_multimodal(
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
    //! 3.B.3 Phase 2C coverage for the OpenAI Responses adapter
    //! overrides. Same shape as the messages tests above; checks
    //! that `OutputTextDelta` events surface their `delta` field
    //! and non-text frames are skipped.

    use super::*;

    #[test]
    fn chunk_text_extracts_output_text_delta() {
        let chunk = ResponsesApiStreamEvent::OutputTextDelta {
            output_index: 0,
            content_index: 0,
            delta: "hello".into(),
        };
        assert_eq!(
            ResponsesAdapter::chunk_text(&chunk).as_deref(),
            Some("hello")
        );
    }

    #[test]
    fn chunk_text_skips_empty_delta() {
        let chunk = ResponsesApiStreamEvent::OutputTextDelta {
            output_index: 0,
            content_index: 0,
            delta: "".into(),
        };
        assert!(ResponsesAdapter::chunk_text(&chunk).is_none());
    }

    #[test]
    fn chunk_text_skips_output_text_done_event() {
        // `response.output_text.done` carries the fully-assembled
        // text. We only want incremental deltas for the gating
        // window — including the done event would double-count the
        // last chunk.
        let chunk = ResponsesApiStreamEvent::OutputTextDone {
            output_index: 0,
            content_index: 0,
            text: "complete reply".into(),
        };
        assert!(ResponsesAdapter::chunk_text(&chunk).is_none());
    }

    #[test]
    fn guardrail_intercept_event_uses_responses_error_shape() {
        let event = ResponsesAdapter::guardrail_intercept_event("topic blocked")
            .expect("responses adapter emits an intercept event");
        let s = format!("{event:?}");
        assert!(s.contains("error"));
        assert!(s.contains("topic blocked"));
        assert!(s.contains("guardrail_violation"));
    }
}

#[cfg(test)]
mod canonical_text_tests {
    use llmrails_core::types::openai::responses::ResponsesApiRequest;
    use serde_json::json;

    use super::*;
    use crate::proxy::handlers::format_handler::FormatHandlerAdapter;

    fn req_from(value: serde_json::Value) -> ResponsesApiRequest {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn text_input_returned_with_instructions_prefix() {
        let r = req_from(json!({
            "model": "gpt-4o",
            "input": "What is 2+2?",
            "instructions": "Be terse."
        }));
        let txt = ResponsesAdapter::canonical_text(&r).unwrap();
        assert!(txt.starts_with("Be terse."));
        assert!(txt.contains("What is 2+2?"));
    }

    #[test]
    fn items_extract_input_text_only_drops_image_and_function_output() {
        let r = req_from(json!({
            "model": "gpt-4o",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": "describe"},
                        {"type": "input_image", "image_url": "https://example.invalid/cat.png"}
                    ]
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_1",
                    "output": "{\"result\":42}"
                }
            ]
        }));
        let txt = ResponsesAdapter::canonical_text(&r).unwrap();
        assert!(txt.contains("describe"));
        assert!(!txt.contains("example.invalid"));
        assert!(!txt.contains("call_1"));
        assert!(!txt.contains("42"));
    }

    #[test]
    fn skips_assistant_role_in_items() {
        let r = req_from(json!({
            "model": "gpt-4o",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "U"}]
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "input_text", "text": "A"}]
                }
            ]
        }));
        let txt = ResponsesAdapter::canonical_text(&r).unwrap();
        assert!(txt.contains("U"));
        assert!(!txt.contains('A'));
    }

    #[test]
    fn skips_semantic_when_tools_present() {
        let r = req_from(json!({
            "model": "gpt-4o",
            "input": "go",
            "tools": [{"type": "function", "name": "f", "parameters": {}}]
        }));
        assert!(ResponsesAdapter::canonical_text(&r).is_none());
    }

    #[test]
    fn empty_returns_none_when_no_instructions_and_only_assistant() {
        let r = req_from(json!({
            "model": "gpt-4o",
            "input": [{
                "type": "message",
                "role": "assistant",
                "content": [{"type": "input_text", "text": "A"}]
            }]
        }));
        assert!(ResponsesAdapter::canonical_text(&r).is_none());
    }
}
