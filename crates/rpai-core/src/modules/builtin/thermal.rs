//! `thermal`: watches CPU temperature and slows the assistant down before
//! the device overheats.
//!
//! Prefers the `coretemp` "Package id 0" sensor and falls back to the
//! hottest thermal zone. The dedicated GPU is deliberately not queried:
//! `nvidia-smi` would wake a runtime-suspended GPU and waste power.

use futures_util::future::BoxFuture;
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use crate::modules::types::{
    level_with_hysteresis, Capability, Module, ModuleError, ModuleInfo, MonitorReport, PowerLevel,
};

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ThermalConfig {
    /// Background work stops and answers get shorter from here.
    pub reduced_c: f64,
    /// Generation stops until the device cools down.
    pub paused_c: f64,
    /// A level is left only after cooling this far below its threshold.
    pub margin_c: f64,
    pub sys_root: PathBuf,
}

impl Default for ThermalConfig {
    fn default() -> Self {
        Self {
            reduced_c: 85.0,
            paused_c: 95.0,
            margin_c: 7.0,
            sys_root: PathBuf::from("/sys"),
        }
    }
}

pub struct ThermalModule {
    info: ModuleInfo,
    config: ThermalConfig,
    previous: Mutex<PowerLevel>,
}

impl ThermalModule {
    pub fn new(config: ThermalConfig) -> Self {
        Self {
            info: ModuleInfo {
                name: "thermal".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                description: "Reduces or pauses work when the CPU runs hot.".into(),
                capabilities: vec![Capability::Monitor],
                kind: "builtin",
            },
            config,
            previous: Mutex::new(PowerLevel::Normal),
        }
    }
}

fn read_millidegrees(path: &Path) -> Option<f64> {
    let raw = std::fs::read_to_string(path).ok()?;
    let value: f64 = raw.trim().parse().ok()?;
    (value > 0.0).then_some(value / 1000.0)
}

/// Returns (package temperature, hottest core) in °C.
fn read_temperatures(sys_root: &Path) -> Option<(f64, f64)> {
    let mut package = None;
    let mut hottest: Option<f64> = None;

    if let Ok(entries) = std::fs::read_dir(sys_root.join("class/hwmon")) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !std::fs::read_to_string(dir.join("name")).is_ok_and(|n| n.trim() == "coretemp") {
                continue;
            }
            for index in 1..=32 {
                let Some(value) = read_millidegrees(&dir.join(format!("temp{index}_input"))) else {
                    continue;
                };
                let label = std::fs::read_to_string(dir.join(format!("temp{index}_label")))
                    .unwrap_or_default();
                if label.starts_with("Package") {
                    package = Some(value);
                }
                hottest = Some(hottest.map_or(value, |h| h.max(value)));
            }
        }
    }

    if hottest.is_none() {
        if let Ok(entries) = std::fs::read_dir(sys_root.join("class/thermal")) {
            for entry in entries.flatten() {
                if let Some(value) = read_millidegrees(&entry.path().join("temp")) {
                    hottest = Some(hottest.map_or(value, |h| h.max(value)));
                }
            }
        }
    }
    let hottest = hottest?;
    Some((package.unwrap_or(hottest), hottest))
}

impl Module for ThermalModule {
    fn info(&self) -> &ModuleInfo {
        &self.info
    }

    fn poll(&self) -> BoxFuture<'_, Result<MonitorReport, ModuleError>> {
        Box::pin(async move {
            let root = self.config.sys_root.clone();
            let (package, hottest) = tokio::task::spawn_blocking(move || read_temperatures(&root))
                .await
                .map_err(|e| ModuleError(e.to_string()))?
                .ok_or_else(|| ModuleError("no temperature sensor found".into()))?;

            let c = &self.config;
            let mut previous = self
                .previous
                .lock()
                .map_err(|_| ModuleError("state poisoned".into()))?;
            let level =
                level_with_hysteresis(hottest, *previous, c.reduced_c, c.paused_c, c.margin_c);
            *previous = level;
            let reason = match level {
                PowerLevel::Normal => None,
                PowerLevel::Reduced => Some(format!("CPU is hot ({hottest:.0} °C)")),
                PowerLevel::Paused => {
                    Some(format!("CPU is too hot ({hottest:.0} °C); cooling down"))
                }
            };
            Ok(MonitorReport {
                level,
                reason,
                readings: [
                    ("package_c".to_string(), package),
                    ("hottest_c".to_string(), hottest),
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

    fn fake_sys(temp_c: u32) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("jarvis-thermal-{}-{temp_c}", std::process::id()));
        let hwmon = root.join("class/hwmon/hwmon2");
        std::fs::create_dir_all(&hwmon).unwrap();
        std::fs::write(hwmon.join("name"), "coretemp\n").unwrap();
        std::fs::write(hwmon.join("temp1_label"), "Package id 0\n").unwrap();
        std::fs::write(hwmon.join("temp1_input"), format!("{}\n", temp_c * 1000)).unwrap();
        std::fs::write(hwmon.join("temp2_label"), "Core 0\n").unwrap();
        std::fs::write(
            hwmon.join("temp2_input"),
            format!("{}\n", (temp_c + 2) * 1000),
        )
        .unwrap();
        root
    }

    #[tokio::test]
    async fn reports_levels_from_coretemp() {
        for (temp, expected) in [
            (60, PowerLevel::Normal),
            (86, PowerLevel::Reduced),
            (96, PowerLevel::Paused),
        ] {
            let root = fake_sys(temp);
            let module = ThermalModule::new(ThermalConfig {
                sys_root: root.clone(),
                ..Default::default()
            });
            let report = module.poll().await.unwrap();
            assert_eq!(report.level, expected, "{temp} °C");
            assert_eq!(report.readings["package_c"], temp as f64);
            assert_eq!(report.readings["hottest_c"], temp as f64 + 2.0);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn missing_sensors_are_an_error() {
        let module = ThermalModule::new(ThermalConfig {
            sys_root: PathBuf::from("/nonexistent"),
            ..Default::default()
        });
        assert!(module.poll().await.is_err());
    }
}
