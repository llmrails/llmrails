//! Governance entities: users, teams, customers, business units,
//! and access profiles.
//!
//! These are control-plane only — nothing in the request hot path
//! reads from them today. They give operators a real RBAC model to
//! attach to api keys, audit logs, and cost reports.
//!
//! Cedar / OPA-style policy evaluation is reserved for a follow-up
//! (see Phase 3.2 in `docs/development-plan.md`). v1 ships a simple
//! `(resource, action)` permission set per [`AccessProfile`] — enough
//! to express "this profile can read budgets but not write keys" and
//! to plug into a richer engine later without breaking the entity
//! shape.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ConfigProvider, EntityStore, IndexFn, ResourceEntry};
use crate::utils::jsonschema::format_evaluation_error;

// ── Schemas ────────────────────────────────────────────────────────────────

macro_rules! schema_pair {
    ($name:ident, $path:literal) => {
        pub static $name: LazyLock<(serde_json::Value, jsonschema::Validator)> =
            LazyLock::new(|| {
                let doc: serde_json::Value = serde_json::from_str(include_str!($path))
                    .expect(concat!("Invalid JSON document for schema ", $path));
                let validator = jsonschema::validator_for(&doc)
                    .expect(concat!("Invalid JSON schema for ", $path));
                (doc, validator)
            });
    };
}

schema_pair!(USERS_SCHEMA, "users-schema.json");
schema_pair!(TEAMS_SCHEMA, "teams-schema.json");
schema_pair!(CUSTOMERS_SCHEMA, "customers-schema.json");
schema_pair!(BUSINESS_UNITS_SCHEMA, "business_units-schema.json");
schema_pair!(ACCESS_PROFILES_SCHEMA, "access_profiles-schema.json");

// ── Entity structs ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UserStatus {
    #[default]
    Active,
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct User {
    pub email: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "is_default_status")]
    pub status: UserStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_profile_id: Option<String>,
}

