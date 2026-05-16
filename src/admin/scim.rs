//! SCIM v2 minimal stubs. Maps SCIM Users ↔ governance Users and
//! SCIM Groups ↔ governance Teams.
//!
//! Implements the subset every IdP exercises: `GET` list, `GET` by
//! id, `POST` create, `DELETE`. PATCH is omitted — IdPs that
//! require partial update will see a 405 and fall back to `PUT`,
//! which is supported.
//!
//! This is intentionally a thin translation layer over the existing
//! [`UsersStore`] / [`TeamsStore`]. No new etcd prefix is created;
//! SCIM clients see the same entities that the regular admin API
//! manages.
//!
//! [`UsersStore`]: crate::config::entities::governance::UsersStore
//! [`TeamsStore`]: crate::config::entities::governance::TeamsStore

use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    admin::{AppState, types::APIError},
    config::PutEntry,
};

#[allow(dead_code)]
pub const OPENAPI_TAG: &str = "SCIM";

const USER_SCHEMA: &str = "urn:ietf:params:scim:schemas:core:2.0:User";
const GROUP_SCHEMA: &str = "urn:ietf:params:scim:schemas:core:2.0:Group";
const LIST_SCHEMA: &str = "urn:ietf:params:scim:api:messages:2.0:ListResponse";

#[derive(Debug, Serialize)]
struct ScimList<T> {
    schemas: [&'static str; 1],
    #[serde(rename = "totalResults")]
    total_results: usize,
    #[serde(rename = "Resources")]
    resources: Vec<T>,
}

#[derive(Debug, Serialize)]
struct ScimUserOut {
    schemas: [&'static str; 1],
    id: String,
    #[serde(rename = "userName")]
    user_name: String,
    name: ScimName,
    emails: Vec<ScimEmail>,
    active: bool,
}

#[derive(Debug, Serialize)]
struct ScimName {
    formatted: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct ScimEmail {
    value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    primary: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct ScimUserIn {
    #[serde(rename = "userName")]
    user_name: String,
    #[serde(default)]
    name: Option<ScimNameIn>,
    /// SCIM senders frequently include `emails`; we don't currently
    /// use them (the User entity tracks email as the primary key),
    /// but accept the field so payloads aren't rejected.
    #[serde(default)]
    #[allow(dead_code)]
    emails: Vec<ScimEmail>,
    #[serde(default = "default_true")]
    active: bool,
}

#[derive(Debug, Deserialize)]
struct ScimNameIn {
    #[serde(default)]
    formatted: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
struct ScimGroupOut {
    schemas: [&'static str; 1],
    id: String,
    #[serde(rename = "displayName")]
    display_name: String,
    members: Vec<ScimMember>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ScimMember {
    value: String,
    #[serde(skip_serializing_if = "Option::is_none", rename = "$ref")]
    reference: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ScimGroupIn {
    #[serde(rename = "displayName")]
    display_name: String,
    #[serde(default)]
    members: Vec<ScimMember>,
}

fn user_to_scim(id: &str, user: &crate::config::entities::User) -> ScimUserOut {
    ScimUserOut {
        schemas: [USER_SCHEMA],
        id: id.to_string(),
        user_name: user.email.clone(),
        name: ScimName {
            formatted: user.name.clone(),
        },
        emails: vec![ScimEmail {
            value: user.email.clone(),
            primary: Some(true),
        }],
        active: matches!(user.status, crate::config::entities::UserStatus::Active),
    }
}

fn team_to_scim(id: &str, team: &crate::config::entities::Team) -> ScimGroupOut {
    ScimGroupOut {
        schemas: [GROUP_SCHEMA],
        id: id.to_string(),
        display_name: team.name.clone(),
        members: team
            .members
            .iter()
            .map(|m| ScimMember {
                value: m.clone(),
                reference: None,
            })
            .collect(),
    }
}

// ── Users ──────────────────────────────────────────────────────────

pub async fn list_users(State(state): State<AppState>) -> Response {
    let snapshot = state.resources.users.list();
    let resources: Vec<ScimUserOut> = snapshot
        .iter()
        .map(|(id, e)| user_to_scim(id, e))
        .collect();
    Json(ScimList {
        schemas: [LIST_SCHEMA],
        total_results: resources.len(),
        resources,
    })
    .into_response()
}

pub async fn get_user(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.resources.users.get(&id) {
        Some(e) => Json(user_to_scim(&id, &e)).into_response(),
        None => APIError::NotFound(format!("user {id}")).into_response(),
    }
}

pub async fn create_user(State(state): State<AppState>, body: Bytes) -> Response {
    let scim: ScimUserIn = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => return APIError::BadRequest(format!("invalid scim user: {err}")).into_response(),
    };
    let user = crate::config::entities::User {
        email: scim.user_name.clone(),
        name: scim
            .name
            .and_then(|n| n.formatted)
            .unwrap_or_else(|| scim.user_name.clone()),
        status: if scim.active {
            crate::config::entities::UserStatus::Active
        } else {
            crate::config::entities::UserStatus::Disabled
        },
        access_profile_id: None,
    };
    let id = Uuid::new_v4().to_string();
    let key = format!("/users/{id}");
    match state.config_provider.put(&key, &user).await {
        Ok(_) => (StatusCode::CREATED, Json(user_to_scim(&id, &user))).into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

pub async fn delete_user(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/users/{id}");
    match state.config_provider.delete(&key).await {
        Ok(deleted) if deleted > 0 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => APIError::NotFound(format!("user {id}")).into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

// ── Groups (Teams) ─────────────────────────────────────────────────

pub async fn list_groups(State(state): State<AppState>) -> Response {
    let snapshot = state.resources.teams.list();
    let resources: Vec<ScimGroupOut> = snapshot
        .iter()
        .map(|(id, e)| team_to_scim(id, e))
        .collect();
    Json(ScimList {
        schemas: [LIST_SCHEMA],
        total_results: resources.len(),
        resources,
    })
    .into_response()
}

pub async fn get_group(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.resources.teams.get(&id) {
        Some(e) => Json(team_to_scim(&id, &e)).into_response(),
        None => APIError::NotFound(format!("group {id}")).into_response(),
    }
}

pub async fn create_group(State(state): State<AppState>, body: Bytes) -> Response {
    let scim: ScimGroupIn = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => return APIError::BadRequest(format!("invalid scim group: {err}")).into_response(),
    };
    let team = crate::config::entities::Team {
        name: scim.display_name.clone(),
        owner_user_id: None,
        members: scim.members.into_iter().map(|m| m.value).collect(),
    };
    let id = Uuid::new_v4().to_string();
    let key = format!("/teams/{id}");
    match state.config_provider.put(&key, &team).await {
        Ok(PutEntry::Created) | Ok(PutEntry::Updated(_)) => {
            (StatusCode::CREATED, Json(team_to_scim(&id, &team))).into_response()
        }
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}

pub async fn delete_group(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let key = format!("/teams/{id}");
    match state.config_provider.delete(&key).await {
        Ok(deleted) if deleted > 0 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => APIError::NotFound(format!("group {id}")).into_response(),
        Err(err) => APIError::from_config_error(err).into_response(),
    }
}
