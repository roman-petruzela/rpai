//! Runtime configuration loaded from environment variables.

use std::{env, net::SocketAddr, path::PathBuf, str::FromStr, time::Duration};

#[derive(Clone, Debug)]
pub struct Config {
    pub bot_name: String,
    pub host_name: String,
    pub address: SocketAddr,
    pub api_token: Option<String>,
    pub database_path: String,
    pub ollama: OllamaConfig,
    pub history_limit: usize,
    pub web_search_enabled: bool,
    pub memory: MemoryConfig,
    pub tts: Option<TtsConfig>,
    pub modules: ModulesConfig,
}

#[derive(Clone, Debug)]
pub struct ModulesConfig {
    /// Directory with `*/module.json` manifests.
    pub dir: PathBuf,
    /// Writable per-module data, mounted as `/data` inside the sandbox.
    pub data_dir: PathBuf,
    /// Lets manifests opt out of the sandbox. Off by default.
    pub allow_unsandboxed: bool,
    pub governor_interval: Duration,
    /// How long a request waits for a paused device before giving up.
    pub max_pause_wait: Duration,
    /// Answer length limit while the power level is `reduced`.
    pub reduced_max_tokens: i32,
}

#[derive(Clone, Debug)]
pub struct OllamaConfig {
    pub base_url: String,
    pub chat_model: String,
    pub memory_model: String,
    pub embedding_model: String,
    pub keep_alive: String,
    pub num_ctx: Option<u32>,
    pub num_thread: Option<u32>,
    pub concurrency: usize,
    pub connect_timeout: Duration,
    /// Maximum silence between two reads of a response body. Prompt evaluation
    /// happens before the first byte arrives, so this must cover it.
    pub idle_timeout: Duration,
}

#[derive(Clone, Debug)]
pub struct MemoryConfig {
    pub auto_analysis: bool,
    pub idle_delay: Duration,
    pub queue_capacity: usize,
    pub recall_limit: usize,
}

#[derive(Clone, Debug)]
pub struct TtsConfig {
    /// Base URL of the Piper HTTP server, e.g. `http://127.0.0.1:5000`.
    pub base_url: String,
    /// Synthesis endpoint path; `/synthesize` for current piper1-gpl.
    pub path: String,
    pub voice: Option<String>,
    pub timeout: Duration,
}

