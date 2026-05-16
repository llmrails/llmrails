//! MCP (Model Context Protocol) server registry entity.
//!
//! Each row points at one MCP server the gateway can talk to. The
//! runtime connection manager (`src/mcp/manager.rs`) opens a client
//! per enabled row, periodically refreshes the tool list, and serves
//! cached tool metadata to the rest of the gateway. M3 wires
//! invocation into the chat-completion path; M1 ships discovery +
//! storage only.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ConfigProvider, EntityStore, IndexFn, ResourceEntry};
use crate::utils::jsonschema::format_evaluation_error;

static SCHEMA: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("mcp-schema.json"))
        .expect("Invalid JSON document for McpServer schema")
});
pub static SCHEMA_VALIDATOR: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    jsonschema::validator_for(&SCHEMA).expect("Invalid JSON schema for McpServer")
});

/// Wire-side transport selector. `streamable_http` is the modern,
/// single-endpoint JSON-RPC over POST flavour; `sse` is the legacy
/// two-endpoint variant. The connection manager picks the right
/// client implementation off this enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    StreamableHttp,
    Sse,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpServer {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub transport: McpTransport,
    pub url: String,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    /// Per-request HTTP timeout. Defaults to 10 s.
    #[serde(
        default = "default_timeout_ms",
        skip_serializing_if = "is_default_timeout"
    )]
    pub timeout_ms: u32,
    /// How often the manager refreshes the cached tool list. Defaults
    /// to 60 s.
    #[serde(
        default = "default_refresh_interval_secs",
        skip_serializing_if = "is_default_refresh"
    )]
    pub refresh_interval_secs: u32,
    #[serde(default = "default_enabled", skip_serializing_if = "is_enabled")]
    pub enabled: bool,
}

fn default_timeout_ms() -> u32 {
    10_000
}
fn is_default_timeout(v: &u32) -> bool {
    *v == 10_000
}
fn default_refresh_interval_secs() -> u32 {
    60
}
fn is_default_refresh(v: &u32) -> bool {
    *v == 60
}
fn default_enabled() -> bool {
    true
}
fn is_enabled(v: &bool) -> bool {
    *v
}

fn validate(key: &str, value: &McpServer) -> Result<(), String> {
    let evaluation =
        SCHEMA_VALIDATOR.evaluate(&serde_json::to_value(value).map_err(|e| format!("{e}"))?);
    if !evaluation.flag().valid {
        return Err(format!(
            r#"JSON schema validation error on MCP server "{key}": {}"#,
            format_evaluation_error(&evaluation)
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct McpServersStore {
    store: EntityStore<McpServer>,
}

static INDEX_FNS: &[IndexFn<McpServer>] = &[("by_name", |s: &McpServer| Some(s.name.clone()))];

impl McpServersStore {
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        Self {
            store: EntityStore::new(
                provider,
                "/mcp-servers/",
                "mcp_servers",
                Some(validate),
                INDEX_FNS,
            )
            .await,
        }
    }

    pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<McpServer>>> {
        self.store.list()
    }

    pub fn get_by_name(&self, name: &str) -> Option<ResourceEntry<McpServer>> {
        self.store.get_by_secondary("by_name", name)
    }
}

// ── Tool groups ──────────────────────────────────────────────────────────────

static GROUP_SCHEMA: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("mcp-group-schema.json"))
        .expect("Invalid JSON document for McpToolGroup schema")
});
pub static GROUP_SCHEMA_VALIDATOR: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    jsonschema::validator_for(&GROUP_SCHEMA).expect("Invalid JSON schema for McpToolGroup")
});

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpToolGroupServer {
    /// References an [`McpServer`] entity id.
    pub server_id: String,
    /// Whitelist of tool names exposed through this group. Empty /
    /// missing = expose every tool the server advertises.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpToolGroup {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub servers: Vec<McpToolGroupServer>,
    #[serde(default = "default_enabled", skip_serializing_if = "is_enabled")]
    pub enabled: bool,
}

fn validate_group(key: &str, value: &McpToolGroup) -> Result<(), String> {
    let evaluation =
        GROUP_SCHEMA_VALIDATOR.evaluate(&serde_json::to_value(value).map_err(|e| format!("{e}"))?);
    if !evaluation.flag().valid {
        return Err(format!(
            r#"JSON schema validation error on MCP tool group "{key}": {}"#,
            format_evaluation_error(&evaluation)
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct McpToolGroupsStore {
    store: EntityStore<McpToolGroup>,
}

static GROUP_INDEX_FNS: &[IndexFn<McpToolGroup>] =
    &[("by_name", |g: &McpToolGroup| Some(g.name.clone()))];

impl McpToolGroupsStore {
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        Self {
            store: EntityStore::new(
                provider,
                "/mcp-tool-groups/",
                "mcp_tool_groups",
                Some(validate_group),
                GROUP_INDEX_FNS,
            )
            .await,
        }
    }

    pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<McpToolGroup>>> {
        self.store.list()
    }

    pub fn get_by_name(&self, name: &str) -> Option<ResourceEntry<McpToolGroup>> {
        self.store.get_by_secondary("by_name", name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_valid() {
        assert!(jsonschema::meta::is_valid(&SCHEMA));
    }

    #[test]
    fn minimal_round_trip() {
        let v: McpServer = serde_json::from_value(serde_json::json!({
            "name": "github-mcp",
            "transport": "streamable_http",
            "url": "https://mcp.example.com/mcp"
        }))
        .unwrap();
        assert_eq!(v.transport, McpTransport::StreamableHttp);
        assert_eq!(v.timeout_ms, 10_000);
        assert_eq!(v.refresh_interval_secs, 60);
        assert!(v.enabled);
    }

    #[test]
    fn rejects_invalid_transport() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "transport": "websocket",
            "url": "http://x"
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn rejects_non_http_url() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "transport": "sse",
            "url": "stdio://bad"
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn accepts_headers() {
        let v: McpServer = serde_json::from_value(serde_json::json!({
            "name": "with-auth",
            "transport": "streamable_http",
            "url": "https://mcp.example.com/mcp",
            "headers": { "Authorization": "Bearer abc" }
        }))
        .unwrap();
        assert_eq!(
            v.headers.get("Authorization").map(String::as_str),
            Some("Bearer abc")
        );
    }

    #[test]
    fn timeout_capped() {
        let e = SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "transport": "sse",
            "url": "https://x",
            "timeout_ms": 999_999
        }));
        assert!(!e.flag().valid);
    }

    #[test]
    fn group_schema_valid() {
        assert!(jsonschema::meta::is_valid(&GROUP_SCHEMA));
    }

    #[test]
    fn group_minimal_round_trip() {
        let v: McpToolGroup = serde_json::from_value(serde_json::json!({
            "name": "github-tools",
            "servers": [{ "server_id": "abc123" }]
        }))
        .unwrap();
        assert_eq!(v.servers.len(), 1);
        assert!(v.servers[0].allowed_tools.is_empty());
        assert!(v.enabled);
    }

    #[test]
    fn group_rejects_zero_servers() {
        let e = GROUP_SCHEMA_VALIDATOR.evaluate(&serde_json::json!({
            "name": "x",
            "servers": []
        }));
        assert!(!e.flag().valid);
    }
}
