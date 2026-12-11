#![cfg(target_os = "windows")]
#![allow(non_camel_case_types, non_snake_case)]

use crate::models::{BatteryStats, FanStats, GpuStats, ThermalStats};
use std::ffi::{CStr, c_void};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr;
use std::sync::{Arc, Mutex};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const ERROR_SUCCESS: i32 = 0;

const NVML_SUCCESS: i32 = 0;
const NVML_CLOCK_GRAPHICS: u32 = 0;
const NVML_TEMPERATURE_GPU: u32 = 0;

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

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemPowerStatus(lp_system_power_status: *mut SYSTEM_POWER_STATUS) -> i32;
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const i8) -> *const c_void;
    fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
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

// ============================================================================
// 1. Native Windows PDH Disk I/O Reader
// ============================================================================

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
        let status = unsafe {
            PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, ptr::null_mut(), &mut val)
        };
        if status == ERROR_SUCCESS {
            let v = unsafe { val.union_val.double_value };
            if v.is_finite() { v } else { 0.0 }
        } else {
            0.0
        }
    }
}

// ============================================================================
// 2. Direct NVML Dynamic FFI (`nvml.dll` — ~100 us vs ~150,000 us nvidia-smi.exe!)
// ============================================================================

type FnNvmlInit = unsafe extern "C" fn() -> i32;
type FnNvmlShutdown = unsafe extern "C" fn() -> i32;
type FnNvmlGetHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type FnNvmlGetName = unsafe extern "C" fn(*mut c_void, *mut i8, u32) -> i32;
type FnNvmlGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type FnNvmlGetPower = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type FnNvmlGetClock = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
type FnNvmlGetMem = unsafe extern "C" fn(*mut c_void, *mut NvmlMemory) -> i32;
type FnNvmlGetTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;

struct NvmlClient {
    module: *mut c_void,
    device: *mut c_void,
    gpu_name: Option<String>,
    shutdown_fn: FnNvmlShutdown,
    get_util: FnNvmlGetUtil,
    get_power: Option<FnNvmlGetPower>,
    get_clock: Option<FnNvmlGetClock>,
    get_mem: Option<FnNvmlGetMem>,
    get_temp: Option<FnNvmlGetTemp>,
}

unsafe impl Send for NvmlClient {}

impl Drop for NvmlClient {
    fn drop(&mut self) {
        unsafe {
            (self.shutdown_fn)();
            if !self.module.is_null() {
                FreeLibrary(self.module);
            }
        }
    }
}

