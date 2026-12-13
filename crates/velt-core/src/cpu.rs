//! CPU usage and estimated frequency across all processor groups.

use std::ffi::c_void;

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::core::{PCWSTR, s, w};

use crate::decode_utf16_nul;

#[repr(C)]
#[derive(Default)]
struct PdhFmtCounterValue {
    status: u32,
    double_value: f64,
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
type PdhGetFormattedCounterValueFn = unsafe extern "system" fn(
    counter: *mut c_void,
    format: u32,
    counter_type: *mut u32,
    value: *mut PdhFmtCounterValue,
) -> u32;
type PdhCloseQueryFn = unsafe extern "system" fn(query: *mut c_void) -> u32;

/// Queries CPU utilization (`% Processor Time` by default, or `% Processor Utility` when
/// `use_utility` is enabled) and live frequency (`% Processor Performance * base MHz`), with
/// all-processor-group NT counter fallback.
pub(crate) struct CpuCollector {
    pdh_lib: HMODULE,
    query: *mut c_void,
    time_counter: *mut c_void,
    utility_counter: *mut c_void,
    perf_counter: *mut c_void,
    use_utility: bool,
    collect_fn: Option<PdhCollectQueryDataFn>,
    get_val_fn: Option<PdhGetFormattedCounterValueFn>,
    close_fn: Option<PdhCloseQueryFn>,
    primed: bool,
}

// SAFETY: PDH query handles are only accessed by the single SystemCollector owner thread.
unsafe impl Send for CpuCollector {}

impl CpuCollector {
    pub fn new() -> Self {
        let mut collector = Self {
            pdh_lib: HMODULE::default(),
            query: std::ptr::null_mut(),
            time_counter: std::ptr::null_mut(),
            utility_counter: std::ptr::null_mut(),
            perf_counter: std::ptr::null_mut(),
            use_utility: false,
            collect_fn: None,
            get_val_fn: None,
            close_fn: None,
            primed: false,
        };
        collector.init_pdh();
        collector
    }

    pub fn set_use_utility(&mut self, use_utility: bool) {
        self.use_utility = use_utility;
    }

    fn init_pdh(&mut self) {
        // SAFETY: dynamically loading pdh.dll for CPU time/utility and frequency telemetry.
        let Ok(lib) = (unsafe { LoadLibraryW(w!("pdh.dll")) }) else {
            return;
        };
        self.pdh_lib = lib;
        // SAFETY: resolving standard PDH functions from pdh.dll.
        unsafe {
            let (Some(open), Some(add), Some(collect), Some(get_val), Some(close)) = (
                GetProcAddress(lib, s!("PdhOpenQueryW")),
                GetProcAddress(lib, s!("PdhAddEnglishCounterW")),
                GetProcAddress(lib, s!("PdhCollectQueryData")),
                GetProcAddress(lib, s!("PdhGetFormattedCounterValue")),
                GetProcAddress(lib, s!("PdhCloseQuery")),
            ) else {
                return;
            };
            let open_fn: PdhOpenQueryWFn = std::mem::transmute(open);
            let add_fn: PdhAddEnglishCounterWFn = std::mem::transmute(add);
            let collect_fn: PdhCollectQueryDataFn = std::mem::transmute(collect);
            let get_val_fn: PdhGetFormattedCounterValueFn = std::mem::transmute(get_val);
            let close_fn: PdhCloseQueryFn = std::mem::transmute(close);

            let mut query: *mut c_void = std::ptr::null_mut();
            if open_fn(PCWSTR::null(), 0, &mut query) != 0 || query.is_null() {
                return;
            }
            let mut time_counter: *mut c_void = std::ptr::null_mut();
            if add_fn(
                query,
                w!("\\Processor Information(_Total)\\% Processor Time"),
                0,
                &mut time_counter,
            ) != 0
                || time_counter.is_null()
            {
                time_counter = std::ptr::null_mut();
            }
            let mut utility_counter: *mut c_void = std::ptr::null_mut();
            if add_fn(
                query,
                w!("\\Processor Information(_Total)\\% Processor Utility"),
                0,
                &mut utility_counter,
            ) != 0
                || utility_counter.is_null()
            {
                utility_counter = std::ptr::null_mut();
            }
            if time_counter.is_null() && utility_counter.is_null() {
                let _ = close_fn(query);
                return;
            }
            let mut perf_counter: *mut c_void = std::ptr::null_mut();
            if add_fn(
                query,
                w!("\\Processor Information(_Total)\\% Processor Performance"),
                0,
                &mut perf_counter,
            ) != 0
                || perf_counter.is_null()
            {
                perf_counter = std::ptr::null_mut();
            }
            self.query = query;
            self.time_counter = time_counter;
            self.utility_counter = utility_counter;
            self.perf_counter = perf_counter;
            self.collect_fn = Some(collect_fn);
            self.get_val_fn = Some(get_val_fn);
            self.close_fn = Some(close_fn);
        }
    }

