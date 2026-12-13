//! Velt Task Manager desktop binary wiring `velt-core`, `velt-state`, `velt-win32`, and `velt-ui`.

#![windows_subsystem = "windows"]

mod actions;
mod maintenance;
mod worker;

use maintenance::{MaintenanceQueue, acknowledge_rules, flush_rules};
use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use velt_core::Fixed;
use worker::QueryWorker;

use velt_ai::{AiConfig, AiMonitor, AiShared, load_config};
use velt_core::{
    CoreError, HistoryPoint, HistoryStore, IconPixels, MAX_CLEAN_LOG_ENTRIES, MemoryCleanLogEntry,
    MemoryCleanMode, MemoryCleanReport, MemoryCleanTargets, PaletteCommand, RuleEvaluator,
    ServiceOp, TrustReport, VeltSettings, WaitChainReport, WatchdogRule,
    analyze_process_wait_chain, clean_system_memory, clean_system_memory_with_targets,
    clear_taskmgr_takeover, extract_exe_icon, flush_dns_cache, inspect_process,
    inspect_process_for_instance, inspect_process_handles_for_instance,
    inspect_process_modules_for_instance, inspect_process_threads_for_instance, is_elevated,
    is_run_at_startup, list_listening_ports, list_startup_items, load_clean_history, now_unix_secs,
    parse_palette_command, query_memory_overview, restart_service, resume_process_for_instance,
    save_clean_history, save_rules, set_taskmgr_takeover, start_service, stop_service,
    suspend_process_for_instance, sync_run_at_startup_if_needed, terminate_process_for_instance,
    top5_from_processes, trim_current_working_set, verify_process_trust,
};
use velt_state::{AppState, CollectorLoop, DrawerTab, SharedSnapshot, ViewMode};
use velt_ui::menu::{POPUP_MENU_WIDTH, PopupMenuEntry, PopupMenuView};
use velt_ui::painter::RenderPreference;
use velt_ui::pill::{FloatingPillView, PillDisplayConfig, PillStyle, pill_dimensions};
use velt_ui::theme::Theme;
use velt_ui::{ActiveTab, DoubleClickAction, FocusedInput, UiAction, VeltUi};
use velt_win32::{
    CursorKind, PillHandler, PopupMenuHandler, SingleInstanceGuard, TrayMenuCmd, TrayMenuState,
    WindowBounds, WindowConfig, WindowHandler, acquire_single_instance_checked,
    activate_existing_instance, apply_pill_region, close_and_wait_takeover, close_window,
    copy_to_clipboard_if_current, create_pill_window, end_window_spy_instance_at_cursor,
    force_close_window, get_window_bounds, init_dpi_awareness, invalidate,
    is_foreground_fullscreen, is_shift_down, is_window_maximized, open_file_location,
    pick_open_json_dialog, pick_save_csv_dialog, pick_save_json_dialog, pick_startup_file_dialog,
    post_deferred_init, post_icon_ready, post_snapshot_ready, read_from_clipboard_checked,
    relaunch_elevated_with_args, release_capture, resize_pill_window, restore_and_focus_window,
    run_window, set_animation_timer, set_capture, set_caret_timer, set_pill_click_through,
    set_pill_opacity, set_pill_visible, set_window_topmost, show_message_box, show_popup_menu,
    sync_floating_pill_position, toggle_main_window_visibility, toggle_maximize_window,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};

fn window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: hwnd is a valid window handle on the UI thread; GetDpiForWindow returns 0 on invalid handles.
    unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) }.max(96)
}

fn window_scale(hwnd: HWND) -> f32 {
    window_dpi(hwnd) as f32 / 96.0
}

struct AppPopupMenuHandler {
    view: PopupMenuView,
}

impl PopupMenuHandler for AppPopupMenuHandler {
    fn on_menu_paint(&mut self, hwnd: HWND, hover: Option<(f32, f32)>, pressed: bool) {
        self.view.paint(hwnd, hover, pressed);
    }

    fn on_menu_size(&mut self, _hwnd: HWND, width: u32, height: u32) {
        self.view.resize(width, height);
    }

    fn on_menu_dpi_changed(&mut self, _hwnd: HWND, dpi: u32) {
        self.view.set_dpi(dpi);
    }

    fn hit_test_command(&self, lx: f32, ly: f32) -> Option<usize> {
        self.view.hit_test_command(lx, ly)
    }
}

fn pill_cfg_from_settings(s: &VeltSettings) -> PillDisplayConfig {
    PillDisplayConfig {
        style: PillStyle::from_u8(s.floating_pill_style),
        surface: s.floating_pill_surface,
        byte_unit: velt_core::ByteUnit::Legacy,
        metrics: s.floating_pill_metrics,
        show_bars: s.floating_pill_show_bars,
    }
}

fn refresh_memory_overview(ui: &mut VeltUi, state: &AppState) {
    if !state.paused && !state.ctrl_frozen {
        ui.memory_overview = query_memory_overview();
    }
}

type PendingCleanQueue = Arc<Mutex<Vec<(&'static str, MemoryCleanReport)>>>;

struct CleanInFlightGuard(Arc<AtomicBool>);

impl CleanInFlightGuard {
    fn try_acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(Arc::clone(flag)))
    }
}

impl Drop for CleanInFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct PillShared {
    maintenance: Option<Arc<MaintenanceQueue>>,
    data_dir: Option<std::path::PathBuf>,
    settings: VeltSettings,
    settings_load_failed: bool,
    settings_dirty: bool,
    settings_save_failed: bool,
    settings_unwritten: bool,
    settings_revision: u64,
    theme: Theme,
    cpu_pct: Option<f32>,
    mem_pct: f32,
    mem_used_bytes: u64,
    rx_bps: Option<u64>,
    tx_bps: Option<u64>,
    gpu_pct: Option<f32>,
    npu_pct: Option<f32>,
    disk_pct: Option<f32>,
    temp_celsius: Option<u32>,
    cpu_spark: [f32; 16],
    pill_hwnd: Option<HWND>,
    main_hwnd: Option<HWND>,
    pending_clean: PendingCleanQueue,
    clean_in_flight: Arc<AtomicBool>,
}

fn cpu_label(cpu: Option<f32>) -> String {
    cpu.map_or_else(
        || "待采样".to_owned(),
        |value| format!("{:.0}%", Fixed::new(value)),
    )
}

impl PillShared {
    fn apply_network_sample(&mut self, summary: &velt_core::SystemSummary) {
        let network = summary.network_rates();
        self.rx_bps = network.map(|(rx, _)| rx);
        self.tx_bps = network.map(|(_, tx)| tx);
    }

    fn apply_loaded_settings(&mut self, outcome: velt_core::SettingsLoadOutcome) {
        self.settings_load_failed = outcome.is_error();
        self.settings = outcome.into_settings();
        self.settings_revision = self.settings_revision.wrapping_add(1);
        self.settings_dirty = false;
        self.settings_unwritten = false;
        self.settings_save_failed = false;
    }

