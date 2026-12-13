//! Windows system telemetry, process/service/network inspection, and control primitives.
//!
//! Pure backend crate with zero UI or Win32 windowing dependencies; all external
//! kernel/Win32 buffers are bounds-checked and mapped to [`CoreError`].

pub mod autostart_task;
mod cpu;
mod disk;
mod elevation;
mod etw;
mod fixed;
mod gpu;
mod history;
mod hotkey;
mod icon;
mod lock;
mod memory;
mod native_process;
mod net;
mod nt;
mod peb;
mod persistence;
mod ports;
mod process;
mod registry;
mod rules;
mod semantic;
mod service;
mod settings;
mod startup;
mod taskmgr;
mod trust;
mod wait_chain;
mod window_ops;

pub use elevation::is_elevated;
pub use fixed::{
    Fixed, write_bytes_mb, write_bytes_unit, write_compact_rate, write_mem_unit, write_rate_mb_s,
    write_rate_unit,
};
pub use history::{
    HISTORY_RETENTION_SECS, HISTORY_SAMPLE_SECS, HistoryPoint, HistoryStore, HistorySummary,
    ONE_DAY_SECS, SEVEN_DAYS_SECS, TopProcessStat, format_filetime_local, format_process_uptime,
    format_unix_local, format_unix_local_hms_into, format_unix_local_into, local_utc_offset_secs,
    now_unix_secs, round_history_percent, summarize_history, top5_from_processes,
};
pub use hotkey::HotkeyConfig;
pub use icon::{IconCache, IconPixels, extract_exe_icon};
pub use lock::{
    FileLockerInfo, find_file_lockers, find_file_lockers_with_processes, find_lockers_for_paths,
    format_lock_error, normalize_lock_path, parse_lock_paths,
};
pub use memory::{
    MAX_CLEAN_LOG_ENTRIES, MemoryCleanLogEntry, MemoryCleanMode, MemoryCleanReport,
    MemoryCleanTargets, MemoryOverview, clean_system_memory, clean_system_memory_with_targets,
    format_freed_bytes, load_clean_history, memory_usage_percent, query_memory_overview,
    save_clean_history, write_freed_bytes,
};
pub use net::flush_dns_cache;
pub use peb::{ProcessEnvInfo, inspect_process_env};
pub use persistence::atomic_write_file;
pub use ports::{ListeningPort, PortProtocol, disconnect_tcp_port_connections};
pub use process::{
    IoPriority, ModuleInfo, PriorityClass, ProcessDetail, ProcessHandleItem, ThreadInfo,
    ThreadState, attach_debugger, attach_debugger_for_instance, default_minidump_path,
    empty_working_set, empty_working_set_for_instance, explorer_pids, format_aedebug_command,
    get_process_io_priority, get_process_memory_priority, inspect_process,
    inspect_process_for_instance, inspect_process_handles, inspect_process_handles_for_instance,
    inspect_process_modules, inspect_process_modules_for_instance, inspect_process_threads,
    inspect_process_threads_for_instance, query_aedebug_command, restart_explorer, resume_process,
    resume_process_for_instance, resume_thread, run_new_task, set_efficiency_mode,
    set_efficiency_mode_for_instance, set_process_affinity, set_process_affinity_for_instance,
    set_process_io_priority, set_process_io_priority_for_instance, set_process_memory_priority,
    set_process_memory_priority_for_instance, set_process_priority,
    set_process_priority_for_instance, suspend_process, suspend_process_for_instance,
    suspend_thread, terminate_process, terminate_process_for_instance, terminate_process_tree,
    trim_current_working_set, write_minidump, write_minidump_for_instance,
};
pub use rules::{
    PaletteCommand, RuleAction, RuleAlert, RuleEvaluator, ServiceOp, WatchdogRule,
    allocate_rule_id, load_rules, parse_palette_command, process_name_matches, save_rules,
};
pub use semantic::{MAX_SEMANTIC_TAG_CHARS, SemanticTagCache, extract_semantic_tag};
pub use service::{
    ServiceInfo, ServiceStartType, ServiceStatus, delete_service, list_services, restart_service,
    start_service, stop_service,
};
pub use settings::{
    ByteUnit, CloseBehavior, EXTRA_COL_ALL_MASK, EXTRA_COL_ARCH, EXTRA_COL_COMMAND_LINE,
    EXTRA_COL_CONTEXT_SWITCHES, EXTRA_COL_ELEVATED, EXTRA_COL_FILE_VERSION,
    EXTRA_COL_GPU_DEDICATED, EXTRA_COL_GPU_SHARED, EXTRA_COL_HARD_FAULTS,
    EXTRA_COL_KERNEL_USER_CPU, EXTRA_COL_NON_PAGED_POOL, EXTRA_COL_PAGED_POOL,
    EXTRA_COL_POWER_USAGE, EXTRA_COL_RUNTIME, METRIC_ALL_MASK, METRIC_CPU, METRIC_DISK, METRIC_GPU,
    METRIC_MEM, METRIC_NET, METRIC_NPU, METRIC_TEMP, MonitorMetrics, PillDoubleClickAction,
    PillSurface, SettingsLoadOutcome, TrayIconStyle, VeltSettings, app_data_dir,
    has_unmarked_login_command, is_run_at_startup, load_settings, load_settings_checked_from,
    load_settings_from, parse_settings_json, save_settings, save_settings_to,
    serialize_settings_json, set_run_at_startup, sync_run_at_startup_if_needed,
};
pub use startup::{
    StartupItem, StartupSource, add_startup_item, format_startup_command,
    is_protected_startup_item, list_startup_items, remove_startup_item, set_startup_enabled,
    startup_name_from_path,
};
pub use taskmgr::{
    clear_taskmgr_takeover, set_taskmgr_takeover, taskmgr_debugger, taskmgr_takeover_active,
};
pub use trust::{
    SignatureStatus, TrustReport, compute_file_sha256, verify_process_trust, virustotal_file_url,
};
pub use wait_chain::{
    WaitChainNode, WaitChainReport, analyze_process_wait_chain, analyze_wait_chain,
};
pub use window_ops::{
    center_process_window, find_main_window_for_pid, is_window_topmost, toggle_window_topmost,
};

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_NOT_FOUND};
use windows::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessGroup {
    App,
    Background,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProcessCategory {
    App,
    Background,
    Windows,
}

impl ProcessCategory {
    pub const ALL: [Self; 3] = [Self::App, Self::Background, Self::Windows];

    pub const fn index(self) -> usize {
        match self {
            Self::App => 0,
            Self::Background => 1,
            Self::Windows => 2,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::App => "应用",
            Self::Background => "后台进程",
            Self::Windows => "Windows 进程",
        }
    }
}

fn is_core_windows_process_name(name: &str) -> bool {
    let base = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name);
    [
        "system",
        "system idle process",
        "secure system",
        "registry",
        "memory compression",
        "smss",
        "csrss",
        "wininit",
        "winlogon",
        "services",
        "lsass",
        "svchost",
        "dwm",
        "fontdrvhost",
        "sihost",
        "taskhostw",
        "runtimebroker",
        "searchhost",
        "shellexperiencehost",
        "startmenuexperiencehost",
        "conhost",
        "ctfmon",
        "audiodg",
        "spoolsv",
        "wmiprvse",
        "msmpeng",
        "applicationframehost",
    ]
    .iter()
    .any(|known| base.eq_ignore_ascii_case(known))
}

