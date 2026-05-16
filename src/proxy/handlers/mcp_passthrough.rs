//! Streaming-passthrough loop for MCP-enabled routes.
//!
//! When [`crate::config::entities::Route::mcp_streaming_passthrough`]
//! is `true` and the adapter implements
//! [`FormatHandlerAdapter::streaming_passthrough_supported`], a
//! streaming chat-completions request runs end-to-end as SSE — chunks
//! flow to the client as they arrive from the upstream, the tool
//! loop runs in-band between turns, and the SSE stream is spliced
//! back together transparently.
//!
//! ## Architecture
//!
//! ```text
//!   client ←─ Sse(out_rx) ←─ mpsc(64) ←─ spawned loop ─→ gateway.chat()
//!                                                  ↓
//!                                      ToolCallAccumulator
//!                                                  ↓
//!                                            MCP invoke_tool
//!                                                  ↓
//!                                       new upstream stream → splice
//! ```
//!
//! ## Cancellation
//!
//! When the client disconnects, the SSE `Body` is dropped, which
//! drops `out_rx`. The next `out_tx.send` in the loop fails, the
//! task exits, and any in-flight `invoke_tool` future is dropped
//! mid-`.await` — Tokio's standard cancellation propagation.
//!
//! ## Back-pressure
//!
//! `mpsc::channel(64)` between the loop and the response stream
//! caps how far ahead of the client the upstream can race. A slow
//! client → `out_tx.send().await` parks the loop → upstream stops
//! being polled → reqwest's connection back-pressures the provider.
//! No memory bloat per request.
//!
//! ## Bounded iteration
//!
//! [`super::format_handler::MAX_TOOL_ITERATIONS`] caps how many
//! tool-call turns can fire on one request — same guard as the
//! non-streaming M3b loop.

use std::{convert::Infallible, time::Duration};

use axum::response::{
    IntoResponse, Response,
    sse::{Event as SseEvent, Sse},
};
use fastrace::Span;
use futures::stream::StreamExt;
use http::HeaderValue;
use llmrails_core::provider_instance::ProviderInstance;
use log::warn;
use tokio::sync::{mpsc, oneshot};

use crate::{
    gateway::{
        error::GatewayError,
        types::{common::Usage, response::ChatResponse},
    },
    mcp::{McpManager, ResolvedTool},
    proxy::{
        AppState, RequestContext,
        handlers::format_handler::{
            FormatHandlerAdapter, MAX_TOOL_ITERATIONS, PendingToolCall, ToolCallOutcome,
            merge_usage, tool_content_to_string,
        },
    },
    utils::future::maybe_timeout,
};

const CHANNEL_CAPACITY: usize = 64;

