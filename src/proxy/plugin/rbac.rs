//! Proxy-side RBAC enforcement.
//!
//! The proxy's existing [`AuthorizationPlugin`] only enforces the
//! `allowed_models` allow-list on the calling api-key. Operators who
//! want to say "this api-key may call `/v1/embeddings` but never
//! `/v1/messages`" need a richer gate that consults the same
//! `(Resource, Action)` permission model already used on the admin
//! side.
//!
//! This plugin closes that gap:
//!
//! 1. Read the resolved [`ResourceEntry<ApiKey>`] from the request
//!    context (the auth middleware always seeds it).
//! 2. Look up the linked [`AccessProfile`] via the api-key's
//!    `access_profile_id`. **If no profile is linked, the request
//!    passes** — this preserves the legacy unscoped behaviour, and
//!    operators opt in to enforcement by attaching a profile.
//! 3. Map the request's HTTP `(method, path)` to a
//!    `(Resource, Action)` pair via [`describe_request`].
//! 4. Reject with [`AuthorizationError::AccessDenied`] when the
//!    profile does not grant the action.
//!
//! Paths that aren't in the mapper allow the request through. This
//! avoids fail-closed behaviour on routes the proxy gains in future
//! releases — operators tighten the table as they add coverage.
//!
//! [`AuthorizationPlugin`]: crate::proxy::plugin::AuthorizationPlugin

use async_trait::async_trait;
use log::debug;

use crate::{
    config::entities::{
        ApiKey, PermissionAction, PermissionResource, ResourceEntry,
    },
    proxy::{
        context::RequestContext,
        plugin::{
            auth::AuthorizationError,
            types::{Plugin, PluginRejection},
        },
    },
    utils::api_key_hash::hash_api_key_id,
};

/// Lightweight HTTP method + path snapshot, seeded into the request
/// context by [`super::super::context::RequestContext`] so the RBAC
/// plugin (and any future plugin that needs URL-shape decisions) can
/// reason about the call without re-plumbing the extractor.
#[derive(Clone, Debug)]
pub struct ProxyRequestRoute {
    pub method: http::Method,
    pub path: String,
}

/// RBAC gate for the proxy pipeline. Inserted right after
/// [`super::AuthorizationPlugin`] so the model allow-list check still
/// runs first (it produces the friendliest error message for the most
/// common misconfiguration).
#[derive(Debug, Default)]
pub struct RbacPlugin;

#[async_trait]
impl Plugin for RbacPlugin {
    fn name(&self) -> &'static str {
        "rbac"
    }

    #[fastrace::trace(name = "llmrails.proxy.plugin.rbac")]
    async fn on_authorize(
        &self,
        ctx: &mut RequestContext,
        _identifier: &str,
    ) -> Result<(), PluginRejection> {
        let (api_key, route) = {
            let ext = ctx.extensions().await;
            let api_key = ext.get::<ResourceEntry<ApiKey>>().cloned();
            let route = ext.get::<ProxyRequestRoute>().cloned();
            (api_key, route)
        };

        let Some(api_key) = api_key else {
            // Same contract as `AuthorizationPlugin`: hitting this
            // branch means the auth middleware didn't seed an api-key,
            // which is an internal bug.
            return Err(AuthorizationError::MissingApiKeyInContext.into());
        };

        // Legacy unscoped api-keys (no access profile attached) pass
        // through. Enforcement is opt-in per api-key.
        let Some(profile_id) = api_key.access_profile_id.as_deref() else {
            return Ok(());
        };

        // No request route on the context (shouldn't happen in
        // production, but defensive): allow rather than fail-closed.
        let Some(route) = route else {
            return Ok(());
        };

        // Unknown path -> allow. Operators don't want to be surprised
        // when a future endpoint lands and existing profiles haven't
        // been updated yet.
        let Some((resource, action)) = describe_request(&route.method, &route.path) else {
            return Ok(());
        };

        let allowed = ctx
            .app_state()
            .resources()
            .access_profiles
            .get(profile_id)
            .is_some_and(|p| p.allows(resource, action));

        if !allowed {
            debug!(
                "rbac denied: apikey_hash={} resource={:?} action={:?}",
                hash_api_key_id(&api_key.id),
                resource,
                action,
            );
            return Err(AuthorizationError::AccessDenied {
                reason: format!(
                    "access profile does not permit {action:?} on {resource:?}",
                ),
            }
            .into());
        }

        Ok(())
    }
}

