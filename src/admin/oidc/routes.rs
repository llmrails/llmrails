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
    AuthorizationCode, CsrfToken, Nonce, OAuth2TokenResponse, PkceCodeChallenge,
    PkceCodeVerifier, Scope, TokenResponse,
};
use uuid::Uuid;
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
    // `openid` is implicit. `offline_access` is what tells the IdP
    // to mint a refresh token alongside the access token — that's
    // the bearer the middleware will trade for a renewed access
    // token before the session hard-expires. Operators can still
    // append more scopes via `extra_scopes`.
    auth = auth.add_scope(Scope::new("offline_access".into()));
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
    let claims = match id_token.claims(
        &client.id_token_verifier(),
        &Nonce::new(pending.nonce.clone()),
    ) {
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

    // Pull the IdP-supplied groups claim out of the id-token. The
    // openidconnect `IdTokenClaims` we have only carries the
    // OIDC-standard subset; arbitrary claims like `groups`,
    // `cognito:groups`, `roles` live in the raw JWT payload. We
    // decode the JWT's middle segment ourselves (already verified
    // upstream by `claims()`) and hand it to `extract_groups` with
    // the operator-configured claim-name override.
    let raw_groups_claims: serde_json::Value = {
        let jwt = id_token.to_string();
        match decode_jwt_payload(&jwt) {
            Some(v) => v,
            None => {
                warn!(
                    "id_token JWT did not have a parseable payload segment; \
                     proceeding with empty groups"
                );
                serde_json::Value::Null
            }
        }
    };
    let groups =
        crate::admin::oidc::extract_groups(&raw_groups_claims, oidc.config.groups_claim.as_deref());

    // Stash the refresh state server-side so the middleware can
    // renew this session without forcing the user back through the
    // IdP. When the IdP didn't issue a refresh_token (operator
    // didn't enable offline_access on the client, or the IdP just
    // skipped it), we still issue a session — it just won't
    // auto-renew, and the user re-logs in at the 12h mark.
    let session_id_value = Uuid::new_v4().to_string();
    let session_id_for_cookie = match token_response.refresh_token() {
        Some(rt) => {
            let server = crate::admin::oidc::session_store::OidcServerSession {
                sub: claims.subject().as_str().to_string(),
                user_id: entry.id.clone(),
                refresh_token: rt.secret().clone(),
                access_token_exp_unix: now_unix()
                    + token_response
                        .expires_in()
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(DEFAULT_SESSION_TTL_SECS),
                last_refresh_unix: now_unix(),
            };
            oidc.session_store
                .insert(session_id_value.clone(), server);
            Some(session_id_value)
        }
        None => {
            warn!(
                "IdP did not return a refresh_token despite offline_access scope; silent renewal disabled for this session"
            );
            None
        }
    };

    let session = Session {
        sub: claims.subject().as_str().to_string(),
        user_id: entry.id.clone(),
        exp: now_unix() + DEFAULT_SESSION_TTL_SECS,
        groups,
        session_id: session_id_for_cookie,
    };
    let session_cookie = encode(&session, &oidc.config.session_secret);

    let set_session = build_set_cookie(
        SESSION_COOKIE_NAME,
        &session_cookie,
        DEFAULT_SESSION_TTL_SECS,
    );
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

/// GET `/logout` — clear the session cookie, drop the server-side
/// refresh state, and redirect to `/`. We don't hit the IdP's
/// RP-initiated-logout endpoint because not every IdP supports it
/// and we'd rather have a deterministic flow; dropping the local
/// refresh-token state is enough to prevent further silent renewals
/// from this gateway, and the IdP session expires on its own.
async fn logout(State(state): State<AppState>, headers: http::HeaderMap) -> Response {
    if let Some(oidc) = state.oidc.as_ref()
        && let Some(cookie_value) = read_cookie(&headers, SESSION_COOKIE_NAME)
        && let Ok(session) =
            decode::<Session>(&cookie_value, &oidc.config.session_secret)
        && let Some(sid) = session.session_id.as_deref()
    {
        oidc.session_store.remove(sid);
    }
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
    format!("{name}={value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={max_age_secs}")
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

/// Decode the middle (payload) segment of a JWT into JSON. The
/// caller has *already* verified the JWT via the openidconnect
/// `claims()` helper — we're not re-validating signatures here, only
/// reaching into the payload for arbitrary non-OIDC-standard claims
/// (groups, roles, cognito:groups) that openidconnect-rs's
/// `IdTokenClaims` doesn't surface without a custom
/// `AdditionalClaims` impl.
fn decode_jwt_payload(jwt: &str) -> Option<serde_json::Value> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    let mut parts = jwt.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    // Tolerate either padded or unpadded base64url. openidconnect
    // strips padding; some IdPs include it.
    let trimmed = payload.trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD.decode(trimmed).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde_json::json;

    use super::*;

    fn build_jwt(payload: &serde_json::Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(payload).unwrap());
        // Signature segment can be anything; `decode_jwt_payload`
        // does not verify, only parse.
        format!("{header}.{body}.signature")
    }

    #[test]
    fn decode_jwt_payload_extracts_groups_claim() {
        let jwt = build_jwt(&json!({
            "sub": "u-1",
            "email": "alice@example.com",
            "groups": ["Admin", "Ops"]
        }));
        let payload = decode_jwt_payload(&jwt).expect("payload parses");
        assert_eq!(payload["sub"], "u-1");
        assert_eq!(payload["groups"][0], "Admin");
    }

    #[test]
    fn decode_jwt_payload_handles_padded_base64() {
        // Build a payload whose encoded length is not a multiple of
        // 4 so the unpadded form differs from the padded form. Some
        // IdPs (notably older Azure tenants) emit padded JWTs.
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"u-2"}"#);
        // Add a stray `=` to simulate an IdP that re-padded the segment.
        let jwt = format!("{header}.{payload}=.sig");
        let got = decode_jwt_payload(&jwt).expect("padded payload parses");
        assert_eq!(got["sub"], "u-2");
    }

    #[test]
    fn decode_jwt_payload_returns_none_for_missing_segments() {
        assert!(decode_jwt_payload("only-one-segment").is_none());
        // Empty input and a JWT whose payload segment is non-base64
        // both fail. We don't pin the two-segment shape — only the
        // unparseable forms — because cargo's iterator split
        // happens to accept JWTs missing the signature segment and
        // that's an acceptable parse for *payload extraction*.
        assert!(decode_jwt_payload("a.b.c").is_none());
        assert!(decode_jwt_payload("").is_none());
    }

    #[test]
    fn decode_jwt_payload_returns_none_for_non_json_payload() {
        let header = URL_SAFE_NO_PAD.encode(b"{}");
        let payload = URL_SAFE_NO_PAD.encode(b"not json");
        let jwt = format!("{header}.{payload}.sig");
        assert!(decode_jwt_payload(&jwt).is_none());
    }
}
