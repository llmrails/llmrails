//! Auth-code flow handlers: `/login`, `/callback`, `/logout`.
//!
//! These mount outside the static-key `auth()` layer because they
//! have to be reachable to a browser that hasn't authenticated yet.

use axum::{
    Json, Router,
    extract::{Query, State},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use log::{error, warn};
use openidconnect::core::CoreAuthenticationFlow;
use openidconnect::{
    AuthorizationCode, CsrfToken, Nonce, PkceCodeChallenge, PkceCodeVerifier, Scope,
    TokenResponse,
};
use serde::Deserialize;

use crate::admin::{
    AppState,
    oidc::{
        middleware::read_cookie,
        session::{
            DEFAULT_SESSION_TTL_SECS, PENDING_COOKIE_NAME, PENDING_COOKIE_TTL_SECS, Pending,
            SESSION_COOKIE_NAME, Session, decode, encode, now_unix,
        },
    },
};

/// Build the sub-router that exposes the three OIDC handlers under
/// the caller-chosen prefix. Caller is responsible for placing it
/// **outside** the static-key `auth()` layer.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/login", get(login))
        .route("/callback", get(callback))
        .route("/logout", get(logout))
}

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// GET `/login` — build the IdP redirect URL, stash CSRF + PKCE +
/// nonce in a short-lived signed cookie, send a 302.
async fn login(State(state): State<AppState>) -> Response {
    let Some(oidc) = state.oidc.as_ref() else {
        return oidc_disabled();
    };

    let client = match oidc.client().await {
        Ok(c) => c,
        Err(err) => {
            error!("OIDC discovery failed at /login: {err:#}");
            return idp_unreachable();
        }
    };

    let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();
    let mut auth = client.authorize_url(
        CoreAuthenticationFlow::AuthorizationCode,
        CsrfToken::new_random,
        Nonce::new_random,
    );
    // `openid` is implicit; add operator-configured extras.
    for scope in &oidc.config.extra_scopes {
        auth = auth.add_scope(Scope::new(scope.clone()));
    }
    let (auth_url, csrf, nonce) = auth.set_pkce_challenge(pkce_challenge).url();

    let pending = Pending {
        csrf: csrf.secret().clone(),
        pkce_verifier: pkce_verifier.secret().clone(),
        nonce: nonce.secret().clone(),
        exp: now_unix() + PENDING_COOKIE_TTL_SECS,
    };
    let cookie = encode(&pending, &oidc.config.session_secret);
    let set_cookie = build_set_cookie(PENDING_COOKIE_NAME, &cookie, PENDING_COOKIE_TTL_SECS);

    let mut response = Redirect::to(auth_url.as_str()).into_response();
    if let Ok(header_value) = set_cookie.parse() {
        response
            .headers_mut()
            .append(http::header::SET_COOKIE, header_value);
    }
    response
}

