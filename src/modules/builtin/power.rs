//! `power`: protects against running the battery flat under load.
//!
//! On battery, background work stops. Below a low-battery threshold,
//! generation pauses until the charger is connected. A charger that keeps
//! dropping out (the adapter cutting out under load) also reduces work.

use futures_util::future::BoxFuture;
use serde::Deserialize;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::modules::types::{
    Capability, Module, ModuleError, ModuleInfo, MonitorReport, PowerLevel,
};

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PowerConfig {
    pub low_battery_pct: f64,
    /// Battery must recover this far above the threshold to resume.
    pub margin_pct: f64,
    /// Charger drop-outs within `flap_window_secs` that count as unstable.
    pub flap_count: usize,
    pub flap_window_secs: u64,
    pub sys_root: PathBuf,
}

impl Default for PowerConfig {
    fn default() -> Self {
        Self {
            low_battery_pct: 25.0,
            margin_pct: 5.0,
            flap_count: 2,
            flap_window_secs: 1800,
            sys_root: PathBuf::from("/sys"),
        }
    }
}

#[derive(Debug, Default)]
struct Supply {
    ac_online: Option<bool>,
    battery_pct: Option<f64>,
}

fn read_supply(sys_root: &Path) -> Supply {
    let mut supply = Supply::default();
    let Ok(entries) = std::fs::read_dir(sys_root.join("class/power_supply")) else {
        return supply;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        let kind = std::fs::read_to_string(dir.join("type")).unwrap_or_default();
        let read = |file: &str| std::fs::read_to_string(dir.join(file)).ok();
        match kind.trim() {
            "Mains" => {
                if let Some(online) = read("online") {
                    supply.ac_online =
                        Some(supply.ac_online.unwrap_or(false) || online.trim() == "1");
                }
            }
            "Battery" => {
                if let Some(value) = read("capacity").and_then(|c| c.trim().parse().ok()) {
                    supply.battery_pct = Some(value);
                }
            }
            _ => {}
        }
    }
    supply
}

struct State {
    last_ac: Option<bool>,
    dropouts: VecDeque<Instant>,
    paused: bool,
}

pub struct PowerModule {
    info: ModuleInfo,
    config: PowerConfig,
    state: Mutex<State>,
}

impl PowerModule {
    pub fn new(config: PowerConfig) -> Self {
        Self {
            info: ModuleInfo {
                name: "power".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                description: "Saves the battery and pauses work before it runs flat.".into(),
                capabilities: vec![Capability::Monitor],
                kind: "builtin",
            },
            config,
            state: Mutex::new(State {
                last_ac: None,
                dropouts: VecDeque::new(),
                paused: false,
            }),
        }
    }

    fn evaluate(&self, supply: &Supply, now: Instant) -> Result<MonitorReport, ModuleError> {
        let c = &self.config;
        let mut state = self
            .state
            .lock()
            .map_err(|_| ModuleError("state poisoned".into()))?;

        if let (Some(true), Some(false)) = (state.last_ac, supply.ac_online) {
            state.dropouts.push_back(now);
        }
        state.last_ac = supply.ac_online.or(state.last_ac);
        let window = Duration::from_secs(c.flap_window_secs);
        while state
            .dropouts
            .front()
            .is_some_and(|t| now.duration_since(*t) > window)
        {
            state.dropouts.pop_front();
        }

        let mut readings = std::collections::BTreeMap::new();
        if let Some(pct) = supply.battery_pct {
            readings.insert("battery_pct".into(), pct);
        }
        if let Some(online) = supply.ac_online {
            readings.insert("ac_online".into(), if online { 1.0 } else { 0.0 });
        }
        readings.insert("charger_dropouts".into(), state.dropouts.len() as f64);

        let on_battery = supply.ac_online == Some(false);
        let (level, reason) = match (on_battery, supply.battery_pct) {
            (true, Some(pct))
                if pct <= c.low_battery_pct
                    || (state.paused && pct < c.low_battery_pct + c.margin_pct) =>
            {
                state.paused = true;
                (
                    PowerLevel::Paused,
                    Some(format!("battery low ({pct:.0} %) and charger disconnected")),
                )
            }
            (true, pct) => {
                state.paused = false;
                let pct = pct.map(|p| format!(" ({p:.0} %)")).unwrap_or_default();
                (
                    PowerLevel::Reduced,
                    Some(format!("running on battery{pct}")),
                )
            }
            _ if state.dropouts.len() >= c.flap_count => {
                state.paused = false;
                (
                    PowerLevel::Reduced,
                    Some(format!(
                        "charger dropped out {} times recently",
                        state.dropouts.len()
                    )),
                )
            }
            _ => {
                state.paused = false;
                (PowerLevel::Normal, None)
            }
        };
        Ok(MonitorReport {
            level,
            reason,
            readings,
        })
    }
}

