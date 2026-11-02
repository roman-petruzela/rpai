//! `voice`: speech synthesis through a persistent Piper HTTP server.

use futures_util::future::BoxFuture;
use serde::Deserialize;
use std::time::{Duration, Instant};

use crate::modules::types::{Capability, Module, ModuleError, ModuleInfo};

const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct VoiceConfig {
    /// Base URL of the Piper server, e.g. `http://127.0.0.1:5000`.
    pub url: String,
    /// Synthesis path; `/synthesize` for current piper1-gpl.
    pub path: String,
    pub voice: Option<String>,
    pub timeout_secs: u64,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            path: "/synthesize".into(),
            voice: None,
            timeout_secs: 60,
        }
    }
}

pub struct VoiceModule {
    info: ModuleInfo,
    config: VoiceConfig,
    http: reqwest::Client,
}

impl VoiceModule {
    pub fn new(mut config: VoiceConfig, http: reqwest::Client) -> Self {
        config.url = crate::config::normalize_base_url(&config.url);
        config.path = format!("/{}", config.path.trim_start_matches('/'));
        Self {
            info: ModuleInfo {
                name: "voice".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                description: "Speaks answers using a local Piper TTS server.".into(),
                capabilities: vec![Capability::Speech],
                kind: "builtin",
            },
            config,
            http,
        }
    }
}

impl Module for VoiceModule {
    fn info(&self) -> &ModuleInfo {
        &self.info
    }

    fn synthesize<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ModuleError>> {
        Box::pin(async move {
            let mut body = serde_json::json!({ "text": text });
            if let Some(voice) = &self.config.voice {
                body["voice"] = serde_json::Value::String(voice.clone());
            }
            let started = Instant::now();
            let response = self
                .http
                .post(format!("{}{}", self.config.url, self.config.path))
                .timeout(Duration::from_secs(self.config.timeout_secs))
                .json(&body)
                .send()
                .await
                .map_err(|e| ModuleError(format!("Piper unavailable: {e}")))?;
            let status = response.status();
            if !status.is_success() {
                return Err(ModuleError(format!(
                    "Piper returned HTTP {}",
                    status.as_u16()
                )));
            }
            let audio = response
                .bytes()
                .await
                .map_err(|e| ModuleError(format!("Piper response incomplete: {e}")))?;
            tracing::debug!(
                audio_bytes = audio.len(),
                elapsed_ms = started.elapsed().as_millis(),
                "speech synthesized"
            );
            Ok(audio.to_vec())
        })
    }

    fn speech_ready(&self) -> BoxFuture<'_, Option<bool>> {
        Box::pin(async move {
            let result = self
                .http
                .get(format!("{}/voices", self.config.url))
                .timeout(HEALTH_TIMEOUT)
                .send()
                .await;
            Some(result.is_ok_and(|r| r.status().is_success()))
        })
    }
}
