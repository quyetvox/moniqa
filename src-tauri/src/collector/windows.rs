#![cfg(target_os = "windows")]
#![allow(non_camel_case_types, non_snake_case)]

use crate::models::{BatteryStats, FanStats, GpuStats, ThermalStats};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const ERROR_SUCCESS: i32 = 0;

#[repr(C)]
struct SYSTEM_POWER_STATUS {
    ac_line_status: u8,
    battery_flag: u8,
    battery_life_percent: u8,
    system_status_flag: u8,
    battery_life_time: u32,
    battery_full_life_time: u32,
}

#[repr(C)]
union PDH_FMT_COUNTERVALUE_UNION {
    long_value: i32,
    double_value: f64,
    large_value: i64,
    ansi_string_value: *const i8,
    wide_string_value: *const u16,
}

#[repr(C)]
struct PDH_FMT_COUNTERVALUE {
    c_status: u32,
    union_val: PDH_FMT_COUNTERVALUE_UNION,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemPowerStatus(lp_system_power_status: *mut SYSTEM_POWER_STATUS) -> i32;
}

#[link(name = "pdh")]
unsafe extern "system" {
    fn PdhOpenQueryW(
        sz_data_source: *const u16,
        dw_user_data: usize,
        ph_query: *mut *mut c_void,
    ) -> i32;
    fn PdhAddEnglishCounterW(
        h_query: *mut c_void,
        sz_full_counter_path: *const u16,
        dw_user_data: usize,
        ph_counter: *mut *mut c_void,
    ) -> i32;
    fn PdhCollectQueryData(h_query: *mut c_void) -> i32;
    fn PdhGetFormattedCounterValue(
        h_counter: *mut c_void,
        dw_format: u32,
        lpdw_type: *mut u32,
        p_value: *mut PDH_FMT_COUNTERVALUE,
    ) -> i32;
    fn PdhCloseQuery(h_query: *mut c_void) -> i32;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct WindowsPdhDisk {
    query: *mut c_void,
    read_counter: *mut c_void,
    write_counter: *mut c_void,
}

unsafe impl Send for WindowsPdhDisk {}

impl Drop for WindowsPdhDisk {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe { PdhCloseQuery(self.query) };
        }
    }
}

impl WindowsPdhDisk {
    pub fn new() -> Option<Self> {
        let mut query: *mut c_void = ptr::null_mut();
        if unsafe { PdhOpenQueryW(ptr::null(), 0, &mut query) } != ERROR_SUCCESS || query.is_null() {
            return None;
        }

        let read_path = to_wide(r"\PhysicalDisk(_Total)\Disk Read Bytes/sec");
        let write_path = to_wide(r"\PhysicalDisk(_Total)\Disk Write Bytes/sec");

        let mut read_counter: *mut c_void = ptr::null_mut();
        let mut write_counter: *mut c_void = ptr::null_mut();

        let r_ok = unsafe { PdhAddEnglishCounterW(query, read_path.as_ptr(), 0, &mut read_counter) };
        let w_ok = unsafe { PdhAddEnglishCounterW(query, write_path.as_ptr(), 0, &mut write_counter) };

        if r_ok != ERROR_SUCCESS || w_ok != ERROR_SUCCESS {
            unsafe { PdhCloseQuery(query) };
            return None;
        }

        // Prime initial baseline sample
        unsafe { PdhCollectQueryData(query) };

        Some(Self {
            query,
            read_counter,
            write_counter,
        })
    }

    pub fn collect(&self) -> (u64, u64) {
        if unsafe { PdhCollectQueryData(self.query) } != ERROR_SUCCESS {
            return (0, 0);
        }

        let read_val = self.read_double(self.read_counter).max(0.0) as u64;
        let write_val = self.read_double(self.write_counter).max(0.0) as u64;
        (read_val, write_val)
    }

    fn read_double(&self, counter: *mut c_void) -> f64 {
        let mut val: PDH_FMT_COUNTERVALUE = unsafe { std::mem::zeroed() };
        let status = unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, ptr::null_mut(), &mut val) };
        if status == ERROR_SUCCESS {
            let v = unsafe { val.union_val.double_value };
            if v.is_finite() { v } else { 0.0 }
        } else {
            0.0
        }
    }
}

