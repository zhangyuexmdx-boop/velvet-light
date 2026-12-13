use velt_core::{
    compute_file_sha256, empty_working_set_for_instance, inspect_process, resume_thread,
    set_efficiency_mode_for_instance, set_process_priority_for_instance, suspend_thread,
    terminate_process_tree,
};
use velt_ui::UiAction;
use windows::Win32::Foundation::HWND;

use super::{DispatchFlow, fmt_err};
use crate::{VeltApp, open_file_location, resolve_process_path};

/// Build a read-only confirmation from the displayed snapshot. The first
/// request and the final click must resolve to the same process instances
/// and listening endpoints. An unknown creation time cannot be confirmed.
fn preview(
    app: &VeltApp,
    pid: u32,
    created: i64,
    tree: bool,
    source_port: Option<std::sync::Arc<velt_ui::PortKey>>,
) -> Option<velt_ui::ProcessEndPreview> {
    let snapshot = app.state.latest.as_ref()?;
    if pid <= 4 || created <= 0 || !app.state.is_process_live((pid, created)) {
        return None;
    }
    let root = snapshot
        .processes
        .iter()
        .find(|p| (p.pid, p.create_time) == (pid, created))?;
    if source_port
        .as_ref()
        .is_some_and(|key| key.pid != pid || !snapshot.ports.iter().any(|port| key.matches(port)))
    {
        return None;
    }
    let mut members = vec![(pid, created)];
    let mut ids = std::collections::HashSet::from([pid]);
    if tree {
        let mut children = std::collections::HashMap::<u32, Vec<_>>::new();
        for sample in &snapshot.processes {
            children.entry(sample.ppid).or_default().push(sample);
        }
        let mut index = 0;
        while let Some(&(parent, born)) = members.get(index) {
            index += 1;
            for child in children.remove(&parent).into_iter().flatten() {
                if child.pid <= 4 || child.create_time < born || !ids.insert(child.pid) {
                    return None;
                }
                members.push((child.pid, child.create_time));
            }
        }
        members.sort_unstable();
    }
    let mut ports: Vec<_> = snapshot
        .ports
        .iter()
        .filter(|p| ids.contains(&p.pid))
        .map(velt_ui::PortKey::from_port)
        .collect();
    ports.sort_by(|a, b| {
        (a.pid, a.local_port, &a.local_addr).cmp(&(b.pid, b.local_port, &b.local_addr))
    });
    Some(velt_ui::ProcessEndPreview {
        root: (pid, created),
        name: root.name.clone(),
        tree,
        members,
        ports,
        source_port,
    })
}

pub(super) fn request_end(
    app: &mut VeltApp,
    pid: u32,
    created: i64,
    tree: bool,
    source_port: Option<std::sync::Arc<velt_ui::PortKey>>,
) {
    let request = preview(app, pid, created, tree, source_port);
    if let Some(ui) = &mut app.ui {
        if let Some(request) = request {
            ui.open_process_end_confirm(request);
        } else {
            ui.show_toast("进程或监听端点已变化，无法确认操作范围");
        }
    }
}

#[inline(never)]
fn kill_tree_task(app: &mut VeltApp, pid: u32, snap: std::sync::Arc<velt_core::SystemSnapshot>) {
    app.run_task(move || match terminate_process_tree(pid, &snap.processes) {
        Ok(n) => super::fmt_u64("已结束进程树 (", n as u64, " 个进程)"),
        Err(e) => fmt_err("结束进程树失败", &e),
    });
}

#[inline(never)]
fn toast_result(
    app: &mut VeltApp,
    res: Result<(), velt_core::CoreError>,
    refresh_detail: bool,
    ok_msg: String,
    err_prefix: &str,
) {
    let msg = match res {
        Ok(()) => {
            if refresh_detail {
                app.detail_request = None;
                app.refresh_selected_detail();
            }
            ok_msg
        }
        Err(e) => fmt_err(err_prefix, &e),
    };
    if let Some(ui) = &mut app.ui {
        ui.show_toast(msg);
    }
}

