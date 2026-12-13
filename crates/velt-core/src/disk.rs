//! Physical disk activity and throughput counters with per-sample validity.

use std::collections::BTreeMap;
use std::ffi::c_void;

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{PCWSTR, s, w};

use crate::DiskSample;

#[repr(C)]
#[derive(Default)]
struct PdhFmtCounterValue {
    status: u32,
    double_value: f64,
}

#[repr(C)]
struct PdhFmtCounterValueItemW {
    sz_name: *mut u16,
    fmt_value: PdhFmtCounterValue,
}

type PdhOpenQueryWFn = unsafe extern "system" fn(
    data_source: PCWSTR,
    user_data: usize,
    query: *mut *mut c_void,
) -> u32;
type PdhAddEnglishCounterWFn = unsafe extern "system" fn(
    query: *mut c_void,
    full_counter_path: PCWSTR,
    user_data: usize,
    counter: *mut *mut c_void,
) -> u32;
type PdhCollectQueryDataFn = unsafe extern "system" fn(query: *mut c_void) -> u32;
type PdhGetFormattedCounterArrayWFn = unsafe extern "system" fn(
    counter: *mut c_void,
    format: u32,
    buffer_size: *mut u32,
    item_count: *mut u32,
    item_buffer: *mut PdhFmtCounterValueItemW,
) -> u32;
type PdhCloseQueryFn = unsafe extern "system" fn(query: *mut c_void) -> u32;

/// Queries physical disk active time (`max(100.0 - % Idle Time)`) and read/write throughput
/// across physical disks (excluding `_Total`) via English PDH counters.
pub(crate) struct DiskCollector {
    pdh_lib: HMODULE,
    query: *mut c_void,
    idle_counter: *mut c_void,
    read_counter: *mut c_void,
    write_counter: *mut c_void,
    collect_fn: Option<PdhCollectQueryDataFn>,
    get_array_fn: Option<PdhGetFormattedCounterArrayWFn>,
    close_fn: Option<PdhCloseQueryFn>,
    array_buf: Vec<u64>,
    primed: bool,
}

// SAFETY: PDH query handles are only accessed by the single SystemCollector owner thread.
unsafe impl Send for DiskCollector {}

impl DiskCollector {
    pub fn new() -> Self {
        let mut collector = Self {
            pdh_lib: HMODULE::default(),
            query: std::ptr::null_mut(),
            idle_counter: std::ptr::null_mut(),
            read_counter: std::ptr::null_mut(),
            write_counter: std::ptr::null_mut(),
            collect_fn: None,
            get_array_fn: None,
            close_fn: None,
            array_buf: Vec::new(),
            primed: false,
        };
        collector.init_pdh();
        collector
    }

    fn init_pdh(&mut self) {
        // SAFETY: dynamically loading pdh.dll for physical disk active time and throughput telemetry.
        let Ok(lib) = (unsafe { LoadLibraryW(w!("pdh.dll")) }) else {
            return;
        };
        self.pdh_lib = lib;
        // SAFETY: resolving standard PDH functions from pdh.dll.
        unsafe {
            let (Some(open), Some(add), Some(collect), Some(get_array), Some(close)) = (
                GetProcAddress(lib, s!("PdhOpenQueryW")),
                GetProcAddress(lib, s!("PdhAddEnglishCounterW")),
                GetProcAddress(lib, s!("PdhCollectQueryData")),
                GetProcAddress(lib, s!("PdhGetFormattedCounterArrayW")),
                GetProcAddress(lib, s!("PdhCloseQuery")),
            ) else {
                return;
            };
            let open_fn: PdhOpenQueryWFn = std::mem::transmute(open);
            let add_fn: PdhAddEnglishCounterWFn = std::mem::transmute(add);
            let collect_fn: PdhCollectQueryDataFn = std::mem::transmute(collect);
            let get_array_fn: PdhGetFormattedCounterArrayWFn = std::mem::transmute(get_array);
            let close_fn: PdhCloseQueryFn = std::mem::transmute(close);

            let mut query: *mut c_void = std::ptr::null_mut();
            if open_fn(PCWSTR::null(), 0, &mut query) != 0 || query.is_null() {
                return;
            }
            let mut idle_counter: *mut c_void = std::ptr::null_mut();
            if add_fn(
                query,
                w!("\\PhysicalDisk(*)\\% Idle Time"),
                0,
                &mut idle_counter,
            ) != 0
                || idle_counter.is_null()
            {
                let _ = close_fn(query);
                return;
            }
            let mut read_counter: *mut c_void = std::ptr::null_mut();
            if add_fn(
                query,
                w!("\\PhysicalDisk(*)\\Disk Read Bytes/sec"),
                0,
                &mut read_counter,
            ) != 0
                || read_counter.is_null()
            {
                read_counter = std::ptr::null_mut();
            }
            let mut write_counter: *mut c_void = std::ptr::null_mut();
            if add_fn(
                query,
                w!("\\PhysicalDisk(*)\\Disk Write Bytes/sec"),
                0,
                &mut write_counter,
            ) != 0
                || write_counter.is_null()
            {
                write_counter = std::ptr::null_mut();
            }
            self.query = query;
            self.idle_counter = idle_counter;
            self.read_counter = read_counter;
            self.write_counter = write_counter;
            self.collect_fn = Some(collect_fn);
            self.get_array_fn = Some(get_array_fn);
            self.close_fn = Some(close_fn);
        }
    }

