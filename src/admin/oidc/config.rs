//! Environment-driven configuration for the OIDC admin-auth flow.
//!
//! Five env vars are required to enable the flow:
//!
//! * `LLMRAILS_OIDC_ISSUER` — discovery base URL (no trailing
//!   `/.well-known/openid-configuration`; the OIDC library appends
//!   it).
//! * `LLMRAILS_OIDC_CLIENT_ID` — confidential-client id registered
//!   with the IdP.
//! * `LLMRAILS_OIDC_CLIENT_SECRET` — paired secret.
//! * `LLMRAILS_OIDC_REDIRECT_URL` — absolute callback URL the
//!   gateway exposes (must match what's registered at the IdP).
//! * `LLMRAILS_OIDC_SESSION_SECRET` — HMAC-SHA256 key that signs the
//!   session cookie. At least 32 bytes; rotated by operators when
//!   they want to invalidate every live session at once.
//!
//! Two optional knobs:
//!
//! * `LLMRAILS_OIDC_SCOPES` — comma-separated extra scopes beyond
//!   the implicit `openid`. Defaults to `email,profile`.
//! * `LLMRAILS_OIDC_GROUPS_CLAIM` — name of the ID-token claim that
//!   carries group / role labels (Cognito uses `cognito:groups`,
//!   Okta uses `groups`, Azure uses `roles`). When unset the
//!   middleware tries the common variants in order.

use std::env;

use thiserror::Error;

/// Minimum acceptable length of the session-signing secret. 32 bytes
/// is the SHA-256 block size — anything shorter leaks structure in
/// the HMAC output.
const MIN_SESSION_SECRET_LEN: usize = 32;

/// Default scopes requested from the IdP when the operator hasn't
/// overridden `LLMRAILS_OIDC_SCOPES`. `openid` is always added
/// implicitly by the middleware regardless of this value.
const DEFAULT_EXTRA_SCOPES: &[&str] = &["email", "profile"];

/// All knobs the OIDC flow needs at runtime, validated once at boot.
#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_url: String,
    /// Raw HMAC key used for signing the session cookie. Kept as
    /// `Vec<u8>` so callers can zeroize if they want; we never log
    /// it.
    pub session_secret: Vec<u8>,
    /// Scopes beyond the implicit `openid`. Always populated — the
    /// default falls back to `DEFAULT_EXTRA_SCOPES`.
    pub extra_scopes: Vec<String>,
    /// Override for the claim name that carries group labels. When
    /// `None` the `/callback` handler probes `groups`,
    /// `cognito:groups`, `roles` in that order via
    /// `oidc::extract_groups` and stashes the result on the session
    /// cookie for the middleware to copy onto
    /// [`Principal::groups`](crate::admin::principal::Principal).
    pub groups_claim: Option<String>,
}

/// Failure modes for [`OidcConfig::from_env`]. Returned at boot so
/// operators see exactly which env var is missing before the gateway
/// starts serving traffic.
#[derive(Debug, Error)]
pub enum OidcConfigError {
    #[error("missing required environment variable {0}")]
    Missing(&'static str),
    #[error("environment variable {var} is too short ({len} bytes); need at least {min} bytes")]
    SecretTooShort {
        var: &'static str,
        len: usize,
        min: usize,
    },
}

impl OidcConfig {
    /// Read every `LLMRAILS_OIDC_*` env var and validate the
    /// invariants. Pure (no I/O) so call sites can `?` it during
    /// router construction.
    pub fn from_env() -> Result<Self, OidcConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    /// Testable variant: the caller supplies the lookup function so
    /// the unit tests don't have to mutate process env.
    pub(crate) fn from_lookup<F>(get: F) -> Result<Self, OidcConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let issuer = required(&get, "LLMRAILS_OIDC_ISSUER")?;
        let client_id = required(&get, "LLMRAILS_OIDC_CLIENT_ID")?;
        let client_secret = required(&get, "LLMRAILS_OIDC_CLIENT_SECRET")?;
        let redirect_url = required(&get, "LLMRAILS_OIDC_REDIRECT_URL")?;
        let session_secret_raw = required(&get, "LLMRAILS_OIDC_SESSION_SECRET")?;
        if session_secret_raw.len() < MIN_SESSION_SECRET_LEN {
            return Err(OidcConfigError::SecretTooShort {
                var: "LLMRAILS_OIDC_SESSION_SECRET",
                len: session_secret_raw.len(),
                min: MIN_SESSION_SECRET_LEN,
            });
        }

