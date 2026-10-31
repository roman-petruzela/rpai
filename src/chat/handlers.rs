//! HTTP handlers for `POST /api/chat` and `POST /api/chat/stream`.

use axum::{
    extract::State,
    response::sse::{Event, KeepAlive, Sse},
    Json,
};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use tokio::sync::mpsc;

use super::{
    events::{ChatEvent, Completion},
    pipeline::{self, ChatInput},
};
use crate::{api::ApiError, state::AppState};

const MAX_MESSAGE_CHARS: usize = 12_000;
const MAX_SESSION_CHARS: usize = 64;
const EVENT_BUFFER: usize = 64;

#[derive(Deserialize)]
pub struct ChatRequest {
    pub message: String,
    #[serde(default = "default_session")]
    pub session_id: String,
    /// Permits (but does not force) a web search for this message.
    #[serde(default)]
    pub use_search: bool,
    /// Requests `speech` events with sentences for text-to-speech.
    #[serde(default)]
    pub speak: bool,
}

fn default_session() -> String {
    "default".to_string()
}

#[derive(Serialize)]
pub struct ChatResponse {
    pub reply: String,
}

impl ChatRequest {
    fn validate(self) -> Result<ChatInput, ApiError> {
        let message = self.message.trim().to_string();
        if message.is_empty() {
            return Err(ApiError::bad_request("Message cannot be empty."));
        }
        if message.chars().count() > MAX_MESSAGE_CHARS {
            return Err(ApiError::too_large("Message exceeds the maximum length."));
        }
        let session_id = self.session_id.trim().to_string();
        let valid_session = !session_id.is_empty()
            && session_id.len() <= MAX_SESSION_CHARS
            && session_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !valid_session {
            return Err(ApiError::bad_request(
                "Session ID must be 1-64 characters of letters, digits, '-', '_' or '.'.",
            ));
        }
        Ok(ChatInput {
            message,
            session_id,
            use_search: self.use_search,
            speak: self.speak,
        })
    }
}

pub async fn chat_stream_handler(
    State(state): State<AppState>,
    Json(payload): Json<ChatRequest>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let input = payload.validate()?;
    let (sender, mut receiver) = mpsc::channel(EVENT_BUFFER);
    pipeline::spawn(state, input, sender);

    // Dropping this stream (client disconnect) closes the channel, which the
    // pipeline observes and uses to stop generation.
    let stream = async_stream::stream! {
        while let Some(event) = receiver.recv().await {
            yield Ok(event.into_sse());
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

pub async fn chat_handler(
    State(state): State<AppState>,
    Json(payload): Json<ChatRequest>,
) -> Result<Json<ChatResponse>, ApiError> {
    let input = payload.validate()?;
    let (sender, mut receiver) = mpsc::channel(EVENT_BUFFER);
    pipeline::spawn(state, input, sender);

    let mut reply = String::new();
    let mut error = None;
    while let Some(event) = receiver.recv().await {
        match event {
            ChatEvent::Token(token) => reply.push_str(&token),
            ChatEvent::Error(message) => error = Some(message),
            ChatEvent::Done(summary) if summary.status == Completion::Complete => {
                return Ok(Json(ChatResponse { reply }));
            }
            _ => {}
        }
    }
    Err(ApiError::bad_gateway(error.unwrap_or_else(|| {
        "The response could not be completed.".to_string()
    })))
}
