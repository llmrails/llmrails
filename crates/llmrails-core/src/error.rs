//! Gateway error types.
//!
//! `GatewayError` is the unified error type for the gateway SDK layer
//! (Layer 1-3). It covers validation errors, format bridging errors,
//! provider HTTP errors, and stream errors. Each variant carries enough
//! context for the proxy layer to produce an appropriate HTTP response.

use std::time::Duration;

use http::StatusCode;
use serde_json::Value;

/// Unified error type for the gateway SDK.
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    // ── Client errors (not retryable) ──
    /// Request validation failed (e.g., missing required field).
    #[error("validation: {0}")]
    Validation(String),

    /// Format bridging failed (e.g., cannot map an Anthropic field to hub format).
    #[error("format bridge: {0}")]
    Bridge(String),

    /// Data transformation failed (e.g., JSON deserialization of provider response).
    #[error("data transform: {0}")]
    Transform(String),

    /// The requested format is not natively supported by the provider.
    #[error("format not natively supported by provider {provider}")]
    NativeNotSupported { provider: String },

    /// The provider does not implement embeddings.
    #[error("embeddings not supported by provider {provider}")]
    EmbeddingsNotSupported { provider: String },

    /// The provider does not implement image generation.
    #[error("image generation not supported by provider {provider}")]
    ImageGenerationNotSupported { provider: String },

    /// The provider does not implement an audio endpoint
    /// (transcription, translation, or speech).
    #[error("audio not supported by provider {provider}")]
    AudioNotSupported { provider: String },

    /// Internal gateway or server-side configuration error.
    #[error("internal: {0}")]
    Internal(String),

    // ── Provider errors (may be retryable) ──
    /// The upstream provider returned an error response.
    #[error("provider {provider} returned {status}: {body}")]
    Provider {
        status: StatusCode,
        body: Value,
        provider: String,
        retryable: bool,
        /// `Retry-After` hint parsed from the upstream response, when
        /// present. Only the RFC 9110 *delta-seconds* form is parsed;
        /// HTTP-date form is ignored (returns `None`). Callers should
        /// clamp this to a sane upper bound — providers occasionally
        /// emit minute-scale values that would block a client request.
        retry_after: Option<Duration>,
    },

    // ── Infrastructure errors (usually retryable) ──
    /// HTTP transport error (connection, timeout, etc.).
    #[error("HTTP: {0}")]
    Http(#[source] reqwest::Error),

    /// Error during stream processing.
    #[error("stream: {0}")]
    Stream(String),
}

impl GatewayError {
    /// Whether this error is safe to retry.
    #[allow(dead_code)]
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Provider { retryable, .. } => *retryable,
            Self::Http(e) => e.is_timeout() || e.is_connect(),
            Self::Stream(_) => true,
            _ => false,
        }
    }

    /// Map to an HTTP status code for proxy-layer responses.
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::Validation(_) | Self::Bridge(_) => StatusCode::BAD_REQUEST,
            Self::Transform(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Provider { status, .. } => *status,
            Self::Http(_) | Self::Stream(_) => StatusCode::BAD_GATEWAY,
            Self::NativeNotSupported { .. }
            | Self::EmbeddingsNotSupported { .. }
            | Self::ImageGenerationNotSupported { .. }
            | Self::AudioNotSupported { .. } => {
                StatusCode::NOT_IMPLEMENTED
            }
        }
    }
}

/// Coarse, stable classification of a request failure. Stays stable so
/// telemetry consumers (dashboards, alert rules) can pattern-match on
/// the value without breaking when new variants land at higher levels.
///
/// New variants are non-breaking additions — consumers SHOULD treat
/// unknown classes as [`ProviderErrorClass::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderErrorClass {
    /// Upstream returned 401 / 403 or otherwise rejected the credential.
    Auth,
    /// Upstream returned 429 or the equivalent rate-limit signal.
    RateLimited,
    /// Upstream returned a 4xx that is not auth or rate-limit and is
    /// not a network problem — typically a request validation issue.
    BadRequest,
    /// Upstream returned 5xx.
    UpstreamServerError,
    /// Connection refused, DNS, TLS, or socket-level failure.
    Network,
    /// Request exceeded the configured timeout.
    Timeout,
    /// SSE / chunked-transfer stream broke mid-response.
    Stream,
    /// Response body failed to deserialize.
    Serialization,
    /// llmrails-side validation or bridging refused the request before any
    /// upstream call was attempted.
    Validation,
    /// Provider declared this endpoint or feature as not supported.
    NotImplemented,
    /// Gateway-internal bug, configuration error, or unreachable path.
    Internal,
    /// Failure that doesn't fit any of the above. Treat as a bug if it
    /// shows up in real telemetry.
    Unknown,
}

