#![cfg(target_os = "macos")]
#![allow(non_upper_case_globals, non_camel_case_types)]

use crate::models::{FanStats, GpuStats, ThermalStats};
use std::ffi::{CStr, CString, c_void};
use std::ptr;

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
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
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

fn cf_str(s: &str) -> Option<CfGuard> {
    let c = CString::new(s).ok()?;
    let ptr = unsafe { CFStringCreateWithCString(kCFAllocatorDefault, c.as_ptr(), kCFStringEncodingUTF8) };
    if ptr.is_null() {
        None
    } else {
        Some(CfGuard(ptr))
    }
}

fn dict_get(dict: CFDictionaryRef, key: &str) -> CFTypeRef {
    if dict.is_null() {
        return ptr::null();
    }
    let Some(k) = cf_str(key) else {
        return ptr::null();
    };
    unsafe { CFDictionaryGetValue(dict, k.0) }
}

fn dict_get_dict(dict: CFDictionaryRef, key: &str) -> Option<CFDictionaryRef> {
    let val = dict_get(dict, key);
    if val.is_null() {
        return None;
    }
    if unsafe { CFGetTypeID(val) == CFDictionaryGetTypeID() } {
        Some(val as CFDictionaryRef)
    } else {
        None
    }
}

fn dict_get_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
    let val = dict_get(dict, key);
    if val.is_null() || unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    let mut out: i64 = 0;
    let ok = unsafe { CFNumberGetValue(val as CFNumberRef, kCFNumberSInt64Type, &mut out as *mut _ as *mut c_void) };
    if ok != 0 { Some(out) } else { None }
}

fn dict_get_f64(dict: CFDictionaryRef, key: &str) -> Option<f64> {
    let val = dict_get(dict, key);
    if val.is_null() || unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    let mut out: f64 = 0.0;
    let ok = unsafe { CFNumberGetValue(val as CFNumberRef, kCFNumberFloat64Type, &mut out as *mut _ as *mut c_void) };
    if ok != 0 && out.is_finite() { Some(out) } else { None }
}