        let extra_scopes = get("LLMRAILS_OIDC_SCOPES")
            .map(|raw| {
                raw.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                DEFAULT_EXTRA_SCOPES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
            });

        let groups_claim = get("LLMRAILS_OIDC_GROUPS_CLAIM")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Ok(Self {
            issuer,
            client_id,
            client_secret,
            redirect_url,
            session_secret: session_secret_raw.into_bytes(),
            extra_scopes,
            groups_claim,
        })
    }
}

fn required<F>(get: &F, key: &'static str) -> Result<String, OidcConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    get(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .ok_or(OidcConfigError::Missing(key))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup<'a>(
        map: &'a HashMap<&'static str, &'static str>,
    ) -> impl Fn(&str) -> Option<String> + 'a {
        |key: &str| map.get(key).map(|v| (*v).to_string())
    }

    fn base_env() -> HashMap<&'static str, &'static str> {
        let mut m = HashMap::new();
        m.insert("LLMRAILS_OIDC_ISSUER", "https://example.com");
        m.insert("LLMRAILS_OIDC_CLIENT_ID", "client");
        m.insert("LLMRAILS_OIDC_CLIENT_SECRET", "shh");
        m.insert("LLMRAILS_OIDC_REDIRECT_URL", "https://app/cb");
        // Exactly 32 bytes to satisfy MIN_SESSION_SECRET_LEN.
        m.insert(
            "LLMRAILS_OIDC_SESSION_SECRET",
            "0123456789abcdef0123456789abcdef",
        );
        m
    }

    #[test]
    fn from_env_happy_path_with_defaults() {
        let env = base_env();
        let cfg = OidcConfig::from_lookup(lookup(&env)).unwrap();
        assert_eq!(cfg.issuer, "https://example.com");
        assert_eq!(cfg.client_id, "client");
        assert_eq!(cfg.client_secret, "shh");
        assert_eq!(cfg.redirect_url, "https://app/cb");
        assert_eq!(cfg.session_secret.len(), 32);
        // Defaults applied.
        assert_eq!(cfg.extra_scopes, vec!["email", "profile"]);
        assert!(cfg.groups_claim.is_none());
    }

    #[test]
    fn from_env_parses_scopes_and_groups_claim() {
        let mut env = base_env();
        env.insert("LLMRAILS_OIDC_SCOPES", "email, groups , offline_access");
        env.insert("LLMRAILS_OIDC_GROUPS_CLAIM", "cognito:groups");
        let cfg = OidcConfig::from_lookup(lookup(&env)).unwrap();
        assert_eq!(cfg.extra_scopes, vec!["email", "groups", "offline_access"]);
        assert_eq!(cfg.groups_claim.as_deref(), Some("cognito:groups"));
    }

    #[test]
    fn from_env_empty_scopes_value_falls_back_to_default() {
        let mut env = base_env();
        env.insert("LLMRAILS_OIDC_SCOPES", "   ,, ");
        let cfg = OidcConfig::from_lookup(lookup(&env)).unwrap();
        assert_eq!(cfg.extra_scopes, vec!["email", "profile"]);
    }

    #[test]
    fn from_env_rejects_missing_required_var() {
        let mut env = base_env();
        env.remove("LLMRAILS_OIDC_CLIENT_ID");
        let err = OidcConfig::from_lookup(lookup(&env)).unwrap_err();
        assert!(matches!(
            err,
            OidcConfigError::Missing("LLMRAILS_OIDC_CLIENT_ID")
        ));
    }

    #[test]
    fn from_env_treats_whitespace_only_as_missing() {
        let mut env = base_env();
        env.insert("LLMRAILS_OIDC_ISSUER", "   ");
        let err = OidcConfig::from_lookup(lookup(&env)).unwrap_err();
        assert!(matches!(
            err,
            OidcConfigError::Missing("LLMRAILS_OIDC_ISSUER")
        ));
    }

    #[test]
    fn from_env_rejects_short_session_secret() {
        let mut env = base_env();
        env.insert("LLMRAILS_OIDC_SESSION_SECRET", "tooshort");
        let err = OidcConfig::from_lookup(lookup(&env)).unwrap_err();
        assert!(matches!(
            err,
            OidcConfigError::SecretTooShort {
                var: "LLMRAILS_OIDC_SESSION_SECRET",
                len: 8,
                min: 32
            }
        ));
    }
}
