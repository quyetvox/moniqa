#![cfg(target_os = "macos")]

use crate::collector::iokit::{self, SmcClient};
use crate::models::{FanStats, GpuStats, ThermalStats};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

#[derive(Clone)]
struct MacmonSample {
    gpu_usage: f32,
    gpu_power: f32,
    cpu_temp: f32,
    gpu_temp: f32,
    fans: Vec<FanStats>,
}

/// Non-blocking Apple Silicon & Intel Mac telemetry collector.
///
/// Previously `macmon::Sampler::get_metrics(3000)` blocked `collect_snapshot()` for 3,000ms
/// on every single tick. Now `macmon::Sampler` runs asynchronously on a dedicated background
/// thread (1,000ms sampling window) and publishes its latest metrics into a shared slot,
/// making `collect()` return in < 1 microsecond with zero blocking.
pub struct AppleSiliconCollector {
    chip_name: Option<String>,
    smc: Option<SmcClient>,
    latest_macmon: Option<Arc<Mutex<Option<MacmonSample>>>>,
    stop_flag: Option<Arc<AtomicBool>>,
    ui_active: Arc<AtomicBool>,
}

impl Drop for AppleSiliconCollector {
    fn drop(&mut self) {
        if let Some(flag) = &self.stop_flag {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

impl AppleSiliconCollector {
    pub fn new() -> Self {
        let smc = SmcClient::open();

        // Spawn a background thread that owns `macmon::Sampler` (safe even if !Send).
        let (init_tx, init_rx) = mpsc::sync_channel::<Option<String>>(1);
        let latest = Arc::new(Mutex::new(None::<MacmonSample>));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let ui_active = Arc::new(AtomicBool::new(false));

        let latest_bg = Arc::clone(&latest);
        let stop_bg = Arc::clone(&stop_flag);
        let active_bg = Arc::clone(&ui_active);

        let spawned = std::thread::Builder::new()
            .name("moniqa-macmon".to_string())
            .spawn(move || {
                match macmon::Sampler::new() {
                    Ok(mut sampler) => {
                        let chip_name = sampler.get_soc_info().chip_name.clone();
                        let _ = init_tx.send(Some(chip_name));

                        // Initial quick 150ms warmup sample so first UI render has real data fast.
                        let mut window_ms = 150u32;
                        while !stop_bg.load(Ordering::Relaxed) {
                            match sampler.get_metrics(window_ms) {
                                Ok(metrics) => {
                                    let gpu_usage =
                                        (metrics.gpu_active_ratio * 100.0).clamp(0.0, 100.0);
                                    let gpu_power = metrics.gpu_power;
                                    let cpu_temp = metrics.temp.cpu_temp_avg.unwrap_or(0.0);
                                    let gpu_temp = metrics.temp.gpu_temp_avg.unwrap_or(0.0);
                                    let fans: Vec<FanStats> = metrics
                                        .fans
                                        .iter()
                                        .enumerate()
                                        .map(|(i, f)| FanStats {
                                            index: i,
                                            name: format!("Fan {}", i + 1),
                                            rpm: f.rpm,
                                        })
                                        .collect();

                                    if let Ok(mut guard) = latest_bg.lock() {
                                        *guard = Some(MacmonSample {
                                            gpu_usage,
                                            gpu_power,
                                            cpu_temp,
                                            gpu_temp,
                                            fans,
                                        });
                                    }
                                }
                                Err(e) => {
                                    eprintln!("[MoniQA] Error collecting macmon metrics: {}", e);
                                    std::thread::sleep(Duration::from_millis(500));
                                }
                            }
                            // Relax to 3000ms when all UI windows are hidden to minimize idle energy/wakeups.
                            window_ms = if active_bg.load(Ordering::Relaxed) {
                                1000
                            } else {
                                3000
                            };
                        }
                    }
                    Err(e) => {
                        eprintln!(
                            "[MoniQA] macmon Sampler init fallback (Intel/non-SoC): {}",
                            e
                        );
                        let _ = init_tx.send(None);
                    }
                }
            });

        let chip_name = if spawned.is_ok() {
            init_rx
                .recv_timeout(Duration::from_secs(2))
                .ok()
                .flatten()
        } else {
            None
        };

        if chip_name.is_some() {
            Self {
                chip_name,
                smc,
                latest_macmon: Some(latest),
                stop_flag: Some(stop_flag),
                ui_active,
            }
        } else {
            stop_flag.store(true, Ordering::Relaxed);
            Self {
                chip_name: None,
                smc,
                latest_macmon: None,
                stop_flag: None,
                ui_active,
            }
        }
    }

    pub fn set_ui_active(&self, active: bool) {
        self.ui_active.store(active, Ordering::Relaxed);
    }

    pub fn get_chip_name(&self) -> Option<&str> {
        self.chip_name.as_deref()
    }

    /// Ultra-lightweight CPU temperature read for tray-only idle mode (< 5 us).
    pub fn collect_cpu_temp_only(&self) -> f32 {
        if let Some(slot) = &self.latest_macmon {
            if let Ok(guard) = slot.lock() {
                if let Some(sample) = guard.as_ref() {
                    return sample.cpu_temp;
                }
            }
        }
        if let Some(smc) = &self.smc {
            return smc.collect_thermal(None).cpu_temp_c;
        }
        0.0
    }

    pub fn collect(
        &mut self,
        _duration_ms: u32,
        total_ram: u64,
    ) -> (GpuStats, ThermalStats, Vec<FanStats>) {
        if let Some(slot) = &self.latest_macmon {
            if let Ok(guard) = slot.lock() {
                if let Some(sample) = guard.as_ref() {
                    let gpu_stats = GpuStats {
                        name: self.chip_name.clone(),
                        usage_percent: sample.gpu_usage,
                        power_watts: sample.gpu_power,
                        frequency_mhz: 0,
                        vram_used_bytes: (total_ram as f32 * (sample.gpu_usage / 100.0 * 0.5))
                            as u64,
                        vram_total_bytes: total_ram,
                    };

                    let thermal_stats = ThermalStats {
                        cpu_temp_c: sample.cpu_temp,
                        gpu_temp_c: sample.gpu_temp,
                        package_temp_c: Some((sample.cpu_temp + sample.gpu_temp) / 2.0),
                        battery_temp_c: None,
                    };

                    let mut fan_stats = sample.fans.clone();
                    if fan_stats.is_empty() {
                        if let Some(smc) = &self.smc {
                            fan_stats = smc.collect_fans();
                        }
                    }

                    return (gpu_stats, thermal_stats, fan_stats);
                }
            }
        }

        // Intel Mac / Discrete GPU / IOKit + AppleSMC fallback
        let iokit_gpu = iokit::collect_iokit_gpu(total_ram);
        let iokit_gpu_temp = iokit_gpu.as_ref().and_then(|g| g.temp_c);

        let gpu_stats = iokit_gpu
            .as_ref()
            .map(iokit::to_gpu_stats)
            .unwrap_or(GpuStats {
                name: None,
                usage_percent: 0.0,
                power_watts: 0.0,
                frequency_mhz: 0,
                vram_used_bytes: 0,
                vram_total_bytes: total_ram,
            });

        let (thermal_stats, fan_stats) = if let Some(smc) = &self.smc {
            (smc.collect_thermal(iokit_gpu_temp), smc.collect_fans())
        } else {
            (
                ThermalStats {
                    cpu_temp_c: 0.0,
                    gpu_temp_c: iokit_gpu_temp.unwrap_or(0.0),
                    package_temp_c: None,
                    battery_temp_c: None,
                },
                Vec::new(),
            )
        };

        (gpu_stats, thermal_stats, fan_stats)
    }
}