pub struct WindowsCollector {
    fallback_gpu_name: Option<String>,
    fallback_vram_total: u64,
    has_nvidia_smi: Option<bool>,
}

impl WindowsCollector {
    pub fn new() -> Self {
        let (fallback_gpu_name, fallback_vram_total) = query_wmi_gpu_info();
        Self {
            fallback_gpu_name,
            fallback_vram_total,
            has_nvidia_smi: None,
        }
    }

    pub fn collect(&mut self, total_ram: u64) -> (GpuStats, ThermalStats, Vec<FanStats>) {
        if self.has_nvidia_smi != Some(false) {
            if let Some((gpu, thermal)) = query_nvidia_smi() {
                self.has_nvidia_smi = Some(true);
                return (gpu, thermal, Vec::new());
            }
            if self.has_nvidia_smi.is_none() {
                self.has_nvidia_smi = Some(false);
            }
        }

        let vram_total = if self.fallback_vram_total > 0 {
            self.fallback_vram_total
        } else {
            total_ram
        };

        (
            GpuStats {
                name: self.fallback_gpu_name.clone(),
                usage_percent: 0.0,
                power_watts: 0.0,
                frequency_mhz: 0,
                vram_used_bytes: 0,
                vram_total_bytes: vram_total,
            },
            ThermalStats {
                cpu_temp_c: 0.0,
                gpu_temp_c: 0.0,
                package_temp_c: None,
                battery_temp_c: None,
            },
            Vec::new(),
        )
    }
}

pub fn collect_battery_windows() -> BatteryStats {
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetSystemPowerStatus(&mut status) };
    if ok == 0 || status.battery_flag == 128 || status.battery_flag == 255 || status.battery_life_percent > 100 {
        return BatteryStats {
            has_battery: false,
            charge_percent: 100.0,
            is_charging: false,
            health_percent: None,
            cycle_count: None,
            temperature_c: None,
        };
    }

    let is_charging = (status.battery_flag & 8) != 0
        || (status.ac_line_status == 1 && status.battery_life_percent < 100);

    BatteryStats {
        has_battery: true,
        charge_percent: status.battery_life_percent as f32,
        is_charging,
        health_percent: None,
        cycle_count: None,
        temperature_c: None,
    }
}

fn query_nvidia_smi() -> Option<(GpuStats, ThermalStats)> {
    let output = Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,utilization.gpu,power.draw,clocks.current.graphics,memory.used,memory.total,temperature.gpu",
            "--format=csv,noheader,nounits",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next()?.trim();
    let parts: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
    if parts.len() < 7 {
        return None;
    }

    let parse_f32 = |s: &str| -> f32 { s.parse::<f32>().ok().filter(|v| v.is_finite()).unwrap_or(0.0) };
    let parse_u64 = |s: &str| -> u64 { s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0) as u64 };

    let name = if parts[0].is_empty() { None } else { Some(parts[0].to_string()) };
    let usage_percent = parse_f32(parts[1]).clamp(0.0, 100.0);
    let power_watts = parse_f32(parts[2]).max(0.0);
    let frequency_mhz = parse_f32(parts[3]).max(0.0) as u32;
    let vram_used_bytes = parse_u64(parts[4]) * 1024 * 1024;
    let vram_total_bytes = parse_u64(parts[5]) * 1024 * 1024;
    let gpu_temp_c = parse_f32(parts[6]).max(0.0);

    Some((
        GpuStats {
            name,
            usage_percent,
            power_watts,
            frequency_mhz,
            vram_used_bytes,
            vram_total_bytes,
        },
        ThermalStats {
            cpu_temp_c: 0.0,
            gpu_temp_c,
            package_temp_c: None,
            battery_temp_c: None,
        },
    ))
}

fn query_wmi_gpu_info() -> (Option<String>, u64) {
    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-CimInstance Win32_VideoController | Select-Object -First 1 -Property Name,AdapterRAM | ConvertTo-Json -Compress",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let Ok(out) = output else {
        return (None, 0);
    };
    if !out.status.success() {
        return (None, 0);
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let Ok(val) = serde_json::from_str::<serde_json::Value>(text.trim()) else {
        return (None, 0);
    };

    let name = val
        .get("Name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let vram = val
        .get("AdapterRAM")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    (name, vram)
}
