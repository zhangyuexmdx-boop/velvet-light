//! Registry and startup-folder entries with protected-entry deletion checks.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_INVALID_DATA, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA,
    ERROR_NO_MORE_ITEMS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY,
    REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RegDeleteValueW, RegEnumValueW,
};
use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
    SHFileOperationW,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::CoreError;
use crate::registry::{self, RegistryKey, decode_string, io_error};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED_RUN: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const APPROVED_FOLDER: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\StartupFolder");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupSource {
    RegistryCurrentUser,
    RegistryLocalMachine,
    StartupFolder,
}

#[derive(Debug, Clone)]
pub struct StartupItem {
    pub id: String,
    pub name: String,
    pub command: String,
    pub source: StartupSource,
    pub enabled: bool,
}

pub fn list_startup_items() -> Result<Vec<StartupItem>, CoreError> {
    let mut items = Vec::new();
    for (root, source) in [
        (HKEY_CURRENT_USER, StartupSource::RegistryCurrentUser),
        (HKEY_LOCAL_MACHINE, StartupSource::RegistryLocalMachine),
    ] {
        if let Ok(Some(run)) = RegistryKey::open(root, RUN, KEY_QUERY_VALUE) {
            let approved = RegistryKey::open(root, APPROVED_RUN, KEY_QUERY_VALUE)
                .ok()
                .flatten();
            let _ = collect_registry_items(&run, approved.as_ref(), source, &mut items);
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let folder =
            PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup");
        let approved = RegistryKey::open(HKEY_CURRENT_USER, APPROVED_FOLDER, KEY_QUERY_VALUE)
            .ok()
            .flatten();
        let _ = collect_folder_items(&folder, approved.as_ref(), &mut items);
    }
    sort_items(&mut items);
    Ok(items)
}

fn collect_registry_items(
    run: &RegistryKey,
    approved: Option<&RegistryKey>,
    source: StartupSource,
    items: &mut Vec<StartupItem>,
) -> Result<(), CoreError> {
    let mut index = 0;
    let mut name = vec![0u16; 256];
    loop {
        let mut length =
            u32::try_from(name.len()).map_err(|_| CoreError::Win32(ERROR_INVALID_DATA.0))?;
        // SAFETY: name has length writable UTF-16 units; only the value name is requested.
        let status = unsafe {
            RegEnumValueW(
                run.0,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut length,
                None,
                None,
                None,
                None,
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            return Ok(());
        }
        if status == ERROR_MORE_DATA {
            name.resize(name.len() * 2, 0);
            continue;
        }
        if status == ERROR_INVALID_DATA {
            index += 1;
            continue;
        }
        status.ok().map_err(|_| registry::error(status))?;
        let Some(units) = name.get(..length as usize) else {
            index += 1;
            continue;
        };
        let name = String::from_utf16_lossy(units);
        let Ok(Some((kind, data))) = run.value(&name) else {
            index += 1;
            continue;
        };
        if kind == REG_SZ || kind == REG_EXPAND_SZ {
            let hive = match source {
                StartupSource::RegistryLocalMachine => "HKLM",
                _ => "HKCU",
            };
            items.push(StartupItem {
                id: format!("{hive}\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\\{name}"),
                command: decode_string(&data),
                enabled: read_enabled(approved, &name),
                name,
                source,
            });
        }
        index += 1;
    }
}

fn collect_folder_items(
    folder: &Path,
    approved: Option<&RegistryKey>,
    items: &mut Vec<StartupItem>,
) -> Result<(), CoreError> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_error(error)),
    };
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path().to_string_lossy().into_owned();
        items.push(StartupItem {
            id: path.clone(),
            command: path,
            enabled: read_enabled(approved, &name),
            name,
            source: StartupSource::StartupFolder,
        });
    }
    Ok(())
}

fn read_enabled(approved: Option<&RegistryKey>, name: &str) -> bool {
    approved
        .and_then(|key| key.value(name).ok().flatten())
        .is_none_or(|(kind, data)| approval_enabled(kind, &data))
}

fn approval_enabled(kind: REG_VALUE_TYPE, data: &[u8]) -> bool {
    kind != REG_BINARY || data.first().is_none_or(|byte| byte & 1 == 0)
}

