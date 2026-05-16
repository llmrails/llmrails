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

use crate::{
    admin::{
        AppState,
        oidc::{
            OidcState,
            refresh::{RefreshOutcome, maybe_renew},
            session::{
                DEFAULT_SESSION_TTL_SECS, SESSION_COOKIE_NAME, Session, encode, now_unix,
            },
            session::decode,
        },
        principal::{Principal, PrincipalKind},
    },
    config::entities::governance::User,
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
            debug!("discarding admin session cookie: {err}; falling back to static-key auth");
            return next.run(req).await;
        }
    };

    // Silent renewal: if the session carries a server-side handle
    // and the access token is near expiry, trade the refresh
    // token for a fresh one before we serve the request. On hard
    // failure (refresh rejected) we clear the session immediately —
    // continuing on a dead refresh chain just delays the inevitable
    // 401. On soft failure (IdP transiently unreachable) we keep
    // serving from the existing session; the next request in the
    // renewal window will try again.
    let renewed_cookie = if let Some(sid) = session.session_id.as_deref() {
        match maybe_renew(&oidc, sid).await {
            RefreshOutcome::Renewed => {
                // Sliding session: bump the cookie's hard expiry by
                // a full TTL on every renewal so an active admin
                // never gets logged out mid-shift.
                let mut renewed = session.clone();
                renewed.exp = now_unix() + DEFAULT_SESSION_TTL_SECS;
                Some(encode(&renewed, &oidc.config.session_secret))
            }
            RefreshOutcome::HardFail => {
                oidc.session_store.remove(sid);
                return clear_session_and_unauthorize();
            }
            RefreshOutcome::SoftFail | RefreshOutcome::Skipped => None,
        }
    } else {
        None
    };

    match resolve_principal(&state, &oidc, &session) {
        Ok(principal) => {
            req.extensions_mut().insert(principal);
            let mut response = next.run(req).await;
            if let Some(cookie_value) = renewed_cookie
                && let Ok(header) = format!(
                    "{SESSION_COOKIE_NAME}={cookie_value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={DEFAULT_SESSION_TTL_SECS}"
                )
                .parse()
            {
                response.headers_mut().append(http::header::SET_COOKIE, header);
            }
            response
        }
        Err(err) => err.into_response(),
    }
}

/// Drop a stale session cookie + return 401. The middleware reaches
/// this only after the IdP has explicitly rejected our refresh
/// token (`invalid_grant`/`expired`) — keeping the cookie on the
/// browser would just produce confusingly mixed signals on the next
/// request.
fn clear_session_and_unauthorize() -> Response {
    let clear = format!("{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0");
    let mut response = (
        http::StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({
            "error_msg": "session expired; please re-authenticate",
        })),
    )
        .into_response();
    if let Ok(v) = clear.parse() {
        response.headers_mut().append(http::header::SET_COOKIE, v);
    }
    response
}

/// Look the session sub up in the local `User` store. Today the
/// `UsersStore` only exposes `get_by_email`, so we fall back to
/// using the persisted `user_id` (set at callback time) as the
/// primary key — that lookup is what actually links the session to
/// the `Principal`. The IdP `sub` is preserved on the `Principal`
/// for audit.
///
/// When the `User` carries an `access_profile_id`, resolve it to the
/// profile's name and stamp it on the `Principal` so the downstream
/// admin policy gate enforces it — same code path static admin keys
/// already flow through. A dangling id (deleted/renamed profile) is
/// **fail-closed**: silently dropping the gate would escalate the
/// user to full admin.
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

    build_principal(&session.sub, &entry, session.groups.clone(), |id| {
        state
            .resources
            .access_profiles
            .get(id)
            .map(|p| p.name.clone())
    })
}

/// Pure helper extracted so the lookup logic (including the
/// fail-closed branch when an `access_profile_id` is set but the
/// profile is gone) is unit-testable without standing up a real
/// `AppState`. `resolve_profile_name` returns `Some(name)` when the
/// id resolves and `None` when it doesn't — the same shape
/// `AccessProfilesStore::get(id).map(|p| p.name.clone())` produces.
fn build_principal(
    session_sub: &str,
    user: &User,
    groups: Vec<String>,
    resolve_profile_name: impl FnOnce(&str) -> Option<String>,
) -> Result<Principal, AuthFailure> {
    let access_profile_name = match user.access_profile_id.as_deref() {
        Some(id) => {
            let name = resolve_profile_name(id)
                .ok_or_else(|| AuthFailure::UnknownAccessProfile(id.to_string()))?;
            Some(name)
        }
        None => None,
    };

    Ok(Principal {
        kind: PrincipalKind::OidcUser,
        subject: session_sub.to_string(),
        email: Some(user.email.clone()),
        display_name: Some(user.name.clone()),
        // IdP-supplied groups, already normalised to lower-case by
        // `oidc::extract_groups` at /callback time. Policy code can
        // do case-insensitive matches without re-normalising.
        groups,
        access_profile_name,
    })
}

