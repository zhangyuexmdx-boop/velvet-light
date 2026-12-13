//! System memory accounting, cleanup operations, and cleanup history.

use std::ffi::c_void;

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_NOT_ALL_ASSIGNED, ERROR_PRIVILEGE_NOT_HELD, GetLastError, HANDLE,
    LUID,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_INCREASE_QUOTA_NAME,
    SE_PRIVILEGE_ENABLED, SE_PROF_SINGLE_PROCESS_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
    TOKEN_QUERY,
};
use windows::Win32::System::Memory::SetSystemFileCacheSize;
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, EnumProcesses, GetPerformanceInfo, PERFORMANCE_INFORMATION,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
};
use windows::core::PCWSTR;

const SYSTEM_MEMORY_LIST_INFORMATION: u32 = 80;
const SYSTEM_COMBINE_PHYSICAL_MEMORY_INFORMATION: u32 = 130;

const MEMORY_FLUSH_MODIFIED_LIST: u32 = 3;
const MEMORY_PURGE_STANDBY_LIST: u32 = 4;
const MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST: u32 = 5;

const STATUS_ACCESS_DENIED: i32 = 0xc0000022_u32 as i32;
const STATUS_PRIVILEGE_NOT_HELD: i32 = 0xc0000061_u32 as i32;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSetSystemInformation(
        information_class: u32,
        information: *mut c_void,
        information_length: u32,
    ) -> i32;
}

#[repr(C)]
#[derive(Default)]
struct MemoryCombineInformationEx {
    handle: usize,
    pages_combined: usize,
    flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryCleanMode {
    Gentle,
    Deep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryCleanTargets {
    pub working_sets: bool,
    pub low_priority_standby: bool,
    pub standby_list: bool,
    pub system_file_cache: bool,
    pub modified_page_list: bool,
    pub combine_pages: bool,
}

impl Default for MemoryCleanTargets {
    fn default() -> Self {
        Self::gentle()
    }
}

impl MemoryCleanTargets {
    pub const fn gentle() -> Self {
        Self {
            working_sets: true,
            low_priority_standby: true,
            standby_list: false,
            system_file_cache: false,
            modified_page_list: false,
            combine_pages: true,
        }
    }

    pub const fn deep() -> Self {
        Self {
            working_sets: true,
            low_priority_standby: false,
            standby_list: true,
            system_file_cache: true,
            modified_page_list: true,
            combine_pages: true,
        }
    }

    pub const fn from_mode(mode: MemoryCleanMode) -> Self {
        match mode {
            MemoryCleanMode::Gentle => Self::gentle(),
            MemoryCleanMode::Deep => Self::deep(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryOverview {
    pub phys_total_bytes: u64,
    pub phys_avail_bytes: u64,
    pub phys_used_bytes: u64,
    pub commit_total_bytes: u64,
    pub commit_limit_bytes: u64,
    /// System cache including the system working set; overlaps physical used/available memory.
    pub system_cache_bytes: u64,
    pub kernel_paged_bytes: u64,
    pub kernel_nonpaged_bytes: u64,
    pub compressed_bytes: Option<u64>,
}

/// Extracts compressed memory bytes from the `MemCompression` pseudo-process,
/// falling back to `working_set_size` when `private_working_set` reports 0.
pub fn compressed_from_processes(processes: &[crate::ProcessSample]) -> Option<u64> {
    processes
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case("MemCompression"))
        .map(|p| {
            if p.private_working_set > 0 {
                p.private_working_set
            } else {
                p.working_set_size
            }
        })
}

/// Arbitrates kernel store compression size over the `MemCompression` process fallback.
/// Preserves an explicit `Some(0)` from the kernel store without falling back.
pub const fn choose_compressed_bytes(
    store_bytes: Option<u64>,
    process_bytes: Option<u64>,
) -> Option<u64> {
    match store_bytes {
        Some(v) => Some(v),
        None => process_bytes,
    }
}

pub const MAX_CLEAN_LOG_ENTRIES: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryCleanLogEntry {
    pub timestamp_unix: u64,
    pub trigger: &'static str,
    pub before_pct: u8,
    pub after_pct: u8,
    pub freed_bytes: u64,
}

pub fn clean_history_file_path() -> Option<std::path::PathBuf> {
    crate::settings::app_data_dir().map(|dir| dir.join("clean_history.json"))
}

fn clean_trigger_from_token(token: &str) -> &'static str {
    match token.trim().trim_matches('"') {
        "手动" => "手动",
        "托盘" => "托盘",
        "阈值" => "阈值",
        "定时" => "定时",
        _ => "手动",
    }
}

fn extract_json_token<'a>(obj: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\":");
    let start = obj.find(&needle)? + needle.len();
    let rest = obj[start..].trim_start();
    let end = rest.find([',', '}', '\n', '\r']).unwrap_or(rest.len());
    Some(rest[..end].trim())
}

pub(crate) fn serialize_clean_history(entries: &[MemoryCleanLogEntry]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("[\n");
    for (i, e) in entries.iter().take(MAX_CLEAN_LOG_ENTRIES).enumerate() {
        if i > 0 {
            out.push_str(",\n");
        }
        let _ = write!(
            out,
            "  {{\"t\":{},\"src\":\"{}\",\"before\":{},\"after\":{},\"freed\":{}}}",
            e.timestamp_unix, e.trigger, e.before_pct, e.after_pct, e.freed_bytes
        );
    }
    out.push_str("\n]\n");
    out
}

pub(crate) fn parse_clean_history(content: &str) -> Vec<MemoryCleanLogEntry> {
    let mut entries = Vec::new();
    let mut rest = content;
    while entries.len() < MAX_CLEAN_LOG_ENTRIES {
        let Some(open) = rest.find('{') else {
            break;
        };
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            break;
        };
        let obj = &after_open[..close];
        rest = &after_open[close + 1..];

        let Some(timestamp_unix) = extract_json_token(obj, "t").and_then(|v| v.parse::<u64>().ok())
        else {
            continue;
        };
        let trigger = extract_json_token(obj, "src").map_or("手动", clean_trigger_from_token);
        let before_pct = extract_json_token(obj, "before")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(0)
            .min(100);
        let after_pct = extract_json_token(obj, "after")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(0)
            .min(100);
        let freed_bytes = extract_json_token(obj, "freed")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        entries.push(MemoryCleanLogEntry {
            timestamp_unix,
            trigger,
            before_pct,
            after_pct,
            freed_bytes,
        });
    }
    entries
}

pub(crate) fn load_clean_history_from(path: &std::path::Path) -> Vec<MemoryCleanLogEntry> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_clean_history(&content)
}

pub(crate) fn save_clean_history_to(
    path: &std::path::Path,
    entries: &[MemoryCleanLogEntry],
) -> Result<(), crate::CoreError> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(path, serialize_clean_history(entries))
        .map_err(|e| crate::CoreError::Win32(e.raw_os_error().unwrap_or(5) as u32))
}