pub(crate) fn handle(app: &mut VeltApp, hwnd: HWND, action: &UiAction) -> Option<DispatchFlow> {
    match *action {
        UiAction::SelectProcess(pid, create_time) => {
            app.state.select_process_instance(pid, create_time);
            if let Some(ui) = &mut app.ui {
                ui.reset_drawer_scroll();
            }
            app.refresh_selected_detail();
        }
        UiAction::ToggleExpandPid(pid) => {
            if app.state.tree_view {
                app.state.toggle_tree_node(pid);
            } else if let Some(name) = app
                .state
                .latest
                .as_ref()
                .and_then(|s| s.processes.iter().find(|p| p.pid == pid))
                .map(|p| p.name.clone())
            {
                app.state.toggle_group_expanded(&name);
            }
        }
        UiAction::SetDrawerTab(dt) => {
            app.state.drawer_tab = dt;
            if let Some(ui) = &mut app.ui {
                ui.reset_drawer_scroll();
            }
            app.refresh_selected_detail();
        }
        UiAction::SuspendThread(tid) => {
            let msg = match suspend_thread(tid) {
                Ok(()) => super::fmt_u64("已暂停线程 TID ", tid as u64, ""),
                Err(e) => super::fmt_err("暂停线程失败", &e),
            };
            if let Some(ui) = &mut app.ui {
                ui.show_toast(msg);
            }
            app.refresh_selected_detail();
        }
        UiAction::ResumeThread(tid) => {
            let msg = match resume_thread(tid) {
                Ok(()) => super::fmt_u64("已恢复线程 TID ", tid as u64, ""),
                Err(e) => super::fmt_err("恢复线程失败", &e),
            };
            if let Some(ui) = &mut app.ui {
                ui.show_toast(msg);
            }
            app.refresh_selected_detail();
        }
        UiAction::ToggleSuspendSelected => {
            if let Some((pid, created)) = app.state.selected_process {
                app.toggle_suspend_pid(pid, created);
            }
        }
        UiAction::ToggleSuspendPid(pid, created) => {
            app.toggle_suspend_pid(pid, created);
        }
        UiAction::OpenSelectedLocation => {
            if let Some(pid) = app.state.selected_pid() {
                let path = app.process_exe_path(pid);
                app.run_task(move || {
                    let path = resolve_process_path(pid, path);
                    let ok = open_file_location(&path);
                    (if ok {
                        "已在资源管理器中定位"
                    } else {
                        "无法打开进程目录"
                    })
                    .to_owned()
                });
            }
        }
        UiAction::OpenProcessLocationPid(pid) => {
            let path = app.process_exe_path(pid);
            app.run_task(move || {
                let path = resolve_process_path(pid, path);
                let ok = open_file_location(&path);
                (if ok {
                    "已在资源管理器中定位"
                } else {
                    "无法打开进程目录"
                })
                .to_owned()
            });
        }
        UiAction::CopyProcessPathPid(pid) => {
            let path = app.process_exe_path(pid);
            if path.is_empty() {
                let ticket = app.begin_copy();
                if let Some(worker) = &app.copy_path_worker {
                    worker.request((ticket, pid));
                } else if let Some(ui) = &mut app.ui {
                    ui.show_toast("无法启动路径查询");
                }
            } else {
                let ok = app.write_input_clipboard(hwnd, &path);
                if let Some(ui) = &mut app.ui {
                    ui.show_toast(if ok {
                        "已复制进程路径"
                    } else {
                        "复制失败"
                    });
                }
            }
        }
        UiAction::CopyProcessSha256Pid(pid) => {
            let path = app.process_exe_path(pid);
            let ticket = app.begin_copy();
            let clip_slot = app.pending_clipboard.clone();
            app.run_task(move || {
                let resolved = if !path.is_empty() {
                    path
                } else {
                    inspect_process(pid).map(|d| d.exe_path).unwrap_or_default()
                };
                if resolved.is_empty() {
                    return "无法获取进程可执行文件路径".to_owned();
                }
                match compute_file_sha256(&resolved) {
                    Ok(sha256) => {
                        clip_slot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .finish(ticket, sha256);
                        // The UI reports success only after the clipboard accepts the data.
                        String::new()
                    }
                    Err(e) => super::fmt_err("计算 SHA-256 失败", &e),
                }
            });
        }
        UiAction::CopyProcessPid(pid) => {
            let ok = app.write_input_clipboard(hwnd, &pid.to_string());
            if let Some(ui) = &mut app.ui {
                ui.show_toast(if ok {
                    super::fmt_u64("已复制 PID ", pid as u64, "")
                } else {
                    "复制失败".to_owned()
                });
            }
        }
        UiAction::SetEfficiencyModePid(pid, created, enabled) => {
            app.run_task(move || {
                match set_efficiency_mode_for_instance(pid, Some(created), enabled) {
                    Ok(()) => super::fmt_u64(
                        "PID ",
                        pid as u64,
                        if enabled {
                            " 已开启效率模式"
                        } else {
                            " 已关闭效率模式"
                        },
                    ),
                    Err(e) => super::fmt_err("设置效率模式失败", &e),
                }
            });
        }
        UiAction::EmptyWorkingSetPid(pid, created) => {
            app.run_task(
                move || match empty_working_set_for_instance(pid, Some(created)) {
                    Ok(()) => super::fmt_u64("已清理 PID ", pid as u64, " 闲置工作集"),
                    Err(e) => super::fmt_err("内存瘦身失败", &e),
                },
            );
        }
        UiAction::RevealAnomaly(key) => {
            if app.state.reveal_anomaly(key) {
                app.select_tab(velt_ui::ActiveTab::Processes);
                if let Some(ui) = &mut app.ui {
                    ui.drawer_open = true;
                    ui.reset_drawer_scroll();
                    ui.scroll_to_pid(&app.state, key.pid);
                    ui.clear_toast();
                }
                app.refresh_selected_detail();
            } else if let Some(ui) = &mut app.ui {
                ui.show_toast("该进程已退出");
            }
        }
        UiAction::MuteAnomaly(key) => {
            app.state.leak_detector.mute_instance(key);
            app.state.view_rev = app.state.view_rev.wrapping_add(1);
            if let Some(ui) = &mut app.ui {
                ui.dismiss_anomaly_notifications(key);
                ui.show_toast("本次运行不再提醒");
            }
        }
        UiAction::EndSelected | UiAction::EndTreeSelected => {
            if let Some((pid, created)) = app.state.selected_process {
                if app.is_pid_visible(pid) {
                    request_end(
                        app,
                        pid,
                        created,
                        matches!(action, UiAction::EndTreeSelected),
                        None,
                    );
                } else {
                    app.clear_selection_if_hidden();
                }
            }
        }
        UiAction::EndProcessPid(pid, created) | UiAction::KillProcessTreePid(pid, created) => {
            request_end(
                app,
                pid,
                created,
                matches!(action, UiAction::KillProcessTreePid(..)),
                None,
            );
        }
        UiAction::ConfirmEndProcess(ref expected) => {
            let (pid, created) = expected.root;
            if !app
                .ui
                .as_mut()
                .is_some_and(|ui| ui.take_delete_confirmation(action))
            {
                return Some(DispatchFlow::Continue);
            }
            if preview(
                app,
                pid,
                created,
                expected.tree,
                expected.source_port.clone(),
            )
            .as_ref()
                != Some(expected.as_ref())
            {
                if let Some(ui) = &mut app.ui {
                    ui.show_toast("进程或端口范围已变化，操作已取消");
                }
            } else if expected.tree {
                if let Some(snapshot) = app.state.latest.clone() {
                    kill_tree_task(app, pid, snapshot);
                }
            } else {
                app.terminate_pid_with_toast(pid, created);
            }
        }
        UiAction::JumpToPpid(ppid) => {
            if app.state.reveal_process(ppid) {
                if let Some(ui) = &mut app.ui {
                    ui.scroll_to_pid(&app.state, ppid);
                }
                app.refresh_selected_detail();
            } else if let Some(ui) = &mut app.ui {
                ui.show_toast(super::fmt_u64("父进程 PID ", ppid as u64, " 已退出"));
            }
        }
        UiAction::SetPrioritySelected(class) => {
            if let Some((pid, created)) = app.state.selected_process {
                let res = set_process_priority_for_instance(pid, Some(created), class);
                toast_result(
                    app,
                    res,
                    true,
                    super::fmt_u64("已更新 PID ", pid as u64, " 优先级"),
                    "修改优先级失败",
                );
            }
        }
        UiAction::SetProcessPriorityPid(pid, created, class) => {
            let res = set_process_priority_for_instance(pid, Some(created), class);
            let refresh = app.state.selected_pid() == Some(pid);
            toast_result(
                app,
                res,
                refresh,
                super::fmt_u64("已更新 PID ", pid as u64, " 优先级"),
                "修改优先级失败",
            );
        }
        UiAction::CopyCommandLine => {
            let text = app
                .ui
                .as_ref()
                .and_then(|u| u.selected_detail.as_ref())
                .map(|d| {
                    if !d.command_line.is_empty() {
                        d.command_line.clone()
                    } else {
                        d.exe_path.clone()
                    }
                })
                .unwrap_or_default();
            let msg = if !text.is_empty() && app.write_input_clipboard(hwnd, &text) {
                "已复制命令行"
            } else {
                "无可用命令行可复制"
            };
            if let Some(ui) = &mut app.ui {
                ui.show_toast(msg);
            }
        }
        UiAction::CopyProcessCommandLinePid(pid) => {
            let mut text = app
                .state
                .latest
                .as_ref()
                .and_then(|s| s.processes.iter().find(|p| p.pid == pid))
                .map(|p| {
                    if !p.command_line.is_empty() {
                        p.command_line.to_string()
                    } else {
                        p.exe_path.to_string()
                    }
                })
                .unwrap_or_default();
            if text.is_empty()
                && let Ok(detail) = inspect_process(pid)
            {
                text = if !detail.command_line.is_empty() {
                    detail.command_line
                } else {
                    detail.exe_path
                };
            }
            let msg = if !text.is_empty() && app.write_input_clipboard(hwnd, &text) {
                "已复制命令行"
            } else {
                "无可用命令行可复制"
            };
            if let Some(ui) = &mut app.ui {
                ui.show_toast(msg);
            }
        }

        UiAction::CopyProcessNamePid(pid) => {
            let name = app
                .state
                .latest
                .as_ref()
                .and_then(|s| s.processes.iter().find(|p| p.pid == pid))
                .map(|p| p.name.clone())
                .unwrap_or_default();
            let ok = !name.is_empty() && app.write_input_clipboard(hwnd, &name);
            if let Some(ui) = &mut app.ui {
                ui.show_toast(if ok {
                    super::concat_str("已复制名称 ", &name, "")
                } else {
                    "复制失败".to_owned()
                });
            }
        }
        UiAction::CopyProcessRowPid(pid) => {
            let detail = app
                .state
                .visible_process_items()
                .into_iter()
                .find(|item| item.category_header.is_none() && item.row.pid == pid)
                .map(|item| velt_state::format_process_row_detail(&item.row))
                .or_else(|| {
                    app.state
                        .latest
                        .as_ref()
                        .and_then(|s| s.processes.iter().find(|p| p.pid == pid))
                        .map(|p| {
                            velt_state::format_process_row_detail(&velt_state::ProcessRow::from(p))
                        })
                });
            let ok = detail
                .as_deref()
                .is_some_and(|text| app.write_input_clipboard(hwnd, text));
            if let Some(ui) = &mut app.ui {
                ui.show_toast(if ok {
                    "已复制进程整行详情"
                } else {
                    "复制失败"
                });
            }
        }
        _ => {}
    }
    Some(DispatchFlow::Continue)
}
