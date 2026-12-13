use velt_core::{
    VeltSettings, clear_taskmgr_takeover, is_run_at_startup, parse_settings_json,
    serialize_settings_json, set_run_at_startup, set_taskmgr_takeover,
};
use velt_ui::UiAction;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, ShowWindow};

use super::DispatchFlow;
use crate::{
    VeltApp, close_window, invalidate, pick_open_json_dialog, pick_save_json_dialog,
    relaunch_elevated_with_args, set_pill_opacity, set_window_topmost, sync_floating_pill_layout,
    toggle_maximize_window,
};

fn change_autostart(app: &mut VeltApp) {
    let current = is_run_at_startup().unwrap_or(false);
    let message = match set_run_at_startup(!current) {
        Ok(()) => {
            if current {
                "已关闭普通自启动".to_owned()
            } else {
                "已开启普通自启动".to_owned()
            }
        }
        Err(error) => normal_startup_error(
            if current {
                "关闭普通自启"
            } else {
                "开启普通自启"
            },
            error,
        ),
    };
    app.refresh_autostart_settings();
    if let Some(ui) = &mut app.ui {
        ui.show_toast(message);
    }
}

fn normal_startup_error(action: &str, error: impl std::fmt::Display) -> String {
    format!("{action}失败：{error}")
}

fn apply_full_settings(app: &mut VeltApp, hwnd: HWND, next: VeltSettings, toast_msg: &'static str) {
    app.pill_shared.borrow_mut().settings = next.clone();
    app.sync_theme(hwnd);
    set_window_topmost(hwnd, next.always_on_top);
    app.restart_collector(next.sample_interval_ms);
    if let Some(collector) = &app.collector {
        collector.set_cpu_use_utility(next.cpu_use_utility);
        collector.set_extra_cols_mask(next.proc_extra_cols);
    }
    app.state
        .leak_detector
        .set_enabled(next.leak_detection_enabled);
    app.state
        .leak_detector
        .set_ignored_names(next.leak_ignored_processes.clone());
    app.configure_global_hotkey(hwnd, 0, next.toggle_window_hotkey, false);
    app.configure_global_hotkey(hwnd, 1, next.toggle_pill_hotkey, false);
    app.configure_memory_hotkey(hwnd, next.memory_clean_hotkey, false);
    app.configure_global_hotkey(hwnd, 3, next.hunter_hotkey, false);
    app.pill_shared.borrow_mut().save_settings();
    app.set_floating_pill_enabled(next.floating_pill_enabled);
    sync_floating_pill_layout(&app.pill_shared);
    if let Some(p) = app.pill_shared.borrow().pill_hwnd {
        set_pill_opacity(p, next.floating_pill_opacity);
    }
    if let Some(ui) = &mut app.ui {
        ui.set_font_scale_pct(next.font_scale_pct);
        ui.sample_interval_ms = next.sample_interval_ms;
        ui.cpu_use_utility = next.cpu_use_utility;
        ui.leak_detection_enabled = next.leak_detection_enabled;
        ui.cpu_alert_threshold = next.cpu_alert_threshold;
        ui.mem_alert_threshold = next.mem_alert_threshold;
        ui.fullscreen_throttle_sampling = next.fullscreen_throttle_sampling;
        ui.fullscreen_silence_alerts = next.fullscreen_silence_alerts;
        ui.hover_pause_sort = next.hover_pause_sort;
        ui.close_behavior = next.close_behavior;
        ui.esc_closes_window = next.esc_closes_window;
        ui.always_on_top = next.always_on_top;
        ui.trim_on_tray_hide = next.trim_on_tray_hide;
        ui.set_render_preference(if next.hardware_acceleration {
            velt_ui::painter::RenderPreference::Auto
        } else {
            velt_ui::painter::RenderPreference::Software
        });
        ui.default_tab = next.default_tab;
        ui.tray_icon_style = next.tray_icon_style;
        ui.floating_pill_enabled = next.floating_pill_enabled;
        ui.floating_pill_metrics = next.floating_pill_metrics;
        ui.floating_pill_style = next.floating_pill_style;
        ui.floating_pill_surface = next.floating_pill_surface;
        ui.floating_pill_opacity = next.floating_pill_opacity;
        ui.floating_pill_show_bars = next.floating_pill_show_bars;
        ui.floating_pill_dblclick = next.floating_pill_dblclick;
        ui.floating_pill_locked = next.floating_pill_locked;
        ui.floating_pill_snap_edge = next.floating_pill_snap_edge;
        ui.floating_pill_auto_hide_fullscreen = next.floating_pill_auto_hide_fullscreen;
        ui.pill_click_through = next.pill_click_through;

        ui.sync_anomaly_notifications(&app.state.leak_detector);
        ui.show_toast(toast_msg);
    }
}

