//! Wasmtime [`Engine`] init.
//!
//! One engine per pipeline, shared across plugins. The engine carries
//! the `Config` (fuel + epoch interrupts + memory ceiling) and JIT
//! cache; modules compiled by the loader live in the engine and are
//! cheap to instantiate from.
//!
//! A background tokio task increments the engine epoch every `tick`
//! (default 1 ms). Each invocation calls
//! `Store::set_epoch_deadline(timeout_ms_in_ticks)` so a stuck plugin
//! is trapped without polling.

use std::time::Duration;

use anyhow::Result;
use wasmtime::{Config, Engine, OptLevel};

/// Wraps a [`wasmtime::Engine`] and the background task that drives
/// its epoch counter. Dropping the handle aborts the ticker.
pub struct EngineHandle {
    engine: Engine,
    ticker: tokio::task::JoinHandle<()>,
}

impl EngineHandle {
    /// Build an engine with the default 1 ms epoch tick. Must be
    /// called from within a tokio runtime — the ticker is spawned on
    /// the current runtime.
    pub fn new() -> Result<Self> {
        Self::with_tick(Duration::from_millis(1))
    }

    pub fn with_tick(tick: Duration) -> Result<Self> {
        let mut cfg = Config::new();
        cfg.consume_fuel(true)
            .epoch_interruption(true)
            .parallel_compilation(true)
            .cranelift_opt_level(OptLevel::Speed)
            .max_wasm_stack(512 * 1024);
        // wasmtime 43 stopped re-exporting anyhow's `Error`; its own
        // `wasmtime::Error` doesn't satisfy `anyhow::Context` directly.
        // Map → anyhow first, then add the context note.
        let engine = Engine::new(&cfg)
            .map_err(|e| anyhow::anyhow!("create wasmtime engine: {e}"))?;
        let ticker_engine = engine.clone();
        let ticker = tokio::spawn(async move {
            let mut iv = tokio::time::interval(tick);
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            iv.tick().await;
            loop {
                iv.tick().await;
                ticker_engine.increment_epoch();
            }
        });
        Ok(Self { engine, ticker })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.ticker.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn engine_builds() {
        let h = EngineHandle::new().unwrap();
        assert!(std::ptr::eq(h.engine(), h.engine()));
    }

    #[tokio::test]
    async fn epoch_advances() {
        let h = EngineHandle::with_tick(Duration::from_millis(1)).unwrap();
        // The wasmtime Engine doesn't expose the current epoch via the
        // public API; we just confirm we get past the first tick
        // without panicking and that drop cleans up.
        tokio::time::sleep(Duration::from_millis(5)).await;
        drop(h);
    }
}