impl NvmlClient {
    fn load_sym<T>(module: *mut c_void, name: &[u8]) -> Option<T> {
        let ptr = unsafe { GetProcAddress(module, name.as_ptr() as *const i8) };
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute_copy(&ptr) })
        }
    }

    fn open() -> Option<Self> {
        let candidates = [
            "nvml.dll",
            r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
        ];

        let mut module: *mut c_void = ptr::null_mut();
        for path in candidates {
            let wide = to_wide(path);
            let h = unsafe { LoadLibraryW(wide.as_ptr()) };
            if !h.is_null() {
                module = h;
                break;
            }
        }
        if module.is_null() {
            return None;
        }

        let init_fn: FnNvmlInit = Self::load_sym(module, b"nvmlInit_v2\0")
            .or_else(|| Self::load_sym(module, b"nvmlInit\0"))?;
        let shutdown_fn: FnNvmlShutdown = Self::load_sym(module, b"nvmlShutdown\0")?;
        let get_handle: FnNvmlGetHandle =
            Self::load_sym(module, b"nvmlDeviceGetHandleByIndex_v2\0")
                .or_else(|| Self::load_sym(module, b"nvmlDeviceGetHandleByIndex\0"))?;
        let get_util: FnNvmlGetUtil =
            Self::load_sym(module, b"nvmlDeviceGetUtilizationRates\0")?;

        if unsafe { init_fn() } != NVML_SUCCESS {
            unsafe { FreeLibrary(module) };
            return None;
        }

        let mut device: *mut c_void = ptr::null_mut();
        if unsafe { get_handle(0, &mut device) } != NVML_SUCCESS || device.is_null() {
            unsafe {
                shutdown_fn();
                FreeLibrary(module);
            }
            return None;
        }

        let gpu_name = Self::load_sym::<FnNvmlGetName>(module, b"nvmlDeviceGetName\0").and_then(
            |get_name| {
                let mut buf = [0i8; 96];
                if unsafe { get_name(device, buf.as_mut_ptr(), buf.len() as u32) } == NVML_SUCCESS {
                    let s = unsafe { CStr::from_ptr(buf.as_ptr()) }
                        .to_string_lossy()
                        .trim()
                        .to_string();
                    if s.is_empty() { None } else { Some(s) }
                } else {
                    None
                }
            },
        );

        Some(Self {
            module,
            device,
            gpu_name,
            shutdown_fn,
            get_util,
            get_power: Self::load_sym(module, b"nvmlDeviceGetPowerUsage\0"),
            get_clock: Self::load_sym(module, b"nvmlDeviceGetClockInfo\0"),
            get_mem: Self::load_sym(module, b"nvmlDeviceGetMemoryInfo\0"),
            get_temp: Self::load_sym(module, b"nvmlDeviceGetTemperature\0"),
        })
    }

    fn collect(&self, total_ram: u64) -> (GpuStats, ThermalStats) {
        let mut util = NvmlUtilization::default();
        let usage_percent = if unsafe { (self.get_util)(self.device, &mut util) } == NVML_SUCCESS {
            (util.gpu as f32).clamp(0.0, 100.0)
        } else {
            0.0
        };

        let power_watts = self
            .get_power
            .and_then(|f| {
                let mut mw = 0u32;
                if unsafe { f(self.device, &mut mw) } == NVML_SUCCESS {
                    Some(mw as f32 / 1000.0)
                } else {
                    None
                }
            })
            .unwrap_or(0.0);

        let frequency_mhz = self
            .get_clock
            .and_then(|f| {
                let mut mhz = 0u32;
                if unsafe { f(self.device, NVML_CLOCK_GRAPHICS, &mut mhz) } == NVML_SUCCESS {
                    Some(mhz)
                } else {
                    None
                }
            })
            .unwrap_or(0);

        let (vram_used_bytes, vram_total_bytes) = self
            .get_mem
            .and_then(|f| {
                let mut mem = NvmlMemory::default();
                if unsafe { f(self.device, &mut mem) } == NVML_SUCCESS {
                    Some((mem.used, mem.total))
                } else {
                    None
                }
            })
            .unwrap_or((0, total_ram));

        let gpu_temp_c = self
            .get_temp
            .and_then(|f| {
                let mut temp = 0u32;
                if unsafe { f(self.device, NVML_TEMPERATURE_GPU, &mut temp) } == NVML_SUCCESS {
                    Some(temp as f32)
                } else {
                    None
                }
            })
            .unwrap_or(0.0);

        (
            GpuStats {
                name: self.gpu_name.clone(),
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
        )
    }
}

// ============================================================================
// 3. Windows Collector (Direct NVML FFI + Non-Blocking WMI Fallback)
// ============================================================================

pub struct WindowsCollector {
    nvml: Option<NvmlClient>,
    fallback_gpu: Arc<Mutex<(Option<String>, u64)>>,
}

impl WindowsCollector {
    pub fn new() -> Self {
        let nvml = NvmlClient::open();
        let fallback_gpu = Arc::new(Mutex::new((None, 0)));

        // Only query WMI asynchronously if NVML is unavailable (AMD/Intel GPUs),
        // preventing the ~1,000 ms PowerShell cold-startup freeze.
        if nvml.is_none() {
            let slot = Arc::clone(&fallback_gpu);
            let _ = std::thread::Builder::new()
                .name("moniqa-win-wmi".to_string())
                .spawn(move || {
                    let info = query_wmi_gpu_info();
                    if let Ok(mut guard) = slot.lock() {
                        *guard = info;
                    }
                });
        }

        Self { nvml, fallback_gpu }
    }

    pub fn collect(&mut self, total_ram: u64) -> (GpuStats, ThermalStats, Vec<FanStats>) {
        if let Some(nvml) = &self.nvml {
            let (gpu, thermal) = nvml.collect(total_ram);
            return (gpu, thermal, Vec::new());
        }

        let (name, vram_total_raw) = self
            .fallback_gpu
            .lock()
            .map(|g| g.clone())
            .unwrap_or((None, 0));

        let vram_total = if vram_total_raw > 0 {
            vram_total_raw
        } else {
            total_ram
        };

        (
            GpuStats {
                name,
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
    if ok == 0
        || status.battery_flag == 128
        || status.battery_flag == 255
        || status.battery_life_percent > 100
    {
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
    let vram = val.get("AdapterRAM").and_then(|v| v.as_u64()).unwrap_or(0);

    (name, vram)
}
