mod apikeys;
mod audit;
mod budgets;
mod cache;
mod cluster;
mod governance;
mod logs;
mod mcp;
mod models;
mod observability;
#[cfg(feature = "oidc-admin")]
pub mod oidc;
mod playground;
mod plugins;
mod pricing;
pub mod principal;
mod prompts;
mod providers;
mod ratelimit;
mod routes;
mod scim;
mod settings;
mod spend;
mod types;
mod webhooks;

use std::sync::Arc;

use anyhow::Result;
use axum::{
    Router,
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use utoipa::{
    Modify, OpenApi,
    openapi::security::{
        ApiKey as OASApiKey, ApiKeyValue as OASApiKeyValue, HttpAuthScheme,
        HttpBuilder as OASHttpBuilder, SecurityScheme,
    },
};
use utoipa_scalar::{Scalar, Servable as ScalarServable};

use crate::{
    admin::types::AuthError,
    audit::AuditSink,
    cache::ResponseCache,
    config::{Config, ConfigProvider, entities::{ResourceRegistry, RuntimeStore}},
    events::RingSink,
    proxy::CircuitBreakerPlugin,
    spend::SpendAggregator,
    webhooks::WebhookDispatcher,
};

pub const PATH_PREFIX: &str = "/llmrails/admin";

#[derive(OpenApi)]
#[openapi(
    info(description = "AI Gateway Admin API"),
    modifiers(&SecurityAddon),
    tags(
        (name = models::OPENAPI_TAG, description = "Admin API for managing AI models"),
        (name = apikeys::OPENAPI_TAG, description = "Admin API for managing API keys"),
        (name = providers::OPENAPI_TAG, description = "Admin API for managing AI providers"),
        (name = routes::OPENAPI_TAG, description = "Admin API for managing routing rules (fallback / weighted)"),
        (name = budgets::OPENAPI_TAG, description = "Admin API for managing per-scope spend budgets"),
        (name = spend::OPENAPI_TAG, description = "Admin API for reading aggregated spend"),
        (name = logs::OPENAPI_TAG, description = "Admin API for reading per-request logs"),
        (name = cache::OPENAPI_TAG, description = "Admin API for invalidating cached responses"),
        (name = governance::OPENAPI_TAG, description = "Admin API for users, teams, customers, business units, access profiles"),
        (name = audit::OPENAPI_TAG, description = "Admin API for reading the audit log"),
        (name = webhooks::OPENAPI_TAG, description = "Admin API for managing outbound webhooks"),
        (name = ratelimit::OPENAPI_TAG, description = "Admin API for inspecting current ratelimit consumption"),
        (name = observability::OPENAPI_TAG, description = "Admin API for lifetime traffic and cost counters"),
        (name = plugins::OPENAPI_TAG, description = "Admin API for managing user-authored plugins"),
        (name = cluster::OPENAPI_TAG, description = "Read-only cluster status (pod registry, etcd, build info)"),
        (name = settings::OPENAPI_TAG, description = "Hot-reloadable runtime settings singleton"),
        (name = prompts::OPENAPI_TAG, description = "Admin API for managing reusable prompt templates"),
        (name = pricing::OPENAPI_TAG, description = "Admin API for managing per-model pricing overrides"),
        (name = mcp::OPENAPI_TAG, description = "Admin API for managing MCP servers and reading their cached tool lists")
    ),
    security(
        ("bearer" = []),
        ("api_key" = [])
    ),
    paths(
        models::list,
        models::get,
        models::post,
        models::put,
        models::delete,
        providers::list,
        providers::get,
        providers::post,
        providers::put,
        providers::delete,
        apikeys::list,
        apikeys::get,
        apikeys::post,
        apikeys::put,
        apikeys::delete,
        routes::list,
        routes::get,
        routes::post,
        routes::put,
        routes::delete,
        budgets::list,
        budgets::get,
        budgets::post,
        budgets::put,
        budgets::delete,
        spend::list,
        logs::list,
        cache::purge,
        governance::users::list,
        governance::users::get,
        governance::users::post,
        governance::users::put,
        governance::users::delete,
        governance::teams::list,
        governance::teams::get,
        governance::teams::post,
        governance::teams::put,
        governance::teams::delete,
        governance::customers::list,
        governance::customers::get,
        governance::customers::post,
        governance::customers::put,
        governance::customers::delete,
        governance::business_units::list,
        governance::business_units::get,
        governance::business_units::post,
        governance::business_units::put,
        governance::business_units::delete,
        governance::access_profiles::list,
        governance::access_profiles::get,
        governance::access_profiles::post,
        governance::access_profiles::put,
        governance::access_profiles::delete,
        audit::list,
        webhooks::list,
        webhooks::get,
        webhooks::post,
        webhooks::put,
        webhooks::delete,
        ratelimit::list_stats,
        observability::summary,
        observability::providers,
        plugins::list,
        plugins::get,
        plugins::post,
        plugins::put,
        plugins::delete,
        plugins::upload,
        cluster::info,
        settings::get_runtime,
        settings::put_runtime,
        prompts::list,
        prompts::get,
        prompts::post,
        prompts::put,
        prompts::delete,
        pricing::list,
        pricing::get,
        pricing::post,
        pricing::put,
        pricing::delete,
        mcp::list,
        mcp::get,
        mcp::post,
        mcp::put,
        mcp::delete,
        mcp::tools,
        mcp::probe,
        mcp::groups_list,
        mcp::groups_get,
        mcp::groups_post,
        mcp::groups_put,
        mcp::groups_delete,
        mcp::stats,
        mcp::invoke,
        mcp::activity,
    )
)]
struct ApiDoc;

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "bearer",
                SecurityScheme::Http(OASHttpBuilder::new().scheme(HttpAuthScheme::Bearer).build()),
            );
            components.add_security_scheme(
                "api_key",
                SecurityScheme::ApiKey(OASApiKey::Header(OASApiKeyValue::new("x-api-key"))),
            );
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    config: Arc<Config>,
    config_provider: Arc<dyn ConfigProvider>,
    resources: Arc<ResourceRegistry>,
    spend: Arc<SpendAggregator>,
    ring_sink: Arc<RingSink>,
    cache: Arc<dyn ResponseCache>,
    audit: Arc<dyn AuditSink>,
    webhooks: Option<WebhookDispatcher>,
    proxy_router: Option<Router>,
    breaker: Option<Arc<CircuitBreakerPlugin>>,
    runtime: Arc<RuntimeStore>,
    mcp: Arc<crate::mcp::McpManager>,
    #[cfg(feature = "wasm-plugins")]
    wasm_pipeline: Option<Arc<llmrails_plugin_wasm::PluginPipeline>>,
    /// Pre-discovered OIDC client + signing material. `None` when
    /// the feature is on but no `LLMRAILS_OIDC_*` env vars are set —
    /// the middleware then short-circuits to a no-op.
    #[cfg(feature = "oidc-admin")]
    oidc: Option<Arc<oidc::OidcState>>,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Arc<Config>,
        config_provider: Arc<dyn ConfigProvider>,
        resources: Arc<ResourceRegistry>,
        spend: Arc<SpendAggregator>,
        ring_sink: Arc<RingSink>,
        cache: Arc<dyn ResponseCache>,
        audit: Arc<dyn AuditSink>,
        webhooks: Option<WebhookDispatcher>,
        proxy_router: Option<Router>,
        breaker: Option<Arc<CircuitBreakerPlugin>>,
        runtime: Arc<RuntimeStore>,
        mcp: Arc<crate::mcp::McpManager>,
    ) -> Self {
        Self {
            config,
            config_provider,
            resources,
            spend,
            ring_sink,
            cache,
            audit,
            webhooks,
            proxy_router,
            breaker,
            runtime,
            mcp,
            #[cfg(feature = "wasm-plugins")]
            wasm_pipeline: None,
            #[cfg(feature = "oidc-admin")]
            oidc: None,
        }
    }

    /// Attach a pre-built OIDC state. Boot calls this when the
    /// feature is on and the env vars are populated; left `None`
    /// when the operator hasn't configured OIDC.
    #[cfg(feature = "oidc-admin")]
    #[allow(dead_code)]
    pub fn with_oidc(mut self, oidc: Arc<oidc::OidcState>) -> Self {
        self.oidc = Some(oidc);
        self
    }

    /// Attach the WASM plugin pipeline. Boot wires this once at
    /// startup so admin endpoints can inspect runtime state (events,
    /// installed plugins).
    #[cfg(feature = "wasm-plugins")]
    pub fn with_wasm_pipeline(
        mut self,
        pipeline: Arc<llmrails_plugin_wasm::PluginPipeline>,
    ) -> Self {
        self.wasm_pipeline = Some(pipeline);
        self
    }

    #[cfg(feature = "wasm-plugins")]
    pub fn wasm_pipeline(&self) -> Option<&Arc<llmrails_plugin_wasm::PluginPipeline>> {
        self.wasm_pipeline.as_ref()
    }

    pub fn mcp(&self) -> &Arc<crate::mcp::McpManager> {
        &self.mcp
    }

    pub fn runtime(&self) -> &RuntimeStore {
        &self.runtime
    }

    pub fn breaker(&self) -> Option<&Arc<CircuitBreakerPlugin>> {
        self.breaker.as_ref()
    }

    pub fn webhooks(&self) -> Option<&WebhookDispatcher> {
        self.webhooks.as_ref()
    }

    pub fn audit(&self) -> &Arc<dyn AuditSink> {
        &self.audit
    }

    pub fn spend(&self) -> &SpendAggregator {
        &self.spend
    }

    pub fn ring_sink(&self) -> &RingSink {
        &self.ring_sink
    }

    pub fn config_provider(&self) -> &Arc<dyn ConfigProvider> {
        &self.config_provider
    }

    pub fn cache(&self) -> &Arc<dyn ResponseCache> {
        &self.cache
    }

    pub fn proxy_router(&self) -> Option<Router> {
        self.proxy_router.clone()
    }
}