fn is_system32_or_syswow64_path(exe_path: &str) -> bool {
    let lower = exe_path.to_ascii_lowercase();
    lower.contains("\\windows\\system32\\") || lower.contains("\\windows\\syswow64\\")
}

/// Classifies a process into `App`, `Background`, or `Windows`.
pub fn classify_process_category(
    pid: u32,
    name: &str,
    exe_path: &str,
    has_visible_window: bool,
) -> ProcessCategory {
    if pid == 0 || pid == 4 || is_core_windows_process_name(name) {
        ProcessCategory::Windows
    } else if has_visible_window {
        ProcessCategory::App
    } else if is_system32_or_syswow64_path(exe_path) {
        ProcessCategory::Windows
    } else {
        ProcessCategory::Background
    }
}

/// A PID paired with its Windows creation time; never identifies a replacement process.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProcessKey {
    pub pid: u32,
    pub create_time: u64,
}

impl ProcessKey {
    pub const fn new(pid: u32, create_time: i64) -> Self {
        Self {
            pid,
            create_time: create_time as u64,
        }
    }
}

impl From<&ProcessSample> for ProcessKey {
    fn from(process: &ProcessSample) -> Self {
        Self::new(process.pid, process.create_time)
    }
}

#[derive(Debug, Clone)]
pub struct ProcessSample {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub group: ProcessGroup,
    pub cpu_percent: f32,
    pub private_working_set: u64,
    pub working_set_size: u64,
    pub disk_bytes_per_sec: u64,
    pub net_bps: u64,
    pub threads: u32,
    pub handles: u32,
    pub priority_base: i32,
    pub is_suspended: bool,
    pub session_id: u32,
    pub commit_bytes: u64,
    pub kernel_percent: f32,
    pub user_percent: f32,
    pub read_total_bytes: u64,
    pub write_total_bytes: u64,
    pub create_time: i64,
    pub exe_path: Arc<str>,
    pub file_description: Arc<str>,
    pub window_title: String,
    pub subprocess_role: String,
    pub semantic_tag: String,
    pub user: Arc<str>,
    pub arch: String,
    pub integrity: String,
    pub is_efficiency_mode: bool,
    pub is_hung: bool,
    pub has_visible_window: bool,
    pub category: ProcessCategory,
    pub gpu_percent: f32,
    pub context_switches: u64,
    pub hard_faults: u32,
    pub paged_pool_bytes: u64,
    pub non_paged_pool_bytes: u64,
    pub gpu_dedicated_bytes: u64,
    pub gpu_shared_bytes: u64,
    pub command_line: Arc<str>,
    pub file_version: Arc<str>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuAdapterSample {
    pub luid: u64,
    pub name: String,
    pub vendor_id: u32,
    pub utilization_percent: f32,
    pub vram_used_bytes: u64,
    pub vram_total_bytes: u64,
    pub shared_vram_used_bytes: u64,
    pub engine_3d: f32,
    pub engine_copy: f32,
    pub engine_video_encode: f32,
    pub engine_video_decode: f32,
    pub temp_celsius: Option<u32>,
    pub power_watts: Option<f32>,
}

/// A process's utilization of one physical GPU engine, before busiest-engine reduction.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GpuProcessEngine {
    pub pid: u32,
    pub luid: u64,
    pub physical: u32,
    pub engine: u32,
    pub utilization_percent: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NpuAdapterSample {
    pub luid: u64,
    pub name: String,
    pub vendor_id: u32,
    pub utilization_percent: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiskSample {
    pub instance: String,
    pub active_available: bool,
    pub throughput_available: bool,
    pub active_percent: f32,
    pub read_bytes_per_sec: u64,
    pub write_bytes_per_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkAdapterSample {
    pub luid: u64,
    pub name: String,
    pub description: String,
    pub is_hardware: bool,
    /// Selected by the current default route, independently of the viewed adapter.
    pub is_default_egress: bool,
    pub rx_bytes_per_sec: u64,
    pub tx_bytes_per_sec: u64,
    pub link_speed_bps: u64,
}

/// Availability of an optional subsystem. No request or a missing rate
/// baseline must not be reported as a successful measurement of zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SampleStatus {
    #[default]
    NotRequested,
    Ready,
    Unavailable,
}

/// Availability of the requested network series, independent of other NICs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkAvailability {
    Ready,
    WarmingUp,
    Disconnected,
    Unavailable,
}

fn collect_optional<T, E>(
    requested: bool,
    fetch: impl FnOnce() -> Result<Vec<T>, E>,
) -> (Vec<T>, SampleStatus) {
    if !requested {
        return (Vec::new(), SampleStatus::NotRequested);
    }
    match fetch() {
        Ok(items) => (items, SampleStatus::Ready),
        Err(_) => (Vec::new(), SampleStatus::Unavailable),
    }
}

#[derive(Debug, Clone, Default)]
pub struct SystemSummary {
    /// Enumeration status only. Use network_rates() for the selected series.
    pub network_status: SampleStatus,
    /// Interfaces seen this frame, without two adjacent comparable observations.
    pub net_pending_luids: Vec<u64>,
    /// A CPU time delta could not be measured, independently of other metrics.
    pub cpu_pending: bool,
    pub port_status: SampleStatus,
    /// PID-only deltas have no safe baseline for these process instances.
    pub pid_rates_pending: Vec<ProcessKey>,
    pub total_cpu_percent: f32,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub memory_committed_bytes: u64,
    pub memory_commit_limit_bytes: u64,
    pub memory_compressed_bytes: Option<u64>,
    pub disk_active_available: bool,
    pub disk_throughput_available: bool,
    pub disk_active_percent: f32,
    pub disk_total_bytes_per_sec: u64,
    pub disks: Vec<DiskSample>,
    pub net_rx_bytes_per_sec: u64,
    pub net_tx_bytes_per_sec: u64,
    pub cpu_name: String,
    pub cpu_mhz: u32,
    pub net_adapter_name: String,
    pub net_adapters: Vec<NetworkAdapterSample>,
    pub active_net_adapter_luid: Option<u64>,
    pub net_link_speed_bps: u64,
    pub process_net_access_denied: bool,
    pub process_count: u32,
    pub thread_count: u32,
    pub handle_count: u32,
    pub logical_cpus: u32,
    pub per_core_cpu: Vec<f32>,
    pub gpu_name: String,
    pub gpu_vram_total_bytes: u64,
    pub gpu_vram_used_bytes: u64,
    pub gpu_shared_vram_used_bytes: u64,
    pub gpu_utilization_percent: f32,
    pub gpus: Vec<GpuAdapterSample>,
    pub gpu_process_engines: Vec<GpuProcessEngine>,
    pub npus: Vec<NpuAdapterSample>,
    pub self_private_bytes: u64,
    pub uptime_secs: u64,
    pub telemetry_pending: bool,
}

impl SystemSummary {
    pub fn cpu_rate(&self) -> Option<f32> {
        (!self.telemetry_pending && !self.cpu_pending && self.total_cpu_percent.is_finite())
            .then_some(self.total_cpu_percent)
    }

