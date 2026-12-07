//! Runtime configuration: `~/.config/rpai/config.toml` plus `RPAI_*` overrides.

use std::{
    collections::BTreeMap,
    env,
    net::SocketAddr,
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

#[derive(Clone)]
pub struct Config {
    pub bot_name: String,
    pub host_name: String,
    pub user_name: String,
    /// UI language, `en` or `cs`.
    pub language: String,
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
    pub agent_model: String,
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

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("bot_name", &self.bot_name)
            .field("address", &self.address)
            .field("api_token", &self.api_token.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct ConfigError(String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// Settings come from the config file, overridden by `RPAI_*` environment
/// variables. A key like `ollama.host` maps to `RPAI_OLLAMA_HOST`.
#[derive(Default, Clone, Debug)]
pub struct Source {
    file: BTreeMap<String, String>,
}

fn flatten(prefix: &str, value: &toml::Value, out: &mut BTreeMap<String, String>) {
    match value {
        toml::Value::Table(table) => {
            for (key, inner) in table {
                let name = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten(&name, inner, out);
            }
        }
        toml::Value::String(text) => {
            out.insert(prefix.to_string(), text.clone());
        }
        toml::Value::Integer(n) => {
            out.insert(prefix.to_string(), n.to_string());
        }
        toml::Value::Float(n) => {
            out.insert(prefix.to_string(), n.to_string());
        }
        toml::Value::Boolean(b) => {
            out.insert(prefix.to_string(), b.to_string());
        }
        _ => {}
    }
}

pub fn env_name(key: &str) -> String {
    format!("RPAI_{}", key.to_ascii_uppercase().replace('.', "_"))
}

impl Source {
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        let table: toml::Table = toml::from_str(text)
            .map_err(|error| ConfigError(format!("invalid config file: {error}")))?;
        let value = toml::Value::Table(table);
        let mut file = BTreeMap::new();
        flatten("", &value, &mut file);
        Ok(Self { file })
    }

    /// Reads the config file if it exists; a missing file means defaults.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(ConfigError(format!(
                "cannot read {}: {error}",
                path.display()
            ))),
        }
    }

    fn var(&self, key: &str) -> Option<String> {
        env::var(env_name(key))
            .ok()
            .or_else(|| self.file.get(key).cloned())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    }

    fn parse<T: FromStr>(&self, key: &str, default: T) -> Result<T, ConfigError> {
        match self.var(key) {
            Some(raw) => raw
                .parse()
                .map_err(|_| ConfigError(format!("{key} has an invalid value"))),
            None => Ok(default),
        }
    }

    fn parse_optional<T: FromStr>(&self, key: &str) -> Result<Option<T>, ConfigError> {
        self.var(key)
            .map(|raw| {
                raw.parse()
                    .map_err(|_| ConfigError(format!("{key} has an invalid value")))
            })
            .transpose()
    }

    fn parse_bool(&self, key: &str, default: bool) -> Result<bool, ConfigError> {
        match self.var(key).map(|value| value.to_ascii_lowercase()) {
            None => Ok(default),
            Some(value) => match value.as_str() {
                "1" | "true" | "yes" | "on" => Ok(true),
                "0" | "false" | "no" | "off" => Ok(false),
                _ => Err(ConfigError(format!("{key} must be true or false"))),
            },
        }
    }

    fn seconds(&self, key: &str, default: u64) -> Result<Duration, ConfigError> {
        self.parse(key, default).map(Duration::from_secs)
    }
}

/// `~/.config/rpai` (or `$XDG_CONFIG_HOME/rpai`).
pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

/// `~/.local/share/rpai` (or `$XDG_DATA_HOME/rpai`).
pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
}

fn xdg(variable: &str, fallback: &str) -> PathBuf {
    let base = env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(fallback)))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("rpai")
}

/// Pre-v2 setups kept `modules/` and `module-data/` in the working directory.
/// Keep using them when they exist and the new location does not.
fn default_dir(local: &str, standard: PathBuf) -> PathBuf {
    let local = PathBuf::from(local);
    if !standard.exists() && local.is_dir() {
        local
    } else {
        standard
    }
}

