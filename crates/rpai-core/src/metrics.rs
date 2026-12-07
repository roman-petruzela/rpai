//! Periodic host metrics published on the event bus.

use std::{sync::Arc, time::Duration};

use rpai_proto::{Event, Metrics};

use crate::{bus::EventBus, llm::LlmScheduler};

/// CPU load as a percentage: 1-minute load average over the core count.
fn cpu_percent(loadavg: &str, cores: usize) -> f32 {
    let load: f32 = loadavg
        .split_whitespace()
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0);
    (load / cores.max(1) as f32 * 100.0).clamp(0.0, 100.0)
}

/// Publishes metrics every few seconds, only when they changed noticeably.
pub fn start(bus: EventBus, scheduler: Arc<LlmScheduler>) {
    tokio::spawn(async move {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let mut last = Metrics::default();
        let mut tick = tokio::time::interval(Duration::from_secs(3));
        loop {
            tick.tick().await;
            let cpu = tokio::fs::read_to_string("/proc/loadavg")
                .await
                .map(|s| cpu_percent(&s, cores))
                .unwrap_or(0.0);
            let now = Metrics {
                tokens_per_sec: last.tokens_per_sec,
                queue: u32::try_from(scheduler.active_interactive()).unwrap_or(u32::MAX),
                cpu,
            };
            if now.queue != last.queue || (now.cpu - last.cpu).abs() >= 2.0 {
                bus.emit(Event::Metrics(now));
                last = now;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::cpu_percent;

    #[test]
    fn load_maps_to_percent() {
        assert_eq!(cpu_percent("2.00 1.0 1.0 1/100 5", 4), 50.0);
        assert_eq!(cpu_percent("9.0 0 0", 2), 100.0);
        assert_eq!(cpu_percent("garbage", 2), 0.0);
    }
}