    pub fn network_availability_for(&self, luid: Option<u64>) -> NetworkAvailability {
        use NetworkAvailability::*;
        if self.telemetry_pending || self.network_status == SampleStatus::NotRequested {
            return WarmingUp;
        }
        if self.network_status == SampleStatus::Unavailable {
            return Unavailable;
        }
        if let Some(id) = luid {
            if !self.net_adapters.iter().any(|a| a.luid == id) {
                return Disconnected;
            }
            if self.net_pending_luids.contains(&id) {
                return WarmingUp;
            }
        } else if !self.net_pending_luids.is_empty() {
            // Mirror the hardware-first eligibility in select_network_summary.
            let hardware = self.net_adapters.iter().any(|a| a.is_hardware);
            if self
                .net_adapters
                .iter()
                .any(|a| (!hardware || a.is_hardware) && self.net_pending_luids.contains(&a.luid))
            {
                return WarmingUp;
            }
        }
        Ready
    }

    pub fn network_availability(&self) -> NetworkAvailability {
        self.network_availability_for(self.active_net_adapter_luid)
    }

    /// The network source is independent of both CPU availability and an idle NIC.
    pub fn network_rates(&self) -> Option<(u64, u64)> {
        (self.network_availability() == NetworkAvailability::Ready)
            .then_some((self.net_rx_bytes_per_sec, self.net_tx_bytes_per_sec))
    }

    pub fn history_network_kbps(&self) -> Option<u32> {
        self.network_rates()
            .map(|(rx, tx)| (rx.saturating_add(tx) / 1024).min(u64::from(u32::MAX)) as u32)
    }
}

#[derive(Debug, Clone)]
pub struct SystemSnapshot {
    pub timestamp_ms: u64,
    pub summary: SystemSummary,
    pub processes: Vec<ProcessSample>,
    pub ports: Vec<ListeningPort>,
}

#[derive(Debug)]
pub enum CoreError {
    Win32(u32),
    NtStatus(i32),
    AccessDenied,
    NotFound,
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Win32(code) => write!(f, "Windows error {code}"),
            Self::NtStatus(status) => write!(f, "NTSTATUS 0x{:08X}", *status as u32),
            Self::AccessDenied => f.write_str("Access denied"),
            Self::NotFound => f.write_str("Process not found"),
        }
    }
}

impl std::error::Error for CoreError {}