pub fn config_file_path() -> PathBuf {
    env::var_os("RPAI_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| config_dir().join("config.toml"))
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
    /// Loads the config file (see [`config_file_path`]) and applies environment overrides.
    pub fn load() -> Result<Self, ConfigError> {
        Self::from_source(&Source::load(&config_file_path())?)
    }

    pub fn from_source(source: &Source) -> Result<Self, ConfigError> {
        let chat_model = source
            .var("models.chat")
            .unwrap_or_else(|| "llama3.1:8b".to_string());
        let concurrency: usize = source.parse("ollama.concurrency", 1)?;
        if concurrency == 0 {
            return Err(ConfigError("ollama.concurrency must be at least 1".into()));
        }

        let ollama = OllamaConfig {
            base_url: normalize_base_url(
                &source
                    .var("ollama.host")
                    .or_else(|| env::var("OLLAMA_HOST").ok())
                    .unwrap_or_else(|| "http://127.0.0.1:11434".to_string()),
            ),
            memory_model: source
                .var("models.curator")
                .unwrap_or_else(|| chat_model.clone()),
            agent_model: source
                .var("models.agent")
                .unwrap_or_else(|| chat_model.clone()),
            chat_model,
            embedding_model: source
                .var("models.embeddings")
                .unwrap_or_else(|| "nomic-embed-text".to_string()),
            keep_alive: source
                .var("ollama.keep_alive")
                .unwrap_or_else(|| "30m".to_string()),
            num_ctx: source.parse_optional("ollama.num_ctx")?,
            num_thread: source.parse_optional("ollama.num_thread")?,
            concurrency,
            connect_timeout: source.seconds("ollama.connect_timeout_secs", 10)?,
            idle_timeout: source.seconds("ollama.idle_timeout_secs", 600)?,
        };

        let memory = MemoryConfig {
            auto_analysis: source.parse_bool("memory.auto", true)?,
            idle_delay: source.seconds("memory.idle_delay_secs", 20)?,
            queue_capacity: source.parse("memory.queue", 16usize)?.max(1),
            recall_limit: source.parse("memory.recall_limit", 5usize)?.min(10),
        };

        let tts = source
            .var("tts.url")
            .map(|url| -> Result<TtsConfig, ConfigError> {
                let path = source
                    .var("tts.path")
                    .unwrap_or_else(|| "/synthesize".into());
                Ok(TtsConfig {
                    base_url: normalize_base_url(&url),
                    path: format!("/{}", path.trim_start_matches('/')),
                    voice: source.var("tts.voice"),
                    timeout: source.seconds("tts.timeout_secs", 60)?,
                })
            })
            .transpose()?;

        let data = data_dir();
        let path_or =
            |key: &str, default: PathBuf| source.var(key).map(PathBuf::from).unwrap_or(default);

        Ok(Self {
            bot_name: source
                .var("general.bot_name")
                .unwrap_or_else(|| "RPAI".to_string()),
            user_name: source
                .var("general.user_name")
                .unwrap_or_else(|| "user".to_string()),
            language: source
                .var("general.language")
                .unwrap_or_else(|| "en".to_string()),
            host_name: source
                .var("general.host_name")
                .or_else(|| env::var("HOSTNAME").ok())
                .or_else(|| {
                    std::fs::read_to_string("/etc/hostname")
                        .ok()
                        .map(|h| h.trim().to_string())
                })
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| "localhost".to_string()),
            address: source.parse("server.addr", SocketAddr::from(([127, 0, 0, 1], 3000)))?,
            api_token: source.var("server.token"),
            database_path: path_or("paths.database", data.join("rpai.db"))
                .to_string_lossy()
                .into_owned(),
            ollama,
            history_limit: source.parse("chat.history_limit", 10usize)?.clamp(2, 50),
            web_search_enabled: source.parse_bool("web_search", true)?,
            memory,
            tts,
            modules: ModulesConfig {
                dir: path_or(
                    "paths.modules",
                    default_dir("modules", config_dir().join("modules")),
                ),
                data_dir: path_or(
                    "paths.module_data",
                    default_dir("module-data", data.join("module-data")),
                ),
                allow_unsandboxed: source.parse_bool("modules.allow_unsandboxed", false)?,
                governor_interval: source
                    .seconds("modules.governor_interval_secs", 5)?
                    .max(Duration::from_secs(1)),
                max_pause_wait: source.seconds("modules.governor_max_wait_secs", 180)?,
                reduced_max_tokens: source.parse("modules.reduced_max_tokens", 300i32)?.max(32),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_hosts() {
        assert_eq!(normalize_base_url("0.0.0.0:11434"), "http://0.0.0.0:11434");
        assert_eq!(normalize_base_url("http://x:1/"), "http://x:1");
    }

    #[test]
    fn file_values_and_defaults() {
        let source = Source::from_toml(
            "[general]\nbot_name = \"Jeeves\"\n[models]\nchat = \"m:1b\"\n[server]\naddr = \"127.0.0.1:4000\"\n",
        )
        .expect("toml");
        let config = Config::from_source(&source).expect("config");
        assert_eq!(config.bot_name, "Jeeves");
        assert_eq!(config.ollama.chat_model, "m:1b");
        assert_eq!(config.ollama.agent_model, "m:1b");
        assert_eq!(config.address.port(), 4000);
        assert!(config.address.ip().is_loopback());
        assert_eq!(config.language, "en");
    }

    #[test]
    fn invalid_value_is_reported() {
        let source = Source::from_toml("[ollama]\nconcurrency = 0\n").expect("toml");
        assert!(Config::from_source(&source).is_err());
        assert!(Source::from_toml("not = [valid").is_err());
    }

    #[test]
    fn env_names() {
        assert_eq!(env_name("ollama.host"), "RPAI_OLLAMA_HOST");
    }
}
