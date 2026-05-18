//! HMAC-SHA256 signed cookie payloads for the OIDC admin flow.
//!
//! Two payload shapes live here:
//!
//! * [`Session`] — the post-login identity cookie. Carries the IdP
//!   subject and the resolved `User` resource id; expires 12h after
//!   issuance by default.
//! * [`Pending`] — the short-lived cookie set on `/login` to carry
//!   CSRF state + PKCE verifier + nonce through to `/callback`. The
//!   IdP can't tamper with it because the redirect URL only echoes
//!   the `state` parameter; the gateway holds the secrets.
//!
//! Both payloads are serialised to JSON, signed with HMAC-SHA256, and
//! emitted as `payload_base64url . signature_base64url`. Verifying a
//! cookie checks the signature in constant time and rejects expired
//! payloads.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use thiserror::Error;

type HmacSha256 = Hmac<Sha256>;

/// Name of the session-identity cookie sent to authenticated admin
/// browsers. Bound to the gateway domain; never shared with the IdP.
pub const SESSION_COOKIE_NAME: &str = "llmrails_admin_session";

/// Name of the short-lived cookie that carries CSRF + PKCE state
/// between `/login` and `/callback`. Cleared once `/callback`
/// finishes its exchange (success OR error path).
pub const PENDING_COOKIE_NAME: &str = "llmrails_admin_oidc_pending";

/// Default session lifetime when the route handler doesn't override
/// it. 12h matches how long an interactive admin shift typically
/// runs without re-auth.
pub const DEFAULT_SESSION_TTL_SECS: i64 = 12 * 60 * 60;

/// Pending-cookie lifetime. The user has to finish the IdP redirect
/// within this window or the callback rejects them with
/// `expired-pending`.
pub const PENDING_COOKIE_TTL_SECS: i64 = 10 * 60;

/// Identity payload installed by `/callback` once the IdP has issued
/// a verified id-token. `exp` is unix seconds.
///
/// `groups` carries the normalized (lower-cased) IdP-supplied group
/// labels that the `/callback` handler extracted from the id-token
/// using `OidcConfig.groups_claim` (or the default claim probe).
/// `#[serde(default)]` keeps old sessions issued before this field
/// existed valid through their TTL — they simply land with an empty
/// `groups` vector, matching the legacy behaviour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub sub: String,
    pub user_id: String,
    pub exp: i64,
    #[serde(default)]
    pub groups: Vec<String>,
    /// Server-side handle for the silent-renewal path. When `Some`,
    /// the middleware looks up the refresh token in
    /// [`crate::admin::oidc::session_store::OidcSessionStore`] and
    /// trades it for a fresh access token before the request runs.
    /// When `None` (legacy sessions issued before this field
    /// existed), the cookie still functions exactly as it did
    /// pre-renewal — there's just no auto-renewal, and the session
    /// hard-expires at `exp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// State stash set by `/login` and consumed by `/callback`. The IdP
/// never sees this — it lives in the user's cookie jar exclusively.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub csrf: String,
    pub pkce_verifier: String,
    pub nonce: String,
    pub exp: i64,
}

/// Failure modes for cookie verification. Mapped to a generic "not
/// authenticated" response at the boundary — we never leak which
/// part failed, only log it.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SessionError {
    #[error("cookie payload not in expected `payload.signature` form")]
    Malformed,
    #[error("cookie payload is not valid base64url")]
    NotBase64,
    #[error("cookie payload is not valid JSON")]
    NotJson,
    #[error("cookie signature did not match")]
    BadSignature,
    #[error("cookie payload is expired")]
    Expired,
}

/// Sign `payload` with `secret` and produce a cookie value of the
/// form `payload_b64 . signature_b64`. Both halves are URL-safe
/// base64 without padding so the result is safe to drop straight
/// into a `Set-Cookie` header.
pub fn encode<T: Serialize>(payload: &T, secret: &[u8]) -> String {
    // `serde_json` only fails when the type itself can't be
    // serialised (e.g. a `HashMap` with non-string keys). All our
    // payload types are flat structs of `String` / `i64`, so we
    // treat a failure as a programmer bug rather than dragging
    // `Result` through every caller.
    let json = serde_json::to_vec(payload).expect("serialising a flat struct cannot fail");
    let payload_b64 = B64.encode(&json);
    let sig = sign(payload_b64.as_bytes(), secret);
    format!("{payload_b64}.{sig}")
}