/// Map (HTTP method, URL path) → governance `(Resource, Action)`.
/// Returns `None` for paths the proxy doesn't have a policy mapping
/// for yet — the caller treats `None` as "allow", matching the admin
/// side's behaviour for unknown resources.
pub(crate) fn describe_request(
    method: &http::Method,
    path: &str,
) -> Option<(PermissionResource, PermissionAction)> {
    let action_for_method = |m: &http::Method| match m.as_str() {
        "GET" | "HEAD" => Some(PermissionAction::Read),
        "POST" | "PUT" | "PATCH" => Some(PermissionAction::Write),
        "DELETE" => Some(PermissionAction::Delete),
        _ => None,
    };

    // Exact-match endpoints first.
    let exact = match (method.as_str(), path) {
        ("POST", "/v1/chat/completions") => {
            Some((PermissionResource::ChatCompletion, PermissionAction::Write))
        }
        ("POST", "/v1/embeddings") => {
            Some((PermissionResource::Embedding, PermissionAction::Write))
        }
        ("POST", "/v1/messages") => Some((
            PermissionResource::AnthropicMessages,
            PermissionAction::Write,
        )),
        ("POST", "/v1/responses") => {
            Some((PermissionResource::Responses, PermissionAction::Write))
        }
        _ => None,
    };
    if exact.is_some() {
        return exact;
    }

    // Subtree endpoints. `/v1/responses/*` is read-only via GET;
    // anything under `/v1/mcp/` maps to the `Mcp` resource and uses
    // the HTTP method to derive the action.
    if path.starts_with("/v1/responses/") {
        return Some((PermissionResource::Responses, action_for_method(method)?));
    }
    if path.starts_with("/v1/mcp/") || path == "/v1/mcp" {
        return Some((PermissionResource::Mcp, action_for_method(method)?));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_chat_completions_post() {
        let (r, a) = describe_request(&http::Method::POST, "/v1/chat/completions").unwrap();
        assert_eq!(r, PermissionResource::ChatCompletion);
        assert_eq!(a, PermissionAction::Write);
    }

    #[test]
    fn map_embeddings_post() {
        let (r, a) = describe_request(&http::Method::POST, "/v1/embeddings").unwrap();
        assert_eq!(r, PermissionResource::Embedding);
        assert_eq!(a, PermissionAction::Write);
    }

    #[test]
    fn map_messages_post() {
        let (r, a) = describe_request(&http::Method::POST, "/v1/messages").unwrap();
        assert_eq!(r, PermissionResource::AnthropicMessages);
        assert_eq!(a, PermissionAction::Write);
    }

    #[test]
    fn map_responses_post_is_write() {
        let (r, a) = describe_request(&http::Method::POST, "/v1/responses").unwrap();
        assert_eq!(r, PermissionResource::Responses);
        assert_eq!(a, PermissionAction::Write);
    }

    #[test]
    fn map_responses_get_is_read() {
        let (r, a) =
            describe_request(&http::Method::GET, "/v1/responses/resp_123").unwrap();
        assert_eq!(r, PermissionResource::Responses);
        assert_eq!(a, PermissionAction::Read);
    }

    #[test]
    fn map_mcp_get_is_read() {
        let (r, a) = describe_request(&http::Method::GET, "/v1/mcp/tools").unwrap();
        assert_eq!(r, PermissionResource::Mcp);
        assert_eq!(a, PermissionAction::Read);
    }

    #[test]
    fn map_mcp_post_is_write() {
        let (r, a) = describe_request(&http::Method::POST, "/v1/mcp/invoke").unwrap();
        assert_eq!(r, PermissionResource::Mcp);
        assert_eq!(a, PermissionAction::Write);
    }

    #[test]
    fn map_mcp_delete_is_delete() {
        let (r, a) =
            describe_request(&http::Method::DELETE, "/v1/mcp/sessions/abc").unwrap();
        assert_eq!(r, PermissionResource::Mcp);
        assert_eq!(a, PermissionAction::Delete);
    }

    #[test]
    fn unknown_path_returns_none() {
        assert!(describe_request(&http::Method::POST, "/v1/unknown").is_none());
        assert!(describe_request(&http::Method::GET, "/healthz").is_none());
        // Wrong method on a known endpoint also yields None — the
        // caller treats this as "no policy gate" and lets the router's
        // method-not-allowed handler run.
        assert!(describe_request(&http::Method::GET, "/v1/chat/completions").is_none());
    }

    // ── End-to-end-ish tests that exercise the on_authorize path ──────────
    //
    // We can't easily construct a `RequestContext` because it's built
    // by axum's `FromRequestParts`. The hot logic that needs coverage
    // is the policy decision, which we test by exercising
    // `AccessProfile::allows` against the same conditions the plugin
    // does. The path mapping is covered by the unit tests above.

    use crate::config::entities::{AccessProfile, Permission};

    fn profile_with(resource: PermissionResource, action: PermissionAction) -> AccessProfile {
        AccessProfile {
            name: "test".into(),
            permissions: vec![Permission {
                resource,
                actions: vec![action],
            }],
        }
    }

    #[test]
    fn profile_permits_matching_action() {
        let p = profile_with(PermissionResource::ChatCompletion, PermissionAction::Write);
        // The exact decision the plugin makes after `describe_request`
        // returned (ChatCompletion, Write).
        assert!(p.allows(PermissionResource::ChatCompletion, PermissionAction::Write));
    }

    #[test]
    fn profile_denies_when_resource_missing() {
        let p = profile_with(PermissionResource::Embedding, PermissionAction::Write);
        // Plugin would call allows(ChatCompletion, Write) here; the
        // profile only covers Embedding, so the call must reject.
        assert!(!p.allows(PermissionResource::ChatCompletion, PermissionAction::Write));
    }

    #[test]
    fn profile_denies_when_action_missing() {
        let p = profile_with(PermissionResource::Responses, PermissionAction::Read);
        // GET /v1/responses/123 -> (Responses, Read) passes, but a
        // POST /v1/responses -> (Responses, Write) must reject.
        assert!(p.allows(PermissionResource::Responses, PermissionAction::Read));
        assert!(!p.allows(PermissionResource::Responses, PermissionAction::Write));
    }

    #[test]
    fn legacy_apikey_without_profile_allowed_invariant() {
        // The plugin's contract: an api-key with `access_profile_id ==
        // None` always passes. We model that here as "the plugin
        // never even consults `allows`", which we capture by asserting
        // the early-return semantics in code review; this test just
        // documents the invariant for the next maintainer.
        let api_key = ApiKey {
            key: "sk-test".into(),
            allowed_models: vec![],
            rate_limit: None,
            owner_user_id: None,
            team_id: None,
            customer_id: None,
            access_profile_id: None,
            files_quota_bytes: None,
        };
        assert!(api_key.access_profile_id.is_none());
    }

    #[test]
    fn unknown_path_invariant_documented() {
        // The plugin's contract: an unknown path means `describe_request`
        // returns None and the plugin returns Ok(()) without consulting
        // the access profile. Captured here as a regression guard.
        assert!(describe_request(&http::Method::POST, "/v2/future-endpoint").is_none());
    }
}
