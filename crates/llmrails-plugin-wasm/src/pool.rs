//! Per-plugin concurrency cap.
//!
//! A misbehaving (slow) plugin should not be able to occupy every
//! blocking worker. We attach a [`tokio::sync::Semaphore`] sized to
//! `max_concurrency` to each plugin name; the pipeline acquires a
//! permit before spawning the blocking invocation.

use std::{sync::Arc, time::Duration};

use dashmap::DashMap;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub struct PluginPool {
    sems: DashMap<String, Arc<Semaphore>>,
    cap: u32,
}

impl PluginPool {
    pub fn new(cap: u32) -> Self {
        Self {
            sems: DashMap::new(),
            cap,
        }
    }

    /// Get or create the semaphore for `name`. Idempotent.
    pub fn ensure(&self, name: &str) -> Arc<Semaphore> {
        if let Some(s) = self.sems.get(name) {
            return Arc::clone(&s);
        }
        self.sems
            .entry(name.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(self.cap as usize)))
            .clone()
    }

    pub fn remove(&self, name: &str) {
        self.sems.remove(name);
    }

    /// Try fast-path acquire; on contention wait up to `timeout`.
    /// Returns `Err(())` to signal `Saturated` so the caller can map
    /// it onto its outcome / fail-policy.
    pub async fn acquire(
        &self,
        name: &str,
        timeout: Duration,
    ) -> Result<OwnedSemaphorePermit, ()> {
        let sem = self.ensure(name);
        if let Ok(permit) = sem.clone().try_acquire_owned() {
            return Ok(permit);
        }
        match tokio::time::timeout(timeout, sem.acquire_owned()).await {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(_closed)) => Err(()),
            Err(_elapsed) => Err(()),
        }
    }

    /// Inspection-only — used by tests today, will be surfaced via
    /// the admin events drawer in P3.
    #[allow(dead_code)]
    pub fn available_permits(&self, name: &str) -> Option<usize> {
        self.sems.get(name).map(|s| s.available_permits())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn fast_path_when_uncontended() {
        let pool = PluginPool::new(4);
        let p = pool.acquire("a", Duration::from_millis(1)).await.unwrap();
        assert_eq!(pool.available_permits("a"), Some(3));
        drop(p);
        assert_eq!(pool.available_permits("a"), Some(4));
    }

    #[tokio::test]
    async fn saturated_returns_err_within_timeout() {
        let pool = PluginPool::new(1);
        let _hold = pool.acquire("a", Duration::from_millis(1)).await.unwrap();
        let t = Instant::now();
        let r = pool.acquire("a", Duration::from_millis(20)).await;
        assert!(r.is_err());
        let elapsed = t.elapsed();
        assert!(
            elapsed >= Duration::from_millis(15),
            "expected to wait ~20ms, waited {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(200),
            "wait should be bounded by the timeout, got {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn separate_plugins_have_separate_quotas() {
        let pool = PluginPool::new(1);
        let _a = pool.acquire("a", Duration::from_millis(1)).await.unwrap();
        let b = pool.acquire("b", Duration::from_millis(1)).await;
        assert!(b.is_ok());
    }

    #[tokio::test]
    async fn remove_drops_the_semaphore() {
        let pool = PluginPool::new(4);
        let _ = pool.acquire("a", Duration::from_millis(1)).await.unwrap();
        pool.remove("a");
        assert_eq!(pool.available_permits("a"), None);
    }
}
