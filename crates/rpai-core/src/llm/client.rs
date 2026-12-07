//! Ollama HTTP client: streaming chat, embeddings and health checks.

use bytes::Bytes;
use futures_util::{stream::BoxStream, StreamExt};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, fmt, time::Duration};

use super::ndjson::NdjsonDecoder;
use crate::config::OllamaConfig;

const EMBED_TIMEOUT: Duration = Duration::from_secs(60);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Message {
    pub role: String,
    pub content: String,
    /// Tool calls requested by the assistant (role `assistant`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// Name of the tool that produced this message (role `tool`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

/// A tool invocation requested by the model.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub function: ToolFunction,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ToolFunction {
    pub name: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
}

impl Message {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_string(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_name: None,
        }
    }
}

/// Per-request generation options. Unset values fall back to Ollama defaults.
#[derive(Serialize, Default, Clone)]
pub struct Options {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_ctx: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_thread: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_predict: Option<i32>,
}

#[derive(Serialize)]
struct ChatBody<'a> {
    model: &'a str,
    messages: &'a [Message],
    stream: bool,
    keep_alive: &'a str,
    options: Options,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct StreamChunk {
    message: Option<ChunkMessage>,
    #[serde(default)]
    done: bool,
    done_reason: Option<String>,
    error: Option<String>,
    total_duration: Option<u64>,
    load_duration: Option<u64>,
    prompt_eval_count: Option<u64>,
    prompt_eval_duration: Option<u64>,
    eval_count: Option<u64>,
    eval_duration: Option<u64>,
}

#[derive(Deserialize)]
struct ChunkMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    tool_calls: Vec<ToolCall>,
}

/// Timing data reported by Ollama in the final `done: true` object.
/// Durations are nanoseconds as sent by Ollama.
#[derive(Default, Clone, Debug, Serialize)]
pub struct OllamaMetrics {
    pub done_reason: Option<String>,
    pub total_duration: Option<u64>,
    pub load_duration: Option<u64>,
    pub prompt_eval_count: Option<u64>,
    pub prompt_eval_duration: Option<u64>,
    pub eval_count: Option<u64>,
    pub eval_duration: Option<u64>,
}

impl OllamaMetrics {
    pub fn tokens_per_second(&self) -> Option<f64> {
        match (self.eval_count, self.eval_duration) {
            (Some(count), Some(ns)) if ns > 0 => Some(count as f64 / (ns as f64 / 1e9)),
            _ => None,
        }
    }

    pub fn prompt_tokens_per_second(&self) -> Option<f64> {
        match (self.prompt_eval_count, self.prompt_eval_duration) {
            (Some(count), Some(ns)) if ns > 0 => Some(count as f64 / (ns as f64 / 1e9)),
            _ => None,
        }
    }
}

pub fn seconds(ns: Option<u64>) -> Option<f64> {
    ns.map(|ns| ns as f64 / 1e9)
}

#[derive(Debug)]
pub enum LlmError {
    /// Could not connect or the request failed before a response arrived.
    Connect(String),
    /// Ollama answered with a non-success HTTP status.
    Status(u16, String),
    /// The connection broke or went silent after the response started.
    Transport(String),
    /// Ollama reported an error inside the stream.
    Model(String),
    /// The stream ended without the `done: true` marker.
    Incomplete,
    /// A complete response could not be interpreted.
    Invalid(String),
}

impl fmt::Display for LlmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(e) => write!(f, "cannot reach Ollama: {e}"),
            Self::Status(code, body) => write!(f, "Ollama returned HTTP {code}: {body}"),
            Self::Transport(e) => write!(f, "Ollama stream interrupted: {e}"),
            Self::Model(e) => write!(f, "Ollama error: {e}"),
            Self::Incomplete => f.write_str("Ollama stream ended without a completion marker"),
            Self::Invalid(e) => write!(f, "invalid Ollama response: {e}"),
        }
    }
}

impl std::error::Error for LlmError {}

/// Describes reqwest errors including their cause chain, which is where the
/// useful part ("operation timed out", "connection refused") usually lives.
fn describe(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// A tool the model may call.
#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON schema of the arguments object.
    pub parameters: serde_json::Value,
}

impl ToolSpec {
    fn to_ollama(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters,
            }
        })
    }
}

pub enum StreamEvent {
    Token(String),
    /// The model asks to call a tool.
    ToolCall(ToolCall),
    Done(OllamaMetrics),
}

/// A streaming chat response. Yields tokens until the `done` marker.
pub struct ChatStream {
    body: BoxStream<'static, reqwest::Result<Bytes>>,
    decoder: NdjsonDecoder,
    pending: VecDeque<StreamEvent>,
    finished: bool,
    body_done: bool,
    error: Option<LlmError>,
    pub chunks: u64,
    pub malformed_lines: u64,
    /// Events from a non-Ollama provider (or a mock); bypasses NDJSON decoding.
    generic: Option<BoxStream<'static, Result<StreamEvent, LlmError>>>,
}

