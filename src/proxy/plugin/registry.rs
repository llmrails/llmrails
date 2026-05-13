//! Plugin registry: runs each lifecycle method against every plugin in
//! registration order, with short-circuit semantics on the fallible
//! methods.

use std::sync::Arc;

use llmrails_core::error::ProviderErrorClass;
use http::HeaderMap;

use crate::{
    gateway::types::common::Usage,
    proxy::{
        context::RequestContext,
        plugin::types::{Plugin, PluginRejection},
    },
};

/// Cheaply cloneable handle to the ordered set of registered plugins.
#[derive(Clone)]
pub struct PluginRegistry {
    plugins: Arc<Vec<Arc<dyn Plugin>>>,
}

impl PluginRegistry {
    pub fn new(plugins: Vec<Arc<dyn Plugin>>) -> Self {
        Self {
            plugins: Arc::new(plugins),
        }
    }

    #[allow(dead_code)]
    pub fn plugin_names(&self) -> Vec<&'static str> {
        self.plugins.iter().map(|p| p.name()).collect()
    }

    pub async fn on_request_received(
        &self,
        ctx: &mut RequestContext,
    ) -> Result<(), PluginRejection> {
        for plugin in self.plugins.iter() {
            plugin.on_request_received(ctx).await?;
        }
        Ok(())
    }

    pub async fn on_authorize(
        &self,
        ctx: &mut RequestContext,
        model_name: &str,
    ) -> Result<(), PluginRejection> {
        for plugin in self.plugins.iter() {
            plugin.on_authorize(ctx, model_name).await?;
        }
        Ok(())
    }

    pub async fn pre_upstream(&self, ctx: &mut RequestContext) -> Result<(), PluginRejection> {
        for plugin in self.plugins.iter() {
            plugin.pre_upstream(ctx).await?;
        }
        Ok(())
    }

    pub async fn on_first_token(&self, ctx: &mut RequestContext) {
        for plugin in self.plugins.iter() {
            plugin.on_first_token(ctx).await;
        }
    }

    pub async fn post_upstream(
        &self,
        ctx: &mut RequestContext,
        usage: &Usage,
        streamed: bool,
    ) {
        for plugin in self.plugins.iter() {
            plugin.post_upstream(ctx, usage, streamed).await;
        }
    }

    pub async fn on_error(
        &self,
        ctx: &mut RequestContext,
        class: ProviderErrorClass,
        http_status: Option<u16>,
    ) {
        for plugin in self.plugins.iter() {
            plugin.on_error(ctx, class, http_status).await;
        }
    }

    pub async fn inject_response_headers(
        &self,
        ctx: &mut RequestContext,
        headers: &mut HeaderMap,
    ) {
        for plugin in self.plugins.iter() {
            plugin.inject_response_headers(ctx, headers).await;
        }
    }
}
