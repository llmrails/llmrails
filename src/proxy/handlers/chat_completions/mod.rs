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
                ContentPart, FunctionDefinition, MessageContent, Tool,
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
            // The `prompt` field isn't part of the OpenAI ChatCompletion
            // schema, so it lands in the `extra` flatten map. Take it
            // out so it never leaks to the upstream provider — they
            // would reject the unknown field on strict-schema endpoints.
            let Some(raw) = request.extra.remove("prompt") else {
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
            // Prepend the rendered template as a `system` message.
            request.messages.insert(
                0,
                ChatMessage {
                    role: "system".into(),
                    content: Some(MessageContent::Text(resolved.rendered.clone())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                },
            );
            Ok(Some(resolved))
        })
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
                let Some(MessageContent::Parts(parts)) = msg.content.as_mut() else {
                    continue;
                };
                for part in parts.iter_mut() {
                    let ContentPart::ImageUrl { image_url } = part else {
                        continue;
                    };
                    let scheme = crate::multimodal::parse_image_url_scheme(&image_url.url)?;
                    let rewritten: Option<String> = match scheme {
                        crate::multimodal::ImageUrlScheme::File(id) => {
                            // Try inline first. On TooLarge, fall
                            // back to the Files API if the resolved
                            // provider supports it (gemini-native).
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
                                    let encoded = base64::engine::general_purpose::STANDARD
                                        .encode(&blob.bytes);
                                    Some(format!("data:{mt};base64,{encoded}"))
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
                        crate::multimodal::ImageUrlScheme::Http(url) if needs_external_inline => {
                            let owned = url.to_string();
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
                        // data: pass-through; http(s):// pass-through
                        // when the provider can fetch it server-side
                        // (Anthropic, OpenAI). Signed-URL query
                        // strings must round-trip unchanged.
                        // gemini-file: also passes through — the
                        // translator consumes it directly.
                        _ => None,
                    };
                    if let Some(url) = rewritten {
                        image_url.url = url;
                    }
                }
            }
            Ok(())
        })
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

    fn canonical_text(request: &Self::Request) -> Option<String> {
        // Skip when the caller is doing tool-calling: the args part
        // of a tool request is orthogonal to natural-language
        // paraphrase, so embedding the prose would silently hit
        // wrong-tool-args responses.
        if request.tools.as_ref().is_some_and(|t| !t.is_empty()) {
            return None;
        }
        let mut buf = String::new();
        for msg in &request.messages {
            // Only the conversational roles contribute. `tool` /
            // `function` messages carry call results that aren't
            // semantically meaningful for cache-key matching.
            if msg.role != "user" && msg.role != "system" {
                continue;
            }
            match msg.content.as_ref() {
                Some(llmrails_core::types::openai::MessageContent::Text(s)) => {
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(s);
                }
                Some(llmrails_core::types::openai::MessageContent::Parts(parts)) => {
                    for part in parts {
                        if let llmrails_core::types::openai::ContentPart::Text { text } = part {
                            if !buf.is_empty() {
                                buf.push('\n');
                            }
                            buf.push_str(text);
                        }
                        // ImageUrl parts are dropped: image embeddings
                        // would need a separate multimodal embedding
                        // model; phase-1 semantic cache is text-only.
                    }
                }
                None => {}
            }
        }
        if buf.is_empty() {
            None
        } else {
            Some(crate::cache::truncate_canonical(&buf))
        }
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

    fn chunk_text(chunk: &Self::StreamChunk) -> Option<String> {
        // OpenAI chat-completion chunks carry an incremental delta
        // per choice. The streaming-aware guardrail dispatcher only
        // cares about the textual content; tool-call deltas are
        // ignored here (they have their own evaluation path on
        // post-stream assembly). When a chunk carries no delta or
        // an empty/whitespace one, we return None so the gating
        // window doesn't accumulate noise.
        let first = chunk.choices.first()?;
        let delta_text = first.delta.content.as_ref()?;
        if delta_text.is_empty() {
            return None;
        }
        Some(delta_text.clone())
    }

    fn guardrail_intercept_event(reason: &str) -> Option<SseEvent> {
        // Synthesise a chat-completion-shaped error frame so SDKs
        // that follow OpenAI's mid-stream-error convention surface
        // the block as a structured exception. Mirrors the
        // `chat_completion_error_payload` helper above but takes
        // a free-form reason — the upstream wasn't the source.
        let payload = serde_json::json!({
            "error": {
                "message": format!("Guardrail blocked stream: {reason}"),
                "type": "invalid_request_error",
                "code": "guardrail_violation",
                "param": serde_json::Value::Null,
            }
        });
        Some(SseEvent::default().data(payload.to_string()))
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

#[cfg(test)]
mod prompt_resolution_tests {
    //! Integration coverage for the adapter's `resolve_prompt_ref`
    //! override. Exercises the full path: parse `extra["prompt"]`
    //! → resolve from a real `PromptsStore` → splice the rendered
    //! string into the request as a leading system message → strip
    //! the consumed field so it doesn't reach upstream.

    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::*;
    use crate::config::entities::prompts::PromptsStore;
    use crate::config::{ConfigEvent, ConfigEventReceiver, ConfigProvider, GetEntry, PutEntry};
    use crate::proxy::plugin::PluginRejection;

    /// Minimal in-memory ConfigProvider for tests in this module.
    /// Mirrors the one in `config::entities::tests` but lives here so
    /// the chat-completions adapter test can stay self-contained.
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
                    let key = format!(
                        "/prompts/{}",
                        p["name"].as_str().expect("prompt fixture has name")
                    );
                    (key, serde_json::to_vec(p).expect("fixture serialises"))
                })
                .collect::<Vec<_>>();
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
        async fn get_raw(&self, _key: &str) -> Result<Option<GetEntry<Vec<u8>>>, String> {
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

    async fn store_with(prompt: serde_json::Value) -> PromptsStore {
        let provider = InMemoryProvider::with_prompts(&[prompt]);
        PromptsStore::new(provider).await
    }

    fn user_msg(text: &str) -> ChatMessage {
        ChatMessage {
            role: "user".into(),
            content: Some(MessageContent::Text(text.into())),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        }
    }

    #[tokio::test]
    async fn resolves_shorthand_string_prompt_and_prepends_system_message() {
        let store = store_with(json!({
            "name": "be-concise",
            "body": "Answer in fewer than 20 words.",
            "version": 1
        }))
        .await;
        let mut request = ChatCompletionRequest::default();
        request.messages.push(user_msg("hi"));
        request.extra.insert("prompt".into(), json!("be-concise"));

        let resolved = ChatCompletionsAdapter::resolve_prompt_ref(&mut request, &store)
            .await
            .unwrap();
        let resolved = resolved.expect("prompt should resolve");
        assert_eq!(resolved.prompt_name, "be-concise");
        assert_eq!(resolved.prompt_version, 1);

        // System message prepended at index 0; the original user
        // message is preserved at index 1.
        assert_eq!(request.messages.len(), 2);
        assert_eq!(request.messages[0].role, "system");
        match request.messages[0].content.as_ref().unwrap() {
            MessageContent::Text(s) => assert_eq!(s, "Answer in fewer than 20 words."),
            other => panic!("expected text content, got {other:?}"),
        }
        assert_eq!(request.messages[1].role, "user");

        // The consumed `prompt` field must NOT leak to upstream.
        assert!(!request.extra.contains_key("prompt"));
    }

    #[tokio::test]
    async fn resolves_full_form_with_variables() {
        let store = store_with(json!({
            "name": "translate",
            "body": "Translate {{text}} to {{lang}}",
            "version": 1,
            "variables": [
                { "name": "text", "required": true },
                { "name": "lang", "required": true }
            ]
        }))
        .await;
        let mut request = ChatCompletionRequest::default();
        request.extra.insert(
            "prompt".into(),
            json!({
                "id": "translate",
                "variables": { "text": "hello", "lang": "fr" }
            }),
        );

        let _ = ChatCompletionsAdapter::resolve_prompt_ref(&mut request, &store)
            .await
            .unwrap();
        match request.messages[0].content.as_ref().unwrap() {
            MessageContent::Text(s) => assert_eq!(s, "Translate hello to fr"),
            other => panic!("unexpected content: {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_required_variable_returns_bad_request() {
        let store = store_with(json!({
            "name": "translate",
            "body": "Translate {{text}}",
            "variables": [{ "name": "text", "required": true }]
        }))
        .await;
        let mut request = ChatCompletionRequest::default();
        request.extra.insert("prompt".into(), json!("translate"));

        let err = ChatCompletionsAdapter::resolve_prompt_ref(&mut request, &store)
            .await
            .unwrap_err();
        let PluginRejection::BadRequest(msg) = err else {
            panic!("expected BadRequest, got {err:?}");
        };
        assert!(
            msg.contains("text"),
            "error must name the missing variable: {msg}"
        );
        // On failure, leave messages untouched — the caller's view
        // is unchanged so they can correct and retry. (The `extra`
        // field has already been consumed; that's fine since the
        // caller is sending a new request anyway.)
        assert!(request.messages.is_empty());
    }

    #[tokio::test]
    async fn unknown_prompt_returns_bad_request() {
        let store = store_with(json!({
            "name": "exists",
            "body": "hi"
        }))
        .await;
        let mut request = ChatCompletionRequest::default();
        request
            .extra
            .insert("prompt".into(), json!("does-not-exist"));

        let err = ChatCompletionsAdapter::resolve_prompt_ref(&mut request, &store)
            .await
            .unwrap_err();
        let PluginRejection::BadRequest(msg) = err else {
            panic!("expected BadRequest, got {err:?}");
        };
        assert!(msg.contains("does-not-exist"));
    }

    #[tokio::test]
    async fn no_prompt_field_is_a_noop() {
        let store = store_with(json!({"name": "x", "body": "hi"})).await;
        let mut request = ChatCompletionRequest::default();
        request.messages.push(user_msg("hello"));

        let resolved = ChatCompletionsAdapter::resolve_prompt_ref(&mut request, &store)
            .await
            .unwrap();
        assert!(resolved.is_none(), "absent prompt field returns None");
        // Messages untouched.
        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.messages[0].role, "user");
    }

    #[tokio::test]
    async fn version_mismatch_returns_bad_request() {
        let store = store_with(json!({
            "name": "p",
            "body": "hi",
            "version": 2
        }))
        .await;
        let mut request = ChatCompletionRequest::default();
        request
            .extra
            .insert("prompt".into(), json!({ "id": "p", "version": 5 }));

        let err = ChatCompletionsAdapter::resolve_prompt_ref(&mut request, &store)
            .await
            .unwrap_err();
        let PluginRejection::BadRequest(msg) = err else {
            panic!("expected BadRequest, got {err:?}");
        };
        assert!(
            msg.contains("5"),
            "error must name the requested version: {msg}"
        );
        assert!(
            msg.contains("2"),
            "error must name the actual version: {msg}"
        );
    }
}

#[cfg(test)]
mod multimodal_resolution_tests {
    //! Phase 1b coverage for the adapter's `resolve_multimodal`
    //! override. Each test builds a request with a single image_url
    //! ContentPart, drives the resolver, and asserts the rewrite (or
    //! the typed error) that should land.
    use std::sync::Arc;

    use base64::Engine as _;
    use bytes::Bytes;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::config::entities::routes::RouteMultimodal;
    use crate::files::{FileStore, LocalFileStore};
    use crate::gateway::types::openai::ImageUrl;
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

    fn request_with_image_url(url: &str) -> ChatCompletionRequest {
        let mut req = ChatCompletionRequest::default();
        req.messages.push(ChatMessage {
            role: "user".into(),
            content: Some(MessageContent::Parts(vec![
                ContentPart::Text {
                    text: "describe this".into(),
                },
                ContentPart::ImageUrl {
                    image_url: ImageUrl {
                        url: url.into(),
                        detail: None,
                    },
                },
            ])),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        });
        req
    }

    fn extract_image_url(req: &ChatCompletionRequest) -> &str {
        match req.messages[0].content.as_ref().unwrap() {
            MessageContent::Parts(parts) => match &parts[1] {
                ContentPart::ImageUrl { image_url } => image_url.url.as_str(),
                other => panic!("expected ImageUrl, got {other:?}"),
            },
            other => panic!("expected Parts, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn file_url_inlined_to_data_url() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "cat.png", b"\x89PNG bytes", Some("key-1")).await;

        let mut req = request_with_image_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        ChatCompletionsAdapter::resolve_multimodal(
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
        assert_eq!(extract_image_url(&req), expected);
        assert_eq!(resolver.inlined_bytes(), 10);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cross_key_resolves_to_403_via_forbidden() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let id = upload(store.as_ref(), "secret.pdf", b"%PDF", Some("key-owner")).await;
        let mut req = request_with_image_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        let err = ChatCompletionsAdapter::resolve_multimodal(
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
        let mut req = request_with_image_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(8));
        let err = ChatCompletionsAdapter::resolve_multimodal(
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
        let mut req = request_with_image_url("file:file-does-not-exist");
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        let err = ChatCompletionsAdapter::resolve_multimodal(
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
        let mut req = request_with_image_url(signed);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        ChatCompletionsAdapter::resolve_multimodal(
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
        assert_eq!(extract_image_url(&req), signed);
        assert_eq!(resolver.inlined_bytes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn data_url_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let data_url = "data:image/png;base64,iVBORw0KGgo=";
        let mut req = request_with_image_url(data_url);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024));
        ChatCompletionsAdapter::resolve_multimodal(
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
        assert_eq!(extract_image_url(&req), data_url);
        assert_eq!(resolver.inlined_bytes(), 0);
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
        let mut req = request_with_image_url(&url);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        let fetcher = Arc::new(crate::multimodal::ExternalFetcher::for_tests(1024 * 1024).unwrap());
        ChatCompletionsAdapter::resolve_multimodal(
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
        // Rewritten in place: image_url is a data: URL containing the
        // base64 of the fixture bytes.
        let inlined = extract_image_url(&req);
        assert!(inlined.starts_with("data:image/png;base64,"));
        let expected_payload = base64::engine::general_purpose::STANDARD.encode(png_fixture());
        assert!(
            inlined.ends_with(&expected_payload),
            "data url payload mismatch: {inlined}"
        );
        assert_eq!(resolver.inlined_bytes(), png_fixture().len() as u64);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn external_url_untouched_when_provider_doesnt_need_it() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let signed = "https://bucket.s3.example.com/key.png?X-Signature=xyz&Expires=1700000000";
        let mut req = request_with_image_url(signed);
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        let fetcher = Arc::new(crate::multimodal::ExternalFetcher::for_tests(1024 * 1024).unwrap());
        // needs_external_inline=false → http(s):// pass through.
        ChatCompletionsAdapter::resolve_multimodal(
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
        assert_eq!(extract_image_url(&req), signed);
        assert_eq!(resolver.inlined_bytes(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn external_fetch_to_private_address_resolves_to_400_via_external_url_blocked() {
        // The production fetcher (NOT for_tests) refuses RFC1918 /
        // loopback / link-local even at DNS lookup, so a request to
        // 169.254.169.254 (AWS metadata) never reaches a connect
        // attempt. We use the production constructor here to exercise
        // that path; the URL is a sentinel for "what an attacker
        // would supply" — no actual server is reached.
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        let mut req = request_with_image_url("http://169.254.169.254/latest/meta-data/");
        let mut resolver = FileResolver::new(policy_with_ceiling(1024 * 1024));
        let fetcher = Arc::new(crate::multimodal::ExternalFetcher::new(1024 * 1024).unwrap());
        let err = ChatCompletionsAdapter::resolve_multimodal(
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

    /// Axum mock that records inbound POST + returns a canned
    /// `{"file": {"uri": ..., "mimeType": ...}}` body. State on
    /// the returned `Arc<Mutex<MockState>>` is so tests can count
    /// uploads and verify cache-hit behaviour.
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
                                    "mimeType": "image/png",
                                    "state": "ACTIVE"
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
    async fn oversized_file_uploads_to_gemini_files_and_emits_gemini_file_scheme() {
        let tmp = tempfile::tempdir().unwrap();
        let store: Arc<dyn FileStore> = Arc::new(LocalFileStore::new(tmp.path()).unwrap());
        // 30-byte PNG with a 10-byte ceiling → TooLarge on inline,
        // mock uploader catches the fallback.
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
        let mut req = request_with_image_url(&format!("file:{id}"));
        // Inline ceiling of 10 bytes; payload is larger so the
        // resolve_file path errors with TooLarge and the adapter
        // falls back to Files API.
        let mut resolver = FileResolver::new(policy_with_ceiling(10));
        ChatCompletionsAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            Some(&uploader),
            Some(&cache),
            Some("gemini-api-key"),
            "key-1",
            false,
            true, // supports_files_api_fallback
        )
        .await
        .unwrap();
        let inlined = extract_image_url(&req);
        assert_eq!(
            inlined,
            "gemini-file:image/png;https://generativelanguage.googleapis.com/v1beta/files/abc"
        );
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
        let mut req = request_with_image_url(&format!("file:{id}"));
        let mut resolver = FileResolver::new(policy_with_ceiling(8));
        let err = ChatCompletionsAdapter::resolve_multimodal(
            &mut req,
            &mut resolver,
            &store,
            None,
            None,
            None,
            None,
            "key-1",
            false,
            false, // fallback disabled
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
        // First call uploads + caches; second call with same
        // (principal, content-hash) sees a cache hit and doesn't
        // hit the mock again.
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
            let mut req = request_with_image_url(&format!("file:{id}"));
            let mut resolver = FileResolver::new(policy_with_ceiling(4));
            ChatCompletionsAdapter::resolve_multimodal(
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
        // Two calls, exactly one upload.
        assert_eq!(mock_state.lock().unwrap().call_count, 1);
    }
}

#[cfg(test)]
mod streaming_gating_tests {
    //! 3.B.3 Phase 2B coverage for the adapter trait overrides.
    //! The full unfold-loop integration is exercised by the
    //! helm-smoke e2e flow against a real streaming upstream; here
    //! we cover the chunk-text extractor + intercept-event shape
    //! in isolation.

    use super::*;
    use crate::gateway::types::openai::{ChatCompletionChunkChoice, ChatCompletionChunkDelta};
    use crate::proxy::handlers::format_handler::FormatHandlerAdapter;
    use pretty_assertions::assert_eq;

    fn chunk_with_content(text: Option<&str>) -> ChatCompletionChunk {
        ChatCompletionChunk {
            id: "x".into(),
            object: "chat.completion.chunk".into(),
            created: 0,
            model: "m".into(),
            choices: vec![ChatCompletionChunkChoice {
                index: 0,
                delta: ChatCompletionChunkDelta {
                    content: text.map(|s| s.into()),
                    ..Default::default()
                },
                finish_reason: None,
            }],
            usage: None,
            system_fingerprint: None,
        }
    }

    #[test]
    fn chunk_text_extracts_delta_content() {
        let c = chunk_with_content(Some("hello"));
        assert_eq!(
            ChatCompletionsAdapter::chunk_text(&c).as_deref(),
            Some("hello")
        );
    }

    #[test]
    fn chunk_text_returns_none_for_empty_delta() {
        let c = chunk_with_content(Some(""));
        assert!(ChatCompletionsAdapter::chunk_text(&c).is_none());
    }

    #[test]
    fn chunk_text_returns_none_when_delta_content_absent() {
        let c = chunk_with_content(None);
        assert!(ChatCompletionsAdapter::chunk_text(&c).is_none());
    }

    #[test]
    fn guardrail_intercept_event_shape_matches_openai_error_envelope() {
        let event = ChatCompletionsAdapter::guardrail_intercept_event("topic blocked")
            .expect("chat completions emits an intercept event");
        // SseEvent doesn't expose payload directly; reformat via Serialize.
        let s = format!("{event:?}");
        // The data field carries the JSON envelope. We just sanity-
        // check the key fragments.
        assert!(s.contains("guardrail_violation"));
        assert!(s.contains("topic blocked"));
        assert!(s.contains("invalid_request_error"));
    }
}

#[cfg(test)]
mod canonical_text_tests {
    use llmrails_core::types::openai::{
        ChatCompletionRequest, ChatMessage, ContentPart, ImageUrl, MessageContent,
    };
    use serde_json::json;

    use super::*;
    use crate::proxy::handlers::format_handler::FormatHandlerAdapter;

    fn req_from(value: serde_json::Value) -> ChatCompletionRequest {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn concatenates_user_and_system_text() {
        let r = req_from(json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "You are helpful."},
                {"role": "user", "content": "What is the capital of France?"}
            ]
        }));
        let txt = ChatCompletionsAdapter::canonical_text(&r).expect("expected text");
        assert!(txt.contains("You are helpful."));
        assert!(txt.contains("What is the capital of France?"));
    }

    #[test]
    fn skips_assistant_and_tool_messages() {
        let r = req_from(json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "S"},
                {"role": "user", "content": "U"},
                {"role": "assistant", "content": "A"},
                {"role": "tool", "content": "T", "tool_call_id": "x"}
            ]
        }));
        let txt = ChatCompletionsAdapter::canonical_text(&r).unwrap();
        assert!(txt.contains("S"));
        assert!(txt.contains("U"));
        assert!(!txt.contains('A'), "assistant content should be excluded");
        assert!(!txt.contains('T'), "tool content should be excluded");
    }

    #[test]
    fn parts_extract_only_text_drops_image() {
        // JSON construction — the structs don't derive Default, so a
        // plain literal would touch every field. Serde keeps it terse
        // and exercises the same parser the real handler uses.
        let r = req_from(json!({
            "model": "gpt-4o",
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "describe this"},
                    {"type": "image_url", "image_url": {"url": "https://example.invalid/cat.png"}}
                ]
            }]
        }));
        let txt = ChatCompletionsAdapter::canonical_text(&r).unwrap();
        assert_eq!(txt, "describe this");
        // Touch the imported types so the unused-import lint stays
        // quiet on the JSON-only test path.
        let _ = (
            std::mem::size_of::<ChatMessage>(),
            std::mem::size_of::<ContentPart>(),
            std::mem::size_of::<ImageUrl>(),
            std::mem::size_of::<MessageContent>(),
        );
    }

    #[test]
    fn skips_semantic_when_tools_present() {
        let r = req_from(json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "use a tool"}],
            "tools": [{
                "type": "function",
                "function": {"name": "get_weather", "parameters": {}}
            }]
        }));
        // Tools => skip semantic entirely.
        assert!(ChatCompletionsAdapter::canonical_text(&r).is_none());
    }

    #[test]
    fn empty_returns_none() {
        let r = req_from(json!({
            "model": "gpt-4o",
            "messages": [{"role": "assistant", "content": "only assistant"}]
        }));
        // No user/system content -> no canonical text.
        assert!(ChatCompletionsAdapter::canonical_text(&r).is_none());
    }
}
