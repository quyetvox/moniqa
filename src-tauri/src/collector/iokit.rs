#![cfg(target_os = "macos")]
#![allow(non_upper_case_globals, non_camel_case_types)]

use crate::models::{BatteryStats, FanStats, GpuStats, ThermalStats};
use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::{Mutex, OnceLock};

type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFMutableDictionaryRef = *mut c_void;
type CFStringRef = *const c_void;
type CFNumberRef = *const c_void;
type CFDataRef = *const c_void;
type CFIndex = isize;

type io_object_t = u32;
type io_iterator_t = u32;
type io_registry_entry_t = u32;
type io_service_t = u32;
type io_connect_t = u32;
type kern_return_t = i32;

const KERN_SUCCESS: kern_return_t = 0;
const kIOMainPortDefault: u32 = 0;
const kCFAllocatorDefault: CFAllocatorRef = ptr::null();
const kCFStringEncodingUTF8: u32 = 0x0800_0100;
const kCFNumberSInt64Type: CFIndex = 4;
const kCFNumberFloat64Type: CFIndex = 6;

const KERNEL_INDEX_SMC: u32 = 2;
const SMC_CMD_READ_BYTES: u8 = 5;
const SMC_CMD_READ_KEYINFO: u8 = 9;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const i8) -> CFMutableDictionaryRef;
    fn IOServiceGetMatchingServices(
        main_port: u32,
        matching: CFMutableDictionaryRef,
        existing: *mut io_iterator_t,
    ) -> kern_return_t;
    fn IOIteratorNext(iterator: io_iterator_t) -> io_object_t;
    fn IOObjectRelease(object: io_object_t) -> kern_return_t;
    fn IORegistryEntryCreateCFProperties(
        entry: io_registry_entry_t,
        properties: *mut CFMutableDictionaryRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> kern_return_t;
    fn IORegistryEntryGetParentEntry(
        entry: io_registry_entry_t,
        plane: *const i8,
        parent: *mut io_registry_entry_t,
    ) -> kern_return_t;
    fn IOObjectGetClass(object: io_object_t, class_name: *mut i8) -> kern_return_t;
    fn IOServiceOpen(
        service: io_service_t,
        owning_task: u32,
        type_: u32,
        connect: *mut io_connect_t,
    ) -> kern_return_t;
    fn IOServiceClose(connect: io_connect_t) -> kern_return_t;
    fn IOConnectCallStructMethod(
        connection: io_connect_t,
        selector: u32,
        input_struct: *const c_void,
        input_struct_cnt: usize,
        output_struct: *mut c_void,
        output_struct_cnt: *mut usize,
    ) -> kern_return_t;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const i8,
        encoding: u32,
    ) -> CFStringRef;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut i8,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> u8;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: CFNumberRef, the_type: CFIndex, value_ptr: *mut c_void) -> u8;
    fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFDataGetTypeID() -> usize;
    fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
    fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
}

unsafe extern "C" {
    fn mach_task_self() -> u32;
}

struct CfGuard(CFTypeRef);
impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

struct IoObj(io_object_t);
impl Drop for IoObj {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { IOObjectRelease(self.0) };
        }
    }
}

/// Process-lifetime cached immutable CFStringRef (zero allocation on hot path).
struct CfKey(CFStringRef);
unsafe impl Send for CfKey {}
unsafe impl Sync for CfKey {}

fn cached_cf_key(cell: &'static OnceLock<CfKey>, c_bytes: &'static [u8]) -> CFStringRef {
    cell.get_or_init(|| {
        let ptr = unsafe {
            CFStringCreateWithCString(
                kCFAllocatorDefault,
                c_bytes.as_ptr() as *const i8,
                kCFStringEncodingUTF8,
            )
        };
        CfKey(ptr)
    })
    .0
}

macro_rules! cf_key {
    ($s:literal) => {{
        static KEY: OnceLock<CfKey> = OnceLock::new();
        cached_cf_key(&KEY, concat!($s, "\0").as_bytes())
    }};
}

#[inline]
fn dict_get_raw(dict: CFDictionaryRef, key: CFStringRef) -> CFTypeRef {
    if dict.is_null() || key.is_null() {
        return ptr::null();
    }
    unsafe { CFDictionaryGetValue(dict, key as *const c_void) }
}

