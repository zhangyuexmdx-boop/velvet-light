use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA};
use windows::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RM_REBOOT_REASON, RmCritical, RmEndSession, RmGetList,
    RmMainWindow, RmOtherWindow, RmRegisterResources, RmService, RmStartSession,
};
use windows::core::{PCWSTR, PWSTR};

use crate::{CoreError, ProcessSample, decode_utf16_nul, peb};

#[derive(Debug, Clone)]
pub struct FileLockerInfo {
    pub pid: u32,
    pub create_time: i64,
    pub process_name: String,
    pub service_name: String,
    pub app_type: &'static str,
    pub matched_target: String,
}

struct RmSession(u32);
impl Drop for RmSession {
    fn drop(&mut self) {
        // SAFETY: self.0 is a valid Restart Manager session handle opened by RmStartSession.
        unsafe {
            let _ = RmEndSession(self.0);
        }
    }
}

fn app_type_label(app_type: windows::Win32::System::RestartManager::RM_APP_TYPE) -> &'static str {
    if app_type == RmMainWindow {
        "窗口应用"
    } else if app_type == RmOtherWindow {
        "后台窗口"
    } else if app_type == RmService {
        "Windows 服务"
    } else if app_type == RmCritical {
        "关键进程"
    } else {
        "其他"
    }
}

pub fn normalize_lock_path(raw: &str) -> String {
    raw.trim_matches(|c: char| c.is_whitespace() || c == '"' || c == '\'')
        .to_owned()
}

pub fn parse_lock_paths(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.contains('\n')
        && !trimmed.contains('\r')
        && !trimmed.contains(';')
        && !trimmed.contains('"')
        && !trimmed.contains('\'')
    {
        return vec![trimmed.to_owned()];
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in trimmed.split(['\n', '\r', ';']) {
        let segment = line.trim();
        if segment.is_empty() {
            continue;
        }
        if !segment.contains('"') && !segment.contains('\'') {
            let norm = normalize_lock_path(segment);
            if !norm.is_empty() && seen.insert(norm.to_ascii_lowercase()) {
                out.push(norm);
            }
            continue;
        }

        let mut chars = segment.chars().peekable();
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() {
                chars.next();
                continue;
            }
            let item = if ch == '"' || ch == '\'' {
                let quote = ch;
                chars.next();
                let mut buf = String::new();
                for c in chars.by_ref() {
                    if c == quote {
                        break;
                    }
                    buf.push(c);
                }
                buf
            } else {
                let mut buf = String::new();
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() {
                        break;
                    }
                    buf.push(c);
                    chars.next();
                }
                buf
            };
            let norm = normalize_lock_path(&item);
            if !norm.is_empty() && seen.insert(norm.to_ascii_lowercase()) {
                out.push(norm);
            }
        }
    }
    out
}

fn collect_dir_files(dir: &Path, max_files: usize, max_depth: usize) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back((dir.to_path_buf(), 0usize));

    while let Some((cur, depth)) = queue.pop_front() {
        if files.len() >= max_files {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if depth < max_depth {
                    queue.push_back((path, depth + 1));
                }
            } else {
                files.push(path);
                if files.len() >= max_files {
                    break;
                }
            }
        }
    }
    files
}