/// Run the streaming passthrough loop and return the SSE response.
///
/// The initial upstream stream + its usage receiver come from the
/// caller (format_handler has already paid for the first `gateway.chat`
/// call). Any further iterations call `gateway.chat` ourselves.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_streaming_passthrough_response<A>(
    state: AppState,
    mut request_ctx: RequestContext,
    request_data: A::Request,
    provider_instance: ProviderInstance,
    timeout: Option<Duration>,
    mcp_resolved: Vec<ResolvedTool>,
    initial_stream: crate::gateway::types::response::ChatResponseStream<A::Format>,
    initial_usage_rx: oneshot::Receiver<Usage>,
    span: Span,
) -> Result<Response, A::Error>
where
    A: FormatHandlerAdapter,
{
    let plugins = state.plugins().clone();
    let (out_tx, out_rx) = mpsc::channel::<Result<SseEvent, Infallible>>(CHANNEL_CAPACITY);

    let task_ctx = request_ctx.clone();
    let task_plugins = plugins.clone();
    let task_state = state.clone();
    tokio::spawn(passthrough_task::<A>(
        task_state,
        task_ctx,
        task_plugins,
        request_data,
        provider_instance,
        timeout,
        mcp_resolved,
        initial_stream,
        initial_usage_rx,
        span,
        out_tx,
    ));

    let stream = futures::stream::unfold(out_rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let mut response = Sse::new(stream).into_response();
    response
        .headers_mut()
        .insert("x-llmrails-mcp", HeaderValue::from_static("passthrough"));
    plugins
        .inject_response_headers(&mut request_ctx, response.headers_mut())
        .await;
    Ok(response)
}

/// The loop body. Owns the upstream stream, the accumulator, and the
/// mutable request body across iterations. Drops out when:
///   - the upstream's final turn has no tool_calls (clean end),
///   - the iteration cap is hit (safety net),
///   - the upstream errors,
///   - or the client disconnects (out_tx send fails).
#[allow(clippy::too_many_arguments)]
async fn passthrough_task<A>(
    state: AppState,
    mut request_ctx: RequestContext,
    plugins: crate::proxy::PluginRegistry,
    mut request_data: A::Request,
    provider_instance: ProviderInstance,
    timeout: Option<Duration>,
    mcp_resolved: Vec<ResolvedTool>,
    initial_stream: crate::gateway::types::response::ChatResponseStream<A::Format>,
    initial_usage_rx: oneshot::Receiver<Usage>,
    _span: Span,
    out_tx: mpsc::Sender<Result<SseEvent, Infallible>>,
) where
    A: FormatHandlerAdapter,
{
    let gateway = state.gateway();
    let mut upstream = initial_stream;
    let mut usage_rx: Option<oneshot::Receiver<Usage>> = Some(initial_usage_rx);
    let mut accumulated_usage = Usage::default();
    let mut saw_item = false;

    // The collector is reused across iterations. Each turn resets it
    // via `drain_tool_calls_into_request` so chunks accumulate fresh.
    let mut collector = A::Collector::default();

    for iter in 0..=MAX_TOOL_ITERATIONS {
        // Forward every chunk from the current upstream stream while
        // also feeding it into the accumulator.
        loop {
            match upstream.next().await {
                Some(Ok(chunk)) => {
                    saw_item = true;
                    A::record_stream_item(&mut collector, &chunk);
                    let event = A::serialize_stream_item(&chunk);
                    if out_tx.send(Ok(event)).await.is_err() {
                        return; // client gone
                    }
                }
                Some(Err(err)) => {
                    warn!("llmrails mcp passthrough: upstream stream error: {err}");
                    if let Some(event) = A::stream_error_event(&err) {
                        let _ = out_tx.send(Ok(event)).await;
                    }
                    finalize(&mut request_ctx, &plugins, &accumulated_usage).await;
                    return;
                }
                None => break, // upstream exhausted; check for tool_calls
            }
        }

        // Pick up upstream usage if it's been signalled by now.
        if let Some(rx) = usage_rx.take()
            && let Ok(u) = rx.await
        {
            merge_usage(&mut accumulated_usage, &u);
        }

        // Iteration cap: stop dispatching, let the client see the
        // last chunks and the end marker.
        if iter >= MAX_TOOL_ITERATIONS {
            break;
        }

        if !A::finished_with_tool_calls(&collector) {
            break;
        }

        // Dispatch the assembled tool calls. drain_tool_calls_into_request
        // also appends the assistant turn to the message history and
        // resets the collector so the next leg accumulates cleanly.
        let pending = A::drain_tool_calls_into_request(&mut request_data, &mut collector);
        if pending.is_empty() {
            break;
        }

        let outcomes = dispatch_tools(state.mcp().as_ref(), &mcp_resolved, &pending).await;
        A::append_tool_results(&mut request_data, &outcomes);

        // New upstream call. We re-use the same provider instance so
        // the conversation stays on the model that started the dance.
        let next = maybe_timeout(
            timeout,
            gateway.chat::<A::Format>(&request_data, &provider_instance),
        )
        .await;

        let chat_result = match next {
            Ok(r) => r,
            Err(_elapsed) => {
                let err = GatewayError::Internal("upstream timeout during tool loop".into());
                if let Some(event) = A::stream_error_event(&err) {
                    let _ = out_tx.send(Ok(event)).await;
                }
                finalize(&mut request_ctx, &plugins, &accumulated_usage).await;
                return;
            }
        };
        match chat_result {
            Ok(ChatResponse::Stream {
                stream,
                usage_rx: new_rx,
            }) => {
                upstream = stream;
                usage_rx = Some(new_rx);
            }
            Ok(ChatResponse::Complete { response, usage }) => {
                // Upstream downgraded to non-streaming mid-loop. Splice
                // the final response into our SSE stream via the same
                // replay hook the cache uses.
                merge_usage(&mut accumulated_usage, &usage);
                let body = match serde_json::to_value(&response) {
                    Ok(b) => b,
                    Err(err) => {
                        warn!("llmrails mcp passthrough: serialize response: {err}");
                        finalize(&mut request_ctx, &plugins, &accumulated_usage).await;
                        return;
                    }
                };
                if let Some(events) = A::replay_cached_chunks(&body) {
                    for event in events {
                        if out_tx.send(Ok(event)).await.is_err() {
                            return;
                        }
                    }
                }
                finalize(&mut request_ctx, &plugins, &accumulated_usage).await;
                return;
            }
            Err(err) => {
                warn!("llmrails mcp passthrough: upstream error: {err}");
                if let Some(event) = A::stream_error_event(&err) {
                    let _ = out_tx.send(Ok(event)).await;
                }
                finalize(&mut request_ctx, &plugins, &accumulated_usage).await;
                return;
            }
        }
    }

    if let Some(event) = A::end_of_stream_event(saw_item) {
        let _ = out_tx.send(Ok(event)).await;
    }
    finalize(&mut request_ctx, &plugins, &accumulated_usage).await;
}

/// Dispatch every pending tool call in sequence. Sequential keeps
/// failure containment simple and matches the M3b non-streaming loop
/// — parallel dispatch is an optimisation, not a correctness fix.
async fn dispatch_tools(
    manager: &McpManager,
    resolved: &[ResolvedTool],
    pending: &[PendingToolCall],
) -> Vec<ToolCallOutcome> {
    let mut outcomes = Vec::with_capacity(pending.len());
    for call in pending {
        let owning_server = resolved
            .iter()
            .find(|r| r.tool.name == call.name)
            .map(|r| r.server_id.clone());
        let (content, is_error) = match owning_server {
            Some(sid) => match manager
                .invoke_tool(&sid, &call.name, call.arguments.clone())
                .await
            {
                Ok(res) => (tool_content_to_string(&res.content), res.is_error),
                Err(err) => (format!("tool invocation failed: {err}"), true),
            },
            None => (
                format!(
                    "tool '{}' is not available in the route's tool groups",
                    call.name
                ),
                true,
            ),
        };
        outcomes.push(ToolCallOutcome {
            call_id: call.id.clone(),
            content,
            is_error,
        });
    }
    outcomes
}

/// Drive the plugin chain's post_upstream + final telemetry. Runs
/// even on error paths so spend / observability see the request's
/// accumulated cost across every leg of the loop.
async fn finalize(
    request_ctx: &mut RequestContext,
    plugins: &crate::proxy::PluginRegistry,
    usage: &Usage,
) {
    plugins.post_upstream(request_ctx, usage, true).await;
}