impl ProviderErrorClass {
    /// Stable lowercase string for log / metric labels. Never changes
    /// for an existing variant.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::RateLimited => "rate_limited",
            Self::BadRequest => "bad_request",
            Self::UpstreamServerError => "upstream_server_error",
            Self::Network => "network",
            Self::Timeout => "timeout",
            Self::Stream => "stream",
            Self::Serialization => "serialization",
            Self::Validation => "validation",
            Self::NotImplemented => "not_implemented",
            Self::Internal => "internal",
            Self::Unknown => "unknown",
        }
    }
}

impl GatewayError {
    /// Classify this error into a coarse, stable bucket. The variant
    /// covers everything `GatewayError` can carry today; callers that
    /// also need to handle non-gateway errors (e.g. tokio timeouts)
    /// should map those into [`ProviderErrorClass`] at the call site.
    pub fn error_class(&self) -> ProviderErrorClass {
        match self {
            Self::Validation(_) | Self::Bridge(_) => ProviderErrorClass::Validation,
            Self::Transform(_) => ProviderErrorClass::Serialization,
            Self::NativeNotSupported { .. }
            | Self::EmbeddingsNotSupported { .. }
            | Self::ImageGenerationNotSupported { .. }
            | Self::AudioNotSupported { .. } => {
                ProviderErrorClass::NotImplemented
            }
            Self::Internal(_) => ProviderErrorClass::Internal,
            Self::Provider { status, .. } => match status.as_u16() {
                401 | 403 => ProviderErrorClass::Auth,
                429 => ProviderErrorClass::RateLimited,
                400..=499 => ProviderErrorClass::BadRequest,
                500..=599 => ProviderErrorClass::UpstreamServerError,
                _ => ProviderErrorClass::Unknown,
            },
            Self::Http(e) => {
                if e.is_timeout() {
                    ProviderErrorClass::Timeout
                } else if e.is_connect() || e.is_request() {
                    ProviderErrorClass::Network
                } else if e.is_decode() {
                    ProviderErrorClass::Serialization
                } else if e.is_status() {
                    ProviderErrorClass::Unknown
                } else {
                    ProviderErrorClass::Network
                }
            }
            Self::Stream(_) => ProviderErrorClass::Stream,
        }
    }
}

/// Parse the upstream `Retry-After` header into a `Duration`. Only
/// the RFC 9110 *delta-seconds* form (e.g. `Retry-After: 30`) is
/// recognized; HTTP-date form is intentionally not supported — the
/// extra dep cost isn't worth it because every LLM provider we proxy
/// emits delta-seconds today. A value of `0` returns `Some(0s)` so
/// callers can distinguish "told to retry immediately" from "no hint
/// at all" (`None`). Capped at `u32::MAX` seconds.
pub fn parse_retry_after(headers: &http::HeaderMap) -> Option<Duration> {
    let raw = headers.get(http::header::RETRY_AFTER)?;
    let s = raw.to_str().ok()?.trim();
    let secs: u32 = s.parse().ok()?;
    Some(Duration::from_secs(u64::from(secs)))
}

