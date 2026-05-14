//! Session-cookie middleware. Runs in front of `admin::auth()`.
//!
//! Contract:
//!
//! * Valid cookie + lookup hits a known `User` → install an
//!   `OidcUser` [`Principal`] and call `next`.
//! * Valid cookie + lookup miss → 401. Auto-provisioning is out of
//!   scope; users are expected to land in the store via SCIM first.
//! * Missing / malformed / expired cookie → DO NOTHING. The static-
//!   key `auth()` layer runs next and returns its own 401 if no
//!   bearer is present either.
//!
//! [`Principal`]: crate::admin::principal::Principal

use std::sync::Arc;

use axum::{
    Json,
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
};
use cookie::Cookie;
use log::{debug, warn};

use crate::admin::{
    AppState,
    oidc::{
        OidcState,
        session::{SESSION_COOKIE_NAME, Session, decode},
    },
    principal::{Principal, PrincipalKind},
};

/// Axum middleware that opportunistically installs an OIDC
/// `Principal` when a valid session cookie is present. See module
/// docs for the contract.
pub async fn oidc_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    // The OIDC feature can be compiled in without being configured;
    // when no env vars are set the state is `None` and we skip.
    let Some(oidc) = state.oidc.as_ref().cloned() else {
        return next.run(req).await;
    };

    let Some(cookie_value) = read_cookie(req.headers(), SESSION_COOKIE_NAME) else {
        return next.run(req).await;
    };

    let session: Session = match decode(&cookie_value, &oidc.config.session_secret) {
        Ok(s) => s,
        Err(err) => {
            debug!(
                "discarding admin session cookie: {err}; falling back to static-key auth"
            );
            return next.run(req).await;
        }
    };

    match resolve_principal(&state, &oidc, &session) {
        Ok(principal) => {
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Err(err) => err.into_response(),
    }
}

/// Look the session sub up in the local `User` store. Today the
/// `UsersStore` only exposes `get_by_email`, so we fall back to
/// using the persisted `user_id` (set at callback time) as the
/// primary key — that lookup is what actually links the session to
/// the `Principal`. The IdP `sub` is preserved on the `Principal`
/// for audit; the `User` entity itself doesn't carry an
/// `access_profile_id` yet, so OIDC users land with an unscoped
/// admin profile, matching the static-key default.
fn resolve_principal(
    state: &AppState,
    oidc: &Arc<OidcState>,
    session: &Session,
) -> Result<Principal, AuthFailure> {
    let entry = state
        .resources
        .users
        .get(&session.user_id)
        .ok_or(AuthFailure::UnknownUser)?;

    // `extra_scopes` is owned by the OIDC config and used elsewhere
    // when constructing the auth URL; reference it here so the type
    // is reachable from the middleware too. No runtime work.
    let _ = oidc.config.extra_scopes.len();

    Ok(Principal {
        kind: PrincipalKind::OidcUser,
        subject: session.sub.clone(),
        email: Some(entry.email.clone()),
        display_name: Some(entry.name.clone()),
        // The id-token's `groups` claim is folded into the session
        // when richer per-request authorisation arrives. For now the
        // policy layer only consults `access_profile_name`, so we
        // ship an empty vector to keep the wire shape stable.
        groups: Vec::new(),
        // The `User` schema doesn't expose an `access_profile_id`
        // column yet (see governance.rs). Leaving this `None` makes
        // the policy layer treat the OIDC user as full-admin,
        // mirroring the behaviour of a static admin key without an
        // explicit `access_profile`. Plug the lookup in once the
        // schema grows the field.
        access_profile_name: None,
    })
}

/// Pull a cookie value by name out of the request headers. Returns
/// the first match — duplicate names are an attacker shape and
/// safest treated as "the first one wins".
pub(crate) fn read_cookie(
    headers: &http::HeaderMap,
    name: &str,
) -> Option<String> {
    for value in headers.get_all(http::header::COOKIE).iter() {
        let Ok(raw) = value.to_str() else { continue };
        for piece in Cookie::split_parse(raw).flatten() {
            if piece.name() == name {
                return Some(piece.value().to_string());
            }
        }
    }
    None
}

/// Discrete failure path so the route can return the same 401 body
/// regardless of which lookup failed.
enum AuthFailure {
    UnknownUser,
}

impl IntoResponse for AuthFailure {
    fn into_response(self) -> Response {
        match self {
            AuthFailure::UnknownUser => {
                warn!("OIDC session resolved to no local User; rejecting request");
                (
                    http::StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({
                        "error_msg": "session does not map to a provisioned user",
                    })),
                )
                    .into_response()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_cookie_extracts_named_value() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::COOKIE,
            "foo=bar; llmrails_admin_session=abc.def; other=1".parse().unwrap(),
        );
        assert_eq!(
            read_cookie(&headers, SESSION_COOKIE_NAME).as_deref(),
            Some("abc.def")
        );
    }

    #[test]
    fn read_cookie_returns_none_when_absent() {
        let mut headers = http::HeaderMap::new();
        headers.insert(http::header::COOKIE, "foo=bar".parse().unwrap());
        assert!(read_cookie(&headers, SESSION_COOKIE_NAME).is_none());
    }

    #[test]
    fn read_cookie_handles_multiple_cookie_headers() {
        let mut headers = http::HeaderMap::new();
        headers.append(http::header::COOKIE, "foo=bar".parse().unwrap());
        headers.append(
            http::header::COOKIE,
            "llmrails_admin_session=value".parse().unwrap(),
        );
        assert_eq!(
            read_cookie(&headers, SESSION_COOKIE_NAME).as_deref(),
            Some("value")
        );
    }
}
