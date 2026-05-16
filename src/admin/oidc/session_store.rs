//! Server-side state backing the OIDC silent-renewal flow.
//!
//! The session cookie alone can't drive a renewal — it would have to
//! carry the IdP refresh token, which is sensitive enough that an
//! attacker who exfiltrates the cookie should not also get a
//! perpetual identity. So we keep the refresh token off the wire and
//! on the gateway, indexed by a random `session_id` that DOES live
//! in the cookie. The cookie alone is just a handle; without the
//! server-side row it can't be renewed.
//!
//! Today this is an in-process [`DashMap`]; a single-pod gateway is
//! fine. Multi-pod deployments behind a sticky-session load balancer
//! also work without coordination. Cross-pod renewal (a request that
//! lands on a pod which didn't issue the cookie) is out of scope —
//! sticky sessions are the established admin-UI pattern.
//!
//! Eviction: on logout the entry is dropped explicitly. There is no
//! background reaper for entries whose cookie hard-expired without a
//! logout — the map only grows by `login → callback` flows, so over
//! a long uptime it accumulates ~ one entry per session. A future
//! follow-up can add periodic GC keyed on `cookie_hard_expires_at`.

use std::sync::Arc;

use dashmap::DashMap;

/// Per-session refresh state. Created at `/callback`, looked up by
/// the middleware on every admin request, dropped at `/logout`.
///
/// `refresh_token` is the bearer the IdP issued alongside the
/// access token. `access_token_exp_unix` is the IdP-reported access
/// token expiry — the renewal middleware fires when it falls inside
/// the renewal window. `last_refresh_unix` debounces concurrent
/// renewal attempts (rapid requests during the renewal window).
#[derive(Debug, Clone)]
#[allow(dead_code)] // `sub`/`user_id` are stored for future audit hooks
pub struct OidcServerSession {
    pub sub: String,
    pub user_id: String,
    pub refresh_token: String,
    pub access_token_exp_unix: i64,
    pub last_refresh_unix: i64,
}

/// Cheap-to-clone handle to the per-session refresh state. Cloning
/// shares the underlying map.
#[derive(Clone, Default)]
pub struct OidcSessionStore {
    inner: Arc<DashMap<String, OidcServerSession>>,
}

impl OidcSessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert / replace the state for `session_id`.
    pub fn insert(&self, session_id: String, state: OidcServerSession) {
        self.inner.insert(session_id, state);
    }

    /// Snapshot the state for `session_id`, if any. We snapshot
    /// (`.clone()`) rather than handing out a `Ref` so callers can
    /// drop the map lock before awaiting on the IdP refresh call.
    pub fn get(&self, session_id: &str) -> Option<OidcServerSession> {
        self.inner.get(session_id).map(|r| r.clone())
    }

    /// Atomically update the state for `session_id`. The closure
    /// runs while the per-entry write lock is held; nothing in the
    /// renewal path holds the map lock across an `.await`.
    pub fn mutate<F>(&self, session_id: &str, f: F)
    where
        F: FnOnce(&mut OidcServerSession),
    {
        if let Some(mut entry) = self.inner.get_mut(session_id) {
            f(entry.value_mut());
        }
    }

    /// Drop the state for `session_id`. Idempotent — logout that
    /// races with an already-evicted entry doesn't error.
    pub fn remove(&self, session_id: &str) -> Option<OidcServerSession> {
        self.inner.remove(session_id).map(|(_, v)| v)
    }

    /// Current entry count. Test / metrics use only.
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(refresh: &str) -> OidcServerSession {
        OidcServerSession {
            sub: "sub-abc".into(),
            user_id: "u_42".into(),
            refresh_token: refresh.into(),
            access_token_exp_unix: 1_700_000_000,
            last_refresh_unix: 0,
        }
    }

    #[test]
    fn insert_then_get_round_trips() {
        let store = OidcSessionStore::new();
        store.insert("sid-1".into(), state("rt-1"));
        let got = store.get("sid-1").expect("entry present");
        assert_eq!(got.refresh_token, "rt-1");
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn get_returns_clone_so_lock_is_released() {
        // Critical invariant: the renewal path snapshots the entry
        // then awaits on the IdP. Holding a DashMap lock across the
        // await would deadlock if a concurrent request to the same
        // session arrived. Verify `get` returns an owned value, not
        // a borrowed Ref.
        let store = OidcSessionStore::new();
        store.insert("sid-1".into(), state("rt"));
        let snap = store.get("sid-1").unwrap();
        // Mutate while holding the snapshot — proves no live borrow.
        store.mutate("sid-1", |s| s.access_token_exp_unix = 9_999);
        // Snapshot still has the original value.
        assert_eq!(snap.access_token_exp_unix, 1_700_000_000);
    }

    #[test]
    fn mutate_updates_only_the_named_entry() {
        let store = OidcSessionStore::new();
        store.insert("a".into(), state("rt-a"));
        store.insert("b".into(), state("rt-b"));
        store.mutate("a", |s| s.access_token_exp_unix = 42);
        assert_eq!(store.get("a").unwrap().access_token_exp_unix, 42);
        assert_eq!(
            store.get("b").unwrap().access_token_exp_unix,
            1_700_000_000,
            "b must be untouched",
        );
    }

    #[test]
    fn remove_is_idempotent() {
        let store = OidcSessionStore::new();
        store.insert("sid".into(), state("rt"));
        assert!(store.remove("sid").is_some());
        assert!(store.remove("sid").is_none());
        assert!(store.is_empty());
    }
}
