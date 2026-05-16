use std::collections::BTreeMap;

use super::message_attributes::{MessageContentView, MessageView, OutputMessageView, ToolCallView};
use crate::{
    gateway::types::openai::{
        ChatCompletionChunk, ChatMessage, FunctionCall, MessageContent, ToolCall,
    },
    proxy::{
        handlers::format_handler::PendingToolCall,
        utils::trace::span_message_attributes::output_message_span_properties,
    },
};

#[derive(Default)]
struct StreamOutputToolCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

#[derive(Default)]
struct StreamOutputChoice {
    role: Option<String>,
    content: String,
    tool_calls: BTreeMap<usize, StreamOutputToolCall>,
    finish_reason: Option<String>,
}

#[derive(Default)]
pub(crate) struct StreamOutputCollector {
    choices: BTreeMap<u32, StreamOutputChoice>,
}

impl StreamOutputCollector {
    pub(crate) fn record_chunk(&mut self, chunk: &ChatCompletionChunk) {
        for choice in &chunk.choices {
            let output_choice = self.choices.entry(choice.index).or_default();

            if let Some(role) = &choice.delta.role {
                output_choice.role = Some(role.clone());
            }

            if let Some(content) = &choice.delta.content {
                output_choice.content.push_str(content);
            }

            if let Some(tool_calls) = &choice.delta.tool_calls {
                for tool_call in tool_calls {
                    let output_tool_call =
                        output_choice.tool_calls.entry(tool_call.index).or_default();

                    if let Some(id) = &tool_call.id {
                        output_tool_call.id = Some(id.clone());
                    }

                    if let Some(function) = &tool_call.function {
                        if let Some(name) = &function.name {
                            output_tool_call.name = Some(name.clone());
                        }

                        if let Some(arguments) = &function.arguments {
                            output_tool_call.arguments.push_str(arguments);
                        }
                    }
                }
            }

            if let Some(finish_reason) = &choice.finish_reason {
                output_choice.finish_reason = Some(finish_reason.clone());
            }
        }
    }

    pub(crate) fn output_message_span_properties(&self) -> Vec<(String, String)> {
        output_message_span_properties(&self.output_message_views())
    }

