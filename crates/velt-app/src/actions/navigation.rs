use crate::VeltApp;
use velt_core::run_new_task;
use velt_state::{SortColumn, ViewMode};
use velt_ui::{ActiveTab, FocusedInput, UiAction};
use windows::Win32::Foundation::HWND;

use super::DispatchFlow;

pub(crate) fn open_pro_inspector(app: &mut VeltApp, pid: u32) {
    app.state.select_process(pid);
    app.state.mode = ViewMode::Pro;
    if let Some(ui) = &mut app.ui {
        ui.drawer_open = true;
        ui.set_active_tab(ActiveTab::Processes);
        ui.reset_drawer_scroll();
    }
    app.refresh_selected_detail();
}

pub(crate) fn submit_run_modal(app: &mut VeltApp) {
    let (cmd, admin) = app
        .ui
        .as_ref()
        .map(|u| (u.run_input.clone(), u.run_as_admin))
        .unwrap_or_default();
    if let Some(ui) = &mut app.ui {
        ui.run_modal_open = false;
        ui.clear_text_focus();
    }
    if !cmd.trim().is_empty() {
        let launched = app.launched_command.clone();
        app.run_task(move || match run_new_task(&cmd, admin) {
            Ok(()) => {
                if let Ok(mut slot) = launched.lock() {
                    *slot = Some(cmd.clone());
                }
                super::concat_str("已启动: ", cmd.trim(), "")
            }
            Err(e) => super::fmt_err("启动失败", &e),
        });
    }
}

