//! The governor turns monitor reports into one power level for the core.
//!
//! Monitor modules only recommend. The governor takes the most restrictive
//! recommendation and the core enforces it: background work runs only at
//! `normal`, answers are shortened at `reduced`, and nothing is generated at
//! `paused` (an answer in progress is stopped and its partial text saved).

use futures_util::future::join_all;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;

use super::{
    registry::Registry,
    types::{Capability, PowerLevel},
};

const POLL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Serialize)]
pub struct Restriction {
    pub module: String,
    pub level: PowerLevel,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct GovernorState {
    pub level: PowerLevel,
    pub restrictions: Vec<Restriction>,
    /// Latest readings per monitor module.
    pub readings: BTreeMap<String, BTreeMap<String, f64>>,
}

impl GovernorState {
    pub fn summary(&self) -> String {
        if self.restrictions.is_empty() {
            return "no restrictions".into();
        }
        self.restrictions
            .iter()
            .map(|r| format!("{}: {}", r.module, r.reason))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

#[derive(Clone)]
pub struct Governor {
    receiver: watch::Receiver<GovernorState>,
}

impl Governor {
    pub fn start(registry: Arc<Registry>, interval: Duration) -> Self {
        let (sender, receiver) = watch::channel(GovernorState::default());
        tokio::spawn(run(registry, interval, sender));
        Self { receiver }
    }

    pub fn current(&self) -> GovernorState {
        self.receiver.borrow().clone()
    }

    pub fn level(&self) -> PowerLevel {
        self.receiver.borrow().level
    }

    /// Resolves once the level is at most `level`.
    pub async fn wait_at_most(&self, level: PowerLevel) {
        let mut receiver = self.receiver.clone();
        let _ = receiver.wait_for(|state| state.level <= level).await;
    }

    /// Resolves once the level rises above `level`.
    pub async fn wait_above(&self, level: PowerLevel) {
        let mut receiver = self.receiver.clone();
        let _ = receiver.wait_for(|state| state.level > level).await;
    }
}

async fn run(registry: Arc<Registry>, interval: Duration, sender: watch::Sender<GovernorState>) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Last error per module, so a broken sensor is logged once, not every poll.
    let mut last_errors: HashMap<String, String> = HashMap::new();

    loop {
        ticker.tick().await;
        let monitors = registry.enabled_with(Capability::Monitor);
        let polls = monitors.iter().map(|module| async move {
            let name = module.info().name.clone();
            let result = tokio::time::timeout(POLL_TIMEOUT, module.poll())
                .await
                .map_err(|_| "monitor poll timed out".to_string())
                .and_then(|r| r.map_err(|e| e.0));
            (name, result)
        });

        let mut next = GovernorState::default();
        for (name, result) in join_all(polls).await {
            match result {
                Ok(report) => {
                    if last_errors.remove(&name).is_some() {
                        tracing::info!(module = %name, "monitor recovered");
                    }
                    if report.level > PowerLevel::Normal {
                        next.restrictions.push(Restriction {
                            module: name.clone(),
                            level: report.level,
                            reason: report.reason.unwrap_or_else(|| "no reason given".into()),
                        });
                    }
                    next.level = next.level.max(report.level);
                    next.readings.insert(name, report.readings);
                }
                Err(error) => {
                    if last_errors.get(&name) != Some(&error) {
                        tracing::warn!(module = %name, %error, "monitor poll failed");
                        last_errors.insert(name, error);
                    }
                }
            }
        }

        // Log transitions only; reasons carry live readings that change on
        // every poll and would flood the log.
        let restricting = |state: &GovernorState| {
            state
                .restrictions
                .iter()
                .map(|r| (r.module.clone(), r.level))
                .collect::<Vec<_>>()
        };
        let previous = sender.borrow().clone();
        if previous.level != next.level || restricting(&previous) != restricting(&next) {
            match next.level {
                PowerLevel::Normal => tracing::info!("power level normal"),
                level => {
                    tracing::warn!(?level, restrictions = %next.summary(), "power level restricted")
                }
            }
        }
        sender.send_replace(next);
    }
}
