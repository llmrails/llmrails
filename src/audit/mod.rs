//! Audit log for admin-plane writes.
//!
//! Every state-changing admin API call (POST/PUT/DELETE under
//! `/llmrails/admin/*`) appends an [`AuditRecord`] here. Reads (GET
//! requests) are not audited — they're high-volume and don't change
//! state.
//!
//! Storage today is an in-process ring buffer with the same
//! semantics as [`crate::events::RingSink`]. Persistent storage
//! lands the same way: implement [`AuditSink`] for the new backend
//! and swap one line in `lib.rs`.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::SystemTime,
};

use async_trait::async_trait;
use serde::Serialize;
use utoipa::ToSchema;

/// Coarse classification of the action performed. Matches HTTP verb
/// semantics — admin writes only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AuditAction {
    Create,
    Update,
    Delete,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuditRecord {
    /// Wall-clock instant the request was handled.
    #[serde(serialize_with = "serialize_system_time")]
    #[schema(value_type = f64)]
    pub ts: SystemTime,

    /// Admin api-key identifier (or "anonymous" when auth-skip is
    /// configured). We never log the key itself.
    pub actor: String,

    /// HTTP verb.
    pub action: AuditAction,

    /// Resource type — first path segment after the admin prefix
    /// (e.g. "providers", "routes", "budgets").
    pub resource: String,

    /// Resource id, when the path included one. `None` for collection
    /// writes (POST /providers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,

    /// Full path the request hit, after the admin prefix.
    pub path: String,

    /// HTTP status code returned to the caller.
    pub status: u16,
}

fn serialize_system_time<S>(ts: &SystemTime, ser: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let secs = ts
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    ser.serialize_f64(secs)
}

#[async_trait]
pub trait AuditSink: Send + Sync {
    async fn record(&self, entry: AuditRecord);
    async fn snapshot(&self) -> Vec<AuditRecord>;
}

/// In-memory ring buffer audit sink.
#[derive(Debug)]
pub struct AuditRing {
    buf: Mutex<VecDeque<AuditRecord>>,
    cap_source: AuditCapacity,
}

#[derive(Debug, Clone)]
enum AuditCapacity {
    Fixed(usize),
    Dynamic(Arc<crate::config::entities::RuntimeStore>),
}

impl AuditCapacity {
    fn current(&self) -> usize {
        match self {
            Self::Fixed(n) => (*n).max(1),
            Self::Dynamic(rs) => (rs.current().logging.audit_ring_capacity as usize).max(1),
        }
    }
}

impl AuditRing {
    pub fn new(cap: usize) -> Self {
        let cap_source = AuditCapacity::Fixed(cap);
        Self {
            buf: Mutex::new(VecDeque::with_capacity(cap_source.current().min(128))),
            cap_source,
        }
    }

    /// Audit ring whose capacity is re-read from the runtime settings
    /// snapshot on every `record` call. Use this in production so
    /// admins can resize without restart.
    pub fn with_runtime(runtime: Arc<crate::config::entities::RuntimeStore>) -> Self {
        let cap_source = AuditCapacity::Dynamic(runtime);
        Self {
            buf: Mutex::new(VecDeque::with_capacity(cap_source.current().min(128))),
            cap_source,
        }
    }
}

#[async_trait]
impl AuditSink for AuditRing {
    async fn record(&self, entry: AuditRecord) {
        let cap = self.cap_source.current();
        if let Ok(mut buf) = self.buf.lock() {
            while buf.len() >= cap {
                buf.pop_front();
            }
            buf.push_back(entry);
        }
    }

    async fn snapshot(&self) -> Vec<AuditRecord> {
        self.buf
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(actor: &str, action: AuditAction, path: &str, status: u16) -> AuditRecord {
        AuditRecord {
            ts: SystemTime::UNIX_EPOCH,
            actor: actor.into(),
            action,
            resource: "routes".into(),
            resource_id: None,
            path: path.into(),
            status,
        }
    }

    #[tokio::test]
    async fn ring_evicts_oldest() {
        let ring = AuditRing::new(3);
        for i in 0..5 {
            ring.record(rec(
                "admin",
                AuditAction::Create,
                &format!("/routes/r{i}"),
                201,
            ))
            .await;
        }
        let snap = ring.snapshot().await;
        assert_eq!(snap.len(), 3);
        assert_eq!(snap[0].path, "/routes/r2");
        assert_eq!(snap[2].path, "/routes/r4");
    }

    #[tokio::test]
    async fn record_then_snapshot_round_trip() {
        let ring = AuditRing::new(10);
        ring.record(rec("admin", AuditAction::Delete, "/routes/abc", 200))
            .await;
        let snap = ring.snapshot().await;
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].actor, "admin");
        assert_eq!(snap[0].action, AuditAction::Delete);
        assert_eq!(snap[0].path, "/routes/abc");
    }
}