pub(crate) fn handle(app: &mut VeltApp, hwnd: HWND, action: &UiAction) -> Option<DispatchFlow> {
    match action {
        UiAction::SelectTab(tab) => app.select_tab(*tab),
        UiAction::TogglePerfCompact => {
            if let Some(ui) = &mut app.ui {
                ui.set_perf_compact(!ui.perf_compact());
            }
        }
        UiAction::SelectMetric(metric) => {
            if let Some(ui) = &mut app.ui {
                ui.active_metric = *metric;
                ui.reset_scroll();
            }
            app.sync_history_subscription();
        }
        UiAction::JumpPerfMetric(metric) => {
            app.select_tab(ActiveTab::Performance);
            if let Some(ui) = &mut app.ui {
                ui.set_perf_compact(false);
                ui.active_metric = *metric;
                ui.reset_scroll();
            }
            app.sync_history_subscription();
        }
        UiAction::SetMode(mode) => {
            app.state.mode = *mode;
            if let Some(ui) = &mut app.ui {
                ui.drawer_open = *mode == ViewMode::Pro;
            }
            app.clear_selection_if_hidden();
            app.refresh_selected_detail();
        }
        UiAction::SetFilter(filter) => {
            app.state.filter = *filter;
            app.state.leak_filter_only = false;
            if let Some(ui) = &mut app.ui {
                ui.reset_scroll();
            }
            app.clear_selection_if_hidden();
        }
        UiAction::ToggleTreeView => {
            app.state.tree_view = !app.state.tree_view;
            if let Some(ui) = &mut app.ui {
                ui.reset_scroll();
            }
        }
        UiAction::ToggleCategory(category) => {
            app.state.toggle_category_collapsed(*category);
            app.clear_selection_if_hidden();
        }
        UiAction::ToggleCpuGrid => {
            if let Some(ui) = &mut app.ui {
                ui.cpu_grid_mode = !ui.cpu_grid_mode;
                ui.reset_scroll();
            }
        }
        UiAction::SetCpuGrid(grid) => {
            if let Some(ui) = &mut app.ui {
                if ui.cpu_grid_mode != *grid {
                    ui.trigger_tab_fade();
                }
                ui.cpu_grid_mode = *grid;
                ui.reset_scroll();
            }
        }
        UiAction::SelectCpuCore(core) => {
            if let Some(ui) = &mut app.ui {
                ui.selected_cpu_core = *core;
            }
        }
        UiAction::DismissAnomalyBanner => {
            if let Some(ui) = &mut app.ui {
                ui.anomaly_banner_dismissed_count = app.state.leak_alerts().len();
            }
        }
        UiAction::ZoomHistoryIn => {
            if let Some(ui) = &mut app.ui {
                let cx = ui.history_plot.x + ui.history_plot.w * 0.5;
                ui.zoom_history_at(cx, 1.0);
            }
        }
        UiAction::ZoomHistoryOut => {
            if let Some(ui) = &mut app.ui {
                let cx = ui.history_plot.x + ui.history_plot.w * 0.5;
                ui.zoom_history_at(cx, -1.0);
            }
        }
        UiAction::CycleSort => {
            let next = match app.state.sort {
                SortColumn::Memory => SortColumn::Cpu,
                SortColumn::Cpu => SortColumn::Name,
                _ => SortColumn::Memory,
            };
            app.state.sort = next;
            app.state.sort_asc = next.default_asc();
            app.state.view_rev = app.state.view_rev.wrapping_add(1);
        }
        UiAction::SortBy(col) => {
            app.state.toggle_sort(*col);
        }
        UiAction::TogglePause => {
            app.state.paused = !app.state.paused;
        }
        UiAction::CloseDrawer => {
            if let Some(ui) = &mut app.ui {
                ui.drawer_open = false;
            }
            app.detail_request = None;
        }
        UiAction::ToggleDrawer => {
            let opened = if let Some(ui) = &mut app.ui {
                ui.drawer_open = !ui.drawer_open;
                ui.drawer_open
            } else {
                false
            };
            if opened {
                app.refresh_selected_detail();
            } else {
                app.detail_request = None;
            }
        }
        UiAction::JumpSettingsSection(idx) => {
            if let Some(ui) = &mut app.ui {
                ui.set_settings_category(*idx);
            }
        }
        UiAction::OpenProInspectorPid(pid) => open_pro_inspector(app, *pid),
        UiAction::SelectNetAdapter(luid) => {
            {
                let mut st = app.pill_shared.borrow_mut();
                st.settings.selected_net_adapter_luid = *luid;
                st.save_settings();
            }
            let label = if let Some(target) = *luid {
                app.state
                    .latest
                    .as_ref()
                    .and_then(|s| s.summary.net_adapters.iter().find(|a| a.luid == target))
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| "所选网卡".to_owned())
            } else {
                "全部活动网卡".to_owned()
            };
            app.state.select_net_adapter(*luid);
            if let Some(collector) = &app.collector {
                collector.set_net_adapter(*luid);
            }
            if let Some(ui) = &mut app.ui {
                ui.show_toast(super::concat_str("网络监控已切换为: ", &label, ""));
            }
            app.ensure_animating(hwnd);
        }
        UiAction::SelectGpu(luid) => {
            app.state.select_gpu(*luid);
            app.ensure_animating(hwnd);
        }
        UiAction::SelectDisk(disk_idx) => {
            let instance = disk_idx.and_then(|idx| {
                app.state
                    .latest
                    .as_ref()
                    .and_then(|s| s.summary.disks.get(idx))
                    .map(|d| d.instance.clone())
            });
            app.state.select_disk(instance);
            if let Some(ui) = &mut app.ui {
                ui.list_scroll.offset = 0.0;
            }
            app.ensure_animating(hwnd);
        }
        UiAction::ToggleColMenu => {
            if let Some(ui) = &mut app.ui {
                ui.col_menu_open = !ui.col_menu_open;
            }
        }
        UiAction::ToggleProcCol(idx) => {
            let next = {
                let mut st = app.pill_shared.borrow_mut();
                let next = match *idx {
                    0 => {
                        st.settings.proc_col_status = !st.settings.proc_col_status;
                        st.settings.proc_col_status
                    }
                    1 => {
                        st.settings.proc_col_gpu = !st.settings.proc_col_gpu;
                        st.settings.proc_col_gpu
                    }
                    2 => {
                        st.settings.proc_col_disk = !st.settings.proc_col_disk;
                        st.settings.proc_col_disk
                    }
                    3 => {
                        st.settings.proc_col_net = !st.settings.proc_col_net;
                        st.settings.proc_col_net
                    }
                    4 => {
                        st.settings.proc_col_threads = !st.settings.proc_col_threads;
                        st.settings.proc_col_threads
                    }
                    _ => return Some(DispatchFlow::Continue),
                };
                st.save_settings();
                next
            };
            if let Some(ui) = &mut app.ui {
                match *idx {
                    0 => ui.show_col_status = next,
                    1 => ui.show_col_gpu = next,
                    2 => ui.show_col_disk = next,
                    3 => ui.show_col_net = next,
                    4 => ui.show_col_threads = next,
                    _ => {}
                }
            }
        }
        UiAction::OpenRunModal => {
            if let Some(ui) = &mut app.ui {
                ui.col_menu_open = false;
                ui.run_modal_open = true;
                ui.set_focused_input(FocusedInput::RunInput);
            }
        }
        UiAction::ExportCsv(tab) => {
            let default_name = match tab {
                ActiveTab::Processes => "velt-processes.csv",
                ActiveTab::Startup => "velt-startup.csv",
                _ => "velt-export.csv",
            };
            if let Some(ui) = &mut app.ui {
                ui.col_menu_open = false;
            }
            #[cfg(test)]
            let destination = if app.input_probe.is_some() {
                Some(String::new())
            } else {
                crate::pick_save_csv_dialog(hwnd, default_name)
            };
            #[cfg(not(test))]
            let destination = crate::pick_save_csv_dialog(hwnd, default_name);
            if let Some(path) = destination {
                let csv_data = match tab {
                    ActiveTab::Processes => {
                        let cols = app.ui.as_ref().map_or(
                            velt_state::ProcessCsvColumns {
                                show_pid: app.state.mode == ViewMode::Pro,
                                show_status: true,
                                show_gpu: false,
                                show_disk: true,
                                show_net: true,
                                show_threads: false,
                            },
                            |u| velt_state::ProcessCsvColumns {
                                show_pid: app.state.mode == ViewMode::Pro,
                                show_status: u.show_col_status,
                                show_gpu: u.show_col_gpu,
                                show_disk: u.show_col_disk,
                                show_net: u.show_col_net,
                                show_threads: u.show_col_threads,
                            },
                        );
                        app.state.process_csv(cols)
                    }
                    ActiveTab::Startup => {
                        let empty = Vec::new();
                        let startups = app.ui.as_ref().map_or(&empty, |u| &u.startups);
                        velt_state::export_startup_csv(startups)
                    }
                    _ => String::new(),
                };
                #[cfg(test)]
                if let Some(probe) = &mut app.input_probe {
                    probe.csv = Some(csv_data);
                    return Some(DispatchFlow::Continue);
                }
                let msg = match std::fs::write(&path, csv_data.as_bytes()) {
                    Ok(()) => super::concat_str("已导出 CSV: ", &path, ""),
                    Err(e) => super::fmt_err("导出 CSV 失败", &e),
                };
                if let Some(ui) = &mut app.ui {
                    ui.show_toast(msg);
                }
            }
        }
        UiAction::CloseRunModal => {
            if let Some(ui) = &mut app.ui {
                ui.run_modal_open = false;
                ui.clear_text_focus();
            }
        }
        UiAction::ToggleRunAsAdmin => {
            if let Some(ui) = &mut app.ui {
                ui.run_as_admin = !ui.run_as_admin;
            }
        }
        UiAction::SubmitRunModal => submit_run_modal(app),
        UiAction::FocusSearch | UiAction::FocusRunInput => {}
        UiAction::ClearSearch => {
            app.state.search_query.clear();
            app.clear_selection_if_hidden();
            if let Some(ui) = &mut app.ui {
                ui.set_focused_input(FocusedInput::Search);
                ui.reset_scroll();
            }
        }
        UiAction::ToggleMessageDetails => {
            if let Some(ui) = &mut app.ui {
                ui.toggle_message_details();
            }
        }
        UiAction::OpenPalette => {
            if let Some(ui) = &mut app.ui {
                ui.palette_open = true;
                ui.palette_input.clear();
                ui.palette_selected = 0;
                ui.text_selected_all = false;
            }
        }
        UiAction::ClosePalette => {
            if let Some(ui) = &mut app.ui {
                ui.palette_open = false;
                ui.text_selected_all = false;
            }
        }
        UiAction::ClearPaletteInput => {
            if let Some(ui) = &mut app.ui {
                ui.palette_input.clear();
                ui.palette_selected = 0;
                ui.text_selected_all = false;
            }
        }
        UiAction::ExecutePaletteIdx(idx) => app.fill_palette_suggestion(*idx),
        _ => return None,
    }
    Some(DispatchFlow::Continue)
}
