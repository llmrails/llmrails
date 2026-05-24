//! SSRF-hardened external-URL fetcher for multimodal content.
//!
//! Bedrock Converse (and other providers that can't fetch
//! `http(s)://` server-side) needs image bytes inlined as base64.
//! The proxy fetches those URLs itself. Doing that naively would
//! expose internal HTTP services to gateway callers, so the fetch
//! goes through a DNS-validated client that rejects any resolution
//! pointing at RFC1918 / loopback / link-local / multicast / IPv6
//! ULA addresses. The check happens at the DNS resolver layer so
//! DNS rebinding can't sneak a private address into the actual
//! TCP connection.
//!
//! ## Scope
//!
//! * In: per-process [`ExternalFetcher`] (built once at boot),
//!   address-policy table, magic-bytes format detection.
//! * Out (covered upstream): URL-scheme classification (see
//!   [`crate::multimodal::scheme`]), per-request byte ceiling (see
//!   [`crate::multimodal::FileResolver`]), provider-capability
//!   routing (see [`crate::proxy::handlers::format_handler`]).

use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use super::error::MultimodalError;

/// SSRF-hardened external fetcher. Holds a process-wide reqwest
/// client wired with a DNS resolver that filters disallowed IPs.
pub struct ExternalFetcher {
    client: reqwest::Client,
    max_bytes: usize,
    policy: AddressPolicy,
}

impl ExternalFetcher {
    /// Build a fetcher with the production SSRF policy: 5s overall
    /// timeout, no redirect-following, custom DNS resolver that
    /// rejects every private / loopback / link-local / multicast /
    /// IPv6 ULA address.
    pub fn new(max_bytes: usize) -> Result<Self, MultimodalError> {
        Self::build(max_bytes, AddressPolicy::Production)
    }

    /// Test-only constructor that permits loopback so the mock
    /// servers used in unit tests (which bind to `127.0.0.1`) can be
    /// reached. Every other deny rule stays active.
    #[cfg(test)]
    pub(crate) fn for_tests(max_bytes: usize) -> Result<Self, MultimodalError> {
        Self::build(max_bytes, AddressPolicy::AllowLoopback)
    }

    fn build(max_bytes: usize, policy: AddressPolicy) -> Result<Self, MultimodalError> {
        let resolver = Arc::new(SsrfDnsResolver { policy });
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(3))
            .timeout(std::time::Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(resolver)
            .user_agent("llmrails-multimodal/1.0")
            .build()
            .map_err(|err| MultimodalError::Storage(format!("build fetcher client: {err}")))?;
        Ok(Self {
            client,
            max_bytes,
            policy,
        })
    }

    /// Fetch `url` with a hard body cap. Returns the bytes + the
    /// magic-bytes-detected Bedrock format string (`png` / `jpeg` /
    /// `gif` / `webp`).
    ///
    /// On any failure the [`MultimodalError`] variant carries the
    /// HTTP status that the proxy's [`crate::proxy::plugin::PluginRejection`]
    /// will surface to the caller (404 / 403 / 413 / 400 / 502 /
    /// 500 — see [`crate::multimodal::error`] for the table).
    pub async fn fetch(&self, url: &str) -> Result<(Bytes, &'static str), MultimodalError> {
        self.fetch_with_cap(url, None).await
    }

