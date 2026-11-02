//! Modules compiled into the core. Their behaviour can be tuned with a
//! `module.json` of `"kind": "builtin"` in the modules directory.

mod power;
mod resources;
mod search;
mod thermal;
mod voice;

use serde::de::DeserializeOwned;
use std::sync::Arc;

use super::types::Module;
use crate::config::TtsConfig;

use power::PowerModule;
use resources::ResourcesModule;
use search::SearchModule;
use thermal::ThermalModule;
use voice::{VoiceConfig, VoiceModule};

pub const NAMES: &[&str] = &["search", "voice", "thermal", "power", "resources"];

/// Core settings the built-in modules depend on.
#[derive(Clone)]
pub struct BuiltinEnv {
    pub http: reqwest::Client,
    pub web_search_enabled: bool,
    /// Voice settings from environment variables (`JARVIS_TTS_*`).
    pub tts: Option<TtsConfig>,
}

fn parse<T: DeserializeOwned + Default>(
    name: &str,
    config: Option<&serde_json::Value>,
) -> Result<T, String> {
    match config {
        None | Some(serde_json::Value::Null) => Ok(T::default()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|e| format!("module {name}: invalid config: {e}")),
    }
}

/// Creates a built-in module. `Ok(None)` means it is not available in this
/// configuration (search switched off, no voice server configured).
pub fn create(
    name: &str,
    config: Option<&serde_json::Value>,
    env: &BuiltinEnv,
) -> Result<Option<Arc<dyn Module>>, String> {
    Ok(Some(match name {
        "search" if !env.web_search_enabled => return Ok(None),
        "search" => Arc::new(SearchModule::new(env.http.clone())),
        "voice" => {
            let mut voice: VoiceConfig = parse(name, config)?;
            if let Some(tts) = &env.tts {
                if voice.url.is_empty() {
                    voice.url = tts.base_url.clone();
                    voice.path = tts.path.clone();
                    voice.voice = voice.voice.or_else(|| tts.voice.clone());
                    voice.timeout_secs = tts.timeout.as_secs();
                }
            }
            if voice.url.is_empty() {
                return Ok(None);
            }
            Arc::new(VoiceModule::new(voice, env.http.clone()))
        }
        "thermal" => Arc::new(ThermalModule::new(parse(name, config)?)),
        "power" => Arc::new(PowerModule::new(parse(name, config)?)),
        "resources" => Arc::new(ResourcesModule::new(parse(name, config)?)),
        other => return Err(format!("unknown built-in module {other:?}")),
    }))
}
