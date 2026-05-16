//! Admin CRUD for [`McpServer`] resources + cached tool-list reads.

use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use http::StatusCode;
use serde::Serialize;
use uuid::Uuid;

use crate::{
    admin::{
        AppState,
        types::{APIError, DeleteResponse, ItemResponse, ListResponse},
    },
    config::{
        PutEntry,
        entities::{
            McpServer, McpToolGroup,
            mcp::{GROUP_SCHEMA_VALIDATOR, SCHEMA_VALIDATOR},
        },
    },
    mcp::ServerToolCache,
    utils::jsonschema::format_evaluation_error,
};

pub const OPENAPI_TAG: &str = "MCP";

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/servers",
    tag = OPENAPI_TAG,
    responses((status = 200, description = "list", body = ListResponse<ItemResponse<McpServer>>))
)]
pub async fn list(State(state): State<AppState>) -> Response {
    let data = match state
        .config_provider
        .get_all::<serde_json::Value>("/mcp-servers")
        .await
    {
        Ok(d) => d,
        Err(err) => return APIError::from_config_error(err).into_response(),
    };
    ListResponse {
        total: data.len(),
        list: data
            .into_iter()
            .map(|item| ItemResponse {
                key: item.key,
                value: item.value,
                created_index: Some(item.create_revision),
                modified_index: Some(item.mod_revision),
            })
            .collect(),
    }
    .into_response()
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/servers/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "MCP server id")),
    responses((status = 200, description = "get", body = ItemResponse<McpServer>))
)]
pub async fn get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/mcp-servers/{id}");
    let data = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return APIError::NotFound(format!("MCP server {id} not found")).into_response();
        }
        Err(err) => return APIError::from_config_error(err).into_response(),
    };
    ItemResponse {
        key,
        value: data.value,
        created_index: Some(data.create_revision),
        modified_index: Some(data.mod_revision),
    }
    .into_response()
}

#[utoipa::path(
    post,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/servers",
    tag = OPENAPI_TAG,
    responses((status = 201, description = "created", body = ItemResponse<McpServer>))
)]
pub async fn post(State(state): State<AppState>, body: Bytes) -> Response {
    update(state, &Uuid::new_v4().to_string(), body).await
}

#[utoipa::path(
    put,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/servers/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "MCP server id")),
    responses((status = 200, description = "updated", body = ItemResponse<McpServer>))
)]
pub async fn put(State(state): State<AppState>, Path(id): Path<String>, body: Bytes) -> Response {
    update(state, &id, body).await
}

