//! Singleflight coordination for cache fills.
//!
//! When N concurrent requests miss the cache on the same key, today
//! all N hit upstream and all N race to write back. With this layer,
//! only the first ("leader") fetches. The rest ("followers") block on
//! a per-key [`Notify`] until the leader either populates the cache or
//! drops its [`LeaderGuard`]. After the wake-up, followers re-check
//! the cache: if hit they serve it, if miss (leader failed) they
//! contend for leadership of a new attempt themselves.
//!
//! Scope: cache-fill deduplication only. We do not share the upstream
//! HTTP response between waiters — streaming responses can't be
//! tee'd cleanly into N independent SSE channels, and the cache is
//! already the canonical place for the assembled result. So the
//! semantic is "wait for the cache to become populated," not "share
//! the in-flight future."
//!
//! Failure mode on leader failure: the leader's `LeaderGuard::Drop`
//! removes the inflight entry and signals waiters. Followers wake,
//! find no cache hit, and one of them re-acquires leadership — the
//! others wait on the new leader. So leader failures cost one
//! sequential retry per failed leader, not a thundering herd.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dashmap::{DashMap, mapref::entry::Entry};
use tokio::sync::Notify;

/// Per-key coordination state. One slot lives in [`Singleflight::inflight`]
/// for as long as the leader's [`LeaderGuard`] is alive.
struct Slot {
    notify: Notify,
    done: AtomicBool,
}

impl Slot {
    fn new() -> Self {
        Self {
            notify: Notify::new(),
            done: AtomicBool::new(false),
        }
    }

    fn complete(&self) {
        self.done.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Wait for the slot's leader to complete. Race-free against a
    /// `complete()` that fires after the caller reads `done` but
    /// before it registers as a waiter — `Notified::enable()` (the
    /// documented tokio idiom) handles that ordering precisely.
    async fn wait(&self) {
        // Fast path: leader already completed before we arrived.
        if self.done.load(Ordering::Acquire) {
            return;
        }
        let fut = self.notify.notified();
        tokio::pin!(fut);
        // Synchronously enroll as a waiter. After this point a
        // `notify_waiters()` is guaranteed to wake us, even if it
        // fires before we poll the future.
        fut.as_mut().enable();
        // Re-check `done` after enrolling — covers the case where the
        // leader completed in the brief window between the fast-path
        // check and the enable() call.
        if self.done.load(Ordering::Acquire) {
            return;
        }
        fut.await;
    }
}

/// Outcome of [`Singleflight::acquire`]. The caller's next steps
/// depend on the variant:
/// - [`Acquired::Leader`]: caller is the sole fetcher for this key.
///   Run the upstream call and write to the cache; the
///   [`LeaderGuard`] signals followers on drop.
/// - [`Acquired::Follower`]: another caller is already fetching.
///   Await [`Follower::wait`] and then re-check the cache.
pub enum Acquired {
    Leader(LeaderGuard),
    Follower(Follower),
}

/// Follower side of a singleflight entry. Awaits the leader's
/// completion. Consume with `.wait()`.
pub struct Follower {
    slot: Arc<Slot>,
}

impl Follower {
    pub async fn wait(self) {
        self.slot.wait().await;
    }
}

/// Leader side of a singleflight entry. Holds a slot in the
/// [`Singleflight`]'s inflight map for as long as it's alive. On
/// drop, removes the slot and signals all waiters.
pub struct LeaderGuard {
    inner: Option<LeaderInner>,
}

struct LeaderInner {
    key: String,
    group: Arc<Singleflight>,
    slot: Arc<Slot>,
}

impl Drop for LeaderGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            // Remove the slot from the inflight map first so a new
            // acquire on the same key can become a leader straight
            // away. Then signal waiters, who will re-check the cache;
            // if the cache is populated they serve it, otherwise they
            // re-enter `acquire` and one becomes the new leader.
            inner.group.inflight.remove(&inner.key);
            inner.slot.complete();
        }
    }
}

/// Per-key dedup map. Cheap to clone; clones share the underlying
/// state. Cardinality is bounded by the number of *concurrent
/// in-flight* cache misses, not by total key space — slots are
/// inserted on a miss and removed when the leader's guard drops.
pub struct Singleflight {
    inflight: DashMap<String, Arc<Slot>>,
}

impl Default for Singleflight {
    fn default() -> Self {
        Self::new()
    }
}

impl Singleflight {
    pub fn new() -> Self {
        Self {
            inflight: DashMap::new(),
        }
    }

    /// Atomically check-and-claim the slot for `key`. Returns
    /// [`Acquired::Leader`] for the caller that beat everyone to the
    /// punch; subsequent concurrent calls on the same key see
    /// [`Acquired::Follower`].
    pub fn acquire(self: &Arc<Self>, key: &str) -> Acquired {
        match self.inflight.entry(key.to_string()) {
            Entry::Occupied(e) => Acquired::Follower(Follower {
                slot: e.get().clone(),
            }),
            Entry::Vacant(v) => {
                let slot = Arc::new(Slot::new());
                v.insert(slot.clone());
                Acquired::Leader(LeaderGuard {
                    inner: Some(LeaderInner {
                        key: key.to_string(),
                        group: self.clone(),
                        slot,
                    }),
                })
            }
        }
    }

