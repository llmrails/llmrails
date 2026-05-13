//! Admin endpoint for invalidating cached responses.

use axum::{
    Json,
    extract::{Query, State},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::admin::AppState;

pub const OPENAPI_TAG: &str = "Cache";

#[derive(Debug, Deserialize)]
pub struct PurgeQuery {
    /// Drop entries whose `source_id` matches this value (the route
    /// name that produced the response). Omitted = drop everything.
    pub route_name: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PurgeResponse {
    pub purged: usize,
}

#[utoipa::path(
    post,
    context_path = crate::admin::PATH_PREFIX,
    path = "/cache/purge",
    tag = OPENAPI_TAG,
    responses(
        (status = 200, description = "Number of cache entries dropped", body = PurgeResponse)
    )
)]
pub async fn purge(State(state): State<AppState>, Query(q): Query<PurgeQuery>) -> Response {
    let purged = match q.route_name.as_deref() {
        Some(name) => state.cache().purge_source(name).await,
        None => state.cache().purge_all().await,
    };
    Json(PurgeResponse { purged }).into_response()
}
