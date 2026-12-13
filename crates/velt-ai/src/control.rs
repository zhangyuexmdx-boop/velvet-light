//! Guarded control: unload models, pause work, stop a runtime.
//!
//! Every target is resolved against the last published snapshot, not accepted
//! as a bare PID from the UI. Core Windows processes and Velt itself are
//! refused before any native call, and every attempt is appended to an audit
//! trail.

use std::fmt;
use std::io::Write;
use std::path::Path;

use velt_core::{ProcessSample, SystemSnapshot};
use velt_core::{
    resume_process_for_instance, suspend_process_for_instance, terminate_process_tree,
};

use crate::RuntimeKind;
use crate::http;
use crate::json::write_json_string;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    Unsupported(String),
    Refused(String),
    Failed(String),
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(message) => f.write_str(message),
            Self::Refused(message) => f.write_str(message),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ControlError {}

const PROTECTED: &[&str] = &[
    "system",
    "registry",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "explorer.exe",
    "dwm.exe",
    "svchost.exe",
    "audiodg.exe",
];

fn is_protected(sample: &ProcessSample) -> bool {
    sample.pid <= 8
        || sample.pid == std::process::id()
        || PROTECTED.contains(&sample.name.to_ascii_lowercase().as_str())
}

fn find_instance(
    snapshot: &SystemSnapshot,
    pid: u32,
    created: i64,
) -> Result<&ProcessSample, ControlError> {
    let sample = snapshot
        .processes
        .iter()
        .find(|process| process.pid == pid && process.create_time == created)
        .ok_or_else(|| ControlError::Refused("目标进程已退出或身份已变化".to_owned()))?;
    if is_protected(sample) {
        return Err(ControlError::Refused(format!(
            "{} 属于系统关键进程，已拒绝",
            sample.name
        )));
    }
    Ok(sample)
}

pub fn unload_model(
    kind: RuntimeKind,
    base: &str,
    model: &str,
    audit: Option<&Path>,
) -> Result<String, ControlError> {
    if !kind.supports_unload() {
        return Err(ControlError::Unsupported(
            "该运行时不支持热卸载，请使用「停止服务」".to_owned(),
        ));
    }
    let mut body = String::with_capacity(model.len() + 48);
    body.push_str("{\"model\":");
    write_json_string(&mut body, model);
    body.push_str(",\"keep_alive\":0,\"stream\":false}");
    let result = http::post(base, "/api/generate", &body, 2_500)
        .and_then(|response| {
            if response.ok() {
                Ok(format!("已卸载 {model}"))
            } else {
                Err(format!("卸载失败（HTTP {}）", response.status))
            }
        })
        .map_err(ControlError::Failed);
    audit_line(audit, "unload", &format!("{model} @ {base}"), &result);
    result
}

pub fn free_gpu_memory(base: &str, audit: Option<&Path>) -> Result<String, ControlError> {
    let result = http::post(
        base,
        "/free",
        "{\"unload_models\":true,\"free_memory\":true}",
        2_500,
    )
    .and_then(|response| {
        if response.ok() {
            Ok("已请求 ComfyUI 释放显存".to_owned())
        } else {
            Err(format!("释放失败（HTTP {}）", response.status))
        }
    })
    .map_err(ControlError::Failed);
    audit_line(audit, "free", base, &result);
    result
}

pub fn pause_runtime(
    snapshot: &SystemSnapshot,
    pid: u32,
    created: i64,
    audit: Option<&Path>,
) -> Result<String, ControlError> {
    let sample = find_instance(snapshot, pid, created)?;
    let name = sample.name.clone();
    let result = suspend_process_for_instance(pid, Some(created))
        .map(|()| format!("已暂停 {name}"))
        .map_err(|error| ControlError::Failed(format!("暂停失败：{error}")));
    audit_line(audit, "pause", &format!("{name} ({pid})"), &result);
    result
}

pub fn resume_runtime(
    snapshot: &SystemSnapshot,
    pid: u32,
    created: i64,
    audit: Option<&Path>,
) -> Result<String, ControlError> {
    let sample = find_instance(snapshot, pid, created)?;
    let name = sample.name.clone();
    let result = resume_process_for_instance(pid, Some(created))
        .map(|()| format!("已恢复 {name}"))
        .map_err(|error| ControlError::Failed(format!("恢复失败：{error}")));
    audit_line(audit, "resume", &format!("{name} ({pid})"), &result);
    result
}

pub fn stop_runtime(
    snapshot: &SystemSnapshot,
    pid: u32,
    created: i64,
    audit: Option<&Path>,
) -> Result<String, ControlError> {
    let sample = find_instance(snapshot, pid, created)?;
    let name = sample.name.clone();
    let count = terminate_process_tree(pid, &snapshot.processes).map_err(|error| {
        ControlError::Failed(format!("结束失败：{error}（可能需要管理员权限）"))
    })?;
    let message = format!("已结束 {name} 及其 {count} 个子进程");
    audit_line(
        audit,
        "stop",
        &format!("{name} ({pid})"),
        &Ok(message.clone()),
    );
    Ok(message)
}

fn audit_line(
    path: Option<&Path>,
    action: &str,
    detail: &str,
    result: &Result<String, ControlError>,
) {
    let Some(path) = path else {
        return;
    };
    if let Ok(metadata) = std::fs::metadata(path)
        && metadata.len() > 256 * 1024
    {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        let _ = std::fs::rename(path, std::path::PathBuf::from(rotated));
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let outcome = match result {
        Ok(message) => message.as_str(),
        Err(error) => error.as_ref_label(),
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(
            file,
            "{}\t{action}\t{}\t{outcome}",
            velt_core::now_unix_secs(),
            detail
        );
    }
}

impl ControlError {
    fn as_ref_label(&self) -> &str {
        match self {
            Self::Unsupported(message) => message,
            Self::Refused(message) => message,
            Self::Failed(message) => message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sample;
    use velt_core::SystemSummary;

    fn snapshot(process: ProcessSample) -> SystemSnapshot {
        SystemSnapshot {
            timestamp_ms: 1,
            summary: SystemSummary::default(),
            processes: vec![process],
            ports: Vec::new(),
        }
    }

    #[test]
    fn refuses_core_and_stale_processes() {
        let system = snapshot(sample(4, "System", "", "", 0, 0.0, 0));
        assert!(matches!(
            pause_runtime(&system, 4, 100, None),
            Err(ControlError::Refused(_))
        ));
        let stale = snapshot(sample(100, "ollama.exe", "", "", 0, 0.0, 0));
        assert!(matches!(
            pause_runtime(&stale, 100, 999, None),
            Err(ControlError::Refused(_))
        ));
        let shell = snapshot(sample(100, "explorer.exe", "", "", 0, 0.0, 0));
        assert!(matches!(
            stop_runtime(&shell, 100, 100, None),
            Err(ControlError::Refused(_))
        ));
    }

    #[test]
    fn refuses_unload_for_runtimes_without_a_documented_api() {
        assert!(matches!(
            unload_model(RuntimeKind::LlamaCpp, "http://127.0.0.1:8081", "qwen", None),
            Err(ControlError::Unsupported(_))
        ));
    }
}
