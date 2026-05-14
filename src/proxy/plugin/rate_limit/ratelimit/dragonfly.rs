//! Cluster-shared rate limiter backed by DragonflyDB.
//!
//! DragonflyDB speaks the Redis wire protocol, so the underlying
//! transport reuses the `skp_ratelimit::RedisStorage` driver. The
//! same code path works against a real Redis server if that's what
//! the operator has handy — the env-var URL is just whatever
//! TCP-accessible Dragonfly/Redis the gateway can reach.
//!
//! Why this instead of the in-process `LocalRateLimiter`: the
//! existing `cluster::slice` function divides each rule's quota by
//! the live pod count (`ceil(limit / pods)`) because storage is
//! per-pod. Under skewed traffic — one tenant routed to one pod
//! while peers idle — that pod hits its 1/N slice while the
//! global limit is barely 1/N% used. Moving the counter into a
//! shared store enforces the full limit cluster-wide. Local
//! storage stays available as a fallback for boot or when
//! DragonflyDB is unreachable.
//!
//! Failure mode: a Dragonfly outage today returns
//! `RateLimitError::Internal`, which the plugin layer surfaces as
//! a 5xx. A future improvement is to fall back to the local
//! limiter with a stale-slice estimate; until that lands operators
//! should treat Dragonfly availability the same as etcd
//! availability — required for normal operation.

use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use log::info;
use skp_ratelimit::{
    Algorithm,
    algorithm::FixedWindow,
    storage::{RedisConfig, RedisStorage},
};

use super::{RateLimitError, RateLimitInfo, RateLimitRule, RateLimiter};

/// Operator-supplied configuration for the Dragonfly-backed limiter.
#[derive(Debug, Clone)]
pub struct DragonflyRateLimiterConfig {
    /// Connection URL — `dragonfly://host:6379` or `redis://host:6379`.
    /// The two schemes are interchangeable; the client speaks RESP
    /// either way.
    pub url: String,
    /// Pool size used by deadpool-redis. Default 16 is enough
    /// headroom for a 10k-rps gateway pod.
    pub pool_size: usize,
    /// Key prefix to namespace this gateway's keys within a shared
    /// Dragonfly instance.
    pub key_prefix: String,
}

impl Default for DragonflyRateLimiterConfig {
    fn default() -> Self {
        Self {
            url: "redis://127.0.0.1:6379".to_string(),
            pool_size: 16,
            key_prefix: "llmrails:rl:".to_string(),
        }
    }
}

impl DragonflyRateLimiterConfig {
    /// Build from env vars. Returns `None` if no URL is set,
    /// signalling that the operator hasn't opted in.
    pub fn from_env() -> Option<Self> {
        let url = std::env::var("LLMRAILS_DRAGONFLY_URL")
            .ok()
            .or_else(|| std::env::var("LLMRAILS_REDIS_URL").ok())?;
        let mut cfg = Self {
            url: normalise_url(&url),
            ..Self::default()
        };
        if let Ok(s) = std::env::var("LLMRAILS_DRAGONFLY_POOL_SIZE")
            && let Ok(n) = s.parse::<usize>()
        {
            cfg.pool_size = n.max(1);
        }
        if let Ok(s) = std::env::var("LLMRAILS_DRAGONFLY_KEY_PREFIX") {
            cfg.key_prefix = s;
        }
        Some(cfg)
    }
}

/// `dragonfly://` URLs aren't recognised by the `redis` crate; the
/// wire protocol is identical to Redis though, so rewrite the
/// scheme transparently.
fn normalise_url(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("dragonfly://") {
        format!("redis://{rest}")
    } else if let Some(rest) = url.strip_prefix("dragonflys://") {
        format!("rediss://{rest}")
    } else {
        url.to_string()
    }
}

pub struct DragonflyRateLimiter {
    storage: Arc<RedisStorage>,
    algo: FixedWindow,
}

impl DragonflyRateLimiter {
    /// Connect to DragonflyDB / Redis and verify the link with a PING.
    pub async fn connect(config: DragonflyRateLimiterConfig) -> Result<Self> {
        let storage_cfg = RedisConfig::new(&config.url)
            .with_pool_size(config.pool_size)
            .with_prefix(&config.key_prefix);
        let storage = RedisStorage::new(storage_cfg)
            .await
            .context("connect to DragonflyDB/Redis for rate limiter")?;

        info!(
            "DragonflyDB rate limiter online: pool_size={}, key_prefix={:?}",
            config.pool_size, config.key_prefix
        );

        Ok(Self {
            storage: Arc::new(storage),
            algo: FixedWindow::new(),
        })
    }
}

#[async_trait]
impl RateLimiter for DragonflyRateLimiter {
    async fn incoming(
        &self,
        key: &str,
        rule: RateLimitRule,
        cost: u64,
        commit: bool,
    ) -> Result<RateLimitInfo, RateLimitError> {
        let limit = rule.limit;
        let quota = rule.into();
        let res = if commit {
            self.algo
                .check_and_record(&*self.storage, key, &quota, cost)
                .await
        } else {
            self.algo.check(&*self.storage, key, &quota).await
        };

        match res {
            Ok(decision) => {
                let info = decision.info();
                if decision.is_allowed() {
                    Ok(RateLimitInfo {
                        limit,
                        remaining: info.remaining,
                        reset_at: info.reset_at,
                        window_start: info.window_start,
                        retry_after: None,
                    })
                } else {
                    Err(RateLimitError::Exceeded(RateLimitInfo {
                        limit,
                        remaining: 0,
                        reset_at: info.reset_at,
                        window_start: info.window_start,
                        retry_after: info.retry_after,
                    }))
                }
            }
            Err(err) => Err(RateLimitError::Internal(format!("{err}"))),
        }
    }

    fn is_distributed(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalise_url_rewrites_dragonfly_scheme() {
        assert_eq!(
            normalise_url("dragonfly://host:6379/0"),
            "redis://host:6379/0"
        );
        assert_eq!(
            normalise_url("dragonflys://host:6379/0"),
            "rediss://host:6379/0"
        );
    }

    #[test]
    fn normalise_url_passes_through_redis_scheme() {
        assert_eq!(normalise_url("redis://host:6379"), "redis://host:6379");
        assert_eq!(normalise_url("rediss://host:6379"), "rediss://host:6379");
    }

    #[test]
    fn from_env_returns_none_when_url_unset() {
        let saved_df = std::env::var("LLMRAILS_DRAGONFLY_URL").ok();
        let saved_redis = std::env::var("LLMRAILS_REDIS_URL").ok();
        // SAFETY: tests in this file run serially; we restore at the end.
        unsafe {
            std::env::remove_var("LLMRAILS_DRAGONFLY_URL");
            std::env::remove_var("LLMRAILS_REDIS_URL");
        }
        assert!(DragonflyRateLimiterConfig::from_env().is_none());
        unsafe {
            if let Some(s) = saved_df {
                std::env::set_var("LLMRAILS_DRAGONFLY_URL", s);
            }
            if let Some(s) = saved_redis {
                std::env::set_var("LLMRAILS_REDIS_URL", s);
            }
        }
    }

    #[test]
    fn default_key_prefix_namespaces_keys() {
        let cfg = DragonflyRateLimiterConfig::default();
        assert!(cfg.key_prefix.starts_with("llmrails"));
    }
}