    /// Same as [`Self::fetch`] but with a per-call body-cap override.
    /// `None` uses the construction-time cap. `Some(n)` allows the
    /// accumulator to grow up to `n` bytes — the production caller
    /// is the gemini-native oversized-file fallback, which raises
    /// the cap to ~25 MiB so an oversized public image can be
    /// pulled into memory once and uploaded to the Files API.
    pub async fn fetch_with_cap(
        &self,
        url: &str,
        max_bytes_override: Option<usize>,
    ) -> Result<(Bytes, &'static str), MultimodalError> {
        let effective_cap = max_bytes_override.unwrap_or(self.max_bytes);
        // Defense-in-depth: when the URL host is an IP literal, the
        // reqwest DNS resolver is never invoked, so the SsrfDnsResolver
        // can't filter. Check IP literals here explicitly. Hostname
        // URLs still go through the resolver.
        if let Some(literal_ip) = literal_ip_from_url(url)
            && !self.policy.allows(literal_ip)
        {
            return Err(MultimodalError::ExternalUrlBlocked(format!(
                "address policy denied IP-literal destination for {url}"
            )));
        }
        let response = match self.client.get(url).send().await {
            Ok(r) => r,
            Err(err) => {
                // Reqwest's `is_connect` / `is_request` flags don't
                // tell us "DNS rejected as SSRF" specifically — the
                // resolver returns an opaque error. Walk the source
                // chain looking for our marker.
                if error_chain_contains(&err, SSRF_BLOCKED_MARKER) {
                    return Err(MultimodalError::ExternalUrlBlocked(format!(
                        "address policy denied destination for {url}"
                    )));
                }
                return Err(MultimodalError::ExternalFetchFailed(format!(
                    "request to {url} failed: {err}"
                )));
            }
        };
        // Reject 3xx since redirects are off; reqwest surfaces them
        // as a normal response when Policy::none is set.
        let status = response.status();
        if status.is_redirection() {
            return Err(MultimodalError::ExternalFetchFailed(format!(
                "external url returned redirect status {status} (redirects disabled)"
            )));
        }
        if !status.is_success() {
            return Err(MultimodalError::ExternalFetchFailed(format!(
                "external url returned status {status}"
            )));
        }
        // Accumulate streamingly so we can enforce the cap even if
        // the server lied about Content-Length.
        let mut buf = Vec::with_capacity(8 * 1024);
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| {
                MultimodalError::ExternalFetchFailed(format!("body read failed: {err}"))
            })?;
            if buf.len() + chunk.len() > effective_cap {
                return Err(MultimodalError::TooLarge {
                    actual: buf.len() as u64,
                    next: chunk.len() as u64,
                    ceiling: effective_cap as u64,
                });
            }
            buf.extend_from_slice(&chunk);
        }
        let bytes = Bytes::from(buf);
        let format = detect_image_format(&bytes).ok_or_else(|| {
            MultimodalError::UnsupportedScheme(
                "external url did not return a recognised image (png/jpeg/gif/webp)".into(),
            )
        })?;
        Ok((bytes, format))
    }
}

/// Magic-bytes → Bedrock format mapper. Returns the AWS format
/// label expected on
/// [`crate::types::bedrock::BedrockImageBlock::format`] in
/// `llmrails-core`.
pub fn detect_image_format(bytes: &[u8]) -> Option<&'static str> {
    let kind = infer::get(bytes)?;
    match kind.mime_type() {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpeg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

/// Pure-function deny check exposed for unit tests so the policy
/// table is locked without a network round-trip.
pub fn is_address_allowed(ip: IpAddr) -> bool {
    AddressPolicy::Production.allows(ip)
}

/// Marker substring embedded in the SSRF-denied DNS-resolver error
/// so [`ExternalFetcher::fetch`] can distinguish "policy denied"
/// from "DNS / connect failed" inside the opaque
/// [`reqwest::Error`] surface.
const SSRF_BLOCKED_MARKER: &str = "ssrf_blocked";

/// Parse the host portion of `url` and return it as [`IpAddr`] when
/// the host is an IP literal (e.g. `http://10.0.0.5/x.png` or
/// `http://[::1]/x.png`). Returns `None` when the host is a
/// hostname — those flow through the SSRF-hardened DNS resolver.
fn literal_ip_from_url(url: &str) -> Option<IpAddr> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host_str = parsed.host_str()?;
    // Strip IPv6 brackets if present (Url's host_str preserves them
    // on raw input but std::net::IpAddr::from_str rejects brackets).
    let trimmed = host_str
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host_str);
    trimmed.parse::<IpAddr>().ok()
}

fn error_chain_contains(err: &dyn std::error::Error, needle: &str) -> bool {
    let mut current: Option<&dyn std::error::Error> = Some(err);
    while let Some(e) = current {
        if e.to_string().contains(needle) {
            return true;
        }
        current = e.source();
    }
    false
}

#[derive(Clone, Copy)]
enum AddressPolicy {
    Production,
    #[cfg(test)]
    AllowLoopback,
}

