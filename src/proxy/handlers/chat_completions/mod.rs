mod span_attributes;
mod types;

use axum::response::sse::Event as SseEvent;
use fastrace::Span;
use opentelemetry_semantic_conventions::attribute::GEN_AI_RESPONSE_FINISH_REASONS;
use reqwest::Url;
use span_attributes::{
    StreamOutputCollector, chunk_span_properties, request_span_properties, response_span_properties,
};
pub use types::ChatCompletionError;

use crate::{
    gateway::{
        error::GatewayError,
        formats::OpenAIChatFormat,
        traits::ProviderCapabilities,
        types::{
            common::Usage,
            openai::{
                ChatCompletionChunk, ChatCompletionRequest, ChatCompletionResponse, ChatMessage,
                FunctionDefinition, MessageContent, Tool,
            },
        },
    },
    mcp::ResolvedTool,
    proxy::handlers::format_handler::{FormatHandlerAdapter, PendingToolCall, ToolCallOutcome},
};

/// Build the SSE event emitted to OpenAI-compatible clients when the
/// upstream connection fails after the initial response headers have
/// arrived. Mirrors the shape OpenAI itself uses for mid-stream errors:
/// a single `data:` line carrying `{"error": {...}}` with no
/// surrounding event name. Client SDKs check for the `error` key on
/// every chunk and surface a structured exception when present.
///
/// We deliberately do NOT also emit `data: [DONE]` here — the OpenAI
/// upstream itself does not, and SDKs that follow upstream semantics
/// (the official `openai` Python library, LangChain, etc.) treat the
/// presence of `error` as the terminal frame.
fn chat_completion_error_sse_event(error: &GatewayError) -> SseEvent {
    SseEvent::default().data(chat_completion_error_payload(error))
}

fn chat_completion_error_payload(error: &GatewayError) -> String {
    let class = error.error_class().as_str();
    serde_json::json!({
        "error": {
            "message": error.to_string(),
            "type": class,
            "code": class,
            "param": serde_json::Value::Null,
        }
    })
    .to_string()
}

pub(crate) struct ChatCompletionsAdapter;

impl FormatHandlerAdapter for ChatCompletionsAdapter {
    type Format = OpenAIChatFormat;
    type Request = ChatCompletionRequest;
    type Response = ChatCompletionResponse;
    type StreamChunk = ChatCompletionChunk;
    type Error = ChatCompletionError;
    type Collector = StreamOutputCollector;