fn rm_query_files(
    file_paths: &[String],
    target_label: &str,
) -> Result<Vec<FileLockerInfo>, CoreError> {
    if file_paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut session_handle = 0u32;
    let mut session_key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: session_handle and session_key are writable buffers of required sizes.
    let status = unsafe {
        RmStartSession(
            &mut session_handle,
            Some(0),
            PWSTR(session_key.as_mut_ptr()),
        )
    };
    if status.0 != 0 {
        return Err(CoreError::Win32(status.0));
    }
    let _session = RmSession(session_handle);

    for chunk in file_paths.chunks(64) {
        let wide_paths: Vec<Vec<u16>> = chunk.iter().map(|p| crate::to_wide_null(p)).collect();
        let resources: Vec<PCWSTR> = wide_paths.iter().map(|w| PCWSTR(w.as_ptr())).collect();
        // SAFETY: resources holds valid NUL-terminated UTF-16 file paths.
        let reg_status =
            unsafe { RmRegisterResources(session_handle, Some(&resources), None, None) };
        if reg_status.0 != 0 {
            if reg_status == ERROR_ACCESS_DENIED {
                return Err(CoreError::AccessDenied);
            }
            return Err(CoreError::Win32(reg_status.0));
        }
    }

    let mut needed;
    let mut count;
    let mut reboot_reasons = RM_REBOOT_REASON::default();
    let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();

    for _ in 0..4 {
        needed = 0;
        count = infos.len() as u32;
        let buf_ptr = if infos.is_empty() {
            None
        } else {
            Some(infos.as_mut_ptr())
        };
        // SAFETY: infos is writable for `count` RM_PROCESS_INFO entries.
        let status = unsafe {
            RmGetList(
                session_handle,
                &mut needed,
                &mut count,
                buf_ptr,
                &mut reboot_reasons.0 as *mut i32 as *mut u32,
            )
        };
        if status.0 == 0 {
            if needed == 0 && count == 0 {
                return Ok(Vec::new());
            }
            let result = infos
                .into_iter()
                .take(count as usize)
                .map(|info| FileLockerInfo {
                    pid: info.Process.dwProcessId,
                    create_time: ((info.Process.ProcessStartTime.dwHighDateTime as i64) << 32)
                        | info.Process.ProcessStartTime.dwLowDateTime as i64,
                    process_name: decode_utf16_nul(&info.strAppName),
                    service_name: decode_utf16_nul(&info.strServiceShortName),
                    app_type: app_type_label(info.ApplicationType),
                    matched_target: target_label.to_owned(),
                })
                .collect();
            return Ok(result);
        }
        if status == ERROR_MORE_DATA {
            infos.resize(needed as usize, RM_PROCESS_INFO::default());
            continue;
        }
        if status == ERROR_ACCESS_DENIED {
            return Err(CoreError::AccessDenied);
        }
        return Err(CoreError::Win32(status.0));
    }

    Ok(Vec::new())
}

pub fn find_file_lockers(path: &str) -> Result<Vec<FileLockerInfo>, CoreError> {
    let normalized = normalize_lock_path(path);
    if normalized.is_empty() {
        return Err(CoreError::Win32(ERROR_INVALID_PARAMETER.0));
    }

    let target = Path::new(&normalized);
    if target.is_dir() {
        let dir_files = collect_dir_files(target, 256, 4);
        let file_strings: Vec<String> = dir_files
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        rm_query_files(&file_strings, &normalized)
    } else {
        rm_query_files(std::slice::from_ref(&normalized), &normalized)
    }
}

pub fn format_lock_error(err: &CoreError) -> String {
    match err {
        CoreError::AccessDenied => {
            "权限不足，无法检测受保护路径，请以管理员身份运行后重试".to_owned()
        }
        CoreError::Win32(code) if *code == ERROR_ACCESS_DENIED.0 => {
            "权限不足，无法检测受保护路径，请以管理员身份运行后重试".to_owned()
        }
        CoreError::Win32(code) if *code == ERROR_INVALID_PARAMETER.0 => {
            "路径无效或为空，请输入有效的文件或目录路径".to_owned()
        }
        CoreError::NotFound => "目标路径不存在，请检查路径是否正确".to_owned(),
        other => format!("查占用失败: {other}"),
    }
}

pub fn find_file_lockers_with_processes(
    path: &str,
    processes: &[ProcessSample],
) -> Result<Vec<FileLockerInfo>, String> {
    let paths = parse_lock_paths(path);
    find_lockers_for_paths(&paths, processes)
}

