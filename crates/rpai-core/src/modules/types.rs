//! Types shared by the module system: the module interface, hook payloads
//! and power levels.

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Capability {
    /// Adds reference material to a chat turn (e.g. web search).
    Context,
    /// Turns text into WAV audio.
    Speech,
    /// Watches the device and recommends a power level.
    Monitor,
}

/// How hard the assistant may work. Ordered from least to most restrictive.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum PowerLevel {
    #[default]
    Normal,
    /// No background work, shorter answers.
    Reduced,
    /// No generation until conditions improve.
    Paused,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModuleInfo {
    pub name: String,
    pub version: String,
    pub description: String,
    pub capabilities: Vec<Capability>,
    /// `builtin` or `process`.
    pub kind: &'static str,
}

#[derive(Debug, Clone)]
pub struct ModuleError(pub String);

impl fmt::Display for ModuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ModuleError {}

impl ModuleError {
    pub fn unsupported(hook: &str) -> Self {
        Self(format!("module does not implement {hook}"))
    }
}

/// Progress a module reports while it works on a request.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum Progress {
    /// Assistant state for clients, e.g. `searching`.
    Status {
        state: String,
    },
    Log {
        message: String,
    },
}

pub type ProgressSink = UnboundedSender<Progress>;

#[derive(Debug, Clone, Serialize)]
pub struct ContextRequest {
    pub message: String,
    pub previous_user_message: Option<String>,
    /// Whether the user allows network lookups for this message.
    pub web_allowed: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Source {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub snippet: String,
}

/// A titled block of reference text added to the prompt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextSection {
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextReply {
    /// Short, loggable explanation (never message content).
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub section: Option<ContextSection>,
    #[serde(default)]
    pub sources: Vec<Source>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MonitorReport {
    #[serde(default)]
    pub level: PowerLevel,
    #[serde(default)]
    pub reason: Option<String>,
    /// Numeric readings for display, e.g. `{"package_c": 71.0}`.
    #[serde(default)]
    pub readings: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "lowercase")]
pub enum ModuleState {
    Ready,
    Running,
    Stopped,
    Failed(String),
}

/// The interface every module implements, built in or external.
/// Hooks a module does not provide keep the default implementation.
pub trait Module: Send + Sync {
    fn info(&self) -> &ModuleInfo;

    fn state(&self) -> ModuleState {
        ModuleState::Ready
    }

    fn context<'a>(
        &'a self,
        _request: &'a ContextRequest,
        _progress: &'a ProgressSink,
    ) -> BoxFuture<'a, Result<ContextReply, ModuleError>> {
        Box::pin(async { Err(ModuleError::unsupported("context")) })
    }

    fn synthesize<'a>(&'a self, _text: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ModuleError>> {
        Box::pin(async { Err(ModuleError::unsupported("speech")) })
    }

    /// Whether the speech backend currently answers. `None` if unknown.
    fn speech_ready(&self) -> BoxFuture<'_, Option<bool>> {
        Box::pin(async { None })
    }

    fn poll(&self) -> BoxFuture<'_, Result<MonitorReport, ModuleError>> {
        Box::pin(async { Err(ModuleError::unsupported("monitor")) })
    }

    /// Releases resources (stops processes) when the module is unloaded.
    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

impl ModuleInfo {
    pub fn has(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}

/// Simple hysteresis helper for monitors: a level is entered at `enter`
/// and only left once the value falls below `enter - margin`.
pub fn level_with_hysteresis(
    value: f64,
    previous: PowerLevel,
    reduced_at: f64,
    paused_at: f64,
    margin: f64,
) -> PowerLevel {
    if value >= paused_at || (previous == PowerLevel::Paused && value > paused_at - margin) {
        PowerLevel::Paused
    } else if value >= reduced_at
        || (previous >= PowerLevel::Reduced && value > reduced_at - margin)
    {
        PowerLevel::Reduced
    } else {
        PowerLevel::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hysteresis_avoids_flapping() {
        use PowerLevel::*;
        let step = |v, p| level_with_hysteresis(v, p, 85.0, 95.0, 7.0);
        assert_eq!(step(70.0, Normal), Normal);
        assert_eq!(step(86.0, Normal), Reduced);
        assert_eq!(step(82.0, Reduced), Reduced); // still above 78
        assert_eq!(step(77.0, Reduced), Normal);
        assert_eq!(step(96.0, Reduced), Paused);
        assert_eq!(step(90.0, Paused), Paused); // still above 88
        assert_eq!(step(87.0, Paused), Reduced);
        assert!(Paused > Reduced && Reduced > Normal);
    }
}
