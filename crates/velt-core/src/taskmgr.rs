//! Task Manager (IFEO) takeover installation.
//!
//! Writes the per-machine `Debugger` value that Windows consults before starting
//! `taskmgr.exe`. The value points back to this executable with `--ifeo-taskmgr`
//! so IFEO arguments are ignored after the flag. Requires administrator rights.

use std::path::Path;

use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, REG_SZ, RegDeleteTreeW,
};
use windows::core::PCWSTR;

use crate::registry::{RegistryKey, decode_string, error};
use crate::{CoreError, to_wide_null};

const TASKMGR_IFEO_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe";
const DEBUGGER_VALUE: &str = "Debugger";
const TAKEOVER_FLAG: &str = "--ifeo-taskmgr";

/// Returns the current IFEO debugger command for `taskmgr.exe`, if any.
pub fn taskmgr_debugger() -> Result<Option<String>, CoreError> {
    let path = to_wide_null(TASKMGR_IFEO_KEY);
    let Some(key) = RegistryKey::open(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr()), KEY_QUERY_VALUE)?
    else {
        return Ok(None);
    };
    Ok(key
        .value(DEBUGGER_VALUE)?
        .map(|(_, data)| decode_string(&data)))
}

/// True when `exe` is the current `taskmgr.exe` debugger.
pub fn taskmgr_takeover_active(exe: &Path) -> Result<bool, CoreError> {
    let Some(command) = taskmgr_debugger()? else {
        return Ok(false);
    };
    Ok(command_targets(&command, exe))
}

/// Installs or updates the takeover entry. Existing non-matching debugger
/// entries are replaced, so the caller must ask the user first.
pub fn set_taskmgr_takeover(exe: &Path) -> Result<(), CoreError> {
    let command = format!("\"{}\" {TAKEOVER_FLAG}", exe.display());
    let path = to_wide_null(TASKMGR_IFEO_KEY);
    let key = RegistryKey::create(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr()))?;
    let data = to_wide_null(&command);
    let bytes = data
        .iter()
        .flat_map(|unit| unit.to_le_bytes())
        .collect::<Vec<_>>();
    key.set_value(DEBUGGER_VALUE, REG_SZ, &bytes)
}

/// Removes the takeover entry only when it points at `exe`. Other debuggers
/// registered under the same key are left untouched.
pub fn clear_taskmgr_takeover(exe: &Path) -> Result<(), CoreError> {
    if !taskmgr_takeover_active(exe)? {
        return Ok(());
    }
    let path = to_wide_null(TASKMGR_IFEO_KEY);
    // SAFETY: path is NUL-terminated and the key name is fully owned here.
    let status = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr())) };
    status.ok().map_err(|_| error(status))
}

fn command_targets(command: &str, exe: &Path) -> bool {
    let command = command.trim();
    let target = if let Some(rest) = command.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else {
        command.split_whitespace().next().unwrap_or("")
    };
    !target.is_empty() && target.eq_ignore_ascii_case(&exe.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debugger_command_matches_quoted_and_bare_paths() {
        let exe = Path::new(r"C:\Program Files\Velvet Light\VelvetLight.exe");
        assert!(command_targets(
            r#""C:\Program Files\Velvet Light\VelvetLight.exe" --ifeo-taskmgr"#,
            exe
        ));
        assert!(command_targets(
            r"C:\Tools\VelvetLight.exe",
            Path::new(r"C:\Tools\VelvetLight.exe")
        ));
        assert!(!command_targets(
            r#""C:\Windows\System32\taskmgr.exe" --other"#,
            exe
        ));
        assert!(!command_targets("", exe));
    }
}
