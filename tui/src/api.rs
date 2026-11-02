//! HTTP client for the J.A.R.V.I.S. backend, including SSE parsing.

use futures_util::StreamExt;
use reqwest::header::AUTHORIZATION;
use serde::Deserialize;
use std::{env, time::Duration};
use tokio::sync::mpsc::UnboundedSender;

use crate::app::AppEvent;

#[derive(Clone)]
pub struct ClientConfig {
    pub base_url: String,
    pub token: Option<String>,
    pub session_id: String,
}

impl ClientConfig {
    pub fn from_env() -> Self {
        let var = |name: &str| env::var(name).ok().filter(|v| !v.trim().is_empty());
        Self {
            base_url: var("JARVIS_URL")
                .unwrap_or_else(|| "http://127.0.0.1:3000".to_string())
                .trim_end_matches('/')
                .to_string(),
            token: var("JARVIS_API_TOKEN"),
            session_id: var("JARVIS_SESSION").unwrap_or_else(|| "default".to_string()),
        }
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    config: ClientConfig,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Status {
    pub model: String,
    pub ollama: OllamaStatus,
    pub web_search_enabled: bool,
    #[serde(default)]
    pub tts_enabled: bool,
    #[serde(default)]
    pub tts_reachable: Option<bool>,
    #[serde(default)]
    pub governor: Option<Governor>,
}

/// Device protection state reported by the server.
#[derive(Deserialize, Clone, Debug, Default)]
pub struct Governor {
    pub level: String,
    #[serde(default)]
    pub restrictions: Vec<Restriction>,
    #[serde(default)]
    pub readings: std::collections::HashMap<String, std::collections::HashMap<String, f64>>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Restriction {
    pub module: String,
    pub reason: String,
}

impl Governor {
    pub fn reading(&self, module: &str, key: &str) -> Option<f64> {
        self.readings.get(module)?.get(key).copied()
    }
}

#[derive(Deserialize, Clone, Debug)]
pub struct OllamaStatus {
    pub reachable: bool,
    pub version: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct HistoryEntry {
    pub role: String,
    pub content: String,
    pub status: String,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Source {
    pub title: String,
    pub url: String,
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct Timings {
    pub first_token_ms: Option<u64>,
    pub total_ms: u64,
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct Metrics {
    pub prompt_eval_count: Option<u64>,
    pub eval_count: Option<u64>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct DoneSummary {
    pub status: String,
    #[serde(default)]
    pub timings: Timings,
    pub metrics: Option<Metrics>,
    pub tokens_per_second: Option<f64>,
}

/// Events received from `POST /api/chat/stream`.
#[derive(Debug)]
pub enum ServerEvent {
    Log(String),
    Status(String),
    Token(String),
    Sources(Vec<Source>),
    Speech(String),
    Done(DoneSummary),
    Error(String),
}

#[derive(Debug)]
pub struct ApiError(pub String);

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn describe(error: reqwest::Error) -> ApiError {
    if error.is_connect() {
        ApiError("cannot connect to the J.A.R.V.I.S. server".into())
    } else if error.is_timeout() {
        ApiError("server did not respond in time".into())
    } else {
        ApiError(error.to_string())
    }
}

impl Client {
    pub fn new(config: ClientConfig) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            // Generous: the server sends keep-alive comments every 15 s.
            .read_timeout(Duration::from_secs(120))
            .build()?;
        Ok(Self { http, config })
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let builder = self
            .http
            .request(method, format!("{}/api/{path}", self.config.base_url));
        match &self.config.token {
            Some(token) => builder.header(AUTHORIZATION, format!("Bearer {token}")),
            None => builder,
        }
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T, ApiError> {
        self.request(reqwest::Method::GET, path)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(describe)?
            .json()
            .await
            .map_err(describe)
    }

    pub async fn status(&self) -> Result<Status, ApiError> {
        self.get_json("status").await
    }

    pub async fn history(&self, limit: usize) -> Result<Vec<HistoryEntry>, ApiError> {
        let session = &self.config.session_id;
        self.get_json(&format!("history?session_id={session}&limit={limit}"))
            .await
    }

    /// Streams a chat answer, forwarding every server event to `events`.
    pub async fn stream_chat(
        &self,
        message: String,
        use_search: bool,
        speak: bool,
        events: UnboundedSender<AppEvent>,
    ) -> Result<(), ApiError> {
        let response = self
            .request(reqwest::Method::POST, "chat/stream")
            .json(&serde_json::json!({
                "message": message,
                "session_id": self.config.session_id,
                "use_search": use_search,
                "speak": speak,
            }))
            .send()
            .await
            .map_err(describe)?;

        let status = response.status();
        if !status.is_success() {
            let body: serde_json::Value = response.json().await.unwrap_or_default();
            let message = body["error"].as_str().unwrap_or("request rejected");
            return Err(ApiError(format!("HTTP {}: {message}", status.as_u16())));
        }

        let mut body = response.bytes_stream();
        let mut parser = SseParser::default();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(describe)?;
            for (name, data) in parser.push(&chunk) {
                if let Some(event) = decode_event(&name, data) {
                    if events.send(AppEvent::Server(event)).is_err() {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    /// Fetches WAV audio for one sentence from the backend.
    pub async fn synthesize(&self, text: &str) -> Result<Vec<u8>, ApiError> {
        let response = self
            .request(reqwest::Method::POST, "tts")
            .timeout(Duration::from_secs(90))
            .json(&serde_json::json!({ "text": text }))
            .send()
            .await
            .map_err(describe)?;
        let status = response.status();
        if !status.is_success() {
            let body: serde_json::Value = response.json().await.unwrap_or_default();
            let message = body["error"].as_str().unwrap_or("speech failed");
            return Err(ApiError(format!("TTS HTTP {}: {message}", status.as_u16())));
        }
        Ok(response.bytes().await.map_err(describe)?.to_vec())
    }
}

fn decode_event(name: &str, data: String) -> Option<ServerEvent> {
    let json = |data: &str| serde_json::from_str::<serde_json::Value>(data).ok();
    Some(match name {
        "message" => ServerEvent::Token(data),
        "log" => ServerEvent::Log(data),
        "error" => ServerEvent::Error(data),
        "speech" => ServerEvent::Speech(data),
        "status" => ServerEvent::Status(json(&data)?["state"].as_str()?.to_string()),
        "sources" => ServerEvent::Sources(serde_json::from_str(&data).ok()?),
        "done" => ServerEvent::Done(serde_json::from_str(&data).ok()?),
        _ => return None,
    })
}

/// Minimal Server-Sent Events parser working on raw bytes, so multi-byte
/// characters split across network chunks are reassembled correctly.
#[derive(Default)]
pub struct SseParser {
    line: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
}

impl SseParser {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<(String, String)> {
        let mut events = Vec::new();
        for &byte in bytes {
            if byte != b'\n' {
                self.line.push(byte);
                continue;
            }
            let mut line = std::mem::take(&mut self.line);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            if line.is_empty() {
                if !self.data.is_empty() {
                    let name = self.event.take().unwrap_or_else(|| "message".into());
                    events.push((name, std::mem::take(&mut self.data).join("\n")));
                }
                self.event = None;
            } else if let Some(value) = line.strip_prefix("event:") {
                self.event = Some(value.trim().to_string());
            } else if let Some(value) = line.strip_prefix("data:") {
                self.data
                    .push(value.strip_prefix(' ').unwrap_or(value).to_string());
            }
            // Comments (":") and unknown fields are ignored.
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::SseParser;

    #[test]
    fn parses_split_events_and_preserves_leading_spaces() {
        let mut parser = SseParser::default();
        let raw = "event: message\ndata:  Dobrý\n\n:keep-alive\n\nevent: log\ndata: a\ndata: b\n\n";
        let bytes = raw.as_bytes();
        let split = raw.find('ý').unwrap() + 1; // inside the two-byte 'ý'
        let mut events = parser.push(&bytes[..split]);
        events.extend(parser.push(&bytes[split..]));
        assert_eq!(
            events,
            vec![
                ("message".to_string(), " Dobrý".to_string()),
                ("log".to_string(), "a\nb".to_string()),
            ]
        );
    }
}
