//! Ollama integration: HTTP client, NDJSON stream decoding and scheduling.

mod client;
mod ndjson;
mod provider;
mod scheduler;

pub use client::{
    seconds, ChatParams, ChatStream, LlmError, Message, OllamaClient, OllamaMetrics, Options,
    StreamEvent, ToolCall, ToolFunction, ToolSpec,
};
pub use provider::{LlmProvider, MockProvider, MockReply, Role, Roles};
pub use scheduler::LlmScheduler;