impl AddressPolicy {
    fn allows(self, ip: IpAddr) -> bool {
        match self {
            Self::Production => allow_public(ip),
            #[cfg(test)]
            Self::AllowLoopback => allow_public(ip) || is_loopback(ip),
        }
    }
}

fn allow_public(ip: IpAddr) -> bool {
    !(is_loopback(ip)
        || is_unspecified(ip)
        || is_private(ip)
        || is_link_local(ip)
        || is_multicast(ip)
        || is_broadcast(ip)
        || is_ipv6_ula(ip)
        || is_ipv4_mapped_disallowed(ip))
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.is_loopback()
}

fn is_unspecified(ip: IpAddr) -> bool {
    ip.is_unspecified()
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(_) => false,
    }
}

fn is_link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            (s[0] & 0xffc0) == 0xfe80
        }
    }
}

fn is_multicast(ip: IpAddr) -> bool {
    ip.is_multicast()
}

fn is_broadcast(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_broadcast(),
        IpAddr::V6(_) => false,
    }
}

fn is_ipv6_ula(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            (s[0] & 0xfe00) == 0xfc00
        }
        IpAddr::V4(_) => false,
    }
}

fn is_ipv4_mapped_disallowed(ip: IpAddr) -> bool {
    let IpAddr::V6(v6) = ip else { return false };
    let s = v6.segments();
    // ::ffff:0:0/96 — IPv4-mapped IPv6.
    if s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0xffff {
        let v4 = std::net::Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        );
        let inner = IpAddr::V4(v4);
        return is_loopback(inner)
            || is_unspecified(inner)
            || is_private(inner)
            || is_link_local(inner)
            || is_multicast(inner)
            || is_broadcast(inner);
    }
    false
}

struct SsrfDnsResolver {
    policy: AddressPolicy,
}

impl Resolve for SsrfDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let policy = self.policy;
        Box::pin(async move { lookup_filtered(host, policy).await }) as Pin<Box<_>>
    }
}

async fn lookup_filtered(
    host: String,
    policy: AddressPolicy,
) -> Result<Addrs, Box<dyn std::error::Error + Send + Sync>> {
    // tokio::net::lookup_host requires a port; we pair with 0 since
    // reqwest will substitute the URL's port when connecting.
    let lookup_str = format!("{host}:0");
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host(&lookup_str).await?.collect();
    let mut allowed: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|sa| policy.allows(sa.ip()))
        .collect();
    if allowed.is_empty() {
        return Err(format!("{SSRF_BLOCKED_MARKER}: {host}").into());
    }
    // Reqwest expects an iterator boxed as `Addrs`.
    let drained = std::mem::take(&mut allowed);
    Ok(Box::new(drained.into_iter()) as Addrs)
}

