//! Events produced while answering a chat message.
//!
//! `log`, `message` and `error` keep the format used by earlier frontends.
//! `status`, `sources`, `speech` and `done` are additions that older clients
//! ignore.

use serde::Serialize;

use std::collections::BTreeMap;

use crate::{llm::OllamaMetrics, modules::Source};

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AssistantState {
    Thinking,
    Searching,
    Queued,
    Generating,
    /// Waiting for the device to cool down or recover power.
    Paused,
    Done,
    Error,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Completion {
    /// Ollama sent its `done` marker.
    Complete,
    /// Output stopped early; partial text (if any) was saved and marked.
    Interrupted,
    /// Nothing was generated.
    Failed,
}

#[derive(Serialize, Default, Debug)]
pub struct Timings {
    /// History, memory recall, search and prompt assembly.
    pub context_ms: u128,
    /// Waiting for a free Ollama slot.
    pub queue_ms: u128,
    /// From sending the request until response headers arrived.
    pub http_ms: Option<u128>,
    /// From request start until the first generated token.
    pub first_token_ms: Option<u128>,
    pub total_ms: u128,
}

#[derive(Serialize, Debug)]
pub struct DoneSummary {
    pub request_id: u64,
    pub status: Completion,
    pub model: String,
    /// Context module name → reason (e.g. `search: time_sensitive`).
    pub context: BTreeMap<String, String>,
    pub timings: Timings,
    pub chunks: u64,
    pub response_chars: usize,
    pub metrics: Option<OllamaMetrics>,
    pub tokens_per_second: Option<f64>,
}

#[derive(Debug)]
pub enum ChatEvent {
    Log(String),
    Status(AssistantState),
    Token(String),
    Sources(Vec<Source>),
    /// A cleaned, complete sentence ready for speech synthesis.
    Speech(String),
    Done(Box<DoneSummary>),
    Error(String),
}
