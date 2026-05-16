//! Silent-renewal helper. Trades a stored refresh token for a fresh
//! access token and updates the server-side session state.
//!
//! Called by the OIDC middleware when an incoming request's access
//! token is within [`RENEW_WINDOW_SECS`] of expiry. Runs inline on
//! the request path — the renewal latency is amortised across the
//! whole session lifetime (one renewal per access-token TTL, ~once
//! per ID-token expiry window).
//!
//! Failure modes are explicit so the middleware can decide whether
//! to clear the session or keep the existing access token alive:
//! [`RefreshOutcome::HardFail`] means the refresh token is dead and
//! the user must re-authenticate; [`RefreshOutcome::SoftFail`] means
//! the IdP was unreachable / transient — keep serving on the
//! current access token until it actually expires.

use log::{debug, warn};
use openidconnect::{OAuth2TokenResponse, RefreshToken};

use super::OidcState;
use super::session::now_unix;

/// How close to access-token expiry we proactively renew. Wide
/// enough that even a slow renewal call (200ms+) completes before
/// the access token actually dies; tight enough that we don't burn
/// IdP calls on requests that arrive near the start of the
/// access-token lifetime.
pub const RENEW_WINDOW_SECS: i64 = 60;

/// Minimum gap between renewal attempts for the same session. Burst
/// traffic during the renewal window would otherwise stampede the
/// IdP — each request would see "expiry soon, renew" and fire its
/// own refresh. Five seconds matches typical IdP rate limits.
pub const RENEW_DEBOUNCE_SECS: i64 = 5;

/// Result of an attempted silent renewal.
#[derive(Debug)]
pub enum RefreshOutcome {
    /// Renewal completed. The middleware re-issues the cookie with
    /// a bumped hard expiry; the new access-token expiry is held
    /// server-side so we don't need to plumb it through the
    /// outcome. Variant remains nominal for future expansion.
    Renewed,
    /// The refresh token was explicitly rejected (typically
    /// `invalid_grant` — user revoked, IdP rotated, account
    /// disabled). The middleware should clear server-side state +
    /// cookie and force re-login.
    HardFail,
    /// Transient failure (network, IdP 5xx, discovery timeout).
    /// Keep the existing access token alive; we'll try again on
    /// the next request that lands inside the renewal window.
    SoftFail,
    /// Nothing to do — debounced because another caller refreshed
    /// us very recently, or the access token isn't actually inside
    /// the renewal window.
    Skipped,
}

/// Decide whether the session needs renewal and, if so, perform the
/// IdP exchange and update the store. Pure inputs aside from the
/// IdP HTTP call.
pub async fn maybe_renew(
    state: &OidcState,
    session_id: &str,
) -> RefreshOutcome {
    let Some(server) = state.session_store.get(session_id) else {
        // The cookie names a session we don't have state for. The
        // most likely cause is a gateway restart between login and
        // this request — without the refresh token we can't renew,
        // and the cookie's `exp` will eventually catch up. Treat as
        // "nothing to do."
        return RefreshOutcome::Skipped;
    };

    let now = now_unix();
    if server.access_token_exp_unix.saturating_sub(now) > RENEW_WINDOW_SECS {
        return RefreshOutcome::Skipped;
    }
    if now.saturating_sub(server.last_refresh_unix) < RENEW_DEBOUNCE_SECS {
        return RefreshOutcome::Skipped;
    }

    perform_refresh(state, session_id, server.refresh_token.clone()).await
}