    fn span_name() -> &'static str {
        "llmrails.llm.chat_completions"
    }

    fn missing_model_error() -> Self::Error {
        ChatCompletionError::MissingModelInContext
    }

    fn set_model(request: &mut Self::Request, model: String) {
        request.model = model;
    }

    fn extract_and_record_tool_calls(
        request: &mut Self::Request,
        response: &Self::Response,
    ) -> Vec<PendingToolCall> {
        let Some(choice) = response.choices.first() else {
            return Vec::new();
        };
        let Some(tool_calls) = choice.message.tool_calls.as_ref() else {
            return Vec::new();
        };
        if tool_calls.is_empty() {
            return Vec::new();
        }
        // Append the assistant turn (with its tool_calls) to the
        // request's message history so the next upstream call has the
        // full conversation. `content` is None when the assistant
        // only emitted tool_calls (a common shape).
        request.messages.push(choice.message.clone());

        tool_calls
            .iter()
            .map(|tc| {
                let arguments = serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                    .unwrap_or(serde_json::Value::Object(Default::default()));
                PendingToolCall {
                    id: tc.id.clone(),
                    name: tc.function.name.clone(),
                    arguments,
                }
            })
            .collect()
    }

    fn streaming_passthrough_supported() -> bool {
        true
    }

    fn finished_with_tool_calls(collector: &Self::Collector) -> bool {
        collector.finished_with_tool_calls()
    }

    fn drain_tool_calls_into_request(
        request: &mut Self::Request,
        collector: &mut Self::Collector,
    ) -> Vec<PendingToolCall> {
        if let Some(turn) = collector.assistant_turn_message() {
            request.messages.push(turn);
        }
        let pending = collector.drain_pending_tool_calls();
        collector.reset_for_next_turn();
        pending
    }

    fn append_tool_results(request: &mut Self::Request, results: &[ToolCallOutcome]) {
        for r in results {
            // OpenAI's `tool` message has no first-class error flag.
            // Prefix the content so the model recognises in-band
            // failures and can recover (retry / pick another tool).
            let body = if r.is_error {
                format!("[tool error] {}", r.content)
            } else {
                r.content.clone()
            };
            request.messages.push(ChatMessage {
                role: "tool".to_string(),
                content: Some(MessageContent::Text(body)),
                name: None,
                tool_calls: None,
                tool_call_id: Some(r.call_id.clone()),
            });
        }
    }

    fn inject_mcp_tools(request: &mut Self::Request, tools: &[ResolvedTool]) {
        if tools.is_empty() {
            return;
        }
        let existing_names: std::collections::HashSet<String> = request
            .tools
            .as_deref()
            .map(|ts| ts.iter().map(|t| t.function.name.clone()).collect())
            .unwrap_or_default();
        let mut bag = request.tools.take().unwrap_or_default();
        for r in tools {
            if existing_names.contains(&r.tool.name) {
                continue;
            }
            bag.push(Tool {
                r#type: "function".to_string(),
                function: FunctionDefinition {
                    name: r.tool.name.clone(),
                    description: r.tool.description.clone(),
                    parameters: r.tool.input_schema.clone(),
                    strict: None,
                },
            });
        }
        request.tools = Some(bag);
    }

    fn is_streaming(request: &Self::Request) -> bool {
        request.stream.unwrap_or(false)
    }

    fn set_streaming(request: &mut Self::Request, streaming: bool) {
        request.stream = Some(streaming);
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

    fn apply_chunk_span_properties(span: &Span, chunk: &Self::StreamChunk, is_first_item: bool) {
        if is_first_item {
            span.add_properties(|| chunk_span_properties(chunk));
            return;
        }

        let properties = chunk_span_properties(chunk);
        properties
            .iter()
            .filter(|(key, _)| {
                key == GEN_AI_RESPONSE_FINISH_REASONS
                    || key == "llm.finish_reason"
                    || key == "llm.token_count.completion_details.reasoning"
            })
            .for_each(|item| span.add_property(|| item.clone()));
    }

    fn starts_output(_chunk: &Self::StreamChunk) -> bool {
        true
    }

    fn record_stream_item(collector: &mut Self::Collector, chunk: &Self::StreamChunk) {
        collector.record_chunk(chunk);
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

    /// Convert a cached `ChatCompletionResponse` JSON body into a
    /// single-chunk stream replay. The replayed chunk carries the
    /// full assistant message as a delta plus the original
    /// finish_reason, so SSE clients see one substantive `data:` line
    /// followed by `[DONE]`.
    fn replay_cached_chunks(response_body: &serde_json::Value) -> Option<Vec<SseEvent>> {
        let response: ChatCompletionResponse =
            serde_json::from_value(response_body.clone()).ok()?;
        // Construct a single chunk that mirrors the final delta.
        let chunk_value = serde_json::json!({
            "id": response.id,
            "object": "chat.completion.chunk",
            "created": response.created,
            "model": response.model,
            "choices": response.choices.iter().map(|c| serde_json::json!({
                "index": c.index,
                "delta": c.message,
                "finish_reason": c.finish_reason,
            })).collect::<Vec<_>>(),
            "usage": response.usage,
        });
        Some(vec![
            SseEvent::default().data(chunk_value.to_string()),
            SseEvent::default().data("[DONE]"),
        ])
    }

    fn end_of_stream_event(saw_item: bool) -> Option<SseEvent> {
        saw_item.then(|| SseEvent::default().data("[DONE]"))
    }

    fn stream_error_event(error: &GatewayError) -> Option<SseEvent> {
        Some(chat_completion_error_sse_event(error))
    }
}

#[cfg(test)]
mod error_event_tests {
    use http::StatusCode;
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::chat_completion_error_payload;
    use crate::gateway::error::GatewayError;

    fn parse(error: &GatewayError) -> Value {
        serde_json::from_str(&chat_completion_error_payload(error)).expect("payload is valid JSON")
    }

    #[test]
    fn payload_matches_openai_error_envelope() {
        let err = GatewayError::Provider {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            body: serde_json::json!({"detail": "upstream went away"}),
            provider: "openai".into(),
            retryable: true,
            retry_after: None,
        };
        let v = parse(&err);
        let envelope = &v["error"];
        // Shape: error.{message, type, code, param}. No top-level keys
        // besides `error`. Param is explicitly null to match upstream
        // OpenAI behaviour when the failure doesn't pin to one field.
        assert_eq!(
            v.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec!["error"]
        );
        assert_eq!(envelope["type"], "upstream_server_error");
        assert_eq!(envelope["code"], "upstream_server_error");
        assert_eq!(envelope["param"], Value::Null);
        assert!(
            envelope["message"]
                .as_str()
                .unwrap()
                .contains("upstream went away")
        );
    }

    #[test]
    fn rate_limit_classifies_as_rate_limited() {
        let err = GatewayError::Provider {
            status: StatusCode::TOO_MANY_REQUESTS,
            body: serde_json::json!({"detail": "quota exhausted"}),
            provider: "openai".into(),
            retryable: true,
            retry_after: None,
        };
        let v = parse(&err);
        assert_eq!(v["error"]["type"], "rate_limited");
        assert_eq!(v["error"]["code"], "rate_limited");
    }

    #[test]
    fn stream_class_carried_through_on_mid_stream_failure() {
        let err = GatewayError::Stream("disconnected mid-frame".into());
        let v = parse(&err);
        assert_eq!(v["error"]["type"], "stream");
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("disconnected mid-frame")
        );
    }
}
