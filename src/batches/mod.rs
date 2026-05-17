//! Cross-provider batch runtime.
//!
//! The Tier 4 plan calls for a stateful batch runtime that exposes
//! the OpenAI Batch API shape and translates to provider-native
//! batch APIs (Anthropic Message Batches, Bedrock CreateModelInvocationJob,
//! Vertex batchPredict). Phase 1 ships:
//!
//! * Public types ([`types`]) — `BatchJob`, `BatchStatus` state
//!   machine, OpenAI-compatible wire shapes.
//! * SQLite-backed local store ([`store::BatchStore`]) — crash-durable
//!   per-pod state mirroring the outbox pattern.
//! * Adapter trait ([`adapter::BatchAdapter`]) + OpenAI passthrough
//!   adapter ([`openai::OpenAiBatchAdapter`]).
//!
//! Phase 2 (next session) wires a supervised poller + boot replay.
//! Phase 3 + 4 add the Anthropic and Bedrock adapters.
//!
//! Today the existing `/v1/batches` handler is a stateless passthrough
//! to the first OpenAI-typed provider. It keeps working when this
//! module is unused: the runtime activates only when the operator
//! sets `LLMRAILS_BATCH_PATH` and the handler picks up the store
//! from `AppState`.

pub mod adapter;
pub mod anthropic;
pub mod bedrock;
pub mod openai;
pub mod runtime;
pub mod store;
pub mod types;

pub use adapter::{
    BatchAdapter, BatchAdapterError, BatchResultLine, BatchResults, PollOutcome, SubmitOutcome,
};
pub use anthropic::AnthropicMessageBatchesAdapter;
pub use bedrock::BedrockBatchAdapter;
pub use openai::OpenAiBatchAdapter;
pub use runtime::{
    AdapterFactory, AdapterFactoryError, BatchRuntime, ProviderRegistryFactory, poll_backoff,
};
pub use store::BatchStore;
pub use types::{
    BatchEndpoint, BatchInputError, BatchJob, BatchObject, BatchObjectErrors, BatchStatus,
    CompletionWindow, CreateBatchRequest, InvalidTransition, RequestCounts,
};
