//! Shared multimodal infrastructure used by the proxy handlers and
//! the per-provider format translators.
//!
//! Three pieces ship together so the rest of the gateway can wire
//! up image / document / file inputs uniformly:
//!
//! * [`scheme::parse_image_url_scheme`] — classifies an OpenAI
//!   `image_url.url` field into one of the four recognised shapes
//!   (`data:`, `file:`, `http:`, `https:`).
//! * [`resolver::FileResolver`] — per-request scratchpad with cache,
//!   per-key ownership enforcement, and a byte ceiling. The proxy
//!   handler walks the request body, calls
//!   [`resolver::FileResolver::resolve_file`] for each `file:<id>`
//!   reference, and rewrites the field to an inline `data:` URL
//!   before invoking the existing sync format translator.
//! * [`error::MultimodalError`] — typed failure modes that map 1:1
//!   to HTTP status codes (404 / 403 / 413 / 502 / ...).
//!
//! The actual rewriting of request bodies (Phase 1b for Anthropic,
//! Phase 2b for Bedrock) lives next to the per-provider format
//! adapters. Phase 0 lands only the resolver + the shared types.

pub mod error;
pub mod external_fetcher;
pub mod gemini_files;
pub mod gemini_files_cache;
pub mod resolver;
pub mod scheme;

pub use error::MultimodalError;
pub use external_fetcher::{ExternalFetcher, detect_image_format, is_address_allowed};
pub use gemini_files::{GeminiFilesClient, GeminiUploadResult};
pub use gemini_files_cache::{CachedUploadView, GeminiFilesCache};
pub use resolver::{FileResolver, ResolvedBlob};
pub use scheme::{ImageUrlScheme, parse_image_url_scheme};
