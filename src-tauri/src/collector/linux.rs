#[cfg(target_os = "linux")]
use crate::models::{BatteryStats, FanStats, GpuStats, ThermalStats};

// ============================================================================
// Pure, cross-platform testable parsers for Linux /proc and /sys telemetry
// ============================================================================

/// Returns true if a `/proc/diskstats` device name is a whole physical block device
/// (excluding partitions and virtual devices to avoid double-counting I/O).
pub fn is_physical_block_device(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with("loop")
        || name.starts_with("ram")
        || name.starts_with("dm-")
        || name.starts_with("sr")
        || name.starts_with("zram")
        || name.starts_with("fd")
        || name.starts_with("md")
    {
        return false;
    }

    if name.starts_with("nvme") || name.starts_with("mmcblk") {
        // Whole disk: `nvme0n1`, `mmcblk0`; partition: `nvme0n1p1`, `mmcblk0p2`
        return !name
            .rsplit_once('p')
            .is_some_and(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()));
    }

    if name.starts_with("sd")
        || name.starts_with("vd")
        || name.starts_with("hd")
        || name.starts_with("xvd")
    {
        // Whole disk ends with ASCII letter (`sda`, `vdb`); partition ends with digit (`sda1`)
        return name.bytes().last().is_some_and(|b| b.is_ascii_alphabetic());
    }

    false
}

