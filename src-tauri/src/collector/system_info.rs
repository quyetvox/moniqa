use crate::models::SystemInfo;
use sysinfo::System;

fn clean_cpu_brand(brand: &str) -> String {
    let cleaned = brand
        .replace("(R)", "")
        .replace("(TM)", "")
        .replace(" CPU", "");
    cleaned
        .split('@')
        .next()
        .unwrap_or(&cleaned)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Caches immutable OS/hardware metadata once so each snapshot only refreshes `uptime_secs`.
pub struct SystemInfoCache {
    base: SystemInfo,
}

impl SystemInfoCache {
    pub fn new(chip_override: Option<&str>, cpu_brand: &str) -> Self {
        Self {
            base: collect_system_info(chip_override, cpu_brand),
        }
    }

    pub fn snapshot(&self) -> SystemInfo {
        let mut info = self.base.clone();
        info.uptime_secs = System::uptime().unwrap_or(0);
        info
    }
}

pub fn collect_system_info(chip_override: Option<&str>, cpu_brand: &str) -> SystemInfo {
    let chip_name = match chip_override {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => {
            let cleaned = clean_cpu_brand(cpu_brand);
            if cleaned.is_empty() {
                "Mac".to_string()
            } else {
                cleaned
            }
        }
    };

    SystemInfo {
        hostname: System::host_name().unwrap_or_else(|_| "Mac".to_string()),
        os_name: System::name().unwrap_or_else(|_| "macOS".to_string()),
        os_version: System::os_version().unwrap_or_else(|_| "".to_string()),
        kernel_version: System::kernel_version().unwrap_or_else(|_| "".to_string()),
        uptime_secs: System::uptime().unwrap_or(0),
        chip_name,
    }
}