fn sort_items(items: &mut [StartupItem]) {
    items.sort_unstable_by(|a, b| {
        a.name
            .bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.name.bytes().map(|c| c.to_ascii_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn approval_location(source: StartupSource) -> (HKEY, PCWSTR) {
    match source {
        StartupSource::RegistryCurrentUser => (HKEY_CURRENT_USER, APPROVED_RUN),
        StartupSource::RegistryLocalMachine => (HKEY_LOCAL_MACHINE, APPROVED_RUN),
        StartupSource::StartupFolder => (HKEY_CURRENT_USER, APPROVED_FOLDER),
    }
}

pub fn set_startup_enabled(item: &StartupItem, enabled: bool) -> Result<(), CoreError> {
    let (root, path) = approval_location(item.source);
    write_approval(root, path, &item.name, enabled)
}

/// Formats a startup executable or script path, quoting it if it contains spaces.
pub fn format_startup_command(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        return trimmed.to_owned();
    }
    if trimmed.contains(' ') {
        format!("\"{trimmed}\"")
    } else {
        trimmed.to_owned()
    }
}

/// Derives a default startup entry name from a file path (file name without extension).
pub fn startup_name_from_path(path: &str) -> String {
    let trimmed = path.trim().trim_matches('"');
    let p = Path::new(trimmed);
    p.file_stem()
        .or_else(|| p.file_name())
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("StartupApp")
        .to_owned()
}

/// Adds or updates a current-user startup entry under `HKCU\...\Run`.
pub fn add_startup_item(path: &str, name: Option<&str>) -> Result<String, CoreError> {
    let trimmed_path = path.trim();
    if trimmed_path.is_empty() {
        return Err(CoreError::Win32(ERROR_INVALID_PARAMETER.0));
    }
    let item_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| startup_name_from_path(trimmed_path));
    let cmd = format_startup_command(trimmed_path);
    let data: Vec<u8> = cmd
        .encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    let key = RegistryKey::create(HKEY_CURRENT_USER, RUN)?;
    key.set_value(&item_name, REG_SZ, &data)?;
    write_approval(HKEY_CURRENT_USER, APPROVED_RUN, &item_name, true)?;
    Ok(item_name)
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Returns `true` when the startup entry belongs to a system-protected component or packaged app
/// that should only be disabled rather than deleted.
pub fn is_protected_startup_item(item: &StartupItem) -> bool {
    contains_ascii_ignore_case(&item.command, "\\windowsapps\\")
        || contains_ascii_ignore_case(&item.command, "shell:appsfolder")
        || contains_ascii_ignore_case(&item.command, "ms-resource:")
        || item.name.eq_ignore_ascii_case("securityhealth")
        || contains_ascii_ignore_case(&item.command, "securityhealthsystray.exe")
}

/// Removes a startup entry: deletes the Run registry value (HKCU/HKLM) or moves a Startup
/// folder file to the Recycle Bin via `SHFileOperationW`.
pub fn remove_startup_item(item: &StartupItem) -> Result<(), CoreError> {
    remove_startup_item_with(item, remove_startup_item_unchecked)
}

fn remove_startup_item_with(
    item: &StartupItem,
    remove: impl FnOnce(&StartupItem) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    if is_protected_startup_item(item) {
        return Err(CoreError::AccessDenied);
    }
    remove(item)
}

fn recycle_result(code: i32, aborted: bool) -> Result<(), CoreError> {
    if aborted {
        Err(CoreError::Win32(ERROR_CANCELLED.0))
    } else if code != 0 {
        Err(CoreError::Win32(code.unsigned_abs()))
    } else {
        Ok(())
    }
}

fn remove_startup_item_unchecked(item: &StartupItem) -> Result<(), CoreError> {
    let wide = registry::wide_name(&item.name)?;
    match item.source {
        StartupSource::RegistryCurrentUser | StartupSource::RegistryLocalMachine => {
            let root = if item.source == StartupSource::RegistryLocalMachine {
                HKEY_LOCAL_MACHINE
            } else {
                HKEY_CURRENT_USER
            };
            if let Some(key) = RegistryKey::open(root, RUN, KEY_SET_VALUE)? {
                // SAFETY: key has KEY_SET_VALUE access and wide is NUL-terminated UTF-16.
                let status = unsafe { RegDeleteValueW(key.0, PCWSTR(wide.as_ptr())) };
                if !registry::is_missing(status) {
                    status.ok().map_err(|_| registry::error(status))?;
                }
            }
            if let Some(approved) = RegistryKey::open(root, APPROVED_RUN, KEY_SET_VALUE)? {
                // SAFETY: approved has KEY_SET_VALUE access and wide is NUL-terminated UTF-16.
                let status = unsafe { RegDeleteValueW(approved.0, PCWSTR(wide.as_ptr())) };
                if !registry::is_missing(status) {
                    status.ok().map_err(|_| registry::error(status))?;
                }
            }
            Ok(())
        }
        StartupSource::StartupFolder => {
            let from: Vec<u16> = item.id.encode_utf16().chain([0, 0]).collect();
            let mut op = SHFILEOPSTRUCTW {
                wFunc: FO_DELETE,
                pFrom: PCWSTR(from.as_ptr()),
                fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
                ..Default::default()
            };
            // SAFETY: from is double-NUL-terminated UTF-16 and outlives SHFileOperationW.
            let ret = unsafe { SHFileOperationW(&mut op) };
            recycle_result(ret, op.fAnyOperationsAborted.as_bool())?;
            if let Some(approved) =
                RegistryKey::open(HKEY_CURRENT_USER, APPROVED_FOLDER, KEY_SET_VALUE)?
            {
                // SAFETY: approved has KEY_SET_VALUE access and wide is NUL-terminated UTF-16.
                let status = unsafe { RegDeleteValueW(approved.0, PCWSTR(wide.as_ptr())) };
                if !registry::is_missing(status) {
                    status.ok().map_err(|_| registry::error(status))?;
                }
            }
            Ok(())
        }
    }
}

fn write_approval(root: HKEY, path: PCWSTR, name: &str, enabled: bool) -> Result<(), CoreError> {
    let key = RegistryKey::create(root, path)?;
    let mut data = [0u8; 12];
    data[0] = if enabled { 0x02 } else { 0x03 };
    key.set_value(name, REG_BINARY, &data)
}

#[cfg(test)]
mod tests;
