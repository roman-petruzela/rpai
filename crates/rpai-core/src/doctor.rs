//! Environment checks behind `rpai doctor` and the first-run wizard.

use std::{net::TcpListener, path::Path, time::Duration};

use serde_json::{json, Value};

use crate::config::Config;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Clone, Debug)]
pub struct Check {
    pub name: String,
    pub level: Level,
    pub detail: String,
    /// What to do when the check is not OK.
    pub hint: Option<String>,
}

impl Check {
    fn ok(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            level: Level::Ok,
            detail: detail.into(),
            hint: None,
        }
    }

    fn warn(name: &str, detail: impl Into<String>, hint: &str) -> Self {
        Self {
            name: name.into(),
            level: Level::Warn,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }

    fn fail(name: &str, detail: impl Into<String>, hint: &str) -> Self {
        Self {
            name: name.into(),
            level: Level::Fail,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }
}

/// Models installed in Ollama, or an error text.
pub async fn installed_models(http: &reqwest::Client, host: &str) -> Result<Vec<String>, String> {
    let response = http
        .get(format!("{host}/api/tags"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let body: Value = response.json().await.map_err(|e| e.to_string())?;
    Ok(body["models"]
        .as_array()
        .map(|models| {
            models
                .iter()
                .filter_map(|m| m["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

/// Generation speed of `model` in tokens per second, measured on a short prompt.
pub async fn benchmark(http: &reqwest::Client, host: &str, model: &str) -> Result<f64, String> {
    let response = http
        .post(format!("{host}/api/generate"))
        .timeout(Duration::from_secs(300))
        .json(&json!({
            "model": model,
            "prompt": "Count from one to thirty in words.",
            "stream": false,
            "options": { "num_predict": 48, "temperature": 0 }
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let body: Value = response.json().await.map_err(|e| e.to_string())?;
    let count = body["eval_count"].as_f64().unwrap_or(0.0);
    let nanos = body["eval_duration"].as_f64().unwrap_or(0.0);
    if count > 0.0 && nanos > 0.0 {
        Ok(count / (nanos / 1e9))
    } else {
        Err("model returned no timing data".into())
    }
}

fn docker_available() -> bool {
    std::process::Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn writable_dir(path: &Path) -> bool {
    if std::fs::create_dir_all(path).is_err() {
        return false;
    }
    let probe = path.join(".rpai-write-test");
    let ok = std::fs::write(&probe, b"x").is_ok();
    let _ = std::fs::remove_file(probe);
    ok
}

/// Runs every check. `bench` also measures model speed (slow on CPU-only hosts).
pub async fn run(config: &Config, bench: bool) -> Vec<Check> {
    let mut checks = Vec::new();
    let http = reqwest::Client::new();

    let config_path = crate::config::config_file_path();
    if config_path.exists() {
        checks.push(Check::ok("config", config_path.display().to_string()));
    } else {
        checks.push(Check::warn(
            "config",
            format!("{} not found, using defaults", config_path.display()),
            "Run `rpai init` to create it.",
        ));
    }

    let data = crate::config::data_dir();
    if writable_dir(&data) {
        checks.push(Check::ok("data dir", data.display().to_string()));
    } else {
        checks.push(Check::fail(
            "data dir",
            format!("{} is not writable", data.display()),
            "Fix the permissions or set RPAI_PATHS_DATABASE.",
        ));
    }

    checks.extend(legacy_check(config));

    let host = &config.ollama.base_url;
    match installed_models(&http, host).await {
        Err(error) => checks.push(Check::fail(
            "ollama",
            format!("{host} unreachable ({error})"),
            "Start it with `ollama serve` or set ollama.host in the config.",
        )),
        Ok(models) => {
            checks.push(Check::ok(
                "ollama",
                format!("{host}, {} models installed", models.len()),
            ));
            let wanted = [
                ("chat model", &config.ollama.chat_model),
                ("curator model", &config.ollama.memory_model),
                ("agent model", &config.ollama.agent_model),
                ("embedding model", &config.ollama.embedding_model),
            ];
            let mut seen = Vec::new();
            for (label, model) in wanted {
                if seen.contains(&model) {
                    continue;
                }
                seen.push(model);
                let present = models
                    .iter()
                    .any(|m| m == model || m.strip_suffix(":latest") == Some(model.as_str()));
                if present {
                    checks.push(Check::ok(label, model.as_str()));
                } else {
                    checks.push(Check::fail(
                        label,
                        format!("{model} is not installed"),
                        &format!("Run `ollama pull {model}`."),
                    ));
                }
            }
            if bench {
                match benchmark(&http, host, &config.ollama.chat_model).await {
                    Ok(tps) if tps >= 3.0 => checks.push(Check::ok(
                        "speed",
                        format!("{} runs at {tps:.1} tok/s", config.ollama.chat_model),
                    )),
                    Ok(tps) => checks.push(Check::warn(
                        "speed",
                        format!("{} runs at {tps:.1} tok/s", config.ollama.chat_model),
                        "That is slow; try a smaller model for the agent role.",
                    )),
                    Err(error) => checks.push(Check::warn(
                        "speed",
                        format!("benchmark failed ({error})"),
                        "Make sure the chat model is installed.",
                    )),
                }
            }
        }
    }

    if docker_available() {
        checks.push(Check::ok("docker", "daemon reachable"));
    } else {
        checks.push(Check::warn(
            "docker",
            "daemon not reachable",
            "Start docker for the shell sandbox, or disable the sandbox in the config.",
        ));
    }

    let addr = config.address;
    match TcpListener::bind(addr) {
        Ok(_) => checks.push(Check::ok("port", format!("{addr} is free"))),
        Err(_) => checks.push(Check::warn(
            "port",
            format!("{addr} is in use"),
            "Is rpai already running? Otherwise change server.addr.",
        )),
    }

    if !addr.ip().is_loopback() && config.api_token.is_none() {
        checks.push(Check::fail(
            "auth",
            "listening on the network without a token",
            "Set server.token or bind to 127.0.0.1.",
        ));
    }
    checks
}

/// Warns when a pre-v2 `./rpai.db` holds data that the v2 database lacks.
fn legacy_check(config: &Config) -> Option<Check> {
    let legacy = Path::new("rpai.db");
    if !legacy.exists() {
        return None;
    }
    let target = Path::new(&config.database_path);
    let (old_memories, _) = crate::db::row_counts(legacy).ok()?;
    if old_memories == 0 {
        return None;
    }
    let (new_memories, new_entities) = if target.exists() {
        crate::db::row_counts(target).unwrap_or((0, 0))
    } else {
        (0, 0)
    };
    if i64::max(new_memories, new_entities) >= old_memories {
        return None;
    }
    Some(Check::warn(
        "legacy data",
        format!(
            "./rpai.db has {old_memories} memories, {} has fewer",
            target.display()
        ),
        "Run `rpai init` and accept the import, or `rpai import <path>`.",
    ))
}
