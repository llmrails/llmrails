//! Admin read-only endpoints for the in-process spend aggregator.

use std::time::SystemTime;

use axum::{
    Json,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    admin::{AppState, types::APIError},
    spend::{Period, ScopeKind, ScopeSpend},
};

pub const OPENAPI_TAG: &str = "Spend";

#[derive(Debug, Serialize, ToSchema)]
pub struct SpendListResponse {
    pub total: usize,
    pub list: Vec<ScopeSpend>,
    pub cluster: ClusterStatus,
}

/// Visibility into the cluster-wide spend aggregation. `peer_count`
/// counts other pods whose snapshots are currently merged into the
/// totals on this row. Single-node deployments report
/// `enabled=false, peer_count=0`.
#[derive(Debug, Serialize, ToSchema)]
pub struct ClusterStatus {
    pub enabled: bool,
    pub peer_count: usize,
}

#[derive(Debug, Deserialize)]
pub struct SpendQuery {
    /// Filter to a single scope_kind (`key|model|provider`). Omitted
    /// returns all scopes.
    pub scope_kind: Option<ScopeKind>,
    /// Filter to a single scope_id (etcd UUID).
    pub scope_id: Option<String>,
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/spend/{period}",
    tag = OPENAPI_TAG,
    params(
        ("period" = String, Path, description = "Period to summarise (`daily` or `monthly`)")
    ),
    responses(
        (status = 200, description = "Spend summary for the current period", body = SpendListResponse),
        (status = 400, description = "Bad request", body = APIError)
    )
)]
pub async fn list(
    State(state): State<AppState>,
    Path(period): Path<String>,
    Query(query): Query<SpendQuery>,
) -> Response {
    let period = match period.as_str() {
        "daily" => Period::Daily,
        "monthly" => Period::Monthly,
        other => {
            return APIError::BadRequest(format!(
                "unknown period '{other}' (expected daily or monthly)"
            ))
            .into_response();
        }
    };
    // Cluster-aware: merges local + every peer pod's last-seen
    // snapshot so the UI shows true cluster-wide totals. Equal to the
    // local snapshot in single-node mode.
    let mut list = state.spend().snapshot_aggregated(period, SystemTime::now());
    if let Some(kind) = query.scope_kind {
        list.retain(|s| s.scope_kind == kind);
    }
    if let Some(id) = query.scope_id.as_deref() {
        list.retain(|s| s.scope_id == id);
    }
    let total = list.len();
    let cluster = ClusterStatus {
        enabled: state.config.deployment.cluster.enabled,
        peer_count: state.spend().peer_count(),
    };
    Json(SpendListResponse {
        total,
        list,
        cluster,
    })
    .into_response()
}