/// Verify `cookie_value` against `secret` and deserialize the
/// payload. Rejects expired payloads when `T` carries an `exp`
/// field via the [`Expiring`] helper; everything else returns
/// [`SessionError`].
pub fn decode<T>(cookie_value: &str, secret: &[u8]) -> Result<T, SessionError>
where
    T: for<'de> Deserialize<'de> + Expiring,
{
    let (payload_b64, sig) = cookie_value
        .split_once('.')
        .ok_or(SessionError::Malformed)?;
    if payload_b64.is_empty() || sig.is_empty() {
        return Err(SessionError::Malformed);
    }

    verify(payload_b64.as_bytes(), sig, secret)?;

    let raw = B64
        .decode(payload_b64.as_bytes())
        .map_err(|_| SessionError::NotBase64)?;
    let value: T = serde_json::from_slice(&raw).map_err(|_| SessionError::NotJson)?;
    if value.is_expired(now_unix()) {
        return Err(SessionError::Expired);
    }
    Ok(value)
}

/// Compute the HMAC-SHA256 of `data` under `secret`, URL-safe-base64
/// encoded without padding. Public so the test suite can craft
/// tamper cases without re-implementing the construction.
pub fn sign(data: &[u8], secret: &[u8]) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret).expect("HMAC-SHA256 accepts keys of any length");
    mac.update(data);
    B64.encode(mac.finalize().into_bytes())
}

fn verify(data: &[u8], provided_sig: &str, secret: &[u8]) -> Result<(), SessionError> {
    let expected = sign(data, secret);
    if !constant_time_eq(expected.as_bytes(), provided_sig.as_bytes()) {
        return Err(SessionError::BadSignature);
    }
    Ok(())
}

/// Constant-time byte comparison so signature checks don't leak
/// timing information byte-by-byte. We can't pull in the `subtle`
/// crate (extra dep), and `hmac::Mac::verify_slice` only accepts
/// raw byte arrays — not base64 strings — so we roll our own.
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

/// Trait implemented by payload types that carry their own expiry.
/// Lets [`decode`] reject expired cookies generically rather than
/// having a `decode_session` / `decode_pending` split.
pub trait Expiring {
    fn is_expired(&self, now: i64) -> bool;
}

impl Expiring for Session {
    fn is_expired(&self, now: i64) -> bool {
        self.exp <= now
    }
}

impl Expiring for Pending {
    fn is_expired(&self, now: i64) -> bool {
        self.exp <= now
    }
}

