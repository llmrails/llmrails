//! Error type for multimodal file resolution.
//!
//! The resolver fronts the gateway's `/v1/files` store plus an
//! external-URL fetcher. Operationally distinct failure modes are
//! kept as separate variants so the handler can map each to its
//! intended HTTP status code instead of collapsing everything into
//! a 500.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum MultimodalError {
    /// Referenced `file:<id>` doesn't exist in the FileStore. Maps to
    /// `404 file_not_found`. Distinct from `Forbidden` so the
    /// handler can answer "no such file" without leaking whether
    /// the id exists under a different api key.
    #[error("multimodal file {0:?} not found")]
    NotFound(String),

    /// Referenced `file:<id>` exists but is owned by a different
    /// api key. Maps to `403 forbidden_file_access`. Doesn't reveal
    /// the owning key — the handler returns the same status as a
    /// not-found would, but we keep the variant separate for
    /// metrics labelling.
    #[error("multimodal file {0:?} belongs to a different api key")]
    Forbidden(String),

    /// Inlining this blob would push the request past
    /// `RouteMultimodal::max_inline_bytes_per_request`. Maps to
    /// `413 multimodal_payload_too_large`. The handler is expected
    /// to surface the configured ceiling in the error body so the
    /// caller can size their next attempt.
    #[error("multimodal payload too large: {actual} + {next} > {ceiling} bytes")]
    TooLarge {
        actual: u64,
        next: u64,
        ceiling: u64,
    },

    /// Resolver was asked to inline an external HTTP(S) URL but
    /// either:
    ///
    /// * the route disallows external URLs
    ///   (`allow_external_urls = false`), OR
    /// * the URL resolves to a denied address (private/loopback
    ///   CIDR, link-local, multicast — SSRF guard).
    ///
    /// Maps to `400 external_url_blocked`. Distinct from a fetch
    /// failure so observability splits "policy denied" from
    /// "tried and failed".
    #[error("external url blocked: {0}")]
    ExternalUrlBlocked(String),

    /// Resolver attempted an external fetch and it failed: timeout,
    /// connection error, non-2xx status, body too large.
    /// Maps to `502 external_url_fetch_failed`. Carries the
    /// upstream-facing reason so logs make the failure debuggable
    /// without exposing internal details to the caller.
    #[error("external url fetch failed: {0}")]
    ExternalFetchFailed(String),

    /// Generic storage failure. Almost always indicates an operator
    /// problem (disk full, S3 outage). Maps to `500 storage_error`.
    #[error("multimodal storage error: {0}")]
    Storage(String),

    /// The url was not a recognised multimodal reference scheme
    /// (`file:`, `data:`, `http:`, `https:`). Caller is misusing the
    /// resolver; maps to a `400 invalid_url_scheme`.
    #[error("unsupported multimodal url scheme: {0}")]
    UnsupportedScheme(String),

    /// The url uses a recognised scheme but the operator disabled
    /// `allow_file_refs` on the route. Maps to `400 file_refs_disabled`.
    #[error("file references disabled on this route")]
    FileRefsDisabled,

    /// Upload to the upstream provider's Files API failed (network,
    /// non-2xx, quota, auth). Maps to `502 files_api_upload_failed` —
    /// the failure is between the gateway and the upstream Files
    /// API, not a caller-input error. Phase 3b's gemini-native
    /// oversized-image fallback is the first call site; other
    /// providers may grow Files APIs later and reuse this variant.
    #[error("files api upload failed: {0}")]
    FilesApiUploadFailed(String),
}

impl MultimodalError {
    /// Stable metric label for the [`crate::utils::metrics`] family.
    /// Keep the cardinality small — these strings are sent directly
    /// as a Prometheus label value, so a runaway variant would blow
    /// up the label set. Adding a new variant should also extend
    /// this match.
    pub fn metric_result(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::Forbidden(_) => "forbidden",
            Self::TooLarge { .. } => "too_large",
            Self::ExternalUrlBlocked(_) => "blocked",
            Self::ExternalFetchFailed(_) => "fetch_failed",
            Self::Storage(_) => "storage_error",
            Self::UnsupportedScheme(_) => "unsupported_scheme",
            Self::FileRefsDisabled => "refs_disabled",
            Self::FilesApiUploadFailed(_) => "files_api_upload_failed",
        }
    }
}
