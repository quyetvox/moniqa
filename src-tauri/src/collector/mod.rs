#[cfg(target_os = "macos")]
pub mod apple_silicon;
pub mod battery;
pub mod cpu;
pub mod disk_net;
#[cfg(target_os = "macos")]
pub mod iokit;
pub mod linux;
pub mod memory;
pub mod processes;
pub mod system_info;
#[cfg(target_os = "windows")]
pub mod windows;

use crate::models::SystemSnapshot;
use std::time::{SystemTime, UNIX_EPOCH};
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

pub struct CollectorHub {
    sys: System,
    disk_net: disk_net::DiskNetCollector,
    battery: battery::BatteryCollector,
    processes: processes::AsyncProcessCollector,
    system_info_cache: system_info::SystemInfoCache,
    #[cfg(target_os = "macos")]
    apple_silicon: apple_silicon::AppleSiliconCollector,
    #[cfg(target_os = "windows")]
    windows: windows::WindowsCollector,
    #[cfg(target_os = "linux")]
    linux: linux::LinuxCollector,
}

impl CollectorHub {
    pub fn new() -> Self {
        // Initialize only CPU & Memory on the main hub (processes run asynchronously).
        let refresh = RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::everything())
            .with_memory(MemoryRefreshKind::everything());

        let sys = System::new_with_specifics(refresh)
            .or_else(|_| System::new())
            .unwrap();

        let disk_net = disk_net::DiskNetCollector::new();
        let battery = battery::BatteryCollector::new();
        let processes = processes::AsyncProcessCollector::new(15);

        #[cfg(target_os = "macos")]
        let apple_silicon = apple_silicon::AppleSiliconCollector::new();
        #[cfg(target_os = "windows")]
        let windows = windows::WindowsCollector::new();
        #[cfg(target_os = "linux")]
        let linux = linux::LinuxCollector::new();

        let cpu_brand = sys
            .cpus()
            .first()
            .map(|c| c.brand().to_string())
            .unwrap_or_default();

        #[cfg(target_os = "macos")]
        let chip_override = apple_silicon.get_chip_name();
        #[cfg(not(target_os = "macos"))]
        let chip_override: Option<&str> = None;

        let system_info_cache = system_info::SystemInfoCache::new(chip_override, &cpu_brand);

        Self {
            sys,
            disk_net,
            battery,
            processes,
            system_info_cache,
            #[cfg(target_os = "macos")]
            apple_silicon,
            #[cfg(target_os = "windows")]
            windows,
            #[cfg(target_os = "linux")]
            linux,
        }
    }

    pub fn set_ui_active(&self, active: bool) {
        #[cfg(target_os = "macos")]
        self.apple_silicon.set_ui_active(active);
        #[cfg(not(target_os = "macos"))]
        let _ = active;
    }

    /// Ultra-lightweight tray-only collection when all UI windows are hidden.
    /// Returns `(global_cpu_usage, cpu_temp_c)` without enumerating processes, disks, or networks.
    pub fn collect_tray_metrics(&mut self) -> (f32, f32) {
        self.sys.refresh_cpu_usage();
        let cpu_usage = self.sys.global_cpu_usage();

        #[cfg(target_os = "macos")]
        let cpu_temp = self.apple_silicon.collect_cpu_temp_only();
        #[cfg(target_os = "linux")]
        let cpu_temp = self.linux.collect_cpu_temp_only();
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let cpu_temp = 0.0;

        (cpu_usage, cpu_temp)
    }

    pub fn collect_snapshot(&mut self) -> SystemSnapshot {
        self.sys.refresh_cpu_all();
        self.sys.refresh_memory();

        let cpu = cpu::collect_cpu(&self.sys);
        let memory = memory::collect_memory(&self.sys);
        let (disk, network) = self.disk_net.collect();
        let top_processes = self.processes.collect();
        let battery = self.battery.collect();

        #[cfg(target_os = "macos")]
        let (gpu, thermal, fans) = self.apple_silicon.collect(0, memory.total_bytes);

        #[cfg(target_os = "windows")]
        let (gpu, thermal, fans) = self.windows.collect(memory.total_bytes);

        #[cfg(target_os = "linux")]
        let (gpu, thermal, fans) = self.linux.collect(memory.total_bytes);

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        let (gpu, thermal, fans) = (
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
        );

        let system_info = self.system_info_cache.snapshot();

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
