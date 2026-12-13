//! Model-page actions: refresh, unload, pause, stop and VRAM budgets.

use std::time::{Duration, Instant};

use velt_ai::RuntimeKind;
use velt_ui::UiAction;
use windows::Win32::Foundation::HWND;

use super::DispatchFlow;
use crate::VeltApp;

fn toast(app: &mut VeltApp, message: String) {
    if let Some(ui) = &mut app.ui {
        ui.show_toast(message);
    }
}

fn arm(app: &mut VeltApp, key: &str, label: &str) -> bool {
    let now = Instant::now();
    if let Some((armed_key, at)) = &app.ai_confirm
        && armed_key == key
        && now.saturating_duration_since(*at) <= Duration::from_secs(5)
    {
        app.ai_confirm = None;
        if let Some(ui) = &mut app.ui {
            ui.ai_armed = None;
        }
        return true;
    }
    app.ai_confirm = Some((key.to_owned(), now));
    if let Some(ui) = &mut app.ui {
        ui.ai_armed = Some(key.into());
        ui.show_toast(format!("再次点击「结束」确认停止 {label}"));
    }
    false
}

fn monitor_refresh(app: &VeltApp) {
    if let Some(monitor) = &app.ai_monitor {
        monitor.refresh();
    }
}

pub(crate) fn handle(app: &mut VeltApp, hwnd: HWND, action: &UiAction) -> Option<DispatchFlow> {
    let _ = hwnd;
    match action {
        UiAction::AiUnloadModel { base, model, kind } => {
            let runtime = app.ui.as_ref().and_then(|ui| {
                ui.ai.as_ref().and_then(|snapshot| {
                    snapshot
                        .runtimes
                        .iter()
                        .find(|runtime| runtime.base.as_str() == base.as_ref())
                })
            });
            let Some(runtime) = runtime else {
                toast(app, "服务状态已变化，请刷新后重试".to_owned());
                return Some(DispatchFlow::Continue);
            };
            let kind = RuntimeKind::ALL
                .get(*kind as usize)
                .copied()
                .unwrap_or(runtime.kind);
            match velt_ai::unload_model(kind, &runtime.base, model, app.ai_audit_path.as_deref()) {
                Ok(message) => toast(app, message),
                Err(error) => toast(app, error.to_string()),
            }
            monitor_refresh(app);
        }
        UiAction::AiPauseRuntime {
            key,
            pid,
            create_time,
            paused,
        } => {
            let found = app.ui.as_ref().is_some_and(|ui| {
                ui.ai.as_ref().is_some_and(|snapshot| {
                    snapshot.runtimes.iter().any(|runtime| {
                        runtime.key.as_str() == key.as_ref()
                            && runtime.host_pid == *pid
                            && runtime.host_create_time == *create_time
                    })
                })
            });
            if !found {
                toast(app, "服务状态已变化，请刷新后重试".to_owned());
                return Some(DispatchFlow::Continue);
            }
            let Some(snapshot) = app.state.latest.clone() else {
                toast(app, "等待系统采样完成后重试".to_owned());
                return Some(DispatchFlow::Continue);
            };
            let pids = app.ui.as_ref().and_then(|ui| {
                ui.ai.as_ref().and_then(|snapshot| {
                    snapshot
                        .runtimes
                        .iter()
                        .find(|runtime| runtime.key.as_str() == key.as_ref())
                        .map(|runtime| runtime.pids.clone())
                })
            });
            let pids = pids.unwrap_or_else(|| vec![(*pid, *create_time)]);
            let mut done = 0usize;
            let target = if *paused {
                velt_ai::resume_runtime
            } else {
                velt_ai::pause_runtime
            };
            for (member, created) in &pids {
                if target(&snapshot, *member, *created, app.ai_audit_path.as_deref()).is_ok() {
                    done += 1;
                }
            }
            toast(
                app,
                if *paused {
                    format!("已恢复 {done} 个进程")
                } else {
                    format!("已暂停 {done} 个进程")
                },
            );
            monitor_refresh(app);
        }
        UiAction::AiStopRuntime {
            key,
            pid,
            create_time,
            label,
        } => {
            let found = app.ui.as_ref().is_some_and(|ui| {
                ui.ai.as_ref().is_some_and(|snapshot| {
                    snapshot.runtimes.iter().any(|runtime| {
                        runtime.key.as_str() == key.as_ref()
                            && runtime.host_pid == *pid
                            && runtime.host_create_time == *create_time
                    })
                })
            });
            if !found {
                toast(app, "服务状态已变化，请刷新后重试".to_owned());
                return Some(DispatchFlow::Continue);
            }
            if !arm(app, key, label) {
                return Some(DispatchFlow::Continue);
            }
            let Some(snapshot) = app.state.latest.clone() else {
                toast(app, "等待系统采样完成后重试".to_owned());
                return Some(DispatchFlow::Continue);
            };
            match velt_ai::stop_runtime(&snapshot, *pid, *create_time, app.ai_audit_path.as_deref())
            {
                Ok(message) => toast(app, message),
                Err(error) => toast(app, error.to_string()),
            }
            monitor_refresh(app);
        }
        UiAction::AiPauseProject { key, paused } => {
            let Some(project) = app.ui.as_ref().and_then(|ui| {
                ui.ai.as_ref().and_then(|snapshot| {
                    snapshot
                        .projects
                        .iter()
                        .find(|project| project.key.as_str() == key.as_ref())
                })
            }) else {
                toast(app, "项目状态已变化，请刷新后重试".to_owned());
                return Some(DispatchFlow::Continue);
            };
            let Some(snapshot) = app.state.latest.clone() else {
                toast(app, "等待系统采样完成后重试".to_owned());
                return Some(DispatchFlow::Continue);
            };
            let mut done = 0usize;
            let mut failed = 0usize;
            for (pid, created) in &project.pids {
                let outcome = if *paused {
                    velt_ai::resume_runtime(&snapshot, *pid, *created, app.ai_audit_path.as_deref())
                } else {
                    velt_ai::pause_runtime(&snapshot, *pid, *created, app.ai_audit_path.as_deref())
                };
                if outcome.is_ok() {
                    done += 1;
                } else {
                    failed += 1;
                }
            }
            toast(app, format!("{} 个项目进程已处理，{failed} 个失败", done));
            monitor_refresh(app);
        }
        UiAction::AiStopProject { key, label } => {
            let pids = app.ui.as_ref().and_then(|ui| {
                ui.ai.as_ref().and_then(|snapshot| {
                    snapshot
                        .projects
                        .iter()
                        .find(|project| project.key.as_str() == key.as_ref())
                        .map(|project| project.pids.clone())
                })
            });
            let Some(pids) = pids else {
                toast(app, "项目状态已变化，请刷新后重试".to_owned());
                return Some(DispatchFlow::Continue);
            };
            if !arm(app, key, label) {
                return Some(DispatchFlow::Continue);
            }
            let Some(snapshot) = app.state.latest.clone() else {
                toast(app, "等待系统采样完成后重试".to_owned());
                return Some(DispatchFlow::Continue);
            };
            let mut killed = 0usize;
            let mut failed = 0usize;
            for (pid, created) in pids {
                match velt_ai::stop_runtime(&snapshot, pid, created, app.ai_audit_path.as_deref()) {
                    Ok(_) => killed += 1,
                    Err(_) => failed += 1,
                }
            }
            toast(
                app,
                format!("已结束 {killed} 个进程，{failed} 个失败或受保护"),
            );
            monitor_refresh(app);
        }
        _ => return None,
    }
    Some(DispatchFlow::Continue)
}
