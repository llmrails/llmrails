//! Maintenance-window — llmrails sample plugin (fail-closed pattern).
//!
//! Rejects requests with HTTP 503 when the gateway's wall-clock time
//! falls inside any operator-defined window. Paths in the
//! `allowlist_paths` set bypass the window check so health probes and
//! the admin surface stay reachable during maintenance.
//!
//! Unlike `tenant-blocklist` and `header-injector` which fail **open**
//! (malformed envelope → continue), this plugin fails **closed**:
//! a malformed envelope rejects with 400 because the alternative is
//! silently serving traffic during a declared outage window.
//!
//! Build:
//!
//! ```sh
//! cargo build --target wasm32-unknown-unknown --release
//! ```
//!
//! Output at `target/wasm32-unknown-unknown/release/maintenance_window.wasm`.
//!
//! Example plugin entity (`config` shape):
//!
//! ```json
//! {
//!   "windows": [
//!     { "start_unix": 1737000000, "end_unix": 1737003600 }
//!   ],
//!   "allowlist_paths": ["/healthz", "/readyz", "/llmrails/admin"],
//!   "reason": "scheduled maintenance — see status.example.com",
//!   "status": 503
//! }
//! ```

use serde::Deserialize;

const OUT_BUF_OFFSET: usize = 512 * 1024;
const DEFAULT_STATUS: u16 = 503;
const DEFAULT_REASON: &str = "service temporarily unavailable";
const REJECT_ON_MALFORMED: &str = "request envelope malformed";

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
    path: String,
    #[serde(default)]
    now_unix: u64,
    #[serde(default)]
    config: PluginConfig,
}

#[derive(Deserialize, Default)]
struct PluginConfig {
    #[serde(default)]
    windows: Vec<Window>,
    #[serde(default)]
    allowlist_paths: Vec<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    status: Option<u16>,
}

#[derive(Deserialize)]
struct Window {
    start_unix: u64,
    end_unix: u64,
}

#[unsafe(no_mangle)]
pub extern "C" fn on_request_received(ptr: i32, len: i32) -> i64 {
    if len <= 0 {
        return reject(400, REJECT_ON_MALFORMED);
    }
    let input = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    let envelope: Envelope = match serde_json::from_slice(input) {
        Ok(e) => e,
        Err(_) => return reject(400, REJECT_ON_MALFORMED),
    };

    if path_is_allowlisted(&envelope.path, &envelope.config.allowlist_paths) {
        return 0;
    }
    if !inside_any_window(envelope.now_unix, &envelope.config.windows) {
        return 0;
    }

    let status = envelope.config.status.unwrap_or(DEFAULT_STATUS);
    let reason = envelope
        .config
        .reason
        .as_deref()
        .unwrap_or(DEFAULT_REASON);
    reject(status, reason)
}

fn path_is_allowlisted(path: &str, allowlist: &[String]) -> bool {
    allowlist.iter().any(|prefix| path.starts_with(prefix))
}

fn inside_any_window(now: u64, windows: &[Window]) -> bool {
    windows
        .iter()
        .any(|w| w.start_unix <= now && now < w.end_unix)
}

fn reject(status: u16, reason: &str) -> i64 {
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
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), OUT_BUF_OFFSET as *mut u8, bytes.len());
    }
    pack(OUT_BUF_OFFSET as u32, bytes.len() as u32)
}
