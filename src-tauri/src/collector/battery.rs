use crate::models::BatteryStats;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use crate::collector::iokit;
#[cfg(target_os = "macos")]
use std::process::Command;

const BATTERY_CACHE_TTL: Duration = Duration::from_secs(5);
const NO_BATTERY_CACHE_TTL: Duration = Duration::from_secs(15);

pub struct BatteryCollector {
    cached: Option<BatteryStats>,
    last_updated: Option<Instant>,
}

impl BatteryCollector {
    pub fn new() -> Self {
        Self {
            cached: None,
            last_updated: None,
        }
    }

    pub fn collect(&mut self) -> BatteryStats {
        if let (Some(cached), Some(ts)) = (&self.cached, self.last_updated) {
            let ttl = if cached.has_battery {
                BATTERY_CACHE_TTL
            } else {
                NO_BATTERY_CACHE_TTL
            };
            if ts.elapsed() < ttl {
                return cached.clone();
            }
        }

        let fresh = collect_battery();
        self.cached = Some(fresh.clone());
        self.last_updated = Some(Instant::now());
        fresh
    }
}

pub fn collect_battery() -> BatteryStats {
    #[cfg(target_os = "windows")]
    {
        return crate::collector::windows::collect_battery_windows();
    }

    #[cfg(target_os = "macos")]
    {
        return collect_battery_macos();
    }

    #[cfg(target_os = "linux")]
    {
        return crate::collector::linux::collect_battery_linux();
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    BatteryStats {
        has_battery: false,
        charge_percent: 100.0,
        is_charging: false,
        health_percent: None,
        cycle_count: None,
        temperature_c: None,
    }
}

#[cfg(target_os = "macos")]
fn collect_battery_macos() -> BatteryStats {
    // Direct IOKit FFI read (~100-200 us vs ~20,000 us spawning `ioreg`).
    if let Some(stats) = iokit::read_battery_iokit() {
        return stats;
    }

    // Desktop / UPS fallback via pmset (only reached when no AppleSmartBattery exists).
    if let Some(ups) = collect_ups_via_pmset() {
        return ups;
    }

    BatteryStats {
        has_battery: false,
        charge_percent: 100.0,
        is_charging: false,
        health_percent: None,
        cycle_count: None,
        temperature_c: None,
    }
}

#[cfg(target_os = "macos")]
fn collect_ups_via_pmset() -> Option<BatteryStats> {
    let out = Command::new("pmset").args(["-g", "batt"]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // Example: " -UPS ... (id=...) 100%; charging; ..."
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('-') && trimmed.contains('%') {
            let pct_str = trimmed
                .split('%')
                .next()?
                .split_whitespace()
                .last()?;
            let charge = pct_str.parse::<f32>().ok()?;
            let is_charging = trimmed.contains("charging") && !trimmed.contains("discharging");
            return Some(BatteryStats {
                has_battery: true,
                charge_percent: charge.clamp(0.0, 100.0),
                is_charging,
                health_percent: None,
                cycle_count: None,
                temperature_c: None,
            });
        }
    }
    None
}
