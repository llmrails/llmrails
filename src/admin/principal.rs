//! Authenticated caller identity for admin endpoints.
//!
//! Admin authentication can come from one of several sources:
//!
//! * A static admin key configured in `config.yaml`
//!   (`deployment.admin.admin_key[*]`) — the default and only mode
//!   today.
//! * (Coming): an OIDC IdP that issues a session cookie after the
//!   user signs in. The session resolves to a [`User`] entity whose
//!   `access_profile_id` then drives policy.
//! * (Coming): a service-account bearer token for machine-to-machine
//!   admin clients.
//!
//! All three converge on a [`Principal`] stored in the request
//! extensions before the policy enforcement middleware runs. The
//! policy evaluator only consults the `Principal` — it does not
//! know about admin keys vs. OIDC users vs. service accounts. This
//! keeps the auth-mode plumbing localized to the front-end
//! middleware that produces the [`Principal`].
//!
//! [`User`]: crate::config::entities::User

use serde::Serialize;

/// What kind of credential established this request's identity.
#[allow(dead_code)] // OidcUser / ServiceAccount populated by upcoming middleware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    /// Static admin key from config. Trusted; mapped to an access
    /// profile by the `admin_key[*].access_profile` field.
    StaticAdminKey,
    /// User authenticated via OIDC discovery + auth-code flow. The
    /// access profile is looked up from the resolved
    /// [`User`](crate::config::entities::User) entity.
    OidcUser,
    /// Machine-to-machine service-account bearer token. Future.
    ServiceAccount,
}

/// Caller identity for an admin request, populated by whichever
/// front-end middleware authenticated the caller.
#[derive(Debug, Clone, Serialize)]
pub struct Principal {
    pub kind: PrincipalKind,

    /// Stable, opaque subject identifier.
    ///
    /// * `StaticAdminKey` — short hash of the bearer key.
    /// * `OidcUser` — the IdP's `sub` claim (or the resolved `User`
    ///   resource id if the IdP-to-User mapping has been applied).
    /// * `ServiceAccount` — the service-account resource id.
    pub subject: String,

    /// Email address if the auth source provides one.
    pub email: Option<String>,

    /// Human-readable display name, when known.
    pub display_name: Option<String>,

    /// Groups / role labels supplied by the IdP, normalised to
    /// lower-case strings. Empty for static admin keys; populated
    /// for OIDC users when the IdP includes a `groups` claim.
    pub groups: Vec<String>,

    /// Name of the [`AccessProfile`](crate::config::entities::AccessProfile)
    /// the policy evaluator should check this request against. `None`
    /// means "no profile gate" — full admin access — and is the legacy
    /// behaviour for admin keys without an explicit `access_profile`
    /// field.
    pub access_profile_name: Option<String>,
}

impl Principal {
    /// Construct a principal for a static admin key. Subject is a
    /// short fingerprint of the raw key so the audit log can
    /// identify which configured key was used without leaking it.
    pub fn from_static_admin_key(
        key_subject: String,
        access_profile_name: Option<String>,
    ) -> Self {
        Self {
            kind: PrincipalKind::StaticAdminKey,
            subject: key_subject,
            email: None,
            display_name: None,
            groups: Vec::new(),
            access_profile_name,
        }
    }
}

/// Convenience helper for handlers that need to know who the caller
/// is. Returns `None` only if the auth middleware short-circuited
/// before installing a Principal (which is itself an internal bug
/// — endpoints behind `auth()` always see one).
#[allow(dead_code)]
pub fn principal_from_extensions(extensions: &http::Extensions) -> Option<&Principal> {
    extensions.get::<Principal>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_admin_key_principal_records_subject_and_profile() {
        let p = Principal::from_static_admin_key(
            "ak_a1b2c3".into(),
            Some("super-admin".into()),
        );
        assert_eq!(p.kind, PrincipalKind::StaticAdminKey);
        assert_eq!(p.subject, "ak_a1b2c3");
        assert_eq!(p.access_profile_name.as_deref(), Some("super-admin"));
        assert!(p.email.is_none());
        assert!(p.groups.is_empty());
    }

    #[test]
    fn static_admin_key_with_no_profile_grants_unscoped_access() {
        let p = Principal::from_static_admin_key("ak".into(), None);
        // The policy middleware treats `access_profile_name == None`
        // as legacy full-admin. Document that contract here.
        assert!(p.access_profile_name.is_none());
    }

    #[test]
    fn principal_serializes_to_snake_case_kind() {
        let p = Principal::from_static_admin_key("x".into(), None);
        let s = serde_json::to_string(&p).unwrap();
        assert!(s.contains("\"kind\":\"static_admin_key\""));
    }
}
