//! Ollama integration: HTTP client, NDJSON stream decoding and scheduling.

mod client;
mod ndjson;
mod scheduler;

pub use client::{
    seconds, ChatParams, LlmError, Message, OllamaClient, OllamaMetrics, Options, StreamEvent,
};
pub use scheduler::LlmScheduler;