/// Current wall-clock time as unix seconds, saturating at 0 if the
/// system clock is somehow before the epoch.
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"this-is-a-32-byte-test-secret-ok";

    #[test]
    fn session_round_trip_preserves_fields() {
        let session = Session {
            sub: "auth0|abc".into(),
            user_id: "u_42".into(),
            exp: now_unix() + 3600,
            groups: vec!["admin".into(), "billing-ops".into()],
            session_id: None,
        };
        let encoded = encode(&session, SECRET);
        let decoded: Session = decode(&encoded, SECRET).unwrap();
        assert_eq!(decoded, session);
    }

    #[test]
    fn pending_round_trip_preserves_fields() {
        let pending = Pending {
            csrf: "abcd1234".into(),
            pkce_verifier: "verifier-XYZ".into(),
            nonce: "n-0123".into(),
            exp: now_unix() + PENDING_COOKIE_TTL_SECS,
        };
        let encoded = encode(&pending, SECRET);
        let decoded: Pending = decode(&encoded, SECRET).unwrap();
        assert_eq!(decoded, pending);
    }

    #[test]
    fn decode_rejects_wrong_secret() {
        let session = Session {
            sub: "s".into(),
            user_id: "u".into(),
            exp: now_unix() + 60,
            groups: Vec::new(),
            session_id: None,
        };
        let encoded = encode(&session, SECRET);
        let err = decode::<Session>(&encoded, b"another-32-byte-secret-different").unwrap_err();
        assert_eq!(err, SessionError::BadSignature);
    }

    #[test]
    fn decode_rejects_tampered_payload() {
        let session = Session {
            sub: "s".into(),
            user_id: "u".into(),
            exp: now_unix() + 60,
            groups: Vec::new(),
            session_id: None,
        };
        let encoded = encode(&session, SECRET);
        // Swap the payload but keep the original signature. Even
        // though the new payload is valid JSON it won't match the
        // signed bytes.
        let (_old_payload, sig) = encoded.split_once('.').unwrap();
        let tampered_payload = B64.encode(
            serde_json::to_vec(&Session {
                sub: "attacker".into(),
                user_id: "root".into(),
                exp: now_unix() + 60,
                groups: Vec::new(),
                session_id: None,
            })
            .unwrap(),
        );
        let tampered = format!("{tampered_payload}.{sig}");
        let err = decode::<Session>(&tampered, SECRET).unwrap_err();
        assert_eq!(err, SessionError::BadSignature);
    }

    #[test]
    fn decode_rejects_tampered_signature() {
        let session = Session {
            sub: "s".into(),
            user_id: "u".into(),
            exp: now_unix() + 60,
            groups: Vec::new(),
            session_id: None,
        };
        let encoded = encode(&session, SECRET);
        let (payload, sig) = encoded.split_once('.').unwrap();
        // Flip a bit in the signature.
        let mut sig_bytes = sig.as_bytes().to_vec();
        sig_bytes[0] ^= 0x01;
        let mutated_sig = String::from_utf8(sig_bytes).unwrap();
        let tampered = format!("{payload}.{mutated_sig}");
        let err = decode::<Session>(&tampered, SECRET).unwrap_err();
        assert_eq!(err, SessionError::BadSignature);
    }

    #[test]
    fn decode_rejects_malformed_value() {
        // Missing dot separator.
        let err = decode::<Session>("not-a-cookie", SECRET).unwrap_err();
        assert_eq!(err, SessionError::Malformed);

        // Empty halves.
        let err = decode::<Session>(".sig", SECRET).unwrap_err();
        assert_eq!(err, SessionError::Malformed);
        let err = decode::<Session>("payload.", SECRET).unwrap_err();
        assert_eq!(err, SessionError::Malformed);
    }

    #[test]
    fn session_without_groups_field_deserialises_to_empty_vec() {
        // Backwards compatibility: a session cookie issued before
        // the `groups` field existed (e.g. from a long-lived 12h
        // session in flight at the time of the gateway upgrade) must
        // still decode cleanly, landing the principal with an empty
        // group list. `#[serde(default)]` on the field is what
        // guarantees this; pin it so a future change doesn't quietly
        // break in-flight sessions.
        let legacy_json = serde_json::json!({
            "sub": "old-sub",
            "user_id": "old-user",
            "exp": now_unix() + 3600,
        });
        let payload = B64.encode(serde_json::to_vec(&legacy_json).unwrap());
        let sig = sign(payload.as_bytes(), SECRET);
        let cookie = format!("{payload}.{sig}");

        let decoded: Session = decode(&cookie, SECRET).expect("legacy session decodes");
        assert_eq!(decoded.sub, "old-sub");
        assert_eq!(decoded.user_id, "old-user");
        assert!(decoded.groups.is_empty());
    }

    #[test]
    fn decode_rejects_expired_session() {
        let session = Session {
            sub: "s".into(),
            user_id: "u".into(),
            exp: now_unix() - 1, // already expired
            groups: Vec::new(),
            session_id: None,
        };
        let encoded = encode(&session, SECRET);
        let err = decode::<Session>(&encoded, SECRET).unwrap_err();
        assert_eq!(err, SessionError::Expired);
    }

    #[test]
    fn decode_rejects_not_json_payload() {
        // Signed but not-JSON payload. We craft one by base64-
        // encoding raw bytes, signing them, and slapping the sig
        // back on.
        let payload = B64.encode(b"definitely not json");
        let sig = sign(payload.as_bytes(), SECRET);
        let cookie = format!("{payload}.{sig}");
        let err = decode::<Session>(&cookie, SECRET).unwrap_err();
        assert_eq!(err, SessionError::NotJson);
    }
}
