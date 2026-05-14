mod aws_event_stream;
mod sse;

pub use aws_event_stream::aws_event_stream_reader;
pub use sse::sse_reader;

use bytes::Bytes;
use futures::Stream;

use crate::error::GatewayError;

/// Input alias for chat-stream readers. They consume a byte stream
/// whose transport errors and gateway-synthesized errors are unified
/// under [`GatewayError`], which simplifies wrapping with per-chunk
/// idle deadlines and other gateway-layer guards.
pub trait ChatStreamSource:
    Stream<Item = std::result::Result<Bytes, GatewayError>> + Send + 'static
{
}

impl<T> ChatStreamSource for T where
    T: Stream<Item = std::result::Result<Bytes, GatewayError>> + Send + 'static
{
}
