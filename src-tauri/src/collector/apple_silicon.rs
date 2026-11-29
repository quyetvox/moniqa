#![cfg(target_os = "macos")]

use crate::collector::iokit::{self, SmcClient};
use crate::models::{FanStats, GpuStats, ThermalStats};

pub struct AppleSiliconCollector {
    sampler: Option<macmon::Sampler>,
    chip_name: Option<String>,
    smc: Option<SmcClient>,
}

impl AppleSiliconCollector {
    pub fn new() -> Self {
        let smc = SmcClient::open();
        match macmon::Sampler::new() {
            Ok(sampler) => {
                let chip_name = sampler.get_soc_info().chip_name.clone();
                Self {
                    sampler: Some(sampler),
                    chip_name: Some(chip_name),
                    smc,
                }
            }
            Err(e) => {
                eprintln!("[MoniQA] macmon Sampler init fallback (Intel/non-SoC): {}", e);
                Self {
                    sampler: None,
                    chip_name: None,
                    smc,
                }
            }
        }
    }

    pub fn get_chip_name(&self) -> Option<&str> {
        self.chip_name.as_deref()
    }

    pub fn collect(&mut self, duration_ms: u32, total_ram: u64) -> (GpuStats, ThermalStats, Vec<FanStats>) {
        if let Some(sampler) = &mut self.sampler {
            match sampler.get_metrics(duration_ms) {
                Ok(metrics) => {
                    let gpu_usage = (metrics.gpu_active_ratio * 100.0).clamp(0.0, 100.0);
                    let gpu_power = metrics.gpu_power;

                    let gpu_stats = GpuStats {
                        name: self.chip_name.clone(),
                        usage_percent: gpu_usage,
                        power_watts: gpu_power,
                        frequency_mhz: 0,
                        vram_used_bytes: (total_ram as f32 * (gpu_usage / 100.0 * 0.5)) as u64,
                        vram_total_bytes: total_ram,
                    };

                    let cpu_temp = metrics.temp.cpu_temp_avg.unwrap_or(0.0);
                    let gpu_temp = metrics.temp.gpu_temp_avg.unwrap_or(0.0);

                    let thermal_stats = ThermalStats {
                        cpu_temp_c: cpu_temp,
                        gpu_temp_c: gpu_temp,
                        package_temp_c: Some((cpu_temp + gpu_temp) / 2.0),
                        battery_temp_c: None,
                    };

                    let mut fan_stats: Vec<FanStats> = metrics
                        .fans
                        .iter()
                        .enumerate()
                        .map(|(i, f)| FanStats {
                            index: i,
                            name: format!("Fan {}", i + 1),
                            rpm: f.rpm,
                        })
                        .collect();

                    if fan_stats.is_empty() {
                        if let Some(smc) = &self.smc {
                            fan_stats = smc.collect_fans();
                        }
                    }

                    return (gpu_stats, thermal_stats, fan_stats);
                }
                Err(e) => {
                    eprintln!("[MoniQA] Error collecting macmon metrics: {}", e);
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
