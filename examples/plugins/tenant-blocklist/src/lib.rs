//! Tenant-blocklist — llmrails sample plugin.
//!
//! Rejects requests whose `x-tenant` header is listed in the plugin's
//! `config.blocklist`. Returns HTTP 403 with a configurable reason.
//! Requests from tenants not on the list, or requests missing the
//! header entirely, continue unchanged.
//!
//! This is the stateless counterpart to a classic rate-limit plugin.
//! Per-request rate-limiting can't live in a plugin's linear memory
//! (the host gives each invocation a fresh `Store`), so for now the
//! plugin can only enforce decisions that derive from the request +
//! config alone. A future host-side counters API will enable real
//! rate limiting.
//!
//! Build:
//!
//! ```sh
//! cargo build --target wasm32-unknown-unknown --release
//! ```
//!
//! Output at `target/wasm32-unknown-unknown/release/tenant_blocklist.wasm`.
//!
//! Example plugin entity (`config` shape):
//!
//! ```json
//! {
//!   "blocklist": ["banned-corp", "test-tenant-shadow"],
//!   "reason": "tenant temporarily suspended",
//!   "status": 403
//! }
//! ```

use serde::Deserialize;

const OUT_BUF_OFFSET: usize = 512 * 1024;
const DEFAULT_STATUS: u16 = 403;
const DEFAULT_REASON: &str = "tenant in blocklist";

#[unsafe(no_mangle)]
pub extern "C" fn alloc(_len: i32) -> i32 {
    0
}

#[inline]
fn pack(ptr: u32, len: u32) -> i64 {
    (((ptr as u64) << 32) | (len as u64)) as i64
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    headers: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    config: PluginConfig,
}

#[derive(Deserialize, Default)]
struct PluginConfig {
    #[serde(default)]
    blocklist: Vec<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    status: Option<u16>,
}

#[unsafe(no_mangle)]
pub extern "C" fn on_request_received(ptr: i32, len: i32) -> i64 {
    if len <= 0 {
        return 0;
    }
    let input = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    let envelope: Envelope = match serde_json::from_slice(input) {
        Ok(e) => e,
        Err(_) => return 0,
    };

    let Some(tenant) = envelope.headers.get("x-tenant").and_then(|v| v.as_str()) else {
        return 0;
    };
    if !envelope
        .config
        .blocklist
        .iter()
        .any(|listed| listed == tenant)
    {
        return 0;
    }
    let status = envelope.config.status.unwrap_or(DEFAULT_STATUS);
    let reason = envelope
        .config
        .reason
        .as_deref()
        .unwrap_or(DEFAULT_REASON)
        .to_string();
    let decision = serde_json::json!({
        "decision": "reject",
        "status": status,
        "reason": reason,
    });
    write_output(decision.to_string().as_bytes())
}

fn write_output(bytes: &[u8]) -> i64 {
    if bytes.is_empty() {
        return 0;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            OUT_BUF_OFFSET as *mut u8,
            bytes.len(),
        );
    }
    pack(OUT_BUF_OFFSET as u32, bytes.len() as u32)
}
