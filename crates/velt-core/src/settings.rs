//! User preferences, missing-field defaults, and JSON persistence.

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegDeleteValueW,
};
use windows::core::{PCWSTR, w};

use crate::registry::{self, RegistryKey, decode_string, io_error};
use crate::{CoreError, HotkeyConfig, MemoryCleanTargets};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

pub const METRIC_CPU: u8 = 1 << 0;
pub const METRIC_MEM: u8 = 1 << 1;
pub const METRIC_NET: u8 = 1 << 2;
pub const METRIC_GPU: u8 = 1 << 3;
pub const METRIC_DISK: u8 = 1 << 4;
pub const METRIC_NPU: u8 = 1 << 5;
pub const METRIC_TEMP: u8 = 1 << 6;
pub const METRIC_ALL_MASK: u8 =
    METRIC_CPU | METRIC_MEM | METRIC_NET | METRIC_GPU | METRIC_DISK | METRIC_NPU | METRIC_TEMP;

/// Compact bitmask selecting which performance metrics are shown in a monitor surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorMetrics(pub u8);

impl MonitorMetrics {
    pub const DEFAULT_FLOATING: Self = Self(METRIC_CPU | METRIC_MEM | METRIC_NET | METRIC_GPU);
    pub const DEFAULT_TASKBAR: Self = Self(METRIC_CPU | METRIC_MEM | METRIC_NET);

    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & METRIC_ALL_MASK)
    }

    pub const fn bits(self) -> u8 {
        self.0 & METRIC_ALL_MASK
    }

    pub const fn has(self, bit: u8) -> bool {
        (self.0 & bit) != 0
    }

    pub fn toggle(&mut self, bit: u8) {
        self.0 = (self.0 ^ bit) & METRIC_ALL_MASK;
    }
}

pub const EXTRA_COL_RUNTIME: u32 = 1 << 0;
pub const EXTRA_COL_KERNEL_USER_CPU: u32 = 1 << 1;
pub const EXTRA_COL_CONTEXT_SWITCHES: u32 = 1 << 2;
pub const EXTRA_COL_HARD_FAULTS: u32 = 1 << 3;
pub const EXTRA_COL_PAGED_POOL: u32 = 1 << 4;
pub const EXTRA_COL_NON_PAGED_POOL: u32 = 1 << 5;
pub const EXTRA_COL_GPU_DEDICATED: u32 = 1 << 6;
pub const EXTRA_COL_GPU_SHARED: u32 = 1 << 7;
pub const EXTRA_COL_COMMAND_LINE: u32 = 1 << 8;
pub const EXTRA_COL_ARCH: u32 = 1 << 9;
pub const EXTRA_COL_ELEVATED: u32 = 1 << 10;
pub const EXTRA_COL_FILE_VERSION: u32 = 1 << 11;
pub const EXTRA_COL_POWER_USAGE: u32 = 1 << 12;
pub const EXTRA_COL_ALL_MASK: u32 = (1 << 13) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ByteUnit {
    #[default]
    Legacy,
    BinaryIec,
    DecimalSi,
}

