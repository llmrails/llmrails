//! Host-side ABI codec for the plugin contract.
//!
//! Plugins return a single `i64` from each hook entry point. The high
//! 32 bits are the linear-memory pointer to a UTF-8 JSON output buffer
//! and the low 32 bits are its byte length. WASM32 pointers are 32
//! bits, so the encoding is lossless.

use anyhow::{Result, anyhow, bail};
use wasmtime::{AsContext, AsContextMut, Memory};

/// Name of the required linear memory export.
pub const EXPORT_MEMORY: &str = "memory";
/// Name of the required `alloc` export. Signature: `fn(len: i32) -> i32`.
pub const EXPORT_ALLOC: &str = "alloc";
/// Name of the optional `dealloc` export (`fn(ptr: i32, len: i32)`).
/// Plugins may export this to drop their previous output buffer; the
/// host calls it before re-entering when present.
#[allow(dead_code)]
pub const EXPORT_DEALLOC: &str = "dealloc";

/// Pack a `(ptr, len)` pair into the host return value layout.
/// Only used by tests + the future PluginPipeline::test_invoke entry
/// (P3.6); kept here as the symmetric counterpart to [`unpack`].
#[allow(dead_code)]
#[inline]
pub fn pack(ptr: u32, len: u32) -> i64 {
    (((ptr as u64) << 32) | (len as u64)) as i64
}

/// Unpack a host return value into `(ptr, len)`.
#[inline]
pub fn unpack(value: i64) -> (u32, u32) {
    let v = value as u64;
    ((v >> 32) as u32, v as u32)
}

/// Write `bytes` into the guest's linear memory at `ptr`. Returns an
/// error if the write would overflow the guest's memory.
pub fn write_into<T>(
    store: &mut impl AsContextMut<Data = T>,
    memory: &Memory,
    ptr: u32,
    bytes: &[u8],
) -> Result<()> {
    memory
        .write(store, ptr as usize, bytes)
        .map_err(|e| anyhow!("write into guest memory: {e}"))
}

/// Read `len` bytes from the guest's linear memory starting at `ptr`.
/// Performs explicit overflow + bounds checks so a malicious return
/// pointer can't read past the end of the allocation.
//
// `T: 'static` is required by `wasmtime` ≥ 26 — `Memory::data(store)`
// now constrains the store's host-data type to a static lifetime so
// the wasm runtime can hold the slice across yield points. None of
// our callers parameterise the store with a non-`'static` type, so
// the bound is satisfied at every call site.
pub fn read_from<T: 'static>(
    store: &impl AsContext<Data = T>,
    memory: &Memory,
    ptr: u32,
    len: u32,
) -> Result<Vec<u8>> {
    let data = memory.data(store);
    let start = ptr as usize;
    let end = start
        .checked_add(len as usize)
        .ok_or_else(|| anyhow!("pointer + length overflows usize"))?;
    if end > data.len() {
        bail!(
            "output range [{start}..{end}) exceeds guest memory size {}",
            data.len()
        );
    }
    Ok(data[start..end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_unpack_round_trip() {
        for &ptr in &[0u32, 1, 1024, u32::MAX] {
            for &len in &[0u32, 1, 1024, u32::MAX] {
                let v = pack(ptr, len);
                assert_eq!(unpack(v), (ptr, len), "ptr={ptr} len={len}");
            }
        }
    }

    #[test]
    fn pack_low_zero_when_len_zero() {
        let v = pack(0xdeadbeef, 0);
        assert_eq!(v as u64 & 0xffff_ffff, 0);
    }
}