fn is_default_status(s: &UserStatus) -> bool {
    matches!(s, UserStatus::Active)
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Team {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Customer {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact_email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BusinessUnit {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub customer_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Resource {
    Apikey,
    Model,
    Route,
    Provider,
    Budget,
    Spend,
    Logs,
    Cache,
    User,
    Team,
    Customer,
    BusinessUnit,
    AccessProfile,
    AuditLog,
    Plugin,
    Prompt,
    Pricing,
    Mcp,
    // Proxy-scoped resources: these gate the data-plane HTTP surface
    // (chat completions, embeddings, etc.) rather than admin/control
    // entities. They share the same `(resource, action)` permission
    // model so a single `AccessProfile` can govern both sides.
    ChatCompletion,
    Embedding,
    AnthropicMessages,
    Responses,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Read,
    Write,
    Delete,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Permission {
    pub resource: Resource,
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AccessProfile {
    pub name: String,
    pub permissions: Vec<Permission>,
}

impl AccessProfile {
    /// `true` when this profile grants `action` on `resource`. The
    /// proxy / admin layer calls this to gate operations. Wildcards
    /// (`*` resource etc.) are not supported in v1; add them at the
    /// schema layer when the need shows up.
    pub fn allows(&self, resource: Resource, action: Action) -> bool {
        self.permissions
            .iter()
            .any(|p| p.resource == resource && p.actions.contains(&action))
    }
}

// ── Validators ─────────────────────────────────────────────────────────────

fn make_validate<T: Serialize>(
    entity: &'static str,
    schema: &'static LazyLock<(serde_json::Value, jsonschema::Validator)>,
) -> impl Fn(&str, &T) -> Result<(), String> + 'static {
    move |key: &str, value: &T| {
        let value = serde_json::to_value(value)
            .map_err(|e| format!("Failed to serialize {entity} for validation: {e}"))?;
        let evaluation = schema.1.evaluate(&value);
        if !evaluation.flag().valid {
            return Err(format!(
                r#"JSON schema validation error on {entity} "{key}": {}"#,
                format_evaluation_error(&evaluation)
            ));
        }
        Ok(())
    }
}

// ── Stores ─────────────────────────────────────────────────────────────────

static TEAMS_INDEX: &[IndexFn<Team>] = &[("by_name", |v: &Team| Some(v.name.clone()))];
static CUSTOMERS_INDEX: &[IndexFn<Customer>] = &[("by_name", |v: &Customer| Some(v.name.clone()))];
static BUSINESS_UNITS_INDEX: &[IndexFn<BusinessUnit>] =
    &[("by_name", |v: &BusinessUnit| Some(v.name.clone()))];
static ACCESS_PROFILES_INDEX: &[IndexFn<AccessProfile>] =
    &[("by_name", |v: &AccessProfile| Some(v.name.clone()))];

macro_rules! make_store {
    ($store:ident, $entity:ident, $prefix:literal, $label:literal, $schema:ident, $indexes:expr) => {
        #[derive(Clone)]
        pub struct $store {
            store: EntityStore<$entity>,
        }

        impl $store {
            pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
                let validator = {
                    let v = make_validate::<$entity>($label, &$schema);
                    fn boxed(key: &str, value: &$entity) -> Result<(), String> {
                        let evaluation = $schema
                            .1
                            .evaluate(&serde_json::to_value(value).map_err(|e| format!("{e}"))?);
                        if !evaluation.flag().valid {
                            return Err(format!(
                                r#"JSON schema validation error on {} "{}": {}"#,
                                $label,
                                key,
                                format_evaluation_error(&evaluation),
                            ));
                        }
                        Ok(())
                    }
                    drop(v);
                    Some(boxed as fn(&str, &$entity) -> Result<(), String>)
                };
                Self {
                    store: EntityStore::new(provider, $prefix, $label, validator, $indexes).await,
                }
            }

            pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<$entity>>> {
                self.store.list()
            }

            pub fn get(&self, id: &str) -> Option<ResourceEntry<$entity>> {
                self.store.get(id)
            }

            pub fn get_by_name(&self, name: &str) -> Option<ResourceEntry<$entity>> {
                self.store.get_by_secondary("by_name", name)
            }
        }
    };
}

// User uses email as its "name" index for unique lookup.
static USER_INDEXES: &[IndexFn<User>] = &[("by_email", |u: &User| Some(u.email.clone()))];

#[derive(Clone)]
pub struct UsersStore {
    store: EntityStore<User>,
}

impl UsersStore {
    pub async fn new(provider: Arc<dyn ConfigProvider + Send + Sync>) -> Self {
        fn validate(key: &str, value: &User) -> Result<(), String> {
            let evaluation = USERS_SCHEMA
                .1
                .evaluate(&serde_json::to_value(value).map_err(|e| format!("{e}"))?);
            if !evaluation.flag().valid {
                return Err(format!(
                    r#"JSON schema validation error on user "{key}": {}"#,
                    format_evaluation_error(&evaluation),
                ));
            }
            Ok(())
        }
        Self {
            store: EntityStore::new(provider, "/users/", "users", Some(validate), USER_INDEXES)
                .await,
        }
    }

    pub fn list(&self) -> Arc<HashMap<String, ResourceEntry<User>>> {
        self.store.list()
    }
    pub fn get(&self, id: &str) -> Option<ResourceEntry<User>> {
        self.store.get(id)
    }
    pub fn get_by_email(&self, email: &str) -> Option<ResourceEntry<User>> {
        self.store.get_by_secondary("by_email", email)
    }
}

make_store!(
    TeamsStore,
    Team,
    "/teams/",
    "teams",
    TEAMS_SCHEMA,
    TEAMS_INDEX
);
make_store!(
    CustomersStore,
    Customer,
    "/customers/",
    "customers",
    CUSTOMERS_SCHEMA,
    CUSTOMERS_INDEX
);
make_store!(
    BusinessUnitsStore,
    BusinessUnit,
    "/business_units/",
    "business_units",
    BUSINESS_UNITS_SCHEMA,
    BUSINESS_UNITS_INDEX
);
make_store!(
    AccessProfilesStore,
    AccessProfile,
    "/access_profiles/",
    "access_profiles",
    ACCESS_PROFILES_SCHEMA,
    ACCESS_PROFILES_INDEX
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_schema_valid() {
        assert!(jsonschema::meta::is_valid(&USERS_SCHEMA.0));
    }

    #[test]
    fn team_schema_valid() {
        assert!(jsonschema::meta::is_valid(&TEAMS_SCHEMA.0));
    }

    #[test]
    fn customer_schema_valid() {
        assert!(jsonschema::meta::is_valid(&CUSTOMERS_SCHEMA.0));
    }

    #[test]
    fn business_unit_schema_valid() {
        assert!(jsonschema::meta::is_valid(&BUSINESS_UNITS_SCHEMA.0));
    }

    #[test]
    fn access_profile_schema_valid() {
        assert!(jsonschema::meta::is_valid(&ACCESS_PROFILES_SCHEMA.0));
    }

    #[test]
    fn user_minimal_round_trip() {
        let json = serde_json::json!({
            "email": "alice@example.com",
            "name": "Alice"
        });
        let user: User = serde_json::from_value(json).unwrap();
        assert_eq!(user.email, "alice@example.com");
        assert_eq!(user.status, UserStatus::Active);
        assert_eq!(user.access_profile_id, None);
    }

    #[test]
    fn user_with_access_profile_round_trip() {
        let json = serde_json::json!({
            "email": "alice@example.com",
            "name": "Alice",
            "access_profile_id": "profile-readers"
        });
        let user: User = serde_json::from_value(json).unwrap();
        assert_eq!(user.access_profile_id.as_deref(), Some("profile-readers"));

        // `skip_serializing_if = "Option::is_none"` must keep the
        // wire shape stable for users without a profile.
        let bare = User {
            email: "b@example.com".into(),
            name: "B".into(),
            status: UserStatus::Active,
            access_profile_id: None,
        };
        let serialized = serde_json::to_value(&bare).unwrap();
        assert!(serialized.get("access_profile_id").is_none());
    }

    #[test]
    fn user_access_profile_id_rejects_empty_string() {
        let evaluation = USERS_SCHEMA.1.evaluate(&serde_json::json!({
            "email": "alice@example.com",
            "name": "Alice",
            "access_profile_id": ""
        }));
        assert!(!evaluation.flag().valid);
    }

    #[test]
    fn access_profile_allows_correct_permission() {
        let p = AccessProfile {
            name: "reader".into(),
            permissions: vec![Permission {
                resource: Resource::Budget,
                actions: vec![Action::Read],
            }],
        };
        assert!(p.allows(Resource::Budget, Action::Read));
        assert!(!p.allows(Resource::Budget, Action::Write));
        assert!(!p.allows(Resource::Apikey, Action::Read));
    }

    #[test]
    fn user_invalid_missing_email() {
        let evaluation = USERS_SCHEMA.1.evaluate(&serde_json::json!({"name": "x"}));
        assert!(!evaluation.flag().valid);
    }

    #[test]
    fn access_profile_invalid_unknown_resource() {
        let evaluation = ACCESS_PROFILES_SCHEMA.1.evaluate(&serde_json::json!({
            "name": "x",
            "permissions": [{"resource": "magic", "actions": ["read"]}]
        }));
        assert!(!evaluation.flag().valid);
    }

    #[test]
    fn access_profile_schema_accepts_proxy_resources() {
        // The proxy-scoped resources land in the same enum as the
        // admin ones so a single profile can govern both planes.
        for resource in [
            "chat_completion",
            "embedding",
            "anthropic_messages",
            "responses",
            "mcp",
        ] {
            let evaluation = ACCESS_PROFILES_SCHEMA.1.evaluate(&serde_json::json!({
                "name": "proxy-profile",
                "permissions": [{"resource": resource, "actions": ["write"]}]
            }));
            assert!(
                evaluation.flag().valid,
                "schema rejected proxy resource '{resource}'",
            );
        }
    }

    #[test]
    fn access_profile_allows_proxy_resource() {
        let p = AccessProfile {
            name: "proxy-writer".into(),
            permissions: vec![Permission {
                resource: Resource::ChatCompletion,
                actions: vec![Action::Write],
            }],
        };
        assert!(p.allows(Resource::ChatCompletion, Action::Write));
        assert!(!p.allows(Resource::ChatCompletion, Action::Read));
        assert!(!p.allows(Resource::Embedding, Action::Write));
    }
}
