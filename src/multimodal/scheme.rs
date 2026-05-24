//! URL-scheme parser for OpenAI ChatCompletion `image_url.url` fields.
//!
//! We extend the OpenAI spec with two additional schemes:
//!
//! * `data:<media_type>;base64,<base64>` — already supported by the
//!   standard format. Passed through verbatim by adapters that
//!   accept base64 inline (Anthropic, Bedrock).
//! * `file:<file_id>` — gateway-managed reference. Resolved against
//!   the gateway's `/v1/files` store and inlined as raw bytes (or a
//!   provider-native file reference where available, e.g. Gemini's
//!   `fileData.fileUri`).
//! * `http(s)://...` — external URL. Anthropic resolves these
//!   server-side; Bedrock can't, so the gateway fetches inline
//!   through the SSRF-hardened external fetcher (Phase 2).
//!
//! Anything else is rejected with [`MultimodalError::UnsupportedScheme`].

use super::error::MultimodalError;

/// Parsed shape of an OpenAI `image_url.url` field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageUrlScheme<'a> {
    /// `data:<media_type>;base64,<base64>` — inline base64. The
    /// payload's media type and base64 body are returned separately
    /// so the caller can re-encode for the provider's wire shape
    /// without re-parsing.
    Data {
        media_type: &'a str,
        base64: &'a str,
    },
    /// `file:<file_id>` — gateway-managed reference.
    File(&'a str),
    /// `http(s)://...` — external URL.
    Http(&'a str),
    /// `gemini-file:<mime>;<file_uri>` — a fileUri previously
    /// returned by Gemini's Files API, composed by Phase 3b's
    /// oversized-image fallback. The gemini-native translator
    /// recognises this scheme and emits a
    /// [`crate::gateway`]-side `fileData` part instead of an inline
    /// data URL. Only set by the multimodal pre-translation step;
    /// callers should never construct it directly.
    GeminiFile {
        mime_type: &'a str,
        file_uri: &'a str,
    },
}

/// Parse a `image_url.url` value into its scheme variant.
///
/// Returns [`MultimodalError::UnsupportedScheme`] for anything that
/// isn't one of the four recognised forms. Pure function so tests
/// can lock the parsing table without touching the resolver.
pub fn parse_image_url_scheme(url: &str) -> Result<ImageUrlScheme<'_>, MultimodalError> {
    if let Some(rest) = url.strip_prefix("gemini-file:") {
        // Shape: `gemini-file:<mime_type>;<file_uri>`. Mime must be
        // non-empty + contain a `/` (we don't validate it
        // exhaustively here — the translator's allow-list does
        // that). The file_uri is opaque to the gateway; Gemini's
        // API returns whatever shape it wants.
        let (mime_type, file_uri) = rest.split_once(';').ok_or_else(|| {
            MultimodalError::UnsupportedScheme(
                "gemini-file: scheme requires `<mime>;<file_uri>` form".into(),
            )
        })?;
        if mime_type.is_empty() || !mime_type.contains('/') {
            return Err(MultimodalError::UnsupportedScheme(
                "gemini-file: mime type must be non-empty and IANA-shaped".into(),
            ));
        }
        if file_uri.is_empty() {
            return Err(MultimodalError::UnsupportedScheme(
                "gemini-file: file_uri segment must be non-empty".into(),
            ));
        }
        return Ok(ImageUrlScheme::GeminiFile {
            mime_type,
            file_uri,
        });
    }
    if let Some(rest) = url.strip_prefix("file:") {
        // Two forms accepted: `file:<id>` and `file://<id>`. Trim
        // leading `//` so operators can use either.
        let id = rest.strip_prefix("//").unwrap_or(rest);
        if id.is_empty() {
            return Err(MultimodalError::UnsupportedScheme(
                "file: scheme requires a non-empty file id".into(),
            ));
        }
        return Ok(ImageUrlScheme::File(id));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return Ok(ImageUrlScheme::Http(url));
    }
    if let Some(rest) = url.strip_prefix("data:") {
        // Minimum-valid form: `data:<media>;base64,<payload>`. We
        // accept the wider `data:<media>[;params...];base64,<payload>`
        // form but require base64 (no raw-text data URLs — providers
        // don't support those for images).
        let (preamble, payload) = rest.split_once(",").ok_or_else(|| {
            MultimodalError::UnsupportedScheme(
                "data: url is missing the comma separating header and payload".into(),
            )
        })?;
        if !preamble.contains(";base64") {
            return Err(MultimodalError::UnsupportedScheme(
                "data: url must be base64-encoded (`;base64,` marker required)".into(),
            ));
        }
        let media_type = preamble.split(';').next().unwrap_or("");
        if media_type.is_empty() {
            return Err(MultimodalError::UnsupportedScheme(
                "data: url is missing the media type".into(),
            ));
        }
        return Ok(ImageUrlScheme::Data {
            media_type,
            base64: payload,
        });
    }
    Err(MultimodalError::UnsupportedScheme(format!(
        "unrecognised url scheme: {}",
        url.chars().take(32).collect::<String>()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_url_parses_media_type_and_payload() {
        let url = "data:image/png;base64,iVBORw0KGgo=";
        let s = parse_image_url_scheme(url).unwrap();
        assert_eq!(
            s,
            ImageUrlScheme::Data {
                media_type: "image/png",
                base64: "iVBORw0KGgo=",
            }
        );
    }

    #[test]
    fn data_url_with_params_keeps_media_type() {
        // Real data URLs can carry parameters (e.g. `charset`).
        // We ignore everything between the media type and `;base64`.
        let url = "data:image/png;charset=utf-8;base64,iVBORw0K";
        let s = parse_image_url_scheme(url).unwrap();
        assert_eq!(
            s,
            ImageUrlScheme::Data {
                media_type: "image/png",
                base64: "iVBORw0K",
            }
        );
    }

    #[test]
    fn data_url_rejects_non_base64() {
        // Plain-text data URLs aren't useful for image content and
        // providers don't accept them — reject early so we don't ship
        // garbage upstream.
        let err = parse_image_url_scheme("data:text/plain,hello").unwrap_err();
        assert!(matches!(err, MultimodalError::UnsupportedScheme(_)));
    }

    #[test]
    fn data_url_rejects_missing_comma() {
        let err = parse_image_url_scheme("data:image/png;base64").unwrap_err();
        assert!(matches!(err, MultimodalError::UnsupportedScheme(_)));
    }

    #[test]
    fn data_url_rejects_empty_media_type() {
        let err = parse_image_url_scheme("data:;base64,aGVsbG8=").unwrap_err();
        assert!(matches!(err, MultimodalError::UnsupportedScheme(_)));
    }

    #[test]
    fn file_url_short_form() {
        assert_eq!(
            parse_image_url_scheme("file:file-abc123").unwrap(),
            ImageUrlScheme::File("file-abc123")
        );
    }

    #[test]
    fn file_url_long_form_strips_double_slash() {
        // `file://<id>` is the more conventional form; both accepted.
        assert_eq!(
            parse_image_url_scheme("file://file-abc123").unwrap(),
            ImageUrlScheme::File("file-abc123")
        );
    }

    #[test]
    fn file_url_rejects_empty_id() {
        let err = parse_image_url_scheme("file:").unwrap_err();
        assert!(matches!(err, MultimodalError::UnsupportedScheme(_)));
    }

    #[test]
    fn http_urls_preserved_verbatim_including_query_string() {
        // Signed S3 URLs carry query string params for auth — we must
        // not strip them. Anthropic fetches the URL server-side so
        // the path+query must round-trip exactly.
        let url = "https://bucket.s3.example.com/key.png?X-Signature=xyz&Expires=1700000000";
        assert_eq!(
            parse_image_url_scheme(url).unwrap(),
            ImageUrlScheme::Http(url)
        );
    }

    #[test]
    fn plain_http_url_accepted() {
        let url = "http://example.test/cat.jpg";
        assert_eq!(
            parse_image_url_scheme(url).unwrap(),
            ImageUrlScheme::Http(url)
        );
    }

    #[test]
    fn gemini_file_url_parses_mime_and_uri() {
        let url =
            "gemini-file:image/png;https://generativelanguage.googleapis.com/v1beta/files/abc";
        let s = parse_image_url_scheme(url).unwrap();
        assert_eq!(
            s,
            ImageUrlScheme::GeminiFile {
                mime_type: "image/png",
                file_uri: "https://generativelanguage.googleapis.com/v1beta/files/abc",
            }
        );
    }

    #[test]
    fn gemini_file_url_rejects_empty_uri() {
        let err = parse_image_url_scheme("gemini-file:image/png;").unwrap_err();
        assert!(matches!(err, MultimodalError::UnsupportedScheme(_)));
    }

    #[test]
    fn gemini_file_url_rejects_missing_mime_separator() {
        let err = parse_image_url_scheme("gemini-file:image-png-no-slash;uri").unwrap_err();
        assert!(matches!(err, MultimodalError::UnsupportedScheme(_)));
    }

    #[test]
    fn unknown_scheme_rejected() {
        for url in ["gs://bucket/key", "s3://bucket/key", "ftp://x/", ""] {
            let err = parse_image_url_scheme(url).unwrap_err();
            assert!(matches!(err, MultimodalError::UnsupportedScheme(_)));
        }
    }
}