/// Parses `/proc/diskstats` and returns cumulative `(read_bytes, write_bytes)`.
pub fn parse_proc_diskstats(content: &str) -> (u64, u64) {
    let mut total_read_sectors = 0u64;
    let mut total_write_sectors = 0u64;

    for line in content.lines() {
        let mut cols = line.split_whitespace();
        let _major = cols.next();
        let _minor = cols.next();
        let Some(dev_name) = cols.next() else {
            continue;
        };
        if !is_physical_block_device(dev_name) {
            continue;
        }
        // Fields after name:
        // 0: reads completed, 1: reads merged, 2: sectors read, 3: ms reading,
        // 4: writes completed, 5: writes merged, 6: sectors written
        let rd_sectors = cols.nth(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let wr_sectors = cols.nth(3).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        total_read_sectors = total_read_sectors.saturating_add(rd_sectors);
        total_write_sectors = total_write_sectors.saturating_add(wr_sectors);
    }

    (
        total_read_sectors.saturating_mul(512),
        total_write_sectors.saturating_mul(512),
    )
}

/// Parses AMD `pp_dpm_sclk` sysfs output (e.g. `1: 1250Mhz *`) and extracts the active clock in MHz.
pub fn parse_amd_dpm_active_mhz(content: &str) -> Option<u32> {
    for line in content.lines() {
        if line.contains('*') {
            for token in line.split_whitespace() {
                let digits = token
                    .trim_end_matches(|c: char| !c.is_ascii_digit());
                if !digits.is_empty() && token.to_ascii_lowercase().contains("mhz") {
                    if let Ok(mhz) = digits.parse::<u32>() {
                        return Some(mhz);
                    }
                }
            }
        }
    }
    None
}

// ============================================================================
// Linux-only Native Collectors (/proc, /sys/class/hwmon, /sys/class/drm, NVML)
// ============================================================================

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::ffi::{CStr, c_void};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::ptr;

    const RTLD_LAZY: i32 = 1;
    const NVML_SUCCESS: i32 = 0;
    const NVML_CLOCK_GRAPHICS: u32 = 0;
    const NVML_TEMPERATURE_GPU: u32 = 0;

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

    unsafe extern "C" {
        fn dlopen(filename: *const i8, flag: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const i8) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> i32;
    }

    type FnNvmlInit = unsafe extern "C" fn() -> i32;
    type FnNvmlShutdown = unsafe extern "C" fn() -> i32;
    type FnNvmlGetHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
    type FnNvmlGetName = unsafe extern "C" fn(*mut c_void, *mut i8, u32) -> i32;
    type FnNvmlGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
    type FnNvmlGetPower = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
    type FnNvmlGetClock = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
    type FnNvmlGetMem = unsafe extern "C" fn(*mut c_void, *mut NvmlMemory) -> i32;
    type FnNvmlGetTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;

    fn read_trimmed(path: &Path) -> Option<String> {
        fs::read_to_string(path).ok().map(|s| s.trim().to_string())
    }

    fn read_u64(path: &Path) -> Option<u64> {
        read_trimmed(path)?.parse::<u64>().ok()
    }

    fn read_i64(path: &Path) -> Option<i64> {
        read_trimmed(path)?.parse::<i64>().ok()
    }

    /// Reads cumulative disk read/write bytes from `/proc/diskstats` (~20 us).
    pub fn read_total_disk_io_bytes() -> (u64, u64) {
        fs::read_to_string("/proc/diskstats")
            .map(|c| parse_proc_diskstats(&c))
            .unwrap_or((0, 0))
    }

    /// Reads battery telemetry directly from `/sys/class/power_supply/BAT*` (~50 us).
    pub fn collect_battery_linux() -> BatteryStats {
        let base = Path::new("/sys/class/power_supply");
        let Ok(entries) = fs::read_dir(base) else {
            return no_battery();
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let is_bat = read_trimmed(&path.join("type"))
                .is_some_and(|t| t.eq_ignore_ascii_case("battery"));
            if !is_bat {
                continue;
            }

            let charge_percent = read_u64(&path.join("capacity"))
                .map(|v| (v as f32).clamp(0.0, 100.0))
                .unwrap_or(0.0);
            let is_charging = read_trimmed(&path.join("status"))
                .is_some_and(|s| s.eq_ignore_ascii_case("charging"));
            let cycle_count = read_u64(&path.join("cycle_count"))
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&c| c > 0);

            let health_percent = read_u64(&path.join("energy_full"))
                .zip(read_u64(&path.join("energy_full_design")))
                .or_else(|| {
                    read_u64(&path.join("charge_full"))
                        .zip(read_u64(&path.join("charge_full_design")))
                })
                .and_then(|(full, design)| {
                    if design > 0 {
                        Some(((full as f64 / design as f64) * 100.0).clamp(0.0, 100.0) as f32)
                    } else {
                        None
                    }
                });

            let temperature_c = read_i64(&path.join("temp"))
                .map(|raw| raw as f32 / 10.0)
                .filter(|&t| t > -20.0 && t < 120.0);

            return BatteryStats {
                has_battery: true,
                charge_percent,
                is_charging,
                health_percent,
                cycle_count,
                temperature_c,
            };
        }

        no_battery()
    }

    fn no_battery() -> BatteryStats {
        BatteryStats {
            has_battery: false,
            charge_percent: 100.0,
            is_charging: false,
            health_percent: None,
            cycle_count: None,
            temperature_c: None,
        }
    }

    struct NvmlLinux {
        handle: *mut c_void,
        device: *mut c_void,
        gpu_name: Option<String>,
        shutdown_fn: FnNvmlShutdown,
        get_util: FnNvmlGetUtil,
        get_power: Option<FnNvmlGetPower>,
        get_clock: Option<FnNvmlGetClock>,
        get_mem: Option<FnNvmlGetMem>,
        get_temp: Option<FnNvmlGetTemp>,
    }

    unsafe impl Send for NvmlLinux {}

    impl Drop for NvmlLinux {
        fn drop(&mut self) {
            unsafe {
                (self.shutdown_fn)();
                if !self.handle.is_null() {
                    dlclose(self.handle);
                }
            }
        }
    }

    impl NvmlLinux {
        fn load_sym<T>(handle: *mut c_void, sym: &[u8]) -> Option<T> {
            let ptr = unsafe { dlsym(handle, sym.as_ptr() as *const i8) };
            if ptr.is_null() {
                None
            } else {
                Some(unsafe { std::mem::transmute_copy(&ptr) })
            }
        }

        fn open() -> Option<Self> {
            let handle = unsafe {
                let h = dlopen(b"libnvidia-ml.so.1\0".as_ptr() as *const i8, RTLD_LAZY);
                if h.is_null() {
                    dlopen(b"libnvidia-ml.so\0".as_ptr() as *const i8, RTLD_LAZY)
                } else {
                    h
                }
            };
            if handle.is_null() {
                return None;
            }

            let init_fn: FnNvmlInit = Self::load_sym(handle, b"nvmlInit_v2\0")
                .or_else(|| Self::load_sym(handle, b"nvmlInit\0"))?;
            let shutdown_fn: FnNvmlShutdown = Self::load_sym(handle, b"nvmlShutdown\0")?;
            let get_handle: FnNvmlGetHandle =
                Self::load_sym(handle, b"nvmlDeviceGetHandleByIndex_v2\0")
                    .or_else(|| Self::load_sym(handle, b"nvmlDeviceGetHandleByIndex\0"))?;
            let get_util: FnNvmlGetUtil =
                Self::load_sym(handle, b"nvmlDeviceGetUtilizationRates\0")?;

            if unsafe { init_fn() } != NVML_SUCCESS {
                unsafe { dlclose(handle) };
                return None;
            }

            let mut device: *mut c_void = ptr::null_mut();
            if unsafe { get_handle(0, &mut device) } != NVML_SUCCESS || device.is_null() {
                unsafe {
                    shutdown_fn();
                    dlclose(handle);
                }
                return None;
            }

            let gpu_name = Self::load_sym::<FnNvmlGetName>(handle, b"nvmlDeviceGetName\0")
                .and_then(|f| {
                    let mut buf = [0i8; 96];
                    if unsafe { f(device, buf.as_mut_ptr(), buf.len() as u32) } == NVML_SUCCESS {
                        let s = unsafe { CStr::from_ptr(buf.as_ptr()) }
                            .to_string_lossy()
                            .trim()
                            .to_string();
                        if s.is_empty() { None } else { Some(s) }
                    } else {
                        None
                    }
                });

            Some(Self {
                handle,
                device,
                gpu_name,
                shutdown_fn,
                get_util,
                get_power: Self::load_sym(handle, b"nvmlDeviceGetPowerUsage\0"),
                get_clock: Self::load_sym(handle, b"nvmlDeviceGetClockInfo\0"),
                get_mem: Self::load_sym(handle, b"nvmlDeviceGetMemoryInfo\0"),
                get_temp: Self::load_sym(handle, b"nvmlDeviceGetTemperature\0"),
            })
        }

        fn collect(&self, total_ram: u64) -> (GpuStats, Option<f32>) {
            let mut util = NvmlUtilization::default();
            let usage_percent =
                if unsafe { (self.get_util)(self.device, &mut util) } == NVML_SUCCESS {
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

            let gpu_temp = self.get_temp.and_then(|f| {
                let mut temp = 0u32;
                if unsafe { f(self.device, NVML_TEMPERATURE_GPU, &mut temp) } == NVML_SUCCESS {
                    Some(temp as f32)
                } else {
                    None
                }
            });

            (
                GpuStats {
                    name: self.gpu_name.clone(),
                    usage_percent,
                    power_watts,
                    frequency_mhz,
                    vram_used_bytes,
                    vram_total_bytes,
                },
                gpu_temp,
            )
        }
    }

    struct AmdDrmPaths {
        name: Option<String>,
        busy_path: PathBuf,
        vram_used_path: PathBuf,
        vram_total_path: PathBuf,
        sclk_path: PathBuf,
        power_path: Option<PathBuf>,
        temp_path: Option<PathBuf>,
    }

    impl AmdDrmPaths {
        fn discover() -> Option<Self> {
            let drm = Path::new("/sys/class/drm");
            let entries = fs::read_dir(drm).ok()?;
            for entry in entries.flatten() {
                let fname = entry.file_name();
                let fname_str = fname.to_string_lossy();
                if !fname_str.starts_with("card") || fname_str.contains('-') {
                    continue;
                }
                let dev = entry.path().join("device");
                let busy_path = dev.join("gpu_busy_percent");
                if !busy_path.exists() {
                    continue;
                }

                let mut power_path = None;
                let mut temp_path = None;
                if let Ok(hwmons) = fs::read_dir(dev.join("hwmon")) {
                    for hw in hwmons.flatten() {
                        let p = hw.path();
                        if power_path.is_none() && p.join("power1_average").exists() {
                            power_path = Some(p.join("power1_average"));
                        }
                        if temp_path.is_none() && p.join("temp1_input").exists() {
                            temp_path = Some(p.join("temp1_input"));
                        }
                    }
                }

                let name = read_trimmed(&dev.join("product_name"))
                    .or_else(|| Some("AMD Radeon GPU".to_string()));

                return Some(Self {
                    name,
                    busy_path,
                    vram_used_path: dev.join("mem_info_vram_used"),
                    vram_total_path: dev.join("mem_info_vram_total"),
                    sclk_path: dev.join("pp_dpm_sclk"),
                    power_path,
                    temp_path,
                });
            }
            None
        }

        fn collect(&self, total_ram: u64) -> (GpuStats, Option<f32>) {
            let usage_percent = read_u64(&self.busy_path)
                .map(|v| (v as f32).clamp(0.0, 100.0))
                .unwrap_or(0.0);
            let vram_used_bytes = read_u64(&self.vram_used_path).unwrap_or(0);
            let vram_total_bytes = read_u64(&self.vram_total_path).unwrap_or(total_ram);
            let power_watts = self
                .power_path
                .as_deref()
                .and_then(read_u64)
                .map(|uw| uw as f32 / 1_000_000.0)
                .unwrap_or(0.0);
            let frequency_mhz = fs::read_to_string(&self.sclk_path)
                .ok()
                .and_then(|c| parse_amd_dpm_active_mhz(&c))
                .unwrap_or(0);
            let temp = self
                .temp_path
                .as_deref()
                .and_then(read_i64)
                .map(|mc| mc as f32 / 1000.0)
                .filter(|&t| t > 0.0 && t < 130.0);

            (
                GpuStats {
                    name: self.name.clone(),
                    usage_percent,
                    power_watts,
                    frequency_mhz,
                    vram_used_bytes,
                    vram_total_bytes,
                },
                temp,
            )
        }
    }

    /// Cached sysfs paths for CPU/GPU temperatures and cooling fans (zero directory walks per tick).
    pub struct LinuxCollector {
        nvml: Option<NvmlLinux>,
        amd_drm: Option<AmdDrmPaths>,
        cpu_temp_path: Option<PathBuf>,
        gpu_temp_path: Option<PathBuf>,
        fan_paths: Vec<(String, PathBuf)>,
    }

    impl LinuxCollector {
        pub fn new() -> Self {
            let nvml = NvmlLinux::open();
            let amd_drm = if nvml.is_none() {
                AmdDrmPaths::discover()
            } else {
                None
            };

            let mut cpu_temp_path: Option<PathBuf> = None;
            let mut cpu_temp_prio: u8 = 0;
            let mut gpu_temp_path: Option<PathBuf> = None;
            let mut fan_paths: Vec<(String, PathBuf)> = Vec::new();

            if let Ok(entries) = fs::read_dir("/sys/class/hwmon") {
                for entry in entries.flatten() {
                    let dir = entry.path();
                    let driver = read_trimmed(&dir.join("name"))
                        .unwrap_or_default()
                        .to_ascii_lowercase();

                    let temp1 = dir.join("temp1_input");
                    if temp1.exists() {
                        let prio = match driver.as_str() {
                            "coretemp" | "k10temp" | "zenpower" => 3,
                            "cpu_thermal" | "x86_pkg_temp" => 2,
                            "acpitz" => 1,
                            _ => 0,
                        };
                        if prio > cpu_temp_prio {
                            cpu_temp_prio = prio;
                            cpu_temp_path = Some(temp1.clone());
                        }
                        if gpu_temp_path.is_none()
                            && matches!(driver.as_str(), "amdgpu" | "nouveau" | "radeon" | "i915")
                        {
                            gpu_temp_path = Some(temp1);
                        }
                    }

                    // Discover up to 8 fans per hwmon device
                    for idx in 1..=8 {
                        let fan_in = dir.join(format!("fan{}_input", idx));
                        if fan_in.exists() {
                            let label = read_trimmed(&dir.join(format!("fan{}_label", idx)))
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| format!("Fan {}", fan_paths.len() + 1));
                            fan_paths.push((label, fan_in));
                        }
                    }
                }
            }

            Self {
                nvml,
                amd_drm,
                cpu_temp_path,
                gpu_temp_path,
                fan_paths,
            }
        }

        pub fn collect_cpu_temp_only(&self) -> f32 {
            self.cpu_temp_path
                .as_deref()
                .and_then(read_i64)
                .map(|mc| mc as f32 / 1000.0)
                .filter(|&t| t > 0.0 && t < 130.0)
                .unwrap_or(0.0)
        }

        pub fn collect(&mut self, total_ram: u64) -> (GpuStats, ThermalStats, Vec<FanStats>) {
            let (gpu_stats, gpu_temp_override) = if let Some(nvml) = &self.nvml {
                nvml.collect(total_ram)
            } else if let Some(amd) = &self.amd_drm {
                amd.collect(total_ram)
            } else {
                (
                    GpuStats {
                        name: None,
                        usage_percent: 0.0,
                        power_watts: 0.0,
                        frequency_mhz: 0,
                        vram_used_bytes: 0,
                        vram_total_bytes: total_ram,
                    },
                    None,
                )
            };

            let cpu_temp_c = self.collect_cpu_temp_only();
            let gpu_temp_c = gpu_temp_override
                .or_else(|| {
                    self.gpu_temp_path
                        .as_deref()
                        .and_then(read_i64)
                        .map(|mc| mc as f32 / 1000.0)
                        .filter(|&t| t > 0.0 && t < 130.0)
                })
                .unwrap_or(0.0);

            let package_temp_c = if cpu_temp_c > 0.0 && gpu_temp_c > 0.0 {
                Some((cpu_temp_c + gpu_temp_c) / 2.0)
            } else if cpu_temp_c > 0.0 {
                Some(cpu_temp_c)
            } else {
                None
            };

            let fans: Vec<FanStats> = self
                .fan_paths
                .iter()
                .enumerate()
                .filter_map(|(i, (label, path))| {
                    let rpm = read_u64(path)? as u32;
                    Some(FanStats {
                        index: i,
                        name: label.clone(),
                        rpm,
                    })
                })
                .collect();

            (
                gpu_stats,
                ThermalStats {
                    cpu_temp_c,
                    gpu_temp_c,
                    package_temp_c,
                    battery_temp_c: None,
                },
                fans,
            )
        }
    }
}

