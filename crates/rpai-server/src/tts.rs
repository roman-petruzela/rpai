//! `POST /api/tts`: synthesizes one sentence through the enabled speech
//! module (the built-in `voice` module talks to a Piper HTTP server).
//! Clients fetch one sentence at a time and queue the audio, so speech can
//! start while the answer is still being generated.

use axum::{
    extract::State,
    http::{
        header::{CACHE_CONTROL, CONTENT_TYPE},
        StatusCode,
    },
    response::IntoResponse,
    Json,
};
use serde::Deserialize;

use rpai_core::{speech, state::AppState};

use crate::api::ApiError;

const MAX_TTS_CHARS: usize = 600;

#[derive(Deserialize)]
pub struct TtsRequest {
    text: String,
}

pub async fn synthesize(
    State(state): State<AppState>,
    Json(request): Json<TtsRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let Some(module) = state.modules.speech() else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "No speech module is enabled (set JARVIS_TTS_URL or enable a speech module).",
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

    // One synthesis at a time: speech shares the CPU with the language model.
    let _permit = state
        .tts_permits
        .acquire()
        .await
        .map_err(ApiError::internal)?;
    let started = std::time::Instant::now();
    let audio = module.synthesize(&text).await.map_err(|error| {
        tracing::warn!(module = %module.info().name, %error, "speech synthesis failed");
        ApiError::bad_gateway("The speech service is unavailable.")
    })?;
    if !audio.starts_with(b"RIFF") {
        tracing::warn!(module = %module.info().name, bytes = audio.len(), "speech module did not return WAV audio");
        return Err(ApiError::bad_gateway(
            "The speech service returned unexpected data.",
        ));
    }

    tracing::info!(
        module = %module.info().name,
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

/// Whether the enabled speech module's backend answers. `None` when there
/// is no speech module or it cannot tell.
pub async fn reachable(state: &AppState) -> Option<bool> {
    state.modules.speech()?.speech_ready().await
}