impl ByteUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::BinaryIec => "iec",
            Self::DecimalSi => "si",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().trim_matches('"').to_ascii_lowercase().as_str() {
            "iec" | "binary" | "binary_iec" => Self::BinaryIec,
            "si" | "decimal" | "decimal_si" => Self::DecimalSi,
            _ => Self::Legacy,
        }
    }

    pub fn base(self) -> f64 {
        match self {
            Self::Legacy | Self::BinaryIec => 1024.0,
            Self::DecimalSi => 1000.0,
        }
    }

    pub fn size_units(self) -> [&'static str; 5] {
        match self {
            Self::Legacy => ["B", "KB", "MB", "GB", "TB"],
            Self::BinaryIec => ["B", "KiB", "MiB", "GiB", "TiB"],
            Self::DecimalSi => ["B", "kB", "MB", "GB", "TB"],
        }
    }

    pub fn rate_units(self) -> [&'static str; 4] {
        match self {
            Self::Legacy => ["B/s", "KB/s", "MB/s", "GB/s"],
            Self::BinaryIec => ["B/s", "KiB/s", "MiB/s", "GiB/s"],
            Self::DecimalSi => ["B/s", "kB/s", "MB/s", "GB/s"],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrayIconStyle {
    #[default]
    AppIcon = 0,
    Sparkline = 1,
    Bar = 2,
    Number = 3,
}

impl TrayIconStyle {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Sparkline,
            2 => Self::Bar,
            3 => Self::Number,
            _ => Self::AppIcon,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AppIcon => "app_icon",
            Self::Sparkline => "sparkline",
            Self::Bar => "bar",
            Self::Number => "number",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().trim_matches('"').to_ascii_lowercase().as_str() {
            "sparkline" => Self::Sparkline,
            "bar" | "1" => Self::Bar,
            "number" | "2" | "3" => Self::Number,
            _ => Self::AppIcon,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PillSurface {
    #[default]
    FollowTheme = 0,
    Frosted = 1,
}

impl PillSurface {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Frosted,
            _ => Self::FollowTheme,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FollowTheme => "follow_theme",
            Self::Frosted => "frosted",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().trim_matches('"').to_ascii_lowercase().as_str() {
            "frosted" | "1" => Self::Frosted,
            _ => Self::FollowTheme,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PillDoubleClickAction {
    #[default]
    OpenMain = 0,
    CleanMemory = 1,
    CycleStyle = 2,
}

impl PillDoubleClickAction {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::CleanMemory,
            2 => Self::CycleStyle,
            _ => Self::OpenMain,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenMain => "open_main",
            Self::CleanMemory => "clean_memory",
            Self::CycleStyle => "cycle_style",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().trim_matches('"').to_ascii_lowercase().as_str() {
            "clean_memory" | "clean" | "1" => Self::CleanMemory,
            "cycle_style" | "style" | "2" => Self::CycleStyle,
            _ => Self::OpenMain,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloseBehavior {
    #[default]
    Ask,
    MinimizeToTray,
    Exit,
}

impl CloseBehavior {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::MinimizeToTray => "minimize_to_tray",
            Self::Exit => "exit",
        }
    }

    pub fn from_token(token: &str) -> Option<Self> {
        match token.trim().trim_matches('"') {
            "ask" => Some(Self::Ask),
            "minimize_to_tray" => Some(Self::MinimizeToTray),
            "exit" => Some(Self::Exit),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VeltSettings {
    pub auto_clean_mem_threshold: Option<u8>,
    pub auto_clean_interval_mins: Option<u16>,
    pub mem_clean_targets: MemoryCleanTargets,
    pub floating_pill_enabled: bool,
    pub floating_pill_metrics: MonitorMetrics,
    pub floating_pill_locked: bool,
    pub floating_pill_pos: Option<(i32, i32)>,
    pub floating_pill_style: u8,
    pub floating_pill_surface: PillSurface,
    pub floating_pill_opacity: u8,
    pub floating_pill_show_bars: bool,
    pub floating_pill_dblclick: PillDoubleClickAction,
    pub floating_pill_snap_edge: bool,
    pub floating_pill_auto_hide_fullscreen: bool,
    pub pill_click_through: bool,
    pub launch_at_startup: bool,
    /// One automatic takeover prompt is attempted per install.
    pub taskmgr_takeover_prompted: bool,
    pub close_behavior: CloseBehavior,
    pub esc_closes_window: bool,
    pub toggle_window_hotkey: Option<HotkeyConfig>,
    pub toggle_pill_hotkey: Option<HotkeyConfig>,
    pub memory_clean_hotkey: Option<HotkeyConfig>,
    pub hunter_hotkey: Option<HotkeyConfig>,
    pub always_on_top: bool,
    /// Only a normal interactive cold start may request the Windows elevation prompt.
    pub default_tab: u8,
    /// 0 = English, 1 = Chinese.
    pub language: u8,
    pub tray_icon_style: TrayIconStyle,
    pub font_scale_pct: u8,
    pub sample_interval_ms: u64,
    pub cpu_alert_threshold: u8,
    pub mem_alert_threshold: u8,
    pub fullscreen_throttle_sampling: bool,
    pub fullscreen_silence_alerts: bool,
    pub selected_net_adapter_luid: Option<u64>,
    pub cpu_use_utility: bool,
    pub leak_detection_enabled: bool,
    pub leak_ignored_processes: Vec<String>,
    pub hover_pause_sort: bool,
    pub proc_col_status: bool,
    pub proc_col_gpu: bool,
    pub proc_col_disk: bool,
    pub proc_col_net: bool,
    pub proc_col_threads: bool,
    pub proc_extra_cols: u32,
    pub trim_on_tray_hide: bool,
    pub hardware_acceleration: bool,
}

impl Default for VeltSettings {
    fn default() -> Self {
        Self {
            auto_clean_mem_threshold: None,
            auto_clean_interval_mins: None,
            mem_clean_targets: MemoryCleanTargets::gentle(),
            floating_pill_enabled: false,
            floating_pill_metrics: MonitorMetrics::DEFAULT_FLOATING,
            floating_pill_locked: false,
            floating_pill_pos: None,
            floating_pill_style: 0,
            floating_pill_surface: PillSurface::FollowTheme,
            floating_pill_opacity: 100,
            floating_pill_show_bars: true,
            floating_pill_dblclick: PillDoubleClickAction::OpenMain,
            floating_pill_snap_edge: true,
            floating_pill_auto_hide_fullscreen: true,
            pill_click_through: false,
            launch_at_startup: false,
            taskmgr_takeover_prompted: false,
            close_behavior: CloseBehavior::Ask,
            esc_closes_window: true,
            toggle_window_hotkey: None,
            toggle_pill_hotkey: None,
            memory_clean_hotkey: None,
            hunter_hotkey: None,
            always_on_top: false,
            default_tab: 0,
            language: 0,
            tray_icon_style: TrayIconStyle::Sparkline,
            font_scale_pct: 100,
            sample_interval_ms: 1000,
            cpu_alert_threshold: 85,
            mem_alert_threshold: 85,
            fullscreen_throttle_sampling: true,
            fullscreen_silence_alerts: true,
            selected_net_adapter_luid: None,
            cpu_use_utility: false,
            leak_detection_enabled: true,
            leak_ignored_processes: Vec::new(),
            hover_pause_sort: true,
            proc_col_status: true,
            proc_col_gpu: true,
            proc_col_disk: true,
            proc_col_net: true,
            proc_col_threads: false,
            proc_extra_cols: 0,
            trim_on_tray_hide: true,
            hardware_acceleration: true,
        }
    }
}

impl VeltSettings {
    pub fn reset_proc_columns(&mut self) {
        let defaults = Self::default();
        self.proc_col_status = defaults.proc_col_status;
        self.proc_col_gpu = defaults.proc_col_gpu;
        self.proc_col_disk = defaults.proc_col_disk;
        self.proc_col_net = defaults.proc_col_net;
        self.proc_col_threads = defaults.proc_col_threads;
        self.proc_extra_cols = defaults.proc_extra_cols;
    }
}

pub(crate) fn migrate_legacy_data_dir(velt_dir: &std::path::Path, legacy_dir: &std::path::Path) {
    if velt_dir.exists() || !legacy_dir.is_dir() {
        return;
    }
    if std::fs::rename(legacy_dir, velt_dir).is_ok() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(legacy_dir) else {
        return;
    };
    let files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    if files.is_empty() {
        return;
    }
    if std::fs::create_dir_all(velt_dir).is_err() {
        return;
    }
    let mut copied_any = false;
    for src in files {
        if let Some(name) = src.file_name()
            && std::fs::copy(&src, velt_dir.join(name)).is_ok()
        {
            copied_any = true;
        }
    }
    if !copied_any {
        let _ = std::fs::remove_dir(velt_dir);
    }
}

pub fn app_data_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("APPDATA")?;
    let velt_dir = PathBuf::from(&dir).join("Velt");
    let legacy_dir = PathBuf::from(&dir).join("Pulse");
    migrate_legacy_data_dir(&velt_dir, &legacy_dir);
    Some(velt_dir)
}

pub fn settings_file_path() -> Option<PathBuf> {
    app_data_dir().map(|dir| dir.join("settings.json"))
}

fn startup_command_matches(command: &str, exe: &std::path::Path) -> bool {
    let path = exe.to_string_lossy();
    let command = command.trim();
    if command.eq_ignore_ascii_case(path.as_ref()) {
        return true;
    }
    let Some(rest) = command.strip_prefix('"') else {
        return false;
    };
    let Some(after_path) = rest
        .get(..path.len())
        .filter(|p| p.eq_ignore_ascii_case(path.as_ref()))
        .and_then(|_| rest.get(path.len()..))
        .and_then(|s| s.strip_prefix('"'))
    else {
        return false;
    };
    after_path.is_empty()
        || after_path.eq_ignore_ascii_case(" --minimized")
        || after_path.eq_ignore_ascii_case(" --no-elevate")
        || after_path.eq_ignore_ascii_case(" --no-elevate --minimized")
}

fn startup_command_is_current(command: &str, exe: &std::path::Path) -> bool {
    let path = exe.to_string_lossy();
    let command = command.trim();
    let Some(rest) = command.strip_prefix('"') else {
        return false;
    };
    rest.get(..path.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(path.as_ref()))
        && rest
            .get(path.len()..)
            .is_some_and(|s| s.eq_ignore_ascii_case("\" --no-elevate"))
}

fn needs_run_at_startup_sync(value_name: &str, command: &str, exe: &std::path::Path) -> bool {
    startup_command_matches(command, exe)
        && (value_name != "Velt" || !startup_command_is_current(command, exe))
}

/// Migrates legacy `Run` autostart entries for this executable so logon starts minimized.
pub fn sync_run_at_startup_if_needed() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Ok(Some(key)) = RegistryKey::open(HKEY_CURRENT_USER, RUN_KEY, KEY_QUERY_VALUE) else {
        return;
    };
    for value_name in ["Velt", "Pulse"] {
        if let Ok(Some((REG_SZ, data))) = key.value(value_name)
            && needs_run_at_startup_sync(value_name, &decode_string(&data), &exe)
        {
            let _ = set_run_at_startup(true);
            return;
        }
    }
}

fn unmarked_login_command(command: &str, exe: &std::path::Path) -> bool {
    let command = command.trim();
    let path = command
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(command);
    path.eq_ignore_ascii_case(&exe.to_string_lossy())
}

/// Old unmarked login commands are indistinguishable from a manual launch.
/// Fail closed until the normal startup migration has stamped the Run entry.
pub fn has_unmarked_login_command() -> Result<bool, CoreError> {
    let exe = std::env::current_exe().map_err(io_error)?;
    let Some(key) = RegistryKey::open(HKEY_CURRENT_USER, RUN_KEY, KEY_QUERY_VALUE)? else {
        return Ok(false);
    };
    for value_name in ["Velt", "Pulse"] {
        if let Some((REG_SZ, data)) = key.value(value_name)? {
            let command = decode_string(&data);
            if unmarked_login_command(&command, &exe) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Missing entries are off; registry and executable-path failures remain errors.
pub fn is_run_at_startup() -> Result<bool, CoreError> {
    let exe = std::env::current_exe().map_err(io_error)?;
    let Some(key) = RegistryKey::open(HKEY_CURRENT_USER, RUN_KEY, KEY_QUERY_VALUE)? else {
        return Ok(false);
    };
    for value_name in ["Velt", "Pulse"] {
        if let Some((REG_SZ, data)) = key.value(value_name)?
            && startup_command_matches(&decode_string(&data), &exe)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn set_run_at_startup(enable: bool) -> Result<(), CoreError> {
    let exe = std::env::current_exe().map_err(io_error)?;
    if enable {
        let data: Vec<u8> = [b'"' as u16]
            .into_iter()
            .chain(exe.as_os_str().encode_wide())
            .chain("\" --no-elevate".encode_utf16())
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let key = RegistryKey::create(HKEY_CURRENT_USER, RUN_KEY)?;
        if let Some((kind, value)) = key.value("Velt")?
            && (kind != REG_SZ || !startup_command_matches(&decode_string(&value), &exe))
        {
            return Err(CoreError::Win32(
                windows::Win32::Foundation::ERROR_ALREADY_EXISTS.0,
            ));
        }
        remove_owned_startup_value(&key, "Pulse", &exe)?;
        return key.set_value("Velt", REG_SZ, &data);
    }
    let Some(key) = RegistryKey::open(HKEY_CURRENT_USER, RUN_KEY, KEY_QUERY_VALUE | KEY_SET_VALUE)?
    else {
        return Ok(());
    };
    remove_owned_startup_value(&key, "Pulse", &exe)?;
    remove_owned_startup_value(&key, "Velt", &exe)
}

fn remove_owned_startup_value(
    key: &RegistryKey,
    name: &str,
    exe: &std::path::Path,
) -> Result<(), CoreError> {
    let Some((kind, value)) = key.value(name)? else {
        return Ok(());
    };
    if kind != REG_SZ || !startup_command_matches(&decode_string(&value), exe) {
        return Ok(());
    }
    let name = crate::to_wide_null(name);
    // SAFETY: The same queried key has set-value access; name is NUL-terminated and live.
    let status = unsafe { RegDeleteValueW(key.0, PCWSTR(name.as_ptr())) };
    if registry::is_missing(status) {
        Ok(())
    } else {
        status.ok().map_err(|_| registry::error(status))
    }
}

pub fn serialize_settings_json(s: &VeltSettings) -> String {
    serialize_settings(s)
}

pub fn parse_settings_json(content: &str) -> Option<VeltSettings> {
    let trimmed = content.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    Some(parse_settings(trimmed))
}

pub(crate) fn serialize_settings(s: &VeltSettings) -> String {
    use std::fmt::Write as _;
    enum Val<'a> {
        Bool(bool),
        U64(u64),
        OptU64(Option<u64>),
        OptI32(Option<i32>),
        Str(&'a str),
    }
    let t = s.mem_clean_targets;
    let fields: [(&str, Val<'_>); 51] = [
        (
            "auto_clean_mem_threshold",
            Val::OptU64(s.auto_clean_mem_threshold.map(u64::from)),
        ),
        (
            "auto_clean_interval_mins",
            Val::OptU64(s.auto_clean_interval_mins.map(u64::from)),
        ),
        ("mem_target_working_sets", Val::Bool(t.working_sets)),
        ("mem_target_low_standby", Val::Bool(t.low_priority_standby)),
        ("mem_target_full_standby", Val::Bool(t.standby_list)),
        ("mem_target_combine", Val::Bool(t.combine_pages)),
        ("mem_target_file_cache", Val::Bool(t.system_file_cache)),
        ("mem_target_modified", Val::Bool(t.modified_page_list)),
        ("floating_pill_enabled", Val::Bool(s.floating_pill_enabled)),
        (
            "floating_pill_metrics",
            Val::U64(s.floating_pill_metrics.bits() as u64),
        ),
        ("floating_pill_locked", Val::Bool(s.floating_pill_locked)),
        (
            "floating_pill_x",
            Val::OptI32(s.floating_pill_pos.map(|(x, _)| x)),
        ),
        (
            "floating_pill_y",
            Val::OptI32(s.floating_pill_pos.map(|(_, y)| y)),
        ),
        (
            "floating_pill_style",
            Val::U64(s.floating_pill_style as u64),
        ),
        (
            "floating_pill_surface",
            Val::Str(s.floating_pill_surface.as_str()),
        ),
        (
            "floating_pill_opacity",
            Val::U64(s.floating_pill_opacity as u64),
        ),
        (
            "floating_pill_show_bars",
            Val::Bool(s.floating_pill_show_bars),
        ),
        (
            "floating_pill_dblclick",
            Val::Str(s.floating_pill_dblclick.as_str()),
        ),
        (
            "floating_pill_snap_edge",
            Val::Bool(s.floating_pill_snap_edge),
        ),
        (
            "floating_pill_auto_hide_fullscreen",
            Val::Bool(s.floating_pill_auto_hide_fullscreen),
        ),
        ("pill_click_through", Val::Bool(s.pill_click_through)),
        ("launch_at_startup", Val::Bool(s.launch_at_startup)),
        (
            "taskmgr_takeover_prompted",
            Val::Bool(s.taskmgr_takeover_prompted),
        ),
        ("close_behavior", Val::Str(s.close_behavior.as_str())),
        ("esc_closes_window", Val::Bool(s.esc_closes_window)),
        (
            "toggle_window_hotkey",
            Val::OptU64(s.toggle_window_hotkey.map(|h| u64::from(h.encode()))),
        ),
        (
            "toggle_pill_hotkey",
            Val::OptU64(s.toggle_pill_hotkey.map(|h| u64::from(h.encode()))),
        ),
        (
            "memory_clean_hotkey",
            Val::OptU64(s.memory_clean_hotkey.map(|h| u64::from(h.encode()))),
        ),
        (
            "hunter_hotkey",
            Val::OptU64(s.hunter_hotkey.map(|h| u64::from(h.encode()))),
        ),
        ("always_on_top", Val::Bool(s.always_on_top)),
        ("default_tab", Val::U64(s.default_tab as u64)),
        ("language", Val::U64(s.language as u64)),
        ("tray_icon_style", Val::Str(s.tray_icon_style.as_str())),
        ("font_scale_pct", Val::U64(s.font_scale_pct as u64)),
        ("sample_interval_ms", Val::U64(s.sample_interval_ms)),
        (
            "cpu_alert_threshold",
            Val::U64(s.cpu_alert_threshold as u64),
        ),
        (
            "mem_alert_threshold",
            Val::U64(s.mem_alert_threshold as u64),
        ),
        (
            "fullscreen_throttle_sampling",
            Val::Bool(s.fullscreen_throttle_sampling),
        ),
        (
            "fullscreen_silence_alerts",
            Val::Bool(s.fullscreen_silence_alerts),
        ),
        (
            "selected_net_adapter_luid",
            Val::OptU64(s.selected_net_adapter_luid),
        ),
        ("cpu_use_utility", Val::Bool(s.cpu_use_utility)),
        (
            "leak_detection_enabled",
            Val::Bool(s.leak_detection_enabled),
        ),
        ("hover_pause_sort", Val::Bool(s.hover_pause_sort)),
        ("proc_col_status", Val::Bool(s.proc_col_status)),
        ("proc_col_gpu", Val::Bool(s.proc_col_gpu)),
        ("proc_col_disk", Val::Bool(s.proc_col_disk)),
        ("proc_col_net", Val::Bool(s.proc_col_net)),
        ("proc_col_threads", Val::Bool(s.proc_col_threads)),
        (
            "proc_extra_cols",
            Val::U64((s.proc_extra_cols & EXTRA_COL_ALL_MASK) as u64),
        ),
        ("trim_on_tray_hide", Val::Bool(s.trim_on_tray_hide)),
        ("hardware_acceleration", Val::Bool(s.hardware_acceleration)),
    ];
    let mut out = String::with_capacity(1536);
    out.push_str("{\n");
    for (k, v) in fields {
        out.push_str("  \"");
        out.push_str(k);
        out.push_str("\": ");
        match v {
            Val::Bool(b) => out.push_str(if b { "true" } else { "false" }),
            Val::U64(n) => {
                let _ = write!(out, "{n}");
            }
            Val::OptU64(Some(n)) => {
                let _ = write!(out, "{n}");
            }
            Val::OptI32(Some(n)) => {
                let _ = write!(out, "{n}");
            }
            Val::OptU64(None) | Val::OptI32(None) => out.push_str("null"),
            Val::Str(sv) => {
                write_json_escaped_str(&mut out, sv);
            }
        }
        out.push_str(",\n");
    }
    out.push_str("  \"leak_ignored_processes\": ");
    out.push_str(&serialize_string_array(&s.leak_ignored_processes));
    out.push_str("\n}\n");
    out
}

fn write_json_escaped_str(out: &mut String, value: &str) {
    use std::fmt::Write as _;
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn serialize_string_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        write_json_escaped_str(&mut out, item);
    }
    out.push(']');
    out
}

fn find_json_value_start<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let key_bytes = key.as_bytes();
    let bytes = content.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            let key_start = i + 1;
            let key_end = key_start + key_bytes.len();
            if key_end < bytes.len()
                && &bytes[key_start..key_end] == key_bytes
                && bytes[key_end] == b'"'
            {
                let mut j = key_end + 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b':' {
                    return Some(content[j + 1..].trim_start());
                }
            }
            in_str = true;
        }
        i += 1;
    }
    None
}

fn parse_string_array(content: &str, key: &str) -> Option<Vec<String>> {
    let rest = find_json_value_start(content, key)?;
    if !rest.starts_with('[') {
        return None;
    }
    let mut out = Vec::new();
    let mut in_str = false;
    let mut escaped = false;
    let mut cur = String::new();
    for ch in rest[1..].chars() {
        if in_str {
            if escaped {
                let mapped = match ch {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    other => other,
                };
                cur.push(mapped);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
                let trimmed = cur.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_owned());
                }
                cur.clear();
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_str = true;
        } else if ch == ']' {
            return Some(out);
        }
    }
    None
}

fn extract_token<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let rest = find_json_value_start(content, key)?;
    let end = rest.find([',', '}', '\n', '\r']).unwrap_or(rest.len());
    Some(rest[..end].trim())
}

fn extract_bool(content: &str, key: &str, default: bool) -> bool {
    extract_token(content, key).map_or(default, |v| v == "true")
}

fn extract_u64(content: &str, key: &str) -> Option<u64> {
    extract_token(content, key)?.parse::<u64>().ok()
}

pub(crate) fn parse_settings(content: &str) -> VeltSettings {
    let mut s = VeltSettings::default();
    let bool_fields: [(&str, &mut bool); 28] = [
        (
            "mem_target_working_sets",
            &mut s.mem_clean_targets.working_sets,
        ),
        (
            "mem_target_low_standby",
            &mut s.mem_clean_targets.low_priority_standby,
        ),
        (
            "mem_target_full_standby",
            &mut s.mem_clean_targets.standby_list,
        ),
        ("mem_target_combine", &mut s.mem_clean_targets.combine_pages),
        (
            "mem_target_file_cache",
            &mut s.mem_clean_targets.system_file_cache,
        ),
        (
            "mem_target_modified",
            &mut s.mem_clean_targets.modified_page_list,
        ),
        ("floating_pill_enabled", &mut s.floating_pill_enabled),
        ("floating_pill_locked", &mut s.floating_pill_locked),
        ("floating_pill_show_bars", &mut s.floating_pill_show_bars),
        ("floating_pill_snap_edge", &mut s.floating_pill_snap_edge),
        (
            "floating_pill_auto_hide_fullscreen",
            &mut s.floating_pill_auto_hide_fullscreen,
        ),
        ("pill_click_through", &mut s.pill_click_through),
        ("launch_at_startup", &mut s.launch_at_startup),
        (
            "taskmgr_takeover_prompted",
            &mut s.taskmgr_takeover_prompted,
        ),
        ("esc_closes_window", &mut s.esc_closes_window),
        ("always_on_top", &mut s.always_on_top),
        ("cpu_use_utility", &mut s.cpu_use_utility),
        ("leak_detection_enabled", &mut s.leak_detection_enabled),
        (
            "fullscreen_throttle_sampling",
            &mut s.fullscreen_throttle_sampling,
        ),
        (
            "fullscreen_silence_alerts",
            &mut s.fullscreen_silence_alerts,
        ),
        ("hover_pause_sort", &mut s.hover_pause_sort),
        ("proc_col_status", &mut s.proc_col_status),
        ("proc_col_gpu", &mut s.proc_col_gpu),
        ("proc_col_disk", &mut s.proc_col_disk),
        ("proc_col_net", &mut s.proc_col_net),
        ("proc_col_threads", &mut s.proc_col_threads),
        ("trim_on_tray_hide", &mut s.trim_on_tray_hide),
        ("hardware_acceleration", &mut s.hardware_acceleration),
    ];
    for (k, slot) in bool_fields {
        *slot = extract_bool(content, k, *slot);
    }
    let bounded_u8: [(&str, &mut u8, u8); 3] = [
        ("floating_pill_style", &mut s.floating_pill_style, 3),
        ("default_tab", &mut s.default_tab, 7),
        ("language", &mut s.language, 1),
    ];
    for (k, slot, max) in bounded_u8 {
        if let Some(v) = extract_u64(content, k).and_then(|v| u8::try_from(v).ok())
            && v <= max
        {
            *slot = v;
        }
    }
    if let Some(v) = extract_token(content, "floating_pill_surface") {
        s.floating_pill_surface = PillSurface::parse(v);
    }
    if let Some(v) = extract_token(content, "floating_pill_dblclick") {
        s.floating_pill_dblclick = PillDoubleClickAction::parse(v);
    }
    s.auto_clean_mem_threshold = extract_u64(content, "auto_clean_mem_threshold")
        .and_then(|v| u8::try_from(v).ok())
        .filter(|&v| matches!(v, 75 | 80 | 85 | 90));
    s.auto_clean_interval_mins = extract_u64(content, "auto_clean_interval_mins")
        .and_then(|v| u16::try_from(v).ok())
        .filter(|&v| matches!(v, 15 | 30 | 60));
    let x = extract_token(content, "floating_pill_x").and_then(|v| v.parse::<i32>().ok());
    let y = extract_token(content, "floating_pill_y").and_then(|v| v.parse::<i32>().ok());
    s.floating_pill_pos = x.zip(y);
    if let Some(v) = extract_u64(content, "floating_pill_opacity")
        .and_then(|v| u8::try_from(v).ok())
        .filter(|&v| (40..=100).contains(&v))
    {
        s.floating_pill_opacity = v;
    }
    s.floating_pill_metrics = extract_u64(content, "floating_pill_metrics")
        .and_then(|v| u8::try_from(v).ok())
        .map(MonitorMetrics::from_bits)
        .unwrap_or_else(|| {
            let mut bits = 0u8;
            for (k, bit) in [
                ("floating_pill_show_cpu", METRIC_CPU),
                ("floating_pill_show_mem", METRIC_MEM),
                ("floating_pill_show_net", METRIC_NET),
                ("floating_pill_show_gpu", METRIC_GPU),
            ] {
                if extract_bool(content, k, true) {
                    bits |= bit;
                }
            }
            MonitorMetrics::from_bits(bits)
        });
    s.toggle_window_hotkey = extract_u64(content, "toggle_window_hotkey")
        .and_then(|v| u32::try_from(v).ok())
        .and_then(HotkeyConfig::decode);
    s.toggle_pill_hotkey = extract_u64(content, "toggle_pill_hotkey")
        .and_then(|v| u32::try_from(v).ok())
        .and_then(HotkeyConfig::decode);
    s.memory_clean_hotkey = extract_u64(content, "memory_clean_hotkey")
        .and_then(|v| u32::try_from(v).ok())
        .and_then(HotkeyConfig::decode);
    s.hunter_hotkey = extract_u64(content, "hunter_hotkey")
        .and_then(|v| u32::try_from(v).ok())
        .and_then(HotkeyConfig::decode);
    if let Some(v) = extract_u64(content, "cpu_alert_threshold")
        .and_then(|v| u8::try_from(v).ok())
        .filter(|&v| matches!(v, 70 | 85 | 95))
    {
        s.cpu_alert_threshold = v;
    }
    if let Some(v) = extract_u64(content, "mem_alert_threshold")
        .and_then(|v| u8::try_from(v).ok())
        .filter(|&v| matches!(v, 75 | 85 | 90))
    {
        s.mem_alert_threshold = v;
    }
    if let Some(v) = extract_token(content, "close_behavior").and_then(CloseBehavior::from_token) {
        s.close_behavior = v;
    }
    if let Some(v) = extract_token(content, "tray_icon_style") {
        s.tray_icon_style = TrayIconStyle::parse(v);
    }
    if let Some(v) = extract_u64(content, "font_scale_pct")
        .and_then(|v| u8::try_from(v).ok())
        .filter(|&v| matches!(v, 95 | 100 | 110))
    {
        s.font_scale_pct = v;
    }
    if let Some(v) =
        extract_u64(content, "sample_interval_ms").filter(|&v| matches!(v, 500 | 1000 | 2000))
    {
        s.sample_interval_ms = v;
    }
    s.selected_net_adapter_luid = extract_u64(content, "selected_net_adapter_luid");
    if let Some(v) = parse_string_array(content, "leak_ignored_processes") {
        s.leak_ignored_processes = v;
    }
    if let Some(v) = extract_u64(content, "proc_extra_cols").and_then(|v| u32::try_from(v).ok()) {
        s.proc_extra_cols = v & EXTRA_COL_ALL_MASK;
    }
    s
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsLoadOutcome {
    Loaded(VeltSettings),
    Missing(VeltSettings),
    LoadError(VeltSettings),
}

impl SettingsLoadOutcome {
    pub fn into_settings(self) -> VeltSettings {
        match self {
            Self::Loaded(s) | Self::Missing(s) | Self::LoadError(s) => s,
        }
    }

    pub const fn is_error(&self) -> bool {
        matches!(self, Self::LoadError(_))
    }
}

/// Loads settings and distinguishes a missing file from a read or parse error.
pub fn load_settings_checked_from(path: &std::path::Path) -> SettingsLoadOutcome {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return SettingsLoadOutcome::Missing(VeltSettings::default());
        }
        Err(_) => return SettingsLoadOutcome::LoadError(VeltSettings::default()),
    };
    let trimmed = content.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return SettingsLoadOutcome::LoadError(VeltSettings::default());
    }
    SettingsLoadOutcome::Loaded(parse_settings(trimmed))
}

/// Loads settings without resolving or migrating the user's data directory.
pub fn load_settings_from(path: &std::path::Path) -> VeltSettings {
    load_settings_checked_from(path).into_settings()
}

pub fn save_settings_to(path: &std::path::Path, settings: &VeltSettings) -> Result<(), CoreError> {
    crate::atomic_write_file(path, serialize_settings(settings).as_bytes())
        .map_err(|e| CoreError::Win32(e.raw_os_error().unwrap_or(5) as u32))
}

pub fn load_settings() -> VeltSettings {
    let Some(path) = settings_file_path() else {
        return VeltSettings::default();
    };
    load_settings_from(&path)
}

pub fn save_settings(settings: &VeltSettings) -> Result<(), CoreError> {
    let path = settings_file_path().ok_or(CoreError::NotFound)?;
    save_settings_to(&path, settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_enable_passive_visibility_without_automatic_system_changes() {
        let s = VeltSettings::default();
        assert!(s.proc_col_status && s.proc_col_gpu && s.proc_col_disk && s.proc_col_net);
        assert_eq!(s.tray_icon_style, TrayIconStyle::Sparkline);
        assert!(s.hover_pause_sort && s.leak_detection_enabled);
        assert!(s.hardware_acceleration && s.trim_on_tray_hide);
        assert_eq!(s.floating_pill_metrics, MonitorMetrics::DEFAULT_FLOATING);
        assert!(s.floating_pill_show_bars);
        assert!(s.floating_pill_snap_edge && s.floating_pill_auto_hide_fullscreen);
        assert!(!s.launch_at_startup);
        assert!(!s.floating_pill_enabled && !s.always_on_top);
        assert!(!s.floating_pill_locked && !s.pill_click_through);
        assert!(!s.cpu_use_utility && !s.proc_col_threads);
        assert_eq!(s.proc_extra_cols, 0);
        assert_eq!(s.auto_clean_mem_threshold, None);
        assert_eq!(s.auto_clean_interval_mins, None);
        assert_eq!(s.mem_clean_targets, MemoryCleanTargets::gentle());
        assert_eq!(s.sample_interval_ms, 1000);
        assert_eq!(s.close_behavior, CloseBehavior::Ask);
    }

    #[test]
    fn missing_display_preferences_use_defaults_but_saved_choices_win() {
        let defaults = VeltSettings::default();
        assert_eq!(parse_settings("{}"), defaults);
        let legacy = parse_settings(r#"{"theme_dark": true}"#);
        assert!(legacy.proc_col_gpu && legacy.proc_col_net);
        assert_eq!(legacy.tray_icon_style, defaults.tray_icon_style);

        for raw in [
            r#"{"proc_col_gpu": false, "proc_col_net": false, "tray_icon_style": "app_icon"}"#,
            r#"{"proc_col_gpu": false, "proc_col_net": false, "tray_icon_style": 0}"#,
        ] {
            let saved = parse_settings(raw);
            assert!(!saved.proc_col_gpu && !saved.proc_col_net);
            assert_eq!(saved.tray_icon_style, TrayIconStyle::AppIcon);
            assert_eq!(parse_settings(&serialize_settings(&saved)), saved);
        }
        let partial = parse_settings(r#"{"proc_col_gpu": false}"#);
        assert!(!partial.proc_col_gpu && partial.proc_col_net);
    }

    #[test]
    fn hotkey_settings_default_and_invalid_values_are_disabled() {
        for raw in [
            "{}",
            r#"{"memory_clean_hotkey": null}"#,
            r#"{"memory_clean_hotkey": 77}"#,
            r#"{"memory_clean_hotkey": -1}"#,
            r#"{"memory_clean_hotkey": 4294967295}"#,
        ] {
            assert_eq!(parse_settings(raw).memory_clean_hotkey, None);
        }
        let parsed = parse_settings(r#"{"memory_clean_hotkey": 845}"#);
        assert_eq!(parsed.memory_clean_hotkey, HotkeyConfig::new(3, 0x4D));
        assert_eq!(parse_settings(&serialize_settings(&parsed)), parsed);
    }

    #[test]
    fn escape_close_defaults_and_saved_choices() {
        assert!(parse_settings("{}").esc_closes_window);
        for enabled in [false, true] {
            let settings = VeltSettings {
                esc_closes_window: enabled,
                ..VeltSettings::default()
            };
            assert_eq!(parse_settings(&serialize_settings(&settings)), settings);
        }
    }

    #[test]
    fn startup_values_are_owned_by_full_executable_path() {
        let exe = std::path::Path::new(r"C:\Apps\Velt\velt.exe");
        assert!(startup_command_matches(
            r#""C:\Apps\Velt\velt.exe" --no-elevate"#,
            exe
        ));
        assert!(startup_command_matches(
            r#""c:\apps\velt\VELT.EXE" --minimized"#,
            exe
        ));
        assert!(!needs_run_at_startup_sync(
            "Velt",
            r#""C:\Apps\Velt\velt.exe" --no-elevate"#,
            exe
        ));
        assert!(needs_run_at_startup_sync(
            "Velt",
            r#""C:\Apps\Velt\velt.exe""#,
            exe
        ));
        assert!(needs_run_at_startup_sync(
            "Pulse",
            r#""C:\Apps\Velt\velt.exe" --no-elevate --minimized"#,
            exe
        ));
        assert!(needs_run_at_startup_sync(
            "Velt",
            r#""C:\Apps\Velt\velt.exe" --no-elevate --minimized"#,
            exe
        ));
        assert!(!needs_run_at_startup_sync(
            "Velt",
            r#""D:\Other\velt.exe""#,
            exe
        ));
        for command in [
            r#""D:\Other\velt.exe""#,
            r#""C:\Apps\Velt\velt.exe" --other"#,
            "velt.exe",
        ] {
            assert!(!startup_command_matches(command, exe));
        }
    }

    #[test]
    fn settings_round_trip_serialization_and_parsing() {
        let s = VeltSettings {
            auto_clean_mem_threshold: Some(75),
            auto_clean_interval_mins: Some(30),
            mem_clean_targets: MemoryCleanTargets::deep(),
            floating_pill_enabled: true,
            floating_pill_metrics: MonitorMetrics::from_bits(METRIC_CPU | METRIC_NET | METRIC_DISK),
            floating_pill_locked: true,
            floating_pill_pos: Some((1240, 24)),
            floating_pill_style: 3,
            floating_pill_surface: PillSurface::Frosted,
            floating_pill_opacity: 82,
            floating_pill_show_bars: false,
            floating_pill_dblclick: PillDoubleClickAction::CleanMemory,
            floating_pill_snap_edge: false,
            floating_pill_auto_hide_fullscreen: false,
            pill_click_through: true,
            launch_at_startup: true,
            taskmgr_takeover_prompted: true,
            close_behavior: CloseBehavior::Exit,
            esc_closes_window: false,
            toggle_window_hotkey: HotkeyConfig::new(6, 0x56),
            toggle_pill_hotkey: HotkeyConfig::new(6, 0x46),
            memory_clean_hotkey: HotkeyConfig::new(3, 0x4D),
            hunter_hotkey: HotkeyConfig::new(6, 0x48),
            always_on_top: true,
            default_tab: 7,
            language: 1,
            tray_icon_style: TrayIconStyle::Number,
            font_scale_pct: 110,
            sample_interval_ms: 500,
            selected_net_adapter_luid: Some(0x0006_0000_0001_0000),
            cpu_use_utility: true,
            leak_detection_enabled: false,
            cpu_alert_threshold: 70,
            mem_alert_threshold: 75,
            fullscreen_throttle_sampling: false,
            fullscreen_silence_alerts: false,
            leak_ignored_processes: vec!["chrome.exe".to_owned(), "node.exe".to_owned()],
            hover_pause_sort: false,
            proc_col_status: false,
            proc_col_gpu: true,
            proc_col_disk: false,
            proc_col_net: true,
            proc_col_threads: true,
            proc_extra_cols: EXTRA_COL_RUNTIME | EXTRA_COL_COMMAND_LINE | EXTRA_COL_POWER_USAGE,
            trim_on_tray_hide: false,
            hardware_acceleration: false,
        };
        let raw = serialize_settings(&s);
        assert_eq!(parse_settings(&raw), s);

        let def = VeltSettings::default();
        assert_eq!(parse_settings(&serialize_settings(&def)), def);
        assert_eq!(parse_settings("{}"), def);
        assert_eq!(parse_settings(r#"{"default_tab": 8}"#).default_tab, 0);
        assert_eq!(parse_settings(r#"{"default_tab": 99}"#).default_tab, 0);
    }

    #[test]
    fn parser_handles_whitespace_before_colon_and_escaped_string_arrays() {
        let raw = r#"{
            "accent_color" : 6,
            "custom_accent_hex" : 11141375,
            "leak_ignored_processes" : [ "foo \"bar\".exe", "C:\\Tools\\app.exe" ]
        }"#;
        let parsed = parse_settings(raw);
        assert_eq!(
            parsed.leak_ignored_processes,
            vec!["foo \"bar\".exe".to_owned(), r"C:\Tools\app.exe".to_owned()]
        );
        assert!(
            parse_string_array(
                r#"{"leak_ignored_processes": ["unterminated""#,
                "leak_ignored_processes"
            )
            .is_none()
        );
    }

    #[test]
    fn load_settings_checked_distinguishes_loaded_missing_and_error() {
        let dir =
            std::env::temp_dir().join(format!("velt_settings_checked_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let missing = dir.join("missing.json");
        assert!(matches!(
            load_settings_checked_from(&missing),
            SettingsLoadOutcome::Missing(_)
        ));

        let corrupt = dir.join("corrupt.json");
        std::fs::write(&corrupt, "{ truncated").unwrap();
        assert!(matches!(
            load_settings_checked_from(&corrupt),
            SettingsLoadOutcome::LoadError(_)
        ));

        let valid = dir.join("valid.json");
        let expected = VeltSettings {
            ..VeltSettings::default()
        };
        save_settings_to(&valid, &expected).unwrap();
        assert_eq!(
            load_settings_checked_from(&valid),
            SettingsLoadOutcome::Loaded(expected)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_file_save_and_load_round_trip_preserves_all_fields() {
        let dir = std::env::temp_dir().join(format!("velt_settings_test_{}", std::process::id()));
        let path = dir.join("settings.json");
        let _ = std::fs::remove_dir_all(&dir);

        let custom = VeltSettings {
            auto_clean_mem_threshold: Some(85),
            auto_clean_interval_mins: Some(60),
            mem_clean_targets: MemoryCleanTargets {
                working_sets: true,
                low_priority_standby: false,
                standby_list: true,
                combine_pages: true,
                system_file_cache: false,
                modified_page_list: true,
            },
            floating_pill_enabled: true,
            floating_pill_metrics: MonitorMetrics::from_bits(METRIC_MEM | METRIC_GPU),
            floating_pill_locked: true,
            floating_pill_pos: Some((-320, 480)),
            floating_pill_style: 2,
            floating_pill_surface: PillSurface::Frosted,
            floating_pill_opacity: 72,
            floating_pill_show_bars: false,
            floating_pill_dblclick: PillDoubleClickAction::CycleStyle,
            floating_pill_snap_edge: false,
            floating_pill_auto_hide_fullscreen: false,
            pill_click_through: true,
            launch_at_startup: true,
            taskmgr_takeover_prompted: true,
            close_behavior: CloseBehavior::MinimizeToTray,
            esc_closes_window: false,
            toggle_window_hotkey: None,
            toggle_pill_hotkey: HotkeyConfig::new(3, 0x50),
            memory_clean_hotkey: HotkeyConfig::new(6, 0x76),
            hunter_hotkey: None,
            always_on_top: true,
            default_tab: 7,
            language: 1,
            tray_icon_style: TrayIconStyle::Sparkline,
            font_scale_pct: 95,
            sample_interval_ms: 2000,
            selected_net_adapter_luid: Some(123456789),
            cpu_use_utility: true,
            leak_detection_enabled: false,
            cpu_alert_threshold: 95,
            mem_alert_threshold: 90,
            fullscreen_throttle_sampling: true,
            fullscreen_silence_alerts: false,
            leak_ignored_processes: vec!["foo.exe".to_owned()],
            hover_pause_sort: false,
            proc_col_status: false,
            proc_col_gpu: true,
            proc_col_disk: false,
            proc_col_net: true,
            proc_col_threads: true,
            proc_extra_cols: EXTRA_COL_ALL_MASK,
            trim_on_tray_hide: false,
            hardware_acceleration: false,
        };

        save_settings_to(&path, &custom).expect("save settings");
        let loaded = load_settings_from(&path);
        assert_eq!(loaded, custom);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_replace_atomically_and_report_blocked_destinations() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("velt-settings-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("settings.json");
        let first = VeltSettings::default();
        assert!(save_settings_to(&path, &first).is_ok());
        let next = VeltSettings { ..first };
        assert!(save_settings_to(&path, &next).is_ok());
        assert_eq!(load_settings_from(&path), next);
        let blocked = dir.join("blocked.json");
        std::fs::create_dir_all(&blocked)?;
        assert!(save_settings_to(&blocked, &next).is_err());
        assert_eq!(std::fs::read_dir(&dir)?.count(), 2);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn close_behavior_three_state_round_trip_and_legacy_fallback() {
        for behavior in [
            CloseBehavior::Ask,
            CloseBehavior::MinimizeToTray,
            CloseBehavior::Exit,
        ] {
            let s = VeltSettings {
                close_behavior: behavior,
                ..VeltSettings::default()
            };
            let raw = serialize_settings(&s);
            assert_eq!(parse_settings(&raw).close_behavior, behavior);
        }

        assert_eq!(
            parse_settings(r#"{"close_to_tray": true}"#).close_behavior,
            CloseBehavior::Ask
        );
        assert_eq!(
            parse_settings(r#"{"close_to_tray": false}"#).close_behavior,
            CloseBehavior::Ask
        );
        assert_eq!(
            parse_settings(r#"{"minimize_to_tray": true}"#).close_behavior,
            CloseBehavior::Ask
        );
        assert_eq!(
            parse_settings(r#"{"minimize_to_tray": false}"#).close_behavior,
            CloseBehavior::Ask
        );
        assert_eq!(
            parse_settings(r#"{"close_to_tray": true, "close_behavior": "exit"}"#).close_behavior,
            CloseBehavior::Exit
        );
        assert_eq!(VeltSettings::default().close_behavior, CloseBehavior::Ask);
    }

    #[test]
    fn migrates_legacy_pulse_data_dir_when_velt_dir_missing() {
        let root = std::env::temp_dir().join(format!("velt_migrate_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let legacy = root.join("Pulse");
        let velt = root.join("Velt");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("settings.json"), r#"{"theme_dark": true}"#).unwrap();

        migrate_legacy_data_dir(&velt, &legacy);

        assert!(velt.join("settings.json").is_file());
        assert_eq!(
            std::fs::read_to_string(velt.join("settings.json")).unwrap(),
            r#"{"theme_dark": true}"#
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reset_proc_columns_restores_defaults() {
        let mut s = VeltSettings {
            proc_col_status: false,
            proc_col_gpu: false,
            proc_col_disk: false,
            proc_col_net: false,
            proc_col_threads: true,
            proc_extra_cols: EXTRA_COL_ALL_MASK,
            ..VeltSettings::default()
        };
        s.reset_proc_columns();
        assert!(s.proc_col_status);
        assert!(s.proc_col_gpu);
        assert!(s.proc_col_disk);
        assert!(s.proc_col_net);
        assert!(!s.proc_col_threads);
        assert_eq!(s.proc_extra_cols, 0);
    }

    #[test]
    fn tray_icon_style_and_pill_click_through_persist_across_round_trip() {
        for style in [
            TrayIconStyle::AppIcon,
            TrayIconStyle::Sparkline,
            TrayIconStyle::Bar,
            TrayIconStyle::Number,
        ] {
            let s = VeltSettings {
                tray_icon_style: style,
                pill_click_through: style != TrayIconStyle::AppIcon,
                ..VeltSettings::default()
            };
            let raw = serialize_settings(&s);
            let parsed = parse_settings(&raw);
            assert_eq!(parsed.tray_icon_style, style);
            assert_eq!(parsed.pill_click_through, s.pill_click_through);
        }
        assert_eq!(
            parse_settings(r#"{"tray_icon_style": 0}"#).tray_icon_style,
            TrayIconStyle::AppIcon
        );
        assert_eq!(
            parse_settings(r#"{"tray_icon_style": 1}"#).tray_icon_style,
            TrayIconStyle::Bar
        );
        assert_eq!(
            parse_settings(r#"{"tray_icon_style": 2}"#).tray_icon_style,
            TrayIconStyle::Number
        );
    }
}