#[cfg(target_os = "linux")]
pub use imp::{LinuxCollector, collect_battery_linux, read_total_disk_io_bytes};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_physical_block_device_filter() {
        assert!(is_physical_block_device("sda"));
        assert!(is_physical_block_device("vda"));
        assert!(is_physical_block_device("nvme0n1"));
        assert!(is_physical_block_device("mmcblk0"));

        assert!(!is_physical_block_device("sda1"));
        assert!(!is_physical_block_device("vda2"));
        assert!(!is_physical_block_device("nvme0n1p1"));
        assert!(!is_physical_block_device("mmcblk0p2"));
        assert!(!is_physical_block_device("loop0"));
        assert!(!is_physical_block_device("dm-0"));
        assert!(!is_physical_block_device("zram0"));
    }

    #[test]
    fn test_parse_proc_diskstats() {
        let sample = "\
   8       0 sda 100 0 2000 50 40 0 1000 20 0 10 70
   8       1 sda1 100 0 2000 50 40 0 1000 20 0 10 70
 259       0 nvme0n1 500 0 4000 10 200 0 3000 10 0 5 20
 259       1 nvme0n1p1 500 0 4000 10 200 0 3000 10 0 5 20
   7       0 loop0 10 0 9999 0 0 0 0 0 0 0 0
";
        let (r, w) = parse_proc_diskstats(sample);
        // sda (2000 rd, 1000 wr) + nvme0n1 (4000 rd, 3000 wr) = 6000 rd, 4000 wr sectors * 512
        assert_eq!(r, 6000 * 512);
        assert_eq!(w, 4000 * 512);
    }

    #[test]
    fn test_parse_amd_dpm_active_mhz() {
        let sample = "0: 500Mhz \n1: 1245Mhz *\n2: 2400Mhz \n";
        assert_eq!(parse_amd_dpm_active_mhz(sample), Some(1245));
        assert_eq!(parse_amd_dpm_active_mhz("0: 500Mhz \n"), None);
    }
}
