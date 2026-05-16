//! Stable, deterministic hash for API-key resource ids that are about
//! to leave the gateway process (trace spans, structured stdout logs,
//! anything shipped to a third-party observability backend).
//!
//! The input is the etcd resource id of an `ApiKey` — itself **not** a
//! secret — but the id is the join key that lets an outside observer
//! correlate every request made by a given customer / team. In
//! multi-tenant deployments where the trace backend is shared, that
//! correlation is a privacy leak even though no credential is exposed.
//!
//! We emit a short truncated SHA-256 (64 bits, 16 hex chars). Collisions
//! at that width are negligible for the cardinality of API keys we
//! actually deploy (~10^4–10^5), and the short form keeps span attribute
//! sizes small.

use sha2::{Digest, Sha256};

/// Hash a raw API-key resource id into a 16-character hex digest.
///
/// Deterministic: the same input always produces the same output, which
/// is what lets external systems still group events by tenant once they
/// learn the hash for that tenant.
pub fn hash_api_key_id(raw: &str) -> String {
    let digest = Sha256::digest(raw.as_bytes());
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

const HEX: &[u8; 16] = b"0123456789abcdef";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_deterministic() {
        let a = hash_api_key_id("key-abc");
        let b = hash_api_key_id("key-abc");
        assert_eq!(a, b);
    }

    #[test]
    fn hash_distinguishes_distinct_inputs() {
        assert_ne!(hash_api_key_id("key-a"), hash_api_key_id("key-b"));
    }

    #[test]
    fn hash_output_is_16_lowercase_hex_chars() {
        let h = hash_api_key_id("anything");
        assert_eq!(h.len(), 16);
        assert!(
            h.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }

    #[test]
    fn hash_does_not_contain_raw_input() {
        let raw = "team_finance_prod_q1";
        let h = hash_api_key_id(raw);
        assert!(!h.contains("team"));
        assert!(!h.contains("finance"));
    }

    #[test]
    fn hash_handles_empty_input() {
        let h = hash_api_key_id("");
        assert_eq!(h.len(), 16);
    }
}
