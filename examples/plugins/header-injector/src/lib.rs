//! Header-injector — llmrails sample plugin.
//!
//! Reads the `x-tenant` header off the request envelope, looks up
//! that tenant in the plugin's `config.tenant_classes` map, and adds
//! an `x-tenant-class` response header carrying the class string.
//! If the tenant header is missing or the tenant isn't in the map the
//! plugin returns `continue` and adds no header.
//!
//! Build:
//!
//! ```sh
//! cargo build --target wasm32-unknown-unknown --release
//! ```
//!
//! Output at `target/wasm32-unknown-unknown/release/header_injector.wasm`.
//!
//! Example plugin entity (`config` shape):
//!
//! ```json
//! { "tenant_classes": { "acme": "enterprise", "globex": "free" } }
//! ```

use serde::Deserialize;

/// We reserve the high end of linear memory for the output buffer so
/// it can never collide with the host's input write at offset 0.
/// The default `cdylib` linear memory has 16 pages (1 MiB); we use
/// the region starting at 512 KiB, well above the 8 KiB input cap.
const OUT_BUF_OFFSET: usize = 512 * 1024;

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
    tenant_classes: serde_json::Map<String, serde_json::Value>,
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

    let tenant = match envelope.headers.get("x-tenant").and_then(|v| v.as_str()) {
        Some(t) => t.to_string(),
        None => return 0, // No tenant header → just continue.
    };
    let class = match envelope
        .config
        .tenant_classes
        .get(&tenant)
        .and_then(|v| v.as_str())
    {
        Some(c) => c.to_string(),
        None => return 0, // Unknown tenant → continue without stamping.
    };

    let decision = serde_json::json!({
        "decision": "mutate",
        "set_headers": [["x-tenant-class", class]]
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
