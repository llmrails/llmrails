//! Authorization plugin: resolves the request's configured model,
//! checks the calling api-key against that model's allow list, and
//! stashes both in the request context for downstream plugins and
//! handlers.

use async_trait::async_trait;
use axum::{Json, response::IntoResponse};
use http::StatusCode;
use log::error;
use serde_json::json;
use thiserror::Error;

use crate::{
    config::entities::{ApiKey, ResourceEntry},
    proxy::{
        context::RequestContext,
        plugin::types::{Plugin, PluginRejection},
    },
};

/// Wrapper marking the request-supplied model name in the context.
/// Other plugins read this when they need the original string (e.g.
/// observability metric labels).
#[derive(Clone)]
pub struct RequestModel(pub String);

#[derive(Debug, Clone, Error, PartialEq, Eq, Hash)]
pub enum AuthorizationError {
    #[error("Model '{0}' not found")]
    ModelNotFound(String),
    #[error("Access to model '{0}' is forbidden")]
    AccessForbidden(String),

    /// Auth middleware should always seed an api-key in the context
    /// before this plugin runs. Hitting this variant indicates an
    /// internal bug, not a client error.
    #[error("Apikey not found in context")]
    MissingApiKeyInContext,

    /// RBAC policy denied this request. `reason` is a human-readable
    /// description of which `(resource, action)` failed; it never
    /// echoes the access-profile id back to the caller. Emitted by
    /// the proxy-side [`RbacPlugin`].
    ///
    /// [`RbacPlugin`]: crate::proxy::plugin::RbacPlugin
    #[error("Access denied: {reason}")]
    AccessDenied { reason: String },
}

impl IntoResponse for AuthorizationError {
    fn into_response(self) -> axum::response::Response {
        match self {
            AuthorizationError::ModelNotFound(_) => (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": {
                        "message": self.to_string(),
                        "type": "invalid_request_error",
                        "code": "model_not_found"
                    }
                })),
            )
                .into_response(),
            AuthorizationError::AccessForbidden(_) => (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": {
                        "message": self.to_string(),
                        "type": "invalid_request_error",
                        "code": "model_access_forbidden"
                    }
                })),
            )
                .into_response(),
            AuthorizationError::MissingApiKeyInContext => {
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
            AuthorizationError::AccessDenied { .. } => (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": {
                        "message": self.to_string(),
                        "type": "invalid_request_error",
                        "code": "access_denied"
                    }
                })),
            )
                .into_response(),
        }
    }
}

#[derive(Debug, Default)]
pub struct AuthorizationPlugin;

#[async_trait]
impl Plugin for AuthorizationPlugin {
    fn name(&self) -> &'static str {
        "authorization"
    }

    /// Verify that the calling api-key is permitted to use the
    /// request-supplied identifier (which may name either a [`Model`]
    /// or a [`Route`]) and that the identifier resolves to at least
    /// one configured model.
    ///
    /// Resolution of the specific attempts is performed by the
    /// handler, not here, so that the fallback loop can swap in a
    /// fresh [`Model`] in context for each attempt without re-running
    /// the authorization check on every iteration.
    ///
    /// [`Model`]: crate::config::entities::Model
    /// [`Route`]: crate::config::entities::Route
    #[fastrace::trace(name = "llmrails.proxy.plugin.authz")]
    async fn on_authorize(
        &self,
        ctx: &mut RequestContext,
        identifier: &str,
    ) -> Result<(), PluginRejection> {
        let resources = ctx.app_state().resources();
        let route_exists = resources.routes.get_by_name(identifier).is_some();
        let model_exists = resources.models.get_by_name(identifier).is_some();
        if !route_exists && !model_exists {
            return Err(AuthorizationError::ModelNotFound(identifier.to_string()).into());
        }

        let api_key = match ctx
            .extensions()
            .await
            .get::<ResourceEntry<ApiKey>>()
            .cloned()
        {
            Some(api_key) => api_key,
            None => {
                error!("API key not found in context");
                return Err(AuthorizationError::MissingApiKeyInContext.into());
            }
        };

        if !api_key.allowed_models.iter().any(|m| m == identifier) {
            return Err(AuthorizationError::AccessForbidden(identifier.to_string()).into());
        }

        ctx.extensions_mut()
            .await
            .insert(RequestModel(identifier.to_string()));

        Ok(())
    }
}