impl Module for PowerModule {
    fn info(&self) -> &ModuleInfo {
        &self.info
    }

    fn poll(&self) -> BoxFuture<'_, Result<MonitorReport, ModuleError>> {
        Box::pin(async move {
            let root = self.config.sys_root.clone();
            let supply = tokio::task::spawn_blocking(move || read_supply(&root))
                .await
                .map_err(|e| ModuleError(e.to_string()))?;
            self.evaluate(&supply, Instant::now())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supply(ac: bool, pct: f64) -> Supply {
        Supply {
            ac_online: Some(ac),
            battery_pct: Some(pct),
        }
    }

    #[test]
    fn battery_levels_with_hysteresis() {
        let module = PowerModule::new(PowerConfig::default());
        let now = Instant::now();
        assert_eq!(
            module.evaluate(&supply(true, 50.0), now).unwrap().level,
            PowerLevel::Normal
        );
        assert_eq!(
            module.evaluate(&supply(false, 50.0), now).unwrap().level,
            PowerLevel::Reduced
        );
        assert_eq!(
            module.evaluate(&supply(false, 20.0), now).unwrap().level,
            PowerLevel::Paused
        );
        // Still paused until the battery recovers past threshold + margin.
        assert_eq!(
            module.evaluate(&supply(false, 27.0), now).unwrap().level,
            PowerLevel::Paused
        );
        assert_eq!(
            module.evaluate(&supply(false, 31.0), now).unwrap().level,
            PowerLevel::Reduced
        );
        // Charger back; a single drop-out is below the instability limit.
        assert_eq!(
            module.evaluate(&supply(true, 20.0), now).unwrap().level,
            PowerLevel::Normal
        );
    }

    #[test]
    fn unstable_charger_reduces_work() {
        let module = PowerModule::new(PowerConfig::default());
        let now = Instant::now();
        for _ in 0..2 {
            module.evaluate(&supply(true, 80.0), now).unwrap();
            module.evaluate(&supply(false, 80.0), now).unwrap();
        }
        let report = module.evaluate(&supply(true, 80.0), now).unwrap();
        assert_eq!(report.level, PowerLevel::Reduced);
        assert!(report
            .reason
            .unwrap()
            .contains("charger dropped out 2 times"));
        let later = now + Duration::from_secs(3600);
        assert_eq!(
            module.evaluate(&supply(true, 80.0), later).unwrap().level,
            PowerLevel::Normal
        );
    }

    #[test]
    fn desktop_without_battery_is_normal() {
        let module = PowerModule::new(PowerConfig::default());
        let report = module.evaluate(&Supply::default(), Instant::now()).unwrap();
        assert_eq!(report.level, PowerLevel::Normal);
    }

    #[test]
    fn reads_sysfs_layout() {
        let root = std::env::temp_dir().join(format!("jarvis-power-{}", std::process::id()));
        for (name, kind, file, value) in [
            ("ACAD", "Mains", "online", "0"),
            ("BAT1", "Battery", "capacity", "42"),
        ] {
            let dir = root.join("class/power_supply").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("type"), format!("{kind}\n")).unwrap();
            std::fs::write(dir.join(file), format!("{value}\n")).unwrap();
        }
        let supply = read_supply(&root);
        assert_eq!(supply.ac_online, Some(false));
        assert_eq!(supply.battery_pct, Some(42.0));
        std::fs::remove_dir_all(root).unwrap();
    }
}
