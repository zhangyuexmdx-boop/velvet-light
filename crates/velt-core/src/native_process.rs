//! Direct launches of known executables without pipes or a command interpreter.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::Path;

use windows::Win32::Globalization::CompareStringOrdinal;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    STARTUPINFOW,
};
use windows::core::{PCWSTR, PWSTR};

fn invalid_input() -> io::Error {
    io::Error::from_raw_os_error(87)
}

fn append_argument(out: &mut Vec<u16>, arg: &OsStr) -> io::Result<()> {
    out.push(b'"' as u16);
    let mut slashes = 0;
    for ch in arg.encode_wide() {
        if ch == 0 {
            return Err(invalid_input());
        }
        if ch == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        if ch == b'"' as u16 {
            out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n(b'\\' as u16, slashes));
        }
        slashes = 0;
        out.push(ch);
    }
    out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    out.push(b'"' as u16);
    Ok(())
}

fn environment_with(key: &str, value: &str) -> io::Result<Vec<u16>> {
    if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
        return Err(invalid_input());
    }
    let key_w: Vec<u16> = key.encode_utf16().collect();
    let mut entries = Vec::new();
    for (name, value) in std::env::vars_os() {
        let mut entry: Vec<u16> = name.encode_wide().collect();
        // SAFETY: both slices are live UTF-16 buffers; explicit lengths exclude terminators.
        if unsafe { CompareStringOrdinal(&entry, &key_w, true) }.0 == 2 {
            continue;
        }
        entry.push(b'=' as u16);
        entry.extend(value.encode_wide());
        entries.push(entry);
    }
    let mut entry = key_w;
    entry.push(b'=' as u16);
    entry.extend(value.encode_utf16());
    entries.push(entry);
    entries.sort_unstable_by(|a, b| {
        // SAFETY: both slices remain live for this ordinal UTF-16 comparison.
        unsafe { CompareStringOrdinal(a, b, true) }.0.cmp(&2)
    });
    let mut block = Vec::new();
    for entry in entries {
        block.extend(entry);
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// Launches a known executable with inherited environment and optional single-variable override.
/// The caller owns the process handle; dropping it does not stop the process.
pub(crate) fn spawn(
    executable: &Path,
    args: &[&OsStr],
    flags: PROCESS_CREATION_FLAGS,
    environment: Option<(&str, &str)>,
) -> io::Result<OwnedHandle> {
    let mut application: Vec<u16> = executable.as_os_str().encode_wide().collect();
    if application.contains(&0) || application.contains(&(b'"' as u16)) {
        return Err(invalid_input());
    }
    application.push(0);
    let mut command = Vec::new();
    append_argument(&mut command, executable.as_os_str())?;
    for arg in args {
        command.push(b' ' as u16);
        append_argument(&mut command, arg)?;
    }
    command.push(0);
    let environment = environment
        .map(|(key, value)| environment_with(key, value))
        .transpose()?;
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: paths and command are terminated; the optional environment is double-terminated.
    // All buffers and output structures remain live through CreateProcessW; no handles are inherited.
    unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            flags | CREATE_UNICODE_ENVIRONMENT,
            environment.as_ref().map(|block| block.as_ptr().cast()),
            PCWSTR::null(),
            &startup,
            &mut info,
        )
    }
    .map_err(|_| io::Error::last_os_error())?;
    // SAFETY: successful CreateProcessW transfers ownership of both handles.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(info.hProcess.0),
            OwnedHandle::from_raw_handle(info.hThread.0),
        )
    };
    drop(thread);
    Ok(process)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        CREATE_NO_WINDOW, GetExitCodeProcess, WaitForSingleObject,
    };

    #[test]
    fn child() -> io::Result<()> {
        if let Some(report) = std::env::var_os("VELT_NATIVE_SPAWN_TEST_REPORT") {
            let args: Vec<_> = std::env::args().skip(5).collect();
            assert!(std::env::var_os("PATH").is_some());
            std::fs::write(report, args.join("\n"))?;
        }
        Ok(())
    }

    #[test]
    fn arguments_environment_and_handle_lifetime() -> Result<(), Box<dyn std::error::Error>> {
        let report = std::env::temp_dir().join(format!("velt-spawn-{}.txt", std::process::id()));
        let executable = std::env::current_exe()?;
        let values = ["", "spaces 中文 😀", "a\"b", "tail\\", "x\\\"y", "& % PATH"];
        let mut args = vec![
            "--exact",
            "native_process::tests::child",
            "--nocapture",
            "--",
        ];
        args.extend(values);
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let child = spawn(
            &executable,
            &args,
            CREATE_NO_WINDOW,
            Some((
                "VELT_NATIVE_SPAWN_TEST_REPORT",
                report.to_str().ok_or("test path")?,
            )),
        )?;
        assert_eq!(
            // SAFETY: child is the live handle of the test process we just launched.
            unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), 10_000) },
            WAIT_OBJECT_0
        );
        let mut exit_code = 0;
        // SAFETY: child is live; exit_code is writable.
        unsafe { GetExitCodeProcess(HANDLE(child.as_raw_handle()), &mut exit_code) }?;
        assert_eq!(exit_code, 0);
        assert_eq!(std::fs::read_to_string(&report)?, values.join("\n"));
        std::fs::remove_file(report)?;
        assert!(
            spawn(
                &executable,
                &[OsStr::new("bad\0arg")],
                CREATE_NO_WINDOW,
                None
            )
            .is_err()
        );
        assert!(
            spawn(
                Path::new("Z:\\nonexistent-velt-test.exe"),
                &[],
                CREATE_NO_WINDOW,
                None
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn environment_override_is_unique_sorted_and_terminated() -> io::Result<()> {
        let block = environment_with("pAtH", "test-value")?;
        assert!(block.ends_with(&[0, 0]));
        let entries: Vec<_> = block.split(|c| *c == 0).filter(|e| !e.is_empty()).collect();
        let paths: Vec<_> = entries
            .iter()
            .filter(|e| {
                String::from_utf16_lossy(e)
                    .to_ascii_lowercase()
                    .starts_with("path=")
            })
            .collect();
        assert_eq!(paths.len(), 1);
        assert_eq!(String::from_utf16_lossy(paths[0]), "pAtH=test-value");
        for pair in entries.windows(2) {
            // SAFETY: the two UTF-16 slices are live for the ordinal comparison.
            assert!(unsafe { CompareStringOrdinal(pair[0], pair[1], true) }.0 <= 2);
        }
        assert!(environment_with("KEY", "bad\0value").is_err());
        Ok(())
    }
}
