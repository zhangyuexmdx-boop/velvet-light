use velt_core::{
    MemoryCleanMode, MemoryCleanTargets, ONE_DAY_SECS, SEVEN_DAYS_SECS, now_unix_secs,
};
use velt_ui::{HistoryViewMode, UiAction};
use windows::Win32::Foundation::HWND;

use super::DispatchFlow;
use crate::VeltApp;

pub(crate) fn handle(app: &mut VeltApp, hwnd: HWND, action: &UiAction) -> Option<DispatchFlow> {
    match *action {
        UiAction::ToggleMemTarget(idx) => {
            if let Some(ui) = &mut app.ui {
                match idx {
                    0 => ui.mem_targets.working_sets = !ui.mem_targets.working_sets,
                    1 => {
                        ui.mem_targets.low_priority_standby = !ui.mem_targets.low_priority_standby;
                    }
                    2 => ui.mem_targets.standby_list = !ui.mem_targets.standby_list,
                    3 => ui.mem_targets.system_file_cache = !ui.mem_targets.system_file_cache,
                    4 => ui.mem_targets.modified_page_list = !ui.mem_targets.modified_page_list,
                    5 => ui.mem_targets.combine_pages = !ui.mem_targets.combine_pages,
                    _ => {}
                }
                let mut st = app.pill_shared.borrow_mut();
                st.settings.mem_clean_targets = ui.mem_targets;
                st.save_settings();
            }
        }
        UiAction::ApplyMemPreset(preset) => {
            let targets = match preset {
                1 => MemoryCleanTargets::deep(),
                2 => MemoryCleanTargets {
                    working_sets: true,
                    low_priority_standby: false,
                    standby_list: false,
                    system_file_cache: false,
                    modified_page_list: false,
                    combine_pages: false,
                },
                _ => MemoryCleanTargets::gentle(),
            };
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.mem_clean_targets = targets;
                st.save_settings();
            }
            if let Some(ui) = &mut app.ui {
                ui.mem_targets = targets;
            }
        }
        UiAction::CleanMemoryCustom => {
            if let Some(targets) = app.ui.as_ref().map(|u| u.mem_targets) {
                app.run_memory_clean_targets(targets);
            }
        }
        UiAction::SetMemoryCleanMode(deep) => {
            if let Some(ui) = &mut app.ui {
                ui.mem_clean_deep = deep;
            }
            app.ensure_animating(hwnd);
        }
        UiAction::CleanSystemMemory => {
            app.run_memory_clean(MemoryCleanMode::Gentle);
        }
        UiAction::SetHistoryMetric(metric) => {
            if let Some(ui) = &mut app.ui {
                ui.history_metric = metric;
                ui.history_pinned_idx = None;
            }
            app.ensure_animating(hwnd);
        }
        UiAction::SetHistoryWindow7d(is_7d) => {
            if let Some(ui) = &mut app.ui {
                ui.history_window_7d = is_7d;
                ui.set_history_zoom(None);
            }
            app.ensure_animating(hwnd);
        }
        UiAction::SetHistoryViewMode(mode) => {
            if let Some(ui) = &mut app.ui {
                ui.history_view_mode = mode;
                ui.reset_scroll();
            }
            app.ensure_animating(hwnd);
        }
        UiAction::ResetHistoryZoom => {
            if let Some(ui) = &mut app.ui {
                ui.set_history_zoom(None);
            }
            app.ensure_animating(hwnd);
        }
        UiAction::JumpToHistoryRange(start, end) => {
            if let Some(ui) = &mut app.ui {
                let now = now_unix_secs();
                if start < now.saturating_sub(ONE_DAY_SECS) {
                    ui.history_window_7d = true;
                }
                ui.history_view_mode = HistoryViewMode::System;
                ui.set_history_zoom(Some((start, end)));
            }
            app.ensure_animating(hwnd);
        }
        UiAction::SelectWatchProgram(idx) => {
            if let Some(ui) = &mut app.ui {
                ui.watch_selected_prog = idx;
                ui.watch_selected_run = 0;
                ui.watch_compare_run = None;
                ui.reset_scroll();
            }
            app.ensure_animating(hwnd);
        }
        UiAction::SelectWatchRun(idx) => {
            if let Some(ui) = &mut app.ui {
                ui.watch_selected_run = idx;
                if ui.watch_compare_run == Some(idx) {
                    ui.watch_compare_run = None;
                }
            }
            app.ensure_animating(hwnd);
        }
        UiAction::SelectWatchCompareRun(opt) => {
            if let Some(ui) = &mut app.ui {
                ui.watch_compare_run = opt;
            }
            app.ensure_animating(hwnd);
        }
        UiAction::SetWatchMetric(m) => {
            if let Some(ui) = &mut app.ui {
                ui.watch_metric = m;
            }
            app.ensure_animating(hwnd);
        }
        UiAction::TogglePinHistoryPoint => {
            if let Some(ui) = &mut app.ui {
                let now = now_unix_secs();
                let cutoff = now.saturating_sub(if ui.history_window_7d {
                    SEVEN_DAYS_SECS
                } else {
                    ONE_DAY_SECS
                });
                let cnt = ui
                    .history_points
                    .iter()
                    .filter(|p| p.timestamp_secs >= cutoff)
                    .count();
                if cnt > 0 {
                    if ui.history_pinned_idx.is_some() {
                        ui.history_pinned_idx = None;
                    } else {
                        let idx = ui.history_hover_idx.unwrap_or(cnt - 1).min(cnt - 1);
                        ui.history_pinned_idx = Some(idx);
                    }
                }
            }
        }
        _ => return None,
    }
    Some(DispatchFlow::Continue)
}