fn dict_get_dict(dict: CFDictionaryRef, key: CFStringRef) -> Option<CFDictionaryRef> {
    let val = dict_get_raw(dict, key);
    if val.is_null() {
        return None;
    }
    if unsafe { CFGetTypeID(val) == CFDictionaryGetTypeID() } {
        Some(val as CFDictionaryRef)
    } else {
        None
    }
}

fn dict_get_i64(dict: CFDictionaryRef, key: CFStringRef) -> Option<i64> {
    let val = dict_get_raw(dict, key);
    if val.is_null() || unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    let mut out: i64 = 0;
    let ok = unsafe {
        CFNumberGetValue(
            val as CFNumberRef,
            kCFNumberSInt64Type,
            &mut out as *mut _ as *mut c_void,
        )
    };
    if ok != 0 { Some(out) } else { None }
}

fn dict_get_f64(dict: CFDictionaryRef, key: CFStringRef) -> Option<f64> {
    let val = dict_get_raw(dict, key);
    if val.is_null() || unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    let mut out: f64 = 0.0;
    let ok = unsafe {
        CFNumberGetValue(
            val as CFNumberRef,
            kCFNumberFloat64Type,
            &mut out as *mut _ as *mut c_void,
        )
    };
    if ok != 0 && out.is_finite() { Some(out) } else { None }
}

fn dict_get_bool(dict: CFDictionaryRef, key: CFStringRef) -> Option<bool> {
    let val = dict_get_raw(dict, key);
    if val.is_null() {
        return None;
    }
    let tid = unsafe { CFGetTypeID(val) };
    if tid == unsafe { CFBooleanGetTypeID() } {
        Some(unsafe { CFBooleanGetValue(val) } != 0)
    } else if tid == unsafe { CFNumberGetTypeID() } {
        let mut out: i64 = 0;
        let ok = unsafe {
            CFNumberGetValue(
                val as CFNumberRef,
                kCFNumberSInt64Type,
                &mut out as *mut _ as *mut c_void,
            )
        };
        if ok != 0 { Some(out != 0) } else { None }
    } else {
        None
    }
}