/// Pull a cookie value by name out of the request headers. Returns
/// the first match — duplicate names are an attacker shape and
/// safest treated as "the first one wins".
pub(crate) fn read_cookie(headers: &http::HeaderMap, name: &str) -> Option<String> {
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
#[derive(Debug)]
enum AuthFailure {
    UnknownUser,
    UnknownAccessProfile(String),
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
            AuthFailure::UnknownAccessProfile(profile_id) => {
                // Log the offending profile id so an operator can
                // grep audit logs for the broken link, but keep the
                // user identity off the log line — the email/sub is
                // available in the request-level audit middleware.
                warn!(
                    "OIDC user's access_profile_id={profile_id} does not resolve; \
                     rejecting fail-closed to avoid silent privilege escalation"
                );
                (
                    http::StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({
                        "error_msg": "user's access profile is no longer configured",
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
            "foo=bar; llmrails_admin_session=abc.def; other=1"
                .parse()
                .unwrap(),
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

    use crate::config::entities::governance::UserStatus;

    fn user_fixture(access_profile_id: Option<&str>) -> User {
        User {
            email: "alice@example.com".into(),
            name: "Alice".into(),
            status: UserStatus::Active,
            access_profile_id: access_profile_id.map(str::to_string),
        }
    }

    #[test]
    fn build_principal_with_profile_sets_name() {
        // User has access_profile_id set + the profile resolves →
        // Principal carries the profile's *name* (admin gate keys
        // policy by name, not id).
        let user = user_fixture(Some("ap-readers"));
        let principal = build_principal("idp-sub-123", &user, Vec::new(), |id| {
            assert_eq!(id, "ap-readers");
            Some("budget-readers".into())
        })
        .expect("profile resolves so the principal should build");

        assert_eq!(principal.subject, "idp-sub-123");
        assert_eq!(principal.email.as_deref(), Some("alice@example.com"));
        assert_eq!(principal.display_name.as_deref(), Some("Alice"));
        assert_eq!(
            principal.access_profile_name.as_deref(),
            Some("budget-readers"),
        );
        assert!(principal.groups.is_empty());
        assert!(matches!(principal.kind, PrincipalKind::OidcUser));
    }

    #[test]
    fn build_principal_propagates_groups_from_session() {
        // /callback extracted groups from the id-token claims and
        // stashed them on the session cookie. The middleware must
        // copy them through to Principal.groups so the downstream
        // policy gate can match on them.
        let user = user_fixture(None);
        let principal = build_principal(
            "idp-sub-groups",
            &user,
            vec!["admin".into(), "billing-ops".into()],
            |_| None,
        )
        .expect("no profile id, groups propagation only");
        assert_eq!(principal.groups, vec!["admin", "billing-ops"]);
    }

    #[test]
    fn build_principal_without_profile_leaves_none() {
        // User has no access_profile_id → unscoped (admin-style)
        // session. Regression for pre-bridge behaviour; the policy
        // gate treats `None` as full admin.
        let user = user_fixture(None);
        let principal = build_principal("idp-sub-456", &user, Vec::new(), |_| {
            panic!("no access_profile_id is set, lookup must not run");
        })
        .expect("missing profile id is a valid no-op");

        assert_eq!(principal.access_profile_name, None);
    }

    #[test]
    fn build_principal_with_unknown_profile_fails_closed() {
        // User claims access_profile_id=ghost but the lookup returns
        // None → must reject rather than silently escalating the
        // user to full admin.
        let user = user_fixture(Some("ghost"));
        let err = build_principal("idp-sub-789", &user, Vec::new(), |_| None)
            .expect_err("dangling profile id must fail closed");

        match err {
            AuthFailure::UnknownAccessProfile(id) => assert_eq!(id, "ghost"),
            AuthFailure::UnknownUser => {
                panic!("UnknownUser is not the right failure here");
            }
        }
    }
}
