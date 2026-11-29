#[cfg(target_os = "macos")]
pub mod apple_silicon;
pub mod battery;
pub mod cpu;
pub mod disk_net;
#[cfg(target_os = "macos")]
pub mod iokit;
pub mod memory;
pub mod processes;
pub mod system_info;
#[cfg(target_os = "windows")]
pub mod windows;

use crate::models::SystemSnapshot;
use std::time::{SystemTime, UNIX_EPOCH};
use sysinfo::{ProcessesToUpdate, System};

pub struct CollectorHub {
    sys: System,
    disk_net: disk_net::DiskNetCollector,
    #[cfg(target_os = "macos")]
    apple_silicon: apple_silicon::AppleSiliconCollector,
    #[cfg(target_os = "windows")]
    windows: windows::WindowsCollector,
}

impl CollectorHub {
    pub fn new() -> Self {
        let mut sys = System::new_all().or_else(|_| System::new()).unwrap();
        sys.refresh_all();
        let disk_net = disk_net::DiskNetCollector::new();

        Self {
            sys,
            disk_net,
            #[cfg(target_os = "macos")]
            apple_silicon: apple_silicon::AppleSiliconCollector::new(),
            #[cfg(target_os = "windows")]
            windows: windows::WindowsCollector::new(),
        }
    }

    pub fn collect_snapshot(&mut self) -> SystemSnapshot {
        // Refresh sysinfo core
        self.sys.refresh_cpu_all();
        self.sys.refresh_memory();
        self.sys.refresh_processes(ProcessesToUpdate::All, true);

        let cpu = cpu::collect_cpu(&self.sys);
        let memory = memory::collect_memory(&self.sys);
        let (disk, network) = self.disk_net.collect();
        let top_processes = processes::collect_top_processes(&self.sys, 15);
        let battery = battery::collect_battery();

        #[cfg(target_os = "macos")]
        let (gpu, thermal, fans, chip_override) = {
            let (gpu, thermal, fans) = self.apple_silicon.collect(3000, memory.total_bytes);
            (gpu, thermal, fans, self.apple_silicon.get_chip_name())
        };

        #[cfg(target_os = "windows")]
        let (gpu, thermal, fans, chip_override) = {
            let (gpu, thermal, fans) = self.windows.collect(memory.total_bytes);
            (gpu, thermal, fans, None)
        };

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let (gpu, thermal, fans, chip_override) = (
            crate::models::GpuStats {
                name: None,
                usage_percent: 0.0,
                power_watts: 0.0,
                frequency_mhz: 0,
                vram_used_bytes: 0,
                vram_total_bytes: memory.total_bytes,
            },
            crate::models::ThermalStats {
                cpu_temp_c: 0.0,
                gpu_temp_c: 0.0,
                package_temp_c: None,
                battery_temp_c: None,
            },
            Vec::new(),
            None,
        );

        let system_info = system_info::collect_system_info(chip_override, &cpu.model_name);

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        SystemSnapshot {
            timestamp,
            cpu,
            memory,
            gpu,
            thermal,
            disk,
            network,
            battery,
            fans,
            top_processes,
            system_info,
        }
    }
}
