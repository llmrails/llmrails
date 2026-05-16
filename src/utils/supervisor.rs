//! Panic supervision helpers for long-running background tasks.
//!
//! By default, a panic inside a `tokio::spawn`ed task disappears
//! silently — the task is unwound, its `JoinHandle` resolves to a
//! `JoinError` no one is awaiting, and the rest of the process keeps
//! running while the *intended* responsibility (probing health, draining
//! the webhook queue, refreshing MCP servers, …) is permanently gone.
//! That is a high-severity reliability bug masked by a green process.
//!
//! Two helpers here:
//!
//! * [`spawn_supervised`] — for tasks whose state can be recreated from
//!   captured `Arc`s. Catches the panic, logs it, and restarts the task
//!   with exponential backoff (capped at 30 s).
//!
//! * [`spawn_panic_logged`] — for tasks whose state cannot be
//!   regenerated (typically because they consume an
//!   [`mpsc::Receiver`](tokio::sync::mpsc::Receiver) or other owned
//!   resource). We can't restart them safely, but we can still surface
//!   the panic at `error!` level + via the
//!   `llmrails_background_task_panics_total` counter so an operator
//!   gets paged instead of silently losing the subsystem.

use std::{future::Future, time::Duration};

use log::{error, info};
use tokio::task::JoinHandle;

use crate::utils::metrics;

const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Spawn a long-running background task that is automatically
/// restarted if it panics. The `factory` closure must produce a fresh
/// future each time the supervisor starts a new attempt — typically by
/// cloning the `Arc<...>` state captured at the call site.
///
/// When the task returns normally, the supervisor terminates — restart
/// is only triggered on panic. Backoff is exponential
/// (1 s, 2 s, 4 s, …) capped at [`MAX_BACKOFF`].
pub fn spawn_supervised<F, Fut>(name: &'static str, factory: F) -> JoinHandle<()>
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let mut attempt: u32 = 0;
        loop {
            let handle = tokio::spawn(factory());
            match handle.await {
                Ok(()) => return,
                Err(e) if e.is_panic() => {
                    attempt = attempt.saturating_add(1);
                    metrics::background_task_panics_total(name).increment(1);
                    error!(
                        "supervised task '{name}' panicked (restart #{attempt}); \
                         payload: {payload}",
                        payload = panic_payload_string(&e),
                    );
                    let backoff =
                        Duration::from_secs(1u64 << (attempt.min(5).saturating_sub(1)));
                    let backoff = backoff.min(MAX_BACKOFF);
                    info!("supervised task '{name}': sleeping {backoff:?} before restart");
                    tokio::time::sleep(backoff).await;
                }
                Err(_) => {
                    // Cancelled (e.g. runtime shutdown); not our problem.
                    return;
                }
            }
        }
    })
}

/// Spawn a long-running background task and log loudly if it panics,
/// but do not restart. Use when the task owns non-cloneable state
/// (e.g. an `mpsc::Receiver`) so restart isn't safe.
pub fn spawn_panic_logged<Fut>(name: &'static str, fut: Fut) -> JoinHandle<()>
where
    Fut: Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let inner = tokio::spawn(fut);
        match inner.await {
            Ok(()) => {}
            Err(e) if e.is_panic() => {
                metrics::background_task_panics_total(name).increment(1);
                error!(
                    "background task '{name}' panicked and will not be restarted; \
                     payload: {payload}",
                    payload = panic_payload_string(&e),
                );
            }
            Err(_) => {}
        }
    })
}

fn panic_payload_string(e: &tokio::task::JoinError) -> String {
    // JoinError::into_panic returns a Box<dyn Any + Send>. Most panics
    // produced via `panic!()` carry a String or &'static str. Best-effort
    // downcast — if neither matches, fall back to the Debug repr.
    //
    // The borrow trick: we can't move out of `&JoinError`, so reach in
    // via the existing public surface (try_into_panic requires owned).
    // We just include the Display, which is "task panicked".
    format!("{e}")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[tokio::test]
    async fn supervised_task_restarts_on_panic() {
        let attempts = Arc::new(AtomicU32::new(0));
        let attempts_clone = attempts.clone();

        let handle = spawn_supervised("test_restart", move || {
            let attempts = attempts_clone.clone();
            async move {
                let n = attempts.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    panic!("boom on attempt {n}");
                }
                // Third attempt returns normally → supervisor exits.
            }
        });

        // The first attempt has backoff 1s; second 2s. We bound the
        // wait so a regression that disables backoff doesn't ship.
        // 5s is generous; the test should complete in ~3s.
        let _ = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("supervisor did not finish in 5s");

        assert_eq!(attempts.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn supervised_task_exits_when_inner_returns_normally() {
        let calls = Arc::new(AtomicU32::new(0));
        let calls_clone = calls.clone();

        let handle = spawn_supervised("test_normal", move || {
            let calls = calls_clone.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
            }
        });

        let _ = tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("supervisor did not exit promptly on normal return");

        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn panic_logged_completes_after_inner_panic() {
        let handle = spawn_panic_logged("test_panic_logged", async {
            panic!("intentional");
        });

        // Should resolve, not hang. If the wrapper itself panicked,
        // tokio would propagate and this would fail.
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("panic_logged did not resolve in 1s")
            .expect("wrapper task itself panicked or was cancelled");
    }
}