fn win32_error(error: windows::core::Error) -> CoreError {
    let code = error.code().0 as u32 & 0xffff;
    match code {
        code if code == ERROR_ACCESS_DENIED.0 => CoreError::AccessDenied,
        code if code == ERROR_INVALID_PARAMETER.0 || code == ERROR_NOT_FOUND.0 => {
            CoreError::NotFound
        }
        code => CoreError::Win32(code),
    }
}

#[derive(Clone, Copy)]
struct ProcessCounters {
    create_time: i64,
    kernel_time: u64,
    user_time: u64,
    read_bytes: u64,
    write_bytes: u64,
}

fn retry_due(deadline: Option<&u64>, now: u64) -> bool {
    deadline.is_none_or(|until| *until <= now)
}

impl ProcessCounters {
    fn continuous_with(&self, previous: Option<&Self>) -> bool {
        previous.is_some_and(|prev| prev.create_time == self.create_time)
    }

    fn rates(
        &self,
        previous: Option<&Self>,
        elapsed_secs: f64,
        logical_cpus: u32,
    ) -> (f32, f32, f32, u64) {
        let Some(previous) = previous.filter(|p| p.create_time == self.create_time) else {
            return (0.0, 0.0, 0.0, 0);
        };
        if elapsed_secs <= 0.0 {
            return (0.0, 0.0, 0.0, 0);
        }
        let denom = elapsed_secs * 100_000.0 * logical_cpus as f64;
        let kernel_delta = self.kernel_time.saturating_sub(previous.kernel_time);
        let user_delta = self.user_time.saturating_sub(previous.user_time);
        let kernel_pct = (kernel_delta as f64 / denom).clamp(0.0, 100.0) as f32;
        let user_pct = (user_delta as f64 / denom).clamp(0.0, 100.0) as f32;
        let cpu_pct =
            ((kernel_delta.saturating_add(user_delta)) as f64 / denom).clamp(0.0, 100.0) as f32;
        let io_bytes = self.read_bytes.saturating_sub(previous.read_bytes) as u128
            + self.write_bytes.saturating_sub(previous.write_bytes) as u128;
        (
            cpu_pct,
            kernel_pct,
            user_pct,
            (io_bytes as f64 / elapsed_secs) as u64,
        )
    }
}

/// Stateful system telemetry collector that reuses its NT/IP Helper scratch buffers across ticks.
pub struct SystemCollector {
    buffer: Vec<u8>,
    port_buffer: Vec<u8>,
    previous: HashMap<u32, ProcessCounters>,
    current: HashMap<u32, ProcessCounters>,
    meta_cache: HashMap<(u32, i64), process::ProcessMeta>,
    desc_cache: HashMap<Arc<str>, Arc<str>>,
    sid_cache: HashMap<Vec<u8>, Arc<str>>,
    user_cache: HashSet<Arc<str>>,
    cmd_cache: HashMap<(u32, i64), Arc<str>>,
    retry_meta: HashMap<(u32, i64), u64>,
    retry_cmd: HashMap<(u32, i64), u64>,
    ver_cache: HashMap<Arc<str>, Arc<str>>,
    empty_str: Arc<str>,
    extra_cols_mask: u32,
    last_sample: Option<Instant>,
    logical_cpus: u32,
    cpu_name: String,
    cpu_mhz: u32,
    previous_cores: Vec<nt::CorePerfCounters>,
    cpu: Option<cpu::CpuCollector>,
    cpu_use_utility: bool,
    disk: Option<disk::DiskCollector>,
    gpu: Option<gpu::GpuCollector>,
    previous_net_adapters: HashMap<u64, net::NetworkCounters>,
    selected_net_adapter: Option<u64>,
    net_tracker: net::ProcessNetTracker,
    etw: Option<etw::EtwCollector>,
    telemetry_ready: bool,
    stop_flag: Arc<AtomicBool>,
}

impl SystemCollector {
    pub fn new() -> Result<Self, CoreError> {
        let mut collector = Self::new_fast()?;
        collector.init_telemetry();
        Ok(collector)
    }

