//! Direct2D/DirectWrite UI and `taffy` Flexbox layout engine for Velt.
//!
//! Renders the main window, virtualized tables, performance charts, and floating pill
//! with hardware-first Direct2D and automatic software rasterization fallback.

pub mod components;
pub mod menu;
pub mod painter;
pub mod pill;
pub mod theme;

mod accessibility;
mod overlay_navigation;
mod shell_layout;
mod tabs;

#[cfg(test)]
mod allocation_tests;
use velt_core::Fixed;
#[cfg(test)]
use velt_core::{StartupSource, now_unix_secs};

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::{self, Write};
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use components::scroll::ScrollState;
use components::text_input;
pub use components::text_input::{
    FocusedInput, TextInputState, next_char_boundary, next_word_boundary, pop_word_segment,
    prev_char_boundary, prev_word_boundary,
};
use components::widgets;
use painter::{FontStyle, Painter, Rect, RenderPreference, SidebarIcon, TextAlign};
use shell_layout::ShellLayout;
use theme::Theme;
use velt_core::{
    ByteUnit, CloseBehavior, HistoryPoint, IconCache, ListeningPort, MemoryCleanLogEntry,
    MemoryCleanTargets, MemoryOverview, ModuleInfo, ONE_DAY_SECS, PortProtocol, PriorityClass,
    ProcessDetail, ProcessEnvInfo, ProcessHandleItem, SEVEN_DAYS_SECS, StartupItem, ThreadInfo,
    TrustReport,
};
use velt_state::{
    AppState, DrawerTab, PortProtoFilter, PortStateFilter, ProcessFilter, ProcessListItem,
    SortColumn, ViewMode,
};
pub mod i18n;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Processes,
    Performance,
    Models,
    Startup,
    Settings,
}