impl ChatStream {
    fn new(body: BoxStream<'static, reqwest::Result<Bytes>>) -> Self {
        Self {
            body,
            decoder: NdjsonDecoder::default(),
            pending: VecDeque::new(),
            finished: false,
            body_done: false,
            error: None,
            chunks: 0,
            malformed_lines: 0,
            generic: None,
        }
    }

    /// Wraps any event stream so other providers share the same consumer code.
    pub fn from_events(events: BoxStream<'static, Result<StreamEvent, LlmError>>) -> Self {
        let mut stream = Self::new(futures_util::stream::empty().boxed());
        stream.generic = Some(events);
        stream
    }

    /// Returns the next event, `None` after `Done`, or an error when the
    /// stream fails or ends without completing.
    pub async fn next(&mut self) -> Option<Result<StreamEvent, LlmError>> {
        if let Some(events) = self.generic.as_mut() {
            return events.next().await;
        }
        loop {
            if let Some(event) = self.pending.pop_front() {
                if matches!(event, StreamEvent::Done(_)) {
                    // Anything after the completion marker is ignored.
                    self.finished = true;
                    self.pending.clear();
                }
                return Some(Ok(event));
            }
            if let Some(error) = self.error.take() {
                self.finished = true;
                return Some(Err(error));
            }
            if self.finished {
                return None;
            }
            if self.body_done {
                self.finished = true;
                return Some(Err(LlmError::Incomplete));
            }

            let next = self.body.next().await;
            let lines = match next {
                Some(Ok(bytes)) => {
                    self.chunks += 1;
                    self.decoder.push(&bytes)
                }
                Some(Err(error)) => {
                    self.finished = true;
                    return Some(Err(LlmError::Transport(describe(&error))));
                }
                None => {
                    self.body_done = true;
                    self.decoder.finish().into_iter().collect()
                }
            };
            // Tokens decoded before an in-stream error are still delivered
            // first, so partial output is not lost.
            for line in lines {
                if let Err(error) = self.handle_line(&line) {
                    self.error = Some(error);
                    break;
                }
            }
        }
    }

    fn handle_line(&mut self, line: &[u8]) -> Result<(), LlmError> {
        let chunk: StreamChunk = match serde_json::from_slice(line) {
            Ok(chunk) => chunk,
            Err(error) => {
                // A single corrupt line should not discard a long answer.
                // Completion is still verified through the `done` marker.
                self.malformed_lines += 1;
                tracing::warn!(%error, bytes = line.len(), "skipping malformed Ollama stream line");
                return Ok(());
            }
        };

        if let Some(error) = chunk.error {
            return Err(LlmError::Model(error));
        }
        if let Some(message) = chunk.message {
            if !message.content.is_empty() {
                self.pending.push_back(StreamEvent::Token(message.content));
            }
            for call in message.tool_calls {
                self.pending.push_back(StreamEvent::ToolCall(call));
            }
        }
        if chunk.done {
            self.pending.push_back(StreamEvent::Done(OllamaMetrics {
                done_reason: chunk.done_reason,
                total_duration: chunk.total_duration,
                load_duration: chunk.load_duration,
                prompt_eval_count: chunk.prompt_eval_count,
                prompt_eval_duration: chunk.prompt_eval_duration,
                eval_count: chunk.eval_count,
                eval_duration: chunk.eval_duration,
            }));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct OllamaClient {
    http: reqwest::Client,
    config: OllamaConfig,
}

#[derive(Deserialize)]
struct EmbedResponse {
    embeddings: Vec<Vec<f32>>,
}

#[derive(Deserialize)]
struct VersionResponse {
    version: String,
}

pub struct ChatParams<'a> {
    pub model: &'a str,
    pub messages: &'a [Message],
    pub options: Options,
    pub json_format: bool,
    /// JSON schema for structured output (takes precedence over `json_format`).
    pub schema: Option<serde_json::Value>,
    pub tools: &'a [ToolSpec],
}

impl OllamaClient {
    pub fn new(http: reqwest::Client, config: OllamaConfig) -> Self {
        Self { http, config }
    }

    pub fn config(&self) -> &OllamaConfig {
        &self.config
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.config.base_url, path)
    }

    /// Options shared by every chat request, from configuration.
    pub fn base_options(&self) -> Options {
        Options {
            num_ctx: self.config.num_ctx,
            num_thread: self.config.num_thread,
            ..Options::default()
        }
    }

    /// Starts a streaming chat request. Resolves once response headers arrive.
    ///
    /// No total timeout is applied: a slow CPU can legitimately take minutes
    /// to generate an answer. The client's read timeout instead aborts the
    /// stream if Ollama goes silent for longer than the configured idle time.
    pub async fn chat_stream(&self, params: ChatParams<'_>) -> Result<ChatStream, LlmError> {
        let body = ChatBody {
            model: params.model,
            messages: params.messages,
            stream: true,
            keep_alive: &self.config.keep_alive,
            options: params.options,
            format: params
                .schema
                .clone()
                .or_else(|| params.json_format.then(|| "json".into())),
            tools: params.tools.iter().map(ToolSpec::to_ollama).collect(),
        };

        let response = self
            .http
            .post(self.url("api/chat"))
            .json(&body)
            .send()
            .await
            .map_err(|error| LlmError::Connect(describe(&error)))?;

        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(LlmError::Status(
                status.as_u16(),
                crate::text::truncate_chars(&text, 300),
            ));
        }

        Ok(ChatStream::new(response.bytes_stream().boxed()))
    }