fn dict_get_string_or_data(dict: CFDictionaryRef, key: CFStringRef) -> Option<String> {
    let val = dict_get_raw(dict, key);
    if val.is_null() {
        return None;
    }
    let tid = unsafe { CFGetTypeID(val) };
    if tid == unsafe { CFStringGetTypeID() } {
        let mut buf = [0i8; 256];
        let ok = unsafe {
            CFStringGetCString(
                val as CFStringRef,
                buf.as_mut_ptr(),
                256,
                kCFStringEncodingUTF8,
            )
        };
        if ok != 0 {
            let s = unsafe { CStr::from_ptr(buf.as_ptr()) }
                .to_string_lossy()
                .trim()
                .to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    } else if tid == unsafe { CFDataGetTypeID() } {
        let len = unsafe { CFDataGetLength(val as CFDataRef) };
        if len > 0 {
            let bytes = unsafe {
                std::slice::from_raw_parts(CFDataGetBytePtr(val as CFDataRef), len as usize)
            };
            let trimmed = bytes.split(|&b| b == 0).next().unwrap_or(bytes);
            let s = String::from_utf8_lossy(trimmed).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

// ============================================================================
// 0. Battery via AppleSmartBattery (Direct IOKit — zero subprocess spawn!)
// ============================================================================

/// Reads AppleSmartBattery directly via IOKit without spawning `ioreg`.
/// Returns `None` if no AppleSmartBattery service exists (e.g., desktop Mac / sandbox).
pub fn read_battery_iokit() -> Option<BatteryStats> {
    let matching = unsafe { IOServiceMatching(b"AppleSmartBattery\0".as_ptr() as *const i8) };
    if matching.is_null() {
        return None;
    }

    let mut iter: io_iterator_t = 0;
    let kr = unsafe { IOServiceGetMatchingServices(kIOMainPortDefault, matching, &mut iter) };
    if kr != KERN_SUCCESS {
        return None;
    }
    let _iter_guard = IoObj(iter);

    let service = unsafe { IOIteratorNext(iter) };
    if service == 0 {
        return None;
    }
    let _svc_guard = IoObj(service);

    let mut props: CFMutableDictionaryRef = ptr::null_mut();
    let kr = unsafe {
        IORegistryEntryCreateCFProperties(service, &mut props, kCFAllocatorDefault, 0)
    };
    if kr != KERN_SUCCESS || props.is_null() {
        return None;
    }
    let _props_guard = CfGuard(props);

    let current_capacity = dict_get_i64(props, cf_key!("CurrentCapacity")).map(|v| v as f32);
    let max_capacity = dict_get_i64(props, cf_key!("MaxCapacity")).map(|v| v as f32);
    let is_charging = dict_get_bool(props, cf_key!("IsCharging")).unwrap_or(false);
    let cycle_count = dict_get_i64(props, cf_key!("CycleCount"))
        .and_then(|v| u32::try_from(v).ok());
    let temperature_c = dict_get_i64(props, cf_key!("Temperature"))
        .map(|raw| raw as f32 / 100.0);

    Some(BatteryStats {
        has_battery: true,
        charge_percent: current_capacity.unwrap_or(0.0).clamp(0.0, 100.0),
        is_charging,
        health_percent: max_capacity,
        cycle_count,
        temperature_c,
    })
}

// ============================================================================
// 1. Disk I/O via IOBlockStorageDriver (with cached service handles)
// ============================================================================

/// Cached handles to `IOBlockStorageDriver` services so we avoid re-walking
/// the IORegistry service tree on every single tick.
pub struct DiskIoReader {
    services: Vec<IoObj>,
    ticks_since_rescan: u32,
}

impl DiskIoReader {
    pub fn new() -> Self {
        let mut r = Self {
            services: Vec::new(),
            ticks_since_rescan: 0,
        };
        r.rescan();
        r
    }

    fn rescan(&mut self) {
        self.services.clear();
        self.ticks_since_rescan = 0;

        let matching =
            unsafe { IOServiceMatching(b"IOBlockStorageDriver\0".as_ptr() as *const i8) };
        if matching.is_null() {
            return;
        }
        let mut iter: io_iterator_t = 0;
        let kr = unsafe { IOServiceGetMatchingServices(kIOMainPortDefault, matching, &mut iter) };
        if kr != KERN_SUCCESS {
            return;
        }
        let _iter_guard = IoObj(iter);

        loop {
            let service = unsafe { IOIteratorNext(iter) };
            if service == 0 {
                break;
            }
            self.services.push(IoObj(service));
        }
    }

    pub fn read_total_bytes(&mut self) -> (u64, u64) {
        self.ticks_since_rescan = self.ticks_since_rescan.wrapping_add(1);
        if self.services.is_empty() || self.ticks_since_rescan >= 30 {
            self.rescan();
        }

        let k_stats = cf_key!("Statistics");
        let k_read = cf_key!("Bytes (Read)");
        let k_write = cf_key!("Bytes (Write)");

        let mut total_read: u64 = 0;
        let mut total_write: u64 = 0;
        let mut any_failed = false;

        for svc in &self.services {
            let mut props: CFMutableDictionaryRef = ptr::null_mut();
            let kr = unsafe {
                IORegistryEntryCreateCFProperties(svc.0, &mut props, kCFAllocatorDefault, 0)
            };
            if kr == KERN_SUCCESS && !props.is_null() {
                let _props_guard = CfGuard(props);
                if let Some(stats) = dict_get_dict(props, k_stats) {
                    if let Some(r) = dict_get_i64(stats, k_read) {
                        total_read = total_read.saturating_add(r.max(0) as u64);
                    }
                    if let Some(w) = dict_get_i64(stats, k_write) {
                        total_write = total_write.saturating_add(w.max(0) as u64);
                    }
                }
            } else {
                any_failed = true;
            }
        }

        if any_failed {
            self.ticks_since_rescan = 30;
        }

        (total_read, total_write)
    }
}

/// Returns cumulative (total_read_bytes, total_written_bytes) across all block storage drivers.
pub fn read_total_disk_io_bytes() -> (u64, u64) {
    let mut reader = DiskIoReader::new();
    reader.read_total_bytes()
}

// ============================================================================
// 2. GPU Telemetry via IOAccelerator (+ IOPCIDevice parent)
// ============================================================================

#[derive(Debug, Clone)]
pub struct IokitGpuInfo {
    pub name: Option<String>,
    pub is_discrete: bool,
    pub usage_percent: f32,
    pub power_watts: f32,
    pub frequency_mhz: u32,
    pub vram_used_bytes: u64,
    pub vram_total_bytes: u64,
    pub temp_c: Option<f32>,
}

fn read_first_f64(dict: CFDictionaryRef, keys: &[CFStringRef]) -> Option<f64> {
    keys.iter().find_map(|&k| dict_get_f64(dict, k))
}

fn read_first_i64(dict: CFDictionaryRef, keys: &[CFStringRef]) -> Option<i64> {
    keys.iter().find_map(|&k| dict_get_i64(dict, k))
}

fn read_parent_pcie_gpu_info(accelerator: io_registry_entry_t) -> (Option<String>, u64) {
    let mut parent: io_registry_entry_t = 0;
    let kr = unsafe {
        IORegistryEntryGetParentEntry(
            accelerator,
            b"IOService\0".as_ptr() as *const i8,
            &mut parent,
        )
    };
    if kr != KERN_SUCCESS || parent == 0 {
        return (None, 0);
    }
    let _parent_guard = IoObj(parent);

    let mut props: CFMutableDictionaryRef = ptr::null_mut();
    let kr = unsafe {
        IORegistryEntryCreateCFProperties(parent, &mut props, kCFAllocatorDefault, 0)
    };
    if kr != KERN_SUCCESS || props.is_null() {
        return (None, 0);
    }
    let _props_guard = CfGuard(props);

    let model = dict_get_string_or_data(props, cf_key!("model"));
    let vram_mb = dict_get_i64(props, cf_key!("VRAM,totalMB"))
        .unwrap_or(0)
        .max(0) as u64;
    let vram_total = if vram_mb > 0 {
        vram_mb * 1024 * 1024
    } else if let Some(aty) = dict_get_i64(props, cf_key!("ATY,memsize")) {
        aty.max(0) as u64
    } else {
        0
    };

    (model, vram_total)
}

/// Collects GPU telemetry from IOKit `IOAccelerator`, preferring discrete GPUs over integrated GPUs.
pub fn collect_iokit_gpu(total_ram: u64) -> Option<IokitGpuInfo> {
    let matching = unsafe { IOServiceMatching(b"IOAccelerator\0".as_ptr() as *const i8) };
    if matching.is_null() {
        return None;
    }

    let mut iter: io_iterator_t = 0;
    let kr = unsafe { IOServiceGetMatchingServices(kIOMainPortDefault, matching, &mut iter) };
    if kr != KERN_SUCCESS {
        return None;
    }
    let _iter_guard = IoObj(iter);

    let k_perf = cf_key!("PerformanceStatistics");
    let k_model = cf_key!("model");
    let k_vram_free = cf_key!("vramFreeBytes");
    let usage_keys = [
        cf_key!("Device Utilization %"),
        cf_key!("GPU Activity(%)"),
        cf_key!("Renderer Utilization %"),
        cf_key!("Core Utilization %"),
    ];
    let vram_used_keys = [
        cf_key!("vramUsedBytes"),
        cf_key!("In use system memory"),
        cf_key!("In use system memory (driver)"),
    ];
    let freq_keys = [
        cf_key!("Core Clock(MHz)"),
        cf_key!("GPU Core Clock(MHz)"),
        cf_key!("Clock(MHz)"),
    ];
    let power_keys = [cf_key!("Total Power(W)"), cf_key!("GPU Power(W)")];
    let temp_keys = [cf_key!("Temperature(C)"), cf_key!("GPU Temperature(C)")];

    let mut best: Option<IokitGpuInfo> = None;

    loop {
        let service = unsafe { IOIteratorNext(iter) };
        if service == 0 {
            break;
        }
        let _svc_guard = IoObj(service);

        let mut class_buf = [0i8; 128];
        let _ = unsafe { IOObjectGetClass(service, class_buf.as_mut_ptr()) };
        let class_name = unsafe { CStr::from_ptr(class_buf.as_ptr()) }.to_string_lossy();

        let mut props: CFMutableDictionaryRef = ptr::null_mut();
        let kr = unsafe {
            IORegistryEntryCreateCFProperties(service, &mut props, kCFAllocatorDefault, 0)
        };
        if kr != KERN_SUCCESS || props.is_null() {
            continue;
        }
        let _props_guard = CfGuard(props);

        let Some(perf) = dict_get_dict(props, k_perf) else {
            continue;
        };

        let (parent_name, parent_vram_total) = read_parent_pcie_gpu_info(service);
        let name = parent_name.or_else(|| dict_get_string_or_data(props, k_model));

        let usage = read_first_f64(perf, &usage_keys)
            .unwrap_or(0.0)
            .clamp(0.0, 100.0) as f32;

        let vram_used = read_first_i64(perf, &vram_used_keys)
            .unwrap_or(0)
            .max(0) as u64;

        let vram_free = dict_get_i64(perf, k_vram_free).unwrap_or(0).max(0) as u64;
        let vram_total = if parent_vram_total > 0 {
            parent_vram_total
        } else if vram_used + vram_free > 0 {
            vram_used + vram_free
        } else {
            total_ram
        };

        let freq = read_first_f64(perf, &freq_keys)
            .unwrap_or(0.0)
            .max(0.0) as u32;

        let power = read_first_f64(perf, &power_keys)
            .unwrap_or(0.0)
            .max(0.0) as f32;

        let temp_c = read_first_f64(perf, &temp_keys)
            .map(|t| if t > 200.0 { (t / 100.0) as f32 } else { t as f32 })
            .filter(|&t| t > 0.0 && t < 130.0);

        let name_ref = name.as_deref().unwrap_or("");
        let is_intel =
            contains_ascii_ci(name_ref, "intel") || contains_ascii_ci(&class_name, "intel");
        let is_discrete = !is_intel
            && (parent_vram_total > 0
                || vram_free > 0
                || contains_ascii_ci(&class_name, "amd")
                || contains_ascii_ci(name_ref, "radeon")
                || contains_ascii_ci(name_ref, "nvidia"));

        let candidate = IokitGpuInfo {
            name,
            is_discrete,
            usage_percent: usage,
            power_watts: power,
            frequency_mhz: freq,
            vram_used_bytes: vram_used,
            vram_total_bytes: vram_total,
            temp_c,
        };

        // Keep best GPU inline without allocating a Vec + sorting.
        let replace = match &best {
            None => true,
            Some(cur) => {
                (candidate.is_discrete, candidate.vram_total_bytes)
                    > (cur.is_discrete, cur.vram_total_bytes)
                    || ((candidate.is_discrete, candidate.vram_total_bytes)
                        == (cur.is_discrete, cur.vram_total_bytes)
                        && candidate.usage_percent > cur.usage_percent)
            }
        };
        if replace {
            best = Some(candidate);
        }
    }

    best
}

pub fn to_gpu_stats(info: &IokitGpuInfo) -> GpuStats {
    GpuStats {
        name: info.name.clone(),
        usage_percent: info.usage_percent,
        power_watts: info.power_watts,
        frequency_mhz: info.frequency_mhz,
        vram_used_bytes: info.vram_used_bytes,
        vram_total_bytes: info.vram_total_bytes,
    }
}

// ============================================================================
// 3. AppleSMC Reader (Intel + Apple Silicon Temperatures & Fans)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SMCKeyDataVers {
    major: u8,
    minor: u8,
    build: u8,
    reserved: u8,
    release: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SMCKeyDataPLimitData {
    version: u16,
    length: u16,
    cpu_p_limit: u32,
    gpu_p_limit: u32,
    mem_p_limit: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SMCKeyDataKeyInfo {
    data_size: u32,
    data_type: u32,
    data_attributes: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SMCKeyData {
    key: u32,
    vers: SMCKeyDataVers,
    p_limit_data: SMCKeyDataPLimitData,
    key_info: SMCKeyDataKeyInfo,
    result: u8,
    status: u8,
    data8: u8,
    data32: u32,
    bytes: [u8; 32],
}

impl Default for SMCKeyData {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

fn str_to_fourcc(s: &str) -> Option<u32> {
    let b = s.as_bytes();
    if b.len() != 4 {
        return None;
    }
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn fourcc_to_bytes(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}

struct SmcCache {
    /// FourCC key -> Some((data_type, data_size)) or None if key doesn't exist
    key_info: HashMap<u32, Option<(u32, u32)>>,
    cpu_key: Option<Option<u32>>,
    gpu_key: Option<Option<u32>>,
    pkg_key: Option<Option<u32>>,
    num_fans: Option<usize>,
}

impl SmcCache {
    fn new() -> Self {
        Self {
            key_info: HashMap::with_capacity(32),
            cpu_key: None,
            gpu_key: None,
            pkg_key: None,
            num_fans: None,
        }
    }
}

pub struct SmcClient {
    conn: io_connect_t,
    cache: Mutex<SmcCache>,
}

impl Drop for SmcClient {
    fn drop(&mut self) {
        if self.conn != 0 {
            unsafe { IOServiceClose(self.conn) };
        }
    }
}

impl SmcClient {
    pub fn open() -> Option<Self> {
        let matching = unsafe { IOServiceMatching(b"AppleSMC\0".as_ptr() as *const i8) };
        if matching.is_null() {
            return None;
        }
        let mut iter: io_iterator_t = 0;
        let kr = unsafe { IOServiceGetMatchingServices(kIOMainPortDefault, matching, &mut iter) };
        if kr != KERN_SUCCESS {
            return None;
        }
        let _iter_guard = IoObj(iter);

        let service = unsafe { IOIteratorNext(iter) };
        if service == 0 {
            return None;
        }
        let _svc_guard = IoObj(service);

        let mut conn: io_connect_t = 0;
        let kr = unsafe { IOServiceOpen(service, mach_task_self(), 0, &mut conn) };
        if kr != KERN_SUCCESS || conn == 0 {
            return None;
        }

        Some(Self {
            conn,
            cache: Mutex::new(SmcCache::new()),
        })
    }

    fn call(&self, input: &SMCKeyData) -> Option<SMCKeyData> {
        let mut output = SMCKeyData::default();
        let mut out_size = std::mem::size_of::<SMCKeyData>();
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.conn,
                KERNEL_INDEX_SMC,
                input as *const _ as *const c_void,
                std::mem::size_of::<SMCKeyData>(),
                &mut output as *mut _ as *mut c_void,
                &mut out_size,
            )
        };
        if kr == KERN_SUCCESS && output.result == 0 {
            Some(output)
        } else {
            None
        }
    }

    fn lookup_key_info(&self, key_u32: u32) -> Option<(u32, u32)> {
        if let Ok(guard) = self.cache.lock() {
            if let Some(&cached) = guard.key_info.get(&key_u32) {
                return cached;
            }
        }

        let mut input = SMCKeyData::default();
        input.key = key_u32;
        input.data8 = SMC_CMD_READ_KEYINFO;

        let resolved = self.call(&input).and_then(|info_out| {
            let data_size = info_out.key_info.data_size;
            let data_type = info_out.key_info.data_type;
            if data_size == 0 || data_size > 32 {
                None
            } else {
                Some((data_type, data_size))
            }
        });

        if let Ok(mut guard) = self.cache.lock() {
            guard.key_info.insert(key_u32, resolved);
        }
        resolved
    }

    fn read_key_u32_raw(&self, key_u32: u32) -> Option<(u32, u32, [u8; 32])> {
        let (data_type, data_size) = self.lookup_key_info(key_u32)?;

        let mut read_in = SMCKeyData::default();
        read_in.key = key_u32;
        read_in.key_info.data_size = data_size;
        read_in.data8 = SMC_CMD_READ_BYTES;

        let read_out = self.call(&read_in)?;
        Some((data_type, data_size, read_out.bytes))
    }

    fn decode_f32(data_type: u32, data_size: u32, bytes: [u8; 32]) -> Option<f32> {
        let type_bytes = fourcc_to_bytes(data_type);
        match &type_bytes {
            b"sp78" if data_size >= 2 => {
                let int_part = bytes[0] as i8 as f32;
                let frac_part = (bytes[1] as f32) / 256.0;
                Some(int_part + frac_part)
            }
            b"fpe2" if data_size >= 2 => {
                let raw = u16::from_be_bytes([bytes[0], bytes[1]]) as f32;
                Some(raw / 4.0)
            }
            b"flt " if data_size >= 4 => {
                let val = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                if val.is_finite() { Some(val) } else { None }
            }
            b"ui8 " if data_size >= 1 => Some(bytes[0] as f32),
            b"ui16" if data_size >= 2 => Some(u16::from_be_bytes([bytes[0], bytes[1]]) as f32),
            b"ui32" if data_size >= 4 => {
                Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32)
            }
            _ => None,
        }
    }

    fn read_f32_u32(&self, key_u32: u32) -> Option<f32> {
        let (data_type, data_size, bytes) = self.read_key_u32_raw(key_u32)?;
        Self::decode_f32(data_type, data_size, bytes)
    }

    pub fn read_f32(&self, key: &str) -> Option<f32> {
        let key_u32 = str_to_fourcc(key)?;
        self.read_f32_u32(key_u32)
    }

    pub fn collect_fans(&self) -> Vec<FanStats> {
        let num_fans = {
            let cached = self.cache.lock().ok().and_then(|g| g.num_fans);
            match cached {
                Some(n) => n,
                None => {
                    let n = self.read_f32("FNum").unwrap_or(0.0).round().max(0.0) as usize;
                    let clamped = n.min(8);
                    if let Ok(mut g) = self.cache.lock() {
                        g.num_fans = Some(clamped);
                    }
                    clamped
                }
            }
        };

        if num_fans == 0 {
            return Vec::new();
        }

        let mut fans = Vec::with_capacity(num_fans);
        for i in 0..num_fans {
            // Fast FourCC construction for "F{i}Ac" without format! allocation
            let key_u32 = u32::from_be_bytes([b'F', b'0' + (i as u8), b'A', b'c']);
            if let Some(rpm) = self.read_f32_u32(key_u32) {
                fans.push(FanStats {
                    index: i,
                    name: format!("Fan {}", i + 1),
                    rpm: rpm.max(0.0).round() as u32,
                });
            }
        }
        fans
    }

    fn read_cached_temp(&self, candidates: &[&str], slot: fn(&mut SmcCache) -> &mut Option<Option<u32>>) -> Option<f32> {
        let cached_key = self.cache.lock().ok().and_then(|mut g| *slot(&mut g));
        if let Some(maybe_key) = cached_key {
            return maybe_key.and_then(|k| self.read_f32_u32(k)).filter(|&t| t > 1.0 && t < 125.0);
        }

        for &k in candidates {
            if let Some(k_u32) = str_to_fourcc(k) {
                if let Some(t) = self.read_f32_u32(k_u32) {
                    if t > 1.0 && t < 125.0 {
                        if let Ok(mut g) = self.cache.lock() {
                            *slot(&mut g) = Some(Some(k_u32));
                        }
                        return Some(t);
                    }
                }
            }
        }

        if let Ok(mut g) = self.cache.lock() {
            *slot(&mut g) = Some(None);
        }
        None
    }

    pub fn collect_thermal(&self, iokit_gpu_temp: Option<f32>) -> ThermalStats {
        const CPU_KEYS: &[&str] = &["TC0P", "TC0D", "TC0E", "TC0F", "TCXC", "TC0C", "TCSA"];
        const GPU_KEYS: &[&str] = &["TG0D", "TG0P", "TG0T", "TGDD", "TG1D", "TG1P"];
        const PKG_KEYS: &[&str] = &["TCXC", "TCSA", "TC0P"];

        let cpu_temp_c = self.read_cached_temp(CPU_KEYS, |c| &mut c.cpu_key).unwrap_or(0.0);
        let gpu_temp_c = self
            .read_cached_temp(GPU_KEYS, |c| &mut c.gpu_key)
            .or(iokit_gpu_temp)
            .unwrap_or(0.0);
        let package_temp_c = self
            .read_cached_temp(PKG_KEYS, |c| &mut c.pkg_key)
            .or_else(|| {
                if cpu_temp_c > 0.0 && gpu_temp_c > 0.0 {
                    Some((cpu_temp_c + gpu_temp_c) / 2.0)
                } else if cpu_temp_c > 0.0 {
                    Some(cpu_temp_c)
                } else {
                    None
                }
            });

        ThermalStats {
            cpu_temp_c,
            gpu_temp_c,
            package_temp_c,
            battery_temp_c: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_smc_struct_size() {
        assert_eq!(std::mem::size_of::<SMCKeyData>(), 80);
    }
}
