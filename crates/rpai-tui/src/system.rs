//! Optional host resource readings (Linux `/proc`); absent elsewhere.

pub struct Resources {
    pub load_1m: f32,
    pub memory_used_percent: u8,
}

pub fn read() -> Option<Resources> {
    let load = std::fs::read_to_string("/proc/loadavg").ok()?;
    let load_1m = load.split_whitespace().next()?.parse().ok()?;
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| -> Option<f64> {
        meminfo
            .lines()
            .find(|line| line.starts_with(name))?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    };
    let (total, available) = (field("MemTotal:")?, field("MemAvailable:")?);
    let used = if total > 0.0 {
        (1.0 - available / total) * 100.0
    } else {
        0.0
    };
    Some(Resources {
        load_1m,
        memory_used_percent: used.round().clamp(0.0, 100.0) as u8,
    })
}
