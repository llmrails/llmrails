//! Outbound webhook dispatcher.
//!
//! Producers anywhere in the codebase call
//! [`WebhookDispatcher::emit`] with an event name + payload; the
//! dispatcher fans out to every subscribed [`Webhook`] in the
//! [`WebhooksStore`] on a background task with bounded retry and
//! HMAC signing.
//!
//! The dispatcher is intentionally fire-and-forget on the producer
//! side. Producers must never block the request path on webhook
//! delivery.
//!
//! [`Webhook`]: crate::config::entities::webhooks::Webhook
//! [`WebhooksStore`]: crate::config::entities::webhooks::WebhooksStore

use std::{sync::Arc, time::Duration};

use log::{error, warn};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::{sync::mpsc, task::JoinHandle};

use crate::config::entities::{ResourceRegistry, RuntimeStore};

const QUEUE_CAPACITY: usize = 1024;
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_MAX_RETRIES: u32 = 3;
const DEFAULT_BACKOFF_MAX_SECS: u32 = 60;

#[derive(Debug, Clone)]
pub struct WebhookEvent {
    pub event: String,
    pub payload: serde_json::Value,
}

/// Producer-side handle. Cheap to clone.
#[derive(Clone)]
pub struct WebhookDispatcher {
    tx: mpsc::Sender<WebhookEvent>,
}

impl WebhookDispatcher {
    /// Spawn the dispatcher task and return the producer handle.
    /// `runtime` is consulted per delivery for retry policy.
    pub fn spawn(
        resources: Arc<ResourceRegistry>,
        runtime: Option<Arc<RuntimeStore>>,
    ) -> (Self, JoinHandle<()>) {
        let (tx, mut rx) = mpsc::channel::<WebhookEvent>(QUEUE_CAPACITY);
        // Panic-logged (not restart-on-panic): the dispatcher owns the
        // mpsc Receiver, which a fresh task can't be handed safely. A
        // panic here would silently drop *every future webhook* so we
        // at minimum want the operator paged via the
        // llmrails_background_task_panics_total{task="webhook_dispatcher"}
        // counter.
        let handle =
            crate::utils::supervisor::spawn_panic_logged("webhook_dispatcher", async move {
                // One reqwest::Client for the whole task lifetime — connection
                // pooling makes repeated calls cheap.
                let client = match reqwest::Client::builder().timeout(DELIVERY_TIMEOUT).build() {
                    Ok(c) => c,
                    Err(err) => {
                        error!("failed to build webhook http client: {err}");
                        return;
                    }
                };
                while let Some(event) = rx.recv().await {
                    let subscribers = resources.webhooks.subscribers_to(&event.event);
                    if subscribers.is_empty() {
                        continue;
                    }
                    for sub in subscribers {
                        let client = client.clone();
                        let event_name = event.event.clone();
                        let payload = event.payload.clone();
                        let runtime = runtime.clone();
                        tokio::spawn(async move {
                            let (max_retries, backoff_max_secs) = match &runtime {
                                Some(rs) => {
                                    let s = rs.current();
                                    (
                                        s.operations.webhook_max_retries,
                                        s.operations.webhook_backoff_max_secs,
                                    )
                                }
                                None => (DEFAULT_MAX_RETRIES, DEFAULT_BACKOFF_MAX_SECS),
                            };
                            deliver(
                                client,
                                &sub,
                                &event_name,
                                &payload,
                                max_retries,
                                backoff_max_secs,
                            )
                            .await;
                        });
                    }
                }
            });
        (Self { tx }, handle)
    }

    /// Fire-and-forget emit. Drops the event when the queue is full
    /// rather than blocking — telemetry must not break the request
    /// path.
    pub fn emit<P: Serialize>(&self, event: &str, payload: &P) {
        let value = match serde_json::to_value(payload) {
            Ok(v) => v,
            Err(err) => {
                warn!("webhook emit: failed to serialize payload for {event}: {err}");
                return;
            }
        };
        let ev = WebhookEvent {
            event: event.to_string(),
            payload: value,
        };
        if let Err(err) = self.tx.try_send(ev) {
            warn!("webhook emit dropped: {err}");
        }
    }
}