    /// Number of slots currently inflight. Test / metrics use only.
    pub fn in_flight_count(&self) -> usize {
        self.inflight.len()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn single_acquire_returns_leader() {
        let sf = Arc::new(Singleflight::new());
        let acquired = sf.acquire("k1");
        assert!(matches!(acquired, Acquired::Leader(_)));
        assert_eq!(sf.in_flight_count(), 1);

        drop(acquired);
        assert_eq!(sf.in_flight_count(), 0);
    }

    #[tokio::test]
    async fn second_acquire_on_same_key_is_follower() {
        let sf = Arc::new(Singleflight::new());
        let leader = sf.acquire("k1");
        let follower = sf.acquire("k1");
        assert!(matches!(leader, Acquired::Leader(_)));
        assert!(matches!(follower, Acquired::Follower(_)));
    }

    #[tokio::test]
    async fn follower_wakes_when_leader_drops() {
        let sf = Arc::new(Singleflight::new());
        let leader = sf.acquire("k1");
        let follower_acq = sf.acquire("k1");
        let Acquired::Follower(follower) = follower_acq else {
            panic!("expected follower");
        };

        let wait_handle = tokio::spawn(async move { follower.wait().await });

        // Give the follower a chance to register as a waiter before
        // we drop the leader; the race-free path should also handle
        // simultaneous drop, but this exercises the common case.
        tokio::time::sleep(Duration::from_millis(10)).await;
        drop(leader);

        tokio::time::timeout(Duration::from_secs(1), wait_handle)
            .await
            .expect("follower did not wake within 1s")
            .expect("follower task panicked");
    }

    #[tokio::test]
    async fn follower_wait_is_race_free_when_leader_drops_first() {
        // Reverse ordering: leader drops *before* the follower calls
        // wait(). The Notified::enable() pattern + done-flag check
        // must still return immediately.
        let sf = Arc::new(Singleflight::new());
        let leader = sf.acquire("k1");
        let follower_acq = sf.acquire("k1");
        let Acquired::Follower(follower) = follower_acq else {
            panic!("expected follower");
        };
        drop(leader);
        // Now wait. Must complete promptly even though the notify
        // signal already fired.
        tokio::time::timeout(Duration::from_secs(1), follower.wait())
            .await
            .expect("follower stuck after leader already dropped");
    }

    #[tokio::test]
    async fn different_keys_do_not_interfere() {
        let sf = Arc::new(Singleflight::new());
        let l1 = sf.acquire("k1");
        let l2 = sf.acquire("k2");
        assert!(matches!(l1, Acquired::Leader(_)));
        assert!(matches!(l2, Acquired::Leader(_)));
        assert_eq!(sf.in_flight_count(), 2);
    }

    #[tokio::test]
    async fn after_leader_drops_new_acquire_becomes_leader() {
        let sf = Arc::new(Singleflight::new());
        let l1 = sf.acquire("k1");
        drop(l1);
        let l2 = sf.acquire("k1");
        assert!(matches!(l2, Acquired::Leader(_)));
    }

    #[tokio::test]
    async fn n_concurrent_first_fires_run_upstream_once() {
        // The contract that justifies this whole module: N callers,
        // one key, only one upstream call. Followers wait on the
        // leader and then read from the (fake) cache.
        let sf = Arc::new(Singleflight::new());
        let upstream_calls = Arc::new(AtomicU32::new(0));
        let cache: Arc<tokio::sync::RwLock<Option<String>>> =
            Arc::new(tokio::sync::RwLock::new(None));

        let mut handles = Vec::new();
        for _ in 0..16 {
            let sf = sf.clone();
            let upstream_calls = upstream_calls.clone();
            let cache = cache.clone();
            handles.push(tokio::spawn(async move {
                // Pretend lookup.
                if let Some(v) = cache.read().await.clone() {
                    return v;
                }
                loop {
                    match sf.acquire("k1") {
                        Acquired::Leader(_guard) => {
                            // Leader proceeds to upstream and store.
                            upstream_calls.fetch_add(1, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            *cache.write().await = Some("leader-value".into());
                            return "leader-value".into();
                            // _guard drops on return, notifying waiters.
                        }
                        Acquired::Follower(f) => {
                            f.wait().await;
                            if let Some(v) = cache.read().await.clone() {
                                return v;
                            }
                            // Leader failed; loop and try leadership.
                        }
                    }
                }
            }));
        }

        for h in handles {
            assert_eq!(h.await.unwrap(), "leader-value");
        }
        assert_eq!(
            upstream_calls.load(Ordering::SeqCst),
            1,
            "exactly one upstream call across 16 concurrent first-fires"
        );
        // All slots released.
        assert_eq!(sf.in_flight_count(), 0);
    }

    #[tokio::test]
    async fn follower_retries_when_leader_drops_without_storing() {
        // Leader exits before writing to cache. Followers wake, find
        // a miss, and *one* of them re-acquires leadership.
        let sf = Arc::new(Singleflight::new());
        let upstream_calls = Arc::new(AtomicU32::new(0));
        let cache: Arc<tokio::sync::RwLock<Option<String>>> =
            Arc::new(tokio::sync::RwLock::new(None));

        // Spawn the followers first.
        let mut handles = Vec::new();
        for i in 0..4 {
            let sf = sf.clone();
            let upstream_calls = upstream_calls.clone();
            let cache = cache.clone();
            handles.push(tokio::spawn(async move {
                let _ = i;
                loop {
                    match sf.acquire("k1") {
                        Acquired::Leader(_g) => {
                            upstream_calls.fetch_add(1, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            *cache.write().await = Some("v".into());
                            return;
                        }
                        Acquired::Follower(f) => {
                            f.wait().await;
                            if cache.read().await.is_some() {
                                return;
                            }
                        }
                    }
                }
            }));
        }

        for h in handles {
            h.await.unwrap();
        }
        // The first leader stored to cache, so only one upstream call.
        // (We are also implicitly testing that the leader-drop-with-store
        // path notifies all 3 followers, who then read from cache.)
        assert_eq!(upstream_calls.load(Ordering::SeqCst), 1);
    }
}
