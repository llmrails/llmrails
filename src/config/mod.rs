pub mod disk_cache;
pub mod entities;
pub mod etcd;
mod types;

use std::sync::Arc;

use anyhow::Result;
pub use types::*;

/// Load configuration file.
///
/// Env-var hooks (additive, applied after file parsing):
/// * `LLMRAILS_ADMIN_KEY` — appended to
///   `deployment.admin.admin_key` as a full-admin key (no access
///   profile). Lets the Helm chart wire admin credentials via a
///   Kubernetes `Secret` without templating the value into a
///   world-readable ConfigMap.
pub fn load(config_file: Option<String>) -> Result<Config, config::ConfigError> {
    let mut builder = config::Config::builder();

    if let Some(ref file) = config_file {
        // If a config file is specified, it must exist
        builder = builder.add_source(config::File::with_name(file).required(true));
    } else {
        // If no config file is specified, use the default "config" file, which is optional
        builder = builder.add_source(config::File::with_name("config").required(false));
    }

    let mut cfg: Config = builder
        .build()?
        // If the file cannot be found, the `Config::default()` will be used.
        .try_deserialize()?;

    if let Ok(env_key) = std::env::var("LLMRAILS_ADMIN_KEY")
        && !env_key.is_empty()
    {
        cfg.deployment.admin.admin_key.push(AdminKey {
            key: env_key,
            access_profile: None,
        });
    }

    Ok(cfg)
}

pub async fn create_provider(config: &Config) -> Result<Arc<dyn ConfigProvider>> {
    Ok(Arc::new(
        etcd::EtcdConfigProvider::new(config.deployment.etcd.clone()).await?,
    ))
}
