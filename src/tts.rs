//! `POST /api/tts`: proxies sentence synthesis to a persistent Piper HTTP
//! server. Clients fetch one sentence at a time and queue the audio, so
//! speech can start while the answer is still being generated.

use axum::{
    body::Bytes,
    extract::State,
    http::{
        header::{CACHE_CONTROL, CONTENT_TYPE},
        StatusCode,
    },
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use std::time::Duration;

use crate::{api::ApiError, speech, state::AppState};

const MAX_TTS_CHARS: usize = 600;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
pub struct TtsRequest {
    text: String,
}

pub async fn synthesize(
    State(state): State<AppState>,
    Json(request): Json<TtsRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let Some(tts) = &state.config.tts else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Text-to-speech is not configured (set JARVIS_TTS_URL).",
        ));
    };

    // Clients send already-segmented text; cleaning again guards against
    // markup or URLs from other callers.
    let text = speech::clean(&request.text);
    if text.is_empty() {
        return Err(ApiError::bad_request("Nothing speakable in the text."));
    }
    if text.chars().count() > MAX_TTS_CHARS {
        return Err(ApiError::too_large(
            "Text is too long for one synthesis request.",
        ));
    }

    // One synthesis at a time: Piper shares the CPU with the language model.
    let _permit = state
        .tts_permits
        .acquire()
        .await
        .map_err(ApiError::internal)?;

    let mut body = serde_json::json!({ "text": text });
    if let Some(voice) = &tts.voice {
        body["voice"] = serde_json::Value::String(voice.clone());
    }
    let started = std::time::Instant::now();
    let response = state
        .http
        .post(tts.synthesize_url())
        .timeout(tts.timeout)
        .json(&body)
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(%error, "TTS request failed");
            ApiError::bad_gateway("The speech service is unavailable.")
        })?;

    let status = response.status();
    if !status.is_success() {
        tracing::warn!(status = status.as_u16(), "TTS service returned an error");
        return Err(ApiError::bad_gateway(
            "The speech service returned an error.",
        ));
    }
    let audio: Bytes = response.bytes().await.map_err(|error| {
        tracing::warn!(%error, "TTS response could not be read");
        ApiError::bad_gateway("The speech service response was incomplete.")
    })?;
    if !audio.starts_with(b"RIFF") {
        tracing::warn!(bytes = audio.len(), "TTS service did not return WAV audio");
        return Err(ApiError::bad_gateway(
            "The speech service returned unexpected data.",
        ));
    }

    tracing::info!(
        text_chars = text.chars().count(),
        audio_bytes = audio.len(),
        elapsed_ms = started.elapsed().as_millis(),
        "speech synthesized"
    );
    Ok((
        [(CONTENT_TYPE, "audio/wav"), (CACHE_CONTROL, "no-store")],
        audio,
    ))
}

/// Whether the configured Piper server answers. `None` when TTS is off.
pub async fn reachable(state: &AppState) -> Option<bool> {
    let tts = state.config.tts.as_ref()?;
    let result = state
        .http
        .get(format!("{}/voices", tts.base_url))
        .timeout(HEALTH_TIMEOUT)
        .send()
        .await;
    Some(result.is_ok_and(|response| response.status().is_success()))
}
