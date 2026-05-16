//! Minimal MCP client over `streamable_http` (and `sse` stub).
//!
//! Implements JSON-RPC 2.0 + the MCP `initialize`, `tools/list`, and
//! `tools/call` calls. The first two power the discovery cache; the
//! third is invoked by [`crate::mcp::manager::McpManager::invoke_tool`]
//! either from the admin "test invocation" endpoint or from the
//! chat-completions tool-execution loop.

use std::{collections::HashMap, time::Duration};

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::config::entities::{McpServer, McpTransport};

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const CLIENT_NAME: &str = "llmrails";

#[derive(Debug, Error)]
pub enum McpError {
    #[error("unsupported transport: {0:?}")]
    UnsupportedTransport(McpTransport),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("json decode: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid response: {0}")]
    InvalidResponse(String),
    #[error("server returned error code {code}: {message}")]
    JsonRpc { code: i64, message: String },
}

/// Wire-side result from a successful `tools/call`. The MCP spec
/// permits `content` blocks of type `text`, `image`, `resource`, etc.
/// For M3b we surface them as-is and let the adapter layer turn them
/// into an upstream-friendly string. `is_error` is reflected back from
/// the server: a `false` (or absent) value means the model can act on
/// the result, a `true` value means the tool reported an in-band error.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct McpToolCallResult {
    #[serde(default)]
    #[schema(value_type = serde_json::Value)]
    pub content: Value,
    /// The MCP spec uses `isError` on the wire; accept both spellings
    /// so older implementations interop, but always emit camel-case
    /// back out.
    #[serde(default, rename = "isError", alias = "is_error")]
    pub is_error: bool,
}

/// One tool as advertised by an MCP server. Mirrors the wire shape
/// in the spec — kept lean so the cache stays cheap.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct McpTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema describing the tool's arguments.
    #[serde(
        default,
        rename = "inputSchema",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = serde_json::Value)]
    pub input_schema: Option<Value>,
}

/// Active MCP client. One per server entity. Cheap to clone — wraps
/// a `reqwest::Client` (which is already Arc internally) plus a
/// per-server session id.
#[derive(Debug, Clone)]
pub struct McpClient {
    http: reqwest::Client,
    url: String,
    headers: HeaderMap,
    transport: McpTransport,
    session_id: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

#[derive(Serialize)]
struct JsonRpcRequest<'a> {
    jsonrpc: &'static str,
    id: u64,
    method: &'a str,
    #[serde(skip_serializing_if = "Value::is_null")]
    params: Value,
}

#[derive(Deserialize)]
struct JsonRpcResponse {
    #[serde(default)]
    result: Value,
    #[serde(default)]
    error: Option<JsonRpcError>,
}

#[derive(Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

