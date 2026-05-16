//! OIDC admin-auth flow. Feature-gated behind `oidc-admin`.
//!
//! Wiring overview:
//!
//! 1. At boot, [`OidcState::new`] reads `LLMRAILS_OIDC_*` env vars
//!    and parks the result on the `AppState`. Discovery against the
//!    IdP happens lazily on first use so the gateway can still boot
//!    when the IdP is unreachable; subsequent attempts retry.
//! 2. [`middleware::oidc_middleware`] runs in front of the existing
//!    `admin::auth()` layer. When the request carries a valid
//!    signed session cookie it installs an `OidcUser` [`Principal`]
//!    into request extensions and `auth()` honours it. Otherwise it
//!    is a no-op and the static-key path kicks in.
//! 3. [`routes::router`] exposes the `/login`, `/callback`, and
//!    `/logout` handlers. These mount inside `/llmrails/admin/oidc`
//!    *outside* the static-key `auth()` layer because they have to
//!    be reachable before the user has any credentials.
//!
//! [`Principal`]: crate::admin::principal::Principal

pub mod config;
pub mod middleware;
pub mod refresh;
pub mod routes;
pub mod session;
pub mod session_store;

use std::sync::Arc;

use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreClient, CoreErrorResponseType, CoreGenderClaim,
    CoreJsonWebKey, CoreJweContentEncryptionAlgorithm, CoreProviderMetadata, CoreRevocableToken,
    CoreRevocationErrorResponse, CoreTokenIntrospectionResponse, CoreTokenResponse,
};
use openidconnect::{
    ClientId, ClientSecret, EmptyAdditionalClaims, EndpointMaybeSet, EndpointNotSet, EndpointSet,
    IssuerUrl, RedirectUrl, StandardErrorResponse,
};
use tokio::sync::OnceCell;

pub use config::{OidcConfig, OidcConfigError};

/// Concrete client typestate after we set the redirect URL during
/// discovery. The library uses 17 generic parameters to track which
/// endpoints have been configured; we pin the type alias here so
/// `Arc<DiscoveredClient>` can move around the codebase without
/// every signature dragging the full list.
pub type DiscoveredClient = openidconnect::Client<
    EmptyAdditionalClaims,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJsonWebKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    CoreTokenResponse,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

/// Shared runtime state for the OIDC subsystem. Cheap to clone — all
/// the heavy bits live behind `Arc`.
#[derive(Clone)]
pub struct OidcState {
    pub config: Arc<OidcConfig>,
    pub http: openidconnect::reqwest::Client,
    /// Lazily-discovered client. We don't fail boot when the IdP is
    /// briefly unreachable; the first request that needs it pays the
    /// discovery cost and any subsequent failures bubble up as 503.
    client: Arc<OnceCell<DiscoveredClient>>,
    /// Server-side state backing silent renewal. Maps a cookie
    /// `session_id` to the refresh-token bookkeeping needed to mint
    /// a fresh access token before the current one expires.
    pub session_store: session_store::OidcSessionStore,
}

impl OidcState {
    /// Construct an OIDC state from env. No network I/O happens
    /// here; discovery is deferred until [`OidcState::client`] is
    /// awaited.
    //
    // Boot wiring (in `lib.rs`) calls this once the feature is on
    // and the env is populated; allow dead-code so the feature can
    // be enabled in isolation (e.g. by an embedder) without
    // forcing a binary-side reference.
    #[allow(dead_code)]
    pub fn from_env() -> Result<Self, OidcConfigError> {
        let cfg = OidcConfig::from_env()?;
        Self::from_config(cfg)
    }

    /// Build state from a pre-validated config. Splits the env
    /// parsing out so unit tests can wire a hand-rolled config
    /// without env-var contamination.
    #[allow(dead_code)]
    pub fn from_config(cfg: OidcConfig) -> Result<Self, OidcConfigError> {
        // `reqwest::ClientBuilder::build` only fails on internal TLS
        // misconfiguration; we surface that as a hard error so the
        // operator sees it at boot instead of as a per-request 500.
        let http = openidconnect::reqwest::ClientBuilder::new()
            // Per the openidconnect README the discovery client
            // MUST disable redirect-following — leaking the
            // Authorization header on a cross-origin redirect is an
            // attack surface.
            .redirect(openidconnect::reqwest::redirect::Policy::none())
            .build()
            .expect("reqwest client builder succeeds with default config");
        Ok(Self {
            config: Arc::new(cfg),
            http,
            client: Arc::new(OnceCell::new()),
            session_store: session_store::OidcSessionStore::new(),
        })
    }

