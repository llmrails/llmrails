//! Read-only cluster status endpoint. Surfaces pod registry state
//! (M3), etcd connection info, and gateway build info so operators
//! can confirm cluster mode is wired correctly without grepping logs.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::{Json, extract::State, response::IntoResponse, response::Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    admin::AppState,
    proxy::ratelimit_cluster::{PODS_PREFIX, local_pod_id, pod_count},
};

pub const OPENAPI_TAG: &str = "Cluster";

#[derive(Debug, Serialize, ToSchema)]
pub struct ClusterInfo {
    pub cluster_enabled: bool,
    pub local_pod_id: Option<String>,
    pub pod_count: u64,
    pub etcd_endpoints: Vec<String>,
    pub etcd_prefix: String,
    pub build_version: &'static str,
    pub build_git_sha: &'static str,
    pub peers: Vec<PeerEntry>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PeerEntry {
    pub pod_id: String,
    pub heartbeat_unix: u64,
    /// Seconds since the heartbeat was recorded, as observed by this pod.
    pub age_secs: u64,
    pub is_self: bool,
}

#[derive(Deserialize)]
struct PodEntry {
    pod_id: String,
    heartbeat_unix: u64,
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/cluster/info",
    tag = OPENAPI_TAG,
    responses(
        (status = 200, description = "Cluster status, pod registry, build info", body = ClusterInfo)
    )
)]
pub async fn info(State(state): State<AppState>) -> Response {
    let cluster_enabled = state.config.deployment.cluster.enabled;
    let local = local_pod_id();
    let mut peers = Vec::new();
    if cluster_enabled {
        if let Ok(entries) = state
            .config_provider
            .get_all_raw(Some(PODS_PREFIX))
            .await
        {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            for raw in entries {
                if let Ok(parsed) = serde_json::from_slice::<PodEntry>(&raw.value) {
                    peers.push(PeerEntry {
                        is_self: local.as_deref() == Some(parsed.pod_id.as_str()),
                        age_secs: now.saturating_sub(parsed.heartbeat_unix),
                        pod_id: parsed.pod_id,
                        heartbeat_unix: parsed.heartbeat_unix,
                    });
                }
            }
        }
    }
    peers.sort_by(|a, b| a.pod_id.cmp(&b.pod_id));

    Json(ClusterInfo {
        cluster_enabled,
        local_pod_id: local,
        pod_count: pod_count(),
        etcd_endpoints: state.config.deployment.etcd.host.clone(),
        etcd_prefix: state.config.deployment.etcd.prefix.clone(),
        build_version: env!("CARGO_PKG_VERSION"),
        build_git_sha: crate::GIT_HASH,
        peers,
    })
    .into_response()
}
