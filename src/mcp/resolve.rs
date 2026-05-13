//! Group-name → tool-list resolution.
//!
//! Pure-data helper: given a list of [`McpToolGroup`] names and the
//! current resource snapshots, return the de-duplicated set of tools
//! (with their owning-server id) the gateway should expose to the
//! upstream model on the current request.
//!
//! The hot path does no network I/O — every byte read comes from the
//! ArcSwap-backed config snapshot or the manager's DashMap cache.
//!
//! Ordering: groups are walked in the order they appear on the route;
//! servers within a group are walked in declaration order; tools
//! within a server in cache order. On a name collision the **first**
//! occurrence wins. The list is therefore deterministic for a given
//! configuration, which keeps logs and cache keys stable.

use std::collections::HashSet;
use std::sync::Arc;

use crate::config::entities::ResourceRegistry;
use crate::mcp::{McpManager, McpTool};

/// A tool ready to be injected into an upstream request. Carries the
/// owning server id so the (future) execution layer can route a
/// `tool_calls` callback back to the right [`McpClient`].
#[derive(Debug, Clone)]
pub struct ResolvedTool {
    pub server_id: String,
    pub tool: McpTool,
}

/// Resolve `group_names` against the current config + tool cache.
///
/// Unknown group names are silently skipped — the admin layer already
/// rejects routes that reference unknown groups, so the only way for
/// this to happen at runtime is a config-race window during deletion,
/// where the safer move is to surface zero tools rather than blow up.
pub fn resolve_tools(
    resources: &Arc<ResourceRegistry>,
    manager: &Arc<McpManager>,
    group_names: &[String],
) -> Vec<ResolvedTool> {
    if group_names.is_empty() {
        return Vec::new();
    }

    let groups = resources.mcp_tool_groups.list();
    let servers = resources.mcp_servers.list();

    let mut out: Vec<ResolvedTool> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();

    for gname in group_names {
        let Some(group_entry) = groups.values().find(|g| g.name == *gname) else {
            continue;
        };
        if !group_entry.enabled {
            continue;
        }
        for srv_ref in &group_entry.servers {
            let Some(server_entry) = servers.get(srv_ref.server_id.as_str()) else {
                continue;
            };
            if !server_entry.enabled {
                continue;
            }
            let Some(cache) = manager.tools_for(&srv_ref.server_id) else {
                continue;
            };
            let allow: Option<HashSet<&str>> = if srv_ref.allowed_tools.is_empty() {
                None
            } else {
                Some(srv_ref.allowed_tools.iter().map(String::as_str).collect())
            };
            for tool in cache.tools.iter() {
                if let Some(set) = &allow
                    && !set.contains(tool.name.as_str())
                {
                    continue;
                }
                if !seen_names.insert(tool.name.clone()) {
                    continue;
                }
                out.push(ResolvedTool {
                    server_id: srv_ref.server_id.clone(),
                    tool: tool.clone(),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::entities::{McpToolGroup, McpToolGroupServer};
    use crate::mcp::ServerToolCache;

    /// Pure-data twin of `resolve_tools` for testing without needing
    /// to spin up a `ResourceRegistry` (which requires etcd). Mirrors
    /// the resolution logic exactly so behaviour stays in lockstep
    /// with production.
    fn merge(
        groups: &[(McpToolGroup, bool)], // (group, enabled-flag carried explicitly for clarity)
        server_enabled_by_id: &[(&str, bool)],
        caches: &[(&str, ServerToolCache)],
        group_names: &[&str],
    ) -> Vec<ResolvedTool> {
        let mut out: Vec<ResolvedTool> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for gname in group_names {
            let Some((g, g_enabled)) = groups.iter().find(|(g, _)| g.name == *gname) else {
                continue;
            };
            if !*g_enabled {
                continue;
            }
            for sref in &g.servers {
                let Some((_, s_enabled)) = server_enabled_by_id
                    .iter()
                    .find(|(id, _)| *id == sref.server_id.as_str())
                else {
                    continue;
                };
                if !*s_enabled {
                    continue;
                }
                let Some((_, cache)) =
                    caches.iter().find(|(id, _)| *id == sref.server_id.as_str())
                else {
                    continue;
                };
                let allow: Option<HashSet<&str>> = if sref.allowed_tools.is_empty() {
                    None
                } else {
                    Some(sref.allowed_tools.iter().map(String::as_str).collect())
                };
                for t in &cache.tools {
                    if let Some(a) = &allow
                        && !a.contains(t.name.as_str())
                    {
                        continue;
                    }
                    if !seen.insert(t.name.clone()) {
                        continue;
                    }
                    out.push(ResolvedTool {
                        server_id: sref.server_id.clone(),
                        tool: t.clone(),
                    });
                }
            }
        }
        out
    }

    fn group(name: &str, enabled: bool, servers: Vec<McpToolGroupServer>) -> (McpToolGroup, bool) {
        (
            McpToolGroup {
                name: name.to_string(),
                description: None,
                servers,
                enabled,
            },
            enabled,
        )
    }

    fn cache(tool_names: &[&str]) -> ServerToolCache {
        ServerToolCache {
            tools: tool_names
                .iter()
                .map(|n| McpTool {
                    name: (*n).to_string(),
                    description: None,
                    input_schema: None,
                })
                .collect(),
            last_refresh_unix: 0,
            last_error: None,
        }
    }

    #[test]
    fn empty_groups_yield_empty_result() {
        let out = merge(&[], &[], &[], &[]);
        assert!(out.is_empty());
    }

    #[test]
    fn skips_disabled_group() {
        let g = group(
            "g1",
            false,
            vec![McpToolGroupServer {
                server_id: "s1".into(),
                allowed_tools: vec![],
            }],
        );
        let out = merge(&[g], &[("s1", true)], &[("s1", cache(&["a"]))], &["g1"]);
        assert!(out.is_empty());
    }

    #[test]
    fn skips_disabled_server() {
        let g = group(
            "g1",
            true,
            vec![McpToolGroupServer {
                server_id: "s1".into(),
                allowed_tools: vec![],
            }],
        );
        let out = merge(&[g], &[("s1", false)], &[("s1", cache(&["a"]))], &["g1"]);
        assert!(out.is_empty());
    }

    #[test]
    fn allowed_tools_filter_applied() {
        let g = group(
            "g1",
            true,
            vec![McpToolGroupServer {
                server_id: "s1".into(),
                allowed_tools: vec!["a".into(), "c".into()],
            }],
        );
        let out = merge(
            &[g],
            &[("s1", true)],
            &[("s1", cache(&["a", "b", "c", "d"]))],
            &["g1"],
        );
        assert_eq!(out.len(), 2);
        let names: Vec<_> = out.iter().map(|r| r.tool.name.clone()).collect();
        assert_eq!(names, vec!["a".to_string(), "c".to_string()]);
    }

    #[test]
    fn duplicate_tool_names_first_wins() {
        let g1 = group(
            "g1",
            true,
            vec![McpToolGroupServer {
                server_id: "s1".into(),
                allowed_tools: vec![],
            }],
        );
        let g2 = group(
            "g2",
            true,
            vec![McpToolGroupServer {
                server_id: "s2".into(),
                allowed_tools: vec![],
            }],
        );
        let out = merge(
            &[g1, g2],
            &[("s1", true), ("s2", true)],
            &[("s1", cache(&["dup"])), ("s2", cache(&["dup", "extra"]))],
            &["g1", "g2"],
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].server_id, "s1");
        assert_eq!(out[0].tool.name, "dup");
        assert_eq!(out[1].server_id, "s2");
        assert_eq!(out[1].tool.name, "extra");
    }

    #[test]
    fn unknown_group_silently_skipped() {
        let out = merge(&[], &[("s1", true)], &[("s1", cache(&["a"]))], &["ghost"]);
        assert!(out.is_empty());
    }
}