    /// Concatenated assistant content text across choices. Used to
    /// populate the captured response body for streaming requests
    /// in the LLM-logs viewer. Returns `None` when no choice
    /// produced any content.
    pub(crate) fn assembled_text(&self) -> Option<String> {
        let mut out = String::new();
        for choice in self.choices.values() {
            if !choice.content.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&choice.content);
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// True when any choice ended with `finish_reason == "tool_calls"`
    /// AND has at least one accumulated call. Used by the streaming
    /// passthrough loop to decide whether to dispatch + re-stream.
    pub(crate) fn finished_with_tool_calls(&self) -> bool {
        self.choices
            .values()
            .any(|c| c.finish_reason.as_deref() == Some("tool_calls") && !c.tool_calls.is_empty())
    }

    /// Assemble the accumulated assistant turn (text + tool_calls)
    /// into a `ChatMessage` so it can be appended to `request.messages`
    /// before the next upstream call. Uses choice 0 — the streaming
    /// loop dispatches only the primary choice's tool calls.
    pub(crate) fn assistant_turn_message(&self) -> Option<ChatMessage> {
        let primary = self.choices.values().next()?;
        let tool_calls: Vec<ToolCall> = primary
            .tool_calls
            .values()
            .filter_map(|tc| {
                let name = tc.name.clone()?;
                let id = tc.id.clone()?;
                Some(ToolCall {
                    id,
                    r#type: "function".to_string(),
                    function: FunctionCall {
                        name,
                        arguments: tc.arguments.clone(),
                    },
                })
            })
            .collect();
        Some(ChatMessage {
            role: "assistant".to_string(),
            content: if primary.content.is_empty() {
                None
            } else {
                Some(MessageContent::Text(primary.content.clone()))
            },
            name: None,
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            tool_call_id: None,
        })
    }

    /// Drain the accumulated tool_calls into the gateway's neutral
    /// `PendingToolCall` shape. Only emits entries that have both an
    /// id and a name (partial accumulation = ignore — the model didn't
    /// finish a coherent call, no point dispatching).
    pub(crate) fn drain_pending_tool_calls(&mut self) -> Vec<PendingToolCall> {
        let mut out = Vec::new();
        for choice in self.choices.values_mut() {
            let drained = std::mem::take(&mut choice.tool_calls);
            for (_, tc) in drained {
                let (Some(id), Some(name)) = (tc.id, tc.name) else {
                    continue;
                };
                let arguments = serde_json::from_str::<serde_json::Value>(&tc.arguments)
                    .unwrap_or(serde_json::Value::Object(Default::default()));
                out.push(PendingToolCall {
                    id,
                    name,
                    arguments,
                });
            }
        }
        out
    }

    /// Reset between iterations of the streaming passthrough loop so
    /// the next leg's chunks accumulate cleanly.
    pub(crate) fn reset_for_next_turn(&mut self) {
        self.choices.clear();
    }

    fn output_message_views(&self) -> Vec<OutputMessageView> {
        self.choices
            .values()
            .map(|choice| OutputMessageView {
                message: MessageView {
                    role: choice.role.clone().unwrap_or_else(|| "assistant".into()),
                    content: (!choice.content.is_empty())
                        .then(|| MessageContentView::Text(choice.content.clone())),
                    name: None,
                    tool_calls: choice
                        .tool_calls
                        .values()
                        .filter_map(|tool_call| {
                            tool_call.name.clone().map(|name| ToolCallView {
                                id: tool_call.id.clone(),
                                name,
                                arguments: tool_call.arguments.clone(),
                            })
                        })
                        .collect(),
                    tool_call_id: None,
                },
                finish_reason: choice.finish_reason.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::types::openai::{
        ChatCompletionChunk, ChatCompletionChunkChoice, ChatCompletionChunkDelta,
        ChunkFunctionCall, ChunkToolCall,
    };

    fn chunk(
        idx: u32,
        delta: ChatCompletionChunkDelta,
        finish: Option<&str>,
    ) -> ChatCompletionChunk {
        ChatCompletionChunk {
            id: "chatcmpl-1".into(),
            object: "chat.completion.chunk".into(),
            created: 0,
            model: "gpt-test".into(),
            choices: vec![ChatCompletionChunkChoice {
                index: idx,
                delta,
                finish_reason: finish.map(String::from),
            }],
            usage: None,
            system_fingerprint: None,
        }
    }

    fn tc(index: usize, id: Option<&str>, name: Option<&str>, args: Option<&str>) -> ChunkToolCall {
        ChunkToolCall {
            index,
            id: id.map(String::from),
            r#type: None,
            function: Some(ChunkFunctionCall {
                name: name.map(String::from),
                arguments: args.map(String::from),
            }),
        }
    }

    #[test]
    fn finished_with_tool_calls_requires_finish_reason_and_call() {
        let mut c = StreamOutputCollector::default();
        // No tool calls yet.
        assert!(!c.finished_with_tool_calls());
        c.record_chunk(&chunk(
            0,
            ChatCompletionChunkDelta {
                role: None,
                content: None,
                tool_calls: Some(vec![tc(0, Some("call_1"), Some("get_weather"), Some("{}"))]),
            },
            None,
        ));
        // Calls present but no finish_reason → still not "finished".
        assert!(!c.finished_with_tool_calls());
        // Now stamp finish_reason.
        c.record_chunk(&chunk(
            0,
            ChatCompletionChunkDelta {
                role: None,
                content: None,
                tool_calls: None,
            },
            Some("tool_calls"),
        ));
        assert!(c.finished_with_tool_calls());
    }

    #[test]
    fn drain_assembles_streamed_tool_call_deltas() {
        let mut c = StreamOutputCollector::default();
        // Deltas come piecemeal: id+name first, args split across chunks.
        c.record_chunk(&chunk(
            0,
            ChatCompletionChunkDelta {
                role: Some("assistant".into()),
                content: None,
                tool_calls: Some(vec![tc(
                    0,
                    Some("call_1"),
                    Some("get_weather"),
                    Some("{\"city\""),
                )]),
            },
            None,
        ));
        c.record_chunk(&chunk(
            0,
            ChatCompletionChunkDelta {
                role: None,
                content: None,
                tool_calls: Some(vec![tc(0, None, None, Some(":\"SF\"}"))]),
            },
            None,
        ));
        c.record_chunk(&chunk(
            0,
            ChatCompletionChunkDelta {
                role: None,
                content: None,
                tool_calls: None,
            },
            Some("tool_calls"),
        ));
        assert!(c.finished_with_tool_calls());

        let pending = c.drain_pending_tool_calls();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "call_1");
        assert_eq!(pending[0].name, "get_weather");
        assert_eq!(pending[0].arguments, serde_json::json!({"city": "SF"}));
    }

    #[test]
    fn drain_skips_partial_tool_calls_missing_id_or_name() {
        let mut c = StreamOutputCollector::default();
        c.record_chunk(&chunk(
            0,
            ChatCompletionChunkDelta {
                role: None,
                content: None,
                // No id — model never finished the call header before the stream ended.
                tool_calls: Some(vec![tc(0, None, Some("get_weather"), Some("{}"))]),
            },
            Some("tool_calls"),
        ));
        let pending = c.drain_pending_tool_calls();
        assert!(pending.is_empty());
    }

    #[test]
    fn reset_for_next_turn_clears_all_choice_state() {
        let mut c = StreamOutputCollector::default();
        c.record_chunk(&chunk(
            0,
            ChatCompletionChunkDelta {
                role: Some("assistant".into()),
                content: Some("hi".into()),
                tool_calls: Some(vec![tc(0, Some("x"), Some("y"), Some("{}"))]),
            },
            Some("tool_calls"),
        ));
        assert!(c.finished_with_tool_calls());
        let _ = c.drain_pending_tool_calls();
        c.reset_for_next_turn();
        assert!(!c.finished_with_tool_calls());
        assert!(c.assembled_text().is_none());
    }

    #[test]
    fn assistant_turn_message_carries_content_and_tool_calls() {
        let mut c = StreamOutputCollector::default();
        c.record_chunk(&chunk(
            0,
            ChatCompletionChunkDelta {
                role: Some("assistant".into()),
                content: Some("calling tool".into()),
                tool_calls: Some(vec![tc(0, Some("call_1"), Some("foo"), Some("{}"))]),
            },
            Some("tool_calls"),
        ));
        let turn = c.assistant_turn_message().expect("turn");
        assert_eq!(turn.role, "assistant");
        let calls = turn.tool_calls.expect("tool_calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].function.name, "foo");
    }
}