    pub fn sample(&mut self, base_mhz: u32, fallback_pct: Option<f32>) -> (Option<f32>, u32) {
        let (Some(collect), Some(get_val)) = (self.collect_fn, self.get_val_fn) else {
            return (fallback_pct, base_mhz);
        };
        if self.query.is_null() || (self.time_counter.is_null() && self.utility_counter.is_null()) {
            return (fallback_pct, base_mhz);
        }
        // SAFETY: query and counters are open PDH handles owned by CpuCollector.
        if unsafe { collect(self.query) } != 0 {
            self.primed = false;
            return (fallback_pct, base_mhz);
        }
        if !self.primed {
            self.primed = true;
            return (fallback_pct, base_mhz);
        }

        const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
        const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
        let read_counter = |counter: *mut c_void| -> Option<f32> {
            if counter.is_null() {
                return None;
            }
            let mut val = PdhFmtCounterValue::default();
            // SAFETY: val is writable PdhFmtCounterValue and counter is an open PDH handle.
            let ok = unsafe { get_val(counter, PDH_FMT_DOUBLE, std::ptr::null_mut(), &mut val) }
                == 0
                && is_valid_pdh_status(val.status);
            if ok {
                clamp_cpu_utility(val.double_value)
            } else {
                None
            }
        };

        let time_pct = read_counter(self.time_counter);
        let utility_pct = read_counter(self.utility_counter);
        let cpu_pct = select_cpu_percent(self.use_utility, time_pct, utility_pct, fallback_pct);

        let live_mhz = if !self.perf_counter.is_null() {
            let mut perf_val = PdhFmtCounterValue::default();
            // SAFETY: perf_val is writable PdhFmtCounterValue.
            let perf_ok = unsafe {
                get_val(
                    self.perf_counter,
                    PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
                    std::ptr::null_mut(),
                    &mut perf_val,
                )
            } == 0
                && is_valid_pdh_status(perf_val.status);
            if perf_ok {
                compute_live_mhz(base_mhz, perf_val.double_value)
            } else {
                base_mhz
            }
        } else {
            base_mhz
        };

        (cpu_pct, live_mhz)
    }
}

impl Drop for CpuCollector {
    fn drop(&mut self) {
        if !self.query.is_null()
            && let Some(close) = self.close_fn
        {
            // SAFETY: query is an open PDH handle owned by CpuCollector.
            let _ = unsafe { close(self.query) };
        }
        if !self.pdh_lib.is_invalid() {
            // SAFETY: pdh_lib was loaded via LoadLibraryW and owned by CpuCollector.
            let _ = unsafe { FreeLibrary(self.pdh_lib) };
        }
    }
}

pub(crate) const fn is_valid_pdh_status(status: u32) -> bool {
    status == 0 || status == 1
}

pub(crate) fn select_cpu_percent(
    use_utility: bool,
    time_pct: Option<f32>,
    utility_pct: Option<f32>,
    fallback_pct: Option<f32>,
) -> Option<f32> {
    (if use_utility { utility_pct } else { time_pct }).or(fallback_pct)
}

pub(crate) fn clamp_cpu_utility(utility_percent: f64) -> Option<f32> {
    if utility_percent.is_finite() {
        Some(utility_percent.clamp(0.0, 100.0) as f32)
    } else {
        None
    }
}

pub(crate) fn compute_live_mhz(base_mhz: u32, perf_percent: f64) -> u32 {
    if base_mhz == 0 || !perf_percent.is_finite() || perf_percent <= 0.0 {
        return base_mhz;
    }
    ((base_mhz as f64) * (perf_percent / 100.0))
        .round()
        .clamp(1.0, u32::MAX as f64) as u32
}

pub(crate) fn cpu_percent_from_system_times(prev: (u64, u64, u64), curr: (u64, u64, u64)) -> f32 {
    let idle_delta = curr.0.saturating_sub(prev.0);
    let kernel_delta = curr.1.saturating_sub(prev.1);
    let user_delta = curr.2.saturating_sub(prev.2);
    let total = kernel_delta.saturating_add(user_delta);
    if total == 0 {
        return 0.0;
    }
    let busy = total.saturating_sub(idle_delta);
    ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
}

pub(super) fn read_info() -> (String, u32) {
    read_from_registry(w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"))
}

fn read_from_registry(subkey: PCWSTR) -> (String, u32) {
    let name = read_name(subkey).unwrap_or_else(|| "CPU".to_owned());
    let mut mhz = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: subkey is static UTF-16; mhz provides size bytes of writable storage.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            w!("~MHz"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut mhz as *mut u32).cast()),
            Some(&mut size),
        )
    };
    (name, if status.is_ok() { mhz } else { 0 })
}