    fn read_counter_values(&mut self, counter: *mut c_void) -> Vec<(String, f64)> {
        let Some(get_array) = self.get_array_fn else {
            return Vec::new();
        };
        if counter.is_null() {
            return Vec::new();
        }
        const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
        const PDH_MORE_DATA: u32 = 0x8000_07D2;

        let mut buf_bytes: u32 = 0;
        let mut item_count: u32 = 0;
        // SAFETY: querying required buffer size for PdhGetFormattedCounterArrayW.
        let probe = unsafe {
            get_array(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_bytes,
                &mut item_count,
                std::ptr::null_mut(),
            )
        };
        if (probe != PDH_MORE_DATA && probe != 0) || buf_bytes == 0 || item_count == 0 {
            return Vec::new();
        }
        let needed_words = (buf_bytes as usize).div_ceil(size_of::<u64>());
        if self.array_buf.len() < needed_words {
            self.array_buf.resize(needed_words, 0);
        }
        buf_bytes = (self.array_buf.len() * size_of::<u64>()) as u32;
        item_count = 0;
        // SAFETY: array_buf is 8-byte aligned and has at least buf_bytes writable bytes.
        let status = unsafe {
            get_array(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_bytes,
                &mut item_count,
                self.array_buf.as_mut_ptr().cast(),
            )
        };
        if status != 0 || item_count == 0 {
            return Vec::new();
        }
        let byte_cap = self.array_buf.len() * size_of::<u64>();
        let items_bytes =
            (item_count as usize).saturating_mul(size_of::<PdhFmtCounterValueItemW>());
        if items_bytes > byte_cap {
            return Vec::new();
        }
        let buf_start = self.array_buf.as_ptr() as usize;
        let buf_end = buf_start + byte_cap;
        // SAFETY: PdhGetFormattedCounterArrayW populated item_count items within array_buf.
        let items = unsafe {
            std::slice::from_raw_parts(
                self.array_buf.as_ptr().cast::<PdhFmtCounterValueItemW>(),
                item_count as usize,
            )
        };
        items
            .iter()
            .filter_map(|item| {
                if !is_valid_pdh_status(item.fmt_value.status) {
                    return None;
                }
                let name = read_pdh_item_name(item.sz_name, buf_start, buf_end);
                if name.is_empty() {
                    return None;
                }
                Some((name, item.fmt_value.double_value))
            })
            .collect()
    }

    pub fn sample_disks(&mut self) -> (f32, Vec<DiskSample>) {
        let Some(collect) = self.collect_fn else {
            return (0.0, Vec::new());
        };
        if self.query.is_null() || self.idle_counter.is_null() {
            return (0.0, Vec::new());
        }
        // SAFETY: query and counter are open PDH handles.
        if unsafe { collect(self.query) } != 0 {
            self.primed = false;
            return (0.0, Vec::new());
        }
        if !self.primed {
            self.primed = true;
            return (0.0, Vec::new());
        }

        let idle_vals = self.read_counter_values(self.idle_counter);
        let read_vals = self.read_counter_values(self.read_counter);
        let write_vals = self.read_counter_values(self.write_counter);
        merge_disk_samples(&idle_vals, &read_vals, &write_vals)
    }
}

pub(crate) fn merge_disk_samples(
    idle_vals: &[(String, f64)],
    read_vals: &[(String, f64)],
    write_vals: &[(String, f64)],
) -> (f32, Vec<DiskSample>) {
    let mut by_instance: BTreeMap<String, DiskSample> = BTreeMap::new();
    let mut max_active = 0.0_f32;

    for (name, idle_pct) in idle_vals {
        if name.eq_ignore_ascii_case("_Total") {
            continue;
        }
        if !idle_pct.is_finite() {
            continue;
        }
        let active = active_percent_from_idle(*idle_pct);
        max_active = max_active.max(active);
        by_instance
            .entry(name.clone())
            .or_insert_with(|| DiskSample {
                instance: name.clone(),
                ..Default::default()
            })
            .active_percent = active;
    }
    for (name, bps) in read_vals {
        if name.eq_ignore_ascii_case("_Total") {
            continue;
        }
        let val = if bps.is_finite() && *bps > 0.0 {
            *bps as u64
        } else {
            0
        };
        by_instance
            .entry(name.clone())
            .or_insert_with(|| DiskSample {
                instance: name.clone(),
                ..Default::default()
            })
            .read_bytes_per_sec = val;
    }
    for (name, bps) in write_vals {
        if name.eq_ignore_ascii_case("_Total") {
            continue;
        }
        let val = if bps.is_finite() && *bps > 0.0 {
            *bps as u64
        } else {
            0
        };
        by_instance
            .entry(name.clone())
            .or_insert_with(|| DiskSample {
                instance: name.clone(),
                ..Default::default()
            })
            .write_bytes_per_sec = val;
    }

    for disk in by_instance.values_mut() {
        disk.active_available = idle_vals
            .iter()
            .any(|(n, v)| n == &disk.instance && v.is_finite());
        disk.throughput_available = [read_vals, write_vals].iter().all(|values| {
            values
                .iter()
                .any(|(n, v)| n == &disk.instance && v.is_finite() && *v >= 0.0)
        });
    }
    (max_active, by_instance.into_values().collect())
}

