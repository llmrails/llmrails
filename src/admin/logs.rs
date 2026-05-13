//! Admin read-only endpoint for the in-memory request log.
//!
//! Reads from the [`RingSink`] populated by the [`EventBus`]. The
//! ring is a development / single-node default; persistent storage
//! (ClickHouse, files) is one [`EventSink`] impl away.
//!
//! [`RingSink`]: crate::events::RingSink
//! [`EventBus`]: crate::events::EventBus
//! [`EventSink`]: crate::events::EventSink

use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    Json,
    extract::{Query, State},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    admin::{AppState, types::APIError},
    events::{Event, EventStatus},
};

pub const OPENAPI_TAG: &str = "Logs";

const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 500;

#[derive(Debug, Serialize, ToSchema)]
pub struct LogsListResponse {
    /// Matching record count (before pagination).
    pub total: usize,
    /// Newest first.
    pub list: Vec<Event>,
}

#[derive(Debug, Deserialize)]
pub struct LogsQuery {
    /// Maximum number of records to return. Defaults to 50, capped
    /// at 500.
    pub limit: Option<usize>,
    /// Offset into the filtered, sorted result set. Use with
    /// `limit` for paging.
    pub offset: Option<usize>,
    /// Filter to events with timestamp >= this unix epoch second.
    pub since_ts: Option<u64>,
    /// Filter to events with timestamp <= this unix epoch second.
    pub until_ts: Option<u64>,
    /// Filter by status: "ok" or "error".
    pub status: Option<String>,
    /// Filter by the configured-model name (post-route-resolution).
    pub model_name: Option<String>,
    /// Filter by the request's identifier (route name or model name
    /// supplied in the request body).
    pub requested_model: Option<String>,
    /// Filter by api-key resource id.
    pub key_id: Option<String>,
    /// Filter by provider resource id.
    pub provider_id: Option<String>,
    /// Substring search over captured request/response bodies. Empty
    /// or absent → no filter.
    pub contains: Option<String>,
}

#[utoipa::path(
    get,
    context_path = crate::admin::PATH_PREFIX,
    path = "/logs",
    tag = OPENAPI_TAG,
    responses(
        (status = 200, description = "Request log records", body = LogsListResponse),
        (status = 400, description = "Bad request", body = APIError)
    )
)]
pub async fn list(State(state): State<AppState>, Query(q): Query<LogsQuery>) -> Response {
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = q.offset.unwrap_or(0);

    // Parse status filter; reject unknown values up front rather than
    // silently match nothing.
    let status_filter = match q.status.as_deref() {
        None => None,
        Some("ok") => Some(EventStatus::Ok),
        Some("error") => Some(EventStatus::Error),
        Some(other) => {
            return APIError::BadRequest(format!(
                "unknown status filter '{other}' (expected ok or error)"
            ))
            .into_response();
        }
    };
    let contains = q.contains.as_deref().filter(|s| !s.is_empty());

    let mut filtered: Vec<Event> = state
        .ring_sink()
        .snapshot()
        .into_iter()
        .rev() // newest first
        .filter(|e| {
            if let Some(s) = status_filter
                && e.status != s
            {
                return false;
            }
            if let Some(m) = &q.model_name
                && &e.model_name != m
            {
                return false;
            }
            if let Some(m) = &q.requested_model
                && &e.requested_model != m
            {
                return false;
            }
            if let Some(k) = &q.key_id
                && &e.key_id != k
            {
                return false;
            }
            if let Some(p) = &q.provider_id
                && &e.provider_id != p
            {
                return false;
            }
            if let Some(since) = q.since_ts
                && event_ts(e) < since
            {
                return false;
            }
            if let Some(until) = q.until_ts
                && event_ts(e) > until
            {
                return false;
            }
            if let Some(needle) = contains {
                let in_req = e
                    .request_body
                    .as_deref()
                    .is_some_and(|b| b.contains(needle));
                let in_resp = e
                    .response_body
                    .as_deref()
                    .is_some_and(|b| b.contains(needle));
                if !in_req && !in_resp {
                    return false;
                }
            }
            true
        })
        .collect();

    let total = filtered.len();
    let page = filtered
        .drain(offset.min(total)..(offset + limit).min(total))
        .collect();

    Json(LogsListResponse { total, list: page }).into_response()
}

fn event_ts(event: &Event) -> u64 {
    event
        .ts
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[allow(dead_code)]
fn now_ts() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