    /// Runs a chat request to completion and returns the full text.
    pub async fn chat_complete(&self, params: ChatParams<'_>) -> Result<String, LlmError> {
        let mut stream = self.chat_stream(params).await?;
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::Token(token) => text.push_str(&token),
                StreamEvent::ToolCall(_) => {}
                StreamEvent::Done(_) => return Ok(text),
            }
        }
        Err(LlmError::Incomplete)
    }

    pub async fn embed(&self, model: &str, input: &str) -> Result<Vec<f32>, LlmError> {
        let response = self
            .http
            .post(self.url("api/embed"))
            .timeout(EMBED_TIMEOUT)
            .json(&serde_json::json!({
                "model": model,
                "input": input,
                "keep_alive": self.config.keep_alive,
            }))
            .send()
            .await
            .map_err(|error| LlmError::Connect(describe(&error)))?;

        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(LlmError::Status(
                status.as_u16(),
                crate::text::truncate_chars(&text, 300),
            ));
        }

        let body: EmbedResponse = response
            .json()
            .await
            .map_err(|error| LlmError::Invalid(describe(&error)))?;
        let vector = body
            .embeddings
            .into_iter()
            .next()
            .ok_or_else(|| LlmError::Invalid("no embedding returned".into()))?;
        if vector.is_empty() || vector.iter().any(|v| !v.is_finite()) {
            return Err(LlmError::Invalid(
                "embedding contains invalid values".into(),
            ));
        }
        Ok(vector)
    }

    /// Returns the Ollama version when the server is reachable.
    pub async fn version(&self) -> Result<String, LlmError> {
        let response = self
            .http
            .get(self.url("api/version"))
            .timeout(HEALTH_TIMEOUT)
            .send()
            .await
            .map_err(|error| LlmError::Connect(describe(&error)))?;
        let body: VersionResponse = response
            .json()
            .await
            .map_err(|error| LlmError::Invalid(describe(&error)))?;
        Ok(body.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_of(chunks: &[&'static str]) -> ChatStream {
        let items: Vec<reqwest::Result<Bytes>> = chunks
            .iter()
            .map(|c| Ok(Bytes::from_static(c.as_bytes())))
            .collect();
        ChatStream::new(futures_util::stream::iter(items).boxed())
    }

    /// Collects tokens and the terminal result: Ok(eval_count) or the error.
    async fn drain(mut stream: ChatStream) -> (String, Result<Option<u64>, String>) {
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            match event {
                Ok(StreamEvent::Token(token)) => text.push_str(&token),
                Ok(StreamEvent::ToolCall(_)) => {}
                Ok(StreamEvent::Done(metrics)) => {
                    assert!(stream.next().await.is_none(), "events after done");
                    return (text, Ok(metrics.eval_count));
                }
                Err(error) => return (text, Err(error.to_string())),
            }
        }
        (text, Err("ended without done".into()))
    }

    #[tokio::test]
    async fn completes_with_split_chunks() {
        let stream = stream_of(&[
            "{\"message\":{\"content\":\"Dob\"},\"done\":false}\n{\"mess",
            "age\":{\"content\":\"rý den\"},\"done\":false}\n",
            "{\"message\":{\"content\":\"\"},\"done\":true,\"eval_count\":2}",
        ]);
        assert_eq!(drain(stream).await, ("Dobrý den".to_string(), Ok(Some(2))));
    }

    #[tokio::test]
    async fn eof_without_done_is_incomplete() {
        let stream = stream_of(&["{\"message\":{\"content\":\"part\"},\"done\":false}\n"]);
        let (text, result) = drain(stream).await;
        assert_eq!(text, "part");
        assert!(result.unwrap_err().contains("without a completion marker"));
    }

    #[tokio::test]
    async fn malformed_line_is_skipped_and_model_error_reported_after_tokens() {
        let stream = stream_of(&[
            "{\"message\":{\"content\":\"a\"}}\nnot json\n{\"message\":{\"content\":\"b\"}}\n{\"error\":\"boom\"}\n",
        ]);
        let (text, result) = drain(stream).await;
        assert_eq!(text, "ab");
        assert!(result.unwrap_err().contains("boom"));
    }

    #[tokio::test]
    async fn data_after_done_is_ignored() {
        let stream = stream_of(&["{\"done\":true}\n{\"message\":{\"content\":\"x\"}}\n"]);
        assert_eq!(drain(stream).await, (String::new(), Ok(None)));
    }
}
