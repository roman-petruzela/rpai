//! `resources`: avoids memory exhaustion while a large model is loaded.

use futures_util::future::BoxFuture;
use serde::Deserialize;
use std::{path::PathBuf, sync::Mutex};

use crate::modules::types::{
    level_with_hysteresis, Capability, Module, ModuleError, ModuleInfo, MonitorReport, PowerLevel,
};

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ResourcesConfig {
    pub reduced_below_mb: f64,
    pub paused_below_mb: f64,
    pub margin_mb: f64,
    pub proc_root: PathBuf,
}

impl Default for ResourcesConfig {
    fn default() -> Self {
        Self {
            reduced_below_mb: 1024.0,
            paused_below_mb: 400.0,
            margin_mb: 256.0,
            proc_root: PathBuf::from("/proc"),
        }
    }
}

pub struct ResourcesModule {
    info: ModuleInfo,
    config: ResourcesConfig,
    previous: Mutex<PowerLevel>,
}

impl ResourcesModule {
    pub fn new(config: ResourcesConfig) -> Self {
        Self {
            info: ModuleInfo {
                name: "resources".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                description: "Pauses work when available memory runs low.".into(),
                capabilities: vec![Capability::Monitor],
                kind: "builtin",
            },
            config,
            previous: Mutex::new(PowerLevel::Normal),
        }
    }
}

/// Returns (available, total) memory in MiB.
fn read_memory(meminfo: &str) -> Option<(f64, f64)> {
    let field = |name: &str| -> Option<f64> {
        meminfo
            .lines()
            .find(|line| line.starts_with(name))?
            .split_whitespace()
            .nth(1)?
            .parse::<f64>()
            .ok()
            .map(|kib| kib / 1024.0)
    };
    Some((field("MemAvailable:")?, field("MemTotal:")?))
}

impl Module for ResourcesModule {
    fn info(&self) -> &ModuleInfo {
        &self.info
    }

    fn poll(&self) -> BoxFuture<'_, Result<MonitorReport, ModuleError>> {
        Box::pin(async move {
            let path = self.config.proc_root.join("meminfo");
            let text = tokio::fs::read_to_string(&path)
                .await
                .map_err(|e| ModuleError(format!("{}: {e}", path.display())))?;
            let (available, total) = read_memory(&text)
                .ok_or_else(|| ModuleError("meminfo lacks memory fields".into()))?;

            // Hysteresis on "missing" memory so the levels behave like the
            // temperature thresholds (higher value = worse).
            let c = &self.config;
            let shortage = -available;
            let mut previous = self
                .previous
                .lock()
                .map_err(|_| ModuleError("state poisoned".into()))?;
            let level = level_with_hysteresis(
                shortage,
                *previous,
                -c.reduced_below_mb,
                -c.paused_below_mb,
                c.margin_mb,
            );
            *previous = level;
            let reason = (level != PowerLevel::Normal)
                .then(|| format!("low memory ({available:.0} MiB available)"));
            Ok(MonitorReport {
                level,
                reason,
                readings: [
                    ("available_mb".to_string(), available.round()),
                    ("total_mb".to_string(), total.round()),
                ]
                .into_iter()
                .collect(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn level_for(available_kib: u64, previous: PowerLevel) -> PowerLevel {
        let root =
            std::env::temp_dir().join(format!("jarvis-mem-{}-{available_kib}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("meminfo"),
            format!(
                "MemTotal:       12000000 kB\nMemFree: 1 kB\nMemAvailable:   {available_kib} kB\n"
            ),
        )
        .unwrap();
        let module = ResourcesModule::new(ResourcesConfig {
            proc_root: root.clone(),
            ..Default::default()
        });
        *module.previous.lock().unwrap() = previous;
        let level = module.poll().await.unwrap().level;
        std::fs::remove_dir_all(root).unwrap();
        level
    }

    #[tokio::test]
    async fn levels_follow_available_memory() {
        assert_eq!(
            level_for(8_000_000, PowerLevel::Normal).await,
            PowerLevel::Normal
        );
        assert_eq!(
            level_for(900 * 1024, PowerLevel::Normal).await,
            PowerLevel::Reduced
        );
        assert_eq!(
            level_for(300 * 1024, PowerLevel::Normal).await,
            PowerLevel::Paused
        );
        // 1100 MiB is above the reduced threshold but within the margin.
        assert_eq!(
            level_for(1100 * 1024, PowerLevel::Reduced).await,
            PowerLevel::Reduced
        );
        assert_eq!(
            level_for(1400 * 1024, PowerLevel::Reduced).await,
            PowerLevel::Normal
        );
    }
}