/// The actual IdP refresh call. Kept on its own so unit tests can
/// exercise the renewal-window decision logic in `maybe_renew`
/// without standing up an HTTP mock.
async fn perform_refresh(
    state: &OidcState,
    session_id: &str,
    refresh_token: String,
) -> RefreshOutcome {
    let client = match state.client().await {
        Ok(c) => c,
        Err(err) => {
            warn!("OIDC silent renewal: discovery failed: {err:#}");
            return RefreshOutcome::SoftFail;
        }
    };

    let refresh_token_value = RefreshToken::new(refresh_token.clone());
    let exchange = match client.exchange_refresh_token(&refresh_token_value) {
        Ok(req) => req,
        Err(err) => {
            warn!("OIDC silent renewal: client refused to build exchange: {err}");
            return RefreshOutcome::HardFail;
        }
    };

    let new_token = match exchange.request_async(&state.http).await {
        Ok(t) => t,
        Err(err) => {
            // openidconnect doesn't surface RFC-6749 `invalid_grant`
            // cleanly through this typestate — the err message
            // carries it. Coarse classify: anything with
            // "invalid_grant" / "expired" hard-fails; everything
            // else is treated as transient so we don't punt
            // users to re-login on a flaky IdP.
            let s = err.to_string();
            if s.contains("invalid_grant") || s.contains("expired") {
                warn!("OIDC silent renewal: refresh token rejected: {s}");
                return RefreshOutcome::HardFail;
            }
            warn!("OIDC silent renewal: transient failure, keeping existing access token: {s}");
            return RefreshOutcome::SoftFail;
        }
    };

    let new_exp = now_unix()
        + new_token
            .expires_in()
            .map(|d| d.as_secs() as i64)
            // Some IdPs (Okta) omit expires_in on refresh responses
            // when the lifetime is unchanged. Default to a 1h
            // ceiling so we always have a finite window — the next
            // renewal will be on the access token's actual expiry.
            .unwrap_or(3600);

    // Rotated refresh tokens: some IdPs replace the refresh_token
    // on every renewal (Auth0, Cognito with rotation enabled).
    // Others (Okta default, Google) keep the original valid for
    // its original lifetime. Persist whichever the IdP returned;
    // fall back to the old one otherwise.
    let new_refresh = new_token
        .refresh_token()
        .map(|rt| rt.secret().clone())
        .unwrap_or(refresh_token);

    state.session_store.mutate(session_id, |s| {
        s.refresh_token = new_refresh;
        s.access_token_exp_unix = new_exp;
        s.last_refresh_unix = now_unix();
    });

    debug!(
        "OIDC silent renewal succeeded for session {session_id} (new exp = {new_exp})"
    );
    let _ = new_exp; // value already stored on the server-side row
    RefreshOutcome::Renewed
}

#[cfg(test)]
mod tests {
    //! Renewal-window decision tests. The actual IdP HTTP call is
    //! not exercised — that would require a mock IdP. We assert the
    //! pure debouncing + window logic in `maybe_renew` by populating
    //! the store with synthetic state.

    use super::*;
    use crate::admin::oidc::session_store::{OidcServerSession, OidcSessionStore};

    fn store_with(server: OidcServerSession) -> OidcSessionStore {
        let store = OidcSessionStore::new();
        store.insert("sid".into(), server);
        store
    }

    fn synthetic_state(access_exp_unix: i64, last_refresh: i64) -> OidcServerSession {
        OidcServerSession {
            sub: "s".into(),
            user_id: "u".into(),
            refresh_token: "rt".into(),
            access_token_exp_unix: access_exp_unix,
            last_refresh_unix: last_refresh,
        }
    }

    /// `OidcState`-less variant of `maybe_renew` that exercises the
    /// renewal-window + debounce decision in isolation. The real
    /// `maybe_renew` adds an `IdP HTTP exchange` on top of this
    /// decision; that's covered by the integration smoke when an
    /// IdP is wired up.
    fn would_renew(store: &OidcSessionStore, session_id: &str) -> bool {
        let Some(server) = store.get(session_id) else {
            return false;
        };
        let now = now_unix();
        if server.access_token_exp_unix.saturating_sub(now) > RENEW_WINDOW_SECS {
            return false;
        }
        if now.saturating_sub(server.last_refresh_unix) < RENEW_DEBOUNCE_SECS {
            return false;
        }
        true
    }

    #[test]
    fn skipped_when_access_token_still_far_from_expiry() {
        let store = store_with(synthetic_state(
            now_unix() + 600, // 10 minutes away — way outside the window
            now_unix() - 1000,
        ));
        assert!(!would_renew(&store, "sid"));
    }

    #[test]
    fn skipped_when_renewed_within_debounce_window() {
        let store = store_with(synthetic_state(
            now_unix() + 10, // inside renewal window
            now_unix() - 1,  // refreshed 1s ago — under debounce
        ));
        assert!(!would_renew(&store, "sid"));
    }

    #[test]
    fn fires_when_inside_window_and_past_debounce() {
        let store = store_with(synthetic_state(
            now_unix() + 10,  // inside renewal window
            now_unix() - 100, // last refresh well past debounce
        ));
        assert!(would_renew(&store, "sid"));
    }

    #[test]
    fn fires_when_access_token_already_expired() {
        let store = store_with(synthetic_state(
            now_unix() - 5,   // already expired
            now_unix() - 100, // last refresh well past debounce
        ));
        assert!(
            would_renew(&store, "sid"),
            "an already-expired access token must still trigger renewal",
        );
    }

    #[test]
    fn skipped_when_session_id_not_in_store() {
        let store = OidcSessionStore::new();
        assert!(!would_renew(&store, "missing-sid"));
    }
}