fn read_name(subkey: PCWSTR) -> Option<String> {
    let mut size = 0;
    // SAFETY: subkey is static UTF-16; only the required byte count is requested.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            w!("ProcessorNameString"),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    }
    .ok()
    .ok()?;
    let mut buffer = vec![0u16; (size as usize).div_ceil(size_of::<u16>())];
    // SAFETY: buffer has at least size writable bytes; value type is restricted to REG_SZ.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            w!("ProcessorNameString"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    }
    .ok()
    .ok()?;
    let name = decode_utf16_nul(&buffer).trim().to_owned();
    if name.is_empty() { None } else { Some(name) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utility_setting_survives_deferred_initialization() -> Result<(), crate::CoreError> {
        let mut collector = crate::SystemCollector::new_fast()?;
        collector.set_cpu_use_utility(true);
        assert!(collector.cpu.is_none());
        collector.init_telemetry();
        assert!(collector.cpu.as_ref().is_some_and(|c| c.use_utility));
        collector.set_cpu_use_utility(false);
        assert!(collector.cpu.as_ref().is_some_and(|c| !c.use_utility));
        Ok(())
    }

    #[test]
    fn live_frequency_reads_uncapped_performance() {
        unsafe extern "system" fn collect(_: *mut c_void) -> u32 {
            0
        }
        unsafe extern "system" fn read(
            _: *mut c_void,
            flags: u32,
            _: *mut u32,
            value: *mut PdhFmtCounterValue,
        ) -> u32 {
            // SAFETY: sample passes a writable PdhFmtCounterValue for this synchronous call.
            unsafe {
                (*value).status = 0;
                (*value).double_value = if flags & 0x8000 != 0 { 150.0 } else { 100.0 };
            }
            0
        }
        let handle = std::ptr::dangling_mut::<c_void>();
        let mut cpu = CpuCollector {
            pdh_lib: HMODULE::default(),
            query: handle,
            time_counter: handle,
            utility_counter: handle,
            perf_counter: handle,
            use_utility: false,
            collect_fn: Some(collect),
            get_val_fn: Some(read),
            close_fn: None,
            primed: true,
        };
        assert_eq!(cpu.sample(3000, Some(12.0)), (Some(100.0), 4500));
        cpu.primed = false;
        assert_eq!(cpu.sample(3000, None), (None, 3000));
        assert_eq!(cpu.sample(3000, None), (Some(100.0), 4500));
        unsafe extern "system" fn unavailable(_: *mut c_void) -> u32 {
            1
        }
        cpu.collect_fn = Some(unavailable);
        assert_eq!(cpu.sample(3000, Some(0.0)), (Some(0.0), 3000));
        assert!(!cpu.primed);
        cpu.collect_fn = Some(collect);
        assert_eq!(cpu.sample(3000, None), (None, 3000));
        assert_eq!(cpu.sample(3000, None), (Some(100.0), 4500));
    }

    #[test]
    fn missing_registry_key_uses_cpu_defaults() {
        assert_eq!(
            read_from_registry(w!(
                "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\VeltMissingCpu"
            )),
            ("CPU".to_owned(), 0)
        );
    }
}
