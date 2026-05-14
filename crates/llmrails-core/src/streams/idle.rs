//! Per-chunk idle deadline for upstream streaming bodies.
//!
//! `reqwest::Client` enforces a single `timeout(...)` on the whole
//! request, so streaming responses — which legitimately stay open for
//! minutes — have to opt out of that ceiling entirely. The other side
//! of that trade-off is no deadline at all: if the upstream stops
//! sending bytes mid-stream (TLS half-open, peer hang, network
//! partition), the gateway holds the connection and the spawned task
//! forever.
//!
//! `idle_timeout_byte_stream` wraps `response.bytes_stream()` and yields
//! a `GatewayError::Stream` if no chunk arrives within `idle_timeout`.
//! Downstream readers already terminate cleanly on a `Stream` error, so
//! this hooks into the existing mid-stream error path that PR-3 just
//! made client-visible.

use std::{pin::Pin, time::Duration};

use bytes::Bytes;
use futures::{Stream, StreamExt};
use tokio::time::timeout;

use crate::error::{GatewayError, Result};

struct IdleGuardState<S> {
    inner: Pin<Box<S>>,
    terminated: bool,
}

/// Wraps an upstream byte stream with a per-chunk idle deadline.
///
/// `reqwest::Error`s from the underlying transport are mapped to
/// `GatewayError::Http`. A poll that exceeds `idle_timeout` without a
/// new chunk arriving terminates the stream with `GatewayError::Stream`.
pub fn idle_timeout_byte_stream<S>(
    stream: S,
    idle_timeout: Duration,
) -> Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send + 'static,
{
    let state = IdleGuardState {
        inner: Box::pin(stream),
        terminated: false,
    };
    let guarded = futures::stream::unfold(state, move |mut state| async move {
        if state.terminated {
            return None;
        }
        match timeout(idle_timeout, state.inner.next()).await {
            Ok(Some(Ok(chunk))) => Some((Ok(chunk), state)),
            Ok(Some(Err(error))) => {
                let err = Err(GatewayError::Http(error));
                state.terminated = true;
                Some((err, state))
            }
            Ok(None) => None,
            Err(_) => {
                let err = Err(GatewayError::Stream(format!(
                    "upstream stream idle for {:?}: no chunk received within deadline",
                    idle_timeout
                )));
                state.terminated = true;
                Some((err, state))
            }
        }
    });
    Box::pin(guarded)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bytes::Bytes;
    use futures::StreamExt;
    use pretty_assertions::assert_eq;

    use super::idle_timeout_byte_stream;
    use crate::error::GatewayError;

    #[tokio::test]
    async fn passes_chunks_through_when_within_deadline() {
        let upstream = futures::stream::iter(vec![
            Ok::<_, reqwest::Error>(Bytes::from("hello")),
            Ok(Bytes::from("world")),
        ]);
        let mut guarded = idle_timeout_byte_stream(upstream, Duration::from_secs(1));
        assert_eq!(guarded.next().await.unwrap().unwrap(), Bytes::from("hello"));
        assert_eq!(guarded.next().await.unwrap().unwrap(), Bytes::from("world"));
        assert!(guarded.next().await.is_none());
    }

    #[tokio::test]
    async fn emits_stream_error_when_idle_exceeds_deadline() {
        // Upstream emits "first" immediately, then stalls past the
        // deadline before its next yield. The guard must surface a
        // Stream error on the stall instead of waiting for "late".
        let upstream = futures::stream::unfold(0u8, |i| async move {
            match i {
                0 => Some((Ok::<Bytes, reqwest::Error>(Bytes::from("first")), 1u8)),
                1 => {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    Some((Ok::<Bytes, reqwest::Error>(Bytes::from("late")), 2u8))
                }
                _ => None,
            }
        });
        let mut guarded = idle_timeout_byte_stream(upstream, Duration::from_millis(20));

        assert_eq!(guarded.next().await.unwrap().unwrap(), Bytes::from("first"));
        let err = guarded.next().await.unwrap().unwrap_err();
        assert!(matches!(err, GatewayError::Stream(_)), "{err:?}");
        assert!(guarded.next().await.is_none());
    }
}