impl McpClient {
    pub fn new(server: &McpServer) -> Result<Self, McpError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        for (k, v) in &server.headers {
            let Ok(name) = HeaderName::from_bytes(k.as_bytes()) else {
                continue;
            };
            let Ok(value) = HeaderValue::from_str(v) else {
                continue;
            };
            headers.insert(name, value);
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(server.timeout_ms.max(100) as u64))
            .build()?;
        Ok(Self {
            http,
            url: server.url.clone(),
            headers,
            transport: server.transport,
            session_id: std::sync::Arc::new(std::sync::Mutex::new(None)),
        })
    }

    /// Initialize → tools/list. Returns the tool list. Initialize is
    /// re-run on every probe so that session reset on the server
    /// side doesn't poison the cache forever.
    pub async fn probe(&self) -> Result<Vec<McpTool>, McpError> {
        if !matches!(self.transport, McpTransport::StreamableHttp) {
            // M1 ships streamable_http only. SSE follow-up.
            return Err(McpError::UnsupportedTransport(self.transport));
        }
        self.initialize().await?;
        // Many MCP servers require an "initialized" notification
        // after the handshake before they'll answer regular calls.
        let _ = self.notify("notifications/initialized", Value::Null).await;
        let list = self.send("tools/list", Value::Null).await?;
        let tools: Vec<McpTool> = match list.get("tools") {
            Some(arr) => serde_json::from_value(arr.clone())?,
            None => Vec::new(),
        };
        Ok(tools)
    }

    /// Execute a single tool by name with the given arguments object.
    /// Returns the raw `result` payload from the server — the caller
    /// is responsible for converting it to the upstream model's tool
    /// result message shape (`content` array per the spec).
    ///
    /// Requires that `probe()` has been called at least once on this
    /// client so the session id is set. The manager guarantees this
    /// by running a boot probe; the admin-side test-invocation
    /// endpoint also runs a probe if the cache is empty.
    pub async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<McpToolCallResult, McpError> {
        if !matches!(self.transport, McpTransport::StreamableHttp) {
            return Err(McpError::UnsupportedTransport(self.transport));
        }
        // The session may have expired between the last probe and
        // this invocation. The cheapest recovery is to re-handshake
        // unconditionally — `initialize` + `notifications/initialized`
        // is a few ms over a kept-alive connection. We could make this
        // smarter (try once, only re-handshake on session-closed
        // errors) — wait for profiles to show it.
        if self
            .session_id
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .is_none()
        {
            self.initialize().await?;
            let _ = self.notify("notifications/initialized", Value::Null).await;
        }
        let params = json!({
            "name": tool_name,
            "arguments": if arguments.is_null() { json!({}) } else { arguments },
        });
        let result = self.send("tools/call", params).await?;
        let parsed: McpToolCallResult = serde_json::from_value(result.clone())?;
        Ok(parsed)
    }

    async fn initialize(&self) -> Result<(), McpError> {
        let params = json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION") },
        });
        let _ = self.send("initialize", params).await?;
        Ok(())
    }

    /// Fire a JSON-RPC notification (no id, no response expected).
    async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        let body = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": if params.is_null() { json!({}) } else { params },
        });
        let mut req = self.http.post(&self.url).headers(self.headers.clone());
        if let Some(sid) = self.session_id.lock().ok().and_then(|g| g.clone()) {
            req = req.header("Mcp-Session-Id", sid);
        }
        let _ = req.body(body.to_string()).send().await?;
        Ok(())
    }

    /// Send a JSON-RPC request and return the `result`. Captures the
    /// `Mcp-Session-Id` response header on first call so subsequent
    /// calls pass it back (per the streamable-http transport spec).
    pub async fn send(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = next_id();
        let req = JsonRpcRequest {
            jsonrpc: "2.0",
            id,
            method,
            params: if params.is_null() {
                Value::Null
            } else {
                params
            },
        };
        let body = serde_json::to_string(&req)?;

        let mut http_req = self.http.post(&self.url).headers(self.headers.clone());
        if let Some(sid) = self.session_id.lock().ok().and_then(|g| g.clone()) {
            http_req = http_req.header("Mcp-Session-Id", sid);
        }
        let resp = http_req.body(body).send().await?;

        // Capture session id off the response headers if the server
        // assigned one. Spec says it appears on the response to
        // `initialize`.
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
            && let Ok(mut guard) = self.session_id.lock()
        {
            *guard = Some(sid);
        }

        let status = resp.status();
        let ct = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(McpError::InvalidResponse(format!(
                "{status}: {}",
                text.chars().take(400).collect::<String>()
            )));
        }
        // streamable-http servers may return either application/json
        // or text/event-stream. Handle both — the JSON-RPC payload is
        // the same; only the framing differs.
        let parsed: JsonRpcResponse = if ct.starts_with("text/event-stream") {
            let json_line = extract_sse_data(&text)
                .ok_or_else(|| McpError::InvalidResponse("no data: line in SSE response".into()))?;
            serde_json::from_str(&json_line)?
        } else {
            serde_json::from_str(&text)?
        };
        if let Some(err) = parsed.error {
            return Err(McpError::JsonRpc {
                code: err.code,
                message: err.message,
            });
        }
        Ok(parsed.result)
    }
}

fn extract_sse_data(body: &str) -> Option<String> {
    for line in body.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            return Some(rest.trim().to_string());
        }
    }
    None
}

fn next_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ID: AtomicU64 = AtomicU64::new(1);
    ID.fetch_add(1, Ordering::Relaxed)
}

/// Visible-from-outside accessor for tests / debugging.
#[allow(dead_code)]
pub fn ack_unused_headers(_: HashMap<String, String>) {}
