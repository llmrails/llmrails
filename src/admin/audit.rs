//! Admin read-only endpoint for the audit log.

use axum::{
    Json,
    extract::{Query, State},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    admin::AppState,
    audit::AuditRecord,
};

pub const OPENAPI_TAG: &str = "AuditLogs";

#[derive(Debug, Serialize, ToSchema)]
pub struct AuditListResponse {
    pub total: usize,
    pub list: Vec<AuditRecord>,
}

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    pub limit: Option<usize>,
    pub actor: Option<String>,
    pub resource: Option<String>,
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/audit",
    tag = OPENAPI_TAG,
    responses(
        (status = 200, description = "Audit records, newest first", body = AuditListResponse)
    )
)]
pub async fn list(State(state): State<AppState>, Query(q): Query<AuditQuery>) -> Response {
    let snap = state.audit().snapshot().await;
    let mut filtered: Vec<AuditRecord> = snap
        .into_iter()
        .rev()
        .filter(|r| {
            if let Some(a) = &q.actor
                && &r.actor != a
            {
                return false;
            }
            if let Some(res) = &q.resource
                && &r.resource != res
            {
                return false;
            }
            true
        })
        .collect();
    if let Some(limit) = q.limit {
        filtered.truncate(limit);
    }
    Json(AuditListResponse {
        total: filtered.len(),
        list: filtered,
    })
    .into_response()
}