impl ActiveTab {
    fn title(self) -> &'static str {
        i18n::tr(match self {
            Self::Processes => "进程",
            Self::Performance => "性能",
            Self::Models => "模型",
            Self::Startup => "开机启动",
            Self::Settings => "设置",
        })
    }

    pub fn nav_index(self) -> usize {
        match self {
            Self::Processes => 0,
            Self::Performance => 1,
            Self::Models => 2,
            Self::Startup => 3,
            Self::Settings => 4,
        }
    }

    pub fn from_nav_index(idx: u8) -> Self {
        match idx {
            1 => Self::Performance,
            2 => Self::Models,
            3 => Self::Startup,
            4 => Self::Settings,
            // Legacy persisted defaults (services / memory cleaner / settings).
            5..=7 => Self::Settings,
            _ => Self::Processes,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerfMetric {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    Npu,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryMetric {
    Cpu,
    Memory,
    Disk,
    Network,
}

pub(crate) type HistoryCacheKey = (usize, u64, bool, HistoryMetric, Option<(u64, u64)>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryViewMode {
    System,
    Heatmap30d,
    ProcessWatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchMetric {
    Cpu,
    Memory,
    Gpu,
    Disk,
    Threads,
    Handles,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AffinityPreset {
    All,
    PCores,
    ECores,
}

/// Cached startup state; diagnostics are built on refresh, never during painting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartState {
    Enabled,
    Disabled,
    Unknown(String),
    Foreign,
    InvalidConfiguration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortKey {
    pub protocol: PortProtocol,
    pub local_addr: Arc<str>,
    pub local_port: u16,
    pub pid: u32,
}

impl PortKey {
    pub fn from_port(port: &ListeningPort) -> Self {
        Self {
            protocol: port.protocol,
            local_addr: Arc::<str>::from(port.local_addr.as_str()),
            local_port: port.local_port,
            pid: port.pid,
        }
    }

    pub fn matches(&self, port: &ListeningPort) -> bool {
        self.protocol == port.protocol
            && self.local_addr.as_ref() == port.local_addr.as_str()
            && self.local_port == port.local_port
            && self.pid == port.pid
    }
}

/// The exact scope presented to the user. Equality on the complete preview
/// prevents confirmation from being reused after a PID or membership change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessEndPreview {
    pub root: (u32, i64),
    pub name: String,
    pub tree: bool,
    pub members: Vec<(u32, i64)>,
    pub ports: Vec<PortKey>,
    pub source_port: Option<Arc<PortKey>>,
}

impl ProcessEndPreview {
    fn description(&self) -> String {
        let mut text = format!(
            "PID {} · 实例 {} · {} 个进程 · {} 个已知监听端点\n{}",
            self.root.0,
            self.root.1,
            self.members.len(),
            self.ports.len(),
            self.name
        );
        for port in &self.ports {
            let _ = write!(
                text,
                "\n{:?} {}:{} · PID {}",
                port.protocol, port.local_addr, port.local_port, port.pid
            );
        }
        text
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    None,
    ToggleMessageDetails,
    SelectTab(ActiveTab),
    SelectMetric(PerfMetric),
    TogglePerfCompact,
    SelectNetAdapter(Option<u64>),
    SelectGpu(Option<u64>),
    SelectNpu(Option<u64>),
    SelectDisk(Option<usize>),
    SetDiskViewSmart(bool),
    RefreshDiskSmart,
    SetMode(ViewMode),
    SetFilter(ProcessFilter),
    ToggleLeakFilter,
    RevealAnomaly(velt_core::ProcessKey),
    MuteAnomaly(velt_core::ProcessKey),
    IgnoreAnomalyProgram(velt_core::ProcessKey),
    ToggleLeakDetection,
    RestoreLeakIgnored(usize),
    RestoreAllLeakIgnored,
    ToggleTreeView,
    ToggleCategory(velt_core::ProcessCategory),
    ToggleCpuGrid,
    SetCpuGrid(bool),
    SelectCpuCore(usize),
    DismissAnomalyBanner,
    ZoomHistoryIn,
    ZoomHistoryOut,
    FocusHunterInput,
    RunHunterFileCheck,
    ClearHunterFile,
    PickHunterFiles,
    PickHunterFolder,
    AddStartupItem,
    DeleteStartupItem(Arc<str>),
    RunHunterPortQuery,
    SelectQuickPort(u16),
    ClearHunterPort,
    CopyHunterPortAddress(Arc<PortKey>),
    CycleSort,
    SortBy(SortColumn),
    TogglePause,
    EndSelected,
    SelectProcess(u32, i64),
    ToggleExpandPid(u32),
    SetDrawerTab(DrawerTab),
    SuspendThread(u32),
    ResumeThread(u32),
    CloseDrawer,
    ToggleDrawer,
    JumpSettingsSection(usize),
    ToggleSuspendSelected,
    OpenSelectedLocation,
    EndTreeSelected,
    JumpToPpid(u32),
    SetPrioritySelected(PriorityClass),
    CopyCommandLine,
    OpenProInspectorPid(u32),
    EndProcessPid(u32, i64),
    KillProcessTreePid(u32, i64),
    ToggleSuspendPid(u32, i64),
    SetProcessPriorityPid(u32, i64, PriorityClass),
    OpenProcessLocationPid(u32),
    CopyProcessPathPid(u32),
    CopyProcessCommandLinePid(u32),
    CopyProcessSha256Pid(u32),
    CopyProcessPid(u32),
    CopyProcessNamePid(u32),
    CopyProcessRowPid(u32),
    SetEfficiencyModePid(u32, i64, bool),
    EmptyWorkingSetPid(u32, i64),
    AddProcessRulePid(u32),
    ToggleStartup(Arc<str>),
    OpenStartupLocation(Arc<str>),
    CopyStartupCommand(Arc<str>),
    CopyStartupName(Arc<str>),
    CopyStartupRow(Arc<str>),
    LocatePortPid(u32, i64),
    KillPortPid(Arc<PortKey>, i64),
    ConfirmEndProcess(Arc<ProcessEndPreview>),
    CopyHunterPortName(Arc<PortKey>),
    CopyHunterPortRow(Arc<PortKey>),
    ExportCsv(ActiveTab),
    SetFontScalePct(u8),
    SetSampleInterval(u64),
    SetCloseBehavior(CloseBehavior),
    ToggleEscClosesWindow,
    RecordMemoryHotkey,
    ClearMemoryHotkey,
    RecordGlobalHotkey(u8),
    ClearGlobalHotkey(u8),
    FocusSettingsSearch,
    ClearSettingsSearch,
    SetFloatingPillSurface(velt_core::PillSurface),
    SetFloatingPillDblClick(velt_core::PillDoubleClickAction),
    SetPillPreviewDark(bool),
    ApplyMonitorPreset(u8),
    SetCpuAlertThreshold(u8),
    SetMemAlertThreshold(u8),
    ToggleFullscreenThrottleSampling,
    ToggleFullscreenSilenceAlerts,
    RetrySettingsSave,
    ExportSettingsJson,
    ImportSettingsJson,
    ResetSettingsDefault,
    CloseModalCancel,
    CloseModalToggleRemember,
    CloseModalMinimizeToTray,
    CloseModalExit,
    ToggleFloatingPill,
    SetFloatingPillStyle(u8),
    SetFloatingPillOpacity(u8),
    ToggleFloatingPillMetric(u8),
    ToggleFloatingPillShowBars,
    ToggleFloatingPillLocked,
    ToggleFloatingPillSnapEdge,
    ToggleFloatingPillAutoHide,
    ToggleCpuUseUtility,
    DisconnectHunterTcp(Arc<PortKey>),
    FlushDnsCache,
    SetHistoryWindow7d(bool),
    TogglePinHistoryPoint,
    SetHistoryMetric(HistoryMetric),
    SetHistoryViewMode(HistoryViewMode),
    ResetHistoryZoom,
    JumpToHistoryRange(u64, u64),
    ToggleWatchProcessPid(u32, i64),
    StopWatchProgram(Arc<str>),
    RemoveWatchProgram(Arc<str>),
    SelectWatchProgram(usize),
    SelectWatchRun(usize),
    SelectWatchCompareRun(Option<usize>),
    SetWatchMetric(WatchMetric),
    ToggleLaunchAtStartup,
    ToggleTaskmgrTakeover,
    ToggleLanguage,
    ToggleAlwaysOnTop,
    ToggleTrimOnTrayHide,
    ToggleHardwareAcceleration,
    CycleDefaultTab,
    SetTrayIconStyle(velt_core::TrayIconStyle),
    TogglePillClickThrough,
    ToggleMemTarget(usize),
    ApplyMemPreset(u8),
    CleanMemoryCustom,
    ToggleColMenu,
    ToggleProcCol(usize),
    OpenColPicker,
    CloseColPicker,
    ToggleExtraProcCol(u32),
    ResetProcCols,
    RequestElevation,
    SetMemoryCleanMode(bool),
    CleanSystemMemory,
    SetAutoCleanThreshold(Option<u8>),
    SetAutoCleanInterval(Option<u16>),
    OpenRunModal,
    CloseRunModal,
    SubmitRunModal,
    ToggleRunAsAdmin,
    FocusRunInput,
    FocusSearch,
    JumpPerfMetric(PerfMetric),
    ClearSearch,
    CloseContextMenu,
    OpenContextSubmenu(usize),
    OpenPalette,
    ClosePalette,
    ClearPaletteInput,
    ExecutePaletteIdx(usize),
    ToggleHoverPauseSort,
    RequestDeleteStartup(Arc<str>),
    ConfirmDeleteStartup(Arc<str>),
    CancelDeleteConfirm,
    SetPortProtoFilter(PortProtoFilter),
    SetPortStateFilter(PortStateFilter),
    TogglePortGroupByApp,
    TogglePortGroup(Arc<str>),
    AiUnloadModel {
        base: Arc<str>,
        model: Arc<str>,
        kind: u8,
    },
    AiPauseRuntime {
        key: Arc<str>,
        pid: u32,
        create_time: i64,
        paused: bool,
    },
    AiStopRuntime {
        key: Arc<str>,
        pid: u32,
        create_time: i64,
        label: Arc<str>,
    },
    AiPauseProject {
        key: Arc<str>,
        paused: bool,
    },
    AiStopProject {
        key: Arc<str>,
        label: Arc<str>,
    },
    WinMinimize,
    WinMaximize,
    WinClose,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DoubleClickAction {
    TogglePerfCompact,
    ToggleExpandGroup(u32),
    ToggleTreeNode(u32),
    OpenProInspector(u32),
    OpenProInspectorInstance(u32, i64),
}

#[derive(Debug, Clone)]
pub(crate) enum DeleteConfirmTarget {
    Process(Arc<ProcessEndPreview>),
    Startup {
        id: Arc<str>,
        name: Arc<str>,
        is_folder: bool,
    },
}

fn confirmation_matches(target: Option<&DeleteConfirmTarget>, action: &UiAction) -> bool {
    match (target, action) {
        (Some(DeleteConfirmTarget::Process(expected)), UiAction::ConfirmEndProcess(requested)) => {
            expected == requested
        }
        (
            Some(DeleteConfirmTarget::Startup { id, .. }),
            UiAction::ConfirmDeleteStartup(confirmed),
        ) => id == confirmed,
        _ => false,
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) enum ContextTarget {
    ProcessHeader,
    Process {
        pid: u32,
        create_time: i64,
        has_children: bool,
        is_expanded: bool,
        is_suspended: bool,
        has_exe: bool,
        has_window: bool,
        is_watched: bool,
        is_explorer: bool,
    },
    Startup {
        id: Arc<str>,
        enabled: bool,
        has_cmd: bool,
        can_delete: bool,
    },
    HunterPort {
        key: PortKey,
        create_time: Option<i64>,
        is_tcp: bool,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct ContextMenuItem {
    label: &'static str,
    hint: &'static str,
    enabled: bool,
    danger: bool,
    separator_before: bool,
    is_header: bool,
    action: UiAction,
    submenu: Vec<ContextMenuItem>,
}

impl ContextMenuItem {
    pub(crate) fn action(
        label: &'static str,
        hint: &'static str,
        enabled: bool,
        danger: bool,
        separator_before: bool,
        action: UiAction,
    ) -> Self {
        Self {
            label,
            hint,
            enabled,
            danger,
            separator_before,
            is_header: false,
            action,
            submenu: Vec::new(),
        }
    }

    pub(crate) fn submenu(
        label: &'static str,
        enabled: bool,
        separator_before: bool,
        submenu: Vec<ContextMenuItem>,
    ) -> Self {
        Self {
            label,
            hint: "",
            enabled,
            danger: false,
            separator_before,
            is_header: false,
            action: UiAction::None,
            submenu,
        }
    }

    pub(crate) fn header(label: &'static str, separator_before: bool) -> Self {
        Self {
            label,
            hint: "",
            enabled: false,
            danger: false,
            separator_before,
            is_header: true,
            action: UiAction::None,
            submenu: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContextAnchor {
    ProcessHeader,
    ProcessPid(u32, i64),
    StartupId(String),
    HunterPort(PortKey),
}

#[derive(Debug, Default)]
pub(crate) struct ContextMenuState {
    open: bool,
    x: f32,
    y: f32,
    title: String,
    anchor: Option<ContextAnchor>,
    items: Vec<ContextMenuItem>,
    active_submenu: Option<usize>,
    submenu_rect: Option<Rect>,
    submenu_scroll_y: f32,
    submenu_anchor: Option<(f32, f32)>,
}

fn submenu_hover_corridor(
    anchor: (f32, f32),
    previous: (f32, f32),
    current: (f32, f32),
    submenu: Rect,
) -> bool {
    let edge_x = if submenu.x > anchor.0 {
        submenu.x
    } else {
        submenu.x + submenu.w
    };
    let direction = (edge_x - anchor.0).signum();
    if (current.0 - previous.0) * direction <= 0.0 {
        return false;
    }
    let progress = (current.0 - anchor.0) / (edge_x - anchor.0);
    if !(0.0..=1.0).contains(&progress) {
        return false;
    }
    let top = anchor.1 + (submenu.y - 8.0 - anchor.1) * progress;
    let bottom = anchor.1 + (submenu.y + submenu.h + 8.0 - anchor.1) * progress;
    (top..=bottom).contains(&current.1)
}

impl ContextMenuState {
    pub(crate) fn item_height(item: &ContextMenuItem) -> f32 {
        if item.is_header {
            MENU_SUBHEADER_H
        } else {
            MENU_ITEM_H
        }
    }

    pub(crate) fn compute_items_height(items: &[ContextMenuItem]) -> f32 {
        items
            .iter()
            .map(|item| {
                let sep = if item.separator_before {
                    MENU_SEP_H
                } else {
                    0.0
                };
                sep + Self::item_height(item)
            })
            .sum()
    }

    pub(crate) fn compute_main_rect(
        &self,
        viewport_w: f32,
        viewport_h: f32,
        alpha: f32,
    ) -> (Rect, f32, f32) {
        let has_title = !self.title.is_empty();
        let header_h = if has_title { 28.0 } else { 0.0 };
        let full_h = MENU_PAD * 2.0 + header_h + Self::compute_items_height(&self.items);
        let max_h = (viewport_h - MENU_MARGIN * 2.0).max(120.0);
        let menu_h = full_h.min(max_h);
        let max_x = (viewport_w - MENU_W - MENU_MARGIN).max(MENU_MARGIN);
        let mx = if self.x + MENU_W + MENU_MARGIN > viewport_w {
            (self.x - MENU_W).max(MENU_MARGIN)
        } else {
            self.x.max(MENU_MARGIN)
        }
        .min(max_x)
        .round();
        let max_y = (viewport_h - menu_h - MENU_MARGIN).max(MENU_MARGIN);
        let base_y = if self.y + menu_h + MENU_MARGIN > viewport_h {
            (self.y - menu_h).max(MENU_MARGIN)
        } else {
            self.y.max(MENU_MARGIN)
        }
        .min(max_y);
        let my = (base_y + (1.0 - alpha) * 4.0).round();
        let items_top_y = if has_title { my + 32.0 } else { my + MENU_PAD };
        (Rect::new(mx, my, MENU_W, menu_h), items_top_y, full_h)
    }

    pub(crate) fn compute_submenu_rect(
        main_r: Rect,
        parent_r: Rect,
        sub_items: &[ContextMenuItem],
        viewport_w: f32,
        viewport_h: f32,
    ) -> (Rect, f32) {
        let full_h = MENU_PAD * 2.0 + Self::compute_items_height(sub_items);
        let max_h = (viewport_h - MENU_MARGIN * 2.0).max(120.0);
        let sub_h = full_h.min(max_h);
        let right_x = main_r.x + main_r.w + SUBMENU_GAP;
        let max_x = (viewport_w - SUBMENU_W - MENU_MARGIN).max(MENU_MARGIN);
        let sub_x = if right_x + SUBMENU_W + MENU_MARGIN <= viewport_w {
            right_x
        } else {
            (main_r.x - SUBMENU_W - SUBMENU_GAP).max(MENU_MARGIN)
        }
        .min(max_x)
        .round();
        let max_y = (viewport_h - sub_h - MENU_MARGIN).max(MENU_MARGIN);
        let sub_y = (parent_r.y - MENU_PAD).min(max_y).max(MENU_MARGIN).round();
        (Rect::new(sub_x, sub_y, SUBMENU_W, sub_h), full_h)
    }

    pub(crate) fn parent_item_rect(
        &self,
        idx: usize,
        viewport_w: f32,
        viewport_h: f32,
        scroll: f32,
        alpha: f32,
    ) -> Option<Rect> {
        let (main_r, mut iy, _) = self.compute_main_rect(viewport_w, viewport_h, alpha);
        iy -= scroll;
        for (i, item) in self.items.iter().enumerate() {
            if item.separator_before {
                iy += MENU_SEP_H;
            }
            let ih = Self::item_height(item);
            let ir = Rect::new(main_r.x + 5.0, iy, MENU_W - 10.0, ih);
            if i == idx {
                return Some(ir);
            }
            iy += ih;
        }
        None
    }
}

pub(crate) struct TextInputSpec<'a> {
    pub rect: Rect,
    pub text: &'a str,
    pub placeholder: &'a str,
    pub font: FontStyle,
    pub radius: f32,
    pub bg: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub pad_left: f32,
    pub pad_right: f32,
    pub focused: bool,
    pub alpha: f32,
    pub focus_action: Option<UiAction>,
    pub clear_action: Option<(UiAction, widgets::CloseBtnStyle, bool)>,
}

#[derive(Debug, Clone)]
pub(crate) struct HitRegion {
    rect: Rect,
    action: UiAction,
}

#[derive(Debug, Clone)]
pub(crate) struct DoubleClickRegion {
    rect: Rect,
    action: DoubleClickAction,
}

#[derive(Debug, Clone)]
pub(crate) struct RClickRegion {
    rect: Rect,
    title: Range<usize>,
    target: ContextTarget,
}

pub(crate) type MetricCards = ([(PerfMetric, &'static str, String, String); 5], usize);
pub(crate) type MetricText = (String, String, f32, [(&'static str, String); 4]);
pub(crate) type PaletteCache = RefCell<(u64, String, Arc<[(String, String, String)]>, bool)>;

/// Top-level Direct2D UI controller managing tabs, hit-testing, scroll state, and overlays.
pub struct VeltUi {
    pub(crate) perf_text_key: Option<(u64, PerfMetric, bool, usize, u64, ByteUnit)>,
    pub(crate) perf_cards: Option<MetricCards>,
    pub(crate) process_time_key: Option<(i64, u64)>,
    pub(crate) process_time_text: String,
    pub(crate) palette_cache: PaletteCache,
    pub(crate) perf_text: Option<MetricText>,
    pub(crate) kpi_key: Option<(u64, ByteUnit)>,
    pub(crate) kpi_text: [(String, String); 5],
    pub theme: Theme,
    pub active_tab: ActiveTab,
    pub ai: Option<Arc<velt_ai::AiSnapshot>>,
    pub ai_armed: Option<Arc<str>>,
    pub page_generation: u64,
    pub active_metric: PerfMetric,
    pub cpu_grid_mode: bool,
    pub(crate) perf_compact: bool,
    pub(crate) perf_chart_rect: Rect,
    pub(crate) cpu_grid: tabs::performance::CpuGrid,
    pub focused_input: FocusedInput,
    pub search_caret: usize,
    pub search_sel_anchor: Option<usize>,
    pub search_dragging: bool,
    pub text_selected_all: bool,
    pub caret_visible: bool,
    pub list_scroll: ScrollState,
    pub(crate) process_hscroll: components::scroll::HorizontalScroll,
    pub(crate) watch_hscroll: components::scroll::HorizontalScroll,
    pub(crate) perf_nav_scroll: ScrollState,
    pub hover_pos: (f32, f32),
    pub mouse_down: bool,
    pub width: f32,
    pub is_maximized: bool,
    pub height: f32,
    pub status_toast: Option<String>,
    overlay: overlay_navigation::OverlayNavigation,
    ax_feed: Option<Arc<accessibility::Feed>>,
    pending_alerts: VecDeque<(
        String,
        Option<(velt_core::ProcessKey, velt_state::AnomalyKind)>,
    )>,
    toast_target: Option<(velt_core::ProcessKey, velt_state::AnomalyKind)>,
    anomaly_hover_text: String,
    pub selected_detail: Option<ProcessDetail>,
    pub detail_loading: bool,
    pub detail_notice: Option<&'static str>,
    pub handles_notice: Option<&'static str>,
    pub selected_env: Option<ProcessEnvInfo>,
    pub selected_trust: Option<(u32, TrustReport)>,
    pub close_modal_open: bool,
    pub close_modal_remember: bool,
    pub selected_threads: Vec<ThreadInfo>,
    pub selected_handles: Vec<ProcessHandleItem>,
    pub selected_modules: Vec<ModuleInfo>,
    pub startups: Vec<StartupItem>,
    pub(crate) startup_id_keys: Vec<Arc<str>>,
    pub is_elevated: bool,
    pub close_behavior: CloseBehavior,
    pub esc_closes_window: bool,
    pub toggle_window_hotkey: Option<velt_core::HotkeyConfig>,
    pub toggle_pill_hotkey: Option<velt_core::HotkeyConfig>,
    pub memory_clean_hotkey: Option<velt_core::HotkeyConfig>,
    pub hunter_hotkey: Option<velt_core::HotkeyConfig>,
    pub hotkey_recording: bool,
    pub hotkey_recording_slot: Option<u8>,
    pub hotkey_error: Option<&'static str>,
    pub settings_warning: Option<&'static str>,
    pub settings_search: String,
    pub pill_preview_dark: bool,
    pub floating_pill_enabled: bool,
    pub floating_pill_metrics: velt_core::MonitorMetrics,
    pub floating_pill_style: u8,
    pub floating_pill_surface: velt_core::PillSurface,
    pub floating_pill_opacity: u8,
    pub floating_pill_show_bars: bool,
    pub floating_pill_dblclick: velt_core::PillDoubleClickAction,
    pub floating_pill_locked: bool,
    pub floating_pill_snap_edge: bool,
    pub floating_pill_auto_hide_fullscreen: bool,
    pub pill_click_through: bool,
    pub cpu_alert_threshold: u8,
    pub mem_alert_threshold: u8,
    pub fullscreen_throttle_sampling: bool,
    pub fullscreen_silence_alerts: bool,
    pub launch_at_startup: AutostartState,
    /// `taskmgr.exe` currently launches Velvet Light through IFEO.
    pub taskmgr_takeover: bool,
    pub always_on_top: bool,
    pub trim_on_tray_hide: bool,
    pub default_tab: u8,
    pub tray_icon_style: velt_core::TrayIconStyle,
    pub settings_category: usize,
    pub(crate) permission_status_rect: Option<Rect>,
    pub(crate) permission_focus: Option<UiAction>,
    #[cfg(test)]
    pub(crate) settings_row_bounds: std::cell::RefCell<Vec<Rect>>,
    pub font_scale_pct: u8,
    pub sample_interval_ms: u64,
    pub cpu_use_utility: bool,
    pub mem_clean_deep: bool,
    pub mem_targets: MemoryCleanTargets,
    pub memory_overview: MemoryOverview,
    pub mem_clean_logs: Vec<MemoryCleanLogEntry>,
    pub mem_session_freed_bytes: u64,
    pub mem_last_freed_bytes: Option<u64>,
    pub last_mem_clean_summary: Option<String>,
    pub auto_clean_mem_threshold: Option<u8>,
    pub auto_clean_interval_mins: Option<u16>,
    pub history_points: Arc<[HistoryPoint]>,
    pub(crate) history_cache_key: Option<HistoryCacheKey>,
    pub(crate) history_revision: u64,
    pub(crate) history_start: usize,
    pub(crate) history_end: usize,
    pub(crate) history_summary: velt_core::HistorySummary,
    pub(crate) history_cpu: Vec<f32>,
    pub(crate) history_x: Vec<f32>,
    pub(crate) history_display_range: Option<(u64, u64)>,
    pub(crate) history_max: f32,
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) history_chart_bottom_y: f32,
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) history_stats_top_y: f32,
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) history_stats_bottom_y: f32,
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) history_top_row_y: f32,
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) history_top_rects: [Rect; 5],
    pub(crate) history_point_key: Option<(u64, usize)>,
    pub history_plot: Rect,
    pub history_window_7d: bool,
    pub history_metric: HistoryMetric,
    pub history_view_mode: HistoryViewMode,
    pub history_zoom_range: Option<(u64, u64)>,
    pub history_pinned_idx: Option<usize>,
    pub watch_selected_prog: usize,
    pub watch_selected_run: usize,
    pub watch_compare_run: Option<usize>,
    pub watch_metric: WatchMetric,
    #[allow(dead_code)]
    pub(crate) watch_series: Vec<f32>,
    #[allow(dead_code)]
    pub(crate) watch_program_key: Arc<str>,
    #[allow(dead_code)]
    pub(crate) watch_run_times: Vec<String>,
    #[allow(dead_code)]
    pub(crate) watch_cache_key: Option<(u64, u32, i64, WatchMetric, u64)>,
    #[allow(dead_code)]
    pub(crate) watch_revision: u64,
    pub col_menu_open: bool,
    pub(crate) col_menu_anchor: Rect,
    pub show_col_status: bool,
    pub show_col_gpu: bool,
    pub show_col_disk: bool,
    pub show_col_net: bool,
    pub show_col_threads: bool,
    pub col_picker_open: bool,
    pub proc_extra_cols: u32,
    pub drawer_width: f32,
    pub run_modal_open: bool,
    pub run_input: String,
    pub run_as_admin: bool,
    pub palette_open: bool,
    pub palette_input: String,
    pub palette_selected: usize,
    pub leak_detection_enabled: bool,
    pub leak_ignored_processes: Vec<String>,
    pub hover_pause_sort: bool,
    pub byte_unit: ByteUnit,
    pub(crate) hover_sort_paused: bool,
    pub(crate) delete_confirm: Option<DeleteConfirmTarget>,
    pub icon_cache: IconCache,
    pub(crate) painter: Painter,
    pub(crate) fmt_buf: String,
    pub(crate) label_buf: String,
    pub(crate) context_titles: String,
    pub(crate) hit_regions: Vec<HitRegion>,
    pub(crate) dbl_regions: Vec<DoubleClickRegion>,
    pub(crate) rclick_regions: Vec<RClickRegion>,
    pub(crate) text_input_rects: Vec<Rect>,
    pub(crate) pending_icons: Vec<String>,
    pub(crate) pending_icon_set: HashSet<String>,
    pub(crate) icon_key: String,
    pub(crate) proc_cache_key:
        Option<(u64, ViewMode, ProcessFilter, SortColumn, bool, bool, String)>,
    pub(crate) proc_expanded_groups: HashSet<String>,
    pub(crate) proc_collapsed_nodes: HashSet<(u32, i64)>,
    pub(crate) proc_collapsed_categories: [bool; 3],
    pub(crate) proc_leak_filter: bool,
    proc_anomaly_timestamp: u64,
    pub(crate) cached_proc_items: Vec<ProcessListItem>,
    pub(crate) subbar_counts_key: Option<u64>,
    pub(crate) cached_subbar_counts: (bool, usize, usize, usize, usize, usize),
    pub(crate) startup_exes: Vec<String>,
    pub(crate) startup_enabled: usize,
    pub(crate) process_indices: HashMap<u32, usize>,
    pub(crate) process_index_rev: u64,
    pub selected_cpu_core: usize,
    pub anomaly_banner_dismissed_count: usize,
    pub(crate) layout_cache_key: Option<(u32, u32)>,
    shell_layout: ShellLayout,
    pub(crate) cached_shell_layout: (Rect, Rect, Rect),
    pub(crate) last_hover_action: UiAction,
    pub(crate) last_hover_row: Option<isize>,
    pub(crate) selected_row_key: Option<(u64, Option<(u32, i64)>)>,
    pub(crate) selected_row_index: Option<usize>,
    pub(crate) header_rect: Rect,
    pub(crate) search_rect: Rect,
    pub(crate) search_text_rect: Rect,
    pub(crate) search_text_overflow: Cell<f32>,
    #[cfg(test)]
    pub(crate) header_control_rects: Vec<Rect>,
    #[cfg(test)]
    pub(crate) sidebar_nav_rects: Vec<(ActiveTab, Rect, Rect)>,
    #[cfg(test)]
    pub(crate) net_stats_bottom_y: f32,
    #[cfg(test)]
    pub(crate) net_adapter_panel_y: f32,
    pub(crate) col_widths: [[Option<f32>; 8]; 5],
    pub(crate) col_dividers: Vec<ColDivider>,
    pub(crate) drawer_edge_x: Option<(f32, f32, f32)>,
    pub(crate) drawer_panel_rect: Rect,
    pub(crate) resize_drag: Option<ResizeDrag>,
    pub(crate) drawer_scroll: ScrollState,
    pub(crate) context_menu: ContextMenuState,
    pub(crate) context_menu_scroll: f32,
    pub window_focused: bool,
    pub window_spy_active: bool,
    pub(crate) active_ime_pos: Cell<Option<(f32, f32)>>,
    pub history_hover_idx: Option<usize>,
    pub drawer_open: bool,
    pub(crate) drawer_progress: f32,
    pub(crate) dock_progress: f32,
    pub(crate) modal_progress: f32,
    pub(crate) palette_progress: f32,
    pub(crate) menu_progress: f32,
    pub(crate) toast_alpha: f32,
    pub(crate) toast_hold_ticks: u16,
    toast_is_alert: bool,
    pub(crate) nav_indicator_y: Option<f32>,
    pub(crate) dtab_indicator_x: f32,
    pub(crate) cpu_seg_x: f32,
    pub(crate) mem_seg_x: f32,
    pub(crate) history_seg_x: f32,
    pub(crate) filter_underline_x: Option<f32>,
    pub(crate) filter_underline_w: Option<f32>,
    pub(crate) filter_underline_target: (f32, f32),
    pub(crate) settings_anchor_x: Option<f32>,
    pub(crate) settings_anchor_target: f32,
    pub(crate) anim_kpi_pct: [f32; 5],
    pub(crate) kpi_pct_targets: [f32; 5],
    pub(crate) anim_mem_comp: [f32; 3],
    pub(crate) mem_comp_targets: [f32; 3],
    pub(crate) mem_comp_initialized: bool,
    pub(crate) mem_comp_rect: Rect,
    pub(crate) heatmap_cells: Vec<Rect>,
    pub(crate) switch_anims: HashMap<u64, SwitchAnimState>,
    pub(crate) switch_anim_gen: u64,
    pub(crate) tab_fade: f32,
    pub(crate) last_tick: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SwitchAnimState {
    pub pos: f32,
    pub target: f32,
    pub last_gen: u64,
}

fn switch_anim_key(action: &UiAction) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::mem::discriminant(action).hash(&mut hasher);
    match action {
        UiAction::ToggleStartup(id) => id.hash(&mut hasher),
        UiAction::ToggleFloatingPillMetric(bit) => bit.hash(&mut hasher),
        _ => {}
    }
    hasher.finish()
}

pub(crate) const SIDEBAR_W: f32 = 160.0;
pub(crate) const HEADER_H: f32 = 48.0;
pub(crate) const PAGE_HEADER_H: f32 = 62.0;
pub(crate) const KPI_H: f32 = 80.0;
pub(crate) const SUBBAR_H: f32 = 40.0;
pub(crate) const COLHDR_H: f32 = 30.0;
pub(crate) const DRAWER_W: f32 = 380.0;

#[inline]
pub(crate) fn safe_clamp(val: f32, lo: f32, hi: f32) -> f32 {
    if hi <= lo { lo } else { val.clamp(lo, hi) }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ColSide {
    col_idx: usize,
    default_w: f32,
    min_w: f32,
    max_w: f32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ColSideDrag {
    col_idx: usize,
    start_w: f32,
    min_w: f32,
    max_w: f32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ColDivider {
    x: f32,
    y0: f32,
    y1: f32,
    table_id: u8,
    left: Option<ColSide>,
    right: Option<ColSide>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ResizeDrag {
    Column {
        table_id: u8,
        start_x: f32,
        left: Option<ColSideDrag>,
        right: Option<ColSideDrag>,
    },
    Drawer {
        start_x: f32,
        start_w: f32,
    },
}
pub(crate) const MENU_W: f32 = 216.0;
pub(crate) const SUBMENU_W: f32 = 224.0;
pub(crate) const MENU_ITEM_H: f32 = 30.0;
pub(crate) const MENU_SUBHEADER_H: f32 = 22.0;
const MENU_SEP_H: f32 = 7.0;
const MENU_PAD: f32 = 6.0;
const MENU_MARGIN: f32 = 8.0;
const SUBMENU_GAP: f32 = 4.0;

impl VeltUi {
    pub fn new(dpi: u32) -> windows_core::Result<Self> {
        Self::new_with_font_scale(dpi, 100)
    }

    pub fn new_with_font_scale(dpi: u32, font_scale_pct: u8) -> windows_core::Result<Self> {
        let clamped_scale = match font_scale_pct {
            95 | 100 | 110 => font_scale_pct,
            _ => 100,
        };
        let defaults = velt_core::VeltSettings::default();
        Ok(Self {
            shell_layout: ShellLayout,
            perf_text_key: None,
            perf_cards: None,
            perf_text: None,
            process_time_key: None,
            process_time_text: String::new(),
            palette_cache: RefCell::new((u64::MAX, String::new(), Arc::from([]), false)),
            kpi_key: None,
            kpi_text: std::array::from_fn(|_| (String::new(), String::new())),
            theme: Theme::light(),
            active_tab: ActiveTab::Processes,
            ai: None,
            ai_armed: None,
            page_generation: 0,
            active_metric: PerfMetric::Cpu,
            cpu_grid_mode: false,
            perf_compact: false,
            perf_chart_rect: Rect::default(),
            cpu_grid: tabs::performance::CpuGrid::default(),
            focused_input: FocusedInput::None,
            search_caret: 0,
            search_sel_anchor: None,
            search_dragging: false,
            text_selected_all: false,
            list_scroll: ScrollState::default(),
            process_hscroll: Default::default(),
            watch_hscroll: Default::default(),
            perf_nav_scroll: ScrollState::default(),
            hover_pos: (-1.0, -1.0),
            mouse_down: false,
            width: 1240.0,
            is_maximized: false,
            height: 780.0,
            status_toast: None,
            overlay: Default::default(),
            ax_feed: None,
            pending_alerts: VecDeque::with_capacity(64),
            toast_target: None,
            anomaly_hover_text: String::with_capacity(512),
            selected_detail: None,
            detail_loading: false,
            detail_notice: None,
            handles_notice: None,
            selected_env: None,
            selected_trust: None,
            close_modal_open: false,
            close_modal_remember: false,
            selected_threads: Vec::new(),
            selected_handles: Vec::new(),
            selected_modules: Vec::new(),
            startups: Vec::new(),
            startup_id_keys: Vec::new(),
            is_elevated: false,
            close_behavior: CloseBehavior::Ask,
            esc_closes_window: true,
            toggle_window_hotkey: None,
            toggle_pill_hotkey: None,
            memory_clean_hotkey: None,
            hunter_hotkey: None,
            hotkey_recording: false,
            hotkey_recording_slot: None,
            hotkey_error: None,
            settings_warning: None,
            settings_search: String::new(),
            pill_preview_dark: false,
            floating_pill_enabled: false,
            floating_pill_metrics: velt_core::MonitorMetrics::DEFAULT_FLOATING,
            floating_pill_style: 0,
            floating_pill_surface: velt_core::PillSurface::FollowTheme,
            floating_pill_opacity: 100,
            floating_pill_show_bars: true,
            floating_pill_dblclick: velt_core::PillDoubleClickAction::OpenMain,
            floating_pill_locked: false,
            floating_pill_snap_edge: true,
            floating_pill_auto_hide_fullscreen: true,
            pill_click_through: false,
            cpu_alert_threshold: 85,
            mem_alert_threshold: 85,
            fullscreen_throttle_sampling: true,
            fullscreen_silence_alerts: true,
            launch_at_startup: AutostartState::Unknown(String::new()),
            taskmgr_takeover: false,
            always_on_top: false,
            trim_on_tray_hide: true,
            default_tab: 0,
            tray_icon_style: defaults.tray_icon_style,
            settings_category: 0,
            permission_status_rect: None,
            permission_focus: None,
            #[cfg(test)]
            settings_row_bounds: Default::default(),
            font_scale_pct: clamped_scale,
            sample_interval_ms: 1000,
            cpu_use_utility: false,
            mem_clean_deep: false,
            mem_targets: MemoryCleanTargets::gentle(),
            memory_overview: MemoryOverview::default(),
            mem_clean_logs: Vec::new(),
            mem_session_freed_bytes: 0,
            mem_last_freed_bytes: None,
            last_mem_clean_summary: None,
            auto_clean_mem_threshold: None,
            auto_clean_interval_mins: None,
            history_points: Arc::from([]),
            history_cache_key: None,
            history_revision: 0,
            history_start: 0,
            history_end: 0,
            history_summary: Default::default(),
            history_cpu: Vec::new(),
            history_x: Vec::new(),
            history_display_range: None,
            history_max: 100.0,
            #[cfg(test)]
            history_chart_bottom_y: 0.0,
            #[cfg(test)]
            history_stats_top_y: 0.0,
            #[cfg(test)]
            history_stats_bottom_y: 0.0,
            #[cfg(test)]
            history_top_row_y: 0.0,
            #[cfg(test)]
            history_top_rects: [Rect::default(); 5],
            history_point_key: None,
            history_plot: Rect::default(),
            history_window_7d: false,
            history_metric: HistoryMetric::Cpu,
            history_view_mode: HistoryViewMode::System,
            history_zoom_range: None,
            history_pinned_idx: None,
            watch_selected_prog: 0,
            watch_selected_run: 0,
            watch_compare_run: None,
            watch_metric: WatchMetric::Cpu,
            watch_series: Vec::new(),
            watch_program_key: Arc::from(""),
            watch_run_times: Vec::new(),
            watch_cache_key: None,
            watch_revision: 0,
            col_menu_open: false,
            col_menu_anchor: Rect::default(),
            show_col_status: true,
            show_col_gpu: defaults.proc_col_gpu,
            show_col_disk: true,
            show_col_net: defaults.proc_col_net,
            show_col_threads: false,
            col_picker_open: false,
            proc_extra_cols: 0,
            drawer_width: DRAWER_W,
            run_modal_open: false,
            run_input: String::new(),
            run_as_admin: false,
            palette_open: false,
            palette_input: String::new(),
            palette_selected: 0,
            leak_detection_enabled: true,
            leak_ignored_processes: Vec::new(),
            hover_pause_sort: true,
            byte_unit: ByteUnit::Legacy,
            hover_sort_paused: false,
            delete_confirm: None,
            icon_cache: IconCache::new(),
            painter: Painter::new(dpi, clamped_scale)?,
            fmt_buf: String::with_capacity(256),
            label_buf: String::with_capacity(256),
            context_titles: String::with_capacity(2048),
            hit_regions: Vec::with_capacity(180),
            dbl_regions: Vec::with_capacity(64),
            rclick_regions: Vec::with_capacity(64),
            text_input_rects: Vec::with_capacity(8),
            pending_icons: Vec::new(),
            pending_icon_set: HashSet::new(),
            icon_key: String::with_capacity(260),
            proc_cache_key: None,
            proc_expanded_groups: HashSet::new(),
            proc_collapsed_nodes: HashSet::new(),
            proc_collapsed_categories: [false; 3],
            proc_leak_filter: false,
            proc_anomaly_timestamp: 0,
            cached_proc_items: Vec::new(),
            subbar_counts_key: None,
            cached_subbar_counts: (false, 0, 0, 0, 0, 0),
            startup_exes: Vec::new(),
            startup_enabled: 0,
            process_indices: HashMap::new(),
            process_index_rev: u64::MAX,
            selected_cpu_core: 0,
            anomaly_banner_dismissed_count: 0,
            layout_cache_key: None,
            cached_shell_layout: (Rect::default(), Rect::default(), Rect::default()),
            last_hover_action: UiAction::None,
            last_hover_row: None,
            selected_row_key: None,
            selected_row_index: None,
            header_rect: Rect::default(),
            search_rect: Rect::default(),
            search_text_rect: Rect::default(),
            search_text_overflow: Cell::new(0.0),
            #[cfg(test)]
            header_control_rects: Vec::new(),
            #[cfg(test)]
            sidebar_nav_rects: Vec::with_capacity(9),
            #[cfg(test)]
            net_stats_bottom_y: 0.0,
            #[cfg(test)]
            net_adapter_panel_y: 0.0,
            col_widths: [[None; 8]; 5],
            col_dividers: Vec::with_capacity(24),
            drawer_edge_x: None,
            drawer_panel_rect: Rect::default(),
            resize_drag: None,
            drawer_scroll: ScrollState::default(),
            context_menu: ContextMenuState::default(),
            context_menu_scroll: 0.0,
            window_focused: true,
            window_spy_active: false,
            active_ime_pos: Cell::new(None),
            history_hover_idx: None,
            drawer_open: false,
            drawer_progress: 0.0,
            dock_progress: 0.0,
            modal_progress: 0.0,
            palette_progress: 0.0,
            menu_progress: 0.0,
            toast_alpha: 0.0,
            toast_hold_ticks: 0,
            toast_is_alert: false,
            nav_indicator_y: None,
            dtab_indicator_x: 0.0,
            cpu_seg_x: 0.0,
            mem_seg_x: 0.0,
            history_seg_x: 0.0,
            filter_underline_x: None,
            filter_underline_w: None,
            filter_underline_target: (0.0, 0.0),
            settings_anchor_x: None,
            settings_anchor_target: 0.0,
            anim_kpi_pct: [0.0; 5],
            kpi_pct_targets: [0.0; 5],
            anim_mem_comp: [0.0; 3],
            mem_comp_targets: [0.0; 3],
            mem_comp_initialized: false,
            mem_comp_rect: Rect::default(),
            heatmap_cells: Vec::new(),
            switch_anims: HashMap::with_capacity(64),
            switch_anim_gen: 0,
            tab_fade: 1.0,
            last_tick: None,
            caret_visible: true,
        })
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        self.painter.set_dpi(dpi);
    }

    pub fn set_active_tab(&mut self, tab: ActiveTab) {
        if self.active_tab == tab {
            return;
        }
        self.set_perf_compact(false);
        if self.active_tab == ActiveTab::Settings || tab == ActiveTab::Settings {
            // The footer is a separate group, not a stop on the main animated rail.
            self.nav_indicator_y = None;
        }
        self.active_tab = tab;
        self.hotkey_recording = false;
        self.page_generation = self.page_generation.wrapping_add(1);
        self.clear_text_focus();
        self.col_menu_open = false;
        self.release_inactive_tab_data();
        self.close_context_menu();
        self.hit_regions.clear();
        self.dbl_regions.clear();
        self.rclick_regions.clear();
    }

    /// Whether only the selected live performance graph is shown.
    pub fn perf_compact(&self) -> bool {
        self.perf_compact
    }

    /// Switches the live performance shell without changing the resource or CPU view.
    #[inline(never)]
    pub fn set_perf_compact(&mut self, compact: bool) {
        self.perf_compact = compact
            && self.active_tab == ActiveTab::Performance
            && self.active_metric != PerfMetric::History;
        self.clear_text_focus();
        self.reset_scroll();
        self.perf_nav_scroll = ScrollState::default();
        self.layout_cache_key = None;
        self.hit_regions.clear();
        self.dbl_regions.clear();
    }

    pub fn begin_hotkey_recording(&mut self) {
        self.begin_hotkey_recording_slot(2);
    }

    pub fn begin_hotkey_recording_slot(&mut self, slot: u8) {
        self.clear_text_focus();
        self.hotkey_recording = true;
        self.hotkey_recording_slot = Some(slot.min(3));
        self.hotkey_error = None;
    }

    /// Consumes recorder keys; only a valid chord finishes recording.
    pub fn record_hotkey(&mut self, vk: u16, modifiers: u8) -> Option<velt_core::HotkeyConfig> {
        if !self.hotkey_recording {
            return None;
        }
        if vk == 0x1B {
            self.hotkey_recording = false;
            self.hotkey_recording_slot = None;
            self.hotkey_error = None;
            return None;
        }
        if matches!(vk, 0x10..=0x12 | 0x5B..=0x5C | 0xA0..=0xA5) {
            return None;
        }
        let hotkey = velt_core::HotkeyConfig::new(modifiers, vk);
        if hotkey.is_some() {
            self.hotkey_recording = false;
            self.hotkey_error = None;
        } else {
            self.hotkey_error = Some("请同时按 Ctrl、Alt、Shift 或 Win");
        }
        hotkey
    }

    pub fn clear_text_focus(&mut self) {
        self.permission_focus = None;
        self.focused_input = FocusedInput::None;
        self.search_dragging = false;
        self.search_sel_anchor = None;
        self.text_selected_all = false;
    }

    pub fn is_input_focused(&self, input: FocusedInput) -> bool {
        self.focused_input == input
    }

    pub fn any_input_focused(&self) -> bool {
        self.focused_input != FocusedInput::None
    }

    pub fn set_focused_input(&mut self, input: FocusedInput) {
        self.permission_focus = None;
        self.focused_input = input;
        if input != FocusedInput::Search {
            self.search_dragging = false;
            self.search_sel_anchor = None;
        }
        self.text_selected_all = false;
    }

    fn release_inactive_tab_data(&mut self) {
        if self.active_tab != ActiveTab::Processes {
            self.cached_proc_items = Vec::new();
            self.proc_cache_key = None;
            self.selected_detail = None;
            self.selected_env = None;
            self.selected_trust = None;
            self.selected_threads = Vec::new();
            self.selected_handles = Vec::new();
            self.selected_modules = Vec::new();
        }
        if self.active_tab != ActiveTab::Startup {
            self.startups = Vec::new();
            self.startup_id_keys = Vec::new();
            self.startup_exes = Vec::new();
            self.startup_enabled = 0;
        }
        if self.active_tab != ActiveTab::Performance {
            self.clear_history();
        }
    }

    /// Releases on-demand history and heatmap buffers when leaving the history view or hiding.
    pub fn clear_history(&mut self) {
        if !self.history_points.is_empty() {
            self.history_points = Arc::from([]);
        }
        self.history_cpu.clear();
        self.history_cpu.shrink_to_fit();
        self.history_x.clear();
        self.history_x.shrink_to_fit();
        self.perf_text_key = None;
    }

    pub fn set_history(&mut self, points: Arc<[HistoryPoint]>) {
        self.history_points = points;
        self.history_cache_key = None;
    }

    pub fn set_startups(&mut self, items: Vec<StartupItem>) {
        if self.context_menu.open
            && let Some(ContextAnchor::StartupId(id)) = &self.context_menu.anchor
            && !items.iter().any(|item| &item.id == id)
        {
            self.close_context_menu();
            self.show_toast("目标启动项已不存在，已取消菜单");
        }
        self.startup_exes = items
            .iter()
            .map(|item| extract_exe_from_cmd(&item.command))
            .collect();
        self.startup_enabled = items.iter().filter(|item| item.enabled).count();
        self.startup_id_keys = items
            .iter()
            .map(|item| Arc::from(item.id.as_str()))
            .collect();
        self.startups = items;
    }

    pub fn adjacent_process(
        &mut self,
        state: &AppState,
        previous: bool,
    ) -> Option<(usize, (u32, i64))> {
        if self.active_tab != ActiveTab::Processes {
            return None;
        }
        self.prepare_process_items(state);
        let mut rows = self
            .cached_proc_items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                item.focus_key(state.mode).map(|identity| (index, identity))
            });
        let candidate = if let Some(identity) = state.selected_process {
            let mut seen = None;
            let mut selected = None;
            while let Some(current) = rows.next() {
                if current.1 == identity {
                    selected = Some(if previous {
                        seen.unwrap_or(current)
                    } else {
                        rows.next().unwrap_or(current)
                    });
                    break;
                }
                seen = Some(current);
            }
            selected?
        } else if previous {
            rows.next_back()?
        } else {
            rows.next()?
        };
        state.is_process_live(candidate.1).then_some(candidate)
    }

    pub fn needs_ports(&self, _state: &AppState) -> bool {
        false
    }

    fn prepare_process_items(&mut self, state: &AppState) {
        if self.active_tab != ActiveTab::Processes {
            return;
        }
        let same_view_params = self.proc_expanded_groups == state.expanded_groups
            && self.proc_collapsed_nodes == state.collapsed_tree_pids
            && self.proc_collapsed_categories == state.collapsed_categories
            && self.proc_leak_filter == state.leak_filter_only
            && self.proc_cache_key.as_ref().is_some_and(|k| {
                (k.1, k.2, k.3, k.4, k.5, k.6.as_str())
                    == (
                        state.mode,
                        state.filter,
                        state.sort,
                        state.sort_asc,
                        state.tree_view,
                        state.search_query.as_str(),
                    )
            });
        let now_hover_paused = self.is_process_hover_sort_paused();
        if self.hover_sort_paused && !now_hover_paused {
            self.proc_cache_key = None;
        }
        if same_view_params
            && (!state.leak_filter_only
                || self.proc_anomaly_timestamp == state.leak_detector.timestamp_ms())
            && self
                .proc_cache_key
                .as_ref()
                .is_some_and(|k| k.0 == state.view_rev)
        {
            self.hover_sort_paused = now_hover_paused;
            return;
        }
        let stride = self.row_height() + 1.0;
        let top_idx = (self.list_scroll.target / stride).floor().max(0.0) as usize;
        let anchor =
            if same_view_params && self.list_scroll.target > 0.5 && !self.list_scroll.dragging {
                self.cached_proc_items.get(top_idx).map(|item| {
                    if let Some(hdr) = item.category_header {
                        (Some(hdr.category), 0, 0, false)
                    } else {
                        (
                            None,
                            item.row.pid,
                            item.row.create_time,
                            item.is_group_child,
                        )
                    }
                })
            } else {
                None
            };
        let key = (
            state.view_rev,
            state.mode,
            state.filter,
            state.sort,
            state.sort_asc,
            state.tree_view,
            state.search_query.clone(),
        );
        let mut next_items = state.visible_process_items();
        next_items.retain(|item| item.category_header.is_none() && !item.is_group_child);
        if same_view_params && now_hover_paused && !self.cached_proc_items.is_empty() {
            velt_state::stabilize_process_list_order(&self.cached_proc_items, &mut next_items);
        }
        self.hover_sort_paused = now_hover_paused;
        if let Some((cat, pid, create_time, is_child)) = anchor
            && let Some(new_idx) = next_items.iter().position(|item| {
                if let Some(c) = cat {
                    item.category_header.is_some_and(|h| h.category == c)
                } else {
                    item.category_header.is_none()
                        && item.row.pid == pid
                        && item.row.create_time == create_time
                        && item.is_group_child == is_child
                }
            })
            && new_idx != top_idx
        {
            let max_scroll =
                (next_items.len() as f32 * stride + 8.0 - self.list_scroll.viewport.h).max(0.0);
            let delta = (new_idx as f32 - top_idx as f32) * stride;
            self.list_scroll.target = (self.list_scroll.target + delta).clamp(0.0, max_scroll);
            self.list_scroll.offset = (self.list_scroll.offset + delta).clamp(0.0, max_scroll);
        }
        self.cached_proc_items = next_items;
        self.selected_row_key = None;
        self.proc_cache_key = Some(key);
        if self.proc_expanded_groups != state.expanded_groups {
            self.proc_expanded_groups.clone_from(&state.expanded_groups);
        }
        if self.proc_collapsed_nodes != state.collapsed_tree_pids {
            self.proc_collapsed_nodes
                .clone_from(&state.collapsed_tree_pids);
        }
        self.proc_collapsed_categories = state.collapsed_categories;
        self.proc_leak_filter = state.leak_filter_only;
        self.proc_anomaly_timestamp = state.leak_detector.timestamp_ms();
    }

    pub fn resize(&mut self, phys_w: u32, phys_h: u32, dpi: u32) {
        let scale = (dpi.max(96) as f32) / 96.0;
        self.width = (phys_w as f32 / scale).max(1.0);
        let height = (phys_h as f32 / scale).max(1.0);
        if self.height.round() != height.round() {
            self.nav_indicator_y = None;
        }
        self.height = height;
        self.painter.resize(phys_w, phys_h);
    }

    pub fn release_gpu_resources(&mut self) {
        self.painter.release_gpu_resources();
        self.proc_cache_key = None;
        self.perf_text_key = None;
        self.history_cache_key = None;
        self.history_point_key = None;
    }

    /// Cold-path cleanup when hiding the window to the tray: releases GPU resources and
    /// rebuildable UI caches so background resident memory stays minimal.
    pub fn trim_for_tray_hide(&mut self) {
        self.painter.trim_caches();
        self.icon_cache.clear();
        self.clear_history();
        self.fmt_buf.clear();
        self.fmt_buf.shrink_to(256);
        self.label_buf.clear();
        self.label_buf.shrink_to(256);
        self.context_titles.clear();
        self.context_titles.shrink_to(2048);
        self.hit_regions.clear();
        self.hit_regions.shrink_to_fit();
        self.dbl_regions.clear();
        self.dbl_regions.shrink_to_fit();
        self.rclick_regions.clear();
        self.rclick_regions.shrink_to_fit();
        self.text_input_rects.clear();
        self.text_input_rects.shrink_to_fit();
        self.cached_proc_items.clear();
        self.cached_proc_items.shrink_to_fit();
        self.proc_cache_key = None;
        self.perf_text_key = None;
    }

    pub fn discard_resources(&mut self) {
        self.painter.discard_resources();
        self.fmt_buf.clear();
        self.fmt_buf.shrink_to(256);
        self.context_titles.clear();
        self.context_titles.shrink_to(2048);
        self.hit_regions.clear();
        self.dbl_regions.clear();
        self.rclick_regions.clear();
        self.text_input_rects.clear();
        self.cached_proc_items.clear();
        self.cached_proc_items.shrink_to_fit();
        self.proc_cache_key = None;
    }

    pub fn set_render_preference(&mut self, pref: RenderPreference) {
        self.painter.set_render_preference(pref);
    }

    pub fn row_height(&self) -> f32 {
        34.0
    }

    pub fn set_font_scale_pct(&mut self, pct: u8) {
        let clamped = match pct {
            95 | 100 | 110 => pct,
            _ => 100,
        };
        self.font_scale_pct = clamped;
        self.painter.set_font_scale(clamped);
    }

    pub fn toggle_software_render(&mut self) {
        self.painter.toggle_software();
    }

    pub fn show_toast(&mut self, msg: impl Into<String>) {
        if self.toast_is_alert
            && let Some(alert) = self.status_toast.take()
        {
            if self.pending_alerts.len() == 64 {
                self.pending_alerts.pop_back();
            }
            self.pending_alerts
                .push_front((alert, self.toast_target.take()));
        }
        self.toast_is_alert = false;
        self.toast_target = None;
        let msg = msg.into();
        self.remember_message(&msg);
        self.status_toast = Some(msg);
        self.toast_alpha = 1.0;
        self.toast_hold_ticks = 110;
    }

    /// Keeps simultaneous rule alerts visible one at a time.
    pub fn queue_alert(&mut self, message: String) {
        self.queue_targeted_alert(message, None);
    }

    pub fn queue_anomaly_alert(&mut self, event: velt_state::AnomalyEvent) {
        let a = event.anomaly;
        self.queue_targeted_alert(
            format!("{} · PID {} · 查看", a.kind.label(), a.key.pid),
            Some((a.key, a.kind)),
        );
    }

    fn queue_targeted_alert(
        &mut self,
        message: String,
        target: Option<(velt_core::ProcessKey, velt_state::AnomalyKind)>,
    ) {
        if self.status_toast.is_none() && self.pending_alerts.is_empty() {
            self.show_toast(message);
            self.toast_target = target;
            self.toast_is_alert = true;
        } else {
            if self.pending_alerts.len() == 64 {
                self.pending_alerts.pop_front();
            }
            self.pending_alerts.push_back((message, target));
        }
    }

    pub fn sync_anomaly_notifications(&mut self, detector: &velt_state::AnomalyDetector) {
        let active = |(key, kind)| detector.alerts_for(key).any(|a| a.kind == kind && !a.muted);
        self.pending_alerts
            .retain(|(_, target)| target.is_none_or(active));
        if self.toast_target.is_some_and(|key| !active(key)) {
            self.clear_toast();
        }
    }

    pub fn dismiss_anomaly_notifications(&mut self, key: velt_core::ProcessKey) {
        self.pending_alerts
            .retain(|(_, target)| target.is_none_or(|(target_key, _)| target_key != key));
        if self
            .toast_target
            .is_some_and(|(target_key, _)| target_key == key)
        {
            self.clear_toast();
        }
    }

    pub fn clear_toast(&mut self) {
        self.toast_target = None;
        self.toast_is_alert = false;
        self.status_toast = None;
        self.toast_alpha = 0.0;
        self.toast_hold_ticks = 0;
    }

    pub fn is_context_menu_open(&self) -> bool {
        self.context_menu.open
    }

    pub fn close_context_menu(&mut self) {
        self.overlay.menu = None;
        self.overlay.submenu = None;
        self.context_menu.open = false;
        self.context_menu.anchor = None;
        self.context_menu.active_submenu = None;
        self.context_menu.submenu_rect = None;
        self.context_menu_scroll = 0.0;
        self.context_menu.submenu_scroll_y = 0.0;
        self.context_menu.submenu_anchor = None;
    }

    pub fn open_context_submenu(&mut self, idx: usize) -> bool {
        if !self.context_menu.open {
            return false;
        }
        let valid = self
            .context_menu
            .items
            .get(idx)
            .is_some_and(|item| item.enabled && !item.submenu.is_empty());
        if !valid {
            return false;
        }
        if self.context_menu.active_submenu != Some(idx) {
            self.context_menu.submenu_scroll_y = 0.0;
            self.context_menu.submenu_anchor = None;
        }
        self.context_menu.active_submenu = Some(idx);
        let alpha = self.menu_progress.clamp(0.0, 1.0);
        let (main_r, _, _) = self
            .context_menu
            .compute_main_rect(self.width, self.height, alpha);
        if let Some(parent_r) = self.context_menu.parent_item_rect(
            idx,
            self.width,
            self.height,
            self.context_menu_scroll,
            alpha,
        ) {
            let (sub_r, _) = ContextMenuState::compute_submenu_rect(
                main_r,
                parent_r,
                &self.context_menu.items[idx].submenu,
                self.width,
                self.height,
            );
            self.context_menu.submenu_rect = Some(sub_r);
        }
        true
    }

    pub fn context_process_instance(&self) -> Option<(u32, i64)> {
        if !self.context_menu.open {
            return None;
        }
        match self.context_menu.anchor {
            Some(ContextAnchor::ProcessPid(pid, created)) => Some((pid, created)),
            _ => None,
        }
    }

    pub(crate) fn is_context_startup(&self, id: &str) -> bool {
        self.context_menu.open
            && matches!(&self.context_menu.anchor, Some(ContextAnchor::StartupId(s)) if s == id)
    }

    pub(crate) fn draw_row_accent(&self, rr: Rect) {
        self.painter
            .fill_rounded_rect(rr, 6.0, &self.theme.accent_soft);
    }

    #[inline(never)]
    pub(crate) fn begin_virtual_table(
        &mut self,
        body: Rect,
        list_y: f32,
        total_rows: usize,
    ) -> components::table::VisibleRows {
        let row_h = self.row_height();
        let stride = row_h + 1.0;
        let viewport = Rect::new(body.x, list_y, body.w, (body.y + body.h - list_y).max(1.0));
        self.list_scroll.viewport = viewport;
        self.list_scroll.content_h = total_rows as f32 * stride + 8.0;
        self.clamp_list_scroll(viewport.h, self.list_scroll.content_h);
        components::table::VisibleRows::from_scroll(
            viewport,
            body.y + body.h,
            row_h,
            self.list_scroll.offset,
        )
    }

    pub fn reset_scroll(&mut self) {
        self.list_scroll.offset = 0.0;
        self.list_scroll.target = 0.0;
    }

    pub fn set_settings_category(&mut self, idx: usize) {
        self.hotkey_recording = false;
        self.settings_category = idx.min(tabs::settings::SETTINGS_CATEGORIES.len() - 1);
        self.clear_text_focus();
        self.reset_scroll();
    }

    pub fn scroll_to_pid(&mut self, state: &AppState, pid: u32) {
        self.prepare_process_items(state);
        if let Some(idx) = self.cached_proc_items.iter().position(|item| {
            item.focus_key(state.mode)
                .is_some_and(|key| key.0 == pid && Some(key) == state.selected_process)
        }) {
            let stride = self.row_height() + 1.0;
            let view_h = self.list_scroll.viewport.h.max(200.0);
            let y = (idx as f32 * stride - view_h * 0.35).max(0.0);
            self.list_scroll.offset = y;
            self.list_scroll.target = y;
        }
    }

    pub fn reset_drawer_scroll(&mut self) {
        self.drawer_scroll.offset = 0.0;
        self.drawer_scroll.target = 0.0;
    }

    pub fn trigger_tab_fade(&mut self) {
        self.tab_fade = 0.25;
    }

    pub fn is_text_input_at(&self, x: f32, y: f32) -> bool {
        self.text_input_rects.iter().any(|r| r.contains(x, y))
    }

    pub fn has_focused_text_input(&self) -> bool {
        self.palette_open
            || match self.focused_input {
                FocusedInput::None => false,
                FocusedInput::RunInput => self.run_modal_open,
                _ => true,
            }
    }

    pub fn focused_text_is_empty(&self, search_query: &str) -> bool {
        if self.palette_open {
            self.palette_input.is_empty()
        } else {
            match self.focused_input {
                FocusedInput::RunInput if self.run_modal_open => self.run_input.is_empty(),
                FocusedInput::SettingsSearch => self.settings_search.is_empty(),
                FocusedInput::Search => search_query.is_empty(),
                _ => true,
            }
        }
    }

    pub fn clear_focused_text(&mut self, search_query: &mut String) -> bool {
        self.text_selected_all = false;
        if self.palette_open {
            self.palette_input.clear();
            self.palette_selected = 0;
            true
        } else {
            match self.focused_input {
                FocusedInput::RunInput if self.run_modal_open => {
                    self.run_input.clear();
                    true
                }
                FocusedInput::SettingsSearch => {
                    self.settings_search.clear();
                    self.reset_scroll();
                    true
                }
                FocusedInput::Search => {
                    search_query.clear();
                    self.search_caret = 0;
                    self.search_sel_anchor = None;
                    self.reset_scroll();
                    true
                }
                _ => false,
            }
        }
    }

    pub fn delete_search_selection(&mut self, search_query: &mut String) -> bool {
        if self.focused_input != FocusedInput::Search {
            return false;
        }
        if text_input::delete_selection(
            search_query,
            &mut self.search_caret,
            &mut self.search_sel_anchor,
            &mut self.text_selected_all,
        ) {
            self.reset_scroll();
            true
        } else {
            false
        }
    }

    pub fn pop_char_focused_text(&mut self, search_query: &mut String) -> bool {
        if self.delete_search_selection(search_query) {
            return true;
        }
        if self.text_selected_all {
            return self.clear_focused_text(search_query);
        }
        if self.palette_open {
            self.palette_input.pop();
            self.palette_selected = 0;
            true
        } else {
            match self.focused_input {
                FocusedInput::RunInput if self.run_modal_open => {
                    self.run_input.pop();
                    true
                }
                FocusedInput::SettingsSearch => {
                    self.settings_search.pop();
                    self.reset_scroll();
                    true
                }
                FocusedInput::Search => {
                    text_input::pop_char_with_caret(
                        search_query,
                        &mut self.search_caret,
                        &mut self.search_sel_anchor,
                        &mut self.text_selected_all,
                    );
                    self.reset_scroll();
                    true
                }
                _ => false,
            }
        }
    }

    pub fn pop_word_focused_text(&mut self, search_query: &mut String) -> bool {
        if self.delete_search_selection(search_query) {
            return true;
        }
        if self.text_selected_all {
            return self.clear_focused_text(search_query);
        }
        if self.palette_open {
            pop_word_segment(&mut self.palette_input);
            self.palette_selected = 0;
            true
        } else {
            match self.focused_input {
                FocusedInput::RunInput if self.run_modal_open => {
                    pop_word_segment(&mut self.run_input);
                    true
                }
                FocusedInput::Search => {
                    if text_input::pop_word_with_caret(
                        search_query,
                        &mut self.search_caret,
                        &mut self.search_sel_anchor,
                        &mut self.text_selected_all,
                    ) {
                        self.reset_scroll();
                    }
                    true
                }
                _ => false,
            }
        }
    }

    pub fn insert_str_focused_text(&mut self, search_query: &mut String, text: &str) -> bool {
        if self.palette_open {
            if self.text_selected_all {
                self.palette_input.clear();
                self.text_selected_all = false;
            }
            self.palette_input.push_str(text);
            self.palette_selected = 0;
            true
        } else {
            match self.focused_input {
                FocusedInput::RunInput if self.run_modal_open => {
                    if self.text_selected_all {
                        self.run_input.clear();
                        self.text_selected_all = false;
                    }
                    self.run_input.push_str(text);
                    true
                }
                FocusedInput::SettingsSearch => {
                    if self.text_selected_all {
                        self.settings_search.clear();
                        self.text_selected_all = false;
                    }
                    self.settings_search.push_str(text);
                    self.reset_scroll();
                    true
                }
                FocusedInput::Search => {
                    text_input::insert_str_with_caret(
                        search_query,
                        &mut self.search_caret,
                        &mut self.search_sel_anchor,
                        &mut self.text_selected_all,
                        text,
                    );
                    self.reset_scroll();
                    true
                }
                _ => false,
            }
        }
    }

    pub fn insert_char_focused_text(&mut self, search_query: &mut String, ch: char) -> bool {
        if self.palette_open {
            if self.text_selected_all {
                self.palette_input.clear();
                self.text_selected_all = false;
            }
            self.palette_input.push(ch);
            self.palette_selected = 0;
            true
        } else {
            match self.focused_input {
                FocusedInput::RunInput if self.run_modal_open => {
                    if self.text_selected_all {
                        self.run_input.clear();
                        self.text_selected_all = false;
                    }
                    self.run_input.push(ch);
                    true
                }
                FocusedInput::SettingsSearch => {
                    if self.text_selected_all {
                        self.settings_search.clear();
                        self.text_selected_all = false;
                    }
                    self.settings_search.push(ch);
                    self.reset_scroll();
                    true
                }
                FocusedInput::Search => {
                    text_input::insert_char_with_caret(
                        search_query,
                        &mut self.search_caret,
                        &mut self.search_sel_anchor,
                        &mut self.text_selected_all,
                        ch,
                    );
                    self.reset_scroll();
                    true
                }
                _ => false,
            }
        }
    }

    pub fn delete_forward_search(&mut self, search_query: &mut String) -> bool {
        if self.focused_input != FocusedInput::Search {
            return false;
        }
        if text_input::delete_forward_with_caret(
            search_query,
            &mut self.search_caret,
            &mut self.search_sel_anchor,
            &mut self.text_selected_all,
        ) {
            self.reset_scroll();
            true
        } else {
            false
        }
    }

    pub fn move_search_caret(
        &mut self,
        search_query: &str,
        vk: u16,
        ctrl: bool,
        shift: bool,
    ) -> bool {
        text_input::move_caret_in_text(
            search_query,
            &mut self.search_caret,
            &mut self.search_sel_anchor,
            &mut self.text_selected_all,
            vk,
            ctrl,
            shift,
        )
    }

    pub fn has_text_focus(&self) -> bool {
        self.window_focused && self.has_focused_text_input()
    }

    pub fn reset_caret(&mut self) {
        self.caret_visible = true;
    }

    pub fn toggle_caret(&mut self) -> bool {
        if self.has_text_focus() {
            self.caret_visible = !self.caret_visible;
            true
        } else {
            self.caret_visible = false;
            false
        }
    }

    pub(crate) fn is_process_hover_sort_paused(&self) -> bool {
        self.hover_pause_sort
            && self.active_tab == ActiveTab::Processes
            && !self.any_overlay_open()
            && !self.col_menu_open
            && self.list_scroll.viewport.h > 1.0
            && self
                .list_scroll
                .viewport
                .contains(self.hover_pos.0, self.hover_pos.1)
    }

    pub fn any_overlay_open(&self) -> bool {
        self.run_modal_open
            || self.overlay.details.is_some()
            || self.col_picker_open
            || self.delete_confirm.is_some()
            || self.palette_open
            || self.context_menu.open
            || self.close_modal_open
    }

    pub fn open_close_modal(&mut self) {
        if !self.close_modal_open {
            self.overlay.close_return = Some((self.active_tab, self.focused_input));
        }
        self.overlay.close = None;
        self.overlay.confirm = None;
        self.context_menu.open = false;
        self.col_menu_open = false;
        self.clear_text_focus();
        self.hotkey_recording = false;
        self.hotkey_recording_slot = None;
        self.close_modal_open = true;
        self.close_modal_remember = false;
    }

    pub fn dismiss_close_modal(&mut self) {
        self.close_modal_open = false;
        self.close_modal_remember = false;
        let restore = self.overlay.close_return.take();
        if self.run_modal_open && !self.palette_open {
            self.set_focused_input(FocusedInput::RunInput);
        } else if let Some((tab, input)) = restore
            && tab == self.active_tab
            && !self.any_overlay_open()
            && input != FocusedInput::RunInput
        {
            self.set_focused_input(input);
        }
    }

    pub fn open_process_end_confirm(&mut self, preview: ProcessEndPreview) {
        self.close_context_menu();
        self.col_menu_open = false;
        self.reset_confirm_focus();
        self.delete_confirm = Some(DeleteConfirmTarget::Process(Arc::new(preview)));
    }

    pub fn open_delete_startup_confirm(&mut self, id: Arc<str>, name: Arc<str>, is_folder: bool) {
        self.context_menu.open = false;
        self.col_menu_open = false;
        self.reset_confirm_focus();
        self.delete_confirm = Some(DeleteConfirmTarget::Startup {
            id,
            name,
            is_folder,
        });
    }

    pub fn take_delete_confirmation(&mut self, action: &UiAction) -> bool {
        let matches = confirmation_matches(self.delete_confirm.as_ref(), action);
        if matches {
            self.delete_confirm = None;
        }
        matches
    }

    /// Keeps keyboard dismissal inside the active confirmation.
    pub fn cancel_confirmation_on_escape(&mut self, vk: u16) -> bool {
        if self.delete_confirm.is_none() {
            return false;
        }
        if vk == 0x1B {
            self.cancel_delete_confirm();
        }
        true
    }

    fn reset_confirm_focus(&mut self) {
        if self.delete_confirm.is_none() {
            self.overlay.confirm_return = Some((self.active_tab, self.focused_input));
        }
        self.clear_text_focus();
        self.overlay.confirm = None;
        self.overlay.confirm_action = None;
        self.overlay.page = 0;
        self.overlay.pages = 1;
    }

    pub fn cancel_delete_confirm(&mut self) {
        if self.delete_confirm.take().is_some()
            && let Some((tab, input)) = self.overlay.confirm_return.take()
            && tab == self.active_tab
            && !self.any_overlay_open()
            && input != FocusedInput::RunInput
        {
            self.set_focused_input(input);
        }
    }

    pub fn toggle_close_modal_remember(&mut self) {
        self.close_modal_remember = !self.close_modal_remember;
    }

    pub(crate) fn clamp_list_scroll(&mut self, viewport_h: f32, content_h: f32) {
        self.list_scroll.clamp(viewport_h, content_h);
    }

    pub(crate) fn clamp_drawer_scroll(&mut self, viewport_h: f32, content_h: f32) {
        self.drawer_scroll.clamp(viewport_h, content_h);
    }

    pub(crate) fn clip_regions_since(
        &mut self,
        hit_start: usize,
        dbl_start: usize,
        rclick_start: usize,
        clip: Rect,
    ) {
        ScrollState::clip_regions_since(
            &mut self.hit_regions,
            &mut self.dbl_regions,
            &mut self.rclick_regions,
            hit_start,
            dbl_start,
            rclick_start,
            clip,
        );
    }

    pub fn search_selection_range(&self, text_len: usize) -> Option<(usize, usize)> {
        text_input::selection_range(
            text_len,
            self.search_caret,
            self.search_sel_anchor,
            self.text_selected_all,
        )
    }

    pub fn sync_search_caret_bounds(&mut self, text: &str) {
        text_input::sync_caret_bounds(text, &mut self.search_caret, &mut self.search_sel_anchor);
    }

    pub fn select_all_search(&mut self, text: &str) {
        self.focused_input = FocusedInput::Search;
        text_input::select_all_text(
            text,
            &mut self.search_caret,
            &mut self.search_sel_anchor,
            &mut self.text_selected_all,
        );
    }

    pub fn search_hit_test_x(&self, text: &str, x: f32) -> usize {
        if text.is_empty() || self.search_text_rect.w <= 0.0 {
            return 0;
        }
        let rel_x = (x - (self.search_text_rect.x - self.search_text_overflow.get())).max(0.0);
        self.painter
            .hit_test_text_offset(text, FontStyle::Small, rel_x)
    }

    pub fn start_search_drag(&mut self, text: &str, x: f32, y: f32) -> bool {
        if self.any_overlay_open() || self.col_menu_open || self.search_text_rect.w <= 0.0 {
            return false;
        }
        let hit_r = Rect::new(
            self.search_rect.x,
            self.search_rect.y,
            (self.search_text_rect.x + self.search_text_rect.w - self.search_rect.x).max(0.0),
            self.search_rect.h,
        );
        if !hit_r.contains(x, y) {
            return false;
        }
        let pos = self.search_hit_test_x(text, x);
        self.clear_text_focus();
        self.focused_input = FocusedInput::Search;
        self.search_caret = pos;
        self.search_sel_anchor = Some(pos);
        self.search_dragging = true;
        true
    }

    pub fn update_search_drag(&mut self, text: &str, x: f32) -> bool {
        if !self.search_dragging {
            return false;
        }
        let pos = self.search_hit_test_x(text, x);
        if pos != self.search_caret {
            self.search_caret = pos;
            self.text_selected_all = false;
            true
        } else {
            false
        }
    }

    pub fn stop_search_drag(&mut self) {
        if self.search_dragging {
            self.search_dragging = false;
            if self.search_sel_anchor == Some(self.search_caret) {
                self.search_sel_anchor = None;
            }
        }
    }

    #[inline(never)]
    pub(crate) fn draw_text_input(&mut self, spec: TextInputSpec<'_>) {
        let r = spec.rect;
        self.painter
            .fill_rounded_rect(r, spec.radius, &fade_color(spec.bg, spec.alpha));
        self.painter
            .stroke_rounded_rect(r, spec.radius, 1.0, &fade_color(spec.border, spec.alpha));
        let right_pad = if spec.clear_action.is_some() {
            spec.pad_right.max(32.0)
        } else {
            spec.pad_right
        };
        self.draw_text_with_caret(
            spec.text,
            spec.placeholder,
            Rect::new(
                r.x + spec.pad_left,
                r.y,
                (r.w - spec.pad_left - right_pad).max(0.0),
                r.h,
            ),
            spec.font,
            spec.focused,
            spec.alpha,
        );
        if let Some(focus_action) = spec.focus_action {
            let focus_w = if spec.clear_action.is_some() {
                (r.w - 28.0).max(20.0)
            } else {
                r.w
            };
            self.push_hit(Rect::new(r.x, r.y, focus_w, r.h), focus_action);
        }
        self.text_input_rects.push(r);
        if let Some((clear_action, btn_style, allow_hover)) = spec.clear_action {
            let clear_r = {
                let _ = btn_style;
                Rect::new(r.x + r.w - 30.0, r.y + (r.h - 22.0) * 0.5, 22.0, 22.0)
            };
            widgets::draw_close_icon_btn(
                &self.painter,
                &self.theme,
                self.hover_pos,
                self.mouse_down,
                allow_hover,
                &mut self.hit_regions,
                clear_r,
                btn_style,
                clear_action,
            );
        }
    }

    pub(crate) fn draw_text_with_caret(
        &self,
        text: &str,
        placeholder: &str,
        rect: Rect,
        style: FontStyle,
        focused: bool,
        alpha: f32,
    ) {
        self.draw_text_with_caret_sel(text, placeholder, rect, style, focused, alpha, None);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_text_with_caret_sel(
        &self,
        text: &str,
        placeholder: &str,
        rect: Rect,
        style: FontStyle,
        focused: bool,
        alpha: f32,
        search_state: Option<(usize, Option<(usize, usize)>)>,
    ) {
        widgets::draw_text_with_caret_sel(
            &self.painter,
            &self.theme,
            self.text_selected_all,
            self.window_focused,
            self.caret_visible,
            &self.search_text_overflow,
            &self.active_ime_pos,
            text,
            placeholder,
            rect,
            style,
            focused,
            alpha,
            search_state,
        );
    }

    pub fn take_pending_icons(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_icons)
    }

    pub fn accept_icon(&mut self, path: &str, pixels: Option<velt_core::IconPixels>) {
        self.icon_key.clear();
        self.icon_key
            .extend(path.chars().flat_map(char::to_lowercase));
        self.pending_icon_set.remove(&self.icon_key);
        self.icon_cache.insert(path, pixels);
    }

    pub fn ime_position(&self) -> Option<(f32, f32)> {
        if let Some(pos) = self.active_ime_pos.get() {
            return Some(pos);
        }
        if self.focused_input == FocusedInput::Search && self.search_rect.w > 0.0 {
            Some((
                self.search_rect.x + 12.0,
                self.search_rect.y + self.search_rect.h + 4.0,
            ))
        } else {
            None
        }
    }

    pub fn update_hover(&mut self, x: f32, y: f32) -> bool {
        let old_pos = self.hover_pos;
        self.hover_pos = (x, y);
        if old_pos != (x, y) && self.context_menu.open {
            self.overlay.menu = None;
            self.overlay.submenu = None;
        }
        if self.process_hscroll.drag(x) || self.watch_hscroll.drag(x) || self.drag_scrollbar(y) {
            return true;
        }
        let mut submenu_changed = false;
        if self.context_menu.open {
            let in_sub = self
                .context_menu
                .submenu_rect
                .is_some_and(|sr| sr.contains(x, y));
            let aiming_at_submenu = self.context_menu.submenu_rect.is_some_and(|sr| {
                self.context_menu
                    .submenu_anchor
                    .is_some_and(|anchor| submenu_hover_corridor(anchor, old_pos, (x, y), sr))
            });
            if !in_sub && !aiming_at_submenu {
                let alpha = self.menu_progress.clamp(0.0, 1.0);
                let (main_r, mut iy, _) =
                    self.context_menu
                        .compute_main_rect(self.width, self.height, alpha);
                if main_r.contains(x, y) && y >= iy {
                    iy -= self.context_menu_scroll;
                    let mut next_sub = self.context_menu.active_submenu;
                    for (idx, item) in self.context_menu.items.iter().enumerate() {
                        if item.separator_before {
                            iy += MENU_SEP_H;
                        }
                        let ih = ContextMenuState::item_height(item);
                        let ir = Rect::new(main_r.x + 5.0, iy, MENU_W - 10.0, ih);
                        if ir.contains(x, y) {
                            next_sub = if item.enabled && !item.submenu.is_empty() {
                                Some(idx)
                            } else {
                                None
                            };
                            break;
                        }
                        iy += ih;
                    }
                    if next_sub != self.context_menu.active_submenu {
                        self.context_menu.submenu_scroll_y = 0.0;
                        self.context_menu.submenu_anchor = None;
                        self.context_menu.active_submenu = next_sub;
                        if next_sub.is_none() {
                            self.context_menu.submenu_rect = None;
                        }
                        submenu_changed = true;
                    }
                    if next_sub.is_some() {
                        self.context_menu.submenu_anchor = Some((x, y));
                    }
                }
            }
        }
        let action = self.hit_test(x, y);
        let row_idx = if self.any_overlay_open() {
            None
        } else {
            self.rclick_regions
                .iter()
                .rposition(|region| region.rect.contains(x, y))
                .map(|i| i as isize)
        };
        let history_idx = if self.active_tab == ActiveTab::Performance
            && self.active_metric == PerfMetric::History
            && self.history_view_mode == HistoryViewMode::System
            && !self.any_overlay_open()
            && self.history_plot.contains(x, y)
            && self.list_scroll.viewport.contains(x, y)
        {
            self.history_index_at(x)
        } else {
            None
        };
        let visual_hover = |pos: (f32, f32)| {
            if self.any_overlay_open() || self.active_tab != ActiveTab::Performance {
                return (false, None);
            }
            (
                self.active_metric == PerfMetric::Memory
                    && self.mem_comp_rect.contains(pos.0, pos.1),
                (self.active_metric == PerfMetric::History
                    && self.history_view_mode == HistoryViewMode::Heatmap30d)
                    .then(|| {
                        self.heatmap_cells
                            .iter()
                            .position(|r| r.contains(pos.0, pos.1))
                    })
                    .flatten(),
            )
        };
        let changed = (!self.any_overlay_open()
            && self.cpu_grid.hit(old_pos.0, old_pos.1) != self.cpu_grid.hit(x, y))
            || visual_hover(old_pos) != visual_hover((x, y))
            || submenu_changed
            || action != self.last_hover_action
            || row_idx != self.last_hover_row
            || history_idx != self.history_hover_idx
            || self.list_scroll.thumb.contains(x, y)
                != self.list_scroll.thumb.contains(old_pos.0, old_pos.1)
            || (self.active_tab == ActiveTab::Performance
                && self.perf_nav_scroll.thumb.contains(x, y)
                    != self.perf_nav_scroll.thumb.contains(old_pos.0, old_pos.1));
        self.history_hover_idx = history_idx;
        self.last_hover_action = action;
        self.last_hover_row = row_idx;
        changed
    }

    #[inline]
    fn apply_scroll_input(
        offset: &mut f32,
        target: &mut f32,
        max_scroll: f32,
        delta: f32,
        immediate: bool,
    ) -> bool {
        ScrollState::apply_scroll_input(offset, target, max_scroll, delta, immediate)
    }

    pub fn set_history_zoom(&mut self, range: Option<(u64, u64)>) {
        self.history_zoom_range = range;
        self.history_pinned_idx = None;
        self.history_cache_key = None;
    }

    pub fn scroll(&mut self, wheel_steps: f32, total_rows: usize) -> bool {
        let content_h = self
            .list_scroll
            .content_h
            .max((total_rows as f32) * (self.row_height() + 1.0));
        let max_scroll = (content_h - self.list_scroll.viewport.h).max(0.0);
        Self::apply_scroll_input(
            &mut self.list_scroll.offset,
            &mut self.list_scroll.target,
            max_scroll,
            -wheel_steps * 84.0,
            false,
        )
    }

    pub fn scroll_at(&mut self, x: f32, y: f32, wheel_steps: f32, total_rows: usize) -> bool {
        if self.overlay.details.is_some() && !self.close_modal_open {
            self.overlay_key(if wheel_steps < 0. { 0x22 } else { 0x21 }, false);
            return true;
        }
        if self.context_menu.open {
            if let Some(idx) = self.context_menu.active_submenu
                && let Some(sub_r) = self.context_menu.submenu_rect
                && sub_r.contains(x, y)
            {
                let full_h = MENU_PAD * 2.0
                    + ContextMenuState::compute_items_height(&self.context_menu.items[idx].submenu);
                let prev = self.context_menu.submenu_scroll_y;
                self.context_menu.submenu_scroll_y =
                    (prev - wheel_steps * 42.0).clamp(0.0, (full_h - sub_r.h).max(0.0));
                return (self.context_menu.submenu_scroll_y - prev).abs() > 0.1;
            }
            let (main_r, _, _) = self.context_menu.compute_main_rect(
                self.width,
                self.height,
                self.menu_progress.clamp(0.0, 1.0),
            );
            if !main_r.contains(x, y) {
                return false;
            }
            let max_h = (self.height - 16.0).max(120.0);
            let header_h = if !self.context_menu.title.is_empty() {
                28.0
            } else {
                0.0
            };
            let full_h = MENU_PAD * 2.0
                + header_h
                + ContextMenuState::compute_items_height(&self.context_menu.items);
            if full_h > max_h {
                let prev = self.context_menu_scroll;
                self.context_menu_scroll =
                    (self.context_menu_scroll - wheel_steps * 42.0).clamp(0.0, full_h - max_h);
                let changed = (self.context_menu_scroll - prev).abs() > 0.1;
                if changed {
                    self.context_menu.active_submenu = None;
                    self.context_menu.submenu_rect = None;
                    self.context_menu.submenu_scroll_y = 0.0;
                    self.context_menu.submenu_anchor = None;
                }
                return changed;
            }
            return false;
        }
        if self.any_overlay_open() || self.col_menu_open {
            return false;
        }
        if self.active_tab == ActiveTab::Processes
            && self.process_hscroll.viewport.contains(x, y)
            && (y < self.list_scroll.viewport.y
                || y >= self.list_scroll.viewport.y + self.list_scroll.viewport.h)
        {
            return self.process_hscroll.scroll(wheel_steps);
        }
        if self.active_tab == ActiveTab::Performance
            && self.active_metric == PerfMetric::History
            && self.history_view_mode == HistoryViewMode::ProcessWatch
            && self.watch_hscroll.viewport.contains(x, y)
        {
            return self.watch_hscroll.scroll(wheel_steps);
        }
        if self.drawer_panel_rect.w > 0.0 && self.drawer_panel_rect.contains(x, y) {
            if self.drawer_scroll.viewport.w > 0.0 {
                let max_scroll =
                    (self.drawer_scroll.content_h - self.drawer_scroll.viewport.h).max(0.0);
                return Self::apply_scroll_input(
                    &mut self.drawer_scroll.offset,
                    &mut self.drawer_scroll.target,
                    max_scroll,
                    -wheel_steps * 72.0,
                    false,
                );
            }
            return false;
        }
        if self.active_tab == ActiveTab::Performance
            && self.active_metric == PerfMetric::History
            && self.history_view_mode == HistoryViewMode::System
            && self.history_plot.w > 0.0
            && self.history_plot.contains(x, y)
            && self.list_scroll.viewport.contains(x, y)
        {
            return self.zoom_history_at(x, wheel_steps);
        }
        if self.active_tab == ActiveTab::Performance && self.perf_nav_scroll.viewport.contains(x, y)
        {
            let nav = &mut self.perf_nav_scroll;
            return Self::apply_scroll_input(
                &mut nav.offset,
                &mut nav.target,
                (nav.content_h - nav.viewport.h).max(0.0),
                -wheel_steps * 60.0,
                true,
            );
        }
        if self.list_scroll.viewport.w > 0.0 && self.list_scroll.viewport.contains(x, y) {
            return self.scroll(wheel_steps, total_rows);
        }
        false
    }

    pub fn scroll_by_page(&mut self, pages: f32, total_rows: usize) -> bool {
        let content_h = self
            .list_scroll
            .content_h
            .max((total_rows as f32) * (self.row_height() + 1.0));
        let max_scroll = (content_h - self.list_scroll.viewport.h).max(0.0);
        let step = (self.list_scroll.viewport.h * 0.85).max(self.row_height() * 4.0);
        let prev = self.list_scroll.offset;
        self.list_scroll.offset = (self.list_scroll.offset + pages * step).clamp(0.0, max_scroll);
        self.list_scroll.target = self.list_scroll.offset;
        (self.list_scroll.offset - prev).abs() > 0.01
    }

    pub fn scroll_to_edge(&mut self, bottom: bool, total_rows: usize) -> bool {
        let content_h = self
            .list_scroll
            .content_h
            .max((total_rows as f32) * (self.row_height() + 1.0));
        let max_scroll = (content_h - self.list_scroll.viewport.h).max(0.0);
        let prev = self.list_scroll.offset;
        self.list_scroll.offset = if bottom { max_scroll } else { 0.0 };
        self.list_scroll.target = self.list_scroll.offset;
        (self.list_scroll.offset - prev).abs() > 0.01
    }

    pub fn is_resize_hover(&self, x: f32, y: f32) -> bool {
        if self.resize_drag.is_some() {
            return true;
        }
        if self.any_overlay_open() {
            return false;
        }
        if let Some((ex, y0, y1)) = self.drawer_edge_x
            && (x - ex).abs() <= 4.5
            && y >= y0
            && y <= y1
        {
            return true;
        }
        self.col_dividers
            .iter()
            .any(|d| (x - d.x).abs() <= 6.0 && y >= d.y0 && y <= d.y1)
    }

    pub fn start_resize_drag(&mut self, x: f32, y: f32) -> bool {
        if self.any_overlay_open() {
            return false;
        }
        if let Some((ex, y0, y1)) = self.drawer_edge_x
            && (x - ex).abs() <= 4.5
            && y >= y0
            && y <= y1
        {
            self.resize_drag = Some(ResizeDrag::Drawer {
                start_x: x,
                start_w: self.drawer_width,
            });
            return true;
        }
        if let Some(d) = self
            .col_dividers
            .iter()
            .find(|d| (x - d.x).abs() <= 6.0 && y >= d.y0 && y <= d.y1)
            .copied()
        {
            let left = d.left.map(|s| ColSideDrag {
                col_idx: s.col_idx,
                start_w: self.col_widths[d.table_id as usize][s.col_idx].unwrap_or(s.default_w),
                min_w: s.min_w,
                max_w: s.max_w,
            });
            let right = d.right.map(|s| ColSideDrag {
                col_idx: s.col_idx,
                start_w: self.col_widths[d.table_id as usize][s.col_idx].unwrap_or(s.default_w),
                min_w: s.min_w,
                max_w: s.max_w,
            });
            self.resize_drag = Some(ResizeDrag::Column {
                table_id: d.table_id,
                start_x: x,
                left,
                right,
            });
            return true;
        }
        false
    }

    pub fn update_resize_drag(&mut self, x: f32) -> bool {
        let Some(drag) = self.resize_drag else {
            return false;
        };
        match drag {
            ResizeDrag::Drawer { start_x, start_w } => {
                let next = (start_w + (start_x - x)).clamp(300.0, 560.0).round();
                if (next - self.drawer_width).abs() >= 1.0 {
                    self.drawer_width = next;
                    return true;
                }
            }
            ResizeDrag::Column {
                table_id,
                start_x,
                left,
                right,
            } => {
                let dx = x - start_x;
                match (left, right) {
                    (Some(l), Some(r)) => {
                        let min_dx = (l.min_w - l.start_w).max(r.start_w - r.max_w);
                        let max_dx = (l.max_w - l.start_w).min(r.start_w - r.min_w);
                        let applied =
                            safe_clamp(safe_clamp(dx, min_dx, max_dx).round(), min_dx, max_dx);
                        let next_l = l.start_w + applied;
                        let next_r = r.start_w - applied;
                        let row = &mut self.col_widths[table_id as usize];
                        if row[l.col_idx].unwrap_or(l.start_w) != next_l
                            || row[r.col_idx].unwrap_or(r.start_w) != next_r
                        {
                            row[l.col_idx] = Some(next_l);
                            row[r.col_idx] = Some(next_r);
                            return true;
                        }
                    }
                    (Some(l), None) => {
                        let next_l = safe_clamp(l.start_w + dx, l.min_w, l.max_w).round();
                        let slot = &mut self.col_widths[table_id as usize][l.col_idx];
                        if slot.unwrap_or(l.start_w) != next_l {
                            *slot = Some(next_l);
                            return true;
                        }
                    }
                    (None, Some(r)) => {
                        let next_r = safe_clamp(r.start_w - dx, r.min_w, r.max_w).round();
                        let slot = &mut self.col_widths[table_id as usize][r.col_idx];
                        if slot.unwrap_or(r.start_w) != next_r {
                            *slot = Some(next_r);
                            return true;
                        }
                    }
                    (None, None) => {}
                }
            }
        }
        false
    }

    pub fn stop_resize_drag(&mut self) {
        self.resize_drag = None;
    }

    pub fn reset_divider_at(&mut self, x: f32, y: f32) -> bool {
        if self.any_overlay_open() {
            return false;
        }
        if let Some(d) = self
            .col_dividers
            .iter()
            .find(|d| (x - d.x).abs() <= 6.0 && y >= d.y0 && y <= d.y1)
            .copied()
        {
            if let Some(l) = d.left {
                self.col_widths[d.table_id as usize][l.col_idx] = None;
            }
            if let Some(r) = d.right {
                self.col_widths[d.table_id as usize][r.col_idx] = None;
            }
            return true;
        }
        false
    }

    pub(crate) fn col_w(&self, table_id: u8, col_idx: usize, default_w: f32) -> f32 {
        self.col_widths[table_id as usize][col_idx].unwrap_or(default_w)
    }

    pub(crate) fn draw_static_col_divider(&self, x: f32, hdr: Rect) {
        self.draw_col_divider_line(x, hdr, false);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_sortable_col_header(
        &mut self,
        state: &AppState,
        col: SortColumn,
        label: &str,
        rect: Rect,
        style: FontStyle,
        align: TextAlign,
        inset_left: bool,
        inset_right: bool,
    ) {
        let t = self.theme;
        let active = state.sort == col;
        let hit_x = rect.x + if inset_left { 6.0 } else { 0.0 };
        let hit_r_edge = rect.x + rect.w - if inset_right { 6.0 } else { 0.0 };
        let hit_rect = Rect::new(hit_x, rect.y, (hit_r_edge - hit_x).max(4.0), rect.h);
        let hovered = !self.any_overlay_open()
            && !self.col_menu_open
            && !self.is_resize_hover(self.hover_pos.0, self.hover_pos.1)
            && hit_rect.contains(self.hover_pos.0, self.hover_pos.1);

        if hovered && !active {
            self.painter.fill_rounded_rect(
                Rect::new(
                    hit_rect.x + 2.0,
                    rect.y + 2.0,
                    (hit_rect.w - 4.0).max(4.0),
                    (rect.h - 4.0).max(4.0),
                ),
                5.0,
                &t.hover,
            );
        }

        let text_color = if active {
            t.text_1
        } else if hovered {
            t.text_2
        } else {
            t.text_3
        };
        let text_rect = if align == TextAlign::Left {
            Rect::new(rect.x + 12.0, rect.y, (rect.w - 12.0).max(20.0), rect.h)
        } else {
            rect
        };

        if active {
            let arrow = if state.sort_asc { "▴" } else { "▾" };
            let mut fmt_buf = std::mem::take(&mut self.fmt_buf);
            let text = format_text(&mut fmt_buf, format_args!("{label} {arrow}"));
            self.painter
                .draw_text(text, text_rect, style, align, &text_color);
            self.fmt_buf = fmt_buf;
            let bar_w = (hit_rect.w - 12.0).clamp(14.0, 28.0);
            let bar_x = match align {
                TextAlign::Left => rect.x + 12.0,
                _ => (rect.x + (rect.w - bar_w) * 0.5).round(),
            };
            self.painter.fill_rect(
                Rect::new(bar_x, rect.y + rect.h - 2.0, bar_w, 1.5),
                &t.focus,
            );
        } else {
            self.painter
                .draw_text(label, text_rect, style, align, &text_color);
        }

        self.push_hit(hit_rect, UiAction::SortBy(col));
    }

    pub(crate) fn draw_col_divider_line(&self, x: f32, hdr: Rect, highlight: bool) {
        let t = self.theme;
        let line_x = x.round() + 0.5;
        let y0 = (hdr.y + 6.0).round();
        let y1 = (hdr.y + hdr.h - 6.0).round();
        self.painter.draw_line(
            line_x,
            y0,
            line_x,
            y1,
            1.0,
            &if highlight { t.ink } else { t.border },
        );
    }

    pub(crate) fn push_col_divider(
        &mut self,
        x: f32,
        hdr: Rect,
        table_id: u8,
        left: Option<ColSide>,
        right: Option<ColSide>,
    ) {
        let is_dragging = matches!(
            self.resize_drag,
            Some(ResizeDrag::Column {
                table_id: tid,
                left: dl,
                right: dr,
                ..
            }) if tid == table_id
                && dl.map(|s| s.col_idx) == left.map(|s| s.col_idx)
                && dr.map(|s| s.col_idx) == right.map(|s| s.col_idx)
        );
        let is_hovered = !self.any_overlay_open()
            && !self.col_menu_open
            && self.resize_drag.is_none()
            && (self.hover_pos.0 - x).abs() <= 6.0
            && self.hover_pos.1 >= hdr.y
            && self.hover_pos.1 <= hdr.y + hdr.h;
        self.draw_col_divider_line(x, hdr, is_dragging || is_hovered);
        self.col_dividers.push(ColDivider {
            x,
            y0: hdr.y,
            y1: hdr.y + hdr.h,
            table_id,
            left,
            right,
        });
    }

    pub fn ensure_row_visible(&mut self, row_index: usize) {
        if self.list_scroll.viewport.h <= 0.0 {
            return;
        }
        let stride = self.row_height() + 1.0;
        let top = row_index as f32 * stride;
        let bottom = top + self.row_height() + 4.0;
        if top < self.list_scroll.target {
            self.list_scroll.target = top;
        } else if bottom > self.list_scroll.target + self.list_scroll.viewport.h {
            self.list_scroll.target = (bottom - self.list_scroll.viewport.h).max(0.0);
        }
    }

    pub fn start_scrollbar_drag(&mut self, x: f32, y: f32) -> bool {
        if self.any_overlay_open() || self.col_menu_open {
            return false;
        }
        if self.active_tab == ActiveTab::Performance && self.perf_nav_scroll.start_drag(x, y) {
            return true;
        }
        (self.active_tab == ActiveTab::Processes && self.process_hscroll.start_drag(x, y))
            || (self.active_tab == ActiveTab::Performance
                && self.active_metric == PerfMetric::History
                && self.history_view_mode == HistoryViewMode::ProcessWatch
                && self.watch_hscroll.start_drag(x, y))
            || self.list_scroll.start_drag(x, y)
    }

    pub fn drag_scrollbar(&mut self, y: f32) -> bool {
        self.perf_nav_scroll.drag(y) || self.list_scroll.drag(y)
    }

    pub fn stop_scrollbar_drag(&mut self) {
        self.process_hscroll.stop_drag();
        self.watch_hscroll.stop_drag();
        self.list_scroll.stop_drag();
        self.perf_nav_scroll.stop_drag();
    }

    pub fn tick_animations(&mut self, state: &AppState) -> (bool, bool) {
        let before_a = (
            self.drawer_progress,
            self.dock_progress,
            self.modal_progress,
            self.palette_progress,
            self.menu_progress,
            self.nav_indicator_y,
            self.dtab_indicator_x,
            self.cpu_seg_x,
            self.mem_seg_x,
            self.history_seg_x,
        );
        let before_b = (
            self.filter_underline_x,
            self.filter_underline_w,
            self.settings_anchor_x,
            self.anim_kpi_pct,
            self.anim_mem_comp,
            self.tab_fade,
            self.list_scroll.offset,
            self.drawer_scroll.offset,
        );
        let toast_before = (self.toast_alpha, self.status_toast.is_some());
        let now = Instant::now();
        let dt = self
            .last_tick
            .map_or(1.0 / 60.0, |prev| now.duration_since(prev).as_secs_f32())
            .clamp(0.001, 0.05);
        self.last_tick = Some(now);

        let scroll_decay = 1.0 - (-38.0 * dt).exp();
        let fast_decay = 1.0 - (-26.0 * dt).exp();
        let mut active = false;

        let drawer_target = if self.active_tab == ActiveTab::Processes && self.drawer_open {
            1.0
        } else {
            0.0
        };
        active |= step_toward(&mut self.drawer_progress, drawer_target, fast_decay);

        let dock_target =
            if self.active_tab == ActiveTab::Processes && state.selected_pid().is_some() {
                1.0
            } else {
                0.0
            };
        active |= step_toward(&mut self.dock_progress, dock_target, fast_decay);

        let modal_target = if self.run_modal_open { 1.0 } else { 0.0 };
        active |= step_toward(&mut self.modal_progress, modal_target, fast_decay);

        let palette_target = if self.palette_open { 1.0 } else { 0.0 };
        active |= step_toward(&mut self.palette_progress, palette_target, fast_decay);

        let menu_target = if self.context_menu.open { 1.0 } else { 0.0 };
        active |= step_toward(&mut self.menu_progress, menu_target, fast_decay);

        let nav_target = self.target_nav_indicator_y();
        if let Some(ref mut y) = self.nav_indicator_y {
            active |= step_toward(y, nav_target, fast_decay);
        }

        if let Some(ref mut fx) = self.filter_underline_x {
            active |= step_toward_px(fx, self.filter_underline_target.0, fast_decay);
        }
        if let Some(ref mut fw) = self.filter_underline_w {
            active |= step_toward_px(fw, self.filter_underline_target.1, fast_decay);
        }
        if let Some(ref mut ax) = self.settings_anchor_x {
            active |= step_toward_px(ax, self.settings_anchor_target, fast_decay);
        }

        for i in 0..5 {
            active |= step_toward_px(
                &mut self.anim_kpi_pct[i],
                self.kpi_pct_targets[i],
                fast_decay,
            );
        }
        for i in 0..3 {
            active |= step_toward(
                &mut self.anim_mem_comp[i],
                self.mem_comp_targets[i],
                fast_decay,
            );
        }
        let mut switch_changed = false;
        for entry in self.switch_anims.values_mut() {
            let prev = entry.pos;
            if step_toward(&mut entry.pos, entry.target, fast_decay) {
                active = true;
            }
            if entry.pos != prev {
                switch_changed = true;
            }
        }

        let dtab_target = match state.drawer_tab {
            DrawerTab::Overview => 0.0,
            DrawerTab::Modules => 1.0,
            DrawerTab::ThreadsHandles => 2.0,
        };
        active |= step_toward(&mut self.dtab_indicator_x, dtab_target, fast_decay);

        let cpu_seg_target = if self.cpu_grid_mode { 1.0 } else { 0.0 };
        active |= step_toward(&mut self.cpu_seg_x, cpu_seg_target, fast_decay);

        let mem_seg_target = if self.mem_clean_deep { 1.0 } else { 0.0 };
        active |= step_toward(&mut self.mem_seg_x, mem_seg_target, fast_decay);

        let hist_seg_target = if self.history_window_7d { 1.0 } else { 0.0 };
        active |= step_toward(&mut self.history_seg_x, hist_seg_target, fast_decay);

        active |= step_toward(&mut self.tab_fade, 1.0, fast_decay);

        let snap_eps = 0.5 / ((self.painter.dpi().max(96) as f32) / 96.0);
        if (self.list_scroll.offset - self.list_scroll.target).abs() > snap_eps {
            self.list_scroll.offset +=
                (self.list_scroll.target - self.list_scroll.offset) * scroll_decay;
            if (self.list_scroll.offset - self.list_scroll.target).abs() <= snap_eps {
                self.list_scroll.offset = self.list_scroll.target;
            } else {
                active = true;
            }
        } else {
            self.list_scroll.offset = self.list_scroll.target;
        }

        if (self.drawer_scroll.offset - self.drawer_scroll.target).abs() > snap_eps {
            self.drawer_scroll.offset +=
                (self.drawer_scroll.target - self.drawer_scroll.offset) * scroll_decay;
            if (self.drawer_scroll.offset - self.drawer_scroll.target).abs() <= snap_eps {
                self.drawer_scroll.offset = self.drawer_scroll.target;
            } else {
                active = true;
            }
        } else {
            self.drawer_scroll.offset = self.drawer_scroll.target;
        }

        if self.status_toast.is_some() {
            if self.toast_hold_ticks > 0 {
                self.toast_hold_ticks -= 1;
                active = true;
            } else if self.toast_alpha > 0.02 {
                self.toast_alpha = (self.toast_alpha - dt * 4.5).max(0.0);
                active = true;
            } else {
                self.status_toast = None;
                self.toast_is_alert = false;
                self.toast_alpha = 0.0;
            }
        }

        if self.status_toast.is_none()
            && let Some((message, target)) = self.pending_alerts.pop_front()
        {
            self.show_toast(message);
            self.toast_target = target;
            self.toast_is_alert = true;
            active = true;
        }

        if !active {
            self.last_tick = None;
        }

        let after_a = (
            self.drawer_progress,
            self.dock_progress,
            self.modal_progress,
            self.palette_progress,
            self.menu_progress,
            self.nav_indicator_y,
            self.dtab_indicator_x,
            self.cpu_seg_x,
            self.mem_seg_x,
            self.history_seg_x,
        );
        let after_b = (
            self.filter_underline_x,
            self.filter_underline_w,
            self.settings_anchor_x,
            self.anim_kpi_pct,
            self.anim_mem_comp,
            self.tab_fade,
            self.list_scroll.offset,
            self.drawer_scroll.offset,
        );
        (
            active,
            before_a != after_a
                || before_b != after_b
                || switch_changed
                || toast_before != (self.toast_alpha, self.status_toast.is_some()),
        )
    }

    fn target_nav_indicator_y(&self) -> f32 {
        shell_layout::SidebarNav::new(self.height)
            .button(self.active_tab.nav_index())
            .y
            + 7.5
    }

    pub fn hit_test(&self, x: f32, y: f32) -> UiAction {
        for region in self.hit_regions.iter().rev() {
            if region.rect.contains(x, y) {
                return region.action.clone();
            }
        }
        UiAction::None
    }

    pub fn double_click_at(&self, x: f32, y: f32) -> Option<DoubleClickAction> {
        if self.any_overlay_open() || self.col_menu_open {
            return None;
        }
        for region in self.dbl_regions.iter().rev() {
            if region.rect.contains(x, y) {
                return Some(region.action.clone());
            }
        }
        None
    }

    pub fn open_context_menu_at(&mut self, x: f32, y: f32) -> bool {
        if self.run_modal_open
            || self.overlay.details.is_some()
            || self.delete_confirm.is_some()
            || self.col_picker_open
            || self.palette_open
            || self.col_menu_open
            || self.close_modal_open
        {
            return false;
        }
        let matched = self
            .rclick_regions
            .iter()
            .rev()
            .find(|r| r.rect.contains(x, y))
            .map(|r| {
                (
                    self.context_titles[r.title.clone()].to_owned(),
                    r.target.clone(),
                )
            });
        let Some((title, target)) = matched else {
            self.context_menu.open = false;
            self.context_menu.anchor = None;
            return false;
        };

        let anchor = match &target {
            ContextTarget::ProcessHeader => ContextAnchor::ProcessHeader,
            ContextTarget::Process {
                pid, create_time, ..
            } => ContextAnchor::ProcessPid(*pid, *create_time),
            ContextTarget::Startup { id, .. } => ContextAnchor::StartupId(id.to_string()),
            ContextTarget::HunterPort { key, .. } => ContextAnchor::HunterPort(key.clone()),
        };

        let items = match target {
            ContextTarget::ProcessHeader => Vec::new(),
            ContextTarget::Process {
                pid,
                create_time,
                has_exe,
                ..
            } => {
                let mut list = vec![ContextMenuItem::action(
                    "结束任务",
                    "Del",
                    pid > 4,
                    true,
                    false,
                    UiAction::EndProcessPid(pid, create_time),
                )];
                let perf_submenu = vec![
                    ContextMenuItem::header("CPU 优先级", true),
                    ContextMenuItem::action(
                        "高",
                        "",
                        pid > 4,
                        false,
                        false,
                        UiAction::SetProcessPriorityPid(pid, create_time, PriorityClass::High),
                    ),
                    ContextMenuItem::action(
                        "正常",
                        "",
                        pid > 4,
                        false,
                        false,
                        UiAction::SetProcessPriorityPid(pid, create_time, PriorityClass::Normal),
                    ),
                    ContextMenuItem::action(
                        "低",
                        "",
                        pid > 4,
                        false,
                        false,
                        UiAction::SetProcessPriorityPid(pid, create_time, PriorityClass::Idle),
                    ),
                    ContextMenuItem::action(
                        "修剪工作集内存",
                        "",
                        pid > 4,
                        false,
                        true,
                        UiAction::EmptyWorkingSetPid(pid, create_time),
                    ),
                ];
                list.push(ContextMenuItem::submenu(
                    "性能与调度",
                    pid > 4,
                    true,
                    perf_submenu,
                ));

                let copy_submenu = vec![
                    ContextMenuItem::action(
                        "复制 SHA-256",
                        "",
                        has_exe,
                        false,
                        true,
                        UiAction::CopyProcessSha256Pid(pid),
                    ),
                    ContextMenuItem::action(
                        "复制名称",
                        "Ctrl+C",
                        true,
                        false,
                        false,
                        UiAction::CopyProcessNamePid(pid),
                    ),
                    ContextMenuItem::action(
                        "复制完整行详情",
                        "Ctrl+Shift+C",
                        true,
                        false,
                        false,
                        UiAction::CopyProcessRowPid(pid),
                    ),
                    ContextMenuItem::action(
                        "复制命令行",
                        "",
                        true,
                        false,
                        false,
                        UiAction::CopyProcessCommandLinePid(pid),
                    ),
                    ContextMenuItem::action(
                        "复制文件路径",
                        "",
                        has_exe,
                        false,
                        false,
                        UiAction::CopyProcessPathPid(pid),
                    ),
                    ContextMenuItem::action(
                        "复制 PID",
                        "",
                        true,
                        false,
                        false,
                        UiAction::CopyProcessPid(pid),
                    ),
                ];
                list.push(ContextMenuItem::submenu("复制", true, false, copy_submenu));

                list.push(ContextMenuItem::action(
                    "打开文件所在位置",
                    "",
                    has_exe,
                    false,
                    true,
                    UiAction::OpenProcessLocationPid(pid),
                ));
                list
            }
            ContextTarget::Startup {
                id,
                enabled,
                has_cmd,
                can_delete,
            } => {
                let mut items = vec![
                    ContextMenuItem::action(
                        if enabled {
                            "禁用启动项"
                        } else {
                            "启用启动项"
                        },
                        "",
                        true,
                        false,
                        false,
                        UiAction::ToggleStartup(Arc::clone(&id)),
                    ),
                    ContextMenuItem::action(
                        "打开文件所在位置",
                        "",
                        has_cmd,
                        false,
                        true,
                        UiAction::OpenStartupLocation(Arc::clone(&id)),
                    ),
                    ContextMenuItem::action(
                        "复制名称",
                        "",
                        true,
                        false,
                        true,
                        UiAction::CopyStartupName(Arc::clone(&id)),
                    ),
                    ContextMenuItem::action(
                        "复制整行详情",
                        "",
                        true,
                        false,
                        false,
                        UiAction::CopyStartupRow(Arc::clone(&id)),
                    ),
                    ContextMenuItem::action(
                        "复制命令",
                        "",
                        has_cmd,
                        false,
                        false,
                        UiAction::CopyStartupCommand(Arc::clone(&id)),
                    ),
                ];
                if can_delete {
                    items.push(ContextMenuItem::action(
                        "删除启动项",
                        "",
                        true,
                        true,
                        true,
                        UiAction::RequestDeleteStartup(id),
                    ));
                } else {
                    items.push(ContextMenuItem::action(
                        "删除启动项",
                        "仅支持禁用",
                        false,
                        false,
                        true,
                        UiAction::None,
                    ));
                }
                items
            }
            ContextTarget::HunterPort {
                key,
                create_time,
                is_tcp,
            } => {
                let pid = key.pid;
                let key = Arc::new(key);
                let verified = create_time.filter(|&created| created > 0 && pid > 0);
                let locate = verified.map_or(UiAction::None, |created| {
                    UiAction::LocatePortPid(pid, created)
                });
                let mut items = vec![
                    ContextMenuItem::action(
                        "定位并查看进程详情",
                        "双击",
                        verified.is_some(),
                        false,
                        false,
                        locate,
                    ),
                    ContextMenuItem::action(
                        "复制名称",
                        "",
                        true,
                        false,
                        true,
                        UiAction::CopyHunterPortName(key.clone()),
                    ),
                    ContextMenuItem::action(
                        "复制整行详情",
                        "",
                        true,
                        false,
                        false,
                        UiAction::CopyHunterPortRow(key.clone()),
                    ),
                    ContextMenuItem::action(
                        "复制本地地址",
                        "",
                        true,
                        false,
                        false,
                        UiAction::CopyHunterPortAddress(key.clone()),
                    ),
                ];
                if is_tcp {
                    items.push(ContextMenuItem::action(
                        "无法按监听端口断开单条连接",
                        "",
                        false,
                        false,
                        true,
                        UiAction::None,
                    ));
                }
                let can_end = verified.is_some() && pid > 4;
                items.push(ContextMenuItem::action(
                    if can_end {
                        "结束占用进程…"
                    } else {
                        "进程受保护或实例未确认"
                    },
                    "",
                    can_end,
                    true,
                    !is_tcp,
                    verified
                        .filter(|_| can_end)
                        .map_or(UiAction::None, |created| {
                            UiAction::KillPortPid(key, created)
                        }),
                ));
                items
            }
        };

        self.overlay.menu = None;
        self.overlay.submenu = None;
        self.context_menu = ContextMenuState {
            open: true,
            x,
            y,
            title,
            anchor: Some(anchor),
            items,
            active_submenu: None,
            submenu_rect: None,
            submenu_scroll_y: 0.0,
            submenu_anchor: None,
        };
        self.context_menu_scroll = 0.0;
        self.menu_progress = 0.05;
        true
    }

    pub fn is_drag_region(&self, x: f32, y: f32) -> bool {
        if self.run_modal_open || self.context_menu.open {
            return false;
        }
        if !self.header_rect.contains(x, y) && !(x < SIDEBAR_W && y < HEADER_H) {
            return false;
        }
        self.hit_test(x, y) == UiAction::None
    }

    fn compute_shell_layout(&mut self) -> (Rect, Rect, Rect) {
        let key = (self.width.round() as u32, self.height.round() as u32);
        if self.layout_cache_key == Some(key) {
            return self.cached_shell_layout;
        }
        self.cached_shell_layout = if self.perf_compact {
            (
                Rect::default(),
                Rect::new(0.0, 0.0, self.width, HEADER_H),
                Rect::new(0.0, HEADER_H, self.width, (self.height - HEADER_H).max(0.0)),
            )
        } else {
            self.shell_layout.compute(self.width, self.height)
        };
        self.layout_cache_key = Some(key);
        self.cached_shell_layout
    }

    pub fn paint(&mut self, hwnd: HWND, state: &AppState) {
        self.release_inactive_tab_data();
        if self.perf_compact
            && (self.active_tab != ActiveTab::Performance
                || self.active_metric == PerfMetric::History)
        {
            self.set_perf_compact(false);
        }
        let t = self.theme;
        if self.painter.begin(hwnd, t.surface).is_err() {
            return;
        }
        self.paint_body(state);
        self.painter.end();
        self.publish_accessibility(hwnd, state);
    }

    fn paint_body(&mut self, state: &AppState) {
        let t = self.theme;
        self.painter.fill_rect_gradient(
            Rect::new(0.0, 0.0, self.width, self.height),
            &t.bg_top,
            &t.bg_bottom,
            true,
        );

        self.permission_status_rect = None;
        self.hit_regions.clear();
        self.dbl_regions.clear();
        self.rclick_regions.clear();
        self.context_titles.clear();
        self.col_dividers.clear();
        self.mem_comp_rect = Rect::default();
        self.perf_chart_rect = Rect::default();
        self.cpu_grid = tabs::performance::CpuGrid::default();
        self.heatmap_cells.clear();
        self.col_menu_anchor = Rect::default();
        self.drawer_edge_x = None;
        self.drawer_panel_rect = Rect::default();
        self.active_ime_pos.set(None);
        self.history_hover_idx = None;
        self.text_input_rects.clear();
        self.pending_icons.clear();
        self.list_scroll.thumb = Rect::default();
        self.list_scroll.content_h = 0.0;
        self.drawer_scroll.viewport = Rect::default();
        self.drawer_scroll.content_h = 0.0;
        self.switch_anim_gen = self.switch_anim_gen.wrapping_add(1);

        let (sidebar_r, header_r, body_r) = self.compute_shell_layout();
        self.header_rect = header_r;

        if self.process_index_rev != state.view_rev {
            self.process_indices.clear();
            if let Some(snap) = &state.latest {
                self.process_indices
                    .extend(snap.processes.iter().enumerate().map(|(i, p)| (p.pid, i)));
            }
            self.process_index_rev = state.view_rev;
        }
        self.prepare_process_items(state);
        let proc_items = std::mem::take(&mut self.cached_proc_items);
        // A sidebar badge counts processes, never filtered rows, groups or section headers.
        let proc_badge = state.latest.as_ref().map_or(0, |s| s.processes.len());
        if !self.perf_compact {
            self.draw_sidebar(sidebar_r, state, proc_badge);
        }
        self.draw_header(header_r, state);

        let tab_fading = self.tab_fade < 0.999;
        let tab_t = 1.0 - (1.0 - self.tab_fade.clamp(0.0, 1.0)).powi(2);
        let (_tab_clip, tab_body) = if tab_fading {
            let slide_y = ((1.0 - tab_t) * 8.0).round();
            (
                Some(self.painter.push_clip(body_r)),
                Rect::new(
                    body_r.x,
                    body_r.y + slide_y,
                    body_r.w,
                    (body_r.h - slide_y).max(1.0),
                ),
            )
        } else {
            (None, body_r)
        };

        match self.active_tab {
            ActiveTab::Processes => self.draw_processes_tab(tab_body, state, &proc_items),
            ActiveTab::Performance => self.draw_performance_tab(tab_body, state),
            ActiveTab::Models => self.draw_models_tab(tab_body, state),
            ActiveTab::Startup => self.draw_startup_tab(tab_body),
            ActiveTab::Settings => self.draw_settings_tab(tab_body, state),
        }
        if tab_fading {
            let veil_a = ((1.0 - tab_t) * 0.45).clamp(0.0, 0.45);
            if veil_a > 0.01 {
                self.painter
                    .fill_rect(body_r, &fade_color(t.surface, veil_a));
            }
        }
        drop(_tab_clip);
        self.cached_proc_items = proc_items;

        self.draw_scrollbar();

        if self.active_tab == ActiveTab::Processes
            && self.col_menu_open
            && self.col_menu_anchor.w > 0.0
        {
            self.draw_col_menu(state.tree_view);
        }

        if self.modal_progress > 0.01 {
            self.draw_run_modal();
        }

        if self.col_picker_open {
            self.draw_col_picker_modal();
        }

        if self.delete_confirm.is_some() {
            self.draw_delete_confirm_modal();
        }

        if self.palette_open || self.palette_progress > 0.01 {
            self.draw_command_palette(state);
        }

        if self.menu_progress > 0.01 && self.context_menu.open {
            self.draw_context_menu();
        }

        if !self.any_overlay_open()
            && let Some(toast) = &self.status_toast
        {
            let alpha = self.toast_alpha.clamp(0.0, 1.0);
            if alpha > 0.02 {
                let details = self.toast_target.is_none();
                let tw = (self.painter.measure_text_width(toast, FontStyle::Small)
                    + if details { 104. } else { 24. })
                .clamp(264., (self.width - 36.).clamp(264., 560.));
                let th = 34.0;
                let tr = Rect::new(self.width - tw - 18.0, self.height - th - 16.0, tw, th);
                let mut bg = t.ink;
                bg.a *= alpha;
                let mut fg = t.ink_inv;
                fg.a *= alpha;
                self.painter.fill_rounded_rect(tr, 8.0, &bg);
                let text_rect =
                    Rect::new(tr.x + 12., tr.y, tw - if details { 96. } else { 24. }, tr.h);
                self.painter
                    .draw_text(toast, text_rect, FontStyle::Small, TextAlign::Left, &fg);
                if let Some((key, _)) = self.toast_target {
                    self.push_hit(tr, UiAction::RevealAnomaly(key));
                } else {
                    self.painter.draw_text(
                        "详情 F8",
                        Rect::new(tr.x + tw - 78., tr.y, 66., tr.h),
                        FontStyle::Small,
                        TextAlign::Right,
                        &fg,
                    );
                    self.push_hit(tr, UiAction::ToggleMessageDetails);
                }
            }
        }

        if self.overlay.details.is_some() {
            self.draw_message_details();
        }

        if self.close_modal_open {
            self.draw_close_modal();
        }
        self.draw_extra_focus();
        if self.active_tab == ActiveTab::Processes
            && self.theme.high_contrast
            && !self.any_overlay_open()
            && !self.col_menu_open
            && let Some((pid, created)) = state.selected_process
            && let Some(hit) = self
                .hit_regions
                .iter()
                .find(|h| h.action == UiAction::SelectProcess(pid, created))
        {
            self.focus_ring(hit.rect);
        }
    }

    #[inline(never)]
    fn draw_scrollbar(&mut self) {
        self.list_scroll
            .draw_scrollbar(&self.painter, self.theme, self.hover_pos);
    }

    pub(crate) fn draw_process_icon(&mut self, exe_path: &str, rect: Rect) {
        let t = self.theme;
        self.icon_key.clear();
        self.icon_key
            .extend(exe_path.chars().flat_map(char::to_lowercase));
        let pixels = if exe_path.is_empty() {
            Some(None)
        } else {
            self.icon_cache.get_cached_key(&self.icon_key)
        };
        match pixels {
            Some(Some(px)) => {
                self.painter.draw_icon(
                    &self.icon_key,
                    Some(px.as_ref()),
                    rect,
                    t.subtle,
                    t.border,
                    t.text_2,
                );
            }
            Some(None) => {
                self.painter
                    .draw_icon("", None, rect, t.subtle, t.border, t.text_2);
            }
            None => {
                if !self.pending_icon_set.contains(&self.icon_key) {
                    self.pending_icon_set.insert(self.icon_key.clone());
                    self.pending_icons.push(exe_path.to_owned());
                }
                self.painter
                    .draw_icon("", None, rect, t.subtle, t.border, t.text_2);
            }
        }
    }

    #[inline(never)]
    fn draw_sidebar(&mut self, r: Rect, _state: &AppState, proc_count: usize) {
        let t = self.theme;
        self.painter
            .fill_rect_gradient(r, &t.sidebar_top, &t.sidebar_bottom, true);
        self.painter.draw_line(
            (r.x + r.w).round() - 0.5,
            r.y,
            (r.x + r.w).round() - 0.5,
            r.y + r.h,
            1.0,
            &t.border,
        );

        // Official VeltLogo (22x22 DIP from 512x512 viewBox)
        let logo_x = r.x + 14.0;
        let logo_y = r.y + 11.0;
        let ls = 22.0 / 512.0;
        let logo_box = Rect::new(
            logo_x + 24.0 * ls,
            logo_y + 24.0 * ls,
            464.0 * ls,
            464.0 * ls,
        );
        self.painter.fill_rounded_rect_gradient(
            logo_box,
            120.0 * ls,
            &t.accent_fill_a,
            &t.accent_fill_b,
        );
        self.painter.stroke_rounded_rect(
            logo_box,
            120.0 * ls,
            (16.0 * ls).max(0.75),
            &fade_color(t.accent_deep, 0.34),
        );
        let mark = |bx: f32, by: f32| Rect::new(logo_x + bx * ls, logo_y + by * ls, 0.0, 0.0);
        let v_left = mark(150.0, 160.0);
        let v_bottom = mark(256.0, 352.0);
        let v_right = mark(362.0, 160.0);
        let stroke = (46.0 * ls).max(1.6);
        for (a, b) in [(v_left, v_bottom), (v_bottom, v_right)] {
            self.painter
                .draw_line(a.x, a.y, b.x, b.y, stroke, &t.accent_deep);
        }
        for point in [v_left, v_bottom, v_right] {
            self.painter
                .fill_circle(point.x, point.y, stroke * 0.5, &t.accent_deep);
        }
        self.painter.fill_circle(
            logo_x + 380.0 * ls,
            logo_y + 148.0 * ls,
            (24.0 * ls).max(0.9),
            &fade_color(t.accent_deep, 0.55),
        );
        self.painter.draw_text(
            "Velvet Light",
            Rect::new(r.x + 40.0, r.y + 11.0, r.w - 46.0, 22.0),
            FontStyle::BodyMedium,
            TextAlign::Left,
            &t.text_1,
        );

        #[cfg(test)]
        self.sidebar_nav_rects.clear();

        let model_count = self
            .ai
            .as_ref()
            .map(|snapshot| snapshot.active_models())
            .filter(|count| *count > 0);

        let primary_nav = [
            (
                ActiveTab::Processes,
                SidebarIcon::Processes,
                "进程",
                Some(proc_count),
            ),
            (
                ActiveTab::Performance,
                SidebarIcon::Performance,
                "性能",
                None,
            ),
            (ActiveTab::Models, SidebarIcon::Models, "模型", model_count),
            (ActiveTab::Startup, SidebarIcon::Startup, "开机启动", None),
        ];

        let nav = shell_layout::SidebarNav::new(r.h);
        let selected = nav.button(self.active_tab.nav_index());
        let nav_y = *self.nav_indicator_y.get_or_insert(selected.y + 7.5);
        let nav_pill = Rect::new(selected.x, (nav_y - 7.5).round(), selected.w, selected.h);
        self.painter
            .fill_rounded_rect(nav_pill, 8.0, &t.accent_soft);
        self.painter
            .stroke_rounded_rect(nav_pill, 8.0, 1.0, &fade_color(t.accent, 0.20));

        if nav.headings {
            self.painter.draw_text(
                "系统",
                Rect::new(r.x + 18.0, r.y + 48.0, r.w - 36.0, 16.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
        }
        for (tab, icon, label, badge) in primary_nav {
            self.draw_nav_button(nav.button(tab.nav_index()), tab, icon, label, badge);
        }

        self.painter
            .draw_line(r.x, nav.divider, r.x + r.w, nav.divider, 1.0, &t.border);
        let settings_btn = nav.button(ActiveTab::Settings.nav_index());
        self.draw_nav_button(
            settings_btn,
            ActiveTab::Settings,
            SidebarIcon::Settings,
            "设置",
            None,
        );
        let ver_div_y = nav.version_divider;
        self.painter
            .draw_line(r.x, ver_div_y, r.x + r.w, ver_div_y, 1.0, &t.border);
        let arch_label = if cfg!(target_arch = "aarch64") {
            "ARM64"
        } else {
            "x64"
        };
        let footer_color = t.text_3;
        self.painter.draw_text(
            concat!("v", env!("CARGO_PKG_VERSION")),
            nav.version(),
            FontStyle::SmallMono,
            TextAlign::Left,
            &footer_color,
        );
        self.painter.draw_text(
            arch_label,
            nav.architecture(),
            FontStyle::SmallMono,
            TextAlign::Right,
            &footer_color,
        );
    }

    fn draw_nav_button(
        &mut self,
        btn: Rect,
        tab: ActiveTab,
        icon: SidebarIcon,
        label: &str,
        badge: Option<usize>,
    ) {
        let t = self.theme;
        let active = self.active_tab == tab;
        let hovered = !self.any_overlay_open()
            && !self.col_menu_open
            && btn.contains(self.hover_pos.0, self.hover_pos.1);

        if active {
            self.painter
                .fill_rounded_rect_gradient(btn, 8.0, &t.nav_wash_a, &t.nav_wash_b);
            self.painter.fill_rounded_rect(
                Rect::new(btn.x, btn.y + 8.0, 2.5, (btn.h - 16.0).max(4.0)),
                1.25,
                &t.accent_deep,
            );
        } else if hovered {
            self.painter.fill_rounded_rect(btn, 8.0, &t.hover);
        }

        let icon_rect = sidebar_icon_rect(btn, self.painter.font_scale());
        let fg = if active { t.accent_deep } else { t.text_2 };
        self.painter.draw_sidebar_icon(icon, icon_rect, fg);

        let label_x = icon_rect.x + icon_rect.w + 8.0;
        let label_right = if badge.is_some() {
            btn.x + btn.w - 44.0
        } else {
            btn.x + btn.w - 10.0
        };
        self.painter.draw_text(
            label,
            Rect::new(label_x, btn.y, (label_right - label_x).max(0.0), btn.h),
            if active {
                FontStyle::BodyMedium
            } else {
                FontStyle::Body
            },
            TextAlign::Left,
            &fg,
        );

        if let Some(cnt) = badge {
            self.painter.draw_text(
                format_text(&mut self.fmt_buf, format_args!("{cnt}")),
                Rect::new(btn.x + btn.w - 42.0, btn.y, 32.0, btn.h),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_3,
            );
        }

        #[cfg(test)]
        self.sidebar_nav_rects.push((tab, btn, icon_rect));

        self.push_hit(btn, UiAction::SelectTab(tab));
    }

    #[inline(never)]
    fn draw_header(&mut self, r: Rect, state: &AppState) {
        let t = self.theme;
        #[cfg(test)]
        self.header_control_rects.clear();
        let line_y = (r.y + r.h).round() - 0.5;
        self.painter
            .draw_line(r.x, line_y, r.x + r.w, line_y, 1.0, &t.border);

        if self.perf_compact {
            self.draw_outline_btn(
                Rect::new(r.x + r.w - 284.0, r.y + 8.0, 98.0, 28.0),
                "退出简洁",
                false,
                false,
                UiAction::TogglePerfCompact,
            );
            self.draw_window_controls(r);
            return;
        }

        let ctrl_y = (r.y + (r.h - 28.0) * 0.5).round();
        let right_edge = r.x + r.w - 226.0;
        let crumb = self.active_tab.title();
        let crumb_w = self
            .painter
            .measure_text_width(crumb, FontStyle::BodyMedium)
            .ceil()
            + 6.;
        let mut left_end = r.x + 8.;
        if r.x + 20. + crumb_w + 24.0 <= right_edge {
            let crumb_r = Rect::new(r.x + 20., r.y, crumb_w, r.h);
            self.painter.draw_text(
                crumb,
                crumb_r,
                FontStyle::BodyMedium,
                TextAlign::Left,
                &t.text_1,
            );
            #[cfg(test)]
            self.header_control_rects.push(crumb_r);
            left_end = crumb_r.x + crumb_r.w;
        }
        let stat_w = 112.0;
        let div_x = (left_end + 4.0).round() + 0.5;
        let stat_x = div_x + 8.0;
        if stat_x + stat_w <= right_edge {
            self.painter.draw_line(
                div_x,
                ctrl_y + 7.0,
                div_x,
                ctrl_y + 21.0,
                1.0,
                &t.border_strong,
            );
            let stat_r = Rect::new(stat_x, ctrl_y, stat_w, 28.0);
            let stat_hov =
                !self.any_overlay_open() && stat_r.contains(self.hover_pos.0, self.hover_pos.1);
            if stat_hov {
                self.painter.fill_rounded_rect(stat_r, 8.0, &t.hover);
            }
            let dot_c = if state.paused { t.amber } else { t.accent };
            self.painter
                .fill_circle(stat_r.x + 10.0, stat_r.y + stat_r.h * 0.5, 3.0, &dot_c);
            let stat_text = if let Some(snap) = &state.latest {
                let s = &snap.summary;
                if let Some(cpu) = s.cpu_rate() {
                    format_text(
                        &mut self.fmt_buf,
                        format_args!(
                            "{:>2.0}% · {:>4.1}G",
                            Fixed::new(cpu),
                            Fixed::new(s.memory_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
                        ),
                    )
                } else {
                    format_text(
                        &mut self.fmt_buf,
                        format_args!(
                            "— · {:>4.1}G",
                            Fixed::new(s.memory_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
                        ),
                    )
                }
            } else {
                "—% · —.-G"
            };
            self.painter.draw_text(
                stat_text,
                Rect::new(stat_r.x + 18.0, stat_r.y, stat_r.w - 22.0, stat_r.h),
                FontStyle::SmallMono,
                TextAlign::Left,
                &if stat_hov { t.text_1 } else { t.text_3 },
            );
            self.push_hit(stat_r, UiAction::SelectTab(ActiveTab::Performance));
            #[cfg(test)]
            self.header_control_rects.push(stat_r);
        }
        self.draw_window_controls(r);
    }

    #[inline(never)]
    fn draw_window_controls(&mut self, r: Rect) {
        let t = self.theme;
        let cap_x = r.x + r.w - 176.0;
        let lang_r = Rect::new(cap_x - 36.0, r.y + (r.h - 28.0) * 0.5, 30.0, 28.0);
        let lang_hovered =
            !self.any_overlay_open() && lang_r.contains(self.hover_pos.0, self.hover_pos.1);
        if lang_hovered {
            self.painter.fill_rounded_rect(lang_r, 6.0, &t.hover);
        }
        let lang_label = if i18n::language() == i18n::Language::En {
            "EN"
        } else {
            "中"
        };
        self.painter.draw_text(
            lang_label,
            lang_r,
            FontStyle::Small,
            TextAlign::Center,
            if lang_hovered { &t.text_1 } else { &t.text_2 },
        );
        self.push_hit(lang_r, UiAction::ToggleLanguage);
        #[cfg(test)]
        self.header_control_rects.push(lang_r);
        let pin_r = Rect::new(cap_x, r.y, 44.0, r.h - 1.0);
        let pin_hovered =
            !self.any_overlay_open() && pin_r.contains(self.hover_pos.0, self.hover_pos.1);
        if self.always_on_top {
            let pill_r = Rect::new(pin_r.x + 7.0, pin_r.y + 8.0, 30.0, pin_r.h - 16.0);
            self.painter.fill_rounded_rect(pill_r, 6.0, &t.accent_soft);
        } else if pin_hovered {
            self.painter.fill_rect(pin_r, &t.hover);
        }
        let px = (pin_r.x + pin_r.w * 0.5).round();
        let py = (pin_r.y + pin_r.h * 0.5).round();
        let pin_col = if self.always_on_top {
            t.accent
        } else if pin_hovered {
            t.text_1
        } else {
            t.text_2
        };
        let segments = if self.always_on_top {
            &[
                [-4.0, -5.5, 4.0, -5.5, 1.4],
                [-2.5, -5.5, -3.0, -0.5, 1.3],
                [2.5, -5.5, 3.0, -0.5, 1.3],
                [-5.0, -0.5, 5.0, -0.5, 1.4],
                [0.0, -0.5, 0.0, 6.5, 1.5],
            ]
        } else {
            &[
                [-0.5, -6.0, 5.0, -0.5, 1.3],
                [-1.5, -4.5, -4.0, -0.5, 1.2],
                [3.5, 0.5, -0.5, 3.0, 1.2],
                [-5.5, -1.5, 0.5, 4.5, 1.3],
                [-2.5, 1.5, -6.5, 5.5, 1.4],
            ]
        };
        for &[x0, y0, x1, y1, width] in segments {
            self.painter
                .draw_line(px + x0, py + y0, px + x1, py + y1, width, &pin_col);
        }
        self.push_hit(pin_r, UiAction::ToggleAlwaysOnTop);
        #[cfg(test)]
        self.header_control_rects.push(pin_r);

        let max_glyph = if self.is_maximized { "❐" } else { "☐" };
        let caps = [
            ("─", UiAction::WinMinimize, false),
            (max_glyph, UiAction::WinMaximize, false),
            ("✕", UiAction::WinClose, true),
        ];
        for (i, (glyph, action, is_close)) in caps.into_iter().enumerate() {
            let cr = Rect::new(cap_x + (i + 1) as f32 * 44.0, r.y, 44.0, r.h - 1.0);
            let hovered =
                !self.any_overlay_open() && cr.contains(self.hover_pos.0, self.hover_pos.1);
            if hovered {
                self.painter
                    .fill_rect(cr, &if is_close { t.danger } else { t.hover });
            }
            self.painter.draw_text(
                glyph,
                cr,
                FontStyle::Small,
                TextAlign::Center,
                &if hovered && is_close {
                    t.ink_inv
                } else {
                    t.text_2
                },
            );
            self.push_hit(cr, action);
            #[cfg(test)]
            self.header_control_rects.push(cr);
        }
    }

    pub(crate) fn draw_page_header(
        &self,
        r: Rect,
        title: &str,
        subtitle: &str,
        right_text: &str,
    ) -> Rect {
        let t = self.theme;
        let hdr = Rect::new(r.x, r.y, r.w, PAGE_HEADER_H);
        let line_y = (hdr.y + hdr.h).round() - 0.5;
        let split = (hdr.w * 0.55).round();
        self.painter.fill_rect(
            Rect::new(hdr.x, line_y, split, 1.0),
            &fade_color(t.accent_fill_a, 0.55),
        );
        self.painter.fill_rect(
            Rect::new(hdr.x + split, line_y, (hdr.w - split).max(0.0), 1.0),
            &fade_color(t.accent_fill_b, 0.38),
        );
        self.painter.fill_rounded_rect(
            Rect::new(hdr.x + 12.0, hdr.y + 11.0, 3.0, 9.0),
            1.5,
            &t.accent_fill_a,
        );
        self.painter.fill_rounded_rect(
            Rect::new(hdr.x + 12.0, hdr.y + 20.0, 3.0, 9.0),
            1.5,
            &t.accent_fill_b,
        );
        self.painter.draw_text(
            title,
            Rect::new(hdr.x + 22.0, hdr.y + 10.0, hdr.w - 200.0, 20.0),
            FontStyle::Brand,
            TextAlign::Left,
            &t.text_1,
        );
        self.painter.draw_text(
            subtitle,
            Rect::new(hdr.x + 22.0, hdr.y + 32.0, hdr.w - 200.0, 16.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );
        self.painter.draw_text(
            right_text,
            Rect::new(hdr.x + hdr.w - 180.0, hdr.y + 18.0, 158.0, 20.0),
            FontStyle::SmallMono,
            TextAlign::Right,
            &t.text_3,
        );
        Rect::new(
            r.x,
            r.y + PAGE_HEADER_H,
            r.w,
            (r.h - PAGE_HEADER_H).max(1.0),
        )
    }

    pub fn palette_suggestions(&self, state: &AppState) -> Arc<[(String, String, String)]> {
        let mut cache = self.palette_cache.borrow_mut();
        if cache.0 == state.view_rev && cache.1 == self.palette_input && cache.3 == self.is_elevated
        {
            return cache.2.clone();
        }
        let q = self.palette_input.trim().to_ascii_lowercase();
        let mut items = vec![
            (
                "kill :<端口>".to_owned(),
                "查看匹配的进程，核对目标后再操作".to_owned(),
                "kill :".to_owned(),
            ),
            (
                "lock <path>".to_owned(),
                "查文件被哪个进程锁定占用".to_owned(),
                "lock ".to_owned(),
            ),
            (
                "svc restart <name>".to_owned(),
                "启动 / 停止 / 重启 Windows 服务".to_owned(),
                "svc restart ".to_owned(),
            ),
            (
                "eco <pid|name>".to_owned(),
                "为进程开启效率模式 (EcoQoS)".to_owned(),
                "eco ".to_owned(),
            ),
            (
                "trim <pid|name>".to_owned(),
                "清理进程闲置工作集内存".to_owned(),
                "trim ".to_owned(),
            ),
            (
                "clean mem".to_owned(),
                "温和清理系统内存（工作集 + 低优先级备用列表）".to_owned(),
                "clean mem".to_owned(),
            ),
            (
                "clean mem deep".to_owned(),
                "深度清理系统内存（全量备用列表 + 系统缓存 + 落盘）".to_owned(),
                "clean mem deep".to_owned(),
            ),
            (
                "flush dns".to_owned(),
                "刷新系统 DNS 解析缓存 (DnsFlushResolverCache)".to_owned(),
                "flush dns".to_owned(),
            ),
            (
                "theme dark".to_owned(),
                "切换到深色主题".to_owned(),
                "theme dark".to_owned(),
            ),
            (
                "theme light".to_owned(),
                "切换到浅色主题".to_owned(),
                "theme light".to_owned(),
            ),
            (
                "run".to_owned(),
                "运行新任务（支持管理员身份）".to_owned(),
                "run".to_owned(),
            ),
            (
                "tab 进程".to_owned(),
                "跳转到进程列表".to_owned(),
                "tab processes".to_owned(),
            ),
            (
                "tab 性能".to_owned(),
                "跳转到性能与 GPU 监控".to_owned(),
                "tab performance".to_owned(),
            ),
            (
                "tab 服务".to_owned(),
                "跳转到 Windows 服务".to_owned(),
                "tab services".to_owned(),
            ),
            (
                "tab 用户".to_owned(),
                "跳转到用户与会话".to_owned(),
                "tab users".to_owned(),
            ),
            (
                "tab 设置".to_owned(),
                "跳转到设置与自动规则".to_owned(),
                "tab settings".to_owned(),
            ),
        ];
        if let Some(snap) = &state.latest {
            for p in snap.processes.iter().take(40) {
                if p.pid > 4 {
                    items.push((
                        format!("{} (PID {})", p.name, p.pid),
                        "定位到进程专业检查器".to_owned(),
                        format!("pid {}", p.pid),
                    ));
                }
            }
        }
        let suggestions = items
            .into_iter()
            .filter(|(_, _, cmd)| !self.is_elevated || cmd != "elevate")
            .filter(|(lbl, desc, cmd)| {
                q.is_empty()
                    || lbl.to_ascii_lowercase().contains(&q)
                    || desc.to_ascii_lowercase().contains(&q)
                    || cmd.to_ascii_lowercase().contains(&q)
            })
            .take(8)
            .collect::<Vec<_>>();
        cache.0 = state.view_rev;
        cache.1.clone_from(&self.palette_input);
        cache.2 = suggestions.into();
        cache.3 = self.is_elevated;
        cache.2.clone()
    }

    #[inline(never)]
    fn draw_command_palette(&mut self, state: &AppState) {
        let t = self.theme;
        let alpha = if self.palette_open && self.palette_progress <= 0.01 {
            1.0
        } else {
            self.palette_progress.clamp(0.0, 1.0)
        };
        let overlay = D2D1_COLOR_F {
            r: 0.06,
            g: 0.09,
            b: 0.16,
            a: 0.28 * alpha,
        };
        self.painter
            .fill_rect(Rect::new(0.0, 0.0, self.width, self.height), &overlay);
        self.push_hit(
            Rect::new(0.0, 0.0, self.width, self.height),
            UiAction::ClosePalette,
        );

        let suggestions = self.palette_suggestions(state);
        let pw = (self.width - 80.0)
            .clamp(560.0, 660.0)
            .min(self.width - 24.0)
            .max(320.0);
        let hint_h = 28.0;
        let ph = 64.0 + (suggestions.len().max(1) as f32) * 34.0 + 8.0 + hint_h;
        let slide_y = ((1.0 - alpha) * 10.0).round();
        let card = Rect::new(((self.width - pw) * 0.5).round(), 88.0 - slide_y, pw, ph);

        self.painter.draw_shadow_rounded_rect(card, 12.0, alpha);
        self.painter
            .fill_rounded_rect(card, 12.0, &fade_color(t.surface, alpha));
        self.painter
            .stroke_rounded_rect(card, 12.0, 1.0, &fade_color(t.border_strong, alpha));
        self.push_hit(card, UiAction::None);

        let inp = Rect::new(card.x + 14.0, card.y + 14.0, pw - 28.0, 36.0);
        let has_palette_input = !self.palette_input.is_empty();
        let palette_txt = std::mem::take(&mut self.palette_input);
        self.draw_text_input(TextInputSpec {
            rect: inp,
            text: &palette_txt,
            placeholder: "输入完整指令或搜索进程，点击建议可填入示例…",
            font: FontStyle::SmallMono,
            radius: 8.0,
            bg: t.subtle,
            border: t.border_strong,
            pad_left: 12.0,
            pad_right: if has_palette_input { 36.0 } else { 58.0 },
            focused: true,
            alpha: 1.0,
            focus_action: None,
            clear_action: has_palette_input.then_some((
                UiAction::ClearPaletteInput,
                widgets::CloseBtnStyle::Ghost,
                true,
            )),
        });
        self.palette_input = palette_txt;
        if !has_palette_input {
            self.painter.draw_text(
                "Esc",
                Rect::new(inp.x + inp.w - 46.0, inp.y, 36.0, inp.h),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_3,
            );
        }

        let mut sy = card.y + 60.0;
        let sel = self
            .palette_selected
            .min(suggestions.len().saturating_sub(1));
        for (idx, (lbl, desc, _)) in suggestions.iter().enumerate() {
            let sr = Rect::new(card.x + 10.0, sy, pw - 20.0, 32.0);
            let hovered = sr.contains(self.hover_pos.0, self.hover_pos.1);
            let pressed = hovered && self.mouse_down;
            let active = idx == sel;
            if pressed || active {
                self.painter.fill_rounded_rect(sr, 7.0, &t.selected);
            } else if hovered {
                self.painter.fill_rounded_rect(sr, 7.0, &t.hover);
            }
            let lbl_w = (sr.w * 0.52).round();
            self.painter.draw_text(
                lbl,
                Rect::new(sr.x + 12.0, sr.y, lbl_w, sr.h),
                FontStyle::SmallMono,
                TextAlign::Left,
                &t.text_1,
            );
            self.painter.draw_text(
                desc,
                Rect::new(sr.x + lbl_w + 8.0, sr.y, sr.w - lbl_w - 20.0, sr.h),
                FontStyle::Small,
                TextAlign::Right,
                &if hovered || active {
                    t.text_2
                } else {
                    t.text_3
                },
            );
            self.push_hit(sr, UiAction::ExecutePaletteIdx(idx));
            sy += 34.0;
        }

        let hint_y = card.y + card.h - hint_h;
        let div_y = hint_y.round() + 0.5;
        self.painter.draw_line(
            card.x + 12.0,
            div_y,
            card.x + card.w - 12.0,
            div_y,
            1.0,
            &t.border,
        );
        self.painter.draw_text(
            "↑↓ 选择  ·  Tab 或点击填入  ·  Enter 提交输入  ·  Esc 关闭",
            Rect::new(card.x + 14.0, hint_y, card.w - 28.0, hint_h),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );
    }

    #[inline(never)]
    fn draw_run_modal(&mut self) {
        let t = self.theme;
        let alpha = self.modal_progress.clamp(0.0, 1.0);
        let overlay = D2D1_COLOR_F {
            r: 0.06,
            g: 0.09,
            b: 0.16,
            a: 0.28 * alpha,
        };
        self.painter
            .fill_rect(Rect::new(0.0, 0.0, self.width, self.height), &overlay);
        if self.run_modal_open {
            self.push_hit(
                Rect::new(0.0, 0.0, self.width, self.height),
                UiAction::CloseRunModal,
            );
        }

        let mw = 400.0;
        let mh = 196.0;
        let y_off = (1.0 - alpha) * 10.0;
        let card = Rect::new(
            (self.width - mw) * 0.5,
            (self.height - mh) * 0.5 + y_off,
            mw,
            mh,
        );
        self.painter.draw_shadow_rounded_rect(card, 12.0, alpha);
        self.painter
            .fill_rounded_rect(card, 12.0, &fade_color(t.surface, alpha));
        self.painter
            .stroke_rounded_rect(card, 12.0, 1.0, &fade_color(t.border_strong, alpha));
        if self.run_modal_open {
            self.push_hit(card, UiAction::None);
        }

        let px = card.x + 18.0;
        let pw = card.w - 36.0;
        self.painter.draw_text(
            "运行新任务",
            Rect::new(px, card.y + 16.0, pw, 22.0),
            FontStyle::Brand,
            TextAlign::Left,
            &fade_color(t.text_1, alpha),
        );
        self.painter.draw_text(
            "输入程序、文件夹、文档或命令名称，Velt 将为你打开它。",
            Rect::new(px, card.y + 40.0, pw, 16.0),
            FontStyle::Small,
            TextAlign::Left,
            &fade_color(t.text_3, alpha),
        );

        let inp = Rect::new(px, card.y + 68.0, pw, 34.0);
        let run_input_focused = self.is_input_focused(FocusedInput::RunInput);
        let run_txt = std::mem::take(&mut self.run_input);
        self.draw_text_input(TextInputSpec {
            rect: inp,
            text: &run_txt,
            placeholder: "例如: cmd.exe, wt, powershell",
            font: FontStyle::Mono,
            radius: 8.0,
            bg: t.subtle,
            border: if run_input_focused {
                t.focus
            } else {
                t.border_strong
            },
            pad_left: 10.0,
            pad_right: 10.0,
            focused: run_input_focused,
            alpha,
            focus_action: Some(UiAction::FocusRunInput),
            clear_action: None,
        });
        self.run_input = run_txt;

        let chk_row = Rect::new(px, card.y + 114.0, 200.0, 22.0);
        widgets::draw_checkbox_row(
            &self.painter,
            &t,
            self.hover_pos,
            self.mouse_down,
            &mut self.hit_regions,
            chk_row,
            "以管理员权限运行此任务",
            self.run_as_admin,
            true,
            alpha,
            UiAction::ToggleRunAsAdmin,
        );

        let cancel_r = Rect::new(card.x + card.w - 18.0 - 132.0, card.y + 148.0, 62.0, 30.0);
        let ok_r = Rect::new(card.x + card.w - 18.0 - 62.0, card.y + 148.0, 62.0, 30.0);
        self.draw_outline_btn_inner(
            cancel_r,
            "取消",
            false,
            false,
            if self.run_modal_open {
                UiAction::CloseRunModal
            } else {
                UiAction::None
            },
            self.run_modal_open,
            alpha,
            FontStyle::Small,
        );
        self.draw_primary_btn_inner(
            ok_r,
            "确定",
            if self.run_modal_open {
                UiAction::SubmitRunModal
            } else {
                UiAction::None
            },
            self.run_modal_open,
            alpha,
        );
    }

    #[inline(never)]
    fn draw_col_picker_modal(&mut self) {
        let t = self.theme;
        let card = widgets::draw_modal_card(
            &self.painter,
            &t,
            &mut self.hit_regions,
            Rect::new(0.0, 0.0, self.width, self.height),
            (440.0, 420.0),
            0.28,
            UiAction::CloseColPicker,
        );

        let px = card.x + 20.0;
        let pw = card.w - 40.0;
        self.painter.draw_text(
            "选择进程列表显示列",
            Rect::new(px, card.y + 18.0, pw, 22.0),
            FontStyle::Brand,
            TextAlign::Left,
            &t.text_1,
        );
        self.painter.draw_text(
            "勾选常规列或按需采集的性能扩展列（取消勾选后即停止额外采集）",
            Rect::new(px, card.y + 42.0, pw, 18.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );

        let regular = [
            ("状态", self.show_col_status, UiAction::ToggleProcCol(0)),
            ("GPU %", self.show_col_gpu, UiAction::ToggleProcCol(1)),
            ("磁盘速率", self.show_col_disk, UiAction::ToggleProcCol(2)),
            ("网络速率", self.show_col_net, UiAction::ToggleProcCol(3)),
            (
                "线程 / 句柄",
                self.show_col_threads,
                UiAction::ToggleProcCol(4),
            ),
        ];

        let col_gap = 12.0;
        let col_w = (pw - col_gap) * 0.5;
        let row_h = 30.0;
        let start_y = card.y + 72.0;
        let total = regular.len() + tabs::processes::EXTRA_PROC_COLS.len();
        let rows_per_col = total.div_ceil(2);

        for idx in 0..total {
            let (label, checked, action) = if idx < regular.len() {
                let (lbl, on, act) = &regular[idx];
                (*lbl, *on, act.clone())
            } else {
                let spec = &tabs::processes::EXTRA_PROC_COLS[idx - regular.len()];
                (
                    spec.label,
                    (self.proc_extra_cols & spec.bit) != 0,
                    UiAction::ToggleExtraProcCol(spec.bit),
                )
            };
            let c = idx / rows_per_col;
            let r = idx % rows_per_col;
            let ix = px + c as f32 * (col_w + col_gap);
            let iy = start_y + r as f32 * row_h;
            let ir = Rect::new(ix, iy, col_w, row_h - 2.0);
            let hov = ir.contains(self.hover_pos.0, self.hover_pos.1);
            if hov {
                self.painter.fill_rounded_rect(ir, 6.0, &t.hover);
            }
            let box_r = Rect::new(ir.x + 8.0, ir.y + (ir.h - 14.0) * 0.5, 14.0, 14.0);
            widgets::draw_checkbox(
                &self.painter,
                &t,
                box_r,
                checked,
                false,
                false,
                t.panel,
                1.0,
            );
            self.painter.draw_text(
                label,
                Rect::new(ir.x + 28.0, ir.y, ir.w - 32.0, ir.h),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_1,
            );
            self.push_hit(ir, action);
        }

        let reset_r = Rect::new(px, card.y + card.h - 46.0, 92.0, 30.0);
        self.draw_outline_btn(reset_r, "恢复默认", false, false, UiAction::ResetProcCols);
        let ok_r = Rect::new(card.x + card.w - 94.0, card.y + card.h - 46.0, 74.0, 30.0);
        self.draw_primary_btn_inner(ok_r, "完成", UiAction::CloseColPicker, true, 1.0);
    }

    #[inline(never)]
    fn draw_delete_confirm_modal(&mut self) {
        let Some(target) = self.delete_confirm.as_ref() else {
            return;
        };
        let mut body_buf = std::mem::take(&mut self.fmt_buf);
        let (title, confirm_lbl, confirm_action) = match target {
            DeleteConfirmTarget::Process(preview) => {
                let warning = if preview.tree {
                    "该树内的程序会退出，未保存的工作将丢失。"
                } else {
                    "进程及其全部连接将关闭，未保存的工作会丢失。"
                };
                format_text(
                    &mut body_buf,
                    format_args!("{warning}\n{}", preview.description()),
                );
                (
                    if preview.tree {
                        "确认结束进程树"
                    } else {
                        "确认结束进程"
                    },
                    "确认结束",
                    UiAction::ConfirmEndProcess(preview.clone()),
                )
            }
            DeleteConfirmTarget::Startup {
                id,
                name,
                is_folder,
            } => {
                if *is_folder {
                    format_text(
                        &mut body_buf,
                        format_args!("将把启动目录条目移至回收站。\n{name}"),
                    );
                } else {
                    format_text(
                        &mut body_buf,
                        format_args!("将移除对应的注册表启动项。\n{name}"),
                    );
                }
                (
                    "确认删除启动项",
                    "确认删除",
                    UiAction::ConfirmDeleteStartup(id.clone()),
                )
            }
        };
        self.draw_confirm_modal(
            (440.0, 246.0),
            title,
            &body_buf,
            44.0,
            confirm_lbl,
            UiAction::CancelDeleteConfirm,
            confirm_action,
        );
        self.fmt_buf = body_buf;
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(crate) fn draw_confirm_modal(
        &mut self,
        size: (f32, f32),
        title: &str,
        body: &str,
        body_h: f32,
        confirm_label: &str,
        cancel_action: UiAction,
        confirm_action: UiAction,
    ) {
        let t = self.theme;
        let card = widgets::draw_modal_card(
            &self.painter,
            &t,
            &mut self.hit_regions,
            Rect::new(0.0, 0.0, self.width, self.height),
            size,
            0.28,
            cancel_action.clone(),
        );
        let px = card.x + 18.0;
        let pw = card.w - 36.0;
        self.painter.draw_text(
            title,
            Rect::new(px, card.y + 18.0, pw, 22.0),
            FontStyle::Brand,
            TextAlign::Left,
            &t.text_1,
        );
        if self.delete_confirm.is_some() && matches!(cancel_action, UiAction::CancelDeleteConfirm) {
            let (warning, object) = body.split_once('\n').unwrap_or((body, ""));
            self.painter.draw_text(
                warning,
                Rect::new(px, card.y + 46., pw, 22.),
                FontStyle::BodyMedium,
                TextAlign::Left,
                &t.text_1,
            );
            self.overlay.pages = overlay_navigation::draw_pages(
                &self.painter,
                object,
                Rect::new(px, card.y + 74., pw, 80.),
                self.overlay.page,
                4,
                &t.text_2,
            );
            if self.overlay.pages > 1 {
                self.painter.draw_text(
                    format_text(
                        &mut self.fmt_buf,
                        format_args!(
                            "对象 {}/{} · PgUp/PgDn 查看全名",
                            self.overlay.page + 1,
                            self.overlay.pages
                        ),
                    ),
                    Rect::new(px, card.y + 158., pw, 22.),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_2,
                );
            }
            self.overlay.confirm_action = Some(confirm_action.clone());
        } else {
            self.painter.draw_text(
                body,
                Rect::new(px, card.y + 44., pw, body_h),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_2,
            );
        }
        let cancel_r = Rect::new(card.x + card.w - 178.0, card.y + card.h - 46.0, 74.0, 30.0);
        self.draw_outline_btn(cancel_r, "取消", false, false, cancel_action);
        let ok_r = Rect::new(card.x + card.w - 96.0, card.y + card.h - 46.0, 78.0, 30.0);
        self.draw_primary_btn_inner(ok_r, confirm_label, confirm_action, true, 1.0);
        if self.delete_confirm.is_some() {
            self.focus_ring(if self.overlay.confirm == Some(1) {
                ok_r
            } else {
                cancel_r
            });
        }
    }

    #[inline(never)]
    fn draw_close_modal(&mut self) {
        let t = self.theme;
        let card = widgets::draw_modal_card(
            &self.painter,
            &t,
            &mut self.hit_regions,
            Rect::new(0.0, 0.0, self.width, self.height),
            (420.0, 186.0),
            0.34,
            UiAction::CloseModalCancel,
        );

        let px = card.x + 20.0;
        let pw = card.w - 40.0;
        self.painter.draw_text(
            "关闭 Velt",
            Rect::new(px, card.y + 18.0, pw, 22.0),
            FontStyle::Brand,
            TextAlign::Left,
            &t.text_1,
        );
        self.painter.draw_text(
            "点击关闭按钮时，你希望如何处理？",
            Rect::new(px, card.y + 44.0, pw, 18.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_2,
        );

        let chk_row = Rect::new(px, card.y + 80.0, 232.0, 24.0);
        widgets::draw_checkbox_row(
            &self.painter,
            &t,
            self.hover_pos,
            self.mouse_down,
            &mut self.hit_regions,
            chk_row,
            "记住我的选择，之后不再询问",
            self.close_modal_remember,
            false,
            1.0,
            UiAction::CloseModalToggleRemember,
        );

        let btn_y = card.y + card.h - 18.0 - 32.0;
        let cancel_r = Rect::new(card.x + card.w - 20.0 - 68.0, btn_y, 68.0, 32.0);
        let exit_r = Rect::new(cancel_r.x - 8.0 - 88.0, btn_y, 88.0, 32.0);
        let min_r = Rect::new(exit_r.x - 8.0 - 108.0, btn_y, 108.0, 32.0);

        self.draw_primary_btn_inner(
            min_r,
            "最小化到托盘",
            UiAction::CloseModalMinimizeToTray,
            true,
            1.0,
        );
        self.draw_outline_btn_inner(
            exit_r,
            "直接退出",
            false,
            true,
            UiAction::CloseModalExit,
            true,
            1.0,
            FontStyle::Small,
        );
        self.draw_outline_btn_inner(
            cancel_r,
            "取消",
            false,
            false,
            UiAction::CloseModalCancel,
            true,
            1.0,
            FontStyle::Small,
        );
        self.focus_ring([cancel_r, chk_row, min_r, exit_r][self.overlay.close.unwrap_or(0)]);
    }

    #[inline(never)]
    fn draw_context_menu(&mut self) {
        let t = self.theme;
        let alpha = self.menu_progress.clamp(0.0, 1.0);
        let has_title = !self.context_menu.title.is_empty();
        let (menu_r, mut iy, full_h) =
            self.context_menu
                .compute_main_rect(self.width, self.height, alpha);
        let max_h = (self.height - MENU_MARGIN * 2.0).max(120.0);
        if full_h <= max_h {
            self.context_menu_scroll = 0.0;
        } else {
            self.context_menu_scroll = self.context_menu_scroll.clamp(0.0, full_h - max_h);
        }
        let mx = menu_r.x;
        let my = menu_r.y;

        // Catch clicks outside menu to close it cleanly.
        self.push_hit(
            Rect::new(0.0, 0.0, self.width, self.height),
            UiAction::CloseContextMenu,
        );

        self.painter.draw_shadow_rounded_rect(menu_r, 9.0, alpha);
        self.painter
            .fill_rounded_rect(menu_r, 9.0, &fade_color(t.surface, alpha));
        self.painter
            .stroke_rounded_rect(menu_r, 9.0, 1.0, &fade_color(t.border_strong, alpha));
        self.push_hit(menu_r, UiAction::None);

        if has_title {
            self.painter.draw_text(
                &self.context_menu.title,
                Rect::new(mx + 14.0, my + 4.0, MENU_W - 28.0, 22.0),
                FontStyle::SmallMono,
                TextAlign::Left,
                &fade_color(t.text_3, alpha),
            );
            let div_y = (my + 28.0).round() + 0.5;
            self.painter.draw_line(
                mx + 8.0,
                div_y,
                mx + MENU_W - 8.0,
                div_y,
                1.0,
                &fade_color(t.border, alpha),
            );
        }
        let items_clip = Rect::new(
            mx,
            iy,
            MENU_W,
            (menu_r.y + menu_r.h - MENU_PAD - iy).max(1.0),
        );
        let hit_start = self.hit_regions.len();
        let _clip = self.painter.push_clip(items_clip);
        iy -= self.context_menu_scroll;
        let mut active_parent_rect = None;
        for (idx, item) in self.context_menu.items.iter().enumerate() {
            if item.separator_before {
                let sy = (iy + 3.0).round() + 0.5;
                self.painter.draw_line(
                    mx + 8.0,
                    sy,
                    mx + MENU_W - 8.0,
                    sy,
                    1.0,
                    &fade_color(t.border, alpha),
                );
                iy += MENU_SEP_H;
            }
            let ih = ContextMenuState::item_height(item);
            let ir = Rect::new(mx + 5.0, iy, MENU_W - 10.0, ih);
            let is_submenu_parent = !item.submenu.is_empty();
            let is_submenu_open = self.context_menu.active_submenu == Some(idx);
            if is_submenu_open {
                active_parent_rect = Some(ir);
            }
            let hovered = item.enabled
                && items_clip.contains(self.hover_pos.0, self.hover_pos.1)
                && ir.contains(self.hover_pos.0, self.hover_pos.1);
            let pressed = hovered && self.mouse_down;
            if pressed {
                let bg = if item.danger {
                    D2D1_COLOR_F {
                        r: 0.86,
                        g: 0.15,
                        b: 0.15,
                        a: 0.22 * alpha,
                    }
                } else {
                    fade_color(t.selected, alpha)
                };
                self.painter.fill_rounded_rect(ir, 6.0, &bg);
            } else if hovered || is_submenu_open {
                let bg = if item.danger {
                    D2D1_COLOR_F {
                        r: 0.86,
                        g: 0.15,
                        b: 0.15,
                        a: 0.12 * alpha,
                    }
                } else {
                    fade_color(t.hover, alpha)
                };
                self.painter.fill_rounded_rect(ir, 6.0, &bg);
            }
            if self.overlay.menu == Some(idx) {
                self.painter.stroke_rounded_rect(ir, 5., 1.5, &t.focus);
            }
            let fg = if !item.enabled {
                t.text_3
            } else if item.danger {
                t.danger
            } else {
                t.text_1
            };
            self.painter.draw_text(
                item.label,
                Rect::new(ir.x + 10.0, ir.y, ir.w - 48.0, ir.h),
                FontStyle::Small,
                TextAlign::Left,
                &fade_color(fg, alpha),
            );
            if is_submenu_parent {
                let chevron_color = if item.enabled { t.text_2 } else { t.text_3 };
                self.painter.draw_chevron(
                    Rect::new(ir.x + ir.w - 20.0, ir.y, 14.0, ir.h),
                    false,
                    &fade_color(chevron_color, alpha),
                );
                if item.enabled {
                    widgets::push_hit(&mut self.hit_regions, ir, UiAction::OpenContextSubmenu(idx));
                }
            } else {
                if !item.hint.is_empty() {
                    self.painter.draw_text(
                        item.hint,
                        Rect::new(ir.x + ir.w - 46.0, ir.y, 36.0, ir.h),
                        FontStyle::SmallMono,
                        TextAlign::Right,
                        &fade_color(t.text_3, alpha),
                    );
                }
                if item.enabled && !item.is_header {
                    widgets::push_hit(&mut self.hit_regions, ir, item.action.clone());
                }
            }
            iy += ih;
        }
        drop(_clip);
        let dbl_len = self.dbl_regions.len();
        let rc_len = self.rclick_regions.len();
        self.clip_regions_since(hit_start, dbl_len, rc_len, items_clip);

        // Render active cascading submenu if open.
        if let Some(sub_idx) = self.context_menu.active_submenu
            && let Some(parent_r) = active_parent_rect
            && let Some(parent_item) = self.context_menu.items.get(sub_idx)
            && !parent_item.submenu.is_empty()
        {
            let (sub_r, full_h) = ContextMenuState::compute_submenu_rect(
                menu_r,
                parent_r,
                &parent_item.submenu,
                self.width,
                self.height,
            );
            self.context_menu.submenu_rect = Some(sub_r);
            self.painter.draw_shadow_rounded_rect(sub_r, 9.0, alpha);
            self.painter
                .fill_rounded_rect(sub_r, 9.0, &fade_color(t.surface, alpha));
            self.painter
                .stroke_rounded_rect(sub_r, 9.0, 1.0, &fade_color(t.border_strong, alpha));
            widgets::push_hit(&mut self.hit_regions, sub_r, UiAction::None);
            let sub_clip = Rect::new(
                sub_r.x,
                sub_r.y + MENU_PAD,
                sub_r.w,
                (sub_r.h - MENU_PAD * 2.0).max(1.0),
            );
            let sub_hit_start = self.hit_regions.len();
            let _sub_clip_guard = self.painter.push_clip(sub_clip);
            self.context_menu.submenu_scroll_y = self
                .context_menu
                .submenu_scroll_y
                .clamp(0.0, (full_h - sub_r.h).max(0.0));
            let mut sy = sub_r.y + MENU_PAD - self.context_menu.submenu_scroll_y;
            for (subindex, sub_item) in parent_item.submenu.iter().enumerate() {
                if sub_item.separator_before {
                    let sep_y = (sy + 3.0).round() + 0.5;
                    self.painter.draw_line(
                        sub_r.x + 8.0,
                        sep_y,
                        sub_r.x + sub_r.w - 8.0,
                        sep_y,
                        1.0,
                        &fade_color(t.border, alpha),
                    );
                    sy += MENU_SEP_H;
                }
                let sh = ContextMenuState::item_height(sub_item);
                let sr = Rect::new(sub_r.x + 5.0, sy, sub_r.w - 10.0, sh);
                if sub_item.is_header {
                    self.painter.draw_text(
                        sub_item.label,
                        Rect::new(sr.x + 10.0, sr.y, sr.w - 20.0, sr.h),
                        FontStyle::SmallMono,
                        TextAlign::Left,
                        &fade_color(t.text_3, alpha),
                    );
                } else {
                    let hovered = sub_item.enabled
                        && sub_clip.contains(self.hover_pos.0, self.hover_pos.1)
                        && sr.contains(self.hover_pos.0, self.hover_pos.1);
                    let pressed = hovered && self.mouse_down;
                    if pressed {
                        let bg = if sub_item.danger {
                            D2D1_COLOR_F {
                                r: 0.86,
                                g: 0.15,
                                b: 0.15,
                                a: 0.22 * alpha,
                            }
                        } else {
                            fade_color(t.selected, alpha)
                        };
                        self.painter.fill_rounded_rect(sr, 6.0, &bg);
                    } else if hovered {
                        let bg = if sub_item.danger {
                            D2D1_COLOR_F {
                                r: 0.86,
                                g: 0.15,
                                b: 0.15,
                                a: 0.12 * alpha,
                            }
                        } else {
                            fade_color(t.hover, alpha)
                        };
                        self.painter.fill_rounded_rect(sr, 6.0, &bg);
                    }
                    if self.overlay.submenu == Some(subindex) {
                        self.painter.stroke_rounded_rect(sr, 5., 1.5, &t.focus);
                    }
                    let fg = if !sub_item.enabled {
                        t.text_3
                    } else if sub_item.danger {
                        t.danger
                    } else {
                        t.text_1
                    };
                    self.painter.draw_text(
                        sub_item.label,
                        Rect::new(sr.x + 10.0, sr.y, sr.w - 48.0, sr.h),
                        FontStyle::Small,
                        TextAlign::Left,
                        &fade_color(fg, alpha),
                    );
                    if !sub_item.hint.is_empty() {
                        self.painter.draw_text(
                            sub_item.hint,
                            Rect::new(sr.x + sr.w - 46.0, sr.y, 36.0, sr.h),
                            FontStyle::SmallMono,
                            TextAlign::Right,
                            &fade_color(t.text_3, alpha),
                        );
                    }
                    if sub_item.enabled {
                        widgets::push_hit(&mut self.hit_regions, sr, sub_item.action.clone());
                    }
                }
                sy += sh;
            }
            drop(_sub_clip_guard);
            let dbl_len = self.dbl_regions.len();
            let rc_len = self.rclick_regions.len();
            self.clip_regions_since(sub_hit_start, dbl_len, rc_len, sub_clip);
        } else {
            self.context_menu.submenu_rect = None;
        }
    }

    pub(crate) fn draw_pill_switch(&mut self, sw_r: Rect, on: bool, action: UiAction) {
        let key = switch_anim_key(&action);
        let target = if on { 1.0 } else { 0.0 };
        let anim_gen = self.switch_anim_gen;
        let pos = if let Some(entry) = self.switch_anims.get_mut(&key) {
            entry.target = target;
            entry.last_gen = anim_gen;
            entry.pos.clamp(0.0, 1.0)
        } else {
            if self.switch_anims.len() >= 64
                && let Some((&evict_key, _)) =
                    self.switch_anims.iter().min_by_key(|(_, v)| v.last_gen)
            {
                self.switch_anims.remove(&evict_key);
            }
            self.switch_anims.insert(
                key,
                SwitchAnimState {
                    pos: target,
                    target,
                    last_gen: anim_gen,
                },
            );
            target
        };
        widgets::draw_pill_switch(
            &self.painter,
            &self.theme,
            &mut self.hit_regions,
            sw_r,
            pos,
            action,
        );
    }

    pub(crate) fn draw_mini_badge(&self, rect: Rect, text: &str) {
        widgets::draw_mini_badge(&self.painter, &self.theme, rect, text);
    }

    #[inline(never)]
    pub(crate) fn draw_outline_btn(
        &mut self,
        rect: Rect,
        label: &str,
        active: bool,
        danger: bool,
        action: UiAction,
    ) {
        self.draw_outline_btn_inner(
            rect,
            label,
            active,
            danger,
            action,
            !self.any_overlay_open(),
            1.0,
            FontStyle::Small,
        );
    }

    #[inline(never)]
    pub(crate) fn draw_outline_icon_btn(
        &mut self,
        rect: Rect,
        glyph: crate::painter::UiGlyph,
        label: &str,
        active: bool,
        danger: bool,
        action: UiAction,
    ) {
        let allow_hover = !self.any_overlay_open();
        widgets::draw_outline_btn(
            &self.painter,
            &self.theme,
            self.hover_pos,
            self.mouse_down,
            &mut self.hit_regions,
            rect,
            Some(glyph),
            label,
            active,
            danger,
            action,
            allow_hover,
            1.0,
            FontStyle::Small,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_outline_btn_inner(
        &mut self,
        rect: Rect,
        label: &str,
        active: bool,
        danger: bool,
        action: UiAction,
        allow_hover: bool,
        alpha: f32,
        font: FontStyle,
    ) {
        widgets::draw_outline_btn(
            &self.painter,
            &self.theme,
            self.hover_pos,
            self.mouse_down,
            &mut self.hit_regions,
            rect,
            None,
            label,
            active,
            danger,
            action,
            allow_hover,
            alpha,
            font,
        );
    }

    #[inline(never)]
    pub(crate) fn draw_primary_btn_inner(
        &mut self,
        rect: Rect,
        label: &str,
        action: UiAction,
        enabled: bool,
        alpha: f32,
    ) {
        let t = self.theme;
        self.painter.fill_rounded_rect_gradient(
            rect,
            7.0,
            &fade_color(t.accent_fill_a, alpha),
            &fade_color(t.accent_fill_b, alpha),
        );
        self.painter.draw_text(
            label,
            rect,
            FontStyle::Small,
            TextAlign::Center,
            &fade_color(t.accent_ink, alpha),
        );
        if enabled {
            self.push_hit(rect, action);
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_segmented_two(
        &mut self,
        track_r: Rect,
        first_w: f32,
        first_label: &str,
        second_label: &str,
        first_active: bool,
        anim_t: f32,
        first_action: UiAction,
        second_action: UiAction,
    ) {
        let allow_hover = !self.any_overlay_open() && !self.col_menu_open;
        widgets::draw_segmented_two(
            &self.painter,
            &self.theme,
            self.hover_pos,
            allow_hover,
            &mut self.hit_regions,
            track_r,
            first_w,
            first_label,
            second_label,
            first_active,
            anim_t,
            first_action,
            second_action,
        );
    }

    #[inline(never)]
    pub(crate) fn draw_kv(&self, r: Rect, k: &str, v: &str, mono: bool) {
        widgets::draw_kv(&self.painter, &self.theme, r, k, v, mono);
    }

    #[inline(never)]
    pub(crate) fn push_hit(&mut self, rect: Rect, action: UiAction) {
        self.hit_regions.push(HitRegion { rect, action });
    }
}

pub(crate) fn step_toward(val: &mut f32, target: f32, factor: f32) -> bool {
    if (*val - target).abs() <= 0.005 {
        *val = target;
        false
    } else {
        *val += (target - *val) * factor;
        true
    }
}

pub(crate) fn step_toward_px(val: &mut f32, target: f32, factor: f32) -> bool {
    if (*val - target).abs() <= 0.15 {
        *val = target;
        false
    } else {
        *val += (target - *val) * factor;
        true
    }
}

pub(crate) fn fade_color(mut c: D2D1_COLOR_F, alpha: f32) -> D2D1_COLOR_F {
    c.a *= alpha;
    c
}

pub(crate) fn lerp_color(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    let k = t.clamp(0.0, 1.0);
    D2D1_COLOR_F {
        r: a.r + (b.r - a.r) * k,
        g: a.g + (b.g - a.g) * k,
        b: a.b + (b.b - a.b) * k,
        a: a.a + (b.a - a.a) * k,
    }
}

#[inline(never)]
pub(crate) fn format_text<'a>(buf: &'a mut String, args: fmt::Arguments<'_>) -> &'a str {
    buf.clear();
    let _ = buf.write_fmt(args);
    buf
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct GpuPerfLayout {
    chart_r: Rect,
    engines_r: Rect,
    stats_y: f32,
}

pub(crate) fn layout_gpu_perf_regions(right_r: Rect, px: f32, pw: f32) -> GpuPerfLayout {
    let chart_y = right_r.y + 78.0;
    let engine_h = 44.0;
    let gap_above_engines = 12.0;
    let gap_below_engines = 14.0;
    let stat_h = 58.0;
    let bottom_pad = 16.0;
    let reserved = 78.0 + gap_above_engines + engine_h + gap_below_engines + stat_h + bottom_pad;
    let chart_h = (right_r.h - reserved).clamp(110.0, 290.0);
    let chart_r = Rect::new(px, chart_y, pw, chart_h);
    let engines_r = Rect::new(px, chart_r.y + chart_r.h + gap_above_engines, pw, engine_h);
    let stats_y = engines_r.y + engines_r.h + gap_below_engines;
    GpuPerfLayout {
        chart_r,
        engines_r,
        stats_y,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct NameCellLayout {
    primary_rect_w: f32,
    tag_rect: Option<(f32, f32)>,
    tag_text_rect: Option<(f32, f32)>,
    secondary_rect: Option<(f32, f32)>,
}

pub(crate) fn layout_name_cell_segments(
    label_x: f32,
    label_w: f32,
    primary_w: f32,
    tag_w: Option<f32>,
    secondary_w: Option<f32>,
) -> NameCellLayout {
    let label_w = label_w.max(0.0);
    let reserve_sec = if label_w >= 160.0 {
        secondary_w.map_or(0.0, |sw| sw.max(0.0).ceil().clamp(48.0, 110.0) + 8.0)
    } else {
        0.0
    };
    let primary_budget = (label_w - reserve_sec).max(20.0).min(label_w);
    let primary_rect_w = (primary_w.max(0.0).ceil() + 2.0).min(primary_budget);
    let right_edge = label_x + label_w;
    let mut cursor = label_x + primary_rect_w;

    let mut tag_rect = None;
    let mut tag_text_rect = None;
    if let Some(tw) = tag_w {
        let tag_x = cursor + 6.0;
        let avail = (right_edge - reserve_sec - tag_x).max(0.0);
        if avail > 24.0 {
            let pill_w = (tw.max(0.0).ceil() + 12.0).min(avail);
            tag_rect = Some((tag_x, pill_w));
            let text_w = (pill_w - 10.0).max(0.0);
            if text_w > 4.0 {
                tag_text_rect = Some((tag_x + 5.0, text_w));
            }
            cursor = tag_x + pill_w;
        }
    }

    let secondary_rect = if secondary_w.is_some() {
        let sec_x = cursor + 8.0;
        let sec_w = (right_edge - sec_x).max(0.0);
        (sec_w > 34.0).then_some((sec_x, sec_w))
    } else {
        None
    };

    NameCellLayout {
        primary_rect_w,
        tag_rect,
        tag_text_rect,
        secondary_rect,
    }
}

pub(crate) fn sidebar_icon_rect(btn: Rect, font_scale: f32) -> Rect {
    let side = (16.0 * font_scale.clamp(0.9, 1.2)).round();
    let x = btn.x + 12.0;
    let y = (btn.y + (btn.h - side) * 0.5).round();
    Rect::new(x, y, side, side)
}

#[cfg(test)]
pub(crate) fn format_mem_into(buf: &mut String, bytes: u64) -> &str {
    format_mem_unit_into(buf, bytes, ByteUnit::Legacy)
}

pub(crate) fn write_mem(buf: &mut String, bytes: u64) {
    write_mem_unit(buf, bytes, ByteUnit::Legacy);
}

pub(crate) fn format_mem_unit_into(buf: &mut String, bytes: u64, unit: ByteUnit) -> &str {
    buf.clear();
    write_mem_unit(buf, bytes, unit);
    buf
}

pub(crate) fn write_mem_unit(buf: &mut String, bytes: u64, unit: ByteUnit) {
    velt_core::write_mem_unit(buf, bytes, unit);
}

pub(crate) fn format_mem_unit(bytes: u64, unit: ByteUnit) -> String {
    let mut buf = String::new();
    format_mem_unit_into(&mut buf, bytes, unit);
    buf
}

pub(crate) fn format_rate_unit_into(buf: &mut String, bps: u64, unit: ByteUnit) -> &str {
    buf.clear();
    write_rate_unit(buf, bps, unit);
    buf
}

pub(crate) fn format_rate_unit(bps: u64, unit: ByteUnit) -> String {
    let mut buf = String::new();
    write_rate_unit(&mut buf, bps, unit);
    buf
}

pub(crate) fn write_rate_unit(buf: &mut String, bps: u64, unit: ByteUnit) {
    velt_core::write_rate_unit(buf, bps, unit);
}

pub(crate) fn format_rate_mbps_into(
    buf: &mut String,
    mb_per_sec_1024: f64,
    unit: ByteUnit,
    decimals: usize,
) -> &str {
    buf.clear();
    let base = unit.base();
    let units = unit.rate_units();
    let val = (mb_per_sec_1024 * 1_048_576.0) / (base * base);
    let _ = write!(buf, "{val:.decimals$} {}", units[2], val = Fixed::new(val));
    buf
}

pub(crate) fn format_rate_mbps(mb_per_sec_1024: f64, unit: ByteUnit, decimals: usize) -> String {
    let mut buf = String::new();
    format_rate_mbps_into(&mut buf, mb_per_sec_1024, unit, decimals);
    buf
}

pub(crate) fn format_link_speed_into(buf: &mut String, bps: u64) -> &str {
    buf.clear();
    if bps == 0 {
        buf.push('—');
    } else if bps >= 1_000_000_000 {
        let gbps = bps as f64 / 1_000_000_000.0;
        if (gbps - gbps.round()).abs() < 0.05 {
            let _ = write!(buf, "{:.0} Gbps", Fixed::new(gbps.round()));
        } else {
            let _ = write!(buf, "{gbps:.1} Gbps", gbps = Fixed::new(gbps));
        }
    } else if bps >= 1_000_000 {
        let _ = write!(buf, "{:.0} Mbps", Fixed::new(bps as f64 / 1_000_000.0));
    } else {
        let _ = write!(buf, "{:.0} Kbps", Fixed::new(bps as f64 / 1_000.0));
    }
    buf
}

pub(crate) fn format_link_speed(bps: u64) -> String {
    let mut buf = String::new();
    format_link_speed_into(&mut buf, bps);
    buf
}

pub(crate) fn network_chart_max(peak_mb_per_sec: f32) -> f32 {
    (peak_mb_per_sec * 1.2).max(0.5)
}

#[allow(dead_code)]
pub(crate) fn format_net_pair_into(buf: &mut String, rx_bps: u64, tx_bps: u64) -> &str {
    buf.clear();
    buf.push('↓');
    buf.push(' ');
    write_rate_unit(buf, rx_bps, ByteUnit::Legacy);
    buf.push_str("  ↑ ");
    write_rate_unit(buf, tx_bps, ByteUnit::Legacy);
    buf
}

pub(crate) fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    if days > 0 {
        format!("{days}d {hours:02}h")
    } else {
        format!("{hours:02}h {mins:02}m")
    }
}

pub fn extract_exe_from_cmd(cmd: &str) -> String {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        return rest[..end].to_owned();
    }
    trimmed
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_chart_floor_is_half_a_megabyte_per_second() {
        for peak in [0.0, 0.01, 0.125, 0.25, 0.4] {
            assert_eq!(network_chart_max(peak), 0.5);
        }
        for peak in [0.5, 1.0, 12.5, 1250.0] {
            let max = network_chart_max(peak);
            assert!((max - peak * 1.2).abs() < 0.001);
            assert!(max > peak);
        }
        assert_eq!(0.125 / network_chart_max(0.125), 0.25);
    }
    use std::sync::Arc;

    #[test]
    fn history_hover_and_toast_hold_only_repaint_changed_pixels() -> windows_core::Result<()> {
        let mut ui = VeltUi::new(96)?;
        let state = AppState::new();
        ui.set_active_tab(ActiveTab::Performance);
        ui.active_metric = PerfMetric::History;
        ui.history_plot = Rect::new(400.0, 100.0, 600.0, 200.0);
        ui.list_scroll.viewport = ui.history_plot;
        ui.history_points = (0..10)
            .map(|i| HistoryPoint {
                timestamp_secs: i,
                cpu_percent: 0.0,
                memory_percent: 0.0,
                disk_kbps: 0,
                net_kbps: Some(0),
                top_processes: Default::default(),
            })
            .collect::<Vec<_>>()
            .into();
        ui.history_start = 0;
        ui.history_end = 10;
        ui.history_display_range = Some((0, 9));
        assert!(ui.update_hover(410.0, 110.0));
        assert!(!ui.update_hover(411.0, 111.0));
        assert!(ui.update_hover(480.0, 111.0));
        assert!(ui.update_hover(100.0, 111.0));
        assert!(!ui.update_hover(101.0, 111.0));
        ui.nav_indicator_y = Some(ui.target_nav_indicator_y());
        ui.show_toast("保持显示");
        assert_eq!(ui.tick_animations(&state), (true, false));
        ui.toast_hold_ticks = 0;
        assert_eq!(ui.tick_animations(&state), (true, true));
        Ok(())
    }

    #[test]
    fn ordinary_toasts_do_not_discard_the_first_queued_alert() -> windows_core::Result<()> {
        let mut ui = VeltUi::new(96)?;
        let state = AppState::new();
        ui.queue_alert("First".into());
        ui.queue_alert("Second".into());
        ui.show_toast("Saved");
        ui.show_toast("Refreshed");
        ui.queue_alert("Third".into());
        for expected in ["First", "Second", "Third"] {
            ui.toast_hold_ticks = 0;
            ui.toast_alpha = 0.0;
            ui.tick_animations(&state);
            assert_eq!(ui.status_toast.as_deref(), Some(expected));
        }
        assert!(ui.pending_alerts.is_empty());
        Ok(())
    }

    #[test]
    fn simultaneous_rule_alerts_are_displayed_in_order() -> windows_core::Result<()> {
        let mut ui = VeltUi::new(96)?;
        let state = AppState::new();
        ui.queue_alert("First".into());
        ui.queue_alert("Second".into());
        ui.queue_alert("Third".into());
        assert_eq!(ui.status_toast.as_deref(), Some("First"));
        for expected in ["Second", "Third"] {
            ui.toast_hold_ticks = 0;
            ui.toast_alpha = 0.0;
            ui.tick_animations(&state);
            assert_eq!(ui.status_toast.as_deref(), Some(expected));
        }
        assert!(ui.pending_alerts.is_empty());
        Ok(())
    }

    #[test]
    fn switching_tabs_releases_inactive_lists_and_cache_keys() -> windows_core::Result<()> {
        let mut ui = VeltUi::new(96)?;
        for tab in [
            ActiveTab::Processes,
            ActiveTab::Startup,
            ActiveTab::Performance,
        ] {
            ui.set_active_tab(tab);
            ui.cached_proc_items = Vec::with_capacity(256);
            ui.proc_cache_key = Some((
                1,
                ViewMode::Normal,
                ProcessFilter::All,
                SortColumn::Memory,
                false,
                false,
                String::new(),
            ));
            ui.startups = Vec::with_capacity(256);
            ui.history_points = Arc::from([]);
            ui.selected_threads = Vec::with_capacity(256);
            ui.selected_handles = Vec::with_capacity(256);
            ui.selected_modules = Vec::with_capacity(256);
            ui.set_active_tab(ActiveTab::Settings);
            assert_eq!(ui.cached_proc_items.capacity(), 0);
            assert_eq!(ui.startups.capacity(), 0);
            assert!(ui.history_points.is_empty());
            assert_eq!(ui.selected_threads.capacity(), 0);
            assert_eq!(ui.selected_handles.capacity(), 0);
            assert_eq!(ui.selected_modules.capacity(), 0);
            assert!(ui.proc_cache_key.is_none());
        }
        Ok(())
    }

    #[test]
    fn tab_rendering_rebuilds_only_active_data_after_switches_and_refreshes()
    -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        // SAFETY: STATIC is built in; the test owns this hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Velt tab cache test"),
                WS_POPUP,
                0,
                0,
                1240,
                780,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let mut collector = velt_core::SystemCollector::new()?;
            let mut state = AppState::new();
            state.apply_snapshot(Arc::new(collector.collect()?));
            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);
            for _ in 0..2 {
                for tab in [
                    ActiveTab::Processes,
                    ActiveTab::Performance,
                    ActiveTab::Startup,
                    ActiveTab::Settings,
                ] {
                    ui.set_active_tab(tab);
                    ui.paint(hwnd, &state);
                    assert!(!ui.hit_regions.is_empty());
                    assert_eq!(ui.proc_cache_key.is_some(), tab == ActiveTab::Processes);
                    if tab != ActiveTab::Processes {
                        assert_eq!(ui.cached_proc_items.capacity(), 0);
                    }
                }
            }
            Ok(())
        })();
        // SAFETY: all rendering has finished; this test owns hwnd.
        unsafe {
            DestroyWindow(hwnd)?;
        }
        result
    }

    #[test]
    fn row_formatting_reuses_storage_and_preserves_units() {
        let mut buf = String::with_capacity(256);
        let ptr = buf.as_ptr();
        for (bytes, expected) in [
            (0, "0.0 MB"),
            (1_572_864, "1.5 MB"),
            (50 * 1024 * 1024, "50 MB"),
            (1024 * 1024 * 1024, "1.00 GB"),
            (u64::MAX, "17179869184.00 GB"),
        ] {
            assert_eq!(format_mem_into(&mut buf, bytes), expected);
            assert_eq!(buf.as_ptr(), ptr);
        }
        assert_eq!(
            format_text(&mut buf, format_args!("{:.1}%", Fixed::new(12.25))),
            "12.2%"
        );
        assert_eq!(format_text(&mut buf, format_args!(":{}", 65535)), ":65535");
        assert_eq!(
            format_text(&mut buf, format_args!("{}  ({})", "浏览器 😀", 12)),
            "浏览器 😀  (12)"
        );
        assert_eq!(buf.as_ptr(), ptr);
    }

    #[test]
    fn byte_unit_formatting_supports_legacy_iec_and_si() {
        let mut buf = String::with_capacity(128);
        let ptr = buf.as_ptr();
        let gib = 1024_u64 * 1024 * 1024;
        assert_eq!(
            format_mem_unit_into(&mut buf, gib, ByteUnit::Legacy),
            "1.00 GB"
        );
        assert_eq!(
            format_mem_unit_into(&mut buf, gib, ByteUnit::BinaryIec),
            "1.00 GiB"
        );
        assert_eq!(
            format_mem_unit_into(&mut buf, gib, ByteUnit::DecimalSi),
            "1.07 GB"
        );

        let ten_mib = 10_u64 * 1024 * 1024;
        assert_eq!(
            format_mem_unit_into(&mut buf, ten_mib, ByteUnit::Legacy),
            "10.0 MB"
        );
        assert_eq!(
            format_mem_unit_into(&mut buf, ten_mib, ByteUnit::BinaryIec),
            "10.0 MiB"
        );
        assert_eq!(
            format_mem_unit_into(&mut buf, ten_mib, ByteUnit::DecimalSi),
            "10.5 MB"
        );

        let one_mib_s = 1024_u64 * 1024;
        assert_eq!(
            format_rate_unit_into(&mut buf, one_mib_s, ByteUnit::Legacy),
            "1.00 MB/s"
        );
        assert_eq!(
            format_rate_unit_into(&mut buf, one_mib_s, ByteUnit::BinaryIec),
            "1.00 MiB/s"
        );
        assert_eq!(
            format_rate_unit_into(&mut buf, one_mib_s, ByteUnit::DecimalSi),
            "1.05 MB/s"
        );

        assert_eq!(
            format_rate_mbps_into(&mut buf, 1.0, ByteUnit::Legacy, 2),
            "1.00 MB/s"
        );
        assert_eq!(
            format_rate_mbps_into(&mut buf, 1.0, ByteUnit::BinaryIec, 2),
            "1.00 MiB/s"
        );
        assert_eq!(
            format_rate_mbps_into(&mut buf, 1.0, ByteUnit::DecimalSi, 2),
            "1.05 MB/s"
        );
        assert_eq!(buf.as_ptr(), ptr);
    }

    #[test]
    fn context_titles_survive_repaint_and_release() -> windows_core::Result<()> {
        let mut ui = VeltUi::new(96)?;
        for _ in 0..2 {
            ui.rclick_regions.clear();
            ui.context_titles.clear();
            ui.context_titles.push_str("前一行");
            let start = ui.context_titles.len();
            ui.context_titles.push_str("浏览器 😀 · PID 123");
            ui.rclick_regions.push(RClickRegion {
                rect: Rect::new(0.0, 0.0, 100.0, 30.0),
                title: start..ui.context_titles.len(),
                target: ContextTarget::Process {
                    pid: 123,
                    create_time: 42,
                    has_children: false,
                    is_expanded: false,
                    is_suspended: false,
                    has_exe: true,
                    has_window: false,
                    is_watched: false,
                    is_explorer: false,
                },
            });
            assert!(ui.open_context_menu_at(10.0, 10.0));
            assert_eq!(ui.context_menu.title, "浏览器 😀 · PID 123");
        }
        ui.discard_resources();
        assert!(!ui.open_context_menu_at(10.0, 10.0));
        assert!(ui.proc_cache_key.is_none());
        Ok(())
    }

    #[test]
    fn narrow_and_zero_window_sizes_never_panic() -> windows_core::Result<()> {
        assert_eq!(safe_clamp(50.0, 100.0, 80.0), 100.0);
        let mut ui = VeltUi::new(96)?;
        let state = AppState::new();
        for (w, h) in [(0u32, 0u32), (200, 120), (720, 480)] {
            ui.resize(w, h, 96);
            let _ = ui.compute_shell_layout();
            let _ = ui.update_hover(10.0, 10.0);
            let _ = ui.scroll_by_page(1.0, 10);
            let _ = ui.scroll_to_edge(true, 10);
            let _ = ui.palette_suggestions(&state);
        }
        Ok(())
    }

    #[test]
    fn wheel_and_drawer_scroll_interpolate_smoothly_and_snap_within_half_px()
    -> windows_core::Result<()> {
        let mut ui = VeltUi::new(192)?;
        let state = AppState::new();
        ui.list_scroll.viewport = Rect::new(200.0, 100.0, 600.0, 400.0);
        ui.list_scroll.content_h = 2000.0;
        assert!(ui.scroll_at(300.0, 200.0, -0.25, 0));
        assert!((ui.list_scroll.target - 21.0).abs() < 0.01);
        assert!(
            ui.list_scroll.offset > 0.0 && ui.list_scroll.offset < ui.list_scroll.target,
            "mouse wheel must advance scroll_offset on the first frame to avoid a zero-motion paint"
        );
        for _ in 0..600 {
            if !ui.tick_animations(&state).1 {
                break;
            }
        }
        assert_eq!(ui.list_scroll.offset, ui.list_scroll.target);

        ui.drawer_panel_rect = Rect::new(840.0, 50.0, 360.0, 600.0);
        ui.drawer_scroll.viewport = Rect::new(850.0, 120.0, 340.0, 400.0);
        ui.drawer_scroll.content_h = 1200.0;
        assert!(ui.scroll_at(900.0, 200.0, -0.5, 0));
        assert!((ui.drawer_scroll.target - 36.0).abs() < 0.01);
        assert!(
            ui.drawer_scroll.offset > 0.0 && ui.drawer_scroll.offset < ui.drawer_scroll.target,
            "drawer wheel must advance drawer_scroll_offset on the first frame"
        );
        for _ in 0..600 {
            if !ui.tick_animations(&state).1 {
                break;
            }
        }
        assert_eq!(ui.drawer_scroll.offset, ui.drawer_scroll.target);
        Ok(())
    }

    #[test]
    fn overlay_isolation_and_scroll_clamping_work() -> windows_core::Result<()> {
        let mut ui = VeltUi::new(96)?;
        ui.list_scroll.viewport = Rect::new(200.0, 100.0, 600.0, 400.0);
        ui.list_scroll.content_h = 1200.0;
        ui.list_scroll.offset = 500.0;
        ui.list_scroll.target = 500.0;
        ui.clamp_list_scroll(400.0, 200.0);
        assert_eq!(ui.list_scroll.offset, 0.0);
        assert_eq!(ui.list_scroll.target, 0.0);

        ui.list_scroll.content_h = 1200.0;
        ui.palette_open = true;
        assert!(!ui.scroll_at(300.0, 200.0, -1.0, 50));
        assert!(ui.double_click_at(300.0, 200.0).is_none());
        assert!(!ui.open_context_menu_at(300.0, 200.0));
        assert!(!ui.start_scrollbar_drag(300.0, 200.0));
        ui.palette_open = false;

        ui.set_focused_input(FocusedInput::Search);
        ui.set_active_tab(ActiveTab::Settings);
        assert_eq!(ui.focused_input, FocusedInput::None);

        // Switch animation states are keyed by stable action ID, never positional cursor.
        let r = Rect::new(0.0, 0.0, 32.0, 18.0);
        let id_a: Arc<str> = Arc::from("startup-a");
        let id_b: Arc<str> = Arc::from("startup-b");
        ui.draw_pill_switch(r, true, UiAction::ToggleStartup(Arc::clone(&id_a)));
        ui.draw_pill_switch(r, false, UiAction::ToggleStartup(Arc::clone(&id_b)));
        let key_a = switch_anim_key(&UiAction::ToggleStartup(Arc::clone(&id_a)));
        let key_b = switch_anim_key(&UiAction::ToggleStartup(Arc::clone(&id_b)));
        assert_ne!(key_a, key_b);
        assert_eq!(ui.switch_anims.get(&key_a).map(|e| e.pos), Some(1.0));
        assert_eq!(ui.switch_anims.get(&key_b).map(|e| e.pos), Some(0.0));
        // Drawing B first (simulating virtualized scroll) never leaks A's animation state.
        ui.draw_pill_switch(r, false, UiAction::ToggleStartup(Arc::clone(&id_b)));
        assert_eq!(ui.switch_anims.get(&key_b).map(|e| e.pos), Some(0.0));
        Ok(())
    }

    #[test]
    fn nav_indicator_snaps_to_initial_tab_and_header_omits_ctrl_k_button()
    -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        // SAFETY: STATIC is built in; the test owns this hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Velt nav indicator test"),
                WS_POPUP,
                0,
                0,
                1240,
                780,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let state = AppState::new();

            // 1. Default startup on Processes tab
            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);
            assert!(ui.nav_indicator_y.is_none());
            assert_eq!(ui.tick_animations(&state), (false, false));
            assert!(ui.nav_indicator_y.is_none());

            ui.paint(hwnd, &state);
            let proc_btn = ui
                .hit_regions
                .iter()
                .find(|r| r.action == UiAction::SelectTab(ActiveTab::Processes))
                .expect("Processes sidebar button");
            assert_eq!(ui.nav_indicator_y, Some(proc_btn.rect.y + 7.5));
            assert_eq!(ui.nav_indicator_y, Some(ui.target_nav_indicator_y()));

            // Subsequent tab switch animates from the snapped position
            ui.set_active_tab(ActiveTab::Startup);
            let before_y = ui.nav_indicator_y.expect("initialized indicator");
            assert!(ui.tick_animations(&state).0);
            let after_y = ui.nav_indicator_y.expect("animating indicator");
            assert!(after_y > before_y);

            // 2. Custom default_tab startup (e.g. Performance, Startup, Settings)
            for tab in [
                ActiveTab::Performance,
                ActiveTab::Startup,
                ActiveTab::Settings,
            ] {
                let mut custom_ui = VeltUi::new(96)?;
                custom_ui.set_render_preference(RenderPreference::Software);
                custom_ui.active_tab = tab;
                assert!(custom_ui.nav_indicator_y.is_none());
                custom_ui.paint(hwnd, &state);
                let btn = custom_ui
                    .hit_regions
                    .iter()
                    .find(|r| r.action == UiAction::SelectTab(tab))
                    .expect("target sidebar button");
                assert_eq!(custom_ui.nav_indicator_y, Some(btn.rect.y + 7.5));
            }
            Ok(())
        })();
        // SAFETY: hwnd was created above and is destroyed once at test end.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        result
    }

    #[test]
    fn floating_metric_switches_get_independent_animation_slots() {
        let keys = [
            velt_core::METRIC_CPU,
            velt_core::METRIC_MEM,
            velt_core::METRIC_NET,
            velt_core::METRIC_GPU,
            velt_core::METRIC_DISK,
            velt_core::METRIC_TEMP,
        ]
        .map(|bit| switch_anim_key(&UiAction::ToggleFloatingPillMetric(bit)));
        for (i, key) in keys.iter().enumerate() {
            assert!(
                !keys[..i].contains(key),
                "metric switch {i} shares animation state with another switch"
            );
        }
    }

    #[test]
    fn fixed_row_height_and_nav_index_round_trip() {
        let ui = VeltUi::new(96).expect("VeltUi init");
        assert_eq!(ui.row_height(), 34.0);

        for tab in [
            ActiveTab::Processes,
            ActiveTab::Performance,
            ActiveTab::Models,
            ActiveTab::Startup,
            ActiveTab::Settings,
        ] {
            assert_eq!(ActiveTab::from_nav_index(tab.nav_index() as u8), tab);
        }
        assert_eq!(ActiveTab::from_nav_index(7), ActiveTab::Settings);
        assert_eq!(ActiveTab::from_nav_index(8), ActiveTab::Processes);
        assert_eq!(ActiveTab::from_nav_index(99), ActiveTab::Processes);
    }

    #[test]
    fn close_modal_state_and_hit_blocking() {
        let mut ui = VeltUi::new(96).expect("VeltUi init");
        assert!(!ui.close_modal_open);
        assert!(!ui.close_modal_remember);
        assert!(!ui.any_overlay_open());

        ui.open_close_modal();
        assert!(ui.close_modal_open);
        assert!(!ui.close_modal_remember);
        assert!(ui.any_overlay_open());

        ui.toggle_close_modal_remember();
        assert!(ui.close_modal_remember);
        ui.toggle_close_modal_remember();
        assert!(!ui.close_modal_remember);

        ui.toggle_close_modal_remember();
        assert!(ui.close_modal_remember);
        ui.dismiss_close_modal();
        assert!(!ui.close_modal_open);
        assert!(!ui.close_modal_remember);
        assert!(!ui.any_overlay_open());
    }

    fn rects_overlap(a: Rect, b: Rect) -> bool {
        let eps = 0.01;
        a.x < b.x + b.w - eps
            && a.x + a.w > b.x + eps
            && a.y < b.y + b.h - eps
            && a.y + a.h > b.y + eps
    }

    #[test]
    fn header_controls_never_overlap_across_window_sizes() -> Result<(), Box<dyn std::error::Error>>
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos, WS_POPUP,
        };
        // SAFETY: STATIC is built in; the test owns this hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Velt header overlap test"),
                WS_POPUP,
                0,
                0,
                1240,
                780,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let state = AppState::new();
            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);

            for (w, h) in [
                (480, 480),
                (600, 480),
                (720, 480),
                (800, 480),
                (826, 520),
                (872, 520),
                (960, 540),
                (1240, 780),
            ] {
                // SAFETY: hwnd is valid and owned by this test.
                unsafe {
                    SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER)?;
                }
                ui.resize(w as u32, h as u32, 96);
                for tab in [
                    ActiveTab::Settings,
                    ActiveTab::Processes,
                    ActiveTab::Performance,
                ] {
                    ui.set_active_tab(tab);
                    for scale in [95, 100, 110] {
                        ui.set_font_scale_pct(scale);
                        ui.paint(hwnd, &state);
                    }
                    for i in 0..ui.header_control_rects.len() {
                        for j in (i + 1)..ui.header_control_rects.len() {
                            let a = ui.header_control_rects[i];
                            let b = ui.header_control_rects[j];
                            assert!(
                                !rects_overlap(a, b),
                                "Header overlap at {w}x{h} on {tab:?}: {a:?} vs {b:?}"
                            );
                        }
                    }
                }
            }
            Ok(())
        })();
        // SAFETY: all rendering has finished; this test owns hwnd.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        result
    }

    #[test]
    fn settings_hit_regions_never_overlap_across_window_sizes()
    -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos, WS_POPUP,
        };
        // SAFETY: STATIC is built in; the test owns this hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Velt settings overlap test"),
                WS_POPUP,
                0,
                0,
                1240,
                780,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let state = AppState::new();
            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);
            ui.set_active_tab(ActiveTab::Settings);

            for (w, h) in [(720, 480), (826, 520), (992, 624), (1240, 780)] {
                // SAFETY: hwnd is valid and owned by this test.
                unsafe {
                    SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER)?;
                }
                ui.resize(w as u32, h as u32, 96);
                ui.list_scroll.offset = 0.0;
                ui.list_scroll.target = 0.0;
                ui.paint(hwnd, &state);
                for i in 0..ui.hit_regions.len() {
                    for j in (i + 1)..ui.hit_regions.len() {
                        let a = ui.hit_regions[i].rect;
                        let b = ui.hit_regions[j].rect;
                        assert!(
                            !rects_overlap(a, b),
                            "Settings HitRegion overlap at {w}x{h} (top): {:?} ({a:?}) vs {:?} ({b:?})",
                            ui.hit_regions[i].action,
                            ui.hit_regions[j].action
                        );
                    }
                }
                ui.scroll_to_edge(true, 0);
                ui.paint(hwnd, &state);
                for i in 0..ui.hit_regions.len() {
                    for j in (i + 1)..ui.hit_regions.len() {
                        let a = ui.hit_regions[i].rect;
                        let b = ui.hit_regions[j].rect;
                        assert!(
                            !rects_overlap(a, b),
                            "Settings HitRegion overlap at {w}x{h} (bottom): {:?} ({a:?}) vs {:?} ({b:?})",
                            ui.hit_regions[i].action,
                            ui.hit_regions[j].action
                        );
                    }
                }
            }
            Ok(())
        })();
        // SAFETY: all rendering has finished; this test owns hwnd.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        result
    }

    #[test]
    fn titlebar_pin_tray_trim_and_hardware_accel_toggles_work()
    -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        // SAFETY: STATIC is built in; the test owns this hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Velt pin and render toggle test"),
                WS_POPUP,
                0,
                0,
                960,
                640,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let state = AppState::new();
            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);
            ui.set_active_tab(ActiveTab::Settings);
            ui.resize(960, 1200, 96);
            ui.always_on_top = true;
            ui.paint(hwnd, &state);

            let pin = ui
                .hit_regions
                .iter()
                .find(|h| h.action == UiAction::ToggleAlwaysOnTop)
                .map(|h| h.rect)
                .ok_or("missing titlebar pin hit region")?;
            assert_eq!(
                ui.hit_test(pin.x + pin.w * 0.5, pin.y + pin.h * 0.5),
                UiAction::ToggleAlwaysOnTop
            );

            ui.set_settings_category(5);
            ui.paint(hwnd, &state);
            assert!(
                ui.hit_regions
                    .iter()
                    .any(|h| h.action == UiAction::ToggleHardwareAcceleration)
            );
            assert_eq!(ui.painter.render_preference(), RenderPreference::Software);

            ui.set_render_preference(RenderPreference::Auto);
            assert_eq!(ui.painter.render_preference(), RenderPreference::Auto);

            ui.release_gpu_resources();
            assert!(ui.proc_cache_key.is_none());
            Ok(())
        })();
        // SAFETY: all paint calls finished and this test owns hwnd.
        unsafe {
            DestroyWindow(hwnd)?;
        }
        result
    }

    #[test]
    fn settings_category_pages_switch_cleanly_and_reset_scroll()
    -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        // SAFETY: STATIC is built in; the test owns this hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Velt settings category test"),
                WS_POPUP,
                0,
                0,
                960,
                560,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let state = AppState::new();
            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);
            ui.set_active_tab(ActiveTab::Settings);
            ui.resize(960, 560, 96);
            ui.paint(hwnd, &state);

            // The monitoring page exceeds the viewport at this height.
            ui.set_settings_category(1);
            ui.paint(hwnd, &state);
            assert!(ui.scroll(-2.0, 0));
            assert!(ui.list_scroll.target > 0.0);
            let _ = ui.tick_animations(&state);
            assert!(ui.list_scroll.offset > 0.0);
            ui.set_settings_category(0);

            for (idx, expected_action) in [
                (2usize, UiAction::ToggleLaunchAtStartup),
                (1, UiAction::ApplyMonitorPreset(0)),
                (0, UiAction::ToggleFloatingPill),
            ] {
                let hr = ui
                    .hit_regions
                    .iter()
                    .find(|h| h.action == UiAction::JumpSettingsSection(idx))
                    .map(|h| h.rect)
                    .ok_or_else(|| format!("missing settings category button {idx}"))?;
                let cx = hr.x + hr.w * 0.5;
                let cy = hr.y + hr.h * 0.5;
                assert_eq!(ui.hit_test(cx, cy), UiAction::JumpSettingsSection(idx));

                ui.set_settings_category(idx);
                assert_eq!(ui.settings_category, idx);
                assert_eq!(ui.list_scroll.offset, 0.0);
                assert_eq!(ui.list_scroll.target, 0.0);

                ui.paint(hwnd, &state);
                assert!(
                    ui.hit_regions.iter().any(|h| h.action == expected_action),
                    "category {idx} should render {expected_action:?}"
                );
            }
            Ok(())
        })();
        // SAFETY: all rendering has finished; this test owns hwnd.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        result
    }

    #[test]
    fn startup_tab_scrolls_smoothly_when_items_exceed_viewport_without_bounce()
    -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        // SAFETY: STATIC is built in; the test owns this hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Velt startup scroll test"),
                WS_POPUP,
                0,
                0,
                960,
                560,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let state = AppState::new();
            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);
            ui.set_active_tab(ActiveTab::Startup);
            ui.resize(960, 560, 96);

            let items: Vec<StartupItem> = (0..32)
                .map(|i| StartupItem {
                    id: format!("hkcu:{i}"),
                    name: format!("App {i}"),
                    command: format!(r#""C:\Program Files\App{i}\app.exe""#),
                    source: StartupSource::RegistryCurrentUser,
                    enabled: i % 2 == 0,
                })
                .collect();
            ui.set_startups(items);
            ui.paint(hwnd, &state);

            assert!(ui.list_scroll.content_h > ui.list_scroll.viewport.h);
            assert!(ui.list_scroll.thumb.h > 0.0);

            let vp = ui.list_scroll.viewport;
            let cx = vp.x + vp.w * 0.5;
            let cy = vp.y + vp.h * 0.5;
            assert!(ui.scroll_at(cx, cy, -2.0, 0));
            for _ in 0..600 {
                if !ui.tick_animations(&state).1 {
                    break;
                }
            }
            let after_down = ui.list_scroll.offset;
            assert!(after_down > 0.0);

            // Repaint must not bounce scroll_offset back to 0.
            ui.paint(hwnd, &state);
            assert!((ui.list_scroll.offset - after_down).abs() < 0.01);

            // Scroll to bottom and verify clamping at max_scroll without bounce.
            let max_scroll = (ui.list_scroll.content_h - ui.list_scroll.viewport.h).max(0.0);
            assert!(ui.scroll_at(cx, cy, -100.0, 0));
            for _ in 0..600 {
                if !ui.tick_animations(&state).1 {
                    break;
                }
            }
            assert!((ui.list_scroll.offset - max_scroll).abs() < 0.01);
            ui.paint(hwnd, &state);
            assert!((ui.list_scroll.offset - max_scroll).abs() < 0.01);

            // Scroll back up to top.
            assert!(ui.scroll_at(cx, cy, 100.0, 0));
            for _ in 0..600 {
                if !ui.tick_animations(&state).1 {
                    break;
                }
            }
            assert_eq!(ui.list_scroll.offset, 0.0);
            Ok(())
        })();
        // SAFETY: all rendering has finished; this test owns hwnd.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        result
    }

    #[test]
    fn network_adapter_panel_emits_all_and_single_adapter_hit_regions()
    -> Result<(), Box<dyn std::error::Error>> {
        use velt_core::{NetworkAdapterSample, SystemSnapshot, SystemSummary};
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

        // SAFETY: CreateWindowExW creates a temporary hidden STATIC popup window for offscreen UI testing.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("VeltUiNetAdapterTest"),
                WS_POPUP,
                0,
                0,
                1240,
                780,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let mut state = AppState::new();
            state.apply_snapshot(Arc::new(SystemSnapshot {
                timestamp_ms: 1_000,
                summary: SystemSummary {
                    network_status: velt_core::SampleStatus::Ready,
                    net_adapter_name: "全部网卡 (2)".to_owned(),
                    net_rx_bytes_per_sec: 1_500_000,
                    net_tx_bytes_per_sec: 300_000,
                    net_adapters: vec![
                        NetworkAdapterSample {
                            luid: 101,
                            name: "Ethernet".to_owned(),
                            description: "Intel I225-V".to_owned(),
                            is_hardware: true,
                            is_default_egress: false,
                            rx_bytes_per_sec: 1_000_000,
                            tx_bytes_per_sec: 200_000,
                            link_speed_bps: 2_500_000_000,
                        },
                        NetworkAdapterSample {
                            luid: 202,
                            name: "VPN".to_owned(),
                            description: "WireGuard Tunnel".to_owned(),
                            is_hardware: false,
                            is_default_egress: false,
                            rx_bytes_per_sec: 500_000,
                            tx_bytes_per_sec: 100_000,
                            link_speed_bps: 1_000_000_000,
                        },
                    ],
                    ..SystemSummary::default()
                },
                processes: Vec::new(),
                ports: Vec::new(),
            }));

            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);
            ui.set_active_tab(ActiveTab::Performance);
            ui.active_metric = PerfMetric::Network;
            ui.paint(hwnd, &state);

            for expected in [
                UiAction::SelectNetAdapter(None),
                UiAction::SelectNetAdapter(Some(101)),
                UiAction::SelectNetAdapter(Some(202)),
            ] {
                let rect = ui
                    .hit_regions
                    .iter()
                    .find(|r| r.action == expected)
                    .map(|r| r.rect)
                    .expect("network adapter hit region missing");
                assert_eq!(
                    ui.hit_test(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5),
                    expected
                );
            }

            let dns_rect = ui
                .hit_regions
                .iter()
                .find(|r| r.action == UiAction::FlushDnsCache)
                .map(|r| r.rect)
                .expect("FlushDnsCache hit region missing");
            assert_eq!(
                ui.hit_test(dns_rect.x + dns_rect.w * 0.5, dns_rect.y + dns_rect.h * 0.5),
                UiAction::FlushDnsCache
            );
            assert!(
                ui.net_adapter_panel_y >= ui.net_stats_bottom_y + 12.0,
                "adapter panel top ({}) must be >= 12px below stat cards bottom ({})",
                ui.net_adapter_panel_y,
                ui.net_stats_bottom_y
            );

            state.select_net_adapter(Some(101));
            ui.paint(hwnd, &state);
            let (title, value, scale, stats) = ui.perf_text.as_ref().unwrap();
            assert_eq!(title, "网络 · Ethernet");
            assert_eq!(value, "1.1 MB/s");
            assert!((*scale - network_chart_max(1_000_000.0 / (1024.0 * 1024.0))).abs() < 0.001);
            assert_eq!(stats[0].1, "0.95 MB/s");
            assert_eq!(stats[1].1, "0.19 MB/s");
            state.paused = true;
            state.select_net_adapter(Some(202));
            ui.paint(hwnd, &state);
            let (title, value, _, stats) = ui.perf_text.as_ref().unwrap();
            assert_eq!(title, "网络 · VPN");
            assert_eq!(value, "0.6 MB/s");
            assert_eq!(stats[0].1, "0.48 MB/s");
            assert_eq!(stats[1].1, "0.10 MB/s");
            state.select_net_adapter(Some(999));
            ui.paint(hwnd, &state);
            let (title, value, scale, _) = ui.perf_text.as_ref().unwrap();
            assert_eq!(title, "网络 · 所选网卡已断开");
            assert_eq!(value, "已断开");
            assert_eq!(*scale, 0.5);

            // The selected NIC disappears, returns without a baseline, then
            // records a genuine idle interval. The other NIC remains live.
            state.paused = false;
            state.select_net_adapter(Some(202));
            let baseline = state.latest.as_ref().unwrap().as_ref().clone();
            for (i, status) in ["已断开", "待采样", "实时"].into_iter().enumerate() {
                let mut snap = baseline.clone();
                snap.timestamp_ms = (i as u64 + 2) * 1000;
                let s = &mut snap.summary;
                s.cpu_pending = i != 2;
                s.active_net_adapter_luid = Some(202);
                s.net_rx_bytes_per_sec = 0;
                s.net_tx_bytes_per_sec = 0;
                if i == 0 {
                    s.net_adapters.pop();
                } else {
                    s.net_adapters[1].rx_bytes_per_sec = 0;
                    s.net_adapters[1].tx_bytes_per_sec = 0;
                    if i == 1 {
                        s.net_pending_luids = vec![202];
                    }
                }
                assert_eq!(s.history_network_kbps(), (i == 2).then_some(0));
                state.apply_snapshot(Arc::new(snap));
                let cpu = if i == 2 { "0.0%" } else { "待采样" };
                ui.set_active_tab(ActiveTab::Processes);
                ui.paint(hwnd, &state);
                assert_eq!(ui.kpi_text[0].0, cpu);
                assert_eq!(ui.kpi_text[3].1, status);
                assert_eq!(ui.kpi_text[3].0 == "—", i != 2);
                ui.set_active_tab(ActiveTab::Performance);
                ui.active_metric = PerfMetric::Cpu;
                ui.paint(hwnd, &state);
                assert_eq!(ui.perf_text.as_ref().unwrap().1, cpu);
                ui.active_metric = PerfMetric::Network;
                ui.paint(hwnd, &state);
                assert_eq!(
                    ui.perf_text.as_ref().unwrap().1,
                    if i == 2 { "0.0 MB/s" } else { status }
                );
            }
            Ok(())
        })();
        // SAFETY: all rendering has finished; this test owns hwnd.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        result
    }

    #[test]
    fn sidebar_icons_have_consistent_centered_non_overlapping_layout()
    -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

        // SAFETY: CreateWindowExW creates a temporary hidden STATIC popup window for offscreen UI testing.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("VeltUiSidebarIconTest"),
                WS_POPUP,
                0,
                0,
                1200,
                760,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);
            ui.resize(1200, 760, 96);
            let state = AppState::new();
            ui.paint(hwnd, &state);

            let expected_tabs = [
                ActiveTab::Processes,
                ActiveTab::Performance,
                ActiveTab::Models,
                ActiveTab::Startup,
                ActiveTab::Settings,
            ];
            assert_eq!(ui.sidebar_nav_rects.len(), expected_tabs.len());
            for (idx, &tab) in expected_tabs.iter().enumerate() {
                let (recorded_tab, btn, icon) = ui.sidebar_nav_rects[idx];
                assert_eq!(recorded_tab, tab);
                assert_eq!(icon.w, 16.0);
                assert_eq!(icon.h, 16.0);
                assert!(icon.x >= btn.x + 10.0);
                assert!(icon.y >= btn.y + 4.0);
                assert!(icon.x + icon.w < btn.x + 36.0);
                assert!(icon.y + icon.h <= btn.y + btn.h - 4.0);
                let btn_cy = btn.y + btn.h * 0.5;
                let icon_cy = icon.y + icon.h * 0.5;
                assert!((btn_cy - icon_cy).abs() <= 0.5);
            }
            Ok(())
        })();
        // SAFETY: all rendering has finished; this test owns hwnd.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        result
    }

    #[test]
    fn sidebar_icon_rect_scales_harmoniously_with_font_scale() {
        let btn = Rect::new(10.0, 68.0, 176.0, 33.0);
        let r95 = sidebar_icon_rect(btn, 0.95);
        let r100 = sidebar_icon_rect(btn, 1.0);
        let r110 = sidebar_icon_rect(btn, 1.1);
        assert_eq!(r95.w, 15.0);
        assert_eq!(r95.h, 15.0);
        assert_eq!(r100.w, 16.0);
        assert_eq!(r100.h, 16.0);
        assert_eq!(r110.w, 18.0);
        assert_eq!(r110.h, 18.0);
        for r in [r95, r100, r110] {
            assert!(r.y >= btn.y);
            assert!(r.y + r.h <= btn.y + btn.h);
            assert!((btn.y + btn.h * 0.5 - (r.y + r.h * 0.5)).abs() <= 0.5);
        }
    }

    #[test]
    fn name_cell_layout_stays_single_line_and_never_overflows() {
        let wide = layout_name_cell_segments(50.0, 260.0, 90.0, Some(64.0), Some(56.0));
        assert_eq!(wide.primary_rect_w, 92.0);
        let (px, pw) = wide.tag_rect.expect("tag pill should fit");
        assert!(px >= 50.0 + 92.0);
        assert!(px + pw <= 310.0);
        let (sx, sw) = wide.secondary_rect.expect("secondary exe should fit");
        assert!(sx >= px + pw);
        assert!(sx + sw <= 310.0);

        // Short fractional name gets ceil + 2px headroom so DirectWrite never clips to "V...".
        let short_name = layout_name_cell_segments(50.0, 240.0, 24.3, None, Some(48.0));
        assert_eq!(short_name.primary_rect_w, 27.0);
        assert!(short_name.secondary_rect.is_some());

        // Long window title reserves space for the secondary .exe label when label_w >= 160.
        let long_title = layout_name_cell_segments(50.0, 220.0, 320.0, None, Some(64.0));
        let (lsx, lsw) = long_title
            .secondary_rect
            .expect("secondary exe must stay visible for long titles");
        assert!(lsw >= 64.0);
        assert!(lsx + lsw <= 270.0);

        let tight = layout_name_cell_segments(50.0, 120.0, 95.0, Some(80.0), Some(60.0));
        assert_eq!(tight.primary_rect_w, 97.0);
        if let Some((tpx, tpw)) = tight.tag_rect {
            assert!(tpx + tpw <= 170.0);
        }
        assert!(tight.secondary_rect.is_none());

        let ultra_narrow = layout_name_cell_segments(50.0, 40.0, 140.0, Some(60.0), Some(50.0));
        assert_eq!(ultra_narrow.primary_rect_w, 40.0);
        assert!(ultra_narrow.tag_rect.is_none());
        assert!(ultra_narrow.secondary_rect.is_none());
    }

    #[test]
    fn gpu_perf_layout_enforces_spacing_and_zero_overlap() {
        for (w, h) in [(900.0, 540.0), (1200.0, 760.0), (1440.0, 900.0)] {
            let right_r = Rect::new(220.0, 44.0, w - 220.0, h - 44.0);
            let px = right_r.x + 26.0;
            let pw = right_r.w - 52.0;
            let gl = layout_gpu_perf_regions(right_r, px, pw);
            assert!(gl.engines_r.y >= gl.chart_r.y + gl.chart_r.h + 12.0);
            assert!(gl.stats_y >= gl.engines_r.y + gl.engines_r.h + 12.0);
            assert!(gl.stats_y + 58.0 <= right_r.y + right_r.h);
        }
    }

    #[test]
    fn grouped_process_list_scroll_bounds_culling_and_height_consistency()
    -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

        // SAFETY: STATIC is built in; this test owns this hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("VeltUiGroupedScrollTest"),
                WS_POPUP,
                0,
                0,
                1200,
                760,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let mut state = AppState::new();
            let mut processes = Vec::new();
            for i in 0..80u32 {
                let category = match i % 3 {
                    0 => velt_core::ProcessCategory::App,
                    1 => velt_core::ProcessCategory::Background,
                    _ => velt_core::ProcessCategory::Windows,
                };
                let group = match category {
                    velt_core::ProcessCategory::App => velt_core::ProcessGroup::App,
                    velt_core::ProcessCategory::Background => velt_core::ProcessGroup::Background,
                    velt_core::ProcessCategory::Windows => velt_core::ProcessGroup::System,
                };
                processes.push(velt_core::ProcessSample {
                    pid: 1000 + i,
                    ppid: 4,
                    name: format!("proc_{i:02}.exe"),
                    group,
                    cpu_percent: 1.0,
                    private_working_set: (100 - i) as u64 * 1024 * 1024,
                    working_set_size: 0,
                    disk_bytes_per_sec: 0,
                    net_bps: 0,
                    threads: 2,
                    handles: 10,
                    priority_base: 8,
                    is_suspended: false,
                    session_id: 1,
                    commit_bytes: (100 - i) as u64 * 1024 * 1024,
                    kernel_percent: 0.2,
                    user_percent: 0.8,
                    read_total_bytes: 0,
                    write_total_bytes: 0,
                    create_time: 100,
                    exe_path: Arc::from(""),
                    file_description: Arc::from(""),
                    window_title: String::new(),
                    subprocess_role: String::new(),
                    semantic_tag: String::new(),
                    user: Arc::from("User"),
                    arch: "x64".to_owned(),
                    integrity: "中".to_owned(),
                    is_efficiency_mode: false,
                    is_hung: false,
                    has_visible_window: category == velt_core::ProcessCategory::App,
                    category,
                    gpu_percent: 0.0,
                    context_switches: 0,
                    hard_faults: 0,
                    paged_pool_bytes: 0,
                    non_paged_pool_bytes: 0,
                    gpu_dedicated_bytes: 0,
                    gpu_shared_bytes: 0,
                    command_line: Arc::from(""),
                    file_version: Arc::from(""),
                });
            }
            state.apply_snapshot(Arc::new(velt_core::SystemSnapshot {
                timestamp_ms: 1_000,
                summary: velt_core::SystemSummary::default(),
                processes,
                ports: Vec::new(),
            }));

            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);
            ui.resize(1200, 760, 96);
            ui.set_active_tab(ActiveTab::Processes);
            ui.paint(hwnd, &state);

            let total_items = ui.cached_proc_items.len();
            assert_eq!(total_items, 80);
            let stride = ui.row_height() + 1.0;
            assert!((ui.list_scroll.content_h - (total_items as f32 * stride + 8.0)).abs() < 0.01);

            // Culling: only visible rows in the viewport emit rclick_regions, not all 80 processes.
            let visible_max = ((ui.list_scroll.viewport.h / stride).ceil() as usize) + 2;
            assert!(ui.rclick_regions.len() <= visible_max);
            assert!(ui.rclick_regions.len() < 30);

            // Scroll to the bottom and verify clamping and last row visibility.
            let max_scroll = (ui.list_scroll.content_h - ui.list_scroll.viewport.h).max(0.0);
            assert!(max_scroll > 0.0);
            assert!(ui.scroll_to_edge(true, 0));
            assert!((ui.list_scroll.offset - max_scroll).abs() < 0.01);
            assert_eq!(ui.list_scroll.offset, ui.list_scroll.target);
            ui.paint(hwnd, &state);
            assert!(ui.rclick_regions.len() <= visible_max);
            assert!(
                ui.rclick_regions
                    .iter()
                    .all(|reg| reg.rect.y + reg.rect.h >= ui.list_scroll.viewport.y
                        && reg.rect.y <= ui.list_scroll.viewport.y + ui.list_scroll.viewport.h)
            );

            // Collapsing a category shrinks list_content_h and clamps scroll_offset cleanly.
            state.toggle_category_collapsed(velt_core::ProcessCategory::Background);
            ui.paint(hwnd, &state);
            let collapsed_items = ui.cached_proc_items.len();
            assert!(collapsed_items < total_items);
            assert!(
                (ui.list_scroll.content_h - (collapsed_items as f32 * stride + 8.0)).abs() < 0.01
            );
            let new_max = (ui.list_scroll.content_h - ui.list_scroll.viewport.h).max(0.0);
            assert!(ui.list_scroll.offset <= new_max + 0.01);
            Ok(())
        })();
        // SAFETY: all rendering has finished; this test owns hwnd.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        result
    }

    #[test]
    fn refresh_anchors_scroll_to_top_visible_row() -> windows_core::Result<()> {
        let mut state = AppState::new();
        state.mode = velt_state::ViewMode::Pro;
        state.sort = velt_state::SortColumn::Cpu;
        state.sort_asc = false;
        let make_proc = |pid: u32, cpu: f32| velt_core::ProcessSample {
            pid,
            ppid: 4,
            name: format!("proc-{pid}.exe"),
            group: velt_core::ProcessGroup::Background,
            cpu_percent: cpu,
            private_working_set: 1024,
            working_set_size: 0,
            disk_bytes_per_sec: 0,
            net_bps: 0,
            threads: 2,
            handles: 10,
            priority_base: 8,
            is_suspended: false,
            session_id: 1,
            commit_bytes: 1024,
            kernel_percent: 0.0,
            user_percent: cpu,
            read_total_bytes: 0,
            write_total_bytes: 0,
            create_time: pid as i64 * 10,
            exe_path: Arc::from(""),
            file_description: Arc::from(""),
            window_title: String::new(),
            subprocess_role: String::new(),
            semantic_tag: String::new(),
            user: Arc::from("User"),
            arch: "x64".to_owned(),
            integrity: "中".to_owned(),
            is_efficiency_mode: false,
            is_hung: false,
            has_visible_window: false,
            category: velt_core::ProcessCategory::Background,
            gpu_percent: 0.0,
            context_switches: 0,
            hard_faults: 0,
            paged_pool_bytes: 0,
            non_paged_pool_bytes: 0,
            gpu_dedicated_bytes: 0,
            gpu_shared_bytes: 0,
            command_line: Arc::from(""),
            file_version: Arc::from(""),
        };
        let processes: Vec<_> = (1..=40).map(|i| make_proc(i, (41 - i) as f32)).collect();
        state.apply_snapshot(Arc::new(velt_core::SystemSnapshot {
            timestamp_ms: 1_000,
            summary: velt_core::SystemSummary::default(),
            processes,
            ports: Vec::new(),
        }));

        let mut ui = VeltUi::new(96)?;
        ui.list_scroll.viewport = Rect::new(200.0, 100.0, 600.0, 300.0);
        ui.set_active_tab(ActiveTab::Processes);
        ui.prepare_process_items(&state);
        let stride = ui.row_height() + 1.0;
        ui.list_scroll.offset = 10.0 * stride;
        ui.list_scroll.target = 10.0 * stride;
        let anchored_pid = ui.cached_proc_items[10].row.pid;

        // Reorder snapshot so anchored_pid moves down by 3 rows.
        let mut processes2: Vec<_> = (1..=40)
            .map(|i| {
                let cpu = if i == anchored_pid - 1 || i == anchored_pid - 2 || i == anchored_pid - 3
                {
                    1.0
                } else {
                    (41 - i) as f32
                };
                make_proc(i, cpu)
            })
            .collect();
        processes2.push(make_proc(100, 99.0));
        processes2.push(make_proc(101, 98.0));
        processes2.push(make_proc(102, 97.0));
        processes2.push(make_proc(103, 96.0));
        processes2.push(make_proc(104, 95.0));
        state.apply_snapshot(Arc::new(velt_core::SystemSnapshot {
            timestamp_ms: 2_000,
            summary: velt_core::SystemSummary::default(),
            processes: processes2,
            ports: Vec::new(),
        }));

        ui.prepare_process_items(&state);
        let new_top_idx = (ui.list_scroll.offset / stride).floor() as usize;
        assert_eq!(ui.cached_proc_items[new_top_idx].row.pid, anchored_pid);
        Ok(())
    }

    #[test]
    fn large_and_maximized_viewports_fill_shell_and_process_table_without_right_gap()
    -> windows_core::Result<()> {
        let mut ui = VeltUi::new(96)?;
        for (phys_w, phys_h, dpi) in [
            (1240u32, 780u32, 96u32),
            (1920, 1080, 96),
            (1240, 780, 96),
            (2560, 1440, 144),
            (1860, 1170, 144),
            (1240, 780, 96),
        ] {
            ui.resize(phys_w, phys_h, dpi);
            let scale = dpi as f32 / 96.0;
            let expected_w = phys_w as f32 / scale;
            let expected_h = phys_h as f32 / scale;
            let (sidebar_r, header_r, body_r) = ui.compute_shell_layout();

            assert!((sidebar_r.w - SIDEBAR_W).abs() < 0.5);
            assert!((header_r.x - SIDEBAR_W).abs() < 0.5);
            assert!((header_r.w - (expected_w - SIDEBAR_W)).abs() < 0.5);
            assert!((body_r.x - SIDEBAR_W).abs() < 0.5);
            assert!((body_r.w - (expected_w - SIDEBAR_W)).abs() < 0.5);
            assert!((body_r.h - (expected_h - HEADER_H)).abs() < 0.5);

            let hdr_w = body_r.w - 40.0;
            for is_pro in [false, true] {
                let cols = ui.compute_process_column_widths(hdr_w, is_pro);
                assert!(
                    (cols.total() - hdr_w).abs() < 0.5,
                    "table width {} should match hdr_w {} (is_pro={is_pro})",
                    cols.total(),
                    hdr_w
                );
                assert!(cols.name > 400.0);
            }

            // Even after user resizes numeric columns, the flexible Name column absorbs remaining width.
            ui.col_widths[0][2] = Some(120.0);
            ui.col_widths[0][4] = Some(140.0);
            let cols_after = ui.compute_process_column_widths(hdr_w, true);
            assert!((cols_after.total() - hdr_w).abs() < 0.5);
            ui.col_widths[0] = [None; 8];
        }
        Ok(())
    }

    #[test]
    fn context_actions_keep_the_instance_captured_before_pid_reuse()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut ui = VeltUi::new(96)?;
        ui.resize(1200, 760, 96);
        ui.context_titles.push_str("app.exe");
        ui.rclick_regions.push(RClickRegion {
            rect: Rect::new(20.0, 100.0, 400.0, 32.0),
            title: 0..ui.context_titles.len(),
            target: ContextTarget::Process {
                pid: 4321,
                create_time: 100,
                has_children: true,
                is_expanded: false,
                is_suspended: false,
                has_exe: true,
                has_window: false,
                is_watched: false,
                is_explorer: false,
            },
        });
        assert!(ui.open_context_menu_at(120.0, 116.0));
        if let ContextTarget::Process { create_time, .. } = &mut ui.rclick_regions[0].target {
            *create_time = 200;
        }
        assert_eq!(ui.context_process_instance(), Some((4321, 100)));
        let actions: Vec<_> = ui
            .context_menu
            .items
            .iter()
            .chain(
                ui.context_menu
                    .items
                    .iter()
                    .flat_map(|item| item.submenu.iter()),
            )
            .map(|item| item.action.clone())
            .collect();
        let expected = UiAction::EndProcessPid(4321, 100);
        assert!(actions.contains(&expected), "{expected:?}");
        Ok(())
    }

    #[test]
    fn process_context_menu_cascading_submenus_hover_and_hit_test()
    -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        // SAFETY: STATIC is built in; this test owns the hidden render window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Velt submenu hit test"),
                WS_POPUP,
                0,
                0,
                1200,
                760,
                None,
                None,
                None,
                None,
            )?
        };
        let result: Result<(), Box<dyn std::error::Error>> = (|| {
            let mut ui = VeltUi::new(96)?;
            ui.set_render_preference(RenderPreference::Software);
            ui.resize(1200, 760, 96);
            let state = AppState::new();
            ui.paint(hwnd, &state);

            ui.rclick_regions.clear();
            ui.context_titles.clear();
            ui.context_titles.push_str("app.exe · PID 7777");
            ui.rclick_regions.push(RClickRegion {
                rect: Rect::new(40.0, 120.0, 400.0, 32.0),
                title: 0..ui.context_titles.len(),
                target: ContextTarget::Process {
                    pid: 7777,
                    create_time: 42,
                    has_children: false,
                    is_expanded: false,
                    is_suspended: false,
                    has_exe: true,
                    has_window: false,
                    is_watched: false,
                    is_explorer: false,
                },
            });

            assert!(ui.open_context_menu_at(220.0, 136.0));
            ui.menu_progress = 1.0;

            for (label, expected_action) in [
                (
                    "性能与调度",
                    UiAction::SetProcessPriorityPid(7777, 42, PriorityClass::High),
                ),
                ("复制", UiAction::CopyProcessCommandLinePid(7777)),
            ] {
                let parent_idx = ui
                    .context_menu
                    .items
                    .iter()
                    .position(|item| item.label == label)
                    .unwrap_or_else(|| panic!("missing submenu parent {label}"));
                let parent_r = ui
                    .context_menu
                    .parent_item_rect(parent_idx, ui.width, ui.height, 0.0, 1.0)
                    .expect("parent rect");

                assert!(ui.update_hover(parent_r.x + 20.0, parent_r.y + parent_r.h * 0.5));
                assert_eq!(ui.context_menu.active_submenu, Some(parent_idx));

                ui.paint(hwnd, &state);
                assert!(ui.context_menu.submenu_rect.is_some());

                let sub_hit = ui
                    .hit_regions
                    .iter()
                    .rfind(|hit| hit.action == expected_action)
                    .map(|hit| hit.rect)
                    .unwrap_or_else(|| {
                        panic!("missing submenu hit region for {expected_action:?}")
                    });
                assert_eq!(
                    ui.hit_test(sub_hit.x + sub_hit.w * 0.5, sub_hit.y + sub_hit.h * 0.5),
                    expected_action
                );
            }

            // Hovering a non-parent item collapses the active submenu.
            let first_r = ui
                .context_menu
                .parent_item_rect(0, ui.width, ui.height, 0.0, 1.0)
                .expect("first item rect");
            assert!(ui.update_hover(first_r.x + 20.0, first_r.y + first_r.h * 0.5));
            assert_eq!(ui.context_menu.active_submenu, None);

            ui.close_context_menu();
            assert!(!ui.is_context_menu_open());
            Ok(())
        })();
        // SAFETY: all paint calls finished and this test owns hwnd.
        unsafe {
            DestroyWindow(hwnd)?;
        }
        result
    }

    #[test]
    fn submenu_hover_tolerance_tracks_both_opening_directions() {
        for direction in [-1.0_f32, 1.0] {
            let anchor = (300.0, 200.0);
            let sub = Rect::new(
                if direction > 0.0 { 420.0 } else { 0.0 },
                10.0,
                180.0,
                460.0,
            );
            let diagonal = (anchor.0 + direction * 50.0, 260.0);
            assert!(submenu_hover_corridor(anchor, anchor, diagonal, sub));
            assert!(!submenu_hover_corridor(anchor, diagonal, anchor, sub));
            assert!(!submenu_hover_corridor(
                anchor,
                anchor,
                (diagonal.0, 450.0),
                sub
            ));
        }
    }

    #[test]
    fn history_timestamps_zoom_and_empty_ranges_share_plot_coordinates() -> windows_core::Result<()>
    {
        let mut ui = VeltUi::new(96)?;
        ui.set_active_tab(ActiveTab::Performance);
        ui.active_metric = PerfMetric::History;
        let now = now_unix_secs();
        let start = now - 3600;
        ui.set_history(
            [360, 720, 3240]
                .into_iter()
                .map(|offset| HistoryPoint {
                    timestamp_secs: start + offset,
                    cpu_percent: 30.0,
                    memory_percent: 40.0,
                    disk_kbps: 0,
                    net_kbps: Some(0),
                    top_processes: Default::default(),
                })
                .collect::<Vec<_>>()
                .into(),
        );
        let state = AppState::new();
        let panel = Rect::new(220.0, 44.0, 700.0, 400.0);
        ui.set_history_zoom(Some((start, now)));
        ui.draw_history_panel(panel, 246.0, 648.0, &state);
        for (actual, expected) in ui.history_x.iter().zip([0.1, 0.2, 0.9]) {
            assert!((actual - expected).abs() < 0.0001);
        }
        let x = ui.history_plot.x + ui.history_plot.w * 0.2;
        assert_eq!(ui.history_index_at(x), Some(1));
        assert!(ui.zoom_history_at(x, 1.0));
        let (left, right) = ui.history_zoom_range.unwrap();
        assert_eq!(left + (right - left) / 5, start + 720);

        ui.set_history_zoom(Some((start + 1200, start + 1500)));
        ui.hit_regions.clear();
        ui.draw_history_panel(panel, 246.0, 648.0, &state);
        assert!(ui.history_cpu.is_empty());
        assert!(ui.history_plot.w > 0.0);
        assert_eq!(ui.history_index_at(ui.history_plot.x), None);
        assert!(ui.scroll_at(ui.history_plot.x + 10.0, ui.history_plot.y + 10.0, -1.0, 0));
        let (left, right) = ui.history_zoom_range.unwrap();
        assert!(right - left > 300);
        Ok(())
    }

    #[test]
    fn context_menu_and_submenu_flip_inside_viewport_at_bottom_right()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut ui = VeltUi::new(96)?;
        ui.resize(1000, 680, 96);
        ui.rclick_regions.clear();
        ui.context_titles.clear();
        ui.context_titles.push_str("edge.exe · PID 8888");
        ui.rclick_regions.push(RClickRegion {
            rect: Rect::new(800.0, 620.0, 180.0, 40.0),
            title: 0..ui.context_titles.len(),
            target: ContextTarget::Process {
                pid: 8888,
                create_time: 42,
                has_children: false,
                is_expanded: false,
                is_suspended: false,
                has_exe: true,
                has_window: false,
                is_watched: false,
                is_explorer: false,
            },
        });

        assert!(ui.open_context_menu_at(960.0, 650.0));
        ui.menu_progress = 1.0;

        let (main_r, _, _) = ui.context_menu.compute_main_rect(ui.width, ui.height, 1.0);
        assert!(main_r.x >= MENU_MARGIN);
        assert!(main_r.y >= MENU_MARGIN);
        assert!(main_r.x + main_r.w <= ui.width - MENU_MARGIN + 0.5);
        assert!(main_r.y + main_r.h <= ui.height - MENU_MARGIN + 0.5);

        let perf_idx = ui
            .context_menu
            .items
            .iter()
            .position(|item| item.label == "性能与调度")
            .expect("missing 性能与调度");
        assert!(ui.open_context_submenu(perf_idx));
        let sub_r = ui.context_menu.submenu_rect.expect("submenu rect");
        assert!(
            sub_r.x + sub_r.w <= main_r.x,
            "submenu should flip to left of main menu at right edge: sub_r={sub_r:?}, main_r={main_r:?}"
        );
        assert!(sub_r.x >= MENU_MARGIN);
        assert!(sub_r.y >= MENU_MARGIN);
        assert!(sub_r.x + sub_r.w <= ui.width - MENU_MARGIN + 0.5);
        assert!(sub_r.y + sub_r.h <= ui.height - MENU_MARGIN + 0.5);
        Ok(())
    }

    #[test]
    fn trim_for_tray_hide_releases_icon_and_history_caches()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut ui = VeltUi::new(96)?;
        ui.icon_cache.insert(
            "C:\\Windows\\System32\\notepad.exe",
            Some(velt_core::IconPixels {
                width: 16,
                height: 16,
                rgba: vec![255; 16 * 16 * 4],
            }),
        );
        ui.set_history(Arc::from([HistoryPoint {
            timestamp_secs: 1_700_000_000,
            cpu_percent: 25.0,
            memory_percent: 50.0,
            disk_kbps: 0,
            net_kbps: Some(0),
            top_processes: Default::default(),
        }]));
        ui.history_cpu.extend_from_slice(&[10.0, 20.0, 30.0]);
        ui.history_x.extend_from_slice(&[0.0, 0.5, 1.0]);
        assert!(!ui.icon_cache.is_empty());
        assert!(!ui.history_points.is_empty());

        ui.trim_for_tray_hide();
        assert!(ui.icon_cache.is_empty());
        assert!(ui.history_points.is_empty());
        assert!(ui.history_cpu.is_empty());
        assert_eq!(ui.history_cpu.capacity(), 0);
        assert!(ui.history_x.is_empty());
        assert_eq!(ui.history_x.capacity(), 0);
        assert!(ui.cached_proc_items.is_empty());
        assert_eq!(ui.cached_proc_items.capacity(), 0);
        Ok(())
    }
}