fn dict_get_string_or_data(dict: CFDictionaryRef, key: &str) -> Option<String> {
    let val = dict_get(dict, key);
    if val.is_null() {
        return None;
    }
    let tid = unsafe { CFGetTypeID(val) };
    if tid == unsafe { CFStringGetTypeID() } {
        let mut buf = [0i8; 256];
        let ok = unsafe { CFStringGetCString(val as CFStringRef, buf.as_mut_ptr(), 256, kCFStringEncodingUTF8) };
        if ok != 0 {
            let s = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    } else if tid == unsafe { CFDataGetTypeID() } {
        let len = unsafe { CFDataGetLength(val as CFDataRef) };
        if len > 0 {
            let bytes = unsafe { std::slice::from_raw_parts(CFDataGetBytePtr(val as CFDataRef), len as usize) };
            let trimmed = bytes.split(|&b| b == 0).next().unwrap_or(bytes);
            let s = String::from_utf8_lossy(trimmed).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

// ============================================================================
// 1. Disk I/O via IOBlockStorageDriver
// ============================================================================

/// Returns cumulative (total_read_bytes, total_written_bytes) across all block storage drivers.
pub fn read_total_disk_io_bytes() -> (u64, u64) {
    let matching = unsafe { IOServiceMatching(b"IOBlockStorageDriver\0".as_ptr() as *const i8) };
    if matching.is_null() {
        return (0, 0);
    }

    let mut iter: io_iterator_t = 0;
    let kr = unsafe { IOServiceGetMatchingServices(kIOMainPortDefault, matching, &mut iter) };
    if kr != KERN_SUCCESS {
        return (0, 0);
    }
    let _iter_guard = IoObj(iter);

    let mut total_read: u64 = 0;
    let mut total_write: u64 = 0;

    loop {
        let service = unsafe { IOIteratorNext(iter) };
        if service == 0 {
            break;
        }
        let _svc_guard = IoObj(service);

        let mut props: CFMutableDictionaryRef = ptr::null_mut();
        let kr = unsafe { IORegistryEntryCreateCFProperties(service, &mut props, kCFAllocatorDefault, 0) };
        if kr == KERN_SUCCESS && !props.is_null() {
            let _props_guard = CfGuard(props);
            if let Some(stats) = dict_get_dict(props, "Statistics") {
                if let Some(r) = dict_get_i64(stats, "Bytes (Read)") {
                    total_read = total_read.saturating_add(r.max(0) as u64);
                }
                if let Some(w) = dict_get_i64(stats, "Bytes (Write)") {
                    total_write = total_write.saturating_add(w.max(0) as u64);
                }
            }
        }
    }

    (total_read, total_write)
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

fn read_first_f64(dict: CFDictionaryRef, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| dict_get_f64(dict, k))
}

fn read_first_i64(dict: CFDictionaryRef, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|k| dict_get_i64(dict, k))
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
    let kr = unsafe { IORegistryEntryCreateCFProperties(parent, &mut props, kCFAllocatorDefault, 0) };
    if kr != KERN_SUCCESS || props.is_null() {
        return (None, 0);
    }
    let _props_guard = CfGuard(props);

    let model = dict_get_string_or_data(props, "model");
    let vram_mb = dict_get_i64(props, "VRAM,totalMB").unwrap_or(0).max(0) as u64;
    let vram_total = if vram_mb > 0 {
        vram_mb * 1024 * 1024
    } else if let Some(aty) = dict_get_i64(props, "ATY,memsize") {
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

    let mut candidates: Vec<IokitGpuInfo> = Vec::new();

    loop {
        let service = unsafe { IOIteratorNext(iter) };
        if service == 0 {
            break;
        }
        let _svc_guard = IoObj(service);

        let mut class_buf = [0i8; 128];
        let _ = unsafe { IOObjectGetClass(service, class_buf.as_mut_ptr()) };
        let class_name = unsafe { CStr::from_ptr(class_buf.as_ptr()) }
            .to_string_lossy()
            .to_string();

        let mut props: CFMutableDictionaryRef = ptr::null_mut();
        let kr = unsafe { IORegistryEntryCreateCFProperties(service, &mut props, kCFAllocatorDefault, 0) };
        if kr != KERN_SUCCESS || props.is_null() {
            continue;
        }
        let _props_guard = CfGuard(props);

        let Some(perf) = dict_get_dict(props, "PerformanceStatistics") else {
            continue;
        };

        let (parent_name, parent_vram_total) = read_parent_pcie_gpu_info(service);
        let name = parent_name.or_else(|| dict_get_string_or_data(props, "model"));

        let usage = read_first_f64(
            perf,
            &[
                "Device Utilization %",
                "GPU Activity(%)",
                "Renderer Utilization %",
                "Core Utilization %",
            ],
        )
        .unwrap_or(0.0)
        .clamp(0.0, 100.0) as f32;

        let vram_used = read_first_i64(
            perf,
            &["vramUsedBytes", "In use system memory", "In use system memory (driver)"],
        )
        .unwrap_or(0)
        .max(0) as u64;

        let vram_free = dict_get_i64(perf, "vramFreeBytes").unwrap_or(0).max(0) as u64;
        let vram_total = if parent_vram_total > 0 {
            parent_vram_total
        } else if vram_used + vram_free > 0 {
            vram_used + vram_free
        } else {
            total_ram
        };

        let freq = read_first_f64(
            perf,
            &["Core Clock(MHz)", "GPU Core Clock(MHz)", "Clock(MHz)"],
        )
        .unwrap_or(0.0)
        .max(0.0) as u32;

        let power = read_first_f64(perf, &["Total Power(W)", "GPU Power(W)"])
            .unwrap_or(0.0)
            .max(0.0) as f32;

        let temp_c = read_first_f64(perf, &["Temperature(C)", "GPU Temperature(C)"])
            .map(|t| if t > 200.0 { (t / 100.0) as f32 } else { t as f32 })
            .filter(|&t| t > 0.0 && t < 130.0);

        let name_lower = name.as_deref().unwrap_or("").to_lowercase();
        let class_lower = class_name.to_lowercase();
        let is_intel = name_lower.contains("intel") || class_lower.contains("intel");
        let is_discrete = !is_intel && (parent_vram_total > 0 || vram_free > 0 || class_lower.contains("amd") || name_lower.contains("radeon") || name_lower.contains("nvidia"));

        candidates.push(IokitGpuInfo {
            name,
            is_discrete,
            usage_percent: usage,
            power_watts: power,
            frequency_mhz: freq,
            vram_used_bytes: vram_used,
            vram_total_bytes: vram_total,
            temp_c,
        });
    }

    if candidates.is_empty() {
        return None;
    }

    // Prefer discrete GPU; tie-break by VRAM total and current usage.
    candidates.sort_by(|a, b| {
        b.is_discrete
            .cmp(&a.is_discrete)
            .then_with(|| b.vram_total_bytes.cmp(&a.vram_total_bytes))
            .then_with(|| b.usage_percent.partial_cmp(&a.usage_percent).unwrap_or(std::cmp::Ordering::Equal))
    });

    candidates.into_iter().next()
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

pub struct SmcClient {
    conn: io_connect_t,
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

        Some(Self { conn })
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

    fn read_key_raw(&self, key: &str) -> Option<(u32, u32, [u8; 32])> {
        let key_u32 = str_to_fourcc(key)?;
        let mut input = SMCKeyData::default();
        input.key = key_u32;
        input.data8 = SMC_CMD_READ_KEYINFO;

        let info_out = self.call(&input)?;
        let data_size = info_out.key_info.data_size;
        let data_type = info_out.key_info.data_type;
        if data_size == 0 || data_size > 32 {
            return None;
        }

        let mut read_in = SMCKeyData::default();
        read_in.key = key_u32;
        read_in.key_info.data_size = data_size;
        read_in.data8 = SMC_CMD_READ_BYTES;

        let read_out = self.call(&read_in)?;
        Some((data_type, data_size, read_out.bytes))
    }

    pub fn read_f32(&self, key: &str) -> Option<f32> {
        let (data_type, data_size, bytes) = self.read_key_raw(key)?;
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

    pub fn collect_fans(&self) -> Vec<FanStats> {
        let num_fans = self.read_f32("FNum").unwrap_or(0.0).round().max(0.0) as usize;
        let mut fans = Vec::new();
        for i in 0..num_fans.min(8) {
            let key = format!("F{}Ac", i);
            if let Some(rpm) = self.read_f32(&key) {
                fans.push(FanStats {
                    index: i,
                    name: format!("Fan {}", i + 1),
                    rpm: rpm.max(0.0).round() as u32,
                });
            }
        }
        fans
    }

    pub fn collect_thermal(&self, iokit_gpu_temp: Option<f32>) -> ThermalStats {
        let cpu_keys = ["TC0P", "TC0D", "TC0E", "TC0F", "TCXC", "TC0C", "TCSA"];
        let gpu_keys = ["TG0D", "TG0P", "TG0T", "TGDD", "TG1D", "TG1P"];
        let pkg_keys = ["TCXC", "TCSA", "TC0P"];

        let first_valid = |keys: &[&str]| -> Option<f32> {
            keys.iter()
                .filter_map(|k| self.read_f32(k))
                .find(|&t| t > 1.0 && t < 125.0)
        };

        let cpu_temp_c = first_valid(&cpu_keys).unwrap_or(0.0);
        let gpu_temp_c = first_valid(&gpu_keys).or(iokit_gpu_temp).unwrap_or(0.0);
        let package_temp_c = first_valid(&pkg_keys).or_else(|| {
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
