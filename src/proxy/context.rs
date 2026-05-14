//! Per-request mutable context shared across the plugin pipeline.
//!
//! Built once per request from the auth middleware, threaded through
//! every [`Plugin`] lifecycle method, and used by handlers when they
//! need to read state populated by an earlier plugin (e.g. the resolved
//! [`Model`]).
//!
//! The context wraps an `http::Extensions` map behind an `RwLock` so
//! plugins can both read and mutate without taking ownership; reads
//! greatly outnumber writes in the hot path.
//!
//! [`Plugin`]: crate::proxy::plugin::Plugin
//! [`Model`]: crate::config::entities::Model

use std::sync::Arc;

use axum::extract::FromRequestParts;
use http::request::Parts;
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::{
    config::entities::{ApiKey, ResourceEntry},
    proxy::AppState,
};

struct RequestContextInner {
    app_state: AppState,
    extensions: RwLock<http::Extensions>,
}

/// Cheaply cloneable handle to the per-request context. Clones share
/// the same underlying extension map.
#[derive(Clone)]
pub struct RequestContext {
    inner: Arc<RequestContextInner>,
}

impl FromRequestParts<AppState> for RequestContext {
    type Rejection = ();

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let mut ctx = http::Extensions::new();
        ctx.insert(parts.extensions.remove::<ResourceEntry<ApiKey>>().expect(
            "Authentication middleware should have inserted ApiKey into request extensions",
        ));
        // Lightweight HTTP method + path snapshot. Always present so
        // every plugin in the chain (most notably the RBAC plugin) can
        // map the request to a governance `(Resource, Action)` without
        // re-plumbing the extractor signature.
        ctx.insert(crate::proxy::plugin::ProxyRequestRoute {
            method: parts.method.clone(),
            path: parts.uri.path().to_string(),
        });
        // Capture request meta for user-authored WASM plugins. Only
        // happens when the gateway is built with `wasm-plugins`; an
        // operator who runs without the feature pays nothing for the
        // headers clone.
        #[cfg(feature = "wasm-plugins")]
        ctx.insert(crate::proxy::plugin::ProxyRequestMeta {
            method: parts.method.clone(),
            path: parts.uri.path().to_string(),
            headers: parts.headers.clone(),
        });
        Ok(Self {
            inner: Arc::new(RequestContextInner {
                app_state: state.clone(),
                extensions: RwLock::new(ctx),
            }),
        })
    }
}

impl RequestContext {
    pub fn app_state(&self) -> &AppState {
        &self.inner.app_state
    }

    pub async fn extensions(&self) -> RwLockReadGuard<'_, http::Extensions> {
        self.inner.extensions.read().await
    }

    pub async fn extensions_mut(&self) -> RwLockWriteGuard<'_, http::Extensions> {
        self.inner.extensions.write().await
    }
}