pub fn load_clean_history() -> Vec<MemoryCleanLogEntry> {
    let Some(path) = clean_history_file_path() else {
        return Vec::new();
    };
    load_clean_history_from(&path)
}

pub fn save_clean_history(entries: &[MemoryCleanLogEntry]) -> Result<(), crate::CoreError> {
    let Some(path) = clean_history_file_path() else {
        return Ok(());
    };
    save_clean_history_to(&path, entries)
}

pub fn query_memory_overview() -> MemoryOverview {
    let mut pi = PERFORMANCE_INFORMATION {
        cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
        ..Default::default()
    };
    // SAFETY: pi.cb is initialized to the exact struct size.
    if unsafe { GetPerformanceInfo(&mut pi, pi.cb) }.is_ok() {
        return overview_from_performance_info(&pi);
    }
    let (used, total) = query_memory_usage();
    MemoryOverview {
        phys_total_bytes: total,
        phys_avail_bytes: total.saturating_sub(used),
        phys_used_bytes: used,
        ..Default::default()
    }
}

fn overview_from_performance_info(pi: &PERFORMANCE_INFORMATION) -> MemoryOverview {
    let page = pi.PageSize as u64;
    let phys_total = (pi.PhysicalTotal as u64).saturating_mul(page);
    let phys_avail = (pi.PhysicalAvailable as u64).saturating_mul(page);
    MemoryOverview {
        phys_total_bytes: phys_total,
        phys_avail_bytes: phys_avail,
        phys_used_bytes: phys_total.saturating_sub(phys_avail),
        commit_total_bytes: (pi.CommitTotal as u64).saturating_mul(page),
        commit_limit_bytes: (pi.CommitLimit as u64).saturating_mul(page),
        system_cache_bytes: (pi.SystemCache as u64).saturating_mul(page),
        kernel_paged_bytes: (pi.KernelPaged as u64).saturating_mul(page),
        kernel_nonpaged_bytes: (pi.KernelNonpaged as u64).saturating_mul(page),
        compressed_bytes: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryCleanReport {
    pub mode: MemoryCleanMode,
    pub before_used: u64,
    pub after_used: u64,
    pub freed_bytes: u64,
    pub before_pct: u8,
    pub after_pct: u8,
    pub elevated_needed: bool,
    pub message: String,
}

fn query_memory_usage() -> (u64, u64) {
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: dwLength is initialized to the exact struct size.
    if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
        let total = mem.ullTotalPhys;
        let used = total.saturating_sub(mem.ullAvailPhys);
        (used, total)
    } else {
        (0, 0)
    }
}

pub(crate) fn enable_privilege(name: PCWSTR) -> bool {
    // SAFETY: current process pseudo-handle is valid.
    let Ok(token) = crate::process::open_process_token(
        unsafe { GetCurrentProcess() },
        TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
    ) else {
        return false;
    };

    let mut luid = LUID::default();
    // SAFETY: name is a static NUL-terminated UTF-16 privilege constant.
    let lookup_ok = unsafe { LookupPrivilegeValueW(None, name, &mut luid) }.is_ok();
    if !lookup_ok {
        return false;
    }
    let tp = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: token has TOKEN_ADJUST_PRIVILEGES and tp points to a 1-element struct.
    let adj_ok = unsafe {
        AdjustTokenPrivileges(
            HANDLE(token.as_raw_handle()),
            false,
            Some(&tp),
            0,
            None,
            None,
        )
    }
    .is_ok();
    // SAFETY: reading thread-local Win32 error code immediately after AdjustTokenPrivileges.
    adj_ok && unsafe { GetLastError() } != ERROR_NOT_ALL_ASSIGNED
}

fn set_memory_list(mut command: u32) -> Result<(), i32> {
    // SAFETY: command is a valid 4-byte SYSTEM_MEMORY_LIST_COMMAND value.
    let status = unsafe {
        NtSetSystemInformation(
            SYSTEM_MEMORY_LIST_INFORMATION,
            (&mut command as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    if status >= 0 { Ok(()) } else { Err(status) }
}

fn combine_physical_memory() -> Result<(), i32> {
    let mut info = MemoryCombineInformationEx::default();
    // SAFETY: info is zero-initialized with its exact struct size.
    let status = unsafe {
        NtSetSystemInformation(
            SYSTEM_COMBINE_PHYSICAL_MEMORY_INFORMATION,
            (&mut info as *mut MemoryCombineInformationEx).cast(),
            size_of::<MemoryCombineInformationEx>() as u32,
        )
    };
    if status >= 0 { Ok(()) } else { Err(status) }
}

fn flush_system_file_cache() -> windows::core::Result<()> {
    // SAFETY: passing (usize::MAX, usize::MAX, 0) flushes the Windows system file cache.
    unsafe { SetSystemFileCacheSize(usize::MAX, usize::MAX, 0) }
}

/// Computes Task Manager-aligned physical memory usage percentage (rounded to nearest integer).
pub fn memory_usage_percent(used_bytes: u64, total_bytes: u64) -> u8 {
    if total_bytes == 0 {
        return 0;
    }
    ((used_bytes as f64 / total_bytes as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

pub(crate) fn compute_report(
    mode: MemoryCleanMode,
    before_used: u64,
    after_used: u64,
    total_phys: u64,
    elevated_needed: bool,
) -> MemoryCleanReport {
    let freed_bytes = before_used.saturating_sub(after_used);
    let before_pct = memory_usage_percent(before_used, total_phys);
    let after_pct = memory_usage_percent(after_used, total_phys);
    let message = if elevated_needed {
        "部分清理需要管理员权限，请以管理员身份运行 Velt 后重试".to_owned()
    } else if freed_bytes > 0 {
        format!(
            "已释放 {}（{}% → {}%）",
            format_freed_bytes(freed_bytes),
            before_pct,
            after_pct
        )
    } else {
        format!(
            "已完成{}内存清理（当前占用 {}%）",
            mode_label(mode),
            after_pct
        )
    };

    MemoryCleanReport {
        mode,
        before_used,
        after_used,
        freed_bytes,
        before_pct,
        after_pct,
        elevated_needed,
        message,
    }
}

fn mode_label(mode: MemoryCleanMode) -> &'static str {
    match mode {
        MemoryCleanMode::Gentle => "温和",
        MemoryCleanMode::Deep => "深度",
    }
}

pub fn format_freed_bytes(bytes: u64) -> String {
    let mut out = String::new();
    write_freed_bytes(&mut out, bytes);
    out
}

/// Appends a memory size without allocating an intermediate string.
pub fn write_freed_bytes(out: &mut String, bytes: u64) {
    crate::write_bytes_unit(out, bytes, crate::ByteUnit::Legacy);
}

pub fn clean_system_memory(mode: MemoryCleanMode) -> MemoryCleanReport {
    clean_system_memory_with_targets(mode, MemoryCleanTargets::from_mode(mode))
}

pub(crate) fn should_clean_working_set_pid(pid: u32, self_pid: u32) -> bool {
    pid > 4 && pid != self_pid
}

fn permission_denied(code: windows::core::HRESULT) -> bool {
    code == ERROR_ACCESS_DENIED.to_hresult() || code == ERROR_PRIVILEGE_NOT_HELD.to_hresult()
}

fn empty_other_working_sets() -> windows::core::Result<()> {
    let mut pids = vec![0u32; 1024];
    let mut bytes_returned = 0u32;
    loop {
        let cb = (pids.len() * size_of::<u32>()) as u32;
        // SAFETY: pids is a writable u32 buffer of size cb bytes.
        unsafe { EnumProcesses(pids.as_mut_ptr(), cb, &mut bytes_returned) }?;
        let count = bytes_returned as usize / size_of::<u32>();
        if count < pids.len() {
            pids.truncate(count);
            break;
        }
        pids.resize(pids.len() * 2, 0);
    }

    let self_pid = std::process::id();
    let mut ok_count = 0u32;
    let mut denied = false;
    for pid in pids {
        if !should_clean_working_set_pid(pid, self_pid) {
            continue;
        }
        // SAFETY: OpenProcess opens the target PID with minimal quota/query rights and closes it once.
        match unsafe {
            OpenProcess(
                PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            )
        } {
            Ok(handle) => {
                // SAFETY: OpenProcess transferred ownership of a valid process handle.
                let owned = unsafe { OwnedHandle::from_raw_handle(handle.0) };
                // SAFETY: owned holds a valid process handle with PROCESS_SET_QUOTA.
                let res = unsafe { EmptyWorkingSet(HANDLE(owned.as_raw_handle())) };
                match res {
                    Ok(()) => ok_count += 1,
                    Err(err) if permission_denied(err.code()) => denied = true,
                    Err(_) => {}
                }
            }
            Err(err) if permission_denied(err.code()) => {
                denied = true;
            }
            Err(_) => {}
        }
    }
    if ok_count > 0 {
        Ok(())
    } else if denied {
        Err(ERROR_ACCESS_DENIED.into())
    } else {
        Ok(())
    }
}

pub fn clean_system_memory_with_targets(
    mode: MemoryCleanMode,
    targets: MemoryCleanTargets,
) -> MemoryCleanReport {
    let (before_used, total_phys) = query_memory_usage();
    let _ = enable_privilege(SE_PROF_SINGLE_PROCESS_NAME);
    let _ = enable_privilege(SE_INCREASE_QUOTA_NAME);

    let mut privilege_denied = false;

    let mut apply_nt = |res: Result<(), i32>| match res {
        Ok(()) => {}
        Err(code) if code == STATUS_PRIVILEGE_NOT_HELD || code == STATUS_ACCESS_DENIED => {
            privilege_denied = true;
        }
        Err(_) => {}
    };

    let cache_res = if targets.system_file_cache {
        Some(flush_system_file_cache())
    } else {
        None
    };

    if targets.modified_page_list {
        apply_nt(set_memory_list(MEMORY_FLUSH_MODIFIED_LIST));
    }
    if targets.standby_list {
        apply_nt(set_memory_list(MEMORY_PURGE_STANDBY_LIST));
    } else if targets.low_priority_standby {
        apply_nt(set_memory_list(MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST));
    }
    if targets.combine_pages {
        apply_nt(combine_physical_memory());
    }

    if targets.working_sets {
        match empty_other_working_sets() {
            Ok(()) => {}
            Err(err) if permission_denied(err.code()) => {
                privilege_denied = true;
            }
            Err(_) => {}
        }
    }

    if let Some(res) = cache_res {
        match res {
            Ok(()) => {}
            Err(err) if permission_denied(err.code()) => {
                privilege_denied = true;
            }
            Err(_) => {}
        }
    }

    let (after_used, _) = query_memory_usage();
    compute_report(mode, before_used, after_used, total_phys, privilege_denied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_errors_use_hresult_encoding() {
        for error in [ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD] {
            let error = windows::core::Error::from(error);
            assert!(permission_denied(error.code()));
        }
        assert!(!permission_denied(windows::core::HRESULT(5)));
        assert!(!permission_denied(windows::core::HRESULT(0)));
        assert!(!permission_denied(
            windows::Win32::Foundation::ERROR_INVALID_PARAMETER.to_hresult()
        ));
    }

    #[test]
    fn system_commit_uses_performance_page_counts() {
        let pi = super::PERFORMANCE_INFORMATION {
            PageSize: 4096,
            CommitTotal: 12345,
            CommitLimit: 54321,
            PhysicalTotal: 10000,
            PhysicalAvailable: 4000,
            SystemCache: 7000,
            ..Default::default()
        };
        let overview = super::overview_from_performance_info(&pi);
        assert_eq!(overview.commit_total_bytes, 12345 * 4096);
        assert_eq!(overview.commit_limit_bytes, 54321 * 4096);
        assert_eq!(overview.phys_used_bytes, 6000 * 4096);
        assert_eq!(overview.system_cache_bytes, 7000 * 4096);
    }

    #[test]
    fn compute_report_calculates_freed_bytes_and_percentages() {
        let total = 16 * 1024 * 1024 * 1024_u64;
        let before = 12 * 1024 * 1024 * 1024_u64;
        let after = 9 * 1024 * 1024 * 1024_u64;
        let r = compute_report(MemoryCleanMode::Gentle, before, after, total, false);
        assert_eq!(r.before_pct, 75);
        assert_eq!(r.after_pct, 56);
        assert_eq!(r.freed_bytes, 3 * 1024 * 1024 * 1024);
        assert!(!r.elevated_needed);
        assert!(r.message.contains("3.00 GB"));
        assert!(r.message.contains("75% → 56%"));
    }

    #[test]
    fn compute_report_handles_zero_total_and_rebound_usage() {
        let r = compute_report(MemoryCleanMode::Deep, 100, 150, 0, false);
        assert_eq!(r.freed_bytes, 0);
        assert_eq!(r.before_pct, 0);
        assert_eq!(r.after_pct, 0);
        assert!(r.message.contains("深度"));
    }

    #[test]
    fn compute_report_formats_elevation_needed_message() {
        let r = compute_report(MemoryCleanMode::Gentle, 1000, 1000, 2000, true);
        assert!(r.elevated_needed);
        assert!(r.message.contains("管理员"));
    }

    #[test]
    fn partial_cleanup_does_not_hide_a_permission_failure() {
        let report = compute_report(MemoryCleanMode::Deep, 1000, 800, 2000, true);
        assert_eq!(report.freed_bytes, 200);
        assert!(report.elevated_needed);
        assert!(report.message.contains("管理员"));
        assert!(!report.message.contains("已完成"));
    }

    #[test]
    fn clean_history_round_trip_and_cap_at_thirty_entries() {
        let dir = std::env::temp_dir().join(format!("velt_clean_hist_test_{}", std::process::id()));
        let path = dir.join("clean_history.json");
        let _ = std::fs::remove_dir_all(&dir);

        let entries: Vec<MemoryCleanLogEntry> = (0..35)
            .map(|i| MemoryCleanLogEntry {
                timestamp_unix: 1_733_456_700 + i,
                trigger: match i % 4 {
                    0 => "手动",
                    1 => "托盘",
                    2 => "阈值",
                    _ => "定时",
                },
                before_pct: 80,
                after_pct: 52,
                freed_bytes: (i + 1) * 1024 * 1024,
            })
            .collect();

        save_clean_history_to(&path, &entries).expect("save clean history");
        let loaded = load_clean_history_from(&path);
        assert_eq!(loaded.len(), MAX_CLEAN_LOG_ENTRIES);
        assert_eq!(loaded, entries[..MAX_CLEAN_LOG_ENTRIES]);
        assert!(parse_clean_history("invalid json").is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "changes host working sets and system memory state"]
    fn clean_system_memory_gentle_executes_without_panic() {
        let report = clean_system_memory(MemoryCleanMode::Gentle);
        assert!(report.before_pct <= 100);
        assert!(report.after_pct <= 100);
        assert!(!report.message.is_empty());
    }

    #[test]
    fn clean_targets_presets_match_expected_flags() {
        let g = MemoryCleanTargets::gentle();
        assert!(g.working_sets && g.low_priority_standby && g.combine_pages);
        assert!(!g.standby_list && !g.system_file_cache && !g.modified_page_list);
        let d = MemoryCleanTargets::deep();
        assert!(
            d.working_sets
                && d.standby_list
                && d.system_file_cache
                && d.modified_page_list
                && d.combine_pages
        );
    }

    #[test]
    fn working_set_clean_excludes_self_and_system_pids() {
        let self_pid = std::process::id();
        assert!(!should_clean_working_set_pid(self_pid, self_pid));
        assert!(!should_clean_working_set_pid(0, self_pid));
        assert!(!should_clean_working_set_pid(4, self_pid));
        assert!(should_clean_working_set_pid(self_pid + 4, self_pid));
    }

    #[test]
    fn choose_compressed_bytes_preserves_explicit_zero_store() {
        assert_eq!(choose_compressed_bytes(Some(0), Some(512 << 20)), Some(0));
        assert_eq!(
            choose_compressed_bytes(Some(128 << 20), Some(512 << 20)),
            Some(128 << 20)
        );
        assert_eq!(
            choose_compressed_bytes(None, Some(512 << 20)),
            Some(512 << 20)
        );
        assert_eq!(choose_compressed_bytes(None, None), None);
    }

    #[test]
    fn compressed_from_processes_falls_back_to_working_set_when_private_zero() {
        let make_proc = |name: &str, private_ws: u64, ws: u64| crate::ProcessSample {
            pid: 42,
            ppid: 4,
            name: name.to_owned(),
            group: crate::ProcessGroup::System,
            cpu_percent: 0.0,
            private_working_set: private_ws,
            working_set_size: ws,
            disk_bytes_per_sec: 0,
            net_bps: 0,
            threads: 1,
            handles: 1,
            priority_base: 8,
            is_suspended: false,
            session_id: 0,
            commit_bytes: 0,
            kernel_percent: 0.0,
            user_percent: 0.0,
            read_total_bytes: 0,
            write_total_bytes: 0,
            create_time: 0,
            exe_path: Default::default(),
            file_description: Default::default(),
            window_title: String::new(),
            subprocess_role: String::new(),
            semantic_tag: String::new(),
            user: Default::default(),
            arch: String::new(),
            integrity: String::new(),
            is_efficiency_mode: false,
            is_hung: false,
            has_visible_window: false,
            category: crate::ProcessCategory::Windows,
            gpu_percent: 0.0,
            context_switches: 0,
            hard_faults: 0,
            paged_pool_bytes: 0,
            non_paged_pool_bytes: 0,
            gpu_dedicated_bytes: 0,
            gpu_shared_bytes: 0,
            command_line: Default::default(),
            file_version: Default::default(),
        };

        assert_eq!(
            compressed_from_processes(&[make_proc("svchost.exe", 10, 20)]),
            None
        );
        assert_eq!(
            compressed_from_processes(&[make_proc("MemCompression", 0, 256 << 20)]),
            Some(256 << 20)
        );
        assert_eq!(
            compressed_from_processes(&[make_proc("memcompression", 128 << 20, 256 << 20)]),
            Some(128 << 20)
        );
    }
}