#[derive(Debug)]
pub struct ConfigError(String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

fn var(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn parse<T: FromStr>(name: &str, default: T) -> Result<T, ConfigError> {
    match var(name) {
        Some(raw) => raw
            .parse()
            .map_err(|_| ConfigError(format!("{name} has an invalid value"))),
        None => Ok(default),
    }
}

fn parse_optional<T: FromStr>(name: &str) -> Result<Option<T>, ConfigError> {
    var(name)
        .map(|raw| {
            raw.parse()
                .map_err(|_| ConfigError(format!("{name} has an invalid value")))
        })
        .transpose()
}

fn parse_bool(name: &str, default: bool) -> Result<bool, ConfigError> {
    match var(name).map(|value| value.to_ascii_lowercase()) {
        None => Ok(default),
        Some(value) => match value.as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => Err(ConfigError(format!("{name} must be true or false"))),
        },
    }
}

fn seconds(name: &str, default: u64) -> Result<Duration, ConfigError> {
    parse(name, default).map(Duration::from_secs)
}

pub fn normalize_base_url(raw: &str) -> String {
    let url = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else {
        format!("http://{raw}")
    };
    url.trim_end_matches('/').to_string()
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        let chat_model = var("JARVIS_MODEL").unwrap_or_else(|| "llama3.1:8b".to_string());
        let concurrency: usize = parse("JARVIS_OLLAMA_CONCURRENCY", 1)?;
        if concurrency == 0 {
            return Err(ConfigError(
                "JARVIS_OLLAMA_CONCURRENCY must be at least 1".into(),
            ));
        }

        let ollama = OllamaConfig {
            base_url: normalize_base_url(
                &var("OLLAMA_HOST").unwrap_or_else(|| "http://127.0.0.1:11434".to_string()),
            ),
            memory_model: var("JARVIS_MEMORY_MODEL").unwrap_or_else(|| chat_model.clone()),
            chat_model,
            embedding_model: var("JARVIS_EMBED_MODEL")
                .unwrap_or_else(|| "nomic-embed-text".to_string()),
            keep_alive: var("JARVIS_KEEP_ALIVE").unwrap_or_else(|| "30m".to_string()),
            num_ctx: parse_optional("JARVIS_NUM_CTX")?,
            num_thread: parse_optional("JARVIS_NUM_THREAD")?,
            concurrency,
            connect_timeout: seconds("JARVIS_OLLAMA_CONNECT_TIMEOUT_SECS", 10)?,
            idle_timeout: seconds("JARVIS_OLLAMA_IDLE_TIMEOUT_SECS", 600)?,
        };

        let memory = MemoryConfig {
            auto_analysis: parse_bool("JARVIS_MEMORY_AUTO", true)?,
            idle_delay: seconds("JARVIS_MEMORY_IDLE_DELAY_SECS", 20)?,
            queue_capacity: parse("JARVIS_MEMORY_QUEUE", 16usize)?.max(1),
            recall_limit: parse("JARVIS_MEMORY_RECALL_LIMIT", 5usize)?.min(10),
        };

        let tts = var("JARVIS_TTS_URL")
            .map(|url| -> Result<TtsConfig, ConfigError> {
                let path = var("JARVIS_TTS_PATH").unwrap_or_else(|| "/synthesize".into());
                Ok(TtsConfig {
                    base_url: normalize_base_url(&url),
                    path: format!("/{}", path.trim_start_matches('/')),
                    voice: var("JARVIS_TTS_VOICE"),
                    timeout: seconds("JARVIS_TTS_TIMEOUT_SECS", 60)?,
                })
            })
            .transpose()?;

        Ok(Self {
            bot_name: var("RPAI_BOT_NAME").unwrap_or_else(|| "RPAI".to_string()),
            host_name: var("RPAI_HOST_NAME")
                .or_else(|| var("HOSTNAME"))
                .or_else(|| {
                    std::fs::read_to_string("/etc/hostname")
                        .ok()
                        .map(|h| h.trim().to_string())
                })
                .unwrap_or_else(|| "localhost".to_string()),
            address: parse("JARVIS_ADDR", SocketAddr::from(([0, 0, 0, 0], 3000)))?,
            api_token: var("JARVIS_API_TOKEN"),
            database_path: var("JARVIS_DB_PATH").unwrap_or_else(|| "rpai.db".to_string()),
            ollama,
            history_limit: parse("JARVIS_HISTORY_LIMIT", 10usize)?.clamp(2, 50),
            web_search_enabled: parse_bool("JARVIS_WEB_SEARCH", true)?,
            memory,
            tts,
            modules: ModulesConfig {
                dir: PathBuf::from(var("JARVIS_MODULES_DIR").unwrap_or_else(|| "modules".into())),
                data_dir: PathBuf::from(
                    var("JARVIS_MODULE_DATA_DIR").unwrap_or_else(|| "module-data".into()),
                ),
                allow_unsandboxed: parse_bool("JARVIS_MODULES_ALLOW_UNSANDBOXED", false)?,
                governor_interval: seconds("JARVIS_GOVERNOR_INTERVAL_SECS", 5)?
                    .max(Duration::from_secs(1)),
                max_pause_wait: seconds("JARVIS_GOVERNOR_MAX_WAIT_SECS", 180)?,
                reduced_max_tokens: parse("JARVIS_REDUCED_MAX_TOKENS", 300i32)?.max(32),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_base_url;

    #[test]
    fn normalizes_hosts() {
        assert_eq!(normalize_base_url("0.0.0.0:11434"), "http://0.0.0.0:11434");
        assert_eq!(normalize_base_url("http://x:1/"), "http://x:1");
    }
}