pub fn find_lockers_for_paths(
    paths: &[String],
    processes: &[ProcessSample],
) -> Result<Vec<FileLockerInfo>, String> {
    let normalized_paths: Vec<String> = {
        let mut seen = HashSet::new();
        let mut list = Vec::new();
        for p in paths {
            let norm = normalize_lock_path(p);
            if !norm.is_empty() && seen.insert(norm.to_ascii_lowercase()) {
                list.push(norm);
            }
        }
        list
    };
    if normalized_paths.is_empty() {
        return Err("路径无效或为空，请输入有效的文件或目录路径".to_owned());
    }

    let has_dir = normalized_paths.iter().any(|p| Path::new(p).is_dir());
    let mut cwd_cache: Vec<(u32, i64, &str, String)> = Vec::new();
    if has_dir {
        for proc_item in processes {
            if proc_item.pid > 4
                && let Some(cwd) = peb::read_process_cwd(proc_item.pid)
            {
                cwd_cache.push((
                    proc_item.pid,
                    proc_item.create_time,
                    proc_item.name.as_str(),
                    cwd,
                ));
            }
        }
    }

    let mut matched: Vec<FileLockerInfo> = Vec::new();
    let mut seen_keys: HashSet<(u32, String)> = HashSet::new();
    let mut last_err: Option<String> = None;
    let mut any_succeeded = false;

    for target_path in &normalized_paths {
        let target = Path::new(target_path);
        let is_dir = target.is_dir();
        let norm_lower = target_path
            .to_ascii_lowercase()
            .trim_end_matches(['\\', '/'])
            .to_owned();
        let dir_prefix = format!("{norm_lower}\\");

        match find_file_lockers(target_path) {
            Ok(lockers) => {
                any_succeeded = true;
                for item in lockers {
                    if seen_keys.insert((item.pid, item.matched_target.to_ascii_lowercase())) {
                        matched.push(item);
                    }
                }
            }
            Err(err) => {
                last_err = Some(format_lock_error(&err));
            }
        }

        for proc_item in processes {
            if proc_item.exe_path.is_empty() {
                continue;
            }
            let exe_lower = proc_item.exe_path.to_ascii_lowercase();
            let hits = if is_dir {
                exe_lower.starts_with(&dir_prefix)
            } else {
                exe_lower == norm_lower
            };
            if hits && seen_keys.insert((proc_item.pid, norm_lower.clone())) {
                any_succeeded = true;
                matched.push(FileLockerInfo {
                    pid: proc_item.pid,
                    create_time: proc_item.create_time,
                    process_name: proc_item.name.clone(),
                    service_name: String::new(),
                    app_type: "进程映像",
                    matched_target: target_path.clone(),
                });
            }
        }

        if is_dir {
            for (pid, created, name, cwd) in &cwd_cache {
                let cwd_lower = cwd
                    .to_ascii_lowercase()
                    .trim_end_matches(['\\', '/'])
                    .to_owned();
                if (cwd_lower == norm_lower || cwd_lower.starts_with(&dir_prefix))
                    && seen_keys.insert((*pid, norm_lower.clone()))
                {
                    any_succeeded = true;
                    matched.push(FileLockerInfo {
                        pid: *pid,
                        create_time: *created,
                        process_name: (*name).to_owned(),
                        service_name: String::new(),
                        app_type: "工作目录占用",
                        matched_target: target_path.clone(),
                    });
                }
            }
        }
    }

    if !any_succeeded
        && matched.is_empty()
        && let Some(err) = last_err
    {
        return Err(err);
    }

    Ok(matched)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_path_returns_invalid_parameter() {
        assert!(matches!(
            find_file_lockers("   "),
            Err(CoreError::Win32(code)) if code == ERROR_INVALID_PARAMETER.0
        ));
    }

    #[test]
    fn normalize_lock_path_strips_quotes_and_whitespace() {
        assert_eq!(
            normalize_lock_path(r#"  "D:\Project\pulse\test.txt"  "#),
            r"D:\Project\pulse\test.txt"
        );
        assert_eq!(
            normalize_lock_path("  'C:\\Windows\\System32' "),
            r"C:\Windows\System32"
        );
    }

    #[test]
    fn format_lock_error_maps_access_denied_to_chinese_message() {
        let msg = format_lock_error(&CoreError::Win32(ERROR_ACCESS_DENIED.0));
        assert!(msg.contains("权限不足"));
        assert!(!msg.contains("Windows error 5"));
        let msg2 = format_lock_error(&CoreError::AccessDenied);
        assert!(msg2.contains("权限不足"));
    }

    #[test]
    fn find_file_lockers_handles_directory_without_access_denied() {
        let dir = std::env::temp_dir().join(format!("velt_dir_lock_test_{}", std::process::id()));
        let sub = dir.join("nested");
        let _ = std::fs::create_dir_all(&sub);
        let file = sub.join("sample.tmp");
        if let Ok(_f) = std::fs::File::create(&file) {
            let res = find_file_lockers(&dir.to_string_lossy());
            assert!(res.is_ok());
            drop(_f);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_lock_paths_handles_multiple_quoted_semicolon_and_spaced_paths() {
        assert_eq!(
            parse_lock_paths(r#""C:\Program Files\a.exe" "D:\my dir\sub""#),
            vec![r"C:\Program Files\a.exe", r"D:\my dir\sub"]
        );
        assert_eq!(
            parse_lock_paths("C:\\a.txt; D:\\b dir\\c.log\nE:\\dir"),
            vec![r"C:\a.txt", r"D:\b dir\c.log", r"E:\dir"]
        );
        assert_eq!(
            parse_lock_paths(r"C:\Program Files\App\app.exe"),
            vec![r"C:\Program Files\App\app.exe"]
        );
    }

    #[test]
    fn find_lockers_for_paths_detects_cwd_on_current_dir() {
        if let Ok(cwd) = std::env::current_dir() {
            let pid = std::process::id();
            let proc_list = vec![ProcessSample {
                pid,
                ppid: 0,
                name: "velt_test.exe".to_owned(),
                group: crate::ProcessGroup::App,
                cpu_percent: 0.0,
                private_working_set: 0,
                working_set_size: 0,
                disk_bytes_per_sec: 0,
                net_bps: 0,
                threads: 1,
                handles: 1,
                priority_base: 8,
                is_suspended: false,
                session_id: 1,
                commit_bytes: 0,
                kernel_percent: 0.0,
                user_percent: 0.0,
                read_total_bytes: 0,
                write_total_bytes: 0,
                create_time: 0,
                exe_path: Default::default(),
                file_description: Default::default(),
                window_title: String::new(),
                subprocess_role: String::new(),
                semantic_tag: String::new(),
                user: Default::default(),
                arch: String::new(),
                integrity: String::new(),
                is_efficiency_mode: false,
                is_hung: false,
                has_visible_window: false,
                category: crate::ProcessCategory::Background,
                gpu_percent: 0.0,
                context_switches: 0,
                hard_faults: 0,
                paged_pool_bytes: 0,
                non_paged_pool_bytes: 0,
                gpu_dedicated_bytes: 0,
                gpu_shared_bytes: 0,
                command_line: std::sync::Arc::from(""),
                file_version: std::sync::Arc::from(""),
            }];
            let res = find_lockers_for_paths(&[cwd.to_string_lossy().into_owned()], &proc_list);
            assert!(res.is_ok());
            let lockers = res.unwrap();
            assert!(lockers.iter().any(|l| l.pid == pid));
        }
    }

    #[test]
    fn find_file_lockers_queries_open_temp_file_without_panic() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("velt_lock_test_{}.tmp", std::process::id()));
        if let Ok(_file) = std::fs::File::create(&path) {
            let res = find_file_lockers(&path.to_string_lossy());
            assert!(res.is_ok());
            drop(_file);
            let _ = std::fs::remove_file(&path);
        }
    }
}