pub fn create_router(state: AppState) -> Result<Router> {
    // Build the admin subrouter as a local binding so the
    // `oidc-admin` feature can conditionally add its own pre-auth
    // middleware + public-routes branch without touching the rest
    // of the construction chain.
    let admin_inner = Router::new()
                .merge(
                    Router::new()
                        .route("/models", get(models::list).post(models::post))
                        .route(
                            "/models/{id}",
                            get(models::get).put(models::put).delete(models::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route("/providers", get(providers::list).post(providers::post))
                        .route(
                            "/providers/{id}",
                            get(providers::get)
                                .put(providers::put)
                                .delete(providers::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route("/apikeys", get(apikeys::list).post(apikeys::post))
                        .route(
                            "/apikeys/{id}",
                            get(apikeys::get).put(apikeys::put).delete(apikeys::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route("/routes", get(routes::list).post(routes::post))
                        .route(
                            "/routes/{id}",
                            get(routes::get).put(routes::put).delete(routes::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route("/budgets", get(budgets::list).post(budgets::post))
                        .route(
                            "/budgets/{id}",
                            get(budgets::get).put(budgets::put).delete(budgets::delete),
                        ),
                )
                .merge(Router::new().route("/spend/{period}", get(spend::list)))
                .merge(Router::new().route("/logs", get(logs::list)))
                .merge(Router::new().route("/cache/purge", post(cache::purge)))
                .merge(Router::new().route("/audit", get(audit::list)))
                .merge(Router::new().route("/ratelimit/stats", get(ratelimit::list_stats)))
                .merge(Router::new().route("/observability/summary", get(observability::summary)))
                .merge(Router::new().route("/observability/providers", get(observability::providers)))
                .merge(Router::new().route("/cluster/info", get(cluster::info)))
                .merge(
                    Router::new().route(
                        "/settings/runtime",
                        get(settings::get_runtime).put(settings::put_runtime),
                    ),
                )
                .merge(
                    Router::new()
                        .route("/users", get(governance::users::list).post(governance::users::post))
                        .route(
                            "/users/{id}",
                            get(governance::users::get)
                                .put(governance::users::put)
                                .delete(governance::users::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route("/teams", get(governance::teams::list).post(governance::teams::post))
                        .route(
                            "/teams/{id}",
                            get(governance::teams::get)
                                .put(governance::teams::put)
                                .delete(governance::teams::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route(
                            "/customers",
                            get(governance::customers::list).post(governance::customers::post),
                        )
                        .route(
                            "/customers/{id}",
                            get(governance::customers::get)
                                .put(governance::customers::put)
                                .delete(governance::customers::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route(
                            "/business_units",
                            get(governance::business_units::list)
                                .post(governance::business_units::post),
                        )
                        .route(
                            "/business_units/{id}",
                            get(governance::business_units::get)
                                .put(governance::business_units::put)
                                .delete(governance::business_units::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route(
                            "/access_profiles",
                            get(governance::access_profiles::list)
                                .post(governance::access_profiles::post),
                        )
                        .route(
                            "/access_profiles/{id}",
                            get(governance::access_profiles::get)
                                .put(governance::access_profiles::put)
                                .delete(governance::access_profiles::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route("/webhooks", get(webhooks::list).post(webhooks::post))
                        .route(
                            "/webhooks/{id}",
                            get(webhooks::get).put(webhooks::put).delete(webhooks::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route("/plugins", get(plugins::list).post(plugins::post))
                        .route(
                            "/plugins/{id}",
                            get(plugins::get).put(plugins::put).delete(plugins::delete),
                        )
                        .route("/plugins/{id}/upload", post(plugins::upload))
                        .route("/plugins/{id}/events", get(plugins::events))
                        .route("/plugins/{id}/test", post(plugins::test)),
                )
                .merge(
                    Router::new()
                        .route("/prompts", get(prompts::list).post(prompts::post))
                        .route(
                            "/prompts/{id}",
                            get(prompts::get).put(prompts::put).delete(prompts::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route("/pricing", get(pricing::list).post(pricing::post))
                        .route(
                            "/pricing/{id}",
                            get(pricing::get).put(pricing::put).delete(pricing::delete),
                        ),
                )
                .merge(
                    Router::new()
                        .route("/mcp/servers", get(mcp::list).post(mcp::post))
                        .route(
                            "/mcp/servers/{id}",
                            get(mcp::get).put(mcp::put).delete(mcp::delete),
                        )
                        .route("/mcp/servers/{id}/tools", get(mcp::tools))
                        .route("/mcp/servers/{id}/probe", post(mcp::probe))
                        .route("/mcp/servers/{id}/invoke", post(mcp::invoke))
                        .route(
                            "/mcp/tool-groups",
                            get(mcp::groups_list).post(mcp::groups_post),
                        )
                        .route(
                            "/mcp/tool-groups/{id}",
                            get(mcp::groups_get)
                                .put(mcp::groups_put)
                                .delete(mcp::groups_delete),
                        )
                        .route("/mcp/stats", get(mcp::stats))
                        .route("/mcp/activity", get(mcp::activity)),
                )
                .layer(axum::middleware::from_fn_with_state(state.clone(), audit_writes))
                .layer(axum::middleware::from_fn_with_state(state.clone(), auth));

    // OIDC: the cookie middleware wraps auth() (layers added later
    // are outermost in axum, so this runs first and may install a
    // pre-authenticated Principal). The login/callback/logout
    // routes are merged AFTER the layer stack so they bypass both
    // auth() and the OIDC middleware itself — they're the
    // credential-acquisition flow.
    #[cfg(feature = "oidc-admin")]
    let admin_inner = admin_inner
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            oidc::middleware::oidc_middleware,
        ))
        .merge(Router::new().nest("/oidc", oidc::routes::router()));

    let mut router = Router::new()
        .nest(PATH_PREFIX, admin_inner)
        // These routes use API key authentication instead of Admin key authentication.
        .nest(
            "/playground",
            Router::new().route("/chat/completions", post(playground::chat_completions)),
        )
        // SCIM v2 stubs. Behind the same admin auth — an IdP must
        // present an admin key to provision users / groups.
        .nest(
            "/scim/v2",
            Router::new()
                .route("/Users", get(scim::list_users).post(scim::create_user))
                .route(
                    "/Users/{id}",
                    get(scim::get_user).delete(scim::delete_user),
                )
                .route(
                    "/Groups",
                    get(scim::list_groups).post(scim::create_group),
                )
                .route(
                    "/Groups/{id}",
                    get(scim::get_group).delete(scim::delete_group),
                )
                .layer(axum::middleware::from_fn_with_state(state.clone(), auth)),
        )
        .route("/ui", get(|| async { Redirect::to("/ui/") }))
        .route("/ui/", get(llmrails_admin_ui::handler))
        .route("/ui/{*path}", get(llmrails_admin_ui::handler))
        .merge(Scalar::with_url("/openapi", ApiDoc::openapi()));

    let cors = &state.config.server.admin.cors;
    if cors.enabled {
        router = router.layer(cors.to_cors_layer()?)
    };

    Ok(router.with_state(state))
}

async fn auth(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, Response> {
    let api_key: String = {
        match req.headers().get(http::header::AUTHORIZATION) {
            Some(value) => {
                let header = value.to_str().unwrap_or("");
                let (prefix, rest) = header.split_at(7.min(header.len()));
                if prefix.eq_ignore_ascii_case("bearer ") {
                    rest.to_string()
                } else {
                    header.to_string()
                }
            }
            None => match req.headers().get("x-api-key") {
                Some(value) => value.to_str().unwrap_or("").to_string(),
                None => return Err(AuthError::MissingKey.into_response()),
            },
        }
    };

    // If a front-end middleware (e.g. OIDC session) has already
    // installed a `Principal`, honour it and skip the static-key
    // path. The OIDC middleware is responsible for rejecting
    // invalid sessions before this layer runs; we only get here
    // when an authenticated identity is ready.
    let principal = if let Some(existing) = req.extensions().get::<principal::Principal>().cloned() {
        existing
    } else {
        let admin_keys = &state.config.deployment.admin.admin_key;
        if admin_keys.is_empty() {
            return Err(AuthError::MissingKey.into_response());
        }
        let Some(matched) = admin_keys.iter().find(|item| item.key == api_key) else {
            return Err(AuthError::InvalidKey.into_response());
        };
        let p = principal::Principal::from_static_admin_key(
            short_id(&api_key),
            matched.access_profile.clone(),
        );
        req.extensions_mut().insert(p.clone());
        p
    };

    // Enforce the configured access profile (if any) BEFORE the
    // request reaches the handler. Unauthorised actions return 403
    // with a profile-violation body — never reveal whether the
    // resource exists.
    if let Some(profile_name) = principal.access_profile_name.as_deref()
        && let Some((resource, action)) = describe_request(req.method(), req.uri().path())
    {
        let allowed = state
            .resources
            .access_profiles
            .get_by_name(profile_name)
            .is_some_and(|p| p.allows(resource, action));
        if !allowed {
            return Err((
                http::StatusCode::FORBIDDEN,
                axum::Json(serde_json::json!({
                    "error_msg": format!(
                        "access profile '{profile_name}' does not permit {action:?} on {resource:?}",
                    )
                })),
            )
                .into_response());
        }
    }

    // Stash an audit-friendly short subject so the audit middleware
    // can record the actor without re-parsing the auth header. For
    // a static-key principal this is the key fingerprint; for an
    // OIDC user it's the user resource id or sub claim.
    req.extensions_mut()
        .insert(AdminActor(principal.subject.clone()));
    Ok(next.run(req).await)
}

/// Map (HTTP method, path) → (Resource, Action) for policy
/// evaluation. Returns `None` for paths that don't correspond to a
/// known governance resource — the handler will 404 anyway and the
/// access profile shouldn't block discovery.
fn describe_request(
    method: &http::Method,
    path: &str,
) -> Option<(crate::config::entities::PermissionResource, crate::config::entities::PermissionAction)> {
    use crate::config::entities::{PermissionAction, PermissionResource};
    let action = match method.as_str() {
        "GET" | "HEAD" => PermissionAction::Read,
        "POST" | "PUT" | "PATCH" => PermissionAction::Write,
        "DELETE" => PermissionAction::Delete,
        _ => return None,
    };
    let tail = path.strip_prefix(PATH_PREFIX).unwrap_or(path).trim_start_matches('/');
    let head = tail.split('/').next()?;
    let resource = match head {
        "apikeys" => PermissionResource::Apikey,
        "models" => PermissionResource::Model,
        "providers" => PermissionResource::Provider,
        "routes" => PermissionResource::Route,
        "budgets" => PermissionResource::Budget,
        "spend" => PermissionResource::Spend,
        "logs" => PermissionResource::Logs,
        "cache" => PermissionResource::Cache,
        "users" => PermissionResource::User,
        "teams" => PermissionResource::Team,
        "customers" => PermissionResource::Customer,
        "business_units" => PermissionResource::BusinessUnit,
        "access_profiles" => PermissionResource::AccessProfile,
        "audit" => PermissionResource::AuditLog,
        "plugins" => PermissionResource::Plugin,
        "prompts" => PermissionResource::Prompt,
        "pricing" => PermissionResource::Pricing,
        "mcp" => PermissionResource::Mcp,
        _ => return None,
    };
    Some((resource, action))
}

#[derive(Clone)]
struct AdminActor(String);

fn short_id(api_key: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(api_key.as_bytes());
    // First 8 hex chars are plenty for human-distinguishing keys.
    digest
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

/// Middleware that captures audit records for writes that change
/// state. Reads (GET) are skipped. The middleware runs after the
/// handler so it sees the final status code.
async fn audit_writes(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let actor = req
        .extensions()
        .get::<AdminActor>()
        .map(|a| a.0.clone())
        .unwrap_or_else(|| "anonymous".to_string());

    let response = next.run(req).await;

    let action = match method.as_str() {
        "POST" => Some(crate::audit::AuditAction::Create),
        "PUT" | "PATCH" => Some(crate::audit::AuditAction::Update),
        "DELETE" => Some(crate::audit::AuditAction::Delete),
        _ => None,
    };
    if let Some(action) = action {
        let path = uri.path().to_string();
        let (resource, resource_id) = parse_resource(&path);
        let status = response.status().as_u16();
        state
            .audit()
            .record(crate::audit::AuditRecord {
                ts: std::time::SystemTime::now(),
                actor: actor.clone(),
                action,
                resource: resource.clone(),
                resource_id: resource_id.clone(),
                path: path.clone(),
                status,
            })
            .await;
        if let Some(dispatch) = state.webhooks() {
            dispatch.emit(
                crate::config::entities::webhooks::events::AUDIT_WRITE,
                &serde_json::json!({
                    "actor": actor,
                    "action": format!("{:?}", action).to_lowercase(),
                    "resource": resource,
                    "resource_id": resource_id,
                    "path": path,
                    "status": status,
                }),
            );
        }
    }
    response
}

fn parse_resource(path: &str) -> (String, Option<String>) {
    // Strip the admin prefix.
    let tail = path.strip_prefix(PATH_PREFIX).unwrap_or(path);
    let tail = tail.trim_start_matches('/');
    let mut parts = tail.splitn(3, '/');
    let resource = parts.next().unwrap_or("").to_string();
    let id = parts.next().map(|s| s.to_string());
    (resource, id)
}
