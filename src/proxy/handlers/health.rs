//! Kubernetes-style liveness / readiness probe endpoints.
//!
//! `/healthz` — liveness. Returns `200 OK` whenever the HTTP handler
//! can run. Used by kubelet to decide whether the pod is functioning;
//! a non-200 (or no response) here triggers a restart. We never
//! return a non-200 deliberately — if the process is healthy enough
//! to handle this route, it should not be restarted.
//!
//! `/readyz` — readiness. Returns `200 OK` only when the gateway is
//! ready to accept request traffic. Currently the only gate is the
//! config provider's degraded-mode flag: when etcd was unreachable at
//! boot and we're serving config from a disk snapshot, the gateway
//! still answers liveness probes (process is fine) but reports
//! "not ready" so the kube-Service load balancer routes traffic to
//! peers that *do* have a live control plane connection. As soon as
//! etcd comes back (or the operator restarts), readiness flips green.
//!
//! Both routes deliberately bypass the auth and trace middleware so
//! they don't require credentials, don't generate span noise at probe
//! cadence, and don't deadlock during startup when auth state may not
//! yet be loaded.

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json},
};
use serde::Serialize;

use crate::proxy::AppState;

#[derive(Serialize)]
struct HealthBody {
    status: &'static str,
}

#[derive(Serialize)]
struct ReadyBody {
    status: &'static str,
    /// `true` when the control plane (config provider) is degraded —
    /// boot-loaded from disk snapshot because etcd was unreachable.
    /// Mirrors `/admin/observability/summary.control_plane.degraded`.
    control_plane_degraded: bool,
    /// Age of the disk snapshot in seconds when serving in degraded
    /// mode; absent in live-mode or when the disk cache isn't
    /// configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot_age_secs: Option<u64>,
}

pub async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, Json(HealthBody { status: "ok" }))
}

pub async fn readyz(State(state): State<AppState>) -> impl IntoResponse {
    let provider = state.config_provider();
    let degraded = provider.is_degraded();
    let body = ReadyBody {
        status: if degraded { "degraded" } else { "ready" },
        control_plane_degraded: degraded,
        snapshot_age_secs: provider.snapshot_age_secs(),
    };
    // 200 = ready, 503 = not ready. Operators who explicitly want
    // degraded-mode pods to still receive traffic (single-replica
    // failover) can run with the LLMRAILS_READYZ_ACCEPT_DEGRADED env
    // var honoured — left as a follow-up if/when a customer asks.
    let status = if degraded {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };
    (status, Json(body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn healthz_returns_200_always() {
        let resp = healthz().await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 1024).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["status"], "ok");
    }
}