#[utoipa::path(
    delete,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/servers/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "MCP server id")),
    responses((status = 200, description = "deleted", body = DeleteResponse))
)]
pub async fn delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/mcp-servers/{id}");
    match state.config_provider.delete(&key).await {
        Ok(deleted) if deleted > 0 => DeleteResponse { deleted, key }.into_response(),
        Ok(_) => APIError::NotFound(format!("MCP server {id} not found")).into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct McpServerStat {
    pub server_id: String,
    pub server_name: String,
    pub enabled: bool,
    pub url: String,
    pub transport: String,
    pub last_refresh_unix: u64,
    pub tools_count: usize,
    pub last_error: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct McpStatsResponse {
    pub servers_total: usize,
    pub servers_enabled: usize,
    pub servers_disabled: usize,
    pub tool_groups_total: usize,
    pub tools_total: usize,
    pub probes_in_error: usize,
    pub servers: Vec<McpServerStat>,
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/stats",
    tag = OPENAPI_TAG,
    responses((status = 200, description = "MCP gateway health + per-server probe state", body = McpStatsResponse))
)]
pub async fn stats(State(state): State<AppState>) -> Response {
    let servers = state.resources.mcp_servers.list();
    let groups = state.resources.mcp_tool_groups.list();
    let cache_rows = state.mcp().snapshot();

    let mut servers_enabled = 0usize;
    let mut rows: Vec<McpServerStat> = Vec::with_capacity(servers.len());
    let mut tools_total = 0usize;
    let mut probes_in_error = 0usize;

    for (key, entry) in servers.iter() {
        let id = key.trim_start_matches("/mcp-servers/").to_string();
        if entry.enabled {
            servers_enabled += 1;
        }
        let cache = cache_rows
            .iter()
            .find(|(cid, _)| cid == &id)
            .map(|(_, c)| c.clone());
        let tools_count = cache.as_ref().map(|c| c.tools.len()).unwrap_or(0);
        let last_refresh_unix = cache.as_ref().map(|c| c.last_refresh_unix).unwrap_or(0);
        let last_error = cache.as_ref().and_then(|c| c.last_error.clone());
        tools_total += tools_count;
        if last_error.is_some() {
            probes_in_error += 1;
        }
        rows.push(McpServerStat {
            server_id: id,
            server_name: entry.name.clone(),
            enabled: entry.enabled,
            url: entry.url.clone(),
            transport: serde_json::to_value(entry.transport)
                .ok()
                .and_then(|v| v.as_str().map(|s| s.to_string()))
                .unwrap_or_default(),
            last_refresh_unix,
            tools_count,
            last_error,
        });
    }
    rows.sort_by(|a, b| a.server_name.cmp(&b.server_name));

    let servers_total = servers.len();
    Json(McpStatsResponse {
        servers_total,
        servers_enabled,
        servers_disabled: servers_total - servers_enabled,
        tool_groups_total: groups.len(),
        tools_total,
        probes_in_error,
        servers: rows,
    })
    .into_response()
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ServerToolsResponse {
    pub server_id: String,
    pub tools_count: usize,
    pub last_refresh_unix: u64,
    pub last_error: Option<String>,
    pub tools: Vec<crate::mcp::McpTool>,
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/servers/{id}/tools",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "MCP server id")),
    responses((status = 200, description = "cached tool list", body = ServerToolsResponse))
)]
pub async fn tools(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let cache = state.mcp().tools_for(&id).unwrap_or(ServerToolCache {
        tools: Vec::new(),
        last_refresh_unix: 0,
        last_error: None,
    });
    Json(ServerToolsResponse {
        server_id: id,
        tools_count: cache.tools.len(),
        last_refresh_unix: cache.last_refresh_unix,
        last_error: cache.last_error,
        tools: cache.tools,
    })
    .into_response()
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ActivityListResponse {
    pub total: usize,
    pub events: Vec<crate::mcp::McpActivityEvent>,
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/activity",
    tag = OPENAPI_TAG,
    params(("limit" = Option<usize>, Query, description = "Maximum events to return (default 100, max 500)")),
    responses((status = 200, description = "Recent tool invocations, newest-first", body = ActivityListResponse))
)]
pub async fn activity(
    State(state): State<AppState>,
    axum::extract::Query(q): axum::extract::Query<ActivityQuery>,
) -> Response {
    let limit = q.limit.unwrap_or(100).min(500);
    let events = state.mcp().activity().snapshot(limit);
    Json(ActivityListResponse {
        total: events.len(),
        events,
    })
    .into_response()
}

#[derive(Debug, serde::Deserialize)]
pub struct ActivityQuery {
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
pub struct InvokeToolRequest {
    /// Tool name as advertised by the server.
    pub tool_name: String,
    /// JSON object of tool arguments. The tool's `inputSchema` defines
    /// the expected shape — this layer doesn't validate against it.
    #[serde(default)]
    #[schema(value_type = serde_json::Value)]
    pub arguments: serde_json::Value,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct InvokeToolResponse {
    pub server_id: String,
    pub tool_name: String,
    pub duration_ms: u64,
    #[schema(value_type = serde_json::Value)]
    pub result: serde_json::Value,
    pub is_error: bool,
}

#[utoipa::path(
    post,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/servers/{id}/invoke",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "MCP server id")),
    responses((status = 200, description = "tool invocation result", body = InvokeToolResponse))
)]
pub async fn invoke(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<InvokeToolRequest>,
) -> Response {
    let started = std::time::Instant::now();
    match state
        .mcp()
        .invoke_tool_with_source(&id, &body.tool_name, body.arguments, "admin")
        .await
    {
        Ok(res) => Json(InvokeToolResponse {
            server_id: id,
            tool_name: body.tool_name,
            duration_ms: started.elapsed().as_millis() as u64,
            result: res.content,
            is_error: res.is_error,
        })
        .into_response(),
        Err(err) => APIError::BadRequest(format!("invoke failed: {err}")).into_response(),
    }
}

#[utoipa::path(
    post,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/servers/{id}/probe",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "MCP server id")),
    responses((status = 200, description = "fresh tool list", body = ServerToolsResponse))
)]
pub async fn probe(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.mcp().probe_now(&id).await {
        Ok(tools) => Json(ServerToolsResponse {
            server_id: id,
            tools_count: tools.len(),
            last_refresh_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            last_error: None,
            tools,
        })
        .into_response(),
        Err(err) => {
            APIError::BadRequest(format!("probe failed: {err}")).into_response()
        }
    }
}