async fn deliver(
    client: reqwest::Client,
    sub: &crate::config::entities::ResourceEntry<crate::config::entities::webhooks::Webhook>,
    event_name: &str,
    payload: &serde_json::Value,
    max_retries: u32,
    backoff_max_secs: u32,
) {
    let body = serde_json::json!({
        "event": event_name,
        "ts": current_unix_ts(),
        "data": payload,
    });
    let body_bytes = match serde_json::to_vec(&body) {
        Ok(b) => b,
        Err(err) => {
            error!("webhook deliver: failed to serialize body: {err}");
            return;
        }
    };
    let signature = sub
        .secret
        .as_deref()
        .map(|secret| hmac_sha256_hex(secret.as_bytes(), &body_bytes));

    // max_retries == 0 means we still send once (the initial attempt
    // isn't a "retry"). Cap at u32::MAX equivalent attempts.
    let attempts = max_retries.saturating_add(1).max(1);
    let backoff_max = Duration::from_secs(backoff_max_secs.max(1) as u64);
    for attempt in 0..attempts {
        let mut req = client
            .post(&sub.url)
            .header("content-type", "application/json")
            .header("x-llmrails-event", event_name)
            .header("x-llmrails-webhook", &sub.name)
            .body(body_bytes.clone());
        if let Some(sig) = &signature {
            req = req.header("x-llmrails-signature", format!("sha256={sig}"));
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => return,
            Ok(resp) => {
                warn!(
                    "webhook {} returned {} on attempt {} of {}",
                    sub.name,
                    resp.status(),
                    attempt + 1,
                    attempts
                );
            }
            Err(err) => {
                warn!(
                    "webhook {} send error on attempt {} of {}: {err}",
                    sub.name,
                    attempt + 1,
                    attempts,
                );
            }
        }
        if attempt + 1 == attempts {
            break;
        }
        // Exponential backoff (200ms × 2^attempt) bounded by the
        // operator-configured cap.
        let raw = Duration::from_millis(200u64.saturating_mul(1u64 << attempt.min(20)));
        let delay = raw.min(backoff_max);
        tokio::time::sleep(delay).await;
    }
    error!(
        "webhook {} permanently failed after {} attempts",
        sub.name, attempts
    );
}

fn current_unix_ts() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// HMAC-SHA256, hex-encoded. Inline because we already depend on
/// `sha2` and don't want to pull `hmac` for one helper. RFC 2104
/// keys longer than the block size (64 bytes) are hashed first.
fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        let h = Sha256::digest(key);
        k[..h.len()].copy_from_slice(&h);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0u8; BLOCK];
    let mut opad = [0u8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] = k[i] ^ 0x36;
        opad[i] = k[i] ^ 0x5c;
    }
    let inner = {
        let mut h = Sha256::new();
        h.update(ipad);
        h.update(message);
        h.finalize()
    };
    let outer = {
        let mut h = Sha256::new();
        h.update(opad);
        h.update(inner);
        h.finalize()
    };
    outer.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_known_vector() {
        // RFC 4231 test case 1: key=20×0x0b, data="Hi There"
        // Expected (sha256):
        //   b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7
        let key = [0x0bu8; 20];
        let got = hmac_sha256_hex(&key, b"Hi There");
        assert_eq!(
            got,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn hmac_long_key_hashed_first() {
        // RFC 4231 test case 6: key length > 64 bytes; the function
        // must hash the key first. Use the published key and data.
        let key = vec![0xaau8; 131];
        let data = b"Test Using Larger Than Block-Size Key - Hash Key First";
        let got = hmac_sha256_hex(&key, data);
        assert_eq!(
            got,
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }
}