    fn settings_warning(&self) -> Option<&'static str> {
        if self.settings_load_failed {
            Some("读取失败，设置仅本次有效")
        } else if self.data_dir.is_none() {
            Some("无数据目录，设置仅本次有效")
        } else if self.settings_unwritten {
            Some("写入失败，设置尚未保存")
        } else {
            None
        }
    }

    fn acknowledge_settings(&mut self, revision: u64, ok: bool) {
        if self.settings_revision == revision {
            self.settings_dirty = !ok;
            self.settings_unwritten = !ok;
            self.settings_save_failed = !ok;
        }
    }

    fn save_settings(&mut self) {
        self.settings_dirty = true;
        self.settings_revision = self.settings_revision.wrapping_add(1);
        let revision = self.settings_revision;
        if self.settings_load_failed || self.data_dir.is_none() {
            self.acknowledge_settings(revision, false);
        } else if let Some(dir) = &self.data_dir {
            let path = dir.join("settings.json");
            if let Some(queue) = &self.maintenance {
                queue.send(Maintenance::Settings(SettingsWrite {
                    path,
                    revision,
                    value: Box::new(self.settings.clone()),
                }));
                return;
            }
            // Never block a live window when the background worker could not start.
            let ok = self.main_hwnd.is_none()
                && velt_core::save_settings_to(&path, &self.settings).is_ok();
            self.acknowledge_settings(revision, ok);
        }
        if self.settings_save_failed
            && let Some(hwnd) = self.main_hwnd
        {
            post_snapshot_ready(hwnd.0 as isize);
        }
    }

    fn retry_settings(&mut self) -> &'static str {
        let Some(dir) = &self.data_dir else {
            return "无数据目录，请先导出本次设置，恢复目录后重启";
        };
        if self.settings_load_failed {
            // Never replace a repaired file with the in-memory defaults. Back up the
            // session separately, then let the next startup reapply all OS preferences.
            return match velt_core::load_settings_checked_from(&dir.join("settings.json")) {
                velt_core::SettingsLoadOutcome::Loaded(_) => {
                    "原配置已可读取，请导出本次设置后重启以载入原件"
                }
                velt_core::SettingsLoadOutcome::LoadError(_) => {
                    "原配置仍不可读，已保护原件，请导出本次设置"
                }
                velt_core::SettingsLoadOutcome::Missing(_) => {
                    "未找到原配置，请先导出本次设置，重启后再导入"
                }
            };
        }
        self.save_settings();
        if self.settings_save_failed {
            "设置仍无法保存，请先导出本次设置"
        } else if self.settings_dirty {
            "已重新提交保存，完成后警告会消失"
        } else {
            "设置已保存"
        }
    }

    fn pending_settings(&mut self) -> Option<SettingsWrite> {
        self.maintenance = None;
        self.main_hwnd = None;
        if !self.settings_dirty || self.settings_load_failed {
            return None;
        }
        Some(SettingsWrite {
            path: self.data_dir.as_ref()?.join("settings.json"),
            revision: self.settings_revision,
            value: Box::new(self.settings.clone()),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PillRole {
    Floating,
}

fn spawn_pill_clean(shared: &Rc<RefCell<PillShared>>, source: &'static str) {
    let (pending_clean, clean_in_flight, raw_main) = {
        let st = shared.borrow();
        (
            st.pending_clean.clone(),
            st.clean_in_flight.clone(),
            st.main_hwnd.map_or(0, |h| h.0 as isize),
        )
    };
    if let Some(guard) = CleanInFlightGuard::try_acquire(&clean_in_flight) {
        std::thread::spawn(Box::new(move || {
            let _guard = guard;
            let report = clean_system_memory(MemoryCleanMode::Gentle);
            if let Ok(mut queue) = pending_clean.lock() {
                queue.push((source, report));
            }
            if raw_main != 0 {
                post_snapshot_ready(raw_main);
            }
        }) as Box<dyn FnOnce() + Send>);
    }
}

fn sync_pills_layout(shared: &Rc<RefCell<PillShared>>) {
    sync_floating_pill_layout(shared);
}

fn sync_floating_pill_layout(shared: &Rc<RefCell<PillShared>>) {
    let (enabled, auto_hide, click_through, saved_pos, cfg, has_gpu, has_disk, main_hwnd, ph) = {
        let st = shared.borrow();
        (
            st.settings.floating_pill_enabled,
            st.settings.floating_pill_auto_hide_fullscreen,
            st.settings.pill_click_through,
            st.settings.floating_pill_pos,
            pill_cfg_from_settings(&st.settings),
            st.gpu_pct.is_some(),
            st.disk_pct.is_some(),
            st.main_hwnd,
            st.pill_hwnd,
        )
    };
    let Some(ph) = ph else {
        return;
    };
    if !enabled {
        set_pill_visible(ph, false);
        return;
    }
    set_pill_click_through(ph, click_through);
    let hide_fs = auto_hide && main_hwnd.is_some_and(|mh| is_foreground_fullscreen(mh, ph));
    let scale = window_scale(ph);
    let (fw_f, fh_f) = pill_dimensions(&cfg, has_gpu, has_disk);
    let fw = (fw_f * scale).round() as i32;
    let fh = (fh_f * scale).round() as i32;
    sync_floating_pill_position(ph, fw, fh, saved_pos);
    apply_pill_region(ph, fw, fh, pill_radius_px(&cfg, fh, scale));
    set_pill_visible(ph, !hide_fs);
    if !hide_fs {
        invalidate(ph);
    }
}

fn pill_radius_px(cfg: &PillDisplayConfig, ph: i32, scale: f32) -> i32 {
    match cfg.style {
        PillStyle::Compact => ph / 2,
        PillStyle::Card | PillStyle::Ring => (14.0 * scale).round() as i32,
        PillStyle::Micro => (8.0 * scale).round() as i32,
    }
}

struct AppPillHandler {
    shared: Rc<RefCell<PillShared>>,
    view: Option<FloatingPillView>,
    last_dims: (i32, i32, i32),
    role: PillRole,
}

impl PillHandler for AppPillHandler {
    fn on_pill_paint(&mut self, hwnd: HWND) {
        let (cfg, theme, metrics) = {
            let st = self.shared.borrow();
            (
                pill_cfg_from_settings(&st.settings),
                st.theme,
                velt_ui::pill::PillMetrics {
                    cpu_pct: st.cpu_pct,
                    mem_pct: st.mem_pct,
                    mem_used_bytes: st.mem_used_bytes,
                    rx_bps: st.rx_bps,
                    tx_bps: st.tx_bps,
                    gpu_pct: st.gpu_pct,
                    npu_pct: st.npu_pct,
                    disk_pct: st.disk_pct,
                    temp_celsius: st.temp_celsius,
                    cpu_spark: st.cpu_spark,
                },
            )
        };
        let scale = window_scale(hwnd);
        if self.role == PillRole::Floating {
            let (lw, lh) =
                pill_dimensions(&cfg, metrics.gpu_pct.is_some(), metrics.disk_pct.is_some());
            let pw = (lw * scale).round() as i32;
            let ph = (lh * scale).round() as i32;
            let radius_px = pill_radius_px(&cfg, ph, scale);
            if (pw, ph, radius_px) != self.last_dims {
                self.last_dims = (pw, ph, radius_px);
                resize_pill_window(hwnd, pw, ph);
                apply_pill_region(hwnd, pw, ph, radius_px);
            }
        }
        if let Some(view) = &mut self.view {
            view.set_dpi((scale * 96.0).round() as u32);
            view.theme = theme;
            view.paint(hwnd, &cfg, metrics);
        }
    }

    fn on_pill_dpi_changed(&mut self, _hwnd: HWND, dpi: u32) {
        if let Some(view) = &mut self.view {
            view.set_dpi(dpi);
        }
    }

    fn on_pill_size(&mut self, _hwnd: HWND, width: u32, height: u32) {
        if let Some(view) = &mut self.view {
            view.resize(width, height);
        }
    }

    fn on_pill_double_click(&mut self) {
        if self.role != PillRole::Floating {
            return;
        }
        let (action, main_hwnd) = {
            let st = self.shared.borrow();
            (st.settings.floating_pill_dblclick, st.main_hwnd)
        };
        match action {
            velt_core::PillDoubleClickAction::OpenMain => {
                if let Some(main_hwnd) = main_hwnd {
                    toggle_main_window_visibility(main_hwnd);
                }
            }
            velt_core::PillDoubleClickAction::CleanMemory => {
                spawn_pill_clean(&self.shared, "浮窗");
            }
            velt_core::PillDoubleClickAction::CycleStyle => {
                {
                    let mut st = self.shared.borrow_mut();
                    st.settings.floating_pill_style = (st.settings.floating_pill_style + 1) % 4;
                    st.save_settings();
                }
                sync_floating_pill_layout(&self.shared);
            }
        }
    }

    fn on_pill_moved(&mut self, x: i32, y: i32) {
        if self.role != PillRole::Floating {
            return;
        }
        let mut st = self.shared.borrow_mut();
        st.settings.floating_pill_pos = Some((x, y));
        st.save_settings();
    }

    fn on_pill_workarea_changed(&mut self, _hwnd: HWND) {}

    fn on_pill_hover(&mut self, hwnd: HWND, lx: f32, ly: f32) {
        let should_repaint = self.shared.borrow().settings.floating_pill_style == 1;
        if let Some(view) = &mut self.view {
            view.hover = Some((lx, ly));
        }
        if should_repaint {
            invalidate(hwnd);
        }
    }

    fn on_pill_mouse_leave(&mut self, hwnd: HWND) {
        let should_repaint = self.shared.borrow().settings.floating_pill_style == 1;
        if let Some(view) = &mut self.view {
            view.hover = None;
        }
        if should_repaint {
            invalidate(hwnd);
        }
    }

    fn on_pill_quick_action(&mut self, lx: f32, ly: f32) -> bool {
        let has_clean_btn = matches!(self.shared.borrow().settings.floating_pill_style, 0 | 1 | 3);
        if has_clean_btn
            && self
                .view
                .as_ref()
                .is_some_and(|v| v.hit_test_clean_btn(lx, ly))
        {
            spawn_pill_clean(&self.shared, "浮窗");
            return true;
        }
        false
    }

    fn on_pill_right_click(&mut self, hwnd: HWND) {
        let (theme, cpu, mem, style, opacity, locked) = {
            let st = self.shared.borrow();
            (
                st.theme,
                st.cpu_pct,
                st.mem_pct,
                st.settings.floating_pill_style,
                st.settings.floating_pill_opacity,
                st.settings.floating_pill_locked,
            )
        };
        let entries = vec![
            PopupMenuEntry::Header(format!(
                "桌面悬浮窗 · CPU {cpu} · MEM {mem:.0}%",
                cpu = cpu_label(cpu),
                mem = Fixed::new(mem)
            )),
            PopupMenuEntry::Action {
                id: 1,
                label: "一键清理内存".to_owned(),
                checked: false,
                danger: false,
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Action {
                id: 2,
                label: "样式：紧凑胶囊".to_owned(),
                checked: style == 0,
                danger: false,
            },
            PopupMenuEntry::Action {
                id: 3,
                label: "样式：双行卡片".to_owned(),
                checked: style == 1,
                danger: false,
            },
            PopupMenuEntry::Action {
                id: 4,
                label: "样式：微标条".to_owned(),
                checked: style == 2,
                danger: false,
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Action {
                id: 5,
                label: "透明度：100%".to_owned(),
                checked: opacity == 100,
                danger: false,
            },
            PopupMenuEntry::Action {
                id: 6,
                label: "透明度：92%".to_owned(),
                checked: opacity == 92,
                danger: false,
            },
            PopupMenuEntry::Action {
                id: 7,
                label: "透明度：82%".to_owned(),
                checked: opacity == 82,
                danger: false,
            },
            PopupMenuEntry::Action {
                id: 8,
                label: "透明度：72%".to_owned(),
                checked: opacity == 72,
                danger: false,
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Action {
                id: 9,
                label: "锁定位置".to_owned(),
                checked: locked,
                danger: false,
            },
            PopupMenuEntry::Action {
                id: 10,
                label: "关闭桌面悬浮窗".to_owned(),
                checked: false,
                danger: false,
            },
        ];
        let dpi = window_dpi(hwnd);
        let Ok(view) = PopupMenuView::new(dpi, theme, entries, RenderPreference::Auto) else {
            return;
        };
        let lh = view.layout.height;
        let handler = AppPopupMenuHandler { view };
        let Some(cmd) = show_popup_menu(hwnd, POPUP_MENU_WIDTH, lh, false, handler) else {
            return;
        };
        match cmd {
            1 => spawn_pill_clean(&self.shared, "浮窗"),
            9 => {
                let main_hwnd = {
                    let mut st = self.shared.borrow_mut();
                    st.settings.floating_pill_locked = !st.settings.floating_pill_locked;
                    st.save_settings();
                    st.main_hwnd
                };
                if let Some(mh) = main_hwnd {
                    invalidate(mh);
                }
            }
            10 => {
                let (main_hwnd, ph) = {
                    let mut st = self.shared.borrow_mut();
                    st.settings.floating_pill_enabled = false;
                    st.save_settings();
                    (st.main_hwnd, st.pill_hwnd)
                };
                if let Some(p) = ph {
                    set_pill_visible(p, false);
                }
                if let Some(mh) = main_hwnd {
                    invalidate(mh);
                }
            }
            _ => {}
        }
    }

    fn is_pill_locked(&self) -> bool {
        self.shared.borrow().settings.floating_pill_locked
    }

    fn pill_snap_edge(&self) -> bool {
        self.role == PillRole::Floating && self.shared.borrow().settings.floating_pill_snap_edge
    }
}

type TabData = Vec<velt_core::StartupItem>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadIssue {
    Denied,
    Temporary,
}
impl ReadIssue {
    fn from_error(error: &CoreError) -> Self {
        if matches!(error, CoreError::AccessDenied | CoreError::Win32(5)) {
            Self::Denied
        } else {
            Self::Temporary
        }
    }
}

#[derive(Default)]
struct ReadRetry {
    failures: u8,
    skip: u8,
    blocked: bool,
}
impl ReadRetry {
    fn can_start(&mut self) -> bool {
        if self.blocked {
            return false;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        true
    }
    fn observed(&mut self, issue: Option<ReadIssue>) -> Option<&'static str> {
        match issue {
            None => {
                *self = Self::default();
                None
            }
            Some(ReadIssue::Denied) => {
                self.blocked = true;
                Some("权限不足，按 F5 重试")
            }
            Some(ReadIssue::Temporary) => {
                self.failures = self.failures.saturating_add(1);
                if self.failures > 3 {
                    self.blocked = true;
                    Some("读取失败，按 F5 重试")
                } else {
                    self.skip = (1 << (self.failures - 1)) - 1;
                    Some("读取异常，将自动重试")
                }
            }
        }
    }
}

struct DetailData {
    pid: u32,
    create_time: i64,
    tab: DrawerTab,
    page: u64,
    exited: bool,
    issue: Option<ReadIssue>,
    detail: Option<velt_core::ProcessDetail>,
    env: Option<velt_core::ProcessEnvInfo>,
    threads: Vec<velt_core::ThreadInfo>,
    modules: Vec<velt_core::ModuleInfo>,
}

struct SettingsWrite {
    path: std::path::PathBuf,
    revision: u64,
    value: Box<VeltSettings>,
}

enum Maintenance {
    Settings(SettingsWrite),
    Snapshot(Arc<velt_core::SystemSnapshot>, Arc<[WatchdogRule]>),
    History(Option<u64>),
    Rules(Arc<[WatchdogRule]>),
    Shutdown,
}

enum MaintenanceResult {
    SettingsSaved(u64, bool),
    HistoryWarning(String),
    RulesSaved(Arc<[WatchdogRule]>, Result<(), CoreError>),
    History(u64, Arc<[HistoryPoint]>),
    Alert(velt_core::RuleAlert, u64),
}

type TabWorker = QueryWorker<(ActiveTab, u64), (u64, Result<TabData, CoreError>)>;
type TrustWorker =
    QueryWorker<(u32, i64, u64, String, String), (u32, i64, u64, Option<TrustReport>)>;
type HandlesWorker = QueryWorker<
    (u32, i64, u64),
    (
        u32,
        i64,
        u64,
        Result<Vec<velt_core::ProcessHandleItem>, CoreError>,
    ),
>;
type IconReadyQueue = Arc<Mutex<Vec<(String, Option<IconPixels>)>>>;

// Test-only boundary for exercising the window callbacks without dispatching
// external work, reading the clipboard, or opening a real application session.
#[cfg(test)]
#[derive(Default)]
struct InputProbe {
    commands: Vec<String>,
    tasks: usize,
    clipboard: Option<String>,
    clipboard_writable: bool,
    clipboard_sequence: u32,
    csv: Option<String>,
}

#[derive(Default)]
struct ActionReceipts {
    sequence: u64,
    in_flight: usize,
    ready: VecDeque<String>,
}
impl ActionReceipts {
    fn start(&mut self) -> Option<u64> {
        // Apply backpressure before starting work, never evict a pending result.
        if self.in_flight + self.ready.len() >= 12 {
            return None;
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.in_flight += 1;
        Some(self.sequence)
    }
    fn finish(&mut self, id: u64, message: String) {
        self.in_flight = self.in_flight.saturating_sub(1);
        if !message.is_empty() {
            self.ready.push_back(format!("#{id} · {message}"));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct CopyTicket {
    request: u64,
    sequence: u32,
}
#[derive(Default)]
struct PendingCopy {
    request: u64,
    ready: Option<(CopyTicket, String)>,
}
impl PendingCopy {
    fn begin(&mut self, sequence: u32) -> CopyTicket {
        self.request = self.request.wrapping_add(1);
        self.ready = None;
        CopyTicket {
            request: self.request,
            sequence,
        }
    }
    fn finish(&mut self, ticket: CopyTicket, value: String) {
        if ticket.request == self.request {
            self.ready = Some((ticket, value))
        }
    }
}

#[derive(Clone, Copy)]
struct WindowPick {
    identity: (u32, i64),
    previous: Option<(u32, i64)>,
    page: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InitStage {
    Pending,
    Posted,
    Done,
}
impl InitStage {
    fn post(&mut self, send: impl FnOnce() -> bool) -> bool {
        if *self != Self::Pending {
            return false;
        }
        if send() {
            *self = Self::Posted;
            false
        } else {
            true
        }
    }
    fn run_once(&mut self) -> bool {
        std::mem::replace(self, Self::Done) != Self::Done
    }
}

fn replace_binding(
    previous: Option<velt_core::HotkeyConfig>,
    requested: Option<velt_core::HotkeyConfig>,
    release: impl FnOnce() -> Result<(), &'static str>,
    mut set: impl FnMut(Option<velt_core::HotkeyConfig>) -> Result<(), &'static str>,
) -> (Option<velt_core::HotkeyConfig>, Option<&'static str>) {
    if previous == requested {
        return (previous, None);
    }
    if previous.is_some()
        && let Err(reason) = release()
    {
        return (previous, Some(reason));
    }
    if requested.is_none() {
        return (None, None);
    }
    match set(requested) {
        Ok(()) => (requested, None),
        Err(error) => match previous {
            Some(old) if set(Some(old)).is_ok() => (previous, Some(error)),
            Some(_) => (None, Some("新快捷键冲突，且原快捷键恢复失败，当前未注册")),
            None => (None, Some(error)),
        },
    }
}

struct VeltApp {
    #[cfg(test)]
    input_probe: Option<InputProbe>,
    state: AppState,
    shared: SharedSnapshot,
    tab_worker: Option<TabWorker>,
    detail_worker: Option<QueryWorker<(u32, i64, DrawerTab, u64), DetailData>>,
    handles_worker: Option<HandlesWorker>,
    trust_worker: Option<TrustWorker>,
    copy_path_worker: Option<QueryWorker<(CopyTicket, u32), (CopyTicket, String)>>,
    detail_request: Option<(u32, i64, DrawerTab, u64)>,
    detail_in_flight: bool,
    detail_retry: ReadRetry,
    handles_in_flight: Option<(u32, i64, u64)>,
    handles_retry: ReadRetry,
    maintenance: Option<Arc<MaintenanceQueue>>,
    unsaved_rules: Option<Arc<[WatchdogRule]>>,
    maintenance_thread: Option<std::thread::JoinHandle<()>>,
    maintenance_ready: mpsc::Receiver<MaintenanceResult>,
    maintenance_output: Option<mpsc::Sender<MaintenanceResult>>,
    rules: Arc<[WatchdogRule]>,
    wait_worker: Option<QueryWorker<velt_core::ProcessKey, Result<WaitChainReport, String>>>,
    pending_toast: Arc<Mutex<ActionReceipts>>,
    pending_clipboard: Arc<Mutex<PendingCopy>>,
    pending_clean: PendingCleanQueue,
    clean_in_flight: Arc<AtomicBool>,
    launched_command: Arc<Mutex<Option<String>>>,
    pending_services: Arc<Mutex<Option<()>>>,
    icon_tx: Option<mpsc::Sender<String>>,
    icon_ready: IconReadyQueue,
    icon_queued: HashSet<String>,
    pill_shared: Rc<RefCell<PillShared>>,
    fullscreen_throttled: bool,
    collector: Option<CollectorLoop>,
    ai_monitor: Option<AiMonitor>,
    ai_shared: AiShared,
    ai_source: SharedSnapshot,
    ai_config: AiConfig,
    ai_audit_path: Option<std::path::PathBuf>,
    ai_confirm: Option<(String, std::time::Instant)>,
    ui: Option<VeltUi>,
    hwnd: Option<HWND>,
    dpi: u32,
    animating: bool,
    caret_timer_on: bool,
    deferred_start: InitStage,
    start_minimized: bool,
    pressed_action: Option<(UiAction, Option<(u32, i64)>)>,
    window_spy_active: bool,
    pending_window_pick: Option<WindowPick>,
    registered_hotkeys: [Option<velt_core::HotkeyConfig>; 4],
    takeover_pid: Option<u32>,
    data_dir: Option<std::path::PathBuf>,
    initial_tab: Option<u8>,
    instance_guard: Option<SingleInstanceGuard>,
}

// Existing history formats require a measured CPU value. An incomplete
// interval cannot consume the minute slot: retry at the next valid observation.
fn history_cpu_due(
    summary: &velt_core::SystemSummary,
    last: &mut Option<std::time::Instant>,
    now: std::time::Instant,
) -> Option<f32> {
    let cpu = summary.cpu_rate()?;
    history_sample_due(last, now).then_some(cpu)
}

fn history_sample_due(last: &mut Option<std::time::Instant>, now: std::time::Instant) -> bool {
    if last.is_some_and(|t| now.duration_since(t).as_secs() < velt_core::HISTORY_SAMPLE_SECS) {
        return false;
    }
    *last = Some(now);
    true
}

// Called after the native window has been destroyed. Preserve the process lock
// until the very last write completes; a timeout is not permission to race a
// second writer or leave the user with partially persisted state.
fn drain_after_close(
    job: impl FnOnce() -> Vec<String> + Send + 'static,
    deadline: std::time::Duration,
    on_slow: impl FnOnce(),
) -> Vec<String> {
    let slot = Arc::new(Mutex::new(Some(job)));
    let worker = slot.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = std::thread::Builder::new()
        .name("velt-finish".into())
        .spawn(move || {
            let job = worker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap();
            let result = job();
            let _ = tx.send(());
            result
        });
    match handle {
        Ok(handle) => {
            if matches!(
                rx.recv_timeout(deadline),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                on_slow();
            }
            handle
                .join()
                .unwrap_or_else(|_| vec!["保存工作线程异常终止".into()])
        }
        Err(_) => {
            // Resource exhaustion must not drop the final settings/watch edit.
            let job = slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap();
            job()
        }
    }
}

impl Drop for VeltApp {
    fn drop(&mut self) {
        let mut collector = self.collector.take();
        if let Some(worker) = &collector {
            worker.request_stop();
        }
        if let Some(tx) = self.maintenance.take() {
            tx.send(Maintenance::Shutdown);
        }
        let pending = self.pill_shared.borrow_mut().pending_settings();
        let thread = self.maintenance_thread.take();
        let mut rules = self.unsaved_rules.take();
        if collector.is_none() && pending.is_none() && thread.is_none() && rules.is_none() {
            return;
        }
        let ready = std::mem::replace(&mut self.maintenance_ready, mpsc::channel().1);
        let errors = drain_after_close(
            move || {
                let mut errors = Vec::new();
                if let Some(handle) = thread
                    && handle.join().is_err()
                {
                    errors.push("维护工作线程异常终止".into());
                }
                let mut settings = pending;
                while let Ok(result) = ready.try_recv() {
                    match result {
                        MaintenanceResult::SettingsSaved(revision, true)
                            if settings
                                .as_ref()
                                .is_some_and(|pending| revision == pending.revision) =>
                        {
                            settings = None
                        }
                        MaintenanceResult::RulesSaved(saved, result) => {
                            acknowledge_rules(&mut rules, &saved, &result)
                        }
                        _ => {}
                    }
                }
                if let Err(error) = flush_rules(&mut rules, save_rules) {
                    errors.push(format!("监控规则：{error}"));
                }
                if let Some(write) = settings
                    && let Err(error) = velt_core::save_settings_to(&write.path, &write.value)
                {
                    errors.push(format!("设置：{error}"));
                }
                if let Some(worker) = collector.as_mut()
                    && !worker.stop_with_timeout(std::time::Duration::from_millis(250))
                {
                    eprintln!(
                        "Velvet Light: a native sampler did not stop within its shutdown budget"
                    );
                }
                errors
            },
            std::time::Duration::from_secs(2),
            || eprintln!("Velvet Light: waiting for pending data after window close"),
        );
        if !errors.is_empty() {
            let message = errors.join("\n");
            eprintln!("Velvet Light: {message}");
            if self.instance_guard.is_some() {
                show_message_box("Velvet Light · 部分数据未保存", &message, true);
            }
        }
    }
}

impl VeltApp {
    fn prepare_instance(
        &mut self,
        takeover: impl FnOnce(u32) -> Option<SingleInstanceGuard>,
    ) -> bool {
        if self.instance_guard.is_none() {
            self.instance_guard = self.takeover_pid.take().and_then(takeover);
        }
        if self.instance_guard.is_none() {
            return false;
        }
        if let Some(dir) = &self.data_dir {
            let outcome = velt_core::load_settings_checked_from(&dir.join("settings.json"));
            self.pill_shared.borrow_mut().apply_loaded_settings(outcome);
        }
        true
    }

    fn start_workers(&mut self, raw_hwnd: isize) {
        if self.instance_guard.is_none() {
            return;
        }
        self.tab_worker = QueryWorker::start(
            |(_, page)| (page, list_startup_items()),
            move || post_snapshot_ready(raw_hwnd),
        )
        .ok();
        self.detail_worker = QueryWorker::start(
            |(pid, create_time, tab, page)| {
                let expected_create_time = (create_time > 0).then_some(create_time);
                let detail_res = inspect_process_for_instance(pid, expected_create_time);
                let mut exited = matches!(detail_res, Err(CoreError::NotFound));
                let issue = detail_res.as_ref().err().map(ReadIssue::from_error);
                let detail = detail_res.ok();
                let mut result = DetailData {
                    pid,
                    create_time,
                    tab,
                    page,
                    exited,
                    issue,
                    detail,
                    env: None,
                    threads: Vec::new(),
                    modules: Vec::new(),
                };
                if !exited {
                    match tab {
                        DrawerTab::Overview => {}
                        DrawerTab::Modules => {
                            match inspect_process_modules_for_instance(pid, expected_create_time) {
                                Ok(modules) => result.modules = modules,
                                Err(CoreError::NotFound) => exited = true,
                                Err(error) => result.issue = Some(ReadIssue::from_error(&error)),
                            }
                        }
                        DrawerTab::ThreadsHandles => {
                            match inspect_process_threads_for_instance(pid, expected_create_time) {
                                Ok(threads) => result.threads = threads,
                                Err(CoreError::NotFound) => exited = true,
                                Err(error) => result.issue = Some(ReadIssue::from_error(&error)),
                            }
                        }
                    }
                    result.exited = exited;
                }
                result
            },
            move || post_snapshot_ready(raw_hwnd),
        )
        .ok();
        self.handles_worker = QueryWorker::start(
            |(pid, create_time, page)| {
                let expected_create_time = (create_time > 0).then_some(create_time);
                let res = list_listening_ports(&[]).and_then(|ports| {
                    inspect_process_handles_for_instance(pid, expected_create_time, &ports)
                });
                (pid, create_time, page, res)
            },
            move || post_snapshot_ready(raw_hwnd),
        )
        .ok();
        self.trust_worker = QueryWorker::start(
            |(pid, created, page, path, name): (u32, i64, u64, String, String)| {
                let expected_create_time = (created > 0).then_some(created);
                let trust = match inspect_process_for_instance(pid, expected_create_time) {
                    Ok(detail) => {
                        let resolved = if path.is_empty() {
                            detail.exe_path
                        } else {
                            path
                        };
                        Some(verify_process_trust(&resolved, &name))
                    }
                    Err(CoreError::NotFound) => None,
                    Err(_) => {
                        let resolved = resolve_process_path(pid, path);
                        Some(verify_process_trust(&resolved, &name))
                    }
                };
                (pid, created, page, trust)
            },
            move || post_snapshot_ready(raw_hwnd),
        )
        .ok();
        self.wait_worker = QueryWorker::start(
            |key| analyze_process_wait_chain(key).map_err(|e| e.to_string()),
            move || post_snapshot_ready(raw_hwnd),
        )
        .ok();
        self.copy_path_worker = QueryWorker::start(
            |(ticket, pid)| (ticket, resolve_process_path(pid, String::new())),
            move || post_snapshot_ready(raw_hwnd),
        )
        .ok();
        let tx = Arc::new(MaintenanceQueue::default());
        let rx = tx.clone();
        let Some(output) = self.maintenance_output.take() else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("velt-maintenance".into())
            .spawn(Box::new(move || {
                let mut history = HistoryStore::load();
                if let Some(issue) = history.load_issue() {
                    let _ = output.send(MaintenanceResult::HistoryWarning(format!(
                        "{issue}，已保留原件；本次仅在内存中采样"
                    )));
                    post_snapshot_ready(raw_hwnd);
                }
                let mut history_save_failed = false;
                let mut published_history: Option<Arc<[HistoryPoint]>> = None;
                let mut evaluator = RuleEvaluator::new();
                let mut rule_alerts = Vec::with_capacity(64);
                let mut last_history_sample = None;
                let mut history_page = None;
                loop {
                    match rx.recv() {
                        Maintenance::Shutdown => {
                            if history.load_issue().is_none()
                                && let Err(error) = history.save()
                            {
                                eprintln!("Could not save history: {error}");
                            }
                            break;
                        }
                        Maintenance::Settings(write) => {
                            let ok = velt_core::save_settings_to(&write.path, &write.value).is_ok();
                            let _ =
                                output.send(MaintenanceResult::SettingsSaved(write.revision, ok));
                            post_snapshot_ready(raw_hwnd);
                        }
                        Maintenance::Rules(rules) => {
                            evaluator.update_rules(&rules);
                            let result = save_rules(&rules);
                            let _ = output.send(MaintenanceResult::RulesSaved(rules, result));
                            post_snapshot_ready(raw_hwnd);
                        }
                        Maintenance::History(Some(page)) => {
                            history_page = Some(page);
                            let published = published_history.get_or_insert_with(|| {
                                history.entries().iter().cloned().collect::<Vec<_>>().into()
                            });
                            let _ = output
                                .send(MaintenanceResult::History(page, Arc::clone(published)));
                            post_snapshot_ready(raw_hwnd);
                        }
                        Maintenance::History(None) => {
                            history_page = None;
                            published_history = None;
                        }
                        Maintenance::Snapshot(snap, rules) => {
                            // A warmup frame cannot trigger alerts or spend the minute slot.
                            if snap.summary.telemetry_pending {
                                continue;
                            }
                            evaluator.evaluate_into(&rules, &snap.processes, &mut rule_alerts);
                            for alert in rule_alerts.drain(..) {
                                let _ =
                                    output.send(MaintenanceResult::Alert(alert, snap.timestamp_ms));
                                post_snapshot_ready(raw_hwnd);
                            }
                            let now = now_unix_secs();
                            let s = &snap.summary;
                            let Some(cpu_percent) = history_cpu_due(
                                s,
                                &mut last_history_sample,
                                std::time::Instant::now(),
                            ) else {
                                continue;
                            };
                            history.push(HistoryPoint {
                                timestamp_secs: now,
                                cpu_percent,
                                memory_percent: if s.memory_total_bytes == 0 {
                                    0.0
                                } else {
                                    (s.memory_used_bytes as f64 / s.memory_total_bytes as f64
                                        * 100.0) as f32
                                },
                                disk_kbps: (s.disk_total_bytes_per_sec / 1024).min(u32::MAX as u64)
                                    as u32,
                                net_kbps: s.history_network_kbps(),
                                top_processes: top5_from_processes(&snap.processes),
                            });
                            if history.load_issue().is_none() {
                                let result = history.save();
                                if !history_save_failed && let Err(err) = &result {
                                    let _ = output.send(MaintenanceResult::HistoryWarning(
                                        format!("历史保存失败，将重试：{err}"),
                                    ));
                                    post_snapshot_ready(raw_hwnd);
                                }
                                history_save_failed = result.is_err();
                            }
                            if let Some(page) = history_page {
                                let published: Arc<[HistoryPoint]> =
                                    history.entries().iter().cloned().collect::<Vec<_>>().into();
                                let _ = output
                                    .send(MaintenanceResult::History(page, Arc::clone(&published)));
                                published_history = Some(published);
                                post_snapshot_ready(raw_hwnd);
                            } else {
                                published_history = None;
                            }
                        }
                    }
                }
            }) as Box<dyn FnOnce() + Send>);
        if let Ok(handle) = spawned {
            self.maintenance = Some(tx);
            self.maintenance_thread = Some(handle);
        }
        self.pill_shared.borrow_mut().maintenance = self.maintenance.clone();
        if (self.tab_worker.is_none()
            || self.detail_worker.is_none()
            || self.trust_worker.is_none()
            || self.copy_path_worker.is_none()
            || self.maintenance.is_none())
            && let Some(ui) = &mut self.ui
        {
            ui.show_toast("无法启动后台工作线程");
        }
    }

    fn new(
        takeover_pid: Option<u32>,
        initial_tab: Option<u8>,
        instance_guard: Option<SingleInstanceGuard>,
    ) -> Self {
        Self::new_with_data_dir(
            takeover_pid,
            initial_tab,
            instance_guard,
            velt_core::app_data_dir().as_deref(),
        )
    }

    fn new_with_data_dir(
        takeover_pid: Option<u32>,
        initial_tab: Option<u8>,
        instance_guard: Option<SingleInstanceGuard>,
        data_dir: Option<&std::path::Path>,
    ) -> Self {
        Self::new_with_environment(takeover_pid, initial_tab, instance_guard, data_dir)
    }

    fn new_with_environment(
        takeover_pid: Option<u32>,
        initial_tab: Option<u8>,
        instance_guard: Option<SingleInstanceGuard>,
        data_dir: Option<&std::path::Path>,
    ) -> Self {
        let (maintenance_output, maintenance_ready) = mpsc::channel();
        let ai_config = data_dir
            .map(|dir| dir.join("ai.json"))
            .or_else(velt_ai::config_path)
            .as_deref()
            .map(load_config)
            .unwrap_or_default();
        let ai_audit_path = data_dir.map(|dir| dir.join("ai_actions.log")).or_else(|| {
            velt_ai::config_path()
                .and_then(|path| path.parent().map(|dir| dir.join("ai_actions.log")))
        });
        let pending_clean = Arc::new(Mutex::new(Vec::new()));
        let clean_in_flight = Arc::new(AtomicBool::new(false));
        Self {
            #[cfg(test)]
            input_probe: None,
            state: AppState::new(),
            shared: SharedSnapshot::new(),
            tab_worker: None,
            detail_worker: None,
            handles_worker: None,
            trust_worker: None,
            copy_path_worker: None,
            detail_request: None,
            detail_in_flight: false,
            detail_retry: ReadRetry::default(),
            handles_in_flight: None,
            handles_retry: ReadRetry::default(),
            maintenance: None,
            unsaved_rules: None,
            maintenance_ready,
            maintenance_thread: None,
            maintenance_output: Some(maintenance_output),
            rules: Arc::from([]),
            wait_worker: None,
            pending_toast: Arc::default(),
            pending_clipboard: Arc::default(),
            pending_clean: pending_clean.clone(),
            clean_in_flight: clean_in_flight.clone(),
            launched_command: Arc::new(Mutex::new(None)),
            pending_services: Arc::new(Mutex::new(None)),
            icon_tx: None,
            icon_ready: Arc::new(Mutex::new(Vec::new())),
            icon_queued: HashSet::new(),
            pill_shared: Rc::new(RefCell::new({
                let outcome = data_dir
                    .map(|dir| velt_core::load_settings_checked_from(&dir.join("settings.json")))
                    .unwrap_or_else(|| {
                        velt_core::SettingsLoadOutcome::Missing(VeltSettings::default())
                    });
                let settings_load_failed = outcome.is_error();
                let settings = outcome.into_settings();
                PillShared {
                    maintenance: None,
                    data_dir: data_dir.map(std::path::Path::to_owned),
                    settings_load_failed,
                    settings_dirty: false,
                    settings_save_failed: false,
                    settings_unwritten: false,
                    settings_revision: 0,
                    settings,
                    theme: Theme::light(),
                    cpu_pct: None,
                    mem_pct: 0.0,
                    mem_used_bytes: 0,
                    rx_bps: None,
                    tx_bps: None,
                    gpu_pct: None,
                    npu_pct: None,
                    disk_pct: None,
                    temp_celsius: None,
                    cpu_spark: [0.0; 16],
                    pill_hwnd: None,
                    main_hwnd: None,
                    pending_clean,
                    clean_in_flight,
                }
            })),
            fullscreen_throttled: false,
            collector: None,
            ai_monitor: None,
            ai_shared: AiShared::new(),
            ai_source: SharedSnapshot::new(),
            ai_config,
            ai_audit_path,
            ai_confirm: None,
            ui: None,
            hwnd: None,
            dpi: 96,
            animating: false,
            caret_timer_on: false,
            deferred_start: InitStage::Pending,
            start_minimized: false,
            pressed_action: None,
            window_spy_active: false,
            pending_window_pick: None,
            registered_hotkeys: [None; 4],
            takeover_pid,
            data_dir: data_dir.map(std::path::Path::to_owned),
            initial_tab,
            instance_guard,
        }
    }

    fn request_elevated_takeover(&self, hwnd: Option<HWND>) -> bool {
        let old_pid = std::process::id();
        let bounds = hwnd.and_then(get_window_bounds);
        let hidden = hwnd.is_some_and(|h| {
            // SAFETY: h is the live main window handle.
            unsafe { !windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(h).as_bool() }
        });
        let tab = self
            .ui
            .as_ref()
            .map(|u| u.active_tab.nav_index() as u8)
            .unwrap_or(0);
        let args = format_takeover_args(old_pid, bounds, tab, hidden);
        relaunch_elevated_with_args(&args)
    }

    fn ensure_pill_created(&mut self) -> Option<HWND> {
        if let Some(ph) = self.pill_shared.borrow().pill_hwnd {
            return Some(ph);
        }
        let (pos, opacity, theme, cfg, has_gpu, has_disk) = {
            let st = self.pill_shared.borrow();
            (
                st.settings.floating_pill_pos,
                st.settings.floating_pill_opacity,
                st.theme,
                pill_cfg_from_settings(&st.settings),
                st.gpu_pct.is_some(),
                st.disk_pct.is_some(),
            )
        };
        let scale = (self.dpi.max(96) as f32) / 96.0;
        let (lw, lh) = pill_dimensions(&cfg, has_gpu, has_disk);
        let w = (lw * scale).round() as i32;
        let h = (lh * scale).round() as i32;
        let radius_px = pill_radius_px(&cfg, h, scale);
        let view = FloatingPillView::new(self.dpi, theme).ok()?;
        let handler = AppPillHandler {
            shared: self.pill_shared.clone(),
            view: Some(view),
            last_dims: (w, h, radius_px),
            role: PillRole::Floating,
        };
        let ph = create_pill_window(w, h, pos, opacity, handler).ok()?;
        self.pill_shared.borrow_mut().pill_hwnd = Some(ph);
        sync_floating_pill_layout(&self.pill_shared);
        Some(ph)
    }

    fn set_floating_pill_enabled(&mut self, enabled: bool) {
        {
            let mut st = self.pill_shared.borrow_mut();
            st.settings.floating_pill_enabled = enabled;
            st.save_settings();
        }
        if let Some(ui) = &mut self.ui {
            ui.floating_pill_enabled = enabled;
            ui.show_toast(if enabled {
                "已开启桌面悬浮窗"
            } else {
                "已关闭桌面悬浮窗"
            });
        }
        if enabled {
            let _ = self.ensure_pill_created();
        }
        sync_floating_pill_layout(&self.pill_shared);
        if let Some(hwnd) = self.hwnd {
            invalidate(hwnd);
        }
    }

    fn run_task(&mut self, task: impl FnOnce() -> String + Send + 'static) {
        #[cfg(test)]
        if let Some(probe) = &mut self.input_probe {
            probe.tasks += 1;
            return;
        }
        self.run_boxed_task(Box::new(task));
    }

    // Share the completion adapter instead of specializing it for every action.
    #[inline(never)]
    fn run_boxed_task(&mut self, task: Box<dyn FnOnce() -> String + Send>) {
        let id = self
            .pending_toast
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .start();
        let Some(id) = id else {
            if let Some(ui) = &mut self.ui {
                ui.show_toast("待处理的任务已满，未执行本次操作，请稍后再试");
            }
            return;
        };
        let slot = self.pending_toast.clone();
        let hwnd = self.hwnd.map_or(0, |h| h.0 as isize);
        if let Err(err) = std::thread::Builder::new()
            .name("velt-action".into())
            .spawn(Box::new(move || {
                let msg = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task))
                    .unwrap_or_else(|_| "后台任务中断，操作结果未确认".to_owned());
                slot.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .finish(id, msg);
                if hwnd != 0 {
                    post_snapshot_ready(hwnd);
                }
            }) as Box<dyn FnOnce() + Send>)
        {
            self.pending_toast
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .finish(id, format!("无法启动任务：{err}"));
            if hwnd != 0 {
                post_snapshot_ready(hwnd);
            }
        }
    }

    fn run_flush_dns(&mut self) {
        self.run_task(|| match flush_dns_cache() {
            Ok(()) => "已刷新系统 DNS 解析缓存".to_owned(),
            Err(CoreError::AccessDenied) | Err(CoreError::Win32(5)) => {
                "刷新 DNS 缓存需要管理员权限".to_owned()
            }
            Err(e) => actions::fmt_err("刷新 DNS 缓存失败", &e),
        });
    }

    fn record_memory_clean(&mut self, trigger: &'static str, report: &MemoryCleanReport) {
        if let Some(ui) = &mut self.ui {
            ui.last_mem_clean_summary = Some(report.message.clone());
            ui.mem_last_freed_bytes = Some(report.freed_bytes);
            ui.mem_session_freed_bytes = ui
                .mem_session_freed_bytes
                .saturating_add(report.freed_bytes);
            refresh_memory_overview(ui, &self.state);
            if !report.elevated_needed {
                ui.mem_clean_logs.insert(
                    0,
                    MemoryCleanLogEntry {
                        timestamp_unix: now_unix_secs(),
                        trigger,
                        before_pct: report.before_pct,
                        after_pct: report.after_pct,
                        freed_bytes: report.freed_bytes,
                    },
                );
                if ui.mem_clean_logs.len() > MAX_CLEAN_LOG_ENTRIES {
                    ui.mem_clean_logs.truncate(MAX_CLEAN_LOG_ENTRIES);
                }
                let _ = save_clean_history(&ui.mem_clean_logs);
            }
        }
    }

    #[inline(never)]
    fn configure_global_hotkey(
        &mut self,
        hwnd: HWND,
        slot: u8,
        hotkey: Option<velt_core::HotkeyConfig>,
        save: bool,
    ) {
        let id = match slot {
            0 => velt_win32::HOTKEY_ID_TOGGLE_WINDOW,
            1 => velt_win32::HOTKEY_ID_TOGGLE_PILL,
            2 => velt_win32::HOTKEY_ID_MEMORY_CLEAN,
            3 => velt_win32::HOTKEY_ID_HUNTER,
            _ => return,
        };
        let registered = &mut self.registered_hotkeys[slot as usize];
        let (actual, error) = replace_binding(
            *registered,
            hotkey,
            || velt_win32::release_registered_hotkey(hwnd, id),
            |key| velt_win32::register_free_hotkey(hwnd, id, key),
        );
        *registered = actual;
        let mut shared = self.pill_shared.borrow_mut();
        let field = match slot {
            0 => &mut shared.settings.toggle_window_hotkey,
            1 => &mut shared.settings.toggle_pill_hotkey,
            2 => &mut shared.settings.memory_clean_hotkey,
            _ => &mut shared.settings.hunter_hotkey,
        };
        *field = actual;
        if save {
            shared.save_settings();
        }
        if let Some(ui) = &mut self.ui {
            match slot {
                0 => ui.toggle_window_hotkey = actual,
                1 => ui.toggle_pill_hotkey = actual,
                2 => ui.memory_clean_hotkey = actual,
                _ => ui.hunter_hotkey = actual,
            }
            ui.hotkey_recording = false;
            ui.hotkey_recording_slot = None;
            ui.hotkey_error = error;
            if let Some(message) = error {
                ui.queue_alert(message.into());
            }
        }
    }

    fn configure_memory_hotkey(
        &mut self,
        hwnd: HWND,
        hotkey: Option<velt_core::HotkeyConfig>,
        save: bool,
    ) {
        self.configure_global_hotkey(hwnd, 2, hotkey, save);
    }

    fn run_memory_clean_targets_with_trigger(
        &mut self,
        mode: MemoryCleanMode,
        targets: MemoryCleanTargets,
        trigger: &'static str,
    ) {
        let Some(guard) = CleanInFlightGuard::try_acquire(&self.clean_in_flight) else {
            if trigger == "手动"
                && let Some(ui) = &mut self.ui
            {
                ui.show_toast("内存清理正在进行中，请稍候");
            }
            return;
        };
        let queue = self.pending_clean.clone();
        self.run_task(move || {
            let _guard = guard;
            let mut report = clean_system_memory_with_targets(mode, targets);
            if trigger == "快捷键" {
                report.message.clear();
                report.message.push_str("已释放 ");
                velt_core::write_freed_bytes(&mut report.message, report.freed_bytes);
                if report.elevated_needed {
                    report.message.push_str("；部分项目需要管理员权限");
                }
            }
            let message = report.message.clone();
            if let Ok(mut queue) = queue.lock() {
                queue.push((trigger, report));
            }
            message
        });
    }

    fn run_memory_clean_with_trigger(&mut self, mode: MemoryCleanMode, trigger: &'static str) {
        self.run_memory_clean_targets_with_trigger(
            mode,
            MemoryCleanTargets::from_mode(mode),
            trigger,
        );
    }

    fn run_memory_clean(&mut self, mode: MemoryCleanMode) {
        self.run_memory_clean_with_trigger(mode, "手动");
    }

    fn run_memory_clean_targets(&mut self, targets: MemoryCleanTargets) {
        self.run_memory_clean_targets_with_trigger(MemoryCleanMode::Gentle, targets, "手动");
    }

    fn sync_caret_timer(&mut self, hwnd: HWND, reset: bool) {
        let focused = if let Some(ui) = &mut self.ui {
            if reset {
                ui.reset_caret();
            }
            ui.has_text_focus()
        } else {
            false
        };
        if focused {
            if reset || !self.caret_timer_on {
                self.caret_timer_on = true;
                set_caret_timer(hwnd, true);
            }
        } else if self.caret_timer_on {
            self.caret_timer_on = false;
            set_caret_timer(hwnd, false);
        }
    }

    fn ensure_animating(&mut self, hwnd: HWND) {
        // SAFETY: hwnd is the live main window; both calls only inspect its visibility.
        if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
            return;
        }
        if !self.animating {
            self.animating = true;
            set_animation_timer(hwnd, true);
        }
    }

    fn refresh_autostart_settings(&mut self) {
        let normal = is_run_at_startup();
        if let Ok(enabled) = &normal {
            self.pill_shared.borrow_mut().settings.launch_at_startup = *enabled;
        }
        if let Some(ui) = &mut self.ui {
            ui.launch_at_startup = match normal {
                Ok(true) => velt_ui::AutostartState::Enabled,
                Ok(false) => velt_ui::AutostartState::Disabled,
                Err(error) => velt_ui::AutostartState::Unknown(format!("{error}")),
            };
        }
    }

    fn refresh_taskmgr_takeover_state(&mut self) {
        let active = std::env::current_exe()
            .ok()
            .and_then(|exe| velt_core::taskmgr_takeover_active(&exe).ok())
            .unwrap_or(false);
        if let Some(ui) = &mut self.ui {
            ui.taskmgr_takeover = active;
        }
    }

    /// First launch asks Windows for one elevation prompt so a freshly deployed
    /// binary replaces Task Manager without a separate setup step. Cancelling
    /// UAC leaves the registry untouched; the Settings toggle can retry.
    fn maybe_install_taskmgr_takeover(&mut self) {
        self.refresh_taskmgr_takeover_state();
        let active = self.ui.as_ref().is_some_and(|ui| ui.taskmgr_takeover);
        let existing = velt_core::taskmgr_debugger().ok().flatten();
        if active || existing.is_some() || cfg!(debug_assertions) {
            // Remember that the machine already had a decision, so disabling the
            // switch later is not undone by the first-run installer.
            let mut st = self.pill_shared.borrow_mut();
            if !st.settings.taskmgr_takeover_prompted {
                st.settings.taskmgr_takeover_prompted = true;
                st.save_settings();
            }
            return;
        }
        if self.pill_shared.borrow().settings.taskmgr_takeover_prompted {
            return;
        }
        {
            let mut st = self.pill_shared.borrow_mut();
            st.settings.taskmgr_takeover_prompted = true;
            st.save_settings();
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        if velt_core::is_elevated() {
            if velt_core::set_taskmgr_takeover(&exe).is_ok() {
                self.refresh_taskmgr_takeover_state();
            }
        } else if relaunch_elevated_with_args("--enable-taskmgr")
            && let Some(ui) = &mut self.ui
        {
            ui.show_toast("已请求管理员授权：允许后 taskmgr.exe 将由 Velvet Light 接管");
        }
    }

    fn ai_cols_mask(&self) -> u32 {
        self.pill_shared.borrow().settings.proc_extra_cols
            | velt_core::EXTRA_COL_COMMAND_LINE
            | velt_core::EXTRA_COL_GPU_DEDICATED
    }

    fn apply_ai_cols(&self) {
        if let Some(collector) = &self.collector {
            let mask = if self
                .ui
                .as_ref()
                .is_some_and(|ui| ui.active_tab == ActiveTab::Models)
            {
                self.ai_cols_mask()
            } else {
                self.pill_shared.borrow().settings.proc_extra_cols
            };
            collector.set_extra_cols_mask(mask);
            collector.refresh();
        }
    }

    fn start_ai_monitor(&mut self) {
        self.apply_ai_cols();
        if self.ai_monitor.is_some() {
            return;
        }
        let Some(hwnd) = self.hwnd else {
            return;
        };
        let raw = hwnd.0 as isize;
        if let Ok(monitor) = AiMonitor::start(
            self.ai_source.clone(),
            self.ai_config.clone(),
            self.ai_shared.clone(),
            Box::new(move || post_snapshot_ready(raw)),
        ) {
            self.ai_monitor = Some(monitor);
        }
    }

    fn stop_ai_monitor(&mut self) {
        if let Some(mut monitor) = self.ai_monitor.take() {
            monitor.stop();
        }
        self.ai_shared.clear();
        if let Some(ui) = &mut self.ui {
            ui.ai = None;
            ui.ai_armed = None;
        }
        self.ai_confirm = None;
        self.apply_ai_cols();
    }

    fn restart_collector(&mut self, interval_ms: u64) {
        if let Some(collector) = &self.collector {
            collector.set_interval_ms(interval_ms);
            return;
        }
        let Some(hwnd) = self.hwnd else {
            return;
        };
        let raw_hwnd = hwnd.0 as isize;
        let shared = self.shared.clone();
        let include_ports = self
            .ui
            .as_ref()
            .is_some_and(|ui| ui.needs_ports(&self.state));
        if let Ok(loop_handle) = CollectorLoop::start_with_ports(
            shared,
            interval_ms,
            include_ports,
            Box::new(move || post_snapshot_ready(raw_hwnd)),
        ) {
            let net_luid = self.pill_shared.borrow().settings.selected_net_adapter_luid;
            if net_luid.is_some() {
                loop_handle.set_net_adapter(net_luid);
            }
            let cpu_use_utility = self.pill_shared.borrow().settings.cpu_use_utility;
            if cpu_use_utility {
                loop_handle.set_cpu_use_utility(true);
            }
            self.collector = Some(loop_handle);
        }
    }

    fn sync_port_collection(&mut self) {
        let needed = self
            .ui
            .as_ref()
            .is_some_and(|ui| ui.needs_ports(&self.state));
        if let Some(collector) = &mut self.collector {
            collector.set_collect_ports(needed);
        }
        if !needed
            && let Some(snapshot) = self.state.latest.as_mut().and_then(Arc::get_mut)
            && (snapshot.ports.capacity() != 0
                || snapshot.summary.port_status != velt_core::SampleStatus::NotRequested)
        {
            snapshot.ports = Vec::new();
            snapshot.summary.port_status = velt_core::SampleStatus::NotRequested;
            self.state.view_rev = self.state.view_rev.wrapping_add(1);
        }
    }

    fn select_tab(&mut self, tab: ActiveTab) {
        let entering_settings =
            tab == ActiveTab::Settings && self.ui.as_ref().is_some_and(|ui| ui.active_tab != tab);
        if let Some(ui) = &mut self.ui {
            if ui.active_tab != tab {
                ui.trigger_tab_fade();
                self.detail_request = None;
                self.detail_in_flight = false;
                if let Some(worker) = &self.detail_worker {
                    worker.cancel();
                }
                if let Some(worker) = &self.handles_worker {
                    worker.cancel();
                }
                if let Some(worker) = &self.trust_worker {
                    worker.cancel();
                }
                if let Some(worker) = &self.wait_worker {
                    worker.cancel();
                }
            }
            ui.set_active_tab(tab);
            ui.reset_scroll();
        }
        if tab != ActiveTab::Processes {
            self.state.set_ctrl_frozen(false);
        }
        if entering_settings {
            self.refresh_autostart_settings();
            self.refresh_taskmgr_takeover_state();
        }
        if tab == ActiveTab::Models {
            self.start_ai_monitor();
        } else if self.ai_monitor.is_some() {
            self.stop_ai_monitor();
        }
        self.refresh_tab_data();
        self.sync_port_collection();
        self.refresh_selected_detail();
    }

    fn sync_ctrl_freeze(&mut self, hwnd: HWND, ctrl_down: bool) {
        let should_freeze = ctrl_down
            && self
                .ui
                .as_ref()
                .is_some_and(|ui| ui.window_focused && ui.active_tab == ActiveTab::Processes);
        if self.state.set_ctrl_frozen(should_freeze) {
            invalidate(hwnd);
        }
    }

    pub(crate) fn sync_history_subscription(&mut self) {
        let Some(ui) = &mut self.ui else { return };
        let wants_history = ui.active_tab == ActiveTab::Performance
            && ui.active_metric == velt_ui::PerfMetric::History;
        if wants_history {
            if let Some(tx) = &self.maintenance {
                tx.send(Maintenance::History(Some(ui.page_generation)));
            }
        } else {
            ui.clear_history();
            if let Some(tx) = &self.maintenance {
                tx.send(Maintenance::History(None));
            }
        }
    }

    fn refresh_tab_data(&mut self) {
        if let Some(ui) = &mut self.ui {
            match ui.active_tab {
                ActiveTab::Startup => {
                    if let Some(worker) = &self.tab_worker {
                        worker.request((ui.active_tab, ui.page_generation));
                    }
                }
                ActiveTab::Performance | ActiveTab::Settings => {
                    refresh_memory_overview(ui, &self.state);
                }
                _ => {}
            }
        }
        self.sync_history_subscription();
    }

    fn queue_initialization(&mut self, hwnd: HWND) {
        if self.instance_guard.is_some()
            && self
                .deferred_start
                .post(|| post_deferred_init(hwnd.0 as isize))
        {
            // A full message queue must not silently skip initialization.
            self.on_deferred_init(hwnd);
        }
    }

    fn accept_window_pick(&mut self, hwnd: HWND, identity: (u32, i64), retry: bool) {
        let (pid, created) = identity;
        if created > 0 && self.state.is_process_live(identity) && self.state.reveal_process(pid) {
            if let Some(ui) = &mut self.ui {
                ui.drawer_open = true;
                ui.set_active_tab(ActiveTab::Processes);
                ui.scroll_to_pid(&self.state, pid);
                let name = self
                    .state
                    .latest
                    .as_ref()
                    .and_then(|s| {
                        s.processes
                            .iter()
                            .find(|p| (p.pid, p.create_time) == identity)
                    })
                    .map_or("进程", |p| p.name.as_str());
                ui.show_toast(format!("已锁定窗口进程: {name} (PID {pid})"));
            }
            self.refresh_selected_detail();
        } else if let Some(ui) = &mut self.ui {
            if retry && created > 0 && !self.state.paused && !self.state.ctrl_frozen {
                self.pending_window_pick = Some(WindowPick {
                    identity,
                    previous: self.state.selected_process,
                    page: ui.page_generation,
                });
                ui.show_toast("窗口进程尚未确认，等待下一次采样");
            } else {
                ui.show_toast("窗口进程已退出或身份不符，未更改选择");
            }
        }
        self.ensure_animating(hwnd);
    }

    fn retry_window_pick(&mut self, hwnd: HWND) {
        if let Some(pick) = self.pending_window_pick.take()
            && self.state.selected_process == pick.previous
            && self
                .ui
                .as_ref()
                .is_some_and(|ui| ui.page_generation == pick.page && !ui.any_overlay_open())
        {
            self.accept_window_pick(hwnd, pick.identity, false);
        }
    }

    fn refresh_selected_detail(&mut self) {
        let Some(ui) = &mut self.ui else { return };
        let target = self
            .state
            .selected_process
            .filter(|(pid, created)| *created > 0 && self.state.is_process_live((*pid, *created)));
        let Some((pid, create_time)) =
            target.filter(|_| ui.drawer_open && ui.active_tab == ActiveTab::Processes)
        else {
            self.detail_request = None;
            self.detail_in_flight = false;
            self.handles_in_flight = None;
            ui.detail_notice = None;
            ui.handles_notice = None;
            ui.detail_loading = false;
            if let Some(worker) = &self.detail_worker {
                worker.cancel();
            }
            if let Some(worker) = &self.handles_worker {
                worker.cancel();
            }
            if let Some(worker) = &self.trust_worker {
                worker.cancel();
            }
            if ui.drawer_open && ui.active_tab == ActiveTab::Processes {
                ui.selected_detail = None;
                ui.selected_env = None;
                ui.selected_threads.clear();
                ui.selected_handles.clear();
                ui.selected_modules.clear();
                ui.selected_trust = None;
                ui.detail_notice = Some("进程身份待确认或已退出");
            }
            return;
        };
        let key = (pid, create_time, self.state.drawer_tab, ui.page_generation);
        let same = self.detail_request == Some(key);
        let changed_process = self
            .detail_request
            .is_none_or(|old| (old.0, old.1, old.3) != (key.0, key.1, key.3));
        if !same {
            self.detail_request = Some(key);
            self.detail_in_flight = false;
            self.handles_in_flight = None;
            if let Some(worker) = &self.handles_worker {
                worker.cancel();
            }
            self.detail_retry = ReadRetry::default();
            self.handles_retry = ReadRetry::default();
            ui.detail_notice = None;
            ui.handles_notice = None;
            ui.detail_loading = self.detail_worker.is_some();
            ui.selected_detail = None;
            ui.selected_env = None;
            ui.selected_threads.clear();
            ui.selected_handles.clear();
            ui.selected_modules.clear();
        }
        if changed_process {
            ui.selected_trust = None;
            if let Some(worker) = &self.trust_worker
                && let Some(sample) = self.state.latest.as_ref().and_then(|s| {
                    s.processes
                        .iter()
                        .find(|p| (p.pid, p.create_time) == (pid, create_time))
                })
            {
                worker.request((
                    pid,
                    create_time,
                    ui.page_generation,
                    sample.exe_path.to_string(),
                    sample.name.clone(),
                ));
            }
        }
        if !self.detail_in_flight && self.detail_retry.can_start() {
            if let Some(worker) = &self.detail_worker {
                self.detail_in_flight = true;
                worker.request(key);
            } else {
                ui.detail_notice = Some("详情查询服务不可用");
            }
        }
        // A fast detail refresh must never supersede an unfinished handle query.
        let handles_key = (pid, create_time, ui.page_generation);
        if self.state.drawer_tab == DrawerTab::ThreadsHandles
            && self.handles_in_flight != Some(handles_key)
            && self.handles_retry.can_start()
        {
            if let Some(worker) = &self.handles_worker {
                self.handles_in_flight = Some(handles_key);
                ui.handles_notice = Some(if ui.selected_handles.is_empty() {
                    "正在读取句柄…"
                } else {
                    "正在更新，以下是上次结果"
                });
                worker.request(handles_key);
            } else {
                ui.handles_notice = Some("句柄查询服务不可用");
            }
        }
    }

    fn is_pid_visible(&self, pid: u32) -> bool {
        self.state.selected_process.is_some_and(|identity| {
            identity.0 == pid
                && self.state.is_process_live(identity)
                && self
                    .state
                    .visible_process_items()
                    .iter()
                    .any(|item| item.focus_key(self.state.mode) == Some(identity))
        })
    }

    fn clear_selection_if_hidden(&mut self) {
        let Some(pid) = self.state.selected_pid() else {
            return;
        };
        if !self.is_pid_visible(pid) {
            self.state.selected_process = None;
            self.detail_request = None;
            self.detail_in_flight = false;
            if let Some(ui) = &mut self.ui {
                ui.detail_loading = false;
                ui.selected_detail = None;
                ui.selected_env = None;
                ui.selected_threads.clear();
                ui.selected_handles.clear();
                ui.selected_modules.clear();
                ui.selected_trust = None;
            }
        }
    }

    fn process_exe_path(&self, pid: u32) -> String {
        if let Some(detail) = self
            .ui
            .as_ref()
            .and_then(|u| u.selected_detail.as_ref())
            .filter(|d| d.pid == pid && !d.exe_path.is_empty())
        {
            return detail.exe_path.clone();
        }
        self.state
            .latest
            .as_ref()
            .and_then(|s| s.processes.iter().find(|p| p.pid == pid))
            .map(|p| p.exe_path.to_string())
            .filter(|p| !p.is_empty())
            .unwrap_or_default()
    }

    fn terminate_pid_with_toast(&mut self, pid: u32, created: i64) {
        self.run_task(
            move || match terminate_process_for_instance(pid, Some(created)) {
                Ok(()) => actions::fmt_u64("已结束进程 PID ", pid as u64, ""),
                Err(e) => actions::fmt_err("结束失败", &e),
            },
        );
    }

    fn toggle_suspend_pid(&mut self, pid: u32, created: i64) {
        let Some(suspended) = self
            .state
            .latest
            .as_ref()
            .and_then(|s| {
                s.processes
                    .iter()
                    .find(|p| p.pid == pid && p.create_time == created)
            })
            .map(|p| p.is_suspended)
        else {
            return;
        };
        self.run_task(move || {
            let res = if suspended {
                resume_process_for_instance(pid, Some(created))
            } else {
                suspend_process_for_instance(pid, Some(created))
            };

            match res {
                Ok(()) => actions::fmt_u64(
                    if suspended {
                        "已恢复 PID "
                    } else {
                        "已挂起 PID "
                    },
                    pid as u64,
                    "",
                ),
                Err(e) => actions::fmt_err("操作失败", &e),
            }
        });
    }

    fn resolve_target_instances(&self, target: &str) -> Vec<(u32, i64)> {
        let pid = target.trim().parse::<u32>().ok();
        let q = target.trim().to_ascii_lowercase();
        self.state
            .latest
            .as_ref()
            .map(|s| {
                s.processes
                    .iter()
                    .filter(|p| {
                        p.pid > 4
                            && pid.map_or_else(
                                || p.name.to_ascii_lowercase().contains(&q),
                                |pid| p.pid == pid,
                            )
                    })
                    .map(|p| (p.pid, p.create_time))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn sync_theme(&mut self, hwnd: HWND) {
        let (theme, pill_hwnd) = {
            let mut st = self.pill_shared.borrow_mut();
            let theme = Theme::light();
            st.theme = theme;
            (theme, st.pill_hwnd)
        };
        if let Some(ph) = pill_hwnd {
            invalidate(ph);
        }
        if let Some(ui) = &mut self.ui {
            ui.theme = theme;
        }
        if !hwnd.0.is_null() {
            invalidate(hwnd);
        }
    }

    fn fill_palette_suggestion(&mut self, index: usize) {
        let Some(ui) = &mut self.ui else { return };
        if !ui.palette_open || ui.close_modal_open {
            return;
        }
        let suggestions = ui.palette_suggestions(&self.state);
        if let Some((_, _, text)) = suggestions.get(index) {
            ui.palette_input.clone_from(text);
            ui.text_selected_all = false;
            ui.palette_selected = 0;
            ui.reset_caret();
        }
    }

    fn execute_palette_command(&mut self, raw: &str) {
        let cmd = parse_palette_command(raw);
        if matches!(cmd, PaletteCommand::Elevate)
            && let Some(ui) = &mut self.ui
            && ui.is_elevated
        {
            ui.show_toast("当前已是管理员，无需重启");
            return;
        }
        #[cfg(test)]
        if let Some(probe) = &mut self.input_probe {
            probe.commands.push(raw.to_owned());
            if !matches!(cmd, PaletteCommand::KillPort(_)) {
                return;
            }
        }
        match cmd {
            PaletteCommand::Empty => {}
            PaletteCommand::KillPort(port) => {
                let _ = port;
            }
            PaletteCommand::FindLock(path) => {
                let _ = path;
            }
            PaletteCommand::ServiceControl { op, name } => {
                if let Some(ui) = &mut self.ui {
                    ui.show_toast(actions::concat_str("正在执行服务 ", &name, "..."));
                }
                let svc_slot = self.pending_services.clone();
                self.run_task(move || {
                    let res = match op {
                        ServiceOp::Start => start_service(&name),
                        ServiceOp::Stop => stop_service(&name),
                        ServiceOp::Restart => restart_service(&name),
                    };
                    match res {
                        Ok(()) => {
                            if let Ok(mut g) = svc_slot.lock() {
                                *g = Some(());
                            }
                            actions::concat_str("已执行服务 ", &name, "")
                        }
                        Err(e) => actions::fmt_err("服务操作失败", &e),
                    }
                });
            }
            PaletteCommand::EcoMode(target) => {
                let instances = self.resolve_target_instances(&target);
                self.run_task(move || {
                    let mut ok_cnt = 0usize;
                    for (pid, created) in instances {
                        if velt_core::set_efficiency_mode_for_instance(pid, Some(created), true)
                            .is_ok()
                        {
                            ok_cnt += 1;
                        }
                    }
                    actions::fmt_u64("已为 ", ok_cnt as u64, " 个进程开启 EcoQoS")
                });
            }
            PaletteCommand::TrimMemory(target) => {
                let instances = self.resolve_target_instances(&target);
                self.run_task(move || {
                    let mut ok_cnt = 0usize;
                    for (pid, created) in instances {
                        if velt_core::empty_working_set_for_instance(pid, Some(created)).is_ok() {
                            ok_cnt += 1;
                        }
                    }
                    actions::fmt_u64("已清理 ", ok_cnt as u64, " 个进程工作集")
                });
            }
            PaletteCommand::CleanMemory { deep } => {
                let mode = if deep {
                    MemoryCleanMode::Deep
                } else {
                    MemoryCleanMode::Gentle
                };
                self.run_memory_clean(mode);
            }
            PaletteCommand::FlushDns => {
                self.run_flush_dns();
            }
            PaletteCommand::Elevate => {
                let ok = self.request_elevated_takeover(self.hwnd);
                if let Some(ui) = &mut self.ui {
                    ui.show_toast(if ok {
                        "正在请求 UAC 提权..."
                    } else {
                        "已取消或未能发起 UAC 提权"
                    });
                }
            }
            PaletteCommand::RunTask => {
                if let Some(ui) = &mut self.ui {
                    ui.run_modal_open = true;
                    ui.set_focused_input(FocusedInput::RunInput);
                }
            }
            PaletteCommand::FuzzyJump(q) => {
                let lower = q.trim().to_ascii_lowercase();
                if let Some(rest) = lower.strip_prefix("tab ") {
                    let target = match rest.trim() {
                        "processes" | "进程" => Some(ActiveTab::Processes),
                        "performance" | "perf" | "性能" => Some(ActiveTab::Performance),
                        "startup" | "启动" => Some(ActiveTab::Startup),
                        "settings" | "设置" => Some(ActiveTab::Settings),
                        _ => None,
                    };
                    if let Some(tab) = target {
                        self.select_tab(tab);
                        return;
                    }
                }
                if let Some(pid_str) = lower.strip_prefix("pid ")
                    && let Ok(pid) = pid_str.trim().parse::<u32>()
                {
                    self.state.select_process(pid);
                    self.state.mode = ViewMode::Pro;
                    if let Some(ui) = &mut self.ui {
                        ui.drawer_open = true;
                        ui.set_active_tab(ActiveTab::Processes);
                    }
                    self.refresh_selected_detail();
                    return;
                }
                self.state.search_query = q;
                if let Some(ui) = &mut self.ui {
                    ui.set_active_tab(ActiveTab::Processes);
                    ui.reset_scroll();
                }
            }
        }
    }

    fn focused_text_is_empty(&self) -> bool {
        self.ui
            .as_ref()
            .is_none_or(|ui| ui.focused_text_is_empty(&self.state.search_query))
    }

    fn clear_focused_text(&mut self) -> bool {
        self.ui
            .as_mut()
            .is_some_and(|ui| ui.clear_focused_text(&mut self.state.search_query))
    }

    fn pop_char_focused_text(&mut self) -> bool {
        self.ui
            .as_mut()
            .is_some_and(|ui| ui.pop_char_focused_text(&mut self.state.search_query))
    }

    fn pop_word_focused_text(&mut self) -> bool {
        self.ui
            .as_mut()
            .is_some_and(|ui| ui.pop_word_focused_text(&mut self.state.search_query))
    }

    fn read_input_clipboard(&mut self, hwnd: HWND) -> Option<String> {
        #[cfg(test)]
        if let Some(probe) = &self.input_probe {
            return probe.clipboard.clone();
        }
        match read_from_clipboard_checked(hwnd)? {
            velt_win32::ClipboardRead::Text(text) => Some(text),
            other => {
                if let Some(ui) = &mut self.ui {
                    ui.show_toast(if matches!(other, velt_win32::ClipboardRead::TooLong) {
                        "剪贴板文字超过 32768 个 UTF-16 单元，未粘贴"
                    } else {
                        "剪贴板不是完整的 Unicode 文本，未粘贴"
                    });
                }
                self.ensure_animating(hwnd);
                invalidate(hwnd);
                None
            }
        }
    }

    fn copy_sequence(&self) -> u32 {
        #[cfg(test)]
        if let Some(probe) = &self.input_probe {
            return probe.clipboard_sequence;
        }
        velt_win32::clipboard_sequence()
    }

    fn begin_copy(&self) -> CopyTicket {
        if let Some(worker) = &self.copy_path_worker {
            worker.cancel();
        }
        let sequence = self.copy_sequence();
        self.pending_clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .begin(sequence)
    }

    fn write_input_clipboard(&mut self, hwnd: HWND, text: &str) -> bool {
        self.begin_copy();
        self.commit_clipboard(hwnd, text, None)
    }

    fn commit_clipboard(&mut self, hwnd: HWND, text: &str, expected: Option<u32>) -> bool {
        #[cfg(test)]
        if let Some(probe) = &mut self.input_probe {
            if expected.is_some_and(|seq| seq == 0 || seq != probe.clipboard_sequence) {
                return false;
            }
            if probe.clipboard_writable {
                probe.clipboard = Some(text.to_owned());
                probe.clipboard_sequence = probe.clipboard_sequence.wrapping_add(1);
            }
            return probe.clipboard_writable;
        }
        copy_to_clipboard_if_current(hwnd, text, expected)
    }

    fn finish_copy(&mut self, hwnd: HWND, ticket: CopyTicket, text: &str, success: &str) -> bool {
        if ticket.request
            != self
                .pending_clipboard
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .request
        {
            return false;
        }
        let message = if text.is_empty() {
            "无可用内容可复制"
        } else if ticket.sequence == 0 || ticket.sequence != self.copy_sequence() {
            "剪贴板状态已改变或无法确认，未覆盖"
        } else if self.commit_clipboard(hwnd, text, Some(ticket.sequence)) {
            success
        } else {
            "复制失败，未确认写入剪贴板"
        };
        if let Some(ui) = &mut self.ui {
            ui.show_toast(message);
        }
        self.ensure_animating(hwnd);
        true
    }

    fn handle_close_key(&mut self, hwnd: HWND, vk: u16) -> bool {
        let Some(ui) = &mut self.ui else { return false };
        if !ui.close_modal_open {
            return false;
        }
        if vk == 0x1B {
            ui.dismiss_close_modal();
            self.sync_caret_timer(hwnd, true);
            self.ensure_animating(hwnd);
            invalidate(hwnd);
        }
        true
    }

    fn insert_str_focused_text(&mut self, text: &str) -> bool {
        let Some(ui) = &mut self.ui else { return false };
        let changed = ui.insert_str_focused_text(&mut self.state.search_query, text);
        if changed && ui.is_input_focused(FocusedInput::Search) {
            self.clear_selection_if_hidden();
        }
        changed
    }

    fn insert_char_focused_text(&mut self, ch: char) -> bool {
        self.ui
            .as_mut()
            .is_some_and(|ui| ui.insert_char_focused_text(&mut self.state.search_query, ch))
    }
}

impl WindowHandler for VeltApp {
    fn on_create(&mut self, hwnd: HWND, dpi: u32) {
        self.hwnd = Some(hwnd);
        self.dpi = dpi;
        if !self.prepare_instance(close_and_wait_takeover) {
            show_message_box("Velvet Light", "暂时无法接管，请稍后重试。", true);
            force_close_window(hwnd);
            return;
        }
        self.pill_shared.borrow_mut().main_hwnd = Some(hwnd);
        let settings_copy = {
            let mut st = self.pill_shared.borrow_mut();
            st.theme = Theme::light();
            st.settings.clone()
        };
        if settings_copy.always_on_top {
            set_window_topmost(hwnd, true);
        }
        match VeltUi::new_with_font_scale(dpi, settings_copy.font_scale_pct) {
            Ok(mut ui) => {
                let initial_theme = self.pill_shared.borrow().theme;
                ui.theme = initial_theme;
                ui.sample_interval_ms = settings_copy.sample_interval_ms;
                ui.cpu_use_utility = settings_copy.cpu_use_utility;
                ui.leak_detection_enabled = settings_copy.leak_detection_enabled;
                ui.leak_ignored_processes = settings_copy.leak_ignored_processes.clone();
                ui.hover_pause_sort = settings_copy.hover_pause_sort;
                ui.byte_unit = velt_core::ByteUnit::Legacy;
                ui.show_col_status = settings_copy.proc_col_status;
                ui.show_col_gpu = settings_copy.proc_col_gpu;
                ui.show_col_disk = settings_copy.proc_col_disk;
                ui.show_col_net = settings_copy.proc_col_net;
                ui.show_col_threads = settings_copy.proc_col_threads;
                ui.proc_extra_cols = settings_copy.proc_extra_cols;
                if let Some(collector) = &self.collector {
                    collector.set_extra_cols_mask(settings_copy.proc_extra_cols);
                }
                self.state
                    .leak_detector
                    .set_enabled(settings_copy.leak_detection_enabled);
                self.state
                    .leak_detector
                    .set_ignored_names(settings_copy.leak_ignored_processes.clone());
                self.state
                    .select_net_adapter(settings_copy.selected_net_adapter_luid);
                ui.always_on_top = settings_copy.always_on_top;
                if !settings_copy.hardware_acceleration {
                    ui.set_render_preference(RenderPreference::Software);
                }
                ui.default_tab = settings_copy.default_tab;
                ui.is_maximized = is_window_maximized(hwnd);
                ui.floating_pill_enabled = settings_copy.floating_pill_enabled;
                ui.floating_pill_metrics = settings_copy.floating_pill_metrics;
                ui.floating_pill_style = settings_copy.floating_pill_style;
                ui.floating_pill_surface = settings_copy.floating_pill_surface;
                ui.floating_pill_opacity = settings_copy.floating_pill_opacity;
                ui.floating_pill_show_bars = settings_copy.floating_pill_show_bars;
                ui.floating_pill_dblclick = settings_copy.floating_pill_dblclick;
                ui.floating_pill_locked = settings_copy.floating_pill_locked;
                ui.floating_pill_snap_edge = settings_copy.floating_pill_snap_edge;
                ui.floating_pill_auto_hide_fullscreen =
                    settings_copy.floating_pill_auto_hide_fullscreen;
                ui.pill_click_through = settings_copy.pill_click_through;
                ui.cpu_alert_threshold = settings_copy.cpu_alert_threshold;
                ui.mem_alert_threshold = settings_copy.mem_alert_threshold;
                ui.fullscreen_throttle_sampling = settings_copy.fullscreen_throttle_sampling;
                ui.fullscreen_silence_alerts = settings_copy.fullscreen_silence_alerts;
                ui.mem_targets = settings_copy.mem_clean_targets;
                ui.active_tab = if let Some(tab_idx) = self.initial_tab {
                    ActiveTab::from_nav_index(tab_idx)
                } else {
                    ActiveTab::from_nav_index(settings_copy.default_tab)
                };
                ui.is_elevated = is_elevated();
                if let Some(msg) = self.pill_shared.borrow().settings_warning() {
                    ui.queue_alert(format!("{msg}。可在设置页重试或导出备份"));
                }
                self.ui = Some(ui);
                self.refresh_autostart_settings();
                self.maybe_install_taskmgr_takeover();
            }
            Err(error) => {
                report_startup_error(error);
                force_close_window(hwnd);
                return;
            }
        }
        self.start_workers(hwnd.0 as isize);
        self.refresh_tab_data();
        self.restart_collector(settings_copy.sample_interval_ms);
        if self
            .ui
            .as_ref()
            .is_some_and(|ui| ui.active_tab == ActiveTab::Models)
        {
            self.start_ai_monitor();
        }
        let (tx, rx) = mpsc::channel::<String>();
        let ready = self.icon_ready.clone();
        let raw_hwnd = hwnd.0 as isize;
        std::thread::spawn(Box::new(move || {
            while let Ok(path) = rx.recv() {
                let pixels = extract_exe_icon(&path);
                ready
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((path, pixels));
                // Timer coalescing happens in the receiver. A dropped notification
                // cannot prevent later completions from waking it.
                if !post_icon_ready(raw_hwnd) {
                    post_snapshot_ready(raw_hwnd);
                }
            }
        }) as Box<dyn FnOnce() + Send>);
        self.icon_tx = Some(tx);
        if self.start_minimized {
            self.queue_initialization(hwnd);
        }
    }

    fn on_paint(&mut self, hwnd: HWND) {
        if let Some(ui) = &mut self.ui {
            let shared = self.pill_shared.borrow();
            ui.settings_warning = shared.settings_warning();
            let pill_settings = &shared.settings;
            ui.floating_pill_enabled = pill_settings.floating_pill_enabled;
            ui.floating_pill_metrics = pill_settings.floating_pill_metrics;
            ui.floating_pill_style = pill_settings.floating_pill_style;
            ui.floating_pill_surface = pill_settings.floating_pill_surface;
            ui.floating_pill_opacity = pill_settings.floating_pill_opacity;
            ui.floating_pill_dblclick = pill_settings.floating_pill_dblclick;
            ui.floating_pill_locked = pill_settings.floating_pill_locked;
        }
        self.sync_port_collection();
        self.sync_caret_timer(hwnd, false);
        let missing = if let Some(ui) = &mut self.ui {
            ui.paint(hwnd, &self.state);
            ui.take_pending_icons()
        } else {
            Vec::new()
        };
        if let Some(tx) = &self.icon_tx {
            for path in missing {
                let key = path.to_ascii_lowercase();
                if self.icon_queued.insert(key.clone()) && tx.send(path).is_err() {
                    self.icon_queued.remove(&key);
                }
            }
        }
        self.queue_initialization(hwnd);
    }

    fn on_deferred_init(&mut self, hwnd: HWND) {
        if self.instance_guard.is_none() || !self.deferred_start.run_once() {
            return;
        }
        let pill_cfg = self.pill_shared.borrow().settings.clone();
        if let Some(ui) = &mut self.ui {
            refresh_memory_overview(ui, &self.state);
            ui.mem_clean_logs = load_clean_history();
            if let Some(latest) = ui.mem_clean_logs.first() {
                ui.mem_last_freed_bytes = Some(latest.freed_bytes);
            }
        }
        if pill_cfg.floating_pill_enabled {
            let _ = self.ensure_pill_created();
        }
        if let Some(snap) = &self.state.latest
            && !self.rules.is_empty()
            && let Some(tx) = self.pill_shared.borrow().maintenance.as_ref()
        {
            tx.send(Maintenance::Snapshot(snap.clone(), self.rules.clone()));
        }
        invalidate(hwnd);
    }

    fn on_resize(&mut self, hwnd: HWND, width: u32, height: u32) {
        if let Some(ui) = &mut self.ui {
            ui.is_maximized = is_window_maximized(hwnd);
            ui.resize(width, height, self.dpi);
        }
        invalidate(hwnd);
    }

    fn on_dpi_changed(&mut self, hwnd: HWND, dpi: u32) {
        self.dpi = dpi;
        if let Some(ui) = &mut self.ui {
            ui.set_dpi(dpi);
        }
        invalidate(hwnd);
    }

    fn on_tray_recreated(&mut self, _hwnd: HWND) {}

    fn on_mouse_move(&mut self, hwnd: HWND, x: f32, y: f32) {
        if self
            .ui
            .as_mut()
            .is_some_and(|ui| ui.update_search_drag(&self.state.search_query, x))
        {
            invalidate(hwnd);
            return;
        }
        if self.ui.as_mut().is_some_and(|ui| ui.update_resize_drag(x)) {
            invalidate(hwnd);
            return;
        }
        let dirty = self.ui.as_mut().is_some_and(|ui| ui.update_hover(x, y));
        if dirty {
            invalidate(hwnd);
        }
    }

    fn on_mouse_up(&mut self, hwnd: HWND, x: f32, y: f32) {
        if self.window_spy_active {
            self.window_spy_active = false;
            if let Some(ui) = &mut self.ui {
                ui.mouse_down = false;
                ui.window_spy_active = false;
            }
            self.pending_window_pick = None;
            if let Some(identity) = end_window_spy_instance_at_cursor(hwnd) {
                self.accept_window_pick(hwnd, identity, true);
            } else if let Some(ui) = &mut self.ui {
                ui.show_toast("无法确认窗口所属进程，未更改选择");
            }
            invalidate(hwnd);
            return;
        }
        if let Some(ui) = &mut self.ui {
            ui.mouse_down = false;
            ui.stop_search_drag();
            ui.stop_scrollbar_drag();
            ui.stop_resize_drag();
        }
        let pressed = self.pressed_action.take();
        release_capture();
        if let Some((action, selection)) = pressed
            && selection == self.state.selected_process
            && self
                .ui
                .as_ref()
                .is_some_and(|ui| ui.hit_test(x, y) == action)
        {
            if let Some(ui) = &mut self.ui {
                ui.close_context_menu();
            }
            actions::dispatch(self, hwnd, &action);
            self.sync_caret_timer(hwnd, false);
            self.ensure_animating(hwnd);
        }
        invalidate(hwnd);
    }

    fn on_capture_lost(&mut self, hwnd: HWND) {
        self.pressed_action = None;
        self.window_spy_active = false;
        if let Some(ui) = &mut self.ui {
            ui.mouse_down = false;
            ui.window_spy_active = false;
            ui.stop_search_drag();
            ui.stop_scrollbar_drag();
            ui.stop_resize_drag();
        }
        invalidate(hwnd);
    }

    fn on_focus_changed(&mut self, hwnd: HWND, focused: bool) {
        if let Some(ui) = &mut self.ui {
            ui.window_focused = focused;
            if !focused {
                ui.clear_permission_focus();
                ui.close_context_menu();
                ui.hotkey_recording = false;
            }
        }
        if focused {
            self.refresh_taskmgr_takeover_state();
        } else {
            self.pressed_action = None;
            self.sync_ctrl_freeze(hwnd, false);
        }
        self.sync_caret_timer(hwnd, focused);
        invalidate(hwnd);
    }

    fn on_system_theme_changed(&mut self, hwnd: HWND) {
        Theme::refresh_system_colors();
        self.sync_theme(hwnd);
    }

    fn on_key_up(&mut self, hwnd: HWND, _vk: u16, ctrl: bool) {
        self.sync_ctrl_freeze(hwnd, ctrl);
    }

    fn on_mouse_right_up(&mut self, hwnd: HWND, x: f32, y: f32) {
        let opened = self
            .ui
            .as_mut()
            .is_some_and(|ui| ui.open_context_menu_at(x, y));
        if opened {
            if let Some((pid, created)) = self
                .ui
                .as_ref()
                .and_then(|ui| ui.context_process_instance())
            {
                self.state.select_process_instance(pid, created);
                if self.state.mode == ViewMode::Pro {
                    self.refresh_selected_detail();
                }
            }
            self.ensure_animating(hwnd);
        }
        invalidate(hwnd);
    }

    #[inline(never)]
    fn on_mouse_down(&mut self, hwnd: HWND, x: f32, y: f32) {
        self.pressed_action = None;
        if let Some(ui) = &mut self.ui {
            ui.clear_permission_focus();
            ui.mouse_down = true;
            ui.hotkey_recording = false;
            if ui.start_scrollbar_drag(x, y) || ui.start_resize_drag(x, y) {
                set_capture(hwnd);
                invalidate(hwnd);
                return;
            }
            if ui.start_search_drag(&self.state.search_query, x, y) {
                set_capture(hwnd);
                self.sync_caret_timer(hwnd, true);
                invalidate(hwnd);
                return;
            }
        }

        let action = match &self.ui {
            Some(ui) => ui.hit_test(x, y),
            None => UiAction::None,
        };

        // A press is not consent. Re-hit-test on release against the original
        // target, and drop the pending action on focus or capture loss.
        if matches!(
            action,
            UiAction::EndSelected
                | UiAction::EndTreeSelected
                | UiAction::EndProcessPid(..)
                | UiAction::KillProcessTreePid(..)
                | UiAction::KillPortPid(..)
                | UiAction::ConfirmEndProcess(_)
                | UiAction::ConfirmDeleteStartup(_)
                | UiAction::CloseModalExit
                | UiAction::ToggleSuspendPid(..)
                | UiAction::ToggleSuspendSelected
                | UiAction::SuspendThread(_)
                | UiAction::ResumeThread(_)
                | UiAction::RemoveWatchProgram(_)
                | UiAction::ToggleStartup(_)
                | UiAction::SubmitRunModal
                | UiAction::RequestElevation
        ) {
            self.pressed_action = Some((action, self.state.selected_process));
            set_capture(hwnd);
            invalidate(hwnd);
            return;
        }

        if self.ui.as_ref().is_some_and(|u| u.is_context_menu_open())
            && action == UiAction::CloseContextMenu
        {
            if let Some(ui) = &mut self.ui {
                ui.close_context_menu();
            }
            invalidate(hwnd);
            return;
        }

        if let UiAction::OpenContextSubmenu(idx) = action {
            if let Some(ui) = &mut self.ui {
                ui.open_context_submenu(idx);
            }
            invalidate(hwnd);
            return;
        }

        if let Some(ui) = &mut self.ui
            && ui.col_menu_open
            && !matches!(
                action,
                UiAction::ToggleColMenu | UiAction::ToggleProcCol(_) | UiAction::ToggleTreeView
            )
        {
            ui.col_menu_open = false;
        }

        if let Some(ui) = &mut self.ui {
            if action != UiAction::None {
                ui.close_context_menu();
            }
            let next_focus = match action {
                UiAction::FocusSearch | UiAction::ClearSearch => FocusedInput::Search,
                UiAction::FocusSettingsSearch | UiAction::ClearSettingsSearch => {
                    FocusedInput::SettingsSearch
                }
                UiAction::FocusHunterInput => ui.focused_input,
                UiAction::FocusRunInput if ui.run_modal_open => FocusedInput::RunInput,
                _ => FocusedInput::None,
            };
            ui.set_focused_input(next_focus);
        }

        if actions::dispatch(self, hwnd, &action) == actions::DispatchFlow::ReturnEarly {
            return;
        }

        let reset_caret = matches!(
            action,
            UiAction::FocusSearch
                | UiAction::FocusHunterInput
                | UiAction::FocusRunInput
                | UiAction::OpenPalette
                | UiAction::OpenRunModal
        );
        self.sync_caret_timer(hwnd, reset_caret);

        self.ensure_animating(hwnd);
        invalidate(hwnd);
    }

    fn on_mouse_double_click(&mut self, hwnd: HWND, x: f32, y: f32) {
        if let Some(ui) = &mut self.ui
            && ui.start_search_drag(&self.state.search_query, x, y)
        {
            ui.stop_search_drag();
            ui.select_all_search(&self.state.search_query);
            self.sync_caret_timer(hwnd, true);
            invalidate(hwnd);
            return;
        }
        if self.ui.as_mut().is_some_and(|ui| ui.reset_divider_at(x, y)) {
            invalidate(hwnd);
            return;
        }
        let dbl = self.ui.as_ref().and_then(|ui| ui.double_click_at(x, y));
        let Some(action) = dbl else {
            return;
        };
        match action {
            DoubleClickAction::TogglePerfCompact => {
                if let Some(ui) = &mut self.ui {
                    ui.set_perf_compact(!ui.perf_compact());
                }
            }
            DoubleClickAction::ToggleExpandGroup(pid) => {
                if let Some(name) = self
                    .state
                    .latest
                    .as_ref()
                    .and_then(|s| s.processes.iter().find(|p| p.pid == pid))
                    .map(|p| p.name.clone())
                {
                    self.state.toggle_group_expanded(&name);
                }
            }
            DoubleClickAction::ToggleTreeNode(pid) => {
                self.state.toggle_tree_node(pid);
            }
            DoubleClickAction::OpenProInspector(pid) => actions::open_pro_inspector(self, pid),
            DoubleClickAction::OpenProInspectorInstance(pid, created) => {
                if self.state.is_process_live((pid, created)) {
                    actions::open_pro_inspector(self, pid)
                }
            }
        }
        self.ensure_animating(hwnd);
        invalidate(hwnd);
    }

    fn on_mouse_wheel(&mut self, hwnd: HWND, x: f32, y: f32, delta: f32) {
        if self.ui.as_ref().is_some_and(|ui| ui.close_modal_open) {
            return;
        }
        if let Some(ui) = &mut self.ui
            && ui.palette_open
        {
            let len = ui.palette_suggestions(&self.state).len();
            if len > 0 {
                if delta < 0.0 {
                    ui.palette_selected = (ui.palette_selected + 1).min(len - 1);
                } else {
                    ui.palette_selected = ui.palette_selected.saturating_sub(1);
                }
                invalidate(hwnd);
            }
            return;
        }
        let moved = self
            .ui
            .as_mut()
            .is_some_and(|ui| ui.scroll_at(x, y, delta, 0));
        if moved {
            self.ensure_animating(hwnd);
            invalidate(hwnd);
        }
    }

    fn on_shortcut_key(&mut self, hwnd: HWND, vk: u16, modifiers: u8) -> bool {
        if self.ui.as_ref().is_some_and(|ui| ui.close_modal_open)
            && modifiers & velt_core::HotkeyConfig::CTRL == 0
            && matches!(vk, 9 | 13 | 32 | 0x25..=0x28)
        {
            return false;
        }
        if self.handle_close_key(hwnd, vk) {
            return true;
        }
        let Some(ui) = &mut self.ui else {
            return false;
        };
        if !ui.hotkey_recording {
            return false;
        }
        let slot = ui.hotkey_recording_slot.unwrap_or(2);
        if let Some(hotkey) = ui.record_hotkey(vk, modifiers) {
            self.configure_global_hotkey(hwnd, slot, Some(hotkey), true);
        }
        self.ensure_animating(hwnd);
        invalidate(hwnd);
        true
    }

    fn on_hotkey_overflow(&mut self, hwnd: HWND) {
        if let Some(ui) = &mut self.ui {
            ui.queue_alert("快捷键队列已满，多余操作未执行".into());
        }
        self.ensure_animating(hwnd);
        invalidate(hwnd);
    }

    fn on_global_hotkey(&mut self, hwnd: HWND, id: i32, hotkey: velt_core::HotkeyConfig) {
        let slot = match id {
            velt_win32::HOTKEY_ID_TOGGLE_WINDOW => 0,
            velt_win32::HOTKEY_ID_TOGGLE_PILL => 1,
            velt_win32::HOTKEY_ID_HUNTER => 3,
            _ => return,
        };
        if self.registered_hotkeys[slot] != Some(hotkey) {
            return;
        }
        if self.ui.as_ref().is_some_and(|ui| ui.any_overlay_open()) {
            return;
        }
        if self.on_shortcut_key(hwnd, hotkey.key(), hotkey.modifiers()) {
            return;
        }
        if id == velt_win32::HOTKEY_ID_TOGGLE_WINDOW {
            toggle_main_window_visibility(hwnd);
        }
        self.ensure_animating(hwnd);
        invalidate(hwnd);
    }

    fn on_memory_clean_hotkey(&mut self, hwnd: HWND, hotkey: velt_core::HotkeyConfig) {
        if self.ui.as_ref().is_some_and(|ui| ui.any_overlay_open())
            || self.registered_hotkeys[2] != Some(hotkey)
        {
            return;
        }
        if self.on_shortcut_key(hwnd, hotkey.key(), hotkey.modifiers()) {
            return;
        }
        let targets = self.pill_shared.borrow().settings.mem_clean_targets;
        self.run_memory_clean_targets_with_trigger(MemoryCleanMode::Gentle, targets, "快捷键");
        self.ensure_animating(hwnd);
    }

    #[inline(never)]
    fn on_key_down(&mut self, hwnd: HWND, vk: u16, ctrl: bool) {
        // Keyboard routing follows paint order. Never let overlay input
        // reach lower text fields or selected process actions.
        if ctrl
            && vk == b'C' as u16
            && let Some(text) = self
                .ui
                .as_ref()
                .and_then(VeltUi::visible_message)
                .map(str::to_owned)
        {
            let ok = self.write_input_clipboard(hwnd, &text);
            if let Some(ui) = &mut self.ui {
                ui.set_message_copy_result(ok);
            }
            invalidate(hwnd);
            return;
        }
        if ctrl
            && matches!(vk, 9 | 13 | 32)
            && self.ui.as_ref().is_some_and(|ui| {
                ui.close_modal_open
                    || (ui.any_overlay_open() && !ui.run_modal_open && !ui.palette_open)
                    || ui.is_context_menu_open()
                    || ui.col_picker_open
                    || ui.col_menu_open
            })
        {
            return;
        }
        if let Some(action) = self
            .ui
            .as_mut()
            .and_then(|ui| ui.overlay_key(vk, vk == 9 && is_shift_down()))
        {
            if action != UiAction::None {
                if let Some(ui) = &mut self.ui
                    && ui.is_context_menu_open()
                    && !matches!(action, UiAction::OpenContextSubmenu(_))
                {
                    ui.close_context_menu();
                }
                actions::dispatch(self, hwnd, &action);
            }
            self.sync_caret_timer(hwnd, true);
            self.ensure_animating(hwnd);
            invalidate(hwnd);
            return;
        }
        if !ctrl
            && matches!(vk, 9 | 13 | 27 | 32 | 37 | 39)
            && let Some(action) = self.ui.as_mut().and_then(|ui| ui.permission_key(vk))
        {
            if action != UiAction::None {
                actions::dispatch(self, hwnd, &action);
            }
            invalidate(hwnd);
            return;
        }
        self.sync_ctrl_freeze(hwnd, ctrl);
        if vk == 0x1B && self.window_spy_active {
            self.on_capture_lost(hwnd);
            release_capture();
            return;
        }
        if ctrl && (vk == b'A' as u16) {
            if self.ui.as_ref().is_some_and(VeltUi::has_focused_text_input) {
                if !self.focused_text_is_empty()
                    && let Some(ui) = &mut self.ui
                {
                    if ui.is_input_focused(FocusedInput::Search) {
                        ui.select_all_search(&self.state.search_query);
                    } else {
                        ui.text_selected_all = true;
                    }
                }
                self.sync_caret_timer(hwnd, true);
                invalidate(hwnd);
            }
            return;
        }

        if ctrl && (vk == b'C' as u16 || vk == b'X' as u16) {
            let cut = vk == b'X' as u16;
            if let Some(ui) = &mut self.ui
                && ui.is_input_focused(FocusedInput::Search)
            {
                ui.sync_search_caret_bounds(&self.state.search_query);
                if let Some((s0, s1)) = ui.search_selection_range(self.state.search_query.len()) {
                    let copied = self.state.search_query[s0..s1].to_owned();
                    let ok = self.write_input_clipboard(hwnd, &copied);
                    if let Some(ui) = &mut self.ui {
                        if !ok {
                            ui.show_toast("剪贴板不可用，原文本已保留");
                        } else if cut {
                            self.state.search_query.replace_range(s0..s1, "");
                            ui.search_caret = s0;
                            ui.search_sel_anchor = None;
                            ui.text_selected_all = false;
                            ui.reset_scroll();
                        }
                    }
                    if ok && cut {
                        self.clear_selection_if_hidden();
                    }
                    self.sync_caret_timer(hwnd, true);
                    invalidate(hwnd);
                }
                return;
            }
            if !cut
                && let Some(ui) = &self.ui
                && !ui.any_input_focused()
                && ui.active_tab == ActiveTab::Processes
                && let Some(pid) = self.state.selected_pid()
            {
                let action = if is_shift_down() {
                    UiAction::CopyProcessRowPid(pid)
                } else {
                    UiAction::CopyProcessNamePid(pid)
                };
                actions::dispatch(self, hwnd, &action);
                invalidate(hwnd);
                return;
            }
        }

        if ctrl && (vk == b'V' as u16) {
            if let Some(clip) = self.read_input_clipboard(hwnd) {
                let text = clip.lines().next().unwrap_or("").trim();
                if !text.is_empty() && self.insert_str_focused_text(text) {
                    self.sync_caret_timer(hwnd, true);
                    invalidate(hwnd);
                }
            }
            return;
        }

        if ctrl && vk == 0x08 {
            if self.pop_word_focused_text() {
                self.sync_caret_timer(hwnd, true);
                invalidate(hwnd);
            }
            return;
        }

        if self
            .ui
            .as_mut()
            .is_some_and(|ui| ui.cancel_confirmation_on_escape(vk))
        {
            self.ensure_animating(hwnd);
            invalidate(hwnd);
            return;
        }

        let col_picker_open = self.ui.as_ref().is_some_and(|u| u.col_picker_open);
        if col_picker_open {
            if vk == 0x1B {
                if let Some(ui) = &mut self.ui {
                    ui.col_picker_open = false;
                }
                invalidate(hwnd);
            }
            return;
        }

        let modal_open = self.ui.as_ref().is_some_and(|u| u.run_modal_open);
        if modal_open {
            if vk == 0x1B {
                if let Some(ui) = &mut self.ui {
                    ui.run_modal_open = false;
                    ui.clear_text_focus();
                }
                self.sync_caret_timer(hwnd, false);
                self.ensure_animating(hwnd);
                invalidate(hwnd);
            } else if vk == 0x0D {
                actions::submit_run_modal(self);
                self.sync_caret_timer(hwnd, false);
                self.ensure_animating(hwnd);
                invalidate(hwnd);
            } else if vk == 0x2E && self.ui.as_ref().is_some_and(|u| u.text_selected_all) {
                self.clear_focused_text();
                self.sync_caret_timer(hwnd, true);
                invalidate(hwnd);
            } else if matches!(vk, 0x23..=0x28)
                && let Some(ui) = &mut self.ui
                && ui.text_selected_all
            {
                ui.text_selected_all = false;
                self.sync_caret_timer(hwnd, true);
                invalidate(hwnd);
            }
            return;
        }

        if self.ui.as_ref().is_some_and(|u| u.is_context_menu_open()) {
            if vk == 0x1B {
                if let Some(ui) = &mut self.ui {
                    ui.close_context_menu();
                }
                self.ensure_animating(hwnd);
                invalidate(hwnd);
            }
            return;
        }

        if self.ui.as_ref().is_some_and(|u| u.col_menu_open) {
            if vk == 0x1B {
                if let Some(ui) = &mut self.ui {
                    ui.col_menu_open = false;
                }
                invalidate(hwnd);
            }
            return;
        }

        if ctrl && (vk == b'K' as u16) {
            if let Some(ui) = &mut self.ui {
                ui.close_context_menu();
                ui.palette_open = !ui.palette_open;
                if ui.palette_open {
                    ui.palette_input.clear();
                    ui.palette_selected = 0;
                    ui.clear_text_focus();
                }
            }
            self.sync_caret_timer(hwnd, true);
            self.ensure_animating(hwnd);
            invalidate(hwnd);
            return;
        }

        if self.ui.as_ref().is_some_and(|u| u.palette_open) {
            match vk {
                0x1B => {
                    if let Some(ui) = &mut self.ui {
                        ui.palette_open = false;
                        ui.text_selected_all = false;
                    }
                }
                0x26 => {
                    if let Some(ui) = &mut self.ui {
                        ui.palette_selected = ui.palette_selected.saturating_sub(1);
                        ui.text_selected_all = false;
                    }
                }
                0x28 => {
                    if let Some(ui) = &mut self.ui {
                        let max_idx = ui.palette_suggestions(&self.state).len().saturating_sub(1);
                        ui.palette_selected = (ui.palette_selected + 1).min(max_idx);
                        ui.text_selected_all = false;
                    }
                }
                0x23..=0x25 | 0x27 => {
                    if let Some(ui) = &mut self.ui {
                        ui.text_selected_all = false;
                    }
                }
                0x2E => {
                    if self.ui.as_ref().is_some_and(|u| u.text_selected_all) {
                        self.clear_focused_text();
                    }
                }
                0x09 => {
                    if let Some(index) = self.ui.as_ref().map(|ui| ui.palette_selected) {
                        self.fill_palette_suggestion(index);
                    }
                }
                0x0D => {
                    let Some(ui) = &mut self.ui else { return };
                    let input = ui.palette_input.trim();
                    if input.is_empty() {
                        // Suggestions are examples, never an implicit command.
                        return;
                    }
                    let raw = input.to_owned();
                    let index = ui.palette_selected;
                    if !input.contains(char::is_whitespace)
                        && !input.starts_with(':')
                        && matches!(parse_palette_command(input), PaletteCommand::FuzzyJump(_))
                        && !ui.palette_suggestions(&self.state).is_empty()
                    {
                        self.fill_palette_suggestion(index);
                    } else if !input.eq_ignore_ascii_case("kill :") {
                        ui.palette_open = false;
                        ui.text_selected_all = false;
                        self.execute_palette_command(&raw);
                    }
                }
                _ => {}
            }
            let keep_caret = self.ui.as_ref().is_some_and(VeltUi::has_focused_text_input);
            self.sync_caret_timer(hwnd, keep_caret);
            self.ensure_animating(hwnd);
            invalidate(hwnd);
            return;
        }

        if ctrl && (vk == b'F' as u16) {
            if let Some(ui) = &mut self.ui {
                ui.close_context_menu();
                if ui.perf_compact() {
                    ui.set_perf_compact(false);
                }
                ui.clear_text_focus();
                ui.select_all_search(&self.state.search_query);
            }
            self.sync_caret_timer(hwnd, true);
            invalidate(hwnd);
            return;
        }

        // Overlays above consume Esc before the drawer, compact view, and text inputs.
        if vk == 0x1B {
            let mut handled = false;
            if let Some(ui) = &mut self.ui {
                if ui.is_context_menu_open() {
                    ui.close_context_menu();
                    handled = true;
                } else if ui.drawer_open {
                    ui.drawer_open = false;
                    self.detail_request = None;
                    handled = true;
                } else if ui.perf_compact() {
                    ui.set_perf_compact(false);
                    handled = true;
                } else if ui.is_input_focused(FocusedInput::SettingsSearch) {
                    if !ui.settings_search.is_empty() {
                        ui.settings_search.clear();
                        ui.reset_scroll();
                    } else {
                        ui.clear_text_focus();
                    }
                    ui.text_selected_all = false;
                    handled = true;
                } else if ui.is_input_focused(FocusedInput::Search) {
                    if !self.state.search_query.is_empty() {
                        self.state.search_query.clear();
                        ui.reset_scroll();
                    } else {
                        ui.clear_text_focus();
                    }
                    ui.text_selected_all = false;
                    handled = true;
                } else if !self.state.search_query.is_empty() {
                    self.state.search_query.clear();
                    ui.text_selected_all = false;
                    ui.reset_scroll();
                    handled = true;
                } else if ui.any_input_focused() {
                    ui.clear_text_focus();
                    handled = true;
                }
            }
            if !handled && self.pill_shared.borrow().settings.esc_closes_window {
                close_window(hwnd);
            }
            let keep_caret = self.ui.as_ref().is_some_and(VeltUi::has_focused_text_input);
            self.sync_caret_timer(hwnd, keep_caret);
            self.ensure_animating(hwnd);
            invalidate(hwnd);
            return;
        }

        // F5: manual immediate refresh
        if vk == 0x74 {
            self.refresh_tab_data();
            self.sync_port_collection();
            if let Some(collector) = &self.collector {
                collector.refresh();
            }
            if let Some(ui) = &mut self.ui {
                ui.show_toast("已请求刷新");
            }
            self.detail_request = None;
            self.refresh_selected_detail();
            self.ensure_animating(hwnd);
            invalidate(hwnd);
            return;
        }

        let search_focused = self
            .ui
            .as_ref()
            .is_some_and(|u| u.is_input_focused(FocusedInput::Search));
        if search_focused {
            if vk == 0x0D {
                let query = self.state.search_query.trim().to_owned();
                if query.starts_with(':') {
                    let matches = self.state.matching_process_instances();
                    self.state.mode = ViewMode::Pro;
                    self.state.selected_process = None;
                    let target = match matches.as_slice() {
                        [row]
                            if self.state.is_process_live((row.pid, row.create_time))
                                && self.state.reveal_process(row.pid) =>
                        {
                            Some(row.pid)
                        }
                        _ => None,
                    };
                    if let Some(ui) = &mut self.ui {
                        ui.set_active_tab(ActiveTab::Processes);
                        ui.clear_text_focus();
                        ui.drawer_open = target.is_some();
                        if let Some(pid) = target {
                            ui.scroll_to_pid(&self.state, pid);
                        } else if matches.len() > 1 {
                            for row in &matches {
                                self.state.collapsed_categories[row.category.index()] = false;
                            }
                            self.state.tree_view = false;
                            ui.reset_scroll();
                            ui.show_toast("多个进程匹配，请选择具体实例");
                        } else {
                            ui.show_toast("未找到匹配的端口进程");
                        }
                    }
                    self.refresh_selected_detail();
                } else if !query.is_empty()
                    && let Some(ui) = &mut self.ui
                {
                    if ui.active_tab != ActiveTab::Processes {
                        ui.set_active_tab(ActiveTab::Processes);
                    }
                    ui.clear_text_focus();
                }
                self.sync_caret_timer(hwnd, false);
                self.ensure_animating(hwnd);
                invalidate(hwnd);
            } else if vk == 0x2E {
                if let Some(ui) = &mut self.ui {
                    ui.delete_forward_search(&mut self.state.search_query);
                }
                self.clear_selection_if_hidden();
                self.sync_caret_timer(hwnd, true);
                invalidate(hwnd);
            } else if matches!(vk, 0x23 | 0x24 | 0x25 | 0x27)
                && let Some(ui) = &mut self.ui
            {
                let shift = is_shift_down();
                ui.move_search_caret(&self.state.search_query, vk, ctrl, shift);
                self.sync_caret_timer(hwnd, true);
                invalidate(hwnd);
            }
            return;
        }

        let active_tab = self.ui.as_ref().map(|u| u.active_tab);
        if matches!(vk, 0x21..=0x24) && !self.ui.as_ref().is_some_and(|u| u.any_overlay_open()) {
            let total = 0;
            let moved = self.ui.as_mut().is_some_and(|ui| match vk {
                0x21 => ui.scroll_by_page(-1.0, total),
                0x22 => ui.scroll_by_page(1.0, total),
                0x24 => ui.scroll_to_edge(false, total),
                _ => ui.scroll_to_edge(true, total),
            });
            if moved {
                self.ensure_animating(hwnd);
                invalidate(hwnd);
            }
            return;
        }
        if active_tab == Some(ActiveTab::Processes) {
            match vk {
                // Up / Down arrow selection
                0x26 | 0x28 => {
                    if let Some((next_idx, (pid, created))) = self
                        .ui
                        .as_mut()
                        .and_then(|ui| ui.adjacent_process(&self.state, vk == 0x26))
                    {
                        self.state.select_process_instance(pid, created);
                        self.refresh_selected_detail();
                        if let Some(ui) = &mut self.ui {
                            ui.ensure_row_visible(next_idx);
                        }
                        self.ensure_animating(hwnd);
                        invalidate(hwnd);
                    }
                }
                // Enter: expand/collapse group or open Pro inspector
                0x0D => {
                    if let Some(identity @ (pid, _)) = self.state.selected_process {
                        if !self.is_pid_visible(pid) {
                            self.clear_selection_if_hidden();
                            return;
                        }
                        let items = self.state.visible_process_items();
                        if let Some(item) = items
                            .iter()
                            .find(|i| i.focus_key(self.state.mode) == Some(identity))
                            && item.has_children
                        {
                            if self.state.mode == ViewMode::Pro && self.state.tree_view {
                                self.state.toggle_tree_node(pid);
                            } else {
                                self.state.toggle_group_expanded(&item.row.name);
                            }
                            self.ensure_animating(hwnd);
                            invalidate(hwnd);
                            return;
                        }
                        self.state.mode = ViewMode::Pro;
                        if let Some(ui) = &mut self.ui {
                            ui.drawer_open = true;
                            ui.set_active_tab(ActiveTab::Processes);
                        }
                        self.refresh_selected_detail();
                        self.ensure_animating(hwnd);
                        invalidate(hwnd);
                    }
                }
                // Delete: terminate selected process
                0x2E => {
                    if let Some((pid, created)) = self.state.selected_process {
                        if self.is_pid_visible(pid) {
                            actions::dispatch(self, hwnd, &UiAction::EndProcessPid(pid, created));
                        } else {
                            self.clear_selection_if_hidden();
                        }
                        self.ensure_animating(hwnd);
                        invalidate(hwnd);
                    }
                }
                _ => {}
            }
        }
    }

    fn on_get_object(
        &mut self,
        hwnd: HWND,
        wp: windows::Win32::Foundation::WPARAM,
        lp: windows::Win32::Foundation::LPARAM,
    ) -> Option<windows::Win32::Foundation::LRESULT> {
        self.ui.as_mut()?.uia_object(hwnd, wp, lp, &self.state)
    }

    fn on_char(&mut self, hwnd: HWND, ch: char) {
        if self
            .ui
            .as_mut()
            .is_some_and(|ui| ui.swallow_overlay_char(ch))
        {
            return;
        }
        if self.ui.as_ref().is_some_and(|ui| ui.hotkey_recording) {
            return;
        }
        if ch.is_control() && ch != '\u{8}' {
            return;
        }
        if self.ui.as_ref().is_some_and(|u| {
            u.close_modal_open
                || u.visible_message().is_some()
                || u.is_context_menu_open()
                || u.col_menu_open
        }) {
            return;
        }
        let changed = if ch == '\u{8}' {
            self.pop_char_focused_text()
        } else if !ch.is_control() {
            self.insert_char_focused_text(ch)
        } else {
            false
        };
        if changed {
            if self
                .ui
                .as_ref()
                .is_some_and(|u| u.is_input_focused(FocusedInput::Search))
            {
                self.clear_selection_if_hidden();
            }
            self.sync_caret_timer(hwnd, true);
            invalidate(hwnd);
        }
    }

    fn on_timer(&mut self, hwnd: HWND) {
        let (keep_going, dirty) = self
            .ui
            .as_mut()
            .map_or((false, false), |ui| ui.tick_animations(&self.state));
        if !keep_going {
            self.animating = false;
            set_animation_timer(hwnd, false);
        }
        if dirty {
            invalidate(hwnd);
        }
    }

    fn on_files_dropped(&mut self, _hwnd: HWND, _paths: Vec<String>) {}

    #[inline(never)]
    fn on_snapshot_ready(&mut self, hwnd: HWND) {
        if self.icon_ready.lock().is_ok_and(|icons| !icons.is_empty()) {
            self.on_icon_ready(hwnd);
        }
        let mut dirty = false;
        if let Some(command) = self
            .launched_command
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            && let Some(ui) = &mut self.ui
            && ui.run_input == command
        {
            ui.run_input.clear();
        }
        let clean_reports = self
            .pending_clean
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default();
        for (trigger, report) in clean_reports {
            self.record_memory_clean(trigger, &report);
            // SAFETY: hwnd is the live main window; these queries do not change visibility.
            if trigger == "浮窗"
                && let Some(ui) = &mut self.ui
            {
                ui.show_toast(report.message);
            }
            dirty = true;
        }
        let refresh = self
            .pending_services
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .is_some();
        if refresh {
            self.refresh_tab_data();
        }
        let pending = self
            .pending_clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ready
            .take();
        if let Some((ticket, text)) = pending {
            dirty |= self.finish_copy(hwnd, ticket, &text, "已复制文件 SHA-256");
        }
        if let Some(ui) = &mut self.ui
            && std::mem::take(&mut self.pill_shared.borrow_mut().settings_save_failed)
        {
            ui.queue_alert("设置未能保存，当前改动仅本次有效。可在设置页重试或导出备份".to_owned());
            dirty = true;
        }
        if let Some(ui) = &mut self.ui {
            let mut results = std::mem::take(
                &mut self
                    .pending_toast
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .ready,
            );
            let n = results.len();
            while let Some(mut msg) = results.pop_front() {
                if n > 1 && results.is_empty() {
                    msg.push_str(&format!(" · 本批 {n} 项，按 F8 查看"));
                }
                ui.show_toast(msg);
            }
            if n > 0 {
                dirty = true;
                self.ensure_animating(hwnd);
            }
        }
        let copy_path = self.copy_path_worker.as_ref().and_then(QueryWorker::take);
        if let Some((ticket, path)) = copy_path {
            dirty |= self.finish_copy(hwnd, ticket, &path, "已复制进程路径");
        }
        if let Some((pid, created, page, trust)) =
            self.trust_worker.as_ref().and_then(QueryWorker::take)
            && self
                .detail_request
                .is_some_and(|key| (key.0, key.1, key.3) == (pid, created, page))
            && let Some(ui) = &mut self.ui
            && ui.active_tab == ActiveTab::Processes
            && ui.drawer_open
            && ui.page_generation == page
            && self.state.selected_process == Some((pid, created))
        {
            dirty = true;
            if let Some(trust) = trust {
                ui.selected_trust = Some((pid, trust));
            } else {
                ui.selected_trust = None;
            }
        }
        if let Some(result) = self.detail_worker.as_ref().and_then(QueryWorker::take) {
            let key = (result.pid, result.create_time, result.tab, result.page);
            if self.detail_request == Some(key)
                && self.state.selected_process == Some((result.pid, result.create_time))
                && self.state.mode == ViewMode::Pro
                && let Some(ui) = &mut self.ui
                && ui.active_tab == ActiveTab::Processes
                && ui.drawer_open
                && ui.page_generation == result.page
                && self.state.drawer_tab == result.tab
            {
                dirty = true;
                self.detail_in_flight = false;
                ui.detail_loading = false;
                ui.detail_notice = self.detail_retry.observed(result.issue);
                if result.exited {
                    ui.detail_notice = Some("目标进程已退出");
                    ui.handles_notice = None;
                    self.handles_in_flight = None;
                    self.detail_request = None;
                    ui.selected_detail = None;
                    ui.selected_env = None;
                    ui.selected_threads.clear();
                    ui.selected_handles.clear();
                    ui.selected_modules.clear();
                    ui.selected_trust = None;
                    ui.show_toast("目标进程已退出，无法读取详情");
                } else {
                    ui.selected_detail = result.detail;
                    ui.selected_env = result.env;
                    ui.selected_threads = result.threads;
                    ui.selected_modules = result.modules;
                }
            }
        }
        if let Some((pid, created, page, handles_res)) =
            self.handles_worker.as_ref().and_then(QueryWorker::take)
            && self
                .detail_request
                .is_some_and(|key| (key.0, key.1, key.3) == (pid, created, page))
            && self.handles_in_flight == Some((pid, created, page))
            && self.state.selected_process == Some((pid, created))
            && self.state.mode == ViewMode::Pro
            && let Some(ui) = &mut self.ui
            && ui.active_tab == ActiveTab::Processes
            && ui.drawer_open
            && ui.page_generation == page
            && self.state.drawer_tab == DrawerTab::ThreadsHandles
        {
            dirty = true;
            self.handles_in_flight = None;
            ui.handles_notice = self
                .handles_retry
                .observed(handles_res.as_ref().err().map(ReadIssue::from_error));
            match handles_res {
                Ok(handles) => {
                    ui.selected_handles = handles;
                }
                Err(CoreError::NotFound) => {
                    self.detail_request = None;
                    self.detail_in_flight = false;
                    ui.detail_loading = false;
                    ui.selected_detail = None;
                    ui.selected_env = None;
                    ui.selected_threads.clear();
                    ui.selected_handles.clear();
                    ui.selected_modules.clear();
                    ui.selected_trust = None;
                    ui.detail_notice = Some("目标进程已退出");
                    ui.handles_notice = None;
                    ui.show_toast("目标进程已退出，无法读取详情");
                }
                Err(_) => ui.selected_handles.clear(),
            }
        }
        if let Some((page, result)) = self.tab_worker.as_ref().and_then(QueryWorker::take)
            && let Some(ui) = &mut self.ui
            && page == ui.page_generation
        {
            dirty = true;
            match result {
                Ok(items) if ui.active_tab == ActiveTab::Startup => ui.set_startups(items),
                Err(e) => ui.show_toast(actions::fmt_err("读取页面数据失败", &e)),
                _ => {}
            }
        }
        while let Ok(result) = self.maintenance_ready.try_recv() {
            if let MaintenanceResult::Alert(alert, timestamp) = &result {
                self.state
                    .leak_detector
                    .observe_rule_alert(*alert, *timestamp);
            }
            if let MaintenanceResult::SettingsSaved(revision, ok) = &result {
                let mut shared = self.pill_shared.borrow_mut();
                shared.acknowledge_settings(*revision, *ok);
                if shared.settings_save_failed
                    && let Some(ui) = &mut self.ui
                {
                    shared.settings_save_failed = false;
                    ui.queue_alert("设置未能保存，可在设置页重试或导出备份".to_owned());
                }
                dirty = true;
            }
            if let MaintenanceResult::RulesSaved(rules, result) = &result {
                acknowledge_rules(&mut self.unsaved_rules, rules, result);
            }
            if let Some(ui) = &mut self.ui {
                match result {
                    MaintenanceResult::HistoryWarning(message) => {
                        dirty = true;
                        ui.show_toast(message);
                    }
                    MaintenanceResult::RulesSaved(_, Err(_)) => {
                        dirty = true;
                        ui.show_toast("规则未能保存，退出时将重试");
                    }
                    MaintenanceResult::History(page, points)
                        if ui.active_tab == ActiveTab::Performance
                            && ui.active_metric == velt_ui::PerfMetric::History
                            && page == ui.page_generation =>
                    {
                        dirty = true;
                        ui.set_history(points);
                    }
                    _ => {}
                }
            }
        }
        if let Some(snap) = self.shared.take() {
            let cpu = snap.summary.cpu_rate();
            let mem_pct = if snap.summary.memory_total_bytes == 0 {
                0.0
            } else {
                (snap.summary.memory_used_bytes as f64 / snap.summary.memory_total_bytes as f64
                    * 100.0) as f32
            };
            self.state.leak_detector.set_rules(&self.rules);
            self.state.apply_snapshot(snap.clone());
            self.ai_source.publish_arc(snap.clone());
            self.retry_window_pick(hwnd);
            dirty = true;
            if self
                .ui
                .as_ref()
                .is_some_and(|ui| ui.active_tab == ActiveTab::Models)
                && let Some(ai) = self.ai_shared.load()
                && let Some(ui) = &mut self.ui
            {
                ui.ai = Some(ai);
            }
            if self
                .ai_confirm
                .as_ref()
                .is_some_and(|(_, at)| at.elapsed().as_secs() >= 5)
            {
                self.ai_confirm = None;
                if let Some(ui) = &mut self.ui {
                    ui.ai_armed = None;
                }
            }
            let mut spark_full = [0.0f32; 60];
            let vals = self.state.cpu_history.copy_values(&mut spark_full);
            let mut cpu_spark = [0.0f32; 16];
            let start = vals.len().saturating_sub(16);
            let slice = &vals[start..];
            let offset = 16 - slice.len();
            cpu_spark[offset..].copy_from_slice(slice);

            if let Some(tx) = &self.maintenance {
                tx.send(Maintenance::Snapshot(snap.clone(), self.rules.clone()));
            }
            if let Some(ui) = &mut self.ui
                && matches!(ui.active_tab, ActiveTab::Performance | ActiveTab::Settings)
            {
                refresh_memory_overview(ui, &self.state);
            }
            {
                let mut st = self.pill_shared.borrow_mut();
                st.cpu_pct = cpu;
                st.mem_pct = mem_pct;
                st.mem_used_bytes = snap.summary.memory_used_bytes;
                st.apply_network_sample(&snap.summary);
                st.cpu_spark = cpu_spark;
                st.gpu_pct = if snap.summary.telemetry_pending || snap.summary.gpu_name.is_empty() {
                    None
                } else {
                    Some(snap.summary.gpu_utilization_percent)
                };
                st.npu_pct = snap.summary.npus.first().map(|n| n.utilization_percent);
                st.temp_celsius = snap.summary.gpus.first().and_then(|g| g.temp_celsius);
                st.disk_pct =
                    if snap.summary.telemetry_pending || !snap.summary.disk_active_available {
                        None
                    } else {
                        Some(snap.summary.disk_active_percent)
                    };
                if let Some(ui) = &self.ui {
                    st.theme = ui.theme;
                }
            }
            let (pill_enabled, pill_hwnd) = {
                let st = self.pill_shared.borrow();
                (st.settings.floating_pill_enabled, st.pill_hwnd)
            };
            if let Some(ui) = &mut self.ui {
                ui.floating_pill_enabled = pill_enabled;
            }
            if pill_enabled && pill_hwnd.is_some() {
                sync_pills_layout(&self.pill_shared);
            }
            if self.state.mode == ViewMode::Pro {
                self.refresh_selected_detail();
            }
        }
        if let Some(res) = self.wait_worker.as_ref().and_then(QueryWorker::take)
            && let Some(ui) = &mut self.ui
        {
            dirty = true;
            let _ = (res, ui);
        }
        let (fs_throttle, fs_silence, base_interval_ms, fs_active) = {
            let st = self.pill_shared.borrow();
            let peer = st.pill_hwnd.unwrap_or(hwnd);
            let fs = (st.settings.fullscreen_throttle_sampling
                || st.settings.fullscreen_silence_alerts)
                && is_foreground_fullscreen(hwnd, peer);
            (
                st.settings.fullscreen_throttle_sampling,
                st.settings.fullscreen_silence_alerts,
                st.settings.sample_interval_ms,
                fs,
            )
        };
        if fs_throttle && fs_active && !self.fullscreen_throttled {
            self.fullscreen_throttled = true;
            self.restart_collector(base_interval_ms.max(2000));
        } else if self.fullscreen_throttled && (!fs_throttle || !fs_active) {
            self.fullscreen_throttled = false;
            self.restart_collector(base_interval_ms);
        }
        if let Some(ui) = &mut self.ui {
            ui.sync_anomaly_notifications(&self.state.leak_detector);
        }
        while let Some(event) = self.state.leak_detector.pop_event() {
            if let Some(ui) = &mut self.ui {
                if event.transition == velt_state::AnomalyTransition::Activated
                    && !(fs_silence && fs_active)
                    && self
                        .state
                        .leak_detector
                        .alerts_for(event.anomaly.key)
                        .any(|a| {
                            a.kind == event.anomaly.kind
                                && a.since_ms == event.anomaly.since_ms
                                && !a.muted
                        })
                {
                    ui.queue_anomaly_alert(event);
                } else if !self
                    .state
                    .leak_detector
                    .alerts_for(event.anomaly.key)
                    .any(|a| !a.muted)
                {
                    ui.dismiss_anomaly_notifications(event.anomaly.key);
                }
            }
            dirty = true;
        }
        // SAFETY: visibility queries only inspect the live main window.
        if dirty && unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() } {
            self.ensure_animating(hwnd);
            invalidate(hwnd);
        }
    }

    fn on_hidden_to_tray(&mut self) {
        self.animating = false;
        self.caret_timer_on = false;
        if let Some(hwnd) = self.hwnd {
            set_animation_timer(hwnd, false);
            set_caret_timer(hwnd, false);
        }
        if let Some(tx) = &self.maintenance {
            tx.send(Maintenance::History(None));
        }
        if self.pill_shared.borrow().settings.trim_on_tray_hide {
            if let Some(ui) = &mut self.ui {
                ui.trim_for_tray_hide();
            }
            std::thread::spawn(Box::new(|| {
                let _ = trim_current_working_set();
            }) as Box<dyn FnOnce() + Send>);
        } else if let Some(ui) = &mut self.ui {
            ui.clear_history();
        }
    }

    fn on_shown_from_tray(&mut self, _hwnd: HWND) {
        self.sync_history_subscription();
    }

    fn on_window_destroying(&mut self) {
        if let Some(collector) = &self.collector {
            collector.request_stop();
        }
    }

    fn on_close_requested(&mut self, _hwnd: HWND) -> bool {
        true
    }

    fn is_drag_region(&self, x: f32, y: f32) -> bool {
        self.ui.as_ref().is_some_and(|u| u.is_drag_region(x, y))
    }

    fn cursor_at(&self, x: f32, y: f32) -> CursorKind {
        if self.window_spy_active {
            return CursorKind::Cross;
        }
        let Some(ui) = &self.ui else {
            return CursorKind::Arrow;
        };
        if ui.is_resize_hover(x, y) {
            CursorKind::SizeWE
        } else if ui.is_text_input_at(x, y) {
            CursorKind::IBeam
        } else if ui.hit_test(x, y) != UiAction::None {
            CursorKind::Hand
        } else {
            CursorKind::Arrow
        }
    }

    fn on_icon_ready(&mut self, hwnd: HWND) {
        let ready: Vec<(String, Option<IconPixels>)> = self
            .icon_ready
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        if ready.is_empty() {
            return;
        }
        if let Some(ui) = &mut self.ui {
            for (path, pixels) in ready {
                self.icon_queued.remove(&path.to_ascii_lowercase());
                ui.accept_icon(&path, pixels);
            }
        }
        invalidate(hwnd);
    }

    fn ime_position(&self) -> Option<(f32, f32)> {
        self.ui.as_ref().and_then(|u| u.ime_position())
    }

    fn tray_menu_state(&self) -> TrayMenuState {
        let st = self.pill_shared.borrow();
        TrayMenuState {
            pill_enabled: st.settings.floating_pill_enabled,
            always_on_top: st.settings.always_on_top,
            is_elevated: self.ui.as_ref().is_some_and(|u| u.is_elevated),
        }
    }

    #[inline(never)]
    fn on_tray_right_click(&mut self, hwnd: HWND) {
        let (theme, cpu, mem, pill_enabled, always_on_top) = {
            let st = self.pill_shared.borrow();
            (
                st.theme,
                st.cpu_pct,
                st.mem_pct,
                st.settings.floating_pill_enabled,
                st.settings.always_on_top,
            )
        };
        let top_procs: Vec<(u32, String, f32)> = self
            .state
            .latest
            .as_ref()
            .map(|snap| {
                let mut list: Vec<(u32, String, f32)> = snap
                    .processes
                    .iter()
                    .filter(|p| p.pid != 0)
                    .map(|p| {
                        let raw = p.name.as_str();
                        let name = if raw.chars().count() > 14 {
                            let short: String = raw.chars().take(13).collect();
                            format!("{short}…")
                        } else {
                            raw.to_owned()
                        };
                        (p.pid, name, p.cpu_percent)
                    })
                    .collect();
                list.sort_unstable_by(|a, b| b.2.total_cmp(&a.2));
                list.truncate(3);
                list
            })
            .unwrap_or_default();

        let mut entries = vec![PopupMenuEntry::Header(format!(
            "Velvet Light · CPU {cpu} · MEM {mem:.0}%",
            cpu = cpu_label(cpu),
            mem = Fixed::new(mem)
        ))];
        for (idx, (_, name, proc_cpu)) in top_procs.iter().enumerate() {
            entries.push(PopupMenuEntry::Action {
                id: 101 + idx,
                label: format!("{name}  {proc_cpu:.1}%", proc_cpu = Fixed::new(*proc_cpu)),
                checked: false,
                danger: false,
            });
        }
        if !top_procs.is_empty() {
            entries.push(PopupMenuEntry::Separator);
        }
        entries.extend([
            PopupMenuEntry::Action {
                id: 1,
                label: "打开 / 隐藏 Velt".to_owned(),
                checked: false,
                danger: false,
            },
            PopupMenuEntry::Action {
                id: 2,
                label: "桌面悬浮窗".to_owned(),
                checked: pill_enabled,
                danger: false,
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Action {
                id: 3,
                label: "温和清理内存".to_owned(),
                checked: false,
                danger: false,
            },
            PopupMenuEntry::Action {
                id: 4,
                label: "深度清理内存".to_owned(),
                checked: false,
                danger: false,
            },
            PopupMenuEntry::Action {
                id: 5,
                label: "刷新 DNS 缓存".to_owned(),
                checked: false,
                danger: false,
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Action {
                id: 7,
                label: "主窗口始终置顶".to_owned(),
                checked: always_on_top,
                danger: false,
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Action {
                id: 8,
                label: "退出 Velt".to_owned(),
                checked: false,
                danger: true,
            },
        ]);
        let Ok(view) = PopupMenuView::new(self.dpi, theme, entries, RenderPreference::Auto) else {
            return;
        };
        let lh = view.layout.height;
        let handler = AppPopupMenuHandler { view };
        let Some(cmd) = velt_win32::show_tray_popup_menu(hwnd, POPUP_MENU_WIDTH, lh, handler)
        else {
            return;
        };
        match cmd {
            101..=103 => {
                if let Some((pid, _, _)) = top_procs.get(cmd - 101) {
                    let pid = *pid;
                    restore_and_focus_window(hwnd);
                    if !self.state.reveal_process(pid) {
                        if let Some(ui) = &mut self.ui {
                            ui.show_toast("目标进程已退出或当前不可见");
                        }
                        invalidate(hwnd);
                        return;
                    }
                    if let Some(ui) = &mut self.ui {
                        ui.set_active_tab(ActiveTab::Processes);
                        ui.scroll_to_pid(&self.state, pid);
                    }
                    self.refresh_selected_detail();
                    invalidate(hwnd);
                }
            }
            1 => toggle_main_window_visibility(hwnd),
            2 => self.on_tray_menu_cmd(hwnd, TrayMenuCmd::ToggleFloatingPill),
            3 => self.on_tray_menu_cmd(hwnd, TrayMenuCmd::CleanMemoryGentle),
            4 => self.on_tray_menu_cmd(hwnd, TrayMenuCmd::CleanMemoryDeep),
            5 => self.on_tray_menu_cmd(hwnd, TrayMenuCmd::FlushDns),
            7 => self.on_tray_menu_cmd(hwnd, TrayMenuCmd::ToggleAlwaysOnTop),
            8 => force_close_window(hwnd),
            _ => {}
        }
    }

    fn on_tray_menu_cmd(&mut self, hwnd: HWND, cmd: TrayMenuCmd) {
        match cmd {
            TrayMenuCmd::ToggleFloatingPill => {
                let next = !self.pill_shared.borrow().settings.floating_pill_enabled;
                self.set_floating_pill_enabled(next);
            }
            TrayMenuCmd::CleanMemoryGentle => {
                self.run_memory_clean_with_trigger(MemoryCleanMode::Gentle, "托盘");
            }
            TrayMenuCmd::CleanMemoryDeep => {
                self.run_memory_clean_with_trigger(MemoryCleanMode::Deep, "托盘");
            }
            TrayMenuCmd::FlushDns => self.run_flush_dns(),
            TrayMenuCmd::ToggleAlwaysOnTop => {
                let next = {
                    let mut st = self.pill_shared.borrow_mut();
                    st.settings.always_on_top = !st.settings.always_on_top;
                    st.save_settings();
                    st.settings.always_on_top
                };
                set_window_topmost(hwnd, next);
                if let Some(ui) = &mut self.ui {
                    ui.always_on_top = next;
                }
                invalidate(hwnd);
            }
            TrayMenuCmd::RestartElevated => {
                if !self.request_elevated_takeover(Some(hwnd))
                    && let Some(ui) = &mut self.ui
                {
                    ui.show_toast("已取消或未能发起 UAC 提权");
                    invalidate(hwnd);
                }
            }
            TrayMenuCmd::ToggleMainWindow | TrayMenuCmd::Exit => {}
        }
    }
}

fn resolve_process_path(pid: u32, cached_path: String) -> String {
    if cached_path.is_empty() {
        inspect_process(pid)
            .map(|detail| detail.exe_path)
            .unwrap_or_default()
    } else {
        cached_path
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskmgrAction {
    Enable,
    Disable,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct LaunchArgs {
    ifeo_taskmgr: bool,
    no_elevate: bool,
    start_minimized: bool,
    takeover_pid: Option<u32>,
    bounds: Option<WindowBounds>,
    tab: Option<u8>,
    taskmgr: Option<TaskmgrAction>,
}

fn parse_bounds(spec: &str) -> Option<WindowBounds> {
    let mut parts = spec.split(',');
    let x = parts.next()?.trim().parse::<i32>().ok()?;
    let y = parts.next()?.trim().parse::<i32>().ok()?;
    let w = parts.next()?.trim().parse::<i32>().ok()?;
    let h = parts.next()?.trim().parse::<i32>().ok()?;
    let maximized = match parts.next()?.trim() {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    let dpi = match parts.next() {
        Some(value) => value
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|value| (48..=960).contains(value))?,
        None => 0,
    };
    if parts.next().is_some() || w <= 0 || h <= 0 || w > 131072 || h > 131072 {
        return None;
    }
    Some(WindowBounds {
        dpi,
        x,
        y,
        w,
        h,
        maximized,
    })
}

fn parse_launch_args<I: IntoIterator<Item = String>>(args: I) -> Result<LaunchArgs, &'static str> {
    let mut out = LaunchArgs::default();
    let mut seen = HashSet::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let flag = arg.to_ascii_lowercase();
        if !seen.insert(flag.clone()) {
            return Err("启动参数重复");
        }
        let mut value = || {
            iter.next()
                .filter(|v| !v.trim().is_empty() && !v.starts_with("--"))
                .ok_or("启动参数缺少值")
        };
        match flag.as_str() {
            // IFEO appends the native task manager path and its own arguments;
            // everything after this flag is owned by Windows, not by Velt.
            "--ifeo-taskmgr" => {
                out.ifeo_taskmgr = true;
                break;
            }
            "--no-elevate" => out.no_elevate = true,
            "--minimized" => out.start_minimized = true,
            "--enable-taskmgr" => out.taskmgr = Some(TaskmgrAction::Enable),
            "--disable-taskmgr" | "--recover-taskmgr" => out.taskmgr = Some(TaskmgrAction::Disable),
            "--takeover-pid" => {
                out.takeover_pid = Some(
                    value()?
                        .trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|pid| *pid > 0 && *pid != std::process::id())
                        .ok_or("接管进程号无效")?,
                )
            }
            "--bounds" => out.bounds = Some(parse_bounds(&value()?).ok_or("窗口位置或尺寸无效")?),
            "--tab" => {
                out.tab = Some(
                    value()?
                        .trim()
                        .parse::<u8>()
                        .ok()
                        .filter(|idx| ActiveTab::from_nav_index(*idx).nav_index() == *idx as usize)
                        .ok_or("页签编号无效")?,
                )
            }
            _ => return Err("不支持的启动选项"),
        }
    }
    Ok(out)
}

#[derive(Debug, PartialEq, Eq)]
enum LaunchUnavailable {
    LockFailed(String),
    AlreadyRunning,
    TakeoverFailed,
}

/// No persistent work, update requests or elevation before successful handoff.
/// Retain the guard until the initial process either continues or hands off.
fn with_start_guard<G, T>(
    launch: &LaunchArgs,
    acquire: impl FnOnce() -> Result<Option<G>, String>,
    takeover: impl FnOnce(u32) -> Option<G>,
    initialize: impl FnOnce(G) -> T,
) -> Result<T, LaunchUnavailable> {
    let guard = match launch.takeover_pid {
        Some(pid) => takeover(pid).ok_or(LaunchUnavailable::TakeoverFailed)?,
        None => acquire()
            .map_err(LaunchUnavailable::LockFailed)?
            .ok_or(LaunchUnavailable::AlreadyRunning)?,
    };
    Ok(initialize(guard))
}

fn report_startup_error(error: impl std::fmt::Display) {
    show_message_box("Velvet Light 启动失败", &error.to_string(), true);
}

fn format_takeover_args(
    old_pid: u32,
    bounds: Option<WindowBounds>,
    tab: u8,
    minimized: bool,
) -> String {
    let mut args = actions::fmt_u64("--takeover-pid ", old_pid as u64, "");
    if let Some(b) = bounds {
        let max_flag = u8::from(b.maximized);
        args.push_str(&format!(
            " --bounds {},{},{},{},{}",
            b.x, b.y, b.w, b.h, max_flag
        ));
        if b.dpi > 0 {
            args.push_str(&format!(",{}", b.dpi));
        }
    }
    args.push_str(&actions::fmt_u64(
        " --tab ",
        ActiveTab::from_nav_index(tab).nav_index() as u64,
        "",
    ));
    if minimized {
        args.push_str(" --minimized");
    }
    args
}

fn run_taskmgr_helper(action: TaskmgrAction) -> std::process::ExitCode {
    use std::process::ExitCode;
    let Ok(exe) = std::env::current_exe() else {
        show_message_box(
            "Velvet Light",
            "无法定位当前程序，未修改任务管理器接管。",
            true,
        );
        return ExitCode::FAILURE;
    };
    let result = match action {
        TaskmgrAction::Enable => set_taskmgr_takeover(&exe),
        TaskmgrAction::Disable => clear_taskmgr_takeover(&exe),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            show_message_box(
                "Velvet Light",
                &format!("更新任务管理器接管失败：{error}。请确认已允许管理员授权。"),
                true,
            );
            ExitCode::FAILURE
        }
    }
}

fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if args.len() == 1 && matches!(args[0].to_str(), Some("--help" | "-h" | "/?")) {
        show_message_box(
            "Velvet Light 启动选项",
            "velt.exe [--minimized] [--no-elevate] [--tab 0-4]\n接管任务管理器：velt.exe --enable-taskmgr\n恢复系统任务管理器：velt.exe --disable-taskmgr",
            false,
        );
        return ExitCode::SUCCESS;
    }
    let Some(args) = args
        .into_iter()
        .map(|s| s.into_string().ok())
        .collect::<Option<Vec<_>>>()
    else {
        show_message_box("Velvet Light", "启动参数包含无法解析的字符", true);
        return ExitCode::from(2);
    };
    let launch = match parse_launch_args(args) {
        Ok(args) => args,
        Err(message) => {
            show_message_box("Velvet Light 启动参数错误", message, true);
            return ExitCode::from(2);
        }
    };
    init_dpi_awareness();

    if let Some(action) = launch.taskmgr {
        return run_taskmgr_helper(action);
    }

    let start_minimized = launch.start_minimized;
    let (instance_guard, start_minimized) = match with_start_guard(
        &launch,
        acquire_single_instance_checked,
        close_and_wait_takeover,
        |guard| {
            sync_run_at_startup_if_needed();
            (guard, start_minimized)
        },
    ) {
        Ok(start) => start,
        Err(LaunchUnavailable::AlreadyRunning) => {
            if !start_minimized && !activate_existing_instance() {
                show_message_box(
                    "Velvet Light",
                    "已有实例未确认激活，请等待它启动后重试。",
                    true,
                );
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        Err(LaunchUnavailable::LockFailed(error)) => {
            show_message_box(
                "Velvet Light",
                &format!("无法取得单实例锁：{error}。未修改任何启动设置。"),
                true,
            );
            return ExitCode::FAILURE;
        }
        Err(LaunchUnavailable::TakeoverFailed) => {
            show_message_box(
                "Velvet Light",
                "接管未完成，未修改启动设置。请稍后重试。",
                true,
            );
            return ExitCode::FAILURE;
        }
    };

    let mut config = WindowConfig {
        start_minimized,
        tray_icon: false,
        ..WindowConfig::default()
    };
    if let Some(b) = launch.bounds {
        config.x = Some(b.x);
        config.y = Some(b.y);
        config.source_dpi = Some(b.dpi);
        config.width = b.w;
        config.height = b.h;
        config.maximized = b.maximized;
    }

    let mut app = VeltApp::new(None, launch.tab, Some(instance_guard));
    app.start_minimized = start_minimized;
    if let Err(error) = run_window(config, app) {
        report_startup_error(error);
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    // A hidden, test-owned HWND exercises production painting, hit-testing
    // and WindowHandler callbacks. No startup path, worker, single-instance
    // guard, preferences, system clipboard or external tasks are involved.
    struct InputWindow(HWND);

    impl Drop for InputWindow {
        fn drop(&mut self) {
            set_caret_timer(self.0, false);
            set_animation_timer(self.0, false);
            // SAFETY: Only the window created and owned by this test is closed.
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
            }
        }
    }

    fn input_window() -> windows::core::Result<(VeltApp, InputWindow)> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_POPUP};
        let mut app = VeltApp::new_with_environment(None, None, None, None);
        app.input_probe = Some(InputProbe::default());
        let mut ui = VeltUi::new(96)?;
        ui.resize(1000, 720, 96);
        app.ui = Some(ui);
        app.state
            .apply_snapshot(Arc::new(velt_core::SystemSnapshot {
                timestamp_ms: 1000,
                summary: Default::default(),
                processes: vec![
                    make_proc(1001, "alpha.exe", velt_core::ProcessCategory::App),
                    make_proc(1002, "beta.exe", velt_core::ProcessCategory::App),
                ],
                ports: [1001, 1002]
                    .map(|pid| velt_core::ListeningPort {
                        protocol: velt_core::PortProtocol::Tcp,
                        local_addr: "127.0.0.1".to_owned(),
                        local_port: 8080,
                        pid,
                        process_name: format!("sample-{pid}"),
                        state: "LISTENING",
                    })
                    .into(),
            }));
        // SAFETY: STATIC is a system class. WS_POPUP without WS_VISIBLE;
        // no message loop, global registration or foreground activation.
        let window = InputWindow(unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Velt isolated input checks"),
                WS_POPUP,
                0,
                0,
                1000,
                720,
                None,
                None,
                None,
                None,
            )?
        });
        Ok((app, window))
    }

    fn key(app: &mut VeltApp, hwnd: HWND, vk: u16, ctrl: bool) {
        let modifiers = if ctrl {
            velt_core::HotkeyConfig::CTRL
        } else {
            0
        };
        if !app.on_shortcut_key(hwnd, vk, modifiers) {
            app.on_key_down(hwnd, vk, ctrl);
        }
        app.on_key_up(hwnd, vk, false);
    }

    fn make_proc(
        pid: u32,
        name: &str,
        category: velt_core::ProcessCategory,
    ) -> velt_core::ProcessSample {
        use velt_core::{ProcessGroup, ProcessSample};
        ProcessSample {
            pid,
            ppid: 4,
            name: name.to_owned(),
            group: ProcessGroup::Background,
            cpu_percent: 1.0,
            private_working_set: 1024,
            working_set_size: 0,
            disk_bytes_per_sec: 0,
            net_bps: 0,
            threads: 1,
            handles: 10,
            priority_base: 8,
            is_suspended: false,
            session_id: 1,
            commit_bytes: 1024,
            kernel_percent: 0.5,
            user_percent: 0.5,
            read_total_bytes: 0,
            write_total_bytes: 0,
            create_time: 100,
            exe_path: Arc::<str>::from(""),
            file_description: Arc::<str>::from(""),
            window_title: String::new(),
            subprocess_role: String::new(),
            semantic_tag: String::new(),
            user: Arc::<str>::from("user"),
            arch: "x64".to_owned(),
            integrity: "Medium".to_owned(),
            is_efficiency_mode: false,
            is_hung: false,
            has_visible_window: false,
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
        }
    }

    #[test]
    fn isolated_input_exited_rows_cannot_target_reused_or_hidden_instances()
    -> windows::core::Result<()> {
        use velt_core::ProcessCategory::App;
        let (mut app, window) = input_window()?;
        let hwnd = window.0;
        let mut replacement = make_proc(1001, "replacement.exe", App);
        replacement.create_time = 200;
        app.state
            .apply_snapshot(Arc::new(velt_core::SystemSnapshot {
                timestamp_ms: 1500,
                summary: Default::default(),
                processes: vec![replacement],
                ports: Vec::new(),
            }));
        assert_eq!(app.state.exited_rows.len(), 2);
        app.ui
            .as_mut()
            .unwrap()
            .set_active_tab(ActiveTab::Processes);
        for query in ["alpha", "beta", "unrelated"] {
            app.state.search_query = query.into();
            for (mode, tree, leaks) in [
                (ViewMode::Normal, false, false),
                (ViewMode::Pro, false, false),
                (ViewMode::Pro, true, false),
                (ViewMode::Normal, false, true),
            ] {
                app.state.mode = mode;
                app.state.tree_view = tree;
                app.state.leak_filter_only = leaks;
                let rows = app.state.visible_process_items();
                let expect_exit = !tree && !leaks && query != "unrelated";
                assert_eq!(rows.len(), usize::from(expect_exit));
                assert!(
                    rows.iter()
                        .all(|i| i.focus_key(mode).is_none() && i.row.name.starts_with(query))
                );
                let ui = app.ui.as_mut().unwrap();
                ui.paint(hwnd, &app.state);
                for y in 0..720 {
                    assert!(!matches!(
                        ui.hit_test(300.0, y as f32),
                        UiAction::SelectProcess(..)
                    ));
                }
                for vk in [0x26, 0x28] {
                    key(&mut app, hwnd, vk, false);
                    assert_eq!(app.state.selected_process, None);
                }
                for target in [(1001, 100), (1001, 200), (1002, 100)] {
                    app.state.selected_process = Some(target);
                    key(&mut app, hwnd, 0x2E, false);
                    assert_eq!(app.state.selected_process, None);
                    assert_eq!(app.input_probe.as_ref().unwrap().tasks, 0);
                }
            }
        }
        app.state.search_query.clear();
        app.state.leak_filter_only = false;
        key(&mut app, hwnd, 0x28, false);
        assert_eq!(app.state.selected_process, Some((1001, 200)));
        Ok(())
    }

    #[test]
    fn isolated_input_expanded_group_has_one_focus_stop_per_instance() -> windows::core::Result<()>
    {
        use velt_core::ProcessCategory::App;
        let (mut app, window) = input_window()?;
        app.ui
            .as_mut()
            .unwrap()
            .set_active_tab(ActiveTab::Processes);
        app.state.mode = ViewMode::Normal;
        app.state.sort = velt_state::SortColumn::Memory;
        app.state.sort_asc = false;
        app.state.toggle_group_expanded("worker.exe");
        for (first, second) in [(1001, 1002), (1002, 1001)] {
            let mut larger = make_proc(first, "worker.exe", App);
            larger.private_working_set = 4096;
            let mut smaller = make_proc(second, "worker.exe", App);
            smaller.private_working_set = 2048;
            app.state
                .apply_snapshot(Arc::new(velt_core::SystemSnapshot {
                    timestamp_ms: u64::from(first) + 1000,
                    summary: Default::default(),
                    processes: vec![larger, smaller, make_proc(1003, "other.exe", App)],
                    ports: Vec::new(),
                }));
            let keys: Vec<_> = app
                .state
                .visible_process_items()
                .iter()
                .filter_map(|i| i.focus_key(app.state.mode))
                .collect();
            assert_eq!(keys, [(first, 100), (second, 100), (1003, 100)]);
            app.state.selected_process = None;
            app.ui.as_mut().unwrap().paint(window.0, &app.state);
            for (vk, pid) in [
                (0x28, first),
                (0x28, second),
                (0x28, 1003),
                (0x26, second),
                (0x26, first),
            ] {
                key(&mut app, window.0, vk, false);
                assert_eq!(app.state.selected_process, Some((pid, 100)));
            }
            assert_eq!(app.input_probe.as_ref().unwrap().tasks, 0);
        }
        Ok(())
    }

    fn find_action(
        ui: &VeltUi,
        width: i32,
        height: i32,
        matches: impl Fn(&UiAction) -> bool,
    ) -> Option<(f32, f32, UiAction)> {
        for y in (0..height).step_by(6) {
            for x in (0..width).step_by(8) {
                let action = ui.hit_test(x as f32, y as f32);
                if matches(&action) {
                    return Some((x as f32, y as f32, action));
                }
            }
        }
        None
    }

    #[test]
    fn isolated_input_listener_rows_never_request_a_bulk_disconnect() -> windows::core::Result<()> {
        let (mut app, window) = input_window()?;
        let key = velt_ui::PortKey {
            protocol: velt_core::PortProtocol::Tcp,
            local_addr: Arc::from("127.0.0.1"),
            local_port: 8080,
            pid: 1001,
        };
        actions::dispatch(
            &mut app,
            window.0,
            &UiAction::DisconnectHunterTcp(Arc::new(key)),
        );
        assert_eq!(app.input_probe.as_ref().unwrap().tasks, 0);
        Ok(())
    }

    #[test]
    fn isolated_input_exit_layer_owns_all_keys_before_lower_dialogs() -> windows::core::Result<()> {
        let (mut app, window) = input_window()?;
        let hwnd = window.0;
        for layer in 0..2 {
            let ui = app.ui.as_mut().unwrap();
            ui.run_modal_open = layer == 0;
            ui.palette_open = layer == 1;
            ui.run_input = "sample-only".into();
            ui.palette_input = "theme light".into();
            ui.open_close_modal();
            ui.paint(hwnd, &app.state);
            for (vk, ctrl) in [
                (0x0D, false),
                (0x2e, false),
                (0x08, true),
                (b'K' as u16, true),
                (b'V' as u16, true),
            ] {
                key(&mut app, hwnd, vk, ctrl);
            }
            app.on_key_down(hwnd, 0x0D, false);
            app.on_char(hwnd, 'x');
            app.on_mouse_wheel(hwnd, 500.0, 300.0, -120.0);
            let ui = app.ui.as_ref().unwrap();
            assert!(ui.close_modal_open);
            assert_eq!(ui.run_modal_open, layer == 0);
            assert_eq!(ui.palette_open, layer == 1);
            assert_eq!(ui.run_input, "sample-only");
            assert_eq!(ui.palette_input, "theme light");
            assert_eq!(ui.palette_selected, 0);
            key(&mut app, hwnd, 0x1B, false);
            let ui = app.ui.as_ref().unwrap();
            assert!(!ui.close_modal_open);
            assert_eq!(ui.run_modal_open, layer == 0);
            assert_eq!(ui.palette_open, layer == 1);
            assert_eq!(app.input_probe.as_ref().unwrap().tasks, 0);
            assert!(app.input_probe.as_ref().unwrap().commands.is_empty());
        }
        Ok(())
    }

    #[test]
    fn isolated_input_paste_and_cut_preserve_selection_on_clipboard_failure()
    -> windows::core::Result<()> {
        let (mut app, window) = input_window()?;
        let hwnd = window.0;
        app.state.select_process(1001);
        key(&mut app, hwnd, b'F' as u16, true);
        app.input_probe.as_mut().unwrap().clipboard = Some("beta".into());
        key(&mut app, hwnd, b'V' as u16, true);
        assert_eq!(app.state.search_query, "beta");
        assert_eq!(app.state.selected_pid(), None);
        key(&mut app, hwnd, b'A' as u16, true);
        key(&mut app, hwnd, b'X' as u16, true);
        assert_eq!(app.state.search_query, "beta");
        assert_eq!(
            app.ui.as_ref().unwrap().search_selection_range(4),
            Some((0, 4))
        );
        app.input_probe.as_mut().unwrap().clipboard_writable = true;
        key(&mut app, hwnd, b'X' as u16, true);
        assert!(app.state.search_query.is_empty());
        assert_eq!(
            app.input_probe.as_ref().unwrap().clipboard.as_deref(),
            Some("beta")
        );
        Ok(())
    }

    #[test]
    fn settings_load_error_blocks_overwrite_and_cached_data_dir_persists() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("velt-settings-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("settings.json");
        std::fs::write(&path, "{ corrupt")?;

        let app = VeltApp::new_with_data_dir(None, None, None, Some(&dir));
        {
            let mut st = app.pill_shared.borrow_mut();
            assert!(st.settings_load_failed);
            st.save_settings();
        }
        assert_eq!(std::fs::read_to_string(&path)?, "{ corrupt");

        let updated = VeltSettings {
            sample_interval_ms: 2000,
            ..VeltSettings::default()
        };
        velt_core::save_settings_to(&path, &updated).unwrap();
        let outcome = velt_core::load_settings_checked_from(&path);
        {
            let mut st = app.pill_shared.borrow_mut();
            st.apply_loaded_settings(outcome);
            assert!(!st.settings_load_failed);
            st.settings.sample_interval_ms = 2000;
            st.save_settings();
        }
        let reloaded = velt_core::load_settings_from(&path);
        assert_eq!(reloaded.sample_interval_ms, 2000);
        std::fs::remove_dir_all(dir)
    }

    #[test]
    fn memory_overview_freezes_with_sampling_and_list_pause()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut ui = VeltUi::new(96)?;
        let mut state = AppState::new();
        let frozen = velt_core::MemoryOverview {
            phys_total_bytes: 123,
            ..Default::default()
        };
        ui.memory_overview = frozen;
        state.paused = true;
        refresh_memory_overview(&mut ui, &state);
        assert_eq!(ui.memory_overview, frozen);
        state.paused = false;
        state.ctrl_frozen = true;
        refresh_memory_overview(&mut ui, &state);
        assert_eq!(ui.memory_overview, frozen);
        state.ctrl_frozen = false;
        refresh_memory_overview(&mut ui, &state);
        assert!(ui.memory_overview.phys_total_bytes > 123);
        Ok(())
    }

    #[test]
    fn history_sampling_uses_elapsed_time_not_wall_clock() {
        let start = std::time::Instant::now();
        let mut last = None;
        assert!(history_sample_due(&mut last, start));
        assert!(!history_sample_due(
            &mut last,
            start + Duration::from_secs(59)
        ));
        assert!(history_sample_due(
            &mut last,
            start + Duration::from_secs(60)
        ));
        assert!(history_sample_due(
            &mut last,
            start + Duration::from_secs(120)
        ));
    }

    #[test]
    fn isolated_input_copy_tickets_ignore_stale_hashes_and_external_changes()
    -> windows::core::Result<()> {
        let (mut app, window) = input_window()?;
        let hwnd = window.0;
        let probe = app.input_probe.as_mut().unwrap();
        probe.clipboard_sequence = 1;
        probe.clipboard_writable = true;
        let old = app.begin_copy();
        actions::dispatch(&mut app, hwnd, &UiAction::CopyProcessNamePid(1001));
        app.pending_clipboard
            .lock()
            .unwrap()
            .finish(old, "old".into());
        app.on_snapshot_ready(hwnd);
        assert_eq!(
            app.input_probe.as_ref().unwrap().clipboard.as_deref(),
            Some("alpha.exe")
        );

        let first = app.begin_copy();
        let last = app.begin_copy();
        app.pending_clipboard
            .lock()
            .unwrap()
            .finish(last, "latest".into());
        app.pending_clipboard
            .lock()
            .unwrap()
            .finish(first, "old".into());
        app.on_snapshot_ready(hwnd);
        assert_eq!(
            app.input_probe.as_ref().unwrap().clipboard.as_deref(),
            Some("latest")
        );
        assert!(
            app.ui
                .as_ref()
                .unwrap()
                .status_toast
                .as_ref()
                .unwrap()
                .contains("已复制文件")
        );

        let before_external = app.begin_copy();
        let probe = app.input_probe.as_mut().unwrap();
        probe.clipboard_sequence += 1;
        probe.clipboard = Some("outside".into());
        app.pending_clipboard
            .lock()
            .unwrap()
            .finish(before_external, "late".into());
        app.on_snapshot_ready(hwnd);
        assert_eq!(
            app.input_probe.as_ref().unwrap().clipboard.as_deref(),
            Some("outside")
        );
        assert!(
            app.ui
                .as_ref()
                .unwrap()
                .status_toast
                .as_ref()
                .unwrap()
                .contains("未覆盖")
        );

        let denied = app.begin_copy();
        app.input_probe.as_mut().unwrap().clipboard_writable = false;
        app.pending_clipboard
            .lock()
            .unwrap()
            .finish(denied, "denied".into());
        app.on_snapshot_ready(hwnd);
        assert_eq!(
            app.input_probe.as_ref().unwrap().clipboard.as_deref(),
            Some("outside")
        );
        assert!(
            app.ui
                .as_ref()
                .unwrap()
                .status_toast
                .as_ref()
                .unwrap()
                .contains("复制失败")
        );
        assert!(!app.finish_copy(hwnd, old, "path", "success"));
        Ok(())
    }

    #[test]
    fn isolated_input_receipts_keep_both_results_before_a_single_wakeup()
    -> windows::core::Result<()> {
        let (mut app, window) = input_window()?;
        let (tx, rx) = std::sync::mpsc::channel();
        app.run_boxed_task(Box::new(move || {
            rx.recv().unwrap();
            "error:first".into()
        }));
        app.run_boxed_task(Box::new(|| "ok:second".into()));
        let wait_for = |n| {
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while app.pending_toast.lock().unwrap().ready.len() != n {
                assert!(std::time::Instant::now() < limit, "completion timeout");
                std::thread::yield_now();
            }
        };
        wait_for(1);
        tx.send(()).unwrap();
        wait_for(2);
        app.on_snapshot_ready(window.0);
        let ui = app.ui.as_mut().unwrap();
        ui.toggle_message_details();
        assert!(ui.visible_message().unwrap().contains("#1 · error:first"));
        ui.overlay_key(0x27, false);
        assert!(ui.visible_message().unwrap().contains("#2 · ok:second"));
        let mut q = ActionReceipts::default();
        for _ in 0..12 {
            let id = q.start().unwrap();
            q.finish(id, "error".into());
        }
        assert!(q.start().is_none());
        assert_eq!(q.ready.len(), 12);
        assert!(q.ready.pop_back().unwrap().contains("#12"));
        assert!(q.start().is_some());
        Ok(())
    }

    #[test]
    fn meter_fix_history_slot_and_menu_distinguish_unknown_from_idle() {
        let mut summary = velt_core::SystemSummary {
            telemetry_pending: true,
            ..Default::default()
        };
        let now = std::time::Instant::now();
        let mut last = None;
        assert_eq!(history_cpu_due(&summary, &mut last, now), None);
        summary.telemetry_pending = false;
        summary.cpu_pending = true;
        assert_eq!(history_cpu_due(&summary, &mut last, now), None);
        assert_eq!(last, None);
        assert_eq!(cpu_label(summary.cpu_rate()), "待采样");
        summary.cpu_pending = false;
        assert_eq!(cpu_label(summary.cpu_rate()), "0%");
        assert_eq!(history_cpu_due(&summary, &mut last, now), Some(0.0));
        assert_eq!(history_cpu_due(&summary, &mut last, now), None);
    }

    #[test]
    fn isolated_network_pill_drops_stale_values_then_accepts_real_zero() -> windows::core::Result<()>
    {
        use velt_core::{SampleStatus, SystemSummary};
        let (app, _window) = input_window()?;
        let mut pill = app.pill_shared.borrow_mut();
        let mut summary = SystemSummary {
            network_status: SampleStatus::Ready,
            net_rx_bytes_per_sec: 2048,
            net_tx_bytes_per_sec: 4096,
            ..Default::default()
        };
        pill.apply_network_sample(&summary);
        assert_eq!((pill.rx_bps, pill.tx_bps), (Some(2048), Some(4096)));
        summary.network_status = SampleStatus::Unavailable;
        pill.apply_network_sample(&summary);
        assert_eq!((pill.rx_bps, pill.tx_bps), (None, None));
        summary.network_status = SampleStatus::Ready;
        summary.net_rx_bytes_per_sec = 0;
        summary.net_tx_bytes_per_sec = 0;
        pill.apply_network_sample(&summary);
        assert_eq!((pill.rx_bps, pill.tx_bps), (Some(0), Some(0)));
        summary.active_net_adapter_luid = Some(7);
        pill.apply_network_sample(&summary);
        assert_eq!((pill.rx_bps, pill.tx_bps), (None, None));
        Ok(())
    }

    #[test]
    fn isolated_window_provider_bridge_and_keyboard_owner() -> windows::core::Result<()> {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        let (mut app, window) = input_window()?;
        let hwnd = window.0;
        app.ui.as_mut().unwrap().paint(hwnd, &app.state);
        assert!(app.on_get_object(hwnd, WPARAM(0), LPARAM(0)).is_none());
        assert!(app.on_get_object(hwnd, WPARAM(0), LPARAM(-25)).is_some());
        app.ui.as_mut().unwrap().open_close_modal();
        app.on_char(hwnd, 'x');
        assert!(app.state.search_query.is_empty());
        key(&mut app, hwnd, 27, false);
        assert!(!app.ui.as_ref().unwrap().close_modal_open);
        assert_eq!(app.input_probe.as_ref().unwrap().tasks, 0);
        Ok(())
    }

    #[test]
    fn isolated_window_shutdown_deadline_retains_one_writer_and_final_ack() {
        let caller = std::thread::current().id();
        let (release, gate) = mpsc::channel();
        let errors = drain_after_close(
            move || {
                assert_ne!(caller, std::thread::current().id());
                gate.recv_timeout(Duration::from_secs(3)).unwrap();
                vec!["single completion".into()]
            },
            Duration::from_millis(5),
            || {
                release.send(()).unwrap();
            },
        );
        assert_eq!(errors, ["single completion"]);
    }

    #[test]
    fn isolated_window_binding_restores_the_actual_slot_and_initializes_once() {
        let old = velt_core::HotkeyConfig::new(3, 0x4d);
        let next = velt_core::HotkeyConfig::new(3, 0x4e);
        let mut calls = vec![];
        let (current, error) = replace_binding(
            old,
            next,
            || Ok(()),
            |key| {
                calls.push(key);
                if key == next { Err("busy") } else { Ok(()) }
            },
        );
        assert_eq!(calls, [next, old]);
        assert_eq!((current, error), (old, Some("busy")));
        assert_eq!(
            replace_binding(old, next, || Err("held"), |_| panic!()),
            (old, Some("held"))
        );
        assert_eq!(
            replace_binding(old, next, || Ok(()), |_| Err("busy")).0,
            None
        );
        assert_eq!(
            replace_binding(old, None, || Ok(()), |_| panic!()),
            (None, None)
        );
        let mut init = InitStage::Pending;
        assert!(init.post(|| false));
        assert!(init.run_once());
        assert!(!init.run_once());
        let mut init = InitStage::Pending;
        assert!(!init.post(|| true));
        assert!(!init.post(|| panic!("startup event duplicated")));
        assert!(init.run_once());
        assert!(!init.post(|| panic!("already done")));
    }

    #[test]
    fn isolated_window_pick_waits_for_exact_instance_and_drains_orphaned_icons()
    -> windows::core::Result<()> {
        let (mut app, window) = input_window()?;
        let hwnd = window.0;
        app.state.selected_process = Some((1001, 100));
        app.accept_window_pick(hwnd, (1003, 100), true);
        assert_eq!(app.state.selected_process, Some((1001, 100)));
        assert!(
            app.ui
                .as_ref()
                .unwrap()
                .status_toast
                .as_ref()
                .unwrap()
                .contains("尚未确认")
        );
        let mut snapshot = app.state.latest.as_ref().unwrap().as_ref().clone();
        snapshot.timestamp_ms += 1000;
        snapshot
            .processes
            .push(make_proc(1003, "new.exe", velt_core::ProcessCategory::App));
        app.state.apply_snapshot(Arc::new(snapshot));
        app.retry_window_pick(hwnd);
        assert_eq!(app.state.selected_process, Some((1003, 100)));
        app.accept_window_pick(hwnd, (1001, 999), true);
        app.retry_window_pick(hwnd);
        assert_eq!(app.state.selected_process, Some((1003, 100)));
        assert!(app.pending_window_pick.is_none());
        assert!(
            !app.ui
                .as_ref()
                .unwrap()
                .status_toast
                .as_ref()
                .unwrap()
                .contains("已锁定")
        );
        for i in 0..3 {
            let key = format!("fake-{i}.exe");
            app.icon_queued.insert(key.clone());
            app.icon_ready.lock().unwrap().push((key, None));
        }
        app.on_snapshot_ready(hwnd);
        assert!(app.icon_ready.lock().unwrap().is_empty() && app.icon_queued.is_empty());
        Ok(())
    }

    #[test]
    fn isolated_settings_recovery_keeps_original_and_exposes_controls()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut app, window) = input_window()?;
        let hwnd = window.0;
        app.deferred_start = InitStage::Done;
        app.ui.as_mut().unwrap().active_tab = ActiveTab::Settings;
        app.pill_shared.borrow_mut().settings_dirty = true;
        app.on_paint(hwnd);
        let ui = app.ui.as_ref().unwrap();
        assert!(
            ui.settings_warning
                .is_some_and(|msg| msg.contains("无数据目录"))
        );
        let (x, y, _) =
            find_action(ui, 1000, 720, |a| matches!(a, UiAction::RetrySettingsSave)).unwrap();
        assert!(
            find_action(ui, 1000, 720, |a| matches!(a, UiAction::ExportSettingsJson)).is_some()
        );
        app.on_mouse_down(hwnd, x, y);
        app.on_mouse_up(hwnd, x, y);
        assert!(
            app.ui
                .as_ref()
                .unwrap()
                .status_toast
                .as_ref()
                .is_some_and(|msg| msg.contains("请先导出"))
        );
        let dir =
            std::env::temp_dir().join(format!("velt-settings-synthetic-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let path = dir.join("settings.json");
        std::fs::write(&path, "{ broken")?;
        {
            let mut st = app.pill_shared.borrow_mut();
            st.data_dir = Some(dir.clone());
            st.apply_loaded_settings(velt_core::load_settings_checked_from(&path));
            st.save_settings();
            assert!(st.settings_dirty && st.settings_warning().is_some());
            assert!(st.retry_settings().contains("仍不可读"));
            assert_eq!(std::fs::read_to_string(&path)?, "{ broken");
            let fixed = VeltSettings {
                sample_interval_ms: 2000,
                ..Default::default()
            };
            velt_core::save_settings_to(&path, &fixed).unwrap();
            assert!(st.retry_settings().contains("重启"));
            assert_eq!(st.settings.sample_interval_ms, 1000);
            assert_eq!(
                velt_core::load_settings_from(&path).sample_interval_ms,
                2000
            );
        }
        drop(app);
        assert_eq!(
            velt_core::load_settings_from(&path).sample_interval_ms,
            2000
        );
        std::fs::remove_file(path)?;
        std::fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn isolated_settings_writes_coalesce_and_stale_ack_cannot_clear_last_failure()
    -> windows::core::Result<()> {
        let (app, _window) = input_window()?;
        let q = Arc::new(MaintenanceQueue::default());
        let mut st = app.pill_shared.borrow_mut();
        st.maintenance = Some(q.clone());
        st.data_dir = Some(std::env::temp_dir().join("synthetic-no-disk"));
        for n in 0..250u64 {
            st.settings.sample_interval_ms = [500, 1000, 2000][n as usize % 3];
            st.save_settings();
        }
        st.settings.sample_interval_ms = 2000;
        st.save_settings();
        q.send(Maintenance::Shutdown);
        let Maintenance::Settings(write) = q.recv() else {
            panic!("settings must drain first")
        };
        assert_eq!(write.value.sample_interval_ms, 2000);
        assert_eq!(write.revision, 251);
        assert!(matches!(q.recv(), Maintenance::Shutdown));
        st.acknowledge_settings(write.revision, false);
        st.acknowledge_settings(write.revision - 1, true);
        assert!(st.settings_warning().unwrap().contains("写入失败"));
        assert!(st.settings_dirty);
        st.acknowledge_settings(write.revision, true);
        assert!(!st.settings_dirty && st.settings_warning().is_none());
        st.data_dir = None;
        Ok(())
    }

    #[test]
    fn isolated_startup_claim_precedes_all_persistent_actions() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        for flags in [vec![], vec!["--minimized"], vec!["--no-elevate"]] {
            let launch = parse_launch_args(flags.into_iter().map(str::to_owned)).unwrap();
            let before = calls.get();
            assert_eq!(
                with_start_guard(
                    &launch,
                    || Ok(Some(7)),
                    |_| panic!("no takeover"),
                    |g| {
                        calls.set(calls.get() + 1);
                        g
                    }
                ),
                Ok(7)
            );
            assert_eq!(calls.get(), before + 1);
            assert_eq!(
                with_start_guard(
                    &launch,
                    || Ok(None::<u8>),
                    |_| panic!("no takeover"),
                    |_| panic!("must not initialize")
                ),
                Err(LaunchUnavailable::AlreadyRunning)
            );
        }
        let launch = parse_launch_args(["--takeover-pid".to_owned(), "42".to_owned()]).unwrap();
        assert_eq!(
            with_start_guard(
                &launch,
                || panic!("must wait for handoff"),
                |_| None::<u8>,
                |_| panic!("must not initialize")
            ),
            Err(LaunchUnavailable::TakeoverFailed)
        );
        assert_eq!(
            with_start_guard(&launch, || panic!("must wait for handoff"), Some, |g| g),
            Ok(42)
        );
    }

    #[test]
    fn isolated_startup_parameter_errors_and_lock_failure_never_initialize() {
        for args in [
            vec!["--tab", "8"],
            vec!["--unknown"],
            vec!["--bounds", "--minimized"],
            vec!["--tab"],
            vec!["--no-elevate", "--no-elevATE"],
            vec!["--takeover-pid", "0"],
            vec!["--bounds", "0,0,800,600,0,1"],
        ] {
            assert!(parse_launch_args(args.into_iter().map(str::to_owned)).is_err());
        }
        let launch = parse_launch_args(["--minimized"].into_iter().map(str::to_owned)).unwrap();
        assert!(launch.start_minimized);
        let result: Result<(), _> = with_start_guard(
            &launch,
            || Err::<Option<()>, _>("sample".to_owned()),
            |_| panic!(),
            |_| panic!(),
        );
        assert_eq!(result, Err(LaunchUnavailable::LockFailed("sample".into())));
        assert_eq!(parse_bounds("-100,20,1100,750,0,144").unwrap().dpi, 144);
    }

    #[test]
    fn launch_args_parse_takeover_bounds_and_tab() {
        let parsed = parse_launch_args([
            "--takeover-pid".to_string(),
            "4242".to_string(),
            "--bounds".to_string(),
            "120,80,1280,820,0".to_string(),
            "--tab".to_string(),
            "4".to_string(),
        ])
        .unwrap();
        assert_eq!(
            parsed,
            LaunchArgs {
                ifeo_taskmgr: false,
                no_elevate: false,
                start_minimized: false,
                takeover_pid: Some(4242),
                bounds: Some(WindowBounds {
                    dpi: 0,
                    x: 120,
                    y: 80,
                    w: 1280,
                    h: 820,
                    maximized: false,
                }),
                tab: Some(4),
                taskmgr: None,
            }
        );

        let ifeo = parse_launch_args([
            "--ifeo-taskmgr".to_string(),
            r"C:\Windows\System32	askmgr.exe".to_string(),
        ])
        .unwrap();
        assert!(ifeo.ifeo_taskmgr && !ifeo.start_minimized);
        assert_eq!(ifeo.takeover_pid, None);

        let enable = parse_launch_args(["--enable-taskmgr".to_string()]).unwrap();
        assert_eq!(enable.taskmgr, Some(TaskmgrAction::Enable));
        let disable = parse_launch_args(["--recover-taskmgr".to_string()]).unwrap();
        assert_eq!(disable.taskmgr, Some(TaskmgrAction::Disable));

        let autostart =
            parse_launch_args(["--no-elevate".to_string(), "--minimized".to_string()]).unwrap();
        assert_eq!(
            autostart,
            LaunchArgs {
                ifeo_taskmgr: false,
                no_elevate: true,
                start_minimized: true,
                takeover_pid: None,
                bounds: None,
                tab: None,
                taskmgr: None,
            }
        );

        let max_multi_mon = parse_launch_args([
            "--bounds".to_string(),
            "-1920,0,1920,1080,1".to_string(),
            "--tab".to_string(),
            "3".to_string(),
        ])
        .unwrap();
        assert_eq!(
            max_multi_mon.bounds,
            Some(WindowBounds {
                dpi: 0,
                x: -1920,
                y: 0,
                w: 1920,
                h: 1080,
                maximized: true,
            })
        );
        assert_eq!(max_multi_mon.tab, Some(3));

        let invalid = parse_launch_args([
            "--takeover-pid".to_string(),
            "0".to_string(),
            "--bounds".to_string(),
            "10,20,0,500,2".to_string(),
            "--tab".to_string(),
            "99".to_string(),
        ]);
        assert!(invalid.is_err());

        let formatted = format_takeover_args(
            4242,
            Some(WindowBounds {
                dpi: 144,
                x: -100,
                y: 50,
                w: 1100,
                h: 700,
                maximized: true,
            }),
            4,
            false,
        );
        assert_eq!(
            formatted,
            "--takeover-pid 4242 --bounds -100,50,1100,700,1,144 --tab 4"
        );

        let formatted_minimized = format_takeover_args(4242, None, 0, true);
        assert_eq!(
            formatted_minimized,
            "--takeover-pid 4242 --tab 0 --minimized"
        );
    }

    use std::time::{Duration, Instant};

    fn synthetic_detail(pid: u32) -> velt_core::ProcessDetail {
        velt_core::ProcessDetail {
            pid,
            exe_path: "fake.exe".into(),
            command_line: "test".into(),
            affinity_mask: 1,
            system_affinity_mask: 1,
            priority_class: velt_core::PriorityClass::Normal,
            io_priority: None,
            memory_priority: None,
        }
    }

    #[test]
    fn isolated_detail_slow_handles_survive_fast_main_and_errors_clear_old_data()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut app, window) = input_window()?;
        let hwnd = window.0;
        app.state.mode = ViewMode::Pro;
        app.state.drawer_tab = DrawerTab::ThreadsHandles;
        app.state.selected_process = Some((1001, 100));
        app.ui.as_mut().unwrap().drawer_open = true;
        let (sent, done) = mpsc::channel();
        let mut first = true;
        app.detail_worker = Some(QueryWorker::start(
            move |(pid, create_time, tab, page)| {
                let fail = std::mem::take(&mut first);
                DetailData {
                    pid,
                    create_time,
                    tab,
                    page,
                    exited: false,
                    issue: fail.then_some(ReadIssue::Temporary),
                    detail: (!fail).then(|| synthetic_detail(pid)),
                    env: None,
                    threads: vec![],
                    modules: vec![],
                }
            },
            move || {
                let _ = sent.send(());
            },
        )?);
        let (start, running) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let (notice, arrived) = mpsc::channel();
        app.handles_worker = Some(QueryWorker::start(
            move |(pid, created, page)| {
                let _ = start.send(pid);
                let result = if gate.recv_timeout(Duration::from_secs(3)).unwrap_or(false) {
                    Ok(vec![velt_core::ProcessHandleItem {
                        kind: "sample".into(),
                        target: format!("fake-{pid}"),
                        handle_value: 1,
                    }])
                } else {
                    Err(CoreError::AccessDenied)
                };
                (pid, created, page, result)
            },
            move || {
                let _ = notice.send(());
            },
        )?);
        let wait = Duration::from_secs(2);
        for n in 0..5 {
            app.refresh_selected_detail();
            done.recv_timeout(wait)?;
            app.on_snapshot_ready(hwnd);
            let ui = app.ui.as_ref().unwrap();
            assert_eq!(ui.selected_detail.is_some(), n > 0);
            assert_eq!(ui.detail_notice.is_some(), n == 0);
        }
        assert_eq!(running.recv_timeout(wait)?, 1001);
        release.send(true)?;
        arrived.recv_timeout(wait)?;
        app.on_snapshot_ready(hwnd);
        assert_eq!(
            app.ui.as_ref().unwrap().selected_handles[0].target,
            "fake-1001"
        );

        app.refresh_selected_detail();
        assert_eq!(running.recv_timeout(wait)?, 1001);
        release.send(false)?;
        arrived.recv_timeout(wait)?;
        app.on_snapshot_ready(hwnd);
        let ui = app.ui.as_ref().unwrap();
        assert!(ui.selected_handles.is_empty() && ui.handles_notice.unwrap().contains("权限"));
        app.refresh_selected_detail();
        assert!(app.handles_in_flight.is_none());
        app.detail_request = None; // manual retry
        app.refresh_selected_detail();
        assert_eq!(running.recv_timeout(wait)?, 1001);
        app.state.selected_process = Some((1002, 100));
        app.refresh_selected_detail();
        release.send(true)?;
        assert_eq!(running.recv_timeout(wait)?, 1002);
        assert!(arrived.try_recv().is_err());
        release.send(true)?;
        arrived.recv_timeout(wait)?;
        app.on_snapshot_ready(hwnd);
        let ui = app.ui.as_ref().unwrap();
        assert_eq!(ui.selected_handles[0].target, "fake-1002");
        assert_eq!(ui.handles_notice, None);
        Ok(())
    }

    #[test]
    fn isolated_detail_retry_is_bounded_and_permission_errors_wait_for_manual_refresh() {
        let mut retry = ReadRetry::default();
        assert!(retry.can_start());
        for skipped in [0, 1, 3] {
            retry.observed(Some(ReadIssue::Temporary));
            for _ in 0..skipped {
                assert!(!retry.can_start());
            }
            assert!(retry.can_start());
        }
        assert!(
            retry
                .observed(Some(ReadIssue::Temporary))
                .unwrap()
                .contains("F5")
        );
        assert!(!retry.can_start());
        retry.observed(None);
        assert!(retry.can_start());
        retry.observed(Some(ReadIssue::Denied));
        assert!(!retry.can_start());
    }

    #[test]
    fn detail_refresh_keeps_visible_data_and_does_not_queue_behind_slow_queries()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut app, _window) = input_window()?;
        app.ui.as_mut().unwrap().drawer_open = true;
        app.state.mode = ViewMode::Pro;
        app.state.selected_process = Some((1001, 100));
        let detail = synthetic_detail(1001);
        let (started, running) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let (notify, ready) = mpsc::channel();
        app.detail_worker = Some(QueryWorker::start(
            move |(pid, create_time, tab, page)| {
                let _ = started.send(());
                let _ = gate.recv();
                DetailData {
                    pid,
                    create_time,
                    tab,
                    page,
                    exited: false,
                    issue: None,
                    detail: Some(detail.clone()),
                    env: None,
                    threads: Vec::new(),
                    modules: Vec::new(),
                }
            },
            move || {
                let _ = notify.send(());
            },
        )?);
        app.refresh_selected_detail();
        running.recv_timeout(Duration::from_secs(2))?;
        app.refresh_selected_detail();
        app.refresh_selected_detail();
        release.send(())?;
        ready.recv_timeout(Duration::from_secs(2))?;
        app.on_snapshot_ready(HWND::default());
        assert!(!app.detail_in_flight);
        assert!(
            app.ui
                .as_ref()
                .is_some_and(|ui| ui.selected_detail.is_some())
        );
        app.refresh_selected_detail();
        running.recv_timeout(Duration::from_secs(2))?;
        assert!(app.detail_in_flight);
        assert!(
            app.ui
                .as_ref()
                .is_some_and(|ui| !ui.detail_loading && ui.selected_detail.is_some())
        );
        release.send(())?;
        ready.recv_timeout(Duration::from_secs(2))?;
        app.on_snapshot_ready(HWND::default());
        assert!(!app.detail_in_flight);
        Ok(())
    }

    #[test]
    fn app_drop_drains_queued_rules_and_joins_maintenance() {
        let mut app = VeltApp::new_with_environment(None, None, None, None);
        let tx = Arc::new(MaintenanceQueue::default());
        let rx = tx.clone();
        let (done, completed) = mpsc::channel();
        app.pill_shared.borrow_mut().maintenance = Some(tx.clone());
        app.maintenance = Some(tx.clone());
        app.maintenance_thread = Some(std::thread::spawn(Box::new(move || {
            let mut writes = 0;
            loop {
                match rx.recv() {
                    Maintenance::Rules(_) => writes += 1,
                    Maintenance::Shutdown => break,
                    _ => {}
                }
            }
            done.send(writes).unwrap();
        }) as Box<dyn FnOnce() + Send>));
        tx.send(Maintenance::Rules(Arc::from([])));
        drop(app);
        assert_eq!(completed.try_recv().unwrap(), 1);
    }

    #[test]
    fn missing_cached_process_path_is_resolved() {
        assert!(!resolve_process_path(std::process::id(), String::new()).is_empty());
        assert_eq!(resolve_process_path(0, "cached.exe".into()), "cached.exe");
    }

    #[test]
    fn page_switches_return_while_enumeration_is_blocked() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut app = VeltApp::new_with_data_dir(None, None, None, None);
        app.ui = Some(VeltUi::new(96)?);
        let (started, running) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let (notify, ready) = mpsc::channel();
        app.tab_worker = Some(QueryWorker::start(
            move |(_, page)| {
                let _ = started.send(());
                let _ = gate.recv();
                (page, Ok(TabData::new()))
            },
            move || {
                let _ = notify.send(());
            },
        )?);
        app.select_tab(ActiveTab::Startup);
        running.recv_timeout(Duration::from_secs(2))?;
        let start = Instant::now();
        app.select_tab(ActiveTab::Performance);
        app.select_tab(ActiveTab::Startup);
        let elapsed = start.elapsed();
        release.send(())?;
        running.recv_timeout(Duration::from_secs(2))?;
        release.send(())?;
        ready.recv_timeout(Duration::from_secs(2))?;
        assert!(
            elapsed < Duration::from_millis(500),
            "UI waited for enumeration: {elapsed:?}"
        );
        let current_page = app.ui.as_ref().map(|ui| ui.page_generation);
        let completed_page = app
            .tab_worker
            .as_ref()
            .and_then(QueryWorker::take)
            .map(|(page, _)| page);
        assert_eq!(completed_page, current_page);
        eprintln!("3 page switches with blocked enumeration: {elapsed:?}");
        Ok(())
    }

    #[test]
    fn search_box_ctrl_a_select_all_delete_backspace_and_replace()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = VeltApp::new_with_data_dir(None, None, None, None);
        app.ui = Some(VeltUi::new(96)?);
        let hwnd = HWND::default();

        // Ctrl+F focuses search box
        app.on_key_down(hwnd, b'F' as u16, true);
        assert!(
            app.ui
                .as_ref()
                .is_some_and(|u| u.is_input_focused(FocusedInput::Search))
        );

        for ch in "chrome".chars() {
            app.on_char(hwnd, ch);
        }
        assert_eq!(app.state.search_query, "chrome");

        // Ctrl+A + Backspace clears all
        app.on_key_down(hwnd, b'A' as u16, true);
        assert!(app.ui.as_ref().is_some_and(|u| u.text_selected_all));
        app.on_char(hwnd, '\u{8}');
        assert_eq!(app.state.search_query, "");
        assert!(app.ui.as_ref().is_some_and(|u| !u.text_selected_all));

        // Ctrl+A + Delete clears all
        for ch in "edge".chars() {
            app.on_char(hwnd, ch);
        }
        app.on_key_down(hwnd, b'A' as u16, true);
        assert!(app.ui.as_ref().is_some_and(|u| u.text_selected_all));
        app.on_key_down(hwnd, 0x2E, false);
        assert_eq!(app.state.search_query, "");
        assert!(app.ui.as_ref().is_some_and(|u| !u.text_selected_all));

        // Ctrl+A + typing replaces all
        for ch in "firefox".chars() {
            app.on_char(hwnd, ch);
        }
        app.on_key_down(hwnd, b'A' as u16, true);
        app.on_char(hwnd, 'p');
        assert_eq!(app.state.search_query, "p");
        assert!(app.ui.as_ref().is_some_and(|u| !u.text_selected_all));

        // Arrow key cancels selection without deleting text
        app.on_key_down(hwnd, b'A' as u16, true);
        assert!(app.ui.as_ref().is_some_and(|u| u.text_selected_all));
        app.on_key_down(hwnd, 0x25, false);
        assert_eq!(app.state.search_query, "p");
        assert!(app.ui.as_ref().is_some_and(|u| !u.text_selected_all));
        Ok(())
    }

    #[test]
    fn search_box_caret_navigation_partial_selection_and_mouse_hit_test()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = VeltApp::new_with_data_dir(None, None, None, None);
        app.ui = Some(VeltUi::new(96)?);
        let hwnd = HWND::default();

        app.on_key_down(hwnd, b'F' as u16, true);
        for ch in "hello world".chars() {
            app.on_char(hwnd, ch);
        }
        assert_eq!(app.state.search_query, "hello world");
        assert_eq!(app.ui.as_ref().map(|u| u.search_caret), Some(11));

        // Home -> Right x2 -> insert 'X' at index 2
        app.on_key_down(hwnd, 0x24, false);
        assert_eq!(app.ui.as_ref().map(|u| u.search_caret), Some(0));
        app.on_key_down(hwnd, 0x27, false);
        app.on_key_down(hwnd, 0x27, false);
        app.on_char(hwnd, 'X');
        assert_eq!(app.state.search_query, "heXllo world");
        assert_eq!(app.ui.as_ref().map(|u| u.search_caret), Some(3));

        // Backspace removes 'X', Delete removes 'l'
        app.on_char(hwnd, '\u{8}');
        assert_eq!(app.state.search_query, "hello world");
        app.on_key_down(hwnd, 0x2E, false);
        assert_eq!(app.state.search_query, "helo world");

        // Programmatic partial selection replacement
        if let Some(ui) = &mut app.ui {
            ui.search_sel_anchor = Some(0);
            ui.search_caret = 4;
            assert_eq!(
                ui.search_selection_range(app.state.search_query.len()),
                Some((0, 4))
            );
        }
        app.on_char(hwnd, 'H');
        app.on_char(hwnd, 'i');
        assert_eq!(app.state.search_query, "Hi world");
        assert_eq!(app.ui.as_ref().map(|u| u.search_caret), Some(2));
        Ok(())
    }

    #[test]
    fn performance_compact_double_click_button_escape_and_navigation()
    -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        // SAFETY: STATIC is built in; this test owns the hidden window until the closure finishes.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("Velt compact regression"),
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
            let mut app = VeltApp::new_with_data_dir(None, None, None, None);
            let mut ui = VeltUi::new(96)?;
            ui.resize(1240, 780, 96);
            ui.set_active_tab(ActiveTab::Performance);
            ui.cpu_grid_mode = true;
            app.ui = Some(ui);
            app.ui.as_mut().unwrap().paint(hwnd, &app.state);
            assert_eq!(
                app.ui.as_ref().unwrap().double_click_at(600.0, 250.0),
                Some(DoubleClickAction::TogglePerfCompact)
            );
            app.on_mouse_down(hwnd, 600.0, 250.0);
            app.on_mouse_up(hwnd, 600.0, 250.0);
            assert!(!app.ui.as_ref().unwrap().perf_compact());
            app.on_mouse_double_click(hwnd, 600.0, 250.0);
            assert!(app.ui.as_ref().unwrap().perf_compact());
            app.ui.as_mut().unwrap().paint(hwnd, &app.state);
            app.on_mouse_double_click(hwnd, 600.0, 250.0);
            assert!(!app.ui.as_ref().unwrap().perf_compact());
            actions::dispatch(&mut app, hwnd, &UiAction::TogglePerfCompact);
            app.on_key_down(hwnd, 0x1B, false);
            assert!(!app.ui.as_ref().unwrap().perf_compact());
            assert!(app.ui.as_ref().unwrap().cpu_grid_mode);
            actions::dispatch(&mut app, hwnd, &UiAction::TogglePerfCompact);
            app.on_key_down(hwnd, b'F' as u16, true);
            assert!(!app.ui.as_ref().unwrap().perf_compact());
            assert!(
                app.ui
                    .as_ref()
                    .unwrap()
                    .is_input_focused(FocusedInput::Search)
            );
            actions::dispatch(&mut app, hwnd, &UiAction::TogglePerfCompact);
            app.ui.as_mut().unwrap().paint(hwnd, &app.state);
            app.on_mouse_down(hwnd, 1000.0, 20.0);
            assert!(!app.ui.as_ref().unwrap().perf_compact());
            actions::dispatch(&mut app, hwnd, &UiAction::TogglePerfCompact);
            actions::dispatch(
                &mut app,
                hwnd,
                &UiAction::JumpPerfMetric(velt_ui::PerfMetric::Memory),
            );
            assert!(!app.ui.as_ref().unwrap().perf_compact());
            actions::dispatch(&mut app, hwnd, &UiAction::TogglePerfCompact);
            app.select_tab(ActiveTab::Processes);
            assert!(!app.ui.as_ref().unwrap().perf_compact());
            Ok(())
        })();
        // SAFETY: rendering and event dispatch have finished using the owned window.
        unsafe {
            DestroyWindow(hwnd)?;
        }
        result
    }

    #[test]
    fn ctrl_backspace_esc_and_secondary_inputs_clear_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = VeltApp::new_with_data_dir(None, None, None, None);
        app.ui = Some(VeltUi::new(96)?);
        let hwnd = HWND::default();

        // Ctrl+Backspace deletes by word/segment
        app.on_key_down(hwnd, b'F' as u16, true);
        for ch in "foo bar".chars() {
            app.on_char(hwnd, ch);
        }
        app.on_key_down(hwnd, 0x08, true);
        assert_eq!(app.state.search_query, "foo ");
        app.on_key_down(hwnd, 0x08, true);
        assert_eq!(app.state.search_query, "");

        // First Esc clears non-empty search while keeping focus; second Esc unfocuses
        for ch in "node".chars() {
            app.on_char(hwnd, ch);
        }
        app.on_key_down(hwnd, 0x1B, false);
        assert_eq!(app.state.search_query, "");
        assert!(
            app.ui
                .as_ref()
                .is_some_and(|u| u.is_input_focused(FocusedInput::Search))
        );
        app.on_key_down(hwnd, 0x1B, false);
        assert!(
            app.ui
                .as_ref()
                .is_some_and(|u| !u.is_input_focused(FocusedInput::Search))
        );

        Ok(())
    }

    #[test]
    fn filter_and_search_clear_hidden_selection_and_block_delete()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::Arc;
        use velt_core::{ProcessCategory, SystemSnapshot, SystemSummary};
        use velt_state::ProcessFilter;

        let mut app = VeltApp::new_with_data_dir(None, None, None, None);
        app.ui = Some(VeltUi::new(96)?);
        let hwnd = HWND::default();

        let snap = Arc::new(SystemSnapshot {
            timestamp_ms: 1,
            processes: vec![
                make_proc(1001, "alpha.exe", ProcessCategory::App),
                make_proc(1002, "svchost.exe", ProcessCategory::Windows),
            ],
            summary: SystemSummary::default(),
            ports: Vec::new(),
        });
        app.state.apply_snapshot(snap);

        // Selecting a visible process and switching filter hides it and clears selection.
        app.state.select_process(1001);
        assert!(app.is_pid_visible(1001));
        app.state.filter = ProcessFilter::System;
        app.clear_selection_if_hidden();
        assert_eq!(app.state.selected_pid(), None);

        // Searching for another process hides a stale selected_pid and Del refuses to act on it.
        app.state.filter = ProcessFilter::All;
        app.state.select_process(1001);
        app.on_key_down(hwnd, b'F' as u16, true);
        for ch in "svchost".chars() {
            app.on_char(hwnd, ch);
        }
        assert_eq!(app.state.selected_pid(), None);

        // Even if selected_pid were manually set to a hidden PID, pressing Del clears it safely.
        if let Some(ui) = &mut app.ui {
            ui.clear_text_focus();
            ui.set_active_tab(ActiveTab::Processes);
        }
        app.state.select_process(1001);
        assert!(!app.is_pid_visible(1001));
        app.on_key_down(hwnd, 0x2E, false);
        assert_eq!(app.state.selected_pid(), None);

        let old = velt_core::ProcessKey::new(1001, 100);
        let mut reused = make_proc(1001, "replacement.exe", ProcessCategory::App);
        reused.create_time += 1;
        let key = velt_core::ProcessKey::from(&reused);
        app.state.paused = true;
        app.state.apply_snapshot(Arc::new(SystemSnapshot {
            timestamp_ms: 1000,
            processes: vec![reused],
            summary: Default::default(),
            ports: Vec::new(),
        }));
        actions::dispatch(&mut app, hwnd, &UiAction::RevealAnomaly(old));
        assert_eq!(app.state.selected_pid(), None);
        assert!(app.state.paused);
        actions::dispatch(&mut app, hwnd, &UiAction::RevealAnomaly(key));
        assert_eq!(
            app.state.selected_process,
            Some((key.pid, key.create_time as i64))
        );
        assert!(!app.state.paused);
        assert_eq!(app.state.mode, ViewMode::Pro);
        assert!(
            app.ui
                .as_ref()
                .is_some_and(|ui| ui.drawer_open && ui.active_tab == ActiveTab::Processes)
        );
        assert!(app.state.visible_rows().iter().any(|r| r.pid == key.pid));
        Ok(())
    }

    #[test]
    fn focused_input_escape_keeps_search_and_save_errors_survive_other_toasts()
    -> windows::core::Result<()> {
        let mut app = VeltApp::new_with_data_dir(None, None, None, None);
        app.ui = Some(VeltUi::new(96)?);
        app.state.search_query = "worker".into();
        app.ui
            .as_mut()
            .unwrap()
            .set_focused_input(FocusedInput::SettingsSearch);
        app.on_key_down(HWND::default(), 0x1B, false);
        assert_eq!(app.state.search_query, "worker");
        assert!(!app.ui.as_ref().unwrap().has_focused_text_input());
        app.pill_shared.borrow_mut().settings_save_failed = true;
        app.pending_toast
            .lock()
            .unwrap()
            .ready
            .push_back("已完成".into());
        app.on_snapshot_ready(HWND::default());
        let ui = app.ui.as_mut().unwrap();
        assert_eq!(ui.status_toast.as_deref(), Some("已完成"));
        ui.clear_toast();
        ui.tick_animations(&app.state);
        assert!(
            ui.status_toast
                .as_deref()
                .is_some_and(|s| s.contains("设置未能保存"))
        );
        Ok(())
    }

    #[test]
    fn memory_clean_in_flight_guard_and_queue_prevent_concurrent_overwrite() {
        let flag = Arc::new(AtomicBool::new(false));
        let guard = CleanInFlightGuard::try_acquire(&flag);
        assert!(guard.is_some());
        assert!(CleanInFlightGuard::try_acquire(&flag).is_none());
        drop(guard);
        assert!(CleanInFlightGuard::try_acquire(&flag).is_some());

        let gentle = MemoryCleanTargets::gentle();
        assert!(gentle.working_sets);
        assert!(!gentle.modified_page_list);
        assert!(!gentle.standby_list);
    }

    #[test]
    fn history_subscription_publishes_only_when_history_view_is_visible()
    -> windows::core::Result<()> {
        let mut app = VeltApp::new_with_data_dir(None, None, None, None);
        app.ui = Some(VeltUi::new(96)?);
        let queue = Arc::new(MaintenanceQueue::default());
        app.maintenance = Some(queue.clone());
        let hwnd = HWND::default();

        // Switching to Performance (default CPU sub-view) must not request history.
        app.select_tab(ActiveTab::Performance);
        assert!(matches!(queue.recv(), Maintenance::History(None)));

        // Switching to Performance -> History subscribes for the current page generation.
        actions::dispatch(
            &mut app,
            hwnd,
            &UiAction::SelectMetric(velt_ui::PerfMetric::History),
        );
        let page = app.ui.as_ref().unwrap().page_generation;
        eprintln!("D");
        assert!(matches!(queue.recv(), Maintenance::History(Some(p)) if p == page));
        eprintln!("E");

        // Hiding to tray unsubscribes and clears UI history points.
        app.ui
            .as_mut()
            .unwrap()
            .set_history(Arc::from([HistoryPoint {
                timestamp_secs: 1_700_000_000,
                cpu_percent: 12.0,
                memory_percent: 34.0,
                disk_kbps: 0,
                net_kbps: Some(0),
                top_processes: Default::default(),
            }]));
        app.on_hidden_to_tray();
        eprintln!("F");
        assert!(matches!(queue.recv(), Maintenance::History(None)));
        eprintln!("G");
        assert!(app.ui.as_ref().unwrap().history_points.is_empty());

        // Restoring from tray re-subscribes because Performance -> History is still selected.
        app.on_shown_from_tray(hwnd);
        eprintln!("H");
        assert!(matches!(queue.recv(), Maintenance::History(Some(p)) if p == page));
        eprintln!("I");

        // Leaving History sub-view unsubscribes again.
        actions::dispatch(
            &mut app,
            hwnd,
            &UiAction::SelectMetric(velt_ui::PerfMetric::Cpu),
        );
        assert!(matches!(queue.recv(), Maintenance::History(None)));
        Ok(())
    }
}