fn read_pdh_item_name(ptr: *const u16, buf_start: usize, buf_end: usize) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let addr = ptr as usize;
    if addr < buf_start || addr >= buf_end {
        return String::new();
    }
    let max_units = (buf_end - addr) / size_of::<u16>();
    // SAFETY: ptr lies within array_buf and max_units does not exceed remaining buffer bounds.
    let slice = unsafe { std::slice::from_raw_parts(ptr, max_units) };
    crate::decode_utf16_nul(slice)
}

impl Drop for DiskCollector {
    fn drop(&mut self) {
        if !self.query.is_null()
            && let Some(close) = self.close_fn
        {
            // SAFETY: query is an open PDH handle owned by DiskCollector.
            let _ = unsafe { close(self.query) };
        }
        if !self.pdh_lib.is_invalid() {
            // SAFETY: pdh_lib was loaded via LoadLibraryW and owned by DiskCollector.
            let _ = unsafe { FreeLibrary(self.pdh_lib) };
        }
    }
}

/// Returns true for `PDH_CSTATUS_VALID_DATA` (0) and `PDH_CSTATUS_NEW_DATA` (1).
pub(crate) const fn is_valid_pdh_status(status: u32) -> bool {
    status == 0 || status == 1
}

#[cfg(test)]
fn accumulate_disk_active(max_active: &mut f32, name: &str, idle_percent: f64) {
    if !name.eq_ignore_ascii_case("_Total") {
        *max_active = (*max_active).max(active_percent_from_idle(idle_percent));
    }
}

#[cfg(test)]
fn accumulate_disk_bytes(total: &mut f64, name: &str, bytes_per_sec: f64) {
    if !name.eq_ignore_ascii_case("_Total") && bytes_per_sec.is_finite() && bytes_per_sec > 0.0 {
        *total += bytes_per_sec;
    }
}

/// Aggregates physical disk active time across instances, excluding `_Total`.
#[cfg(test)]
pub(crate) fn aggregate_physical_disk_active_percent<S: AsRef<str>>(
    instances: impl IntoIterator<Item = (S, f64)>,
) -> f32 {
    let mut max_active = 0.0_f32;
    for (name, idle_percent) in instances {
        accumulate_disk_active(&mut max_active, name.as_ref(), idle_percent);
    }
    max_active
}

/// Aggregates physical disk read or write throughput (bytes/sec) across instances, excluding `_Total`.
#[cfg(test)]
pub(crate) fn aggregate_physical_disk_bytes_per_sec<S: AsRef<str>>(
    instances: impl IntoIterator<Item = (S, f64)>,
) -> u64 {
    let mut total = 0.0_f64;
    for (name, bytes_per_sec) in instances {
        accumulate_disk_bytes(&mut total, name.as_ref(), bytes_per_sec);
    }
    total.round().clamp(0.0, u64::MAX as f64) as u64
}

/// Converts `% Idle Time` to Task Manager-equivalent active time (`0.0..=100.0`).
pub(crate) fn active_percent_from_idle(idle_percent: f64) -> f32 {
    if !idle_percent.is_finite() {
        return 0.0;
    }
    (100.0 - idle_percent).clamp(0.0, 100.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_collection_requires_a_new_warmup_sample() {
        unsafe extern "system" fn fail(_: *mut c_void) -> u32 {
            1
        }
        unsafe extern "system" fn succeed(_: *mut c_void) -> u32 {
            0
        }
        let handle = std::ptr::dangling_mut::<c_void>();
        let mut disk = DiskCollector {
            pdh_lib: HMODULE::default(),
            query: handle,
            idle_counter: handle,
            read_counter: handle,
            write_counter: handle,
            collect_fn: Some(fail),
            get_array_fn: None,
            close_fn: None,
            array_buf: Vec::new(),
            primed: true,
        };
        assert!(disk.sample_disks().1.is_empty());
        assert!(!disk.primed);
        disk.collect_fn = Some(succeed);
        assert!(disk.sample_disks().1.is_empty());
        assert!(disk.primed);
        disk.collect_fn = None;
        assert!(disk.sample_disks().1.is_empty());
    }
}