pub(crate) fn handle(app: &mut VeltApp, hwnd: HWND, action: &UiAction) -> Option<DispatchFlow> {
    match *action {
        UiAction::SetFontScalePct(pct) => {
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.font_scale_pct = pct;
                st.save_settings();
            }
            if let Some(ui) = &mut app.ui {
                ui.set_font_scale_pct(pct);
            }
        }
        UiAction::SetSampleInterval(ms) => {
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.sample_interval_ms = ms;
                st.save_settings();
            }
            if let Some(ui) = &mut app.ui {
                ui.sample_interval_ms = ms;
                ui.show_toast(super::fmt_u64("刷新频率已设为 ", ms, " ms"));
            }
            app.restart_collector(ms);
        }
        UiAction::RecordMemoryHotkey => {
            if let Some(ui) = &mut app.ui {
                ui.begin_hotkey_recording();
            }
        }
        UiAction::ClearMemoryHotkey => app.configure_memory_hotkey(hwnd, None, true),
        UiAction::RecordGlobalHotkey(slot) => {
            if let Some(ui) = &mut app.ui {
                ui.begin_hotkey_recording_slot(slot);
            }
        }
        UiAction::ClearGlobalHotkey(slot) => {
            if slot == 2 {
                app.configure_memory_hotkey(hwnd, None, true);
            } else {
                app.configure_global_hotkey(hwnd, slot, None, true);
            }
        }
        UiAction::FocusSettingsSearch => {}
        UiAction::ClearSettingsSearch => {
            if let Some(ui) = &mut app.ui {
                ui.settings_search.clear();
            }
        }
        UiAction::ToggleEscClosesWindow => {
            let mut st = app.pill_shared.borrow_mut();
            st.settings.esc_closes_window = !st.settings.esc_closes_window;
            if let Some(ui) = &mut app.ui {
                ui.esc_closes_window = st.settings.esc_closes_window;
            }
            st.save_settings();
        }
        UiAction::ToggleLanguage => {
            let lang = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.language = if st.settings.language == 1 { 0 } else { 1 };
                st.save_settings();
                st.settings.language
            };
            velt_ui::i18n::set_language(velt_ui::i18n::Language::from_u8(lang));
            if let Some(ui) = &mut app.ui {
                ui.show_toast(if lang == 1 {
                    "已切换为中文"
                } else {
                    "Switched to English"
                });
            }
            invalidate(hwnd);
        }
        UiAction::ToggleTaskmgrTakeover => {
            {
                let mut st = app.pill_shared.borrow_mut();
                if !st.settings.taskmgr_takeover_prompted {
                    st.settings.taskmgr_takeover_prompted = true;
                    st.save_settings();
                }
            }
            let enable = app.ui.as_ref().is_none_or(|ui| !ui.taskmgr_takeover);
            let Ok(exe) = std::env::current_exe() else {
                if let Some(ui) = &mut app.ui {
                    ui.show_toast("无法定位当前程序，未能修改任务管理器接管");
                }
                return Some(DispatchFlow::Continue);
            };
            if velt_core::is_elevated() {
                let result = if enable {
                    set_taskmgr_takeover(&exe)
                } else {
                    clear_taskmgr_takeover(&exe)
                };
                match result {
                    Ok(()) => {
                        if let Some(ui) = &mut app.ui {
                            ui.taskmgr_takeover = enable;
                            ui.show_toast(if enable {
                                "已接管系统任务管理器"
                            } else {
                                "已恢复系统任务管理器"
                            });
                        }
                    }
                    Err(error) => {
                        if let Some(ui) = &mut app.ui {
                            ui.show_toast(super::fmt_err("更新任务管理器接管失败", &error));
                        }
                    }
                }
            } else if relaunch_elevated_with_args(if enable {
                "--enable-taskmgr"
            } else {
                "--disable-taskmgr"
            }) {
                if let Some(ui) = &mut app.ui {
                    ui.show_toast("已请求管理员授权，允许后将更新任务管理器接管");
                }
            } else if let Some(ui) = &mut app.ui {
                ui.show_toast("未能请求管理员授权");
            }
        }
        UiAction::ToggleAlwaysOnTop => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.always_on_top = !st.settings.always_on_top;
                st.save_settings();
                st.settings.always_on_top
            };
            set_window_topmost(hwnd, next);
            if let Some(ui) = &mut app.ui {
                ui.always_on_top = next;
                ui.show_toast(if next {
                    "已开启主窗口始终置顶"
                } else {
                    "已取消主窗口置顶"
                });
            }
        }
        UiAction::ToggleHardwareAcceleration => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.hardware_acceleration = !st.settings.hardware_acceleration;
                st.save_settings();
                st.settings.hardware_acceleration
            };
            let pref = if next {
                velt_ui::painter::RenderPreference::Auto
            } else {
                velt_ui::painter::RenderPreference::Software
            };
            if let Some(ui) = &mut app.ui {
                ui.set_render_preference(pref);
                ui.show_toast(if next {
                    "已开启硬件加速"
                } else {
                    "已关闭硬件加速"
                });
            }
        }
        UiAction::CycleDefaultTab => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.default_tab = (st.settings.default_tab.min(4) + 1) % 5;
                st.save_settings();
                st.settings.default_tab
            };
            if let Some(ui) = &mut app.ui {
                ui.default_tab = next;
            }
        }
        UiAction::TogglePillClickThrough => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.pill_click_through = !st.settings.pill_click_through;
                st.save_settings();
                st.settings.pill_click_through
            };
            if let Some(ui) = &mut app.ui {
                ui.pill_click_through = next;
                ui.show_toast(if next {
                    "已开启悬浮窗鼠标穿透"
                } else {
                    "已关闭悬浮窗鼠标穿透"
                });
            }
            sync_floating_pill_layout(&app.pill_shared);
        }
        UiAction::SetFloatingPillStyle(style) => {
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.floating_pill_style = style.min(3);
                st.save_settings();
            }
            if let Some(ui) = &mut app.ui {
                ui.floating_pill_style = style.min(3);
            }
            sync_floating_pill_layout(&app.pill_shared);
        }
        UiAction::SetFloatingPillSurface(surface) => {
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.floating_pill_surface = surface;
                st.save_settings();
            }
            if let Some(ui) = &mut app.ui {
                ui.floating_pill_surface = surface;
            }
            if let Some(p) = app.pill_shared.borrow().pill_hwnd {
                invalidate(p);
            }
        }
        UiAction::SetFloatingPillDblClick(action_cfg) => {
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.floating_pill_dblclick = action_cfg;
                st.save_settings();
            }
            if let Some(ui) = &mut app.ui {
                ui.floating_pill_dblclick = action_cfg;
            }
        }
        UiAction::SetPillPreviewDark(dark) => {
            if let Some(ui) = &mut app.ui {
                ui.pill_preview_dark = dark;
            }
        }
        UiAction::SetFloatingPillOpacity(op) => {
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.floating_pill_opacity = op;
                st.save_settings();
            }
            if let Some(ui) = &mut app.ui {
                ui.floating_pill_opacity = op;
            }
            if let Some(p) = app.pill_shared.borrow().pill_hwnd {
                set_pill_opacity(p, op);
            }
        }
        UiAction::ToggleFloatingPillMetric(bit) => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.floating_pill_metrics.toggle(bit);
                st.save_settings();
                st.settings.floating_pill_metrics
            };
            if let Some(ui) = &mut app.ui {
                ui.floating_pill_metrics = next;
            }
            sync_floating_pill_layout(&app.pill_shared);
        }
        UiAction::ToggleFloatingPillShowBars => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.floating_pill_show_bars = !st.settings.floating_pill_show_bars;
                st.save_settings();
                st.settings.floating_pill_show_bars
            };
            if let Some(ui) = &mut app.ui {
                ui.floating_pill_show_bars = next;
            }
            if let Some(p) = app.pill_shared.borrow().pill_hwnd {
                invalidate(p);
            }
        }
        UiAction::ToggleFloatingPillLocked => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.floating_pill_locked = !st.settings.floating_pill_locked;
                st.save_settings();
                st.settings.floating_pill_locked
            };
            if let Some(ui) = &mut app.ui {
                ui.floating_pill_locked = next;
            }
        }
        UiAction::ToggleFloatingPillSnapEdge => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.floating_pill_snap_edge = !st.settings.floating_pill_snap_edge;
                st.save_settings();
                st.settings.floating_pill_snap_edge
            };
            if let Some(ui) = &mut app.ui {
                ui.floating_pill_snap_edge = next;
            }
        }
        UiAction::ToggleFloatingPillAutoHide => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.floating_pill_auto_hide_fullscreen =
                    !st.settings.floating_pill_auto_hide_fullscreen;
                st.save_settings();
                st.settings.floating_pill_auto_hide_fullscreen
            };
            if let Some(ui) = &mut app.ui {
                ui.floating_pill_auto_hide_fullscreen = next;
            }
            sync_floating_pill_layout(&app.pill_shared);
        }
        UiAction::ToggleFloatingPill => {
            let next = !app.pill_shared.borrow().settings.floating_pill_enabled;
            app.set_floating_pill_enabled(next);
        }
        UiAction::ToggleLaunchAtStartup => change_autostart(app),
        UiAction::ApplyMonitorPreset(preset) => {
            let (ms, cpu_th, mem_th, leak, fs_hide, fs_throttle, fs_silence, label) = match preset {
                1 => (
                    500u64,
                    70u8,
                    75u8,
                    true,
                    false,
                    false,
                    false,
                    "开发者深度监控",
                ),
                2 => (2000u64, 95u8, 90u8, false, true, true, true, "游戏免打扰"),
                _ => (1000u64, 85u8, 85u8, true, true, true, true, "平衡办公"),
            };
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.sample_interval_ms = ms;
                st.settings.cpu_alert_threshold = cpu_th;
                st.settings.mem_alert_threshold = mem_th;
                st.settings.leak_detection_enabled = leak;
                st.settings.floating_pill_auto_hide_fullscreen = fs_hide;
                st.settings.fullscreen_throttle_sampling = fs_throttle;
                st.settings.fullscreen_silence_alerts = fs_silence;
                st.save_settings();
            }
            app.state.leak_detector.set_enabled(leak);
            app.restart_collector(ms);
            sync_floating_pill_layout(&app.pill_shared);
            if let Some(ui) = &mut app.ui {
                ui.sample_interval_ms = ms;
                ui.cpu_alert_threshold = cpu_th;
                ui.mem_alert_threshold = mem_th;
                ui.leak_detection_enabled = leak;
                ui.floating_pill_auto_hide_fullscreen = fs_hide;
                ui.fullscreen_throttle_sampling = fs_throttle;
                ui.fullscreen_silence_alerts = fs_silence;
                ui.sync_anomaly_notifications(&app.state.leak_detector);
                ui.show_toast(super::concat_str("已应用场景方案: ", label, ""));
            }
        }
        UiAction::SetCpuAlertThreshold(pct) => {
            let clamped = pct.clamp(50, 99);
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.cpu_alert_threshold = clamped;
                st.save_settings();
            }
            if let Some(ui) = &mut app.ui {
                ui.cpu_alert_threshold = clamped;
            }
        }
        UiAction::SetMemAlertThreshold(pct) => {
            let clamped = pct.clamp(50, 99);
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.mem_alert_threshold = clamped;
                st.save_settings();
            }
            if let Some(ui) = &mut app.ui {
                ui.mem_alert_threshold = clamped;
            }
        }
        UiAction::ToggleFullscreenThrottleSampling => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.fullscreen_throttle_sampling =
                    !st.settings.fullscreen_throttle_sampling;
                st.save_settings();
                st.settings.fullscreen_throttle_sampling
            };
            if !next && app.fullscreen_throttled {
                app.fullscreen_throttled = false;
                let base_ms = app.pill_shared.borrow().settings.sample_interval_ms;
                app.restart_collector(base_ms);
            }
            if let Some(ui) = &mut app.ui {
                ui.fullscreen_throttle_sampling = next;
            }
        }
        UiAction::ToggleFullscreenSilenceAlerts => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.fullscreen_silence_alerts = !st.settings.fullscreen_silence_alerts;
                st.save_settings();
                st.settings.fullscreen_silence_alerts
            };
            if let Some(ui) = &mut app.ui {
                ui.fullscreen_silence_alerts = next;
            }
        }
        UiAction::RetrySettingsSave => {
            let msg = app.pill_shared.borrow_mut().retry_settings();
            if let Some(ui) = &mut app.ui {
                ui.show_toast(msg);
            }
        }
        UiAction::ExportSettingsJson => {
            if let Some(path) = pick_save_json_dialog(hwnd, "velt-settings.json") {
                let json = serialize_settings_json(&app.pill_shared.borrow().settings);
                let result = if app.pill_shared.borrow().settings_warning().is_some() {
                    // In recovery mode a backup must never replace the protected original.
                    use std::io::Write;
                    std::fs::File::create_new(&path).and_then(|mut out| {
                        out.write_all(json.as_bytes())?;
                        out.sync_all()
                    })
                } else {
                    std::fs::write(&path, json)
                };
                let msg = match result {
                    Ok(()) => "配置已导出为 JSON 文件",
                    Err(ref err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        "备份文件已存在，请选择一个新文件名"
                    }
                    Err(_) => "导出配置文件失败，请检查目标路径权限",
                };
                if let Some(ui) = &mut app.ui {
                    ui.show_toast(msg);
                }
            }
        }
        UiAction::ImportSettingsJson => {
            if let Some(path) = pick_open_json_dialog(hwnd) {
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        if let Some(imported) = parse_settings_json(&text) {
                            apply_full_settings(
                                app,
                                hwnd,
                                imported,
                                "已导入配置；默认运行权限在下次手动启动生效",
                            );
                        } else if let Some(ui) = &mut app.ui {
                            ui.show_toast("配置文件格式无效");
                        }
                    }
                    Err(_) => {
                        if let Some(ui) = &mut app.ui {
                            ui.show_toast("读取配置文件失败");
                        }
                    }
                }
            }
        }
        UiAction::ResetSettingsDefault => {
            let defaults = VeltSettings::default();
            apply_full_settings(
                app,
                hwnd,
                defaults,
                "已恢复出厂默认设置（已保留看门狗规则）",
            );
        }
        UiAction::ToggleCpuUseUtility => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.cpu_use_utility = !st.settings.cpu_use_utility;
                st.save_settings();
                st.settings.cpu_use_utility
            };
            if let Some(collector) = &app.collector {
                collector.set_cpu_use_utility(next);
            }
            if let Some(ui) = &mut app.ui {
                ui.cpu_use_utility = next;
                ui.show_toast(if next {
                    "已切换为按处理器效用计算 CPU 占用"
                } else {
                    "已切换为标准 CPU 占用计算"
                });
            }
        }
        UiAction::RequestElevation => app.execute_palette_command("elevate"),
        UiAction::ToggleLeakDetection => {
            let enabled = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.leak_detection_enabled = !st.settings.leak_detection_enabled;
                st.save_settings();
                st.settings.leak_detection_enabled
            };
            app.state.leak_detector.set_enabled(enabled);
            app.state.view_rev = app.state.view_rev.wrapping_add(1);
            if let Some(ui) = &mut app.ui {
                ui.leak_detection_enabled = enabled;
                ui.sync_anomaly_notifications(&app.state.leak_detector);
                ui.show_toast(if enabled {
                    "已开启进程异常检测"
                } else {
                    "已关闭进程异常检测"
                });
            }
        }
        UiAction::ToggleHoverPauseSort => {
            let enabled = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.hover_pause_sort = !st.settings.hover_pause_sort;
                st.save_settings();
                st.settings.hover_pause_sort
            };
            if let Some(ui) = &mut app.ui {
                ui.hover_pause_sort = enabled;
                ui.show_toast(if enabled {
                    "已开启悬停暂停排序"
                } else {
                    "已关闭悬停暂停排序"
                });
            }
        }
        UiAction::OpenColPicker => {
            if let Some(ui) = &mut app.ui {
                ui.col_menu_open = false;
                ui.close_context_menu();
                ui.col_picker_open = true;
            }
        }
        UiAction::CloseColPicker => {
            if let Some(ui) = &mut app.ui {
                ui.col_picker_open = false;
            }
        }
        UiAction::ToggleExtraProcCol(bit) => {
            let next_mask = {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.proc_extra_cols ^= bit;
                st.save_settings();
                st.settings.proc_extra_cols
            };
            if let Some(collector) = &app.collector {
                collector.set_extra_cols_mask(next_mask);
                collector.refresh();
            }
            if let Some(ui) = &mut app.ui {
                ui.proc_extra_cols = next_mask;
            }
        }
        UiAction::ResetProcCols => {
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.reset_proc_columns();
                st.save_settings();
            }
            if let Some(collector) = &app.collector {
                collector.set_extra_cols_mask(0);
            }
            if let Some(ui) = &mut app.ui {
                let defaults = velt_core::VeltSettings::default();
                ui.show_col_status = defaults.proc_col_status;
                ui.show_col_gpu = defaults.proc_col_gpu;
                ui.show_col_disk = defaults.proc_col_disk;
                ui.show_col_net = defaults.proc_col_net;
                ui.show_col_threads = defaults.proc_col_threads;
                ui.proc_extra_cols = defaults.proc_extra_cols;
                ui.show_toast("已恢复默认进程列");
            }
        }
        UiAction::RestoreLeakIgnored(idx) => {
            let removed = {
                let mut st = app.pill_shared.borrow_mut();
                if idx < st.settings.leak_ignored_processes.len() {
                    let name = st.settings.leak_ignored_processes.remove(idx);
                    st.save_settings();
                    Some(name)
                } else {
                    None
                }
            };
            if let Some(name) = removed {
                app.state.leak_detector.unignore_process(&name);
                app.state.view_rev = app.state.view_rev.wrapping_add(1);
                if let Some(ui) = &mut app.ui {
                    if idx < ui.leak_ignored_processes.len() {
                        ui.leak_ignored_processes.remove(idx);
                    }
                    ui.show_toast(super::concat_str("已恢复监测 ", &name, ""));
                }
            }
        }
        UiAction::RestoreAllLeakIgnored => {
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.leak_ignored_processes.clear();
                st.save_settings();
            }
            app.state.leak_detector.set_ignored_names(Vec::new());
            app.state.view_rev = app.state.view_rev.wrapping_add(1);
            if let Some(ui) = &mut app.ui {
                ui.leak_ignored_processes.clear();
                ui.show_toast("已清空资源泄漏忽略列表");
            }
        }
        UiAction::WinMinimize => {
            // SAFETY: hwnd is the live main window; SW_MINIMIZE preserves its state.
            unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            return Some(DispatchFlow::ReturnEarly);
        }
        UiAction::WinMaximize => toggle_maximize_window(hwnd),
        UiAction::WinClose => {
            close_window(hwnd);
            return Some(DispatchFlow::ReturnEarly);
        }
        _ => return None,
    }
    Some(DispatchFlow::Continue)
}