    /// Resolve the configured OIDC client, doing IdP discovery on
    /// first call. Subsequent calls return the cached client. Errors
    /// are *not* cached — a transient IdP outage at first request
    /// shouldn't permanently break the flow.
    pub async fn client(&self) -> anyhow::Result<&DiscoveredClient> {
        self.client
            .get_or_try_init(|| async {
                let issuer = IssuerUrl::new(self.config.issuer.clone())?;
                let metadata = CoreProviderMetadata::discover_async(issuer, &self.http).await?;
                let client = CoreClient::from_provider_metadata(
                    metadata,
                    ClientId::new(self.config.client_id.clone()),
                    Some(ClientSecret::new(self.config.client_secret.clone())),
                )
                .set_redirect_uri(RedirectUrl::new(self.config.redirect_url.clone())?);
                Ok::<_, anyhow::Error>(client)
            })
            .await
    }
}

/// Pull the configured groups claim list out of an arbitrary JSON
/// id-token claims map. Tries the operator-supplied claim name
/// first, then a small list of common defaults (Okta, Cognito,
/// Azure). Values are lower-cased so policy code can do case-
/// insensitive matches; non-string members are skipped silently.
///
/// Called by the OIDC callback handler after id-token verification;
/// the result is stored on the session cookie and surfaced via
/// `Principal::groups` for downstream policy.
pub fn extract_groups(claims: &serde_json::Value, override_claim: Option<&str>) -> Vec<String> {
    let candidates: Vec<&str> = match override_claim {
        Some(name) => vec![name],
        None => vec!["groups", "cognito:groups", "roles"],
    };
    for name in candidates {
        let Some(value) = claims.get(name) else {
            continue;
        };
        if let Some(arr) = value.as_array() {
            return arr
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_lowercase()))
                .collect();
        }
        // A few IdPs (Auth0, older Cognito flows) emit a single
        // string when the user belongs to exactly one group. Treat
        // it the same as a length-1 array.
        if let Some(s) = value.as_str() {
            return vec![s.to_lowercase()];
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn extract_groups_reads_default_claim() {
        let claims = json!({ "groups": ["Admin", "BillingOps"] });
        assert_eq!(extract_groups(&claims, None), vec!["admin", "billingops"]);
    }

    #[test]
    fn extract_groups_honours_override_claim() {
        let claims = json!({
            "groups": ["should-not-pick"],
            "cognito:groups": ["Ops", "Engineering"],
        });
        assert_eq!(
            extract_groups(&claims, Some("cognito:groups")),
            vec!["ops", "engineering"]
        );
    }

    #[test]
    fn extract_groups_falls_back_through_defaults() {
        let claims = json!({ "cognito:groups": ["Admin"] });
        // No override, default `groups` is absent → try
        // `cognito:groups` next.
        assert_eq!(extract_groups(&claims, None), vec!["admin"]);
    }

    #[test]
    fn extract_groups_accepts_scalar_string() {
        let claims = json!({ "groups": "OnlyOne" });
        assert_eq!(extract_groups(&claims, None), vec!["onlyone"]);
    }

    #[test]
    fn extract_groups_empty_when_absent() {
        let claims = json!({ "other": "thing" });
        assert!(extract_groups(&claims, None).is_empty());
    }

    #[test]
    fn extract_groups_skips_non_string_array_members() {
        let claims = json!({ "groups": ["Admin", 42, null, "Ops"] });
        assert_eq!(extract_groups(&claims, None), vec!["admin", "ops"]);
    }

    #[test]
    fn extract_groups_returns_empty_when_override_missing() {
        let claims = json!({ "groups": ["one"] });
        // The operator pinned the claim name but the IdP didn't
        // emit it — don't silently fall back to defaults.
        assert!(extract_groups(&claims, Some("roles")).is_empty());
    }
}
