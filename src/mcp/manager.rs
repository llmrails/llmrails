//! MCP connection manager.
//!
//! Spawned at gateway boot. Reads the `mcp_servers` store, opens one
//! [`McpClient`] per enabled server, runs a periodic probe per
//! server, and caches the tool list. The cache is the read surface
//! for the admin UI and (later) the chat-completions invocation
//! pipeline.
//!
//! ## Lifecycle
//!
//! - Boot: do a one-shot probe of every enabled server so the cache
//!   is populated before the admin endpoint can be hit.
//! - Steady state: per-server tokio task sleeps `refresh_interval_secs`,
//!   re-probes, writes back into the cache. Errors are stamped on the
//!   cache row (`last_error`) so the UI can surface them.
//! - Config change: on each interval the manager also checks
//!   whether the server entity still exists / is still enabled; if
//!   not, the task drops itself. New servers picked up by a separate
//!   sweep (or by restarting — keeping this simple in M1).
//!
//! ## High-load
//!
//! Cache lookups are a single DashMap shard read. The number of
//! per-server tasks is bounded by the number of configured servers
//! (small — operators rarely have > 50). HTTP clients are pooled
//! through `reqwest::Client`.

use std::{
    sync::{Arc, atomic::AtomicU64},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use dashmap::DashMap;
use log::{debug, warn};
use serde::Serialize;
use tokio::time;

use crate::{
    config::entities::{McpServer, ResourceEntry, ResourceRegistry},
    mcp::{
        activity::{McpActivityEvent, McpActivityRing, McpEventBus, now_unix},
        client::{McpClient, McpError, McpTool, McpToolCallResult},
    },
};

#[derive(Debug, Clone, Serialize)]
pub struct ServerToolCache {
    pub tools: Vec<McpTool>,
    pub last_refresh_unix: u64,
    pub last_error: Option<String>,
}

/// Process-wide MCP manager. Single Arc shared between the proxy
/// hot path, the admin endpoints, and the background refresh task.
pub struct McpManager {
    /// Per-server tool cache. Key = entity id.
    cache: DashMap<String, ServerToolCache>,
    /// Running probe count — surfaces on metrics.
    #[allow(dead_code)]
    in_flight: AtomicU64,
    resources: Arc<ResourceRegistry>,
    /// In-memory ring exposed to the admin Activity endpoint. Reads
    /// only — writes go through `events` so they share the same
    /// drop-counter + back-pressure path.
    activity: Arc<McpActivityRing>,
    /// Producer handle for tool-invocation telemetry. `try_send`-based
    /// (never blocks the request path).
    events: McpEventBus,
}

impl McpManager {
    /// Build a manager wired to the supplied bus and activity ring.
    /// The bus is expected to fan out (at least) into `activity`; the
    /// manager stores its own clone of the ring so the admin Activity
    /// endpoint can read without crossing the bus boundary.
    pub fn new(
        resources: Arc<ResourceRegistry>,
        events: McpEventBus,
        activity: Arc<McpActivityRing>,
    ) -> Arc<Self> {
        Arc::new(Self {
            cache: DashMap::new(),
            in_flight: AtomicU64::new(0),
            resources,
            activity,
            events,
        })
    }

    pub fn activity(&self) -> &Arc<McpActivityRing> {
        &self.activity
    }

    /// Spawn the boot probe + per-server refresh tasks. Returns
    /// immediately. Safe to call once at startup.
    pub fn spawn(self: &Arc<Self>) {
        let manager = self.clone();
        // Panic-logged: a panic in the boot-probe/loop-spawn step
        // would leave admin probing dark on the next restart cycle.
        // The work itself is one-shot so restart-on-panic isn't
        // needed; surfacing via the panic counter is.
        crate::utils::supervisor::spawn_panic_logged("mcp_manager", async move {
            // Drive an initial probe so the admin endpoint serves
            // fresh data after a restart instead of empty rows.
            manager.refresh_all_once().await;
            manager.spawn_per_server_loops().await;
        });
    }

    /// Latest cached tool list for a server id, if any.
    pub fn tools_for(&self, server_id: &str) -> Option<ServerToolCache> {
        self.cache.get(server_id).map(|v| v.clone())
    }

    /// Snapshot of every cached row. Returned sorted by server name
    /// so the UI stays stable.
    pub fn snapshot(&self) -> Vec<(String, ServerToolCache)> {
        let mut out: Vec<(String, ServerToolCache)> = self
            .cache
            .iter()
            .map(|kv| (kv.key().clone(), kv.value().clone()))
            .collect();
        // We sort by the server *name* not the id for nicer UI order;
        // resolve names via the resource registry.
        let resources = &self.resources;
        out.sort_by_cached_key(|(id, _)| {
            resources
                .mcp_servers
                .list()
                .get(id.as_str())
                .map(|e| e.name.clone())
                .unwrap_or_else(|| id.clone())
        });
        out
    }

    /// Execute a single tool by name on the named server. Builds a
    /// fresh client per call — clients are cheap (reqwest pool is
    /// shared by the runtime) and the per-server probe loop already
    /// keeps the upstream session alive.
    ///
    /// The caller is the source of truth for which server owns which
    /// tool: this method does not consult the cache. That matters for
    /// the chat-completions execution loop which resolves tool→server
    /// from the route's [`crate::mcp::ResolvedTool`] list captured
    /// once before the upstream call.
    pub async fn invoke_tool(
        &self,
        server_id: &str,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> Result<McpToolCallResult, McpError> {
        self.invoke_tool_with_source(server_id, tool_name, arguments, "chat")
            .await
    }

    /// Same as [`Self::invoke_tool`] but stamps the activity event
    /// with the given source string. The admin "Test invoke" endpoint
    /// passes `"admin"` so operators can distinguish bench traffic
    /// from real chat-completions traffic on the Activity page.
    pub async fn invoke_tool_with_source(
        &self,
        server_id: &str,
        tool_name: &str,
        arguments: serde_json::Value,
        source: &'static str,
    ) -> Result<McpToolCallResult, McpError> {
        let started = std::time::Instant::now();
        let entry_opt = self
            .resources
            .mcp_servers
            .list()
            .get(server_id)
            .cloned();
        let (server_name, entry) = match entry_opt {
            Some(e) => (e.name.clone(), e),
            None => {
                let err = McpError::InvalidResponse(format!("no such MCP server: {server_id}"));
                self.events.emit(McpActivityEvent {
                    unix_secs: now_unix(),
                    server_id: server_id.to_string(),
                    server_name: server_id.to_string(),
                    tool_name: tool_name.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    is_error: true,
                    error_msg: Some(err.to_string()),
                    source,
                });
                return Err(err);
            }
        };
        if !entry.enabled {
            let err =
                McpError::InvalidResponse(format!("MCP server {server_id} is disabled"));
            self.events.emit(McpActivityEvent {
                unix_secs: now_unix(),
                server_id: server_id.to_string(),
                server_name,
                tool_name: tool_name.to_string(),
                duration_ms: started.elapsed().as_millis() as u64,
                is_error: true,
                error_msg: Some(err.to_string()),
                source,
            });
            return Err(err);
        }
        let client = match McpClient::new(&entry) {
            Ok(c) => c,
            Err(err) => {
                self.events.emit(McpActivityEvent {
                    unix_secs: now_unix(),
                    server_id: server_id.to_string(),
                    server_name,
                    tool_name: tool_name.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    is_error: true,
                    error_msg: Some(err.to_string()),
                    source,
                });
                return Err(err);
            }
        };
        let result = client.call_tool(tool_name, arguments).await;
        let duration_ms = started.elapsed().as_millis() as u64;
        let (is_error, error_msg) = match &result {
            Ok(res) => (res.is_error, None),
            Err(err) => (true, Some(err.to_string())),
        };
        self.events.emit(McpActivityEvent {
            unix_secs: now_unix(),
            server_id: server_id.to_string(),
            server_name,
            tool_name: tool_name.to_string(),
            duration_ms,
            is_error,
            error_msg,
            source,
        });
        result
    }

    /// On-demand probe (used by admin "Test connection" button).
    /// Updates the cache so the UI can re-read.
    pub async fn probe_now(&self, server_id: &str) -> Result<Vec<McpTool>, McpError> {
        let Some(entry) = self
            .resources
            .mcp_servers
            .list()
            .get(server_id)
            .cloned()
        else {
            return Err(McpError::InvalidResponse(format!(
                "no such MCP server: {server_id}"
            )));
        };
        let tools = probe_once(&entry).await;
        self.write_cache(server_id, &tools);
        match tools {
            Ok(t) => Ok(t),
            Err(e) => Err(e),
        }
    }

    async fn refresh_all_once(self: &Arc<Self>) {
        let snapshot = self.resources.mcp_servers.list();
        for (key, entry) in snapshot.iter() {
            if !entry.enabled {
                continue;
            }
            let result = probe_once(entry).await;
            let id = key.trim_start_matches("/mcp-servers/").to_string();
            self.write_cache(&id, &result);
        }
    }

    async fn spawn_per_server_loops(self: Arc<Self>) {
        let snapshot = self.resources.mcp_servers.list();
        for (key, entry) in snapshot.iter() {
            if !entry.enabled {
                continue;
            }
            let id = key.trim_start_matches("/mcp-servers/").to_string();
            let resources = self.resources.clone();
            let cache = self.clone();
            let starting_interval = entry.refresh_interval_secs.max(5) as u64;
            crate::utils::supervisor::spawn_panic_logged("mcp_refresh_loop", async move {
                let mut interval = time::interval(Duration::from_secs(starting_interval));
                interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
                interval.tick().await; // skip the immediate fire
                loop {
                    interval.tick().await;
                    let Some(latest) = resources
                        .mcp_servers
                        .list()
                        .get(id.as_str())
                        .cloned()
                    else {
                        // server deleted; stop the loop.
                        cache.cache.remove(&id);
                        debug!("llmrails mcp: server {id} removed, stopping refresh task");
                        return;
                    };
                    if !latest.enabled {
                        cache.cache.remove(&id);
                        continue;
                    }
                    let result = probe_once(&latest).await;
                    cache.write_cache(&id, &result);
                }
            });
        }
    }

    fn write_cache(&self, server_id: &str, result: &Result<Vec<McpTool>, McpError>) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let value = match result {
            Ok(tools) => ServerToolCache {
                tools: tools.clone(),
                last_refresh_unix: now,
                last_error: None,
            },
            Err(err) => ServerToolCache {
                tools: self
                    .cache
                    .get(server_id)
                    .map(|v| v.tools.clone())
                    .unwrap_or_default(),
                last_refresh_unix: now,
                last_error: Some(err.to_string()),
            },
        };
        self.cache.insert(server_id.to_string(), value);
        if let Err(err) = result {
            warn!("llmrails mcp: probe of {server_id} failed: {err}");
        }
    }
}

async fn probe_once(entry: &ResourceEntry<McpServer>) -> Result<Vec<McpTool>, McpError> {
    let client = McpClient::new(entry)?;
    client.probe().await
}