async fn update(state: AppState, id: &str, body: Bytes) -> Response {
    let key = format!("/mcp-servers/{id}");
    let value = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(v) => v,
        Err(err) => return APIError::BadRequest(format!("Invalid JSON: {err}")).into_response(),
    };
    let evaluation = SCHEMA_VALIDATOR.evaluate(&value);
    if !evaluation.flag().valid {
        return APIError::BadRequest(format!(
            "JSON schema validation error: {}",
            format_evaluation_error(&evaluation)
        ))
        .into_response();
    }
    let row = match serde_json::from_value::<McpServer>(value) {
        Ok(v) => v,
        Err(err) => {
            return APIError::BadRequest(format!("Invalid MCP server: {err}")).into_response();
        }
    };
    if let Some(existing) = state.resources.mcp_servers.get_by_name(&row.name)
        && existing.id != id
    {
        return APIError::BadRequest(format!(
            "MCP server with name '{}' already exists",
            row.name
        ))
        .into_response();
    }
    match state.config_provider.put(&key, &row).await {
        Ok(PutEntry::Created) => (
            StatusCode::CREATED,
            ItemResponse {
                key,
                value: row,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Ok(PutEntry::Updated(_)) => (
            StatusCode::OK,
            ItemResponse {
                key,
                value: row,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

// ── Tool groups CRUD ─────────────────────────────────────────────────────────

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/tool-groups",
    tag = OPENAPI_TAG,
    responses((status = 200, description = "list", body = ListResponse<ItemResponse<McpToolGroup>>))
)]
pub async fn groups_list(State(state): State<AppState>) -> Response {
    let data = match state
        .config_provider
        .get_all::<serde_json::Value>("/mcp-tool-groups")
        .await
    {
        Ok(d) => d,
        Err(err) => return APIError::from_config_error(err).into_response(),
    };
    ListResponse {
        total: data.len(),
        list: data
            .into_iter()
            .map(|item| ItemResponse {
                key: item.key,
                value: item.value,
                created_index: Some(item.create_revision),
                modified_index: Some(item.mod_revision),
            })
            .collect(),
    }
    .into_response()
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/tool-groups/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "MCP tool group id")),
    responses((status = 200, description = "get", body = ItemResponse<McpToolGroup>))
)]
pub async fn groups_get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/mcp-tool-groups/{id}");
    let data = match state.config_provider.get::<serde_json::Value>(&key).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return APIError::NotFound(format!("MCP tool group {id} not found")).into_response();
        }
        Err(err) => return APIError::from_config_error(err).into_response(),
    };
    ItemResponse {
        key,
        value: data.value,
        created_index: Some(data.create_revision),
        modified_index: Some(data.mod_revision),
    }
    .into_response()
}

#[utoipa::path(
    post,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/tool-groups",
    tag = OPENAPI_TAG,
    responses((status = 201, description = "created", body = ItemResponse<McpToolGroup>))
)]
pub async fn groups_post(State(state): State<AppState>, body: Bytes) -> Response {
    groups_update(state, &Uuid::new_v4().to_string(), body).await
}

#[utoipa::path(
    put,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/tool-groups/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "MCP tool group id")),
    responses((status = 200, description = "updated", body = ItemResponse<McpToolGroup>))
)]
pub async fn groups_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    groups_update(state, &id, body).await
}

#[utoipa::path(
    delete,
    context_path = crate::admin::PATH_PREFIX,
    path = "/mcp/tool-groups/{id}",
    tag = OPENAPI_TAG,
    params(("id" = String, Path, description = "MCP tool group id")),
    responses((status = 200, description = "deleted", body = DeleteResponse))
)]
pub async fn groups_delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/mcp-tool-groups/{id}");
    match state.config_provider.delete(&key).await {
        Ok(deleted) if deleted > 0 => DeleteResponse { deleted, key }.into_response(),
        Ok(_) => APIError::NotFound(format!("MCP tool group {id} not found")).into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

async fn groups_update(state: AppState, id: &str, body: Bytes) -> Response {
    let key = format!("/mcp-tool-groups/{id}");
    let value = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(v) => v,
        Err(err) => return APIError::BadRequest(format!("Invalid JSON: {err}")).into_response(),
    };
    let evaluation = GROUP_SCHEMA_VALIDATOR.evaluate(&value);
    if !evaluation.flag().valid {
        return APIError::BadRequest(format!(
            "JSON schema validation error: {}",
            format_evaluation_error(&evaluation)
        ))
        .into_response();
    }
    let row = match serde_json::from_value::<McpToolGroup>(value) {
        Ok(v) => v,
        Err(err) => {
            return APIError::BadRequest(format!("Invalid MCP tool group: {err}")).into_response();
        }
    };
    if let Some(existing) = state.resources.mcp_tool_groups.get_by_name(&row.name)
        && existing.id != id
    {
        return APIError::BadRequest(format!(
            "MCP tool group with name '{}' already exists",
            row.name
        ))
        .into_response();
    }
    // Validate every referenced server id actually exists so the
    // UI can show meaningful errors instead of late failures at
    // invocation time.
    let servers = state.resources.mcp_servers.list();
    for s in &row.servers {
        if !servers.contains_key(s.server_id.as_str()) {
            return APIError::BadRequest(format!(
                "server_id '{}' does not match any registered MCP server",
                s.server_id
            ))
            .into_response();
        }
    }
    match state.config_provider.put(&key, &row).await {
        Ok(PutEntry::Created) => (
            StatusCode::CREATED,
            ItemResponse {
                key,
                value: row,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Ok(PutEntry::Updated(_)) => (
            StatusCode::OK,
            ItemResponse {
                key,
                value: row,
                created_index: None,
                modified_index: None,
            },
        )
            .into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}