    pub fn new_fast() -> Result<Self, CoreError> {
        // SAFETY: ALL_PROCESSOR_GROUPS requests the system-wide active processor count.
        let logical_cpus = unsafe {
            windows::Win32::System::Threading::GetActiveProcessorCount(
                windows::Win32::System::Threading::ALL_PROCESSOR_GROUPS,
            )
        }
        .max(1);
        let (cpu_name, cpu_mhz) = cpu::read_info();
        Ok(Self {
            buffer: vec![0; 64 * 1024],
            port_buffer: Vec::new(),
            previous: HashMap::new(),
            current: HashMap::new(),
            meta_cache: HashMap::new(),
            desc_cache: HashMap::new(),
            sid_cache: HashMap::new(),
            user_cache: HashSet::new(),
            cmd_cache: HashMap::new(),
            retry_meta: HashMap::new(),
            retry_cmd: HashMap::new(),
            ver_cache: HashMap::new(),
            empty_str: Arc::from(""),
            extra_cols_mask: 0,
            last_sample: None,
            logical_cpus,
            cpu_name,
            cpu_mhz,
            previous_cores: Vec::new(),
            cpu: None,
            cpu_use_utility: false,
            disk: None,
            gpu: None,
            previous_net_adapters: HashMap::new(),
            selected_net_adapter: None,
            net_tracker: net::ProcessNetTracker::default(),
            etw: None,
            telemetry_ready: false,
            stop_flag: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Requests cooperative shutdown only; no native call is force-cancelled.
    pub fn set_stop_flag(&mut self, flag: Arc<AtomicBool>) {
        self.stop_flag = flag;
    }

    fn checkpoint(&self) -> Result<(), CoreError> {
        Self::check_stop(&self.stop_flag)
    }

    fn check_stop(flag: &AtomicBool) -> Result<(), CoreError> {
        if flag.load(Ordering::Acquire) {
            return Err(CoreError::Win32(
                windows::Win32::Foundation::ERROR_CANCELLED.0,
            ));
        }
        Ok(())
    }

    pub fn init_telemetry(&mut self) {
        if self.telemetry_ready || self.checkpoint().is_err() {
            return;
        }
        let mut cpu = cpu::CpuCollector::new();
        cpu.set_use_utility(self.cpu_use_utility);
        self.cpu = Some(cpu);
        if self.checkpoint().is_err() {
            return;
        }
        self.disk = Some(disk::DiskCollector::new());
        if self.checkpoint().is_err() {
            return;
        }
        self.gpu = Some(gpu::GpuCollector::new());
        if self.checkpoint().is_err() {
            return;
        }
        self.etw = etw::EtwCollector::try_start();
        self.telemetry_ready = true;
    }

    pub fn set_net_adapter(&mut self, luid: Option<u64>) {
        self.selected_net_adapter = luid;
    }

    pub fn set_cpu_use_utility(&mut self, use_utility: bool) {
        self.cpu_use_utility = use_utility;
        if let Some(cpu) = &mut self.cpu {
            cpu.set_use_utility(use_utility);
        }
    }

    pub fn set_extra_cols_mask(&mut self, mask: u32) {
        let masked = mask & EXTRA_COL_ALL_MASK;
        if (masked & EXTRA_COL_COMMAND_LINE) == 0 {
            self.cmd_cache.clear();
            self.retry_cmd.clear();
        }
        if (masked & EXTRA_COL_FILE_VERSION) == 0 && !self.ver_cache.is_empty() {
            self.ver_cache.clear();
            self.ver_cache.shrink_to_fit();
        }
        self.extra_cols_mask = masked;
    }

    pub fn collect_fast_initial(&mut self) -> Result<SystemSnapshot, CoreError> {
        self.checkpoint()?;
        let length = nt::query_processes(&mut self.buffer)?;
        let sampled_at = Instant::now();
        // SAFETY: GetTickCount64 has no pointer arguments or preconditions.
        let timestamp_ms = unsafe { GetTickCount64() };
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: memory is initialized and dwLength matches its layout.
        unsafe { GlobalMemoryStatusEx(&mut memory) }.map_err(win32_error)?;
        let records = nt::parse_processes(&self.buffer[..length])?;
        nt::shrink_process_buffer(&mut self.buffer, length);

        let overview = memory::query_memory_overview();
        let mut summary = SystemSummary {
            memory_used_bytes: memory.ullTotalPhys.saturating_sub(memory.ullAvailPhys),
            memory_total_bytes: memory.ullTotalPhys,
            memory_committed_bytes: overview.commit_total_bytes,
            memory_commit_limit_bytes: overview.commit_limit_bytes,
            process_count: records.len() as u32,
            logical_cpus: self.logical_cpus,
            cpu_name: self.cpu_name.clone(),
            cpu_mhz: self.cpu_mhz,
            uptime_secs: timestamp_ms / 1000,
            telemetry_pending: true,
            ..Default::default()
        };
        self.current.clear();
        self.checkpoint()?;
        let mut window_info = process::collect_window_info();
        let mut processes = Vec::with_capacity(records.len());
        for (mut process, counters) in records {
            self.checkpoint()?;
            if process.pid > 4 {
                process.has_visible_window = window_info.visible_pids.contains(&process.pid);
                if let Some((title, hung)) = window_info.titles.remove(&process.pid) {
                    process.window_title = title;
                    process.is_hung = hung;
                }
                process.arch = "x64".to_owned();
                process.integrity = "中".to_owned();
            } else {
                process.semantic_tag =
                    semantic::extract_semantic_tag(&process.name, None, None).unwrap_or_default();
                process.user = "SYSTEM".into();
                process.arch = "x64".to_owned();
                process.integrity = "系统".to_owned();
            }
            process.category = classify_process_category(
                process.pid,
                &process.name,
                &process.exe_path,
                process.has_visible_window,
            );
            summary.thread_count = summary.thread_count.saturating_add(process.threads);
            summary.handle_count = summary.handle_count.saturating_add(process.handles);
            if process.pid == std::process::id() {
                summary.self_private_bytes = process.private_working_set;
            }
            self.current.insert(process.pid, counters);
            process.name.shrink_to_fit();
            process.window_title.shrink_to_fit();
            processes.push(process);
        }
        summary.memory_compressed_bytes = collect_memory_compressed_bytes(&processes);
        std::mem::swap(&mut self.previous, &mut self.current);
        self.last_sample = Some(sampled_at);
        Ok(SystemSnapshot {
            timestamp_ms,
            summary,
            processes,
            ports: Vec::new(),
        })
    }

    pub fn collect(&mut self) -> Result<SystemSnapshot, CoreError> {
        self.collect_with_options(true, None, ports::collect)
    }

    pub fn collect_with_ports(&mut self, include_ports: bool) -> Result<SystemSnapshot, CoreError> {
        self.collect_with_options(include_ports, None, ports::collect)
    }

    pub fn collect_with_ports_batched(
        &mut self,
        include_ports: bool,
        meta_batch_limit: Option<usize>,
    ) -> Result<SystemSnapshot, CoreError> {
        self.collect_with_options(include_ports, meta_batch_limit, ports::collect)
    }

    fn collect_with_options(
        &mut self,
        include_ports: bool,
        meta_batch_limit: Option<usize>,
        collect_ports: impl FnOnce(
            &mut Vec<u8>,
            &[ProcessSample],
        ) -> Result<Vec<ListeningPort>, CoreError>,
    ) -> Result<SystemSnapshot, CoreError> {
        self.init_telemetry();
        self.checkpoint()?;
        if !include_ports {
            self.port_buffer = Vec::new();
        }
        let length = nt::query_processes(&mut self.buffer)?;
        let sampled_at = Instant::now();
        // SAFETY: GetTickCount64 has no pointer arguments or preconditions.
        let timestamp_ms = unsafe { GetTickCount64() };
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: memory is initialized and dwLength matches its layout.
        unsafe { GlobalMemoryStatusEx(&mut memory) }.map_err(win32_error)?;
        let collect_ctx_switches = (self.extra_cols_mask & EXTRA_COL_CONTEXT_SWITCHES) != 0;
        let records =
            nt::parse_processes_with_options(&self.buffer[..length], collect_ctx_switches)?;
        nt::shrink_process_buffer(&mut self.buffer, length);
        let elapsed_secs = self
            .last_sample
            .map_or(0.0, |last| sampled_at.duration_since(last).as_secs_f64());
        self.checkpoint()?;
        let (raw_adapters, network_status) = collect_optional(true, net::collect_adapters);
        let AdapterFrame {
            net_adapters,
            next_net_adapters,
            net_pending_luids,
        } = sample_network(raw_adapters, &self.previous_net_adapters, elapsed_secs);
        let (net_rx_bytes_per_sec, net_tx_bytes_per_sec, net_adapter_name, net_link_speed_bps) =
            select_network_summary(&net_adapters, self.selected_net_adapter);
        self.checkpoint()?;
        let curr_cores = nt::query_core_counters(self.logical_cpus);
        let fallback_cpu = nt::compute_total_cpu(&self.previous_cores, &curr_cores);
        let per_core_cpu = fallback_cpu
            .map(|_| nt::compute_per_core_cpu(&self.previous_cores, &curr_cores))
            .unwrap_or_default();
        self.previous_cores = curr_cores;
        let (total_cpu_percent, live_cpu_mhz) =
            self.cpu.as_mut().map_or((fallback_cpu, self.cpu_mhz), |c| {
                c.sample(self.cpu_mhz, fallback_cpu)
            });
        let (disk_active_percent, disks) = self
            .disk
            .as_mut()
            .map_or((0.0, Vec::new()), |d| d.sample_disks());
        let disk_total_bytes_per_sec = disks.iter().fold(0_u64, |acc, d| {
            acc.saturating_add(d.read_bytes_per_sec.saturating_add(d.write_bytes_per_sec))
        });
        let need_dedicated = self.extra_cols_mask & EXTRA_COL_GPU_DEDICATED != 0;
        let need_shared = self.extra_cols_mask & EXTRA_COL_GPU_SHARED != 0;
        self.checkpoint()?;
        let gpu_sample = self.gpu.as_mut().map_or_else(Default::default, |g| {
            g.sample_with_pid_vram(need_dedicated, need_shared)
        });
        self.checkpoint()?;
        let etw_rates = self
            .etw
            .as_ref()
            .filter(|e| e.is_active())
            .map(|e| e.take_rates(elapsed_secs));
        let net_per_pid = if etw_rates.is_none() {
            Some(self.net_tracker.sample(elapsed_secs))
        } else {
            None
        };
        let overview = memory::query_memory_overview();
        let process_net_access_denied = net_per_pid.as_ref().is_some_and(|(_, denied)| *denied);
        let mut summary = SystemSummary {
            cpu_pending: total_cpu_percent.is_none(),
            total_cpu_percent: total_cpu_percent.unwrap_or_default(),
            network_status,
            net_pending_luids,
            process_net_access_denied,
            disk_active_available: !disks.is_empty() && disks.iter().all(|d| d.active_available),
            disk_throughput_available: !disks.is_empty()
                && disks.iter().all(|d| d.throughput_available),
            memory_used_bytes: memory.ullTotalPhys.saturating_sub(memory.ullAvailPhys),
            memory_total_bytes: memory.ullTotalPhys,
            memory_committed_bytes: overview.commit_total_bytes,
            memory_commit_limit_bytes: overview.commit_limit_bytes,
            disk_active_percent,
            disk_total_bytes_per_sec,
            disks,
            net_rx_bytes_per_sec,
            net_tx_bytes_per_sec,
            cpu_name: self.cpu_name.clone(),
            cpu_mhz: live_cpu_mhz,
            net_adapter_name,
            net_adapters,
            active_net_adapter_luid: self.selected_net_adapter,
            net_link_speed_bps,
            process_count: records.len() as u32,
            logical_cpus: self.logical_cpus,
            per_core_cpu,
            gpu_name: self
                .gpu
                .as_ref()
                .map(|g| g.name.clone())
                .unwrap_or_default(),
            gpu_vram_total_bytes: self.gpu.as_ref().map_or(0, |g| g.dedicated_vram_bytes),
            gpu_vram_used_bytes: gpu_sample.dedicated_vram_used_bytes,
            gpu_shared_vram_used_bytes: gpu_sample.shared_vram_used_bytes,
            gpu_utilization_percent: gpu_sample.utilization_percent,
            gpus: gpu_sample.adapters,
            gpu_process_engines: gpu_sample.process_engines,
            npus: gpu_sample.npus,
            uptime_secs: timestamp_ms / 1000,
            ..Default::default()
        };
        self.current.clear();
        Self::check_stop(&self.stop_flag)?;
        let mut window_info = process::collect_window_info();
        let mut meta_enriched = 0usize;
        let mut processes = Vec::with_capacity(records.len());
        for (mut process, counters) in records {
            Self::check_stop(&self.stop_flag)?;
            let (cpu, kernel_pct, user_pct, disk) = counters.rates(
                self.previous.get(&process.pid),
                elapsed_secs,
                self.logical_cpus,
            );
            // PID 0 accounts for idle time, not CPU usage.
            if process.pid == 0 {
                process.cpu_percent = 0.0;
                process.kernel_percent = 0.0;
                process.user_percent = 0.0;
            } else {
                process.cpu_percent = cpu;
                process.kernel_percent = kernel_pct;
                process.user_percent = user_pct;
            }
            let continuous = counters.continuous_with(self.previous.get(&process.pid));
            if continuous {
                let (_, etw_net) = etw_rates
                    .as_ref()
                    .and_then(|rates| rates.by_pid.get(&process.pid))
                    .copied()
                    .unwrap_or((0, 0));
                process.disk_bytes_per_sec = etw_rates
                    .as_ref()
                    .map_or(disk, |r| r.disk_rate(process.pid, disk));
                process.net_bps = if etw_rates.is_some() {
                    etw_net
                } else {
                    net_per_pid
                        .as_ref()
                        .and_then(|(m, _)| m.get(&process.pid).copied())
                        .unwrap_or(0)
                };
                process.gpu_percent = gpu_sample.per_pid.get(&process.pid).copied().unwrap_or(0.0);
                if need_dedicated || need_shared {
                    process.gpu_dedicated_bytes = gpu_sample
                        .per_pid_dedicated
                        .get(&process.pid)
                        .copied()
                        .unwrap_or(0);
                    process.gpu_shared_bytes = gpu_sample
                        .per_pid_shared
                        .get(&process.pid)
                        .copied()
                        .unwrap_or(0);
                }
            } else {
                summary.pid_rates_pending.push(ProcessKey::from(&process));
                process.net_bps = 0;
                process.disk_bytes_per_sec = 0;
                process.gpu_percent = 0.0;
                process.gpu_dedicated_bytes = 0;
                process.gpu_shared_bytes = 0;
            }

            if process.pid > 4 {
                let key = (process.pid, process.create_time);
                if !self.meta_cache.contains_key(&key)
                    && retry_due(self.retry_meta.get(&key), timestamp_ms)
                    && meta_batch_limit.is_none_or(|limit| meta_enriched < limit)
                {
                    let meta = process::query_process_meta(
                        process.pid,
                        Some(process.create_time),
                        &mut self.desc_cache,
                        &mut self.sid_cache,
                        &mut self.user_cache,
                    );
                    meta_enriched += 1;
                    if !meta.exe_path.is_empty() {
                        self.meta_cache.insert(key, meta);
                        self.retry_meta.remove(&key);
                    } else {
                        self.retry_meta
                            .insert(key, timestamp_ms.saturating_add(5_000));
                        process.user = meta.user;
                    }
                }
                if let Some(meta) = self.meta_cache.get(&key) {
                    process.exe_path = meta.exe_path.clone();
                    process.file_description = meta.file_description.clone();
                    process.subprocess_role = meta.subprocess_role.clone();
                    process.semantic_tag = meta.semantic_tag.clone();
                    process.user = meta.user.clone();
                    process.arch = meta.arch.clone();
                    process.integrity = meta.integrity.clone();
                    process.is_efficiency_mode =
                        process::query_efficiency_mode(process.pid, Some(process.create_time));
                } else {
                    process.arch = "x64".to_owned();
                    process.integrity = "中".to_owned();
                }
                if (self.extra_cols_mask & EXTRA_COL_COMMAND_LINE) != 0 {
                    if !self.cmd_cache.contains_key(&key)
                        && retry_due(self.retry_cmd.get(&key), timestamp_ms)
                    {
                        match process::query_process_command_line(process.pid, process.create_time)
                        {
                            Ok(command) => {
                                self.cmd_cache.insert(key, Arc::from(command));
                                self.retry_cmd.remove(&key);
                            }
                            Err(_) => {
                                self.retry_cmd
                                    .insert(key, timestamp_ms.saturating_add(5_000));
                            }
                        }
                    }
                    process.command_line =
                        Arc::clone(self.cmd_cache.get(&key).unwrap_or(&self.empty_str));
                } else {
                    process.command_line = Arc::clone(&self.empty_str);
                }
                if (self.extra_cols_mask & EXTRA_COL_FILE_VERSION) != 0
                    && !process.exe_path.is_empty()
                {
                    let ver = if let Some(cached) = self.ver_cache.get(&process.exe_path) {
                        Arc::clone(cached)
                    } else {
                        let v: Arc<str> =
                            Arc::from(process::query_file_version(&process.exe_path).as_str());
                        if self.ver_cache.len() < 1024 {
                            self.ver_cache
                                .insert(Arc::clone(&process.exe_path), Arc::clone(&v));
                        }
                        v
                    };
                    process.file_version = ver;
                } else {
                    process.file_version = Arc::clone(&self.empty_str);
                }
                if continuous {
                    process.has_visible_window = window_info.visible_pids.contains(&process.pid);
                    if let Some((title, hung)) = window_info.titles.remove(&process.pid) {
                        process.window_title = title;
                        process.is_hung = hung;
                    }
                }
            } else {
                process.semantic_tag =
                    semantic::extract_semantic_tag(&process.name, None, None).unwrap_or_default();
                process.user = "SYSTEM".into();
                process.arch = "x64".to_owned();
                process.integrity = "系统".to_owned();
            }
            process.category = classify_process_category(
                process.pid,
                &process.name,
                &process.exe_path,
                process.has_visible_window,
            );

            summary.thread_count = summary.thread_count.saturating_add(process.threads);
            summary.handle_count = summary.handle_count.saturating_add(process.handles);
            if process.pid == std::process::id() {
                summary.self_private_bytes = process.private_working_set;
            }
            self.current.insert(process.pid, counters);
            process.name.shrink_to_fit();
            process.window_title.shrink_to_fit();
            processes.push(process);
        }
        summary.memory_compressed_bytes = collect_memory_compressed_bytes(&processes);
        summary.gpu_process_engines.retain(|engine| {
            self.current
                .get(&engine.pid)
                .is_some_and(|curr| curr.continuous_with(self.previous.get(&engine.pid)))
        });
        let live = |&(pid, created): &(u32, i64), _: &mut u64| {
            self.current
                .get(&pid)
                .is_some_and(|p| p.create_time == created)
        };
        self.retry_meta.retain(live);
        self.retry_cmd.retain(live);
        self.meta_cache.retain(|&(pid, created), _| {
            self.current
                .get(&pid)
                .is_some_and(|p| p.create_time == created)
        });
        if !self.cmd_cache.is_empty() {
            self.cmd_cache.retain(|&(pid, created), _| {
                self.current
                    .get(&pid)
                    .is_some_and(|p| p.create_time == created)
            });
        }
        self.desc_cache
            .retain(|path, _| Arc::strong_count(path) > 1);
        if !self.ver_cache.is_empty() {
            self.ver_cache.retain(|path, _| Arc::strong_count(path) > 1);
        }
        self.sid_cache.retain(|_, user| Arc::strong_count(user) > 1);
        self.user_cache.retain(|user| Arc::strong_count(user) > 1);
        self.checkpoint()?;
        let (ports, status) = collect_optional(include_ports, || {
            collect_ports(&mut self.port_buffer, &processes)
        });
        summary.port_status = status;
        std::mem::swap(&mut self.previous, &mut self.current);
        self.last_sample = Some(sampled_at);
        self.previous_net_adapters = next_net_adapters;
        Ok(SystemSnapshot {
            timestamp_ms,
            summary,
            processes,
            ports,
        })
    }
}

fn collect_memory_compressed_bytes(processes: &[ProcessSample]) -> Option<u64> {
    let store_bytes = nt::query_memory_compression_store_bytes().ok();
    let process_bytes = memory::compressed_from_processes(processes);
    memory::choose_compressed_bytes(store_bytes, process_bytes)
}

struct AdapterFrame {
    net_adapters: Vec<NetworkAdapterSample>,
    next_net_adapters: HashMap<u64, net::NetworkCounters>,
    net_pending_luids: Vec<u64>,
}

fn sample_network(
    raw_adapters: Vec<net::CollectedAdapter>,
    previous: &HashMap<u64, net::NetworkCounters>,
    elapsed_secs: f64,
) -> AdapterFrame {
    let mut net_pending_luids = Vec::new();
    let mut next_net_adapters = HashMap::with_capacity(raw_adapters.len());
    let mut net_adapters = Vec::with_capacity(raw_adapters.len());
    for adapter in raw_adapters {
        let (rx_bytes_per_sec, tx_bytes_per_sec) = adapter
            .counters
            .comparable_rates(previous.get(&adapter.luid), elapsed_secs)
            .unwrap_or_else(|| {
                net_pending_luids.push(adapter.luid);
                (0, 0)
            });
        next_net_adapters.insert(adapter.luid, adapter.counters);
        net_adapters.push(NetworkAdapterSample {
            luid: adapter.luid,
            name: adapter.name,
            description: adapter.description,
            is_hardware: adapter.is_hardware,
            is_default_egress: adapter.is_default_egress,
            rx_bytes_per_sec,
            tx_bytes_per_sec,
            link_speed_bps: adapter.link_speed_bps,
        });
    }
    // Replacing (rather than extending) the baseline drops disappeared interfaces.
    AdapterFrame {
        net_adapters,
        next_net_adapters,
        net_pending_luids,
    }
}

fn select_network_summary(
    adapters: &[NetworkAdapterSample],
    selected_luid: Option<u64>,
) -> (u64, u64, String, u64) {
    if let Some(luid) = selected_luid {
        return match adapters.iter().find(|a| a.luid == luid) {
            Some(a) => (
                a.rx_bytes_per_sec,
                a.tx_bytes_per_sec,
                a.name.clone(),
                a.link_speed_bps,
            ),
            None => (0, 0, "所选网卡已断开".to_owned(), 0),
        };
    }
    let hw: Vec<&NetworkAdapterSample> = adapters.iter().filter(|a| a.is_hardware).collect();
    let active: Vec<&NetworkAdapterSample> = if hw.is_empty() {
        adapters.iter().collect()
    } else {
        hw
    };
    let mut rx = 0_u64;
    let mut tx = 0_u64;
    let mut max_link = 0_u64;
    for a in &active {
        rx = rx.saturating_add(a.rx_bytes_per_sec);
        tx = tx.saturating_add(a.tx_bytes_per_sec);
        max_link = max_link.max(a.link_speed_bps);
    }
    let label = match active.as_slice() {
        [] => String::new(),
        [only] => only.name.clone(),
        many => format!("全部网卡 ({})", many.len()),
    };
    (rx, tx, label, max_link)
}

pub fn list_listening_ports(processes: &[ProcessSample]) -> Result<Vec<ListeningPort>, CoreError> {
    ports::collect(&mut Vec::new(), processes)
}

#[inline(never)]
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[inline(never)]
pub fn decode_utf16_nul(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

#[inline(never)]
pub fn to_lowercase_unicode(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let mut utf16: Vec<u16> = s.encode_utf16().collect();
    if !utf16.is_empty() {
        // SAFETY: `utf16` is a valid mutable UTF-16 buffer; `CharLowerBuffW` mutates it in place.
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::CharLowerBuffW(&mut utf16);
        }
    }
    String::from_utf16_lossy(&utf16)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod telemetry_tests;
