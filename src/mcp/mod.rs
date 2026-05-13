//! MCP (Model Context Protocol) client + connection manager.
//!
//! M1 ships discovery only — given an `McpServer` row, the manager
//! connects, performs the JSON-RPC `initialize` handshake, calls
//! `tools/list`, and caches the result. Cached tool metadata is
//! served to the admin UI and (in M3) injected into chat-completion
//! requests.
//!
//! Architecture: one [`McpClient`] per server (Arc-shared), one
//! background refresh task per enabled server, one shared
//! [`ToolCache`] DashMap holding the latest snapshot. The hot path
//! reads from the cache with a single shard lookup — no network
//! per request.

pub mod activity;
pub mod client;
pub mod manager;
pub mod resolve;

pub use activity::{McpActivityEvent, McpActivityRing, McpEventBus, McpEventSink, TeeSink};
pub use client::{McpClient, McpError, McpTool, McpToolCallResult};
pub use manager::{McpManager, ServerToolCache};
pub use resolve::{ResolvedTool, resolve_tools};