// Tests live in a separate file kept alongside the impl.

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use axum::{Router, routing::get};
    use bytes::Bytes;

    use super::*;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    fn v6(s: [u16; 8]) -> IpAddr {
        IpAddr::V6(Ipv6Addr::new(
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ))
    }

    #[test]
    fn is_address_allowed_blocks_rfc1918_v4() {
        assert!(!is_address_allowed(v4(10, 0, 0, 1)));
        assert!(!is_address_allowed(v4(172, 16, 0, 1)));
        assert!(!is_address_allowed(v4(172, 31, 255, 254)));
        assert!(!is_address_allowed(v4(192, 168, 0, 1)));
    }

    #[test]
    fn is_address_allowed_blocks_loopback_v4_and_v6() {
        assert!(!is_address_allowed(v4(127, 0, 0, 1)));
        assert!(!is_address_allowed(v4(127, 255, 255, 254)));
        assert!(!is_address_allowed(v6([0, 0, 0, 0, 0, 0, 0, 1])));
    }

    #[test]
    fn is_address_allowed_blocks_unspecified() {
        assert!(!is_address_allowed(v4(0, 0, 0, 0)));
        assert!(!is_address_allowed(v6([0; 8])));
    }

    #[test]
    fn is_address_allowed_blocks_link_local_v4_and_v6() {
        assert!(!is_address_allowed(v4(169, 254, 0, 1)));
        assert!(!is_address_allowed(v4(169, 254, 169, 254))); // AWS metadata
        assert!(!is_address_allowed(v6([0xfe80, 0, 0, 0, 0, 0, 0, 1])));
    }

    #[test]
    fn is_address_allowed_blocks_multicast() {
        assert!(!is_address_allowed(v4(224, 0, 0, 1)));
        assert!(!is_address_allowed(v4(239, 255, 255, 250)));
        assert!(!is_address_allowed(v6([0xff02, 0, 0, 0, 0, 0, 0, 1])));
    }

    #[test]
    fn is_address_allowed_blocks_broadcast() {
        assert!(!is_address_allowed(v4(255, 255, 255, 255)));
    }

    #[test]
    fn is_address_allowed_blocks_ula_v6() {
        assert!(!is_address_allowed(v6([0xfc00, 0, 0, 0, 0, 0, 0, 1])));
        assert!(!is_address_allowed(v6([0xfd00, 0, 0, 0, 0, 0, 0, 1])));
    }

    #[test]
    fn is_address_allowed_blocks_v4_mapped_v6_with_private() {
        // ::ffff:127.0.0.1 → loopback, blocked.
        assert!(!is_address_allowed(v6([
            0, 0, 0, 0, 0, 0xffff, 0x7f00, 0x0001
        ])));
        // ::ffff:10.0.0.1 → RFC1918, blocked.
        assert!(!is_address_allowed(v6([
            0, 0, 0, 0, 0, 0xffff, 0x0a00, 0x0001
        ])));
        // ::ffff:169.254.169.254 → link-local, blocked.
        assert!(!is_address_allowed(v6([
            0, 0, 0, 0, 0, 0xffff, 0xa9fe, 0xa9fe
        ])));
    }

    #[test]
    fn is_address_allowed_allows_public_v4_and_v6() {
        assert!(is_address_allowed(v4(8, 8, 8, 8)));
        assert!(is_address_allowed(v4(1, 1, 1, 1)));
        // Cloudflare DNS over IPv6.
        assert!(is_address_allowed(v6([
            0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111
        ])));
    }

    #[test]
    fn detect_image_format_recognises_known_formats() {
        // Minimal magic-byte fixtures.
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        let jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF";
        let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00";
        let webp = b"RIFF\x00\x00\x00\x00WEBPVP8 ";
        assert_eq!(detect_image_format(png), Some("png"));
        assert_eq!(detect_image_format(jpeg), Some("jpeg"));
        assert_eq!(detect_image_format(gif), Some("gif"));
        assert_eq!(detect_image_format(webp), Some("webp"));
    }

    #[test]
    fn detect_image_format_returns_none_for_unknown() {
        assert_eq!(detect_image_format(b"random garbage"), None);
        assert_eq!(detect_image_format(b""), None);
    }

    /// Spin up an axum mock server bound to 127.0.0.1; return the
    /// base URL and a shutdown handle. The fetcher used in these
    /// tests must be [`ExternalFetcher::for_tests`] so the
    /// loopback IP isn't filtered out at the DNS layer.
    async fn spawn_mock(router: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        let handle = tokio::spawn(async move {
            axum::serve(listener, router.into_make_service())
                .await
                .unwrap();
        });
        (url, handle)
    }

    fn png_bytes() -> Bytes {
        Bytes::from_static(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRtail")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_success_returns_bytes_and_format() {
        let router = Router::new().route(
            "/img.png",
            get(|| async { (axum::http::StatusCode::OK, png_bytes()) }),
        );
        let (base, _h) = spawn_mock(router).await;
        let fetcher = ExternalFetcher::for_tests(1024 * 1024).unwrap();
        let (bytes, format) = fetcher.fetch(&format!("{base}/img.png")).await.unwrap();
        assert_eq!(format, "png");
        assert_eq!(bytes, png_bytes());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_over_body_cap_errors_too_large() {
        let router = Router::new().route(
            "/big.png",
            get(|| async {
                // 4 KiB png-prefixed payload; cap below threshold.
                let mut v = Vec::from(b"\x89PNG\r\n\x1a\n" as &[u8]);
                v.resize(4 * 1024, 0u8);
                (axum::http::StatusCode::OK, Bytes::from(v))
            }),
        );
        let (base, _h) = spawn_mock(router).await;
        let fetcher = ExternalFetcher::for_tests(1024).unwrap();
        let err = fetcher.fetch(&format!("{base}/big.png")).await.unwrap_err();
        assert!(
            matches!(err, MultimodalError::TooLarge { .. }),
            "expected TooLarge, got {err:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_with_cap_override_higher_succeeds() {
        // Same 4 KiB payload, construction-time cap 1 KiB (which
        // would error). Override raises the per-call cap to 16 KiB
        // → fetch succeeds.
        let router = Router::new().route(
            "/big.png",
            get(|| async {
                let mut v = Vec::from(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR" as &[u8]);
                v.resize(4 * 1024, 0u8);
                (axum::http::StatusCode::OK, Bytes::from(v))
            }),
        );
        let (base, _h) = spawn_mock(router).await;
        let fetcher = ExternalFetcher::for_tests(1024).unwrap();
        let (bytes, format) = fetcher
            .fetch_with_cap(&format!("{base}/big.png"), Some(16 * 1024))
            .await
            .unwrap();
        assert_eq!(format, "png");
        assert_eq!(bytes.len(), 4 * 1024);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_with_cap_default_preserves_construction_cap() {
        // None override falls through to the construction cap.
        let router = Router::new().route(
            "/big.png",
            get(|| async {
                let mut v = Vec::from(b"\x89PNG\r\n\x1a\n" as &[u8]);
                v.resize(4 * 1024, 0u8);
                (axum::http::StatusCode::OK, Bytes::from(v))
            }),
        );
        let (base, _h) = spawn_mock(router).await;
        let fetcher = ExternalFetcher::for_tests(1024).unwrap();
        let err = fetcher
            .fetch_with_cap(&format!("{base}/big.png"), None)
            .await
            .unwrap_err();
        assert!(matches!(err, MultimodalError::TooLarge { .. }));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_does_not_follow_redirects() {
        let router = Router::new().route(
            "/redir",
            get(|| async {
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::FOUND)
                    .header("location", "https://example.test/elsewhere.png")
                    .body(axum::body::Body::empty())
                    .unwrap()
            }),
        );
        let (base, _h) = spawn_mock(router).await;
        let fetcher = ExternalFetcher::for_tests(1024 * 1024).unwrap();
        let err = fetcher.fetch(&format!("{base}/redir")).await.unwrap_err();
        assert!(
            matches!(err, MultimodalError::ExternalFetchFailed(ref m) if m.contains("redirect")),
            "expected redirect-rejection, got {err:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_non_2xx_status_errors() {
        let router = Router::new().route(
            "/missing.png",
            get(|| async { axum::http::StatusCode::NOT_FOUND }),
        );
        let (base, _h) = spawn_mock(router).await;
        let fetcher = ExternalFetcher::for_tests(1024).unwrap();
        let err = fetcher
            .fetch(&format!("{base}/missing.png"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, MultimodalError::ExternalFetchFailed(ref m) if m.contains("404")),
            "expected 404-marked failure, got {err:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_unrecognised_content_errors_unsupported() {
        let router = Router::new().route(
            "/x.bin",
            get(|| async {
                (
                    axum::http::StatusCode::OK,
                    Bytes::from_static(b"not an image"),
                )
            }),
        );
        let (base, _h) = spawn_mock(router).await;
        let fetcher = ExternalFetcher::for_tests(1024).unwrap();
        let err = fetcher.fetch(&format!("{base}/x.bin")).await.unwrap_err();
        assert!(
            matches!(err, MultimodalError::UnsupportedScheme(_)),
            "expected UnsupportedScheme, got {err:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn production_policy_blocks_loopback_at_dns_layer() {
        // Production fetcher must refuse to talk to 127.0.0.1 — even
        // a bind-to-localhost mock can't be reached. We don't need a
        // listener; the DNS step rejects "localhost" before any
        // connect attempt.
        let fetcher = ExternalFetcher::new(1024).unwrap();
        let err = fetcher
            .fetch("http://localhost:1/anything")
            .await
            .unwrap_err();
        assert!(
            matches!(err, MultimodalError::ExternalUrlBlocked(_)),
            "expected ExternalUrlBlocked, got {err:?}"
        );
    }
}