/// Convenience alias for gateway results.
pub type Result<T> = std::result::Result<T, GatewayError>;

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn validation_not_retryable() {
        let e = GatewayError::Validation("missing field".into());
        assert!(!e.is_retryable());
        assert_eq!(e.status_code(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn bridge_not_retryable() {
        let e = GatewayError::Bridge("cannot map field X".into());
        assert!(!e.is_retryable());
        assert_eq!(e.status_code(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn transform_not_retryable() {
        let e = GatewayError::Transform("bad json".into());
        assert!(!e.is_retryable());
        assert_eq!(e.status_code(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn native_not_supported() {
        let e = GatewayError::NativeNotSupported {
            provider: "gemini".into(),
        };
        assert!(!e.is_retryable());
        assert_eq!(e.status_code(), StatusCode::NOT_IMPLEMENTED);
        assert!(e.to_string().contains("gemini"));
    }

    #[test]
    fn embeddings_not_supported() {
        let e = GatewayError::EmbeddingsNotSupported {
            provider: "anthropic".into(),
        };
        assert!(!e.is_retryable());
        assert_eq!(e.status_code(), StatusCode::NOT_IMPLEMENTED);
        assert!(e.to_string().contains("anthropic"));
    }

    #[test]
    fn provider_retryable_when_flagged() {
        let e = GatewayError::Provider {
            status: StatusCode::TOO_MANY_REQUESTS,
            body: json!({"error": "rate limited"}),
            provider: "openai".into(),
            retryable: true,
            retry_after: None,
        };
        assert!(e.is_retryable());
        assert_eq!(e.status_code(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[test]
    fn provider_not_retryable_when_not_flagged() {
        let e = GatewayError::Provider {
            status: StatusCode::BAD_REQUEST,
            body: json!({"error": "bad request"}),
            provider: "anthropic".into(),
            retryable: false,
            retry_after: None,
        };
        assert!(!e.is_retryable());
        assert_eq!(e.status_code(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn stream_error_retryable() {
        let e = GatewayError::Stream("connection reset".into());
        assert!(e.is_retryable());
        assert_eq!(e.status_code(), StatusCode::BAD_GATEWAY);
    }

    #[test]
    fn display_messages() {
        assert_eq!(
            GatewayError::Validation("x".into()).to_string(),
            "validation: x"
        );
        assert_eq!(
            GatewayError::Bridge("y".into()).to_string(),
            "format bridge: y"
        );
        let provider_err = GatewayError::Provider {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            body: json!("err"),
            provider: "openai".into(),
            retryable: false,
            retry_after: None,
        };
        assert!(provider_err.to_string().contains("openai"));
        assert!(provider_err.to_string().contains("500"));
        assert_eq!(
            GatewayError::Internal("boom".into()).to_string(),
            "internal: boom"
        );
    }

    #[test]
    fn internal_error_is_not_retryable_and_maps_to_500() {
        let e = GatewayError::Internal("misconfigured provider registry".into());
        assert!(!e.is_retryable());
        assert_eq!(e.status_code(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn parse_retry_after_delta_seconds() {
        let mut h = http::HeaderMap::new();
        h.insert(http::header::RETRY_AFTER, "30".parse().unwrap());
        assert_eq!(parse_retry_after(&h), Some(Duration::from_secs(30)));
    }

    #[test]
    fn parse_retry_after_zero_means_immediate_retry() {
        let mut h = http::HeaderMap::new();
        h.insert(http::header::RETRY_AFTER, "0".parse().unwrap());
        assert_eq!(parse_retry_after(&h), Some(Duration::ZERO));
    }

    #[test]
    fn parse_retry_after_missing_returns_none() {
        let h = http::HeaderMap::new();
        assert_eq!(parse_retry_after(&h), None);
    }

    #[test]
    fn parse_retry_after_http_date_form_returns_none() {
        // HTTP-date form is intentionally unsupported; should fall
        // back to None rather than panic.
        let mut h = http::HeaderMap::new();
        h.insert(
            http::header::RETRY_AFTER,
            "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap(),
        );
        assert_eq!(parse_retry_after(&h), None);
    }

    #[test]
    fn parse_retry_after_negative_returns_none() {
        let mut h = http::HeaderMap::new();
        h.insert(http::header::RETRY_AFTER, "-5".parse().unwrap());
        assert_eq!(parse_retry_after(&h), None);
    }
}