/// GET `/callback` — verify CSRF state, exchange code for tokens,
/// verify the id-token (signature + nonce), resolve the local
/// `User`, set the session cookie, redirect to the admin UI.
async fn callback(
    State(state): State<AppState>,
    Query(q): Query<CallbackQuery>,
    headers: http::HeaderMap,
) -> Response {
    let Some(oidc) = state.oidc.as_ref() else {
        return oidc_disabled();
    };

    if let Some(error) = q.error {
        warn!(
            "IdP rejected admin login: {error} ({})",
            q.error_description.as_deref().unwrap_or("no description")
        );
        return callback_error("identity provider rejected the request");
    }

    let Some(code) = q.code else {
        return callback_error("missing authorisation code in callback");
    };
    let Some(returned_state) = q.state else {
        return callback_error("missing state in callback");
    };

    let Some(pending_value) = read_cookie(&headers, PENDING_COOKIE_NAME) else {
        return callback_error("no pending OIDC handshake; restart /login");
    };
    let pending: Pending = match decode(&pending_value, &oidc.config.session_secret) {
        Ok(p) => p,
        Err(err) => {
            warn!("pending OIDC cookie failed verification: {err}");
            return callback_error("pending OIDC handshake is invalid or expired");
        }
    };

    if !constant_time_eq(pending.csrf.as_bytes(), returned_state.as_bytes()) {
        warn!("CSRF state mismatch on OIDC callback");
        return callback_error("state parameter does not match pending handshake");
    }

    let client = match oidc.client().await {
        Ok(c) => c,
        Err(err) => {
            error!("OIDC discovery failed at /callback: {err:#}");
            return idp_unreachable();
        }
    };

    let exchange = match client.exchange_code(AuthorizationCode::new(code)) {
        Ok(req) => req,
        Err(err) => {
            error!("failed to build OIDC token exchange request: {err}");
            return callback_error("internal error preparing token exchange");
        }
    };
    let token_response = match exchange
        .set_pkce_verifier(PkceCodeVerifier::new(pending.pkce_verifier.clone()))
        .request_async(&oidc.http)
        .await
    {
        Ok(t) => t,
        Err(err) => {
            warn!("OIDC token exchange failed: {err}");
            return callback_error("identity provider refused the token exchange");
        }
    };

    let Some(id_token) = token_response.id_token() else {
        return callback_error("identity provider did not return an id_token");
    };
    let claims = match id_token.claims(&client.id_token_verifier(), &Nonce::new(pending.nonce.clone()))
    {
        Ok(c) => c,
        Err(err) => {
            warn!("id_token verification failed: {err}");
            return callback_error("id_token verification failed");
        }
    };

    // Resolve the local User. Today only `get_by_email` is indexed,
    // so we route through the email claim. A future migration can
    // promote the IdP `sub` to a `by_external_id` index without
    // changing this callsite's shape — only the lookup helper.
    let Some(email_claim) = claims
        .email()
        .map(|e| e.as_str().to_string())
        .filter(|s| !s.is_empty())
    else {
        return callback_error("id_token did not carry an email claim");
    };
    let Some(entry) = state.resources.users.get_by_email(&email_claim) else {
        warn!(
            "OIDC login for {email_claim} rejected: no matching User in store. Provision via SCIM first."
        );
        return (
            http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error_msg": "no matching local user; provision via SCIM first",
            })),
        )
            .into_response();
    };

    let session = Session {
        sub: claims.subject().as_str().to_string(),
        user_id: entry.id.clone(),
        exp: now_unix() + DEFAULT_SESSION_TTL_SECS,
    };
    let session_cookie = encode(&session, &oidc.config.session_secret);

    let set_session =
        build_set_cookie(SESSION_COOKIE_NAME, &session_cookie, DEFAULT_SESSION_TTL_SECS);
    // Clear the pending cookie — we're done with it whether the
    // handshake succeeded or failed, and leaving it on the browser
    // makes replay attacks easier.
    let clear_pending = build_clear_cookie(PENDING_COOKIE_NAME);

    let mut response = Redirect::to(crate::admin::PATH_PREFIX).into_response();
    let h = response.headers_mut();
    if let Ok(v) = set_session.parse() {
        h.append(http::header::SET_COOKIE, v);
    }
    if let Ok(v) = clear_pending.parse() {
        h.append(http::header::SET_COOKIE, v);
    }
    response
}

/// GET `/logout` — clear the session cookie and redirect to `/`. We
/// don't hit the IdP's RP-initiated-logout endpoint because not
/// every IdP supports it and we'd rather have a deterministic flow.
async fn logout() -> Response {
    let clear = build_clear_cookie(SESSION_COOKIE_NAME);
    let mut response = Redirect::to("/").into_response();
    if let Ok(v) = clear.parse() {
        response.headers_mut().append(http::header::SET_COOKIE, v);
    }
    response
}

fn build_set_cookie(name: &str, value: &str, max_age_secs: i64) -> String {
    // HttpOnly so XSS can't steal it; SameSite=Lax because we redirect
    // back from the IdP via a GET; Secure so it never gets sent over
    // plaintext HTTP. Path is the admin prefix so the cookie isn't
    // attached to playground / proxy requests.
    format!(
        "{name}={value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={max_age_secs}"
    )
}

fn build_clear_cookie(name: &str) -> String {
    format!("{name}=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0")
}

fn oidc_disabled() -> Response {
    (
        http::StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error_msg": "OIDC admin auth is not configured on this gateway",
        })),
    )
        .into_response()
}

fn idp_unreachable() -> Response {
    (
        http::StatusCode::BAD_GATEWAY,
        Json(serde_json::json!({
            "error_msg": "identity provider discovery failed; check gateway logs",
        })),
    )
        .into_response()
}

fn callback_error(msg: &str) -> Response {
    (
        http::StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error_msg": msg })),
    )
        .into_response()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut acc: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        acc |= x ^ y;
    }
    acc == 0
}
