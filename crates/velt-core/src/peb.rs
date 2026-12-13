use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::SystemInformation::{IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_UNKNOWN};
use windows::Win32::System::Threading::{
    IsWow64Process2, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
};

use crate::{CoreError, decode_utf16_nul, nt, win32_error};

#[derive(Debug, Clone, Default)]
pub struct ProcessEnvInfo {
    pub command_line: String,
    pub current_directory: String,
    pub env_vars: Vec<(String, String)>,
    pub status_note: String,
}

#[repr(C)]
#[derive(Default)]
struct ProcessBasicInformation {
    reserved1: usize,
    peb_base_address: usize,
    reserved2: [usize; 2],
    unique_process_id: usize,
    reserved3: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RemoteUnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        information_class: u32,
        information: *mut c_void,
        information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

fn read_remote_bytes(handle: HANDLE, addr: usize, buf: &mut [u8]) -> Result<(), CoreError> {
    if addr == 0 || buf.is_empty() {
        return Ok(());
    }
    let mut read = 0usize;
    // SAFETY: handle has PROCESS_VM_READ; buf is writable for buf.len() bytes.
    unsafe {
        ReadProcessMemory(
            handle,
            addr as *const c_void,
            buf.as_mut_ptr().cast(),
            buf.len(),
            Some(&mut read),
        )
    }
    .map_err(win32_error)?;
    if read < buf.len() {
        return Err(CoreError::NotFound);
    }
    Ok(())
}

fn read_remote_usize(handle: HANDLE, addr: usize) -> Result<usize, CoreError> {
    let mut buf = [0u8; size_of::<usize>()];
    read_remote_bytes(handle, addr, &mut buf)?;
    Ok(usize::from_ne_bytes(buf))
}

fn read_remote_unicode_string(handle: HANDLE, addr: usize) -> Result<String, CoreError> {
    let mut raw = [0u8; size_of::<RemoteUnicodeString>()];
    read_remote_bytes(handle, addr, &mut raw)?;
    // SAFETY: raw has exact size of RemoteUnicodeString.
    let us = unsafe { raw.as_ptr().cast::<RemoteUnicodeString>().read_unaligned() };
    let byte_len = (us.length as usize).min(65_536);
    if byte_len < 2 || us.buffer == 0 {
        return Ok(String::new());
    }
    let mut bytes = vec![0u8; byte_len];
    read_remote_bytes(handle, us.buffer, &mut bytes)?;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect();
    Ok(decode_utf16_nul(&units))
}

pub(crate) fn parse_env_block(units: &[u16]) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    let mut start = 0usize;
    for (idx, &unit) in units.iter().enumerate() {
        if unit == 0 {
            if idx == start {
                break;
            }
            let entry = String::from_utf16_lossy(&units[start..idx]);
            if let Some((k, v)) = entry.split_once('=')
                && !k.is_empty()
            {
                vars.push((k.to_owned(), v.to_owned()));
            }
            start = idx + 1;
        }
    }
    vars
}

pub(crate) fn read_process_cwd(pid: u32) -> Option<String> {
    if pid <= 4 {
        return None;
    }
    // SAFETY: OpenProcess requests query + vm_read to inspect PEB CurrentDirectory.
    let raw_handle =
        unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) }.ok()?;
    // SAFETY: raw_handle is a newly opened process handle.
    let owned = unsafe { OwnedHandle::from_raw_handle(raw_handle.0) };
    let handle = HANDLE(owned.as_raw_handle());

    let mut proc_machine = IMAGE_FILE_MACHINE::default();
    let mut native_machine = IMAGE_FILE_MACHINE::default();
    // SAFETY: handle is a live process handle and output pointers are valid stack locals.
    if unsafe { IsWow64Process2(handle, &mut proc_machine, Some(&mut native_machine)) }.is_ok()
        && proc_machine != IMAGE_FILE_MACHINE_UNKNOWN
    {
        return None;
    }

    let mut pbi = ProcessBasicInformation::default();
    let mut ret_len = 0u32;
    // SAFETY: querying ProcessBasicInformation (0) into pbi.
    let status = unsafe {
        NtQueryInformationProcess(
            handle,
            0,
            (&mut pbi as *mut ProcessBasicInformation).cast(),
            size_of::<ProcessBasicInformation>() as u32,
            &mut ret_len,
        )
    };
    if nt::process_status(status).is_err() || pbi.peb_base_address == 0 {
        return None;
    }
    let params_ptr = read_remote_usize(handle, pbi.peb_base_address + 0x20).ok()?;
    if params_ptr == 0 {
        return None;
    }
    let cwd = read_remote_unicode_string(handle, params_ptr + 0x38).ok()?;
    let trimmed = cwd.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub fn inspect_process_env(pid: u32) -> Result<ProcessEnvInfo, CoreError> {
    if pid == 0 || pid == 4 {
        return Err(CoreError::AccessDenied);
    }
    // SAFETY: OpenProcess requests query + vm_read to inspect PEB parameters.
    let raw_handle =
        unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) }
            .map_err(win32_error)?;
    // SAFETY: raw_handle is a newly opened process handle.
    let owned = unsafe { OwnedHandle::from_raw_handle(raw_handle.0) };
    let handle = HANDLE(owned.as_raw_handle());

    let mut proc_machine = IMAGE_FILE_MACHINE::default();
    let mut native_machine = IMAGE_FILE_MACHINE::default();
    // SAFETY: handle is a live process handle and output pointers are valid stack locals.
    if unsafe { IsWow64Process2(handle, &mut proc_machine, Some(&mut native_machine)) }.is_ok()
        && proc_machine != IMAGE_FILE_MACHINE_UNKNOWN
    {
        return Ok(ProcessEnvInfo {
            command_line: nt::command_line(handle).unwrap_or_default(),
            current_directory: String::new(),
            env_vars: Vec::new(),
            status_note: "32 位 WOW64 进程暂不支持跨架构读取 PEB 环境块".to_owned(),
        });
    }

    let mut pbi = ProcessBasicInformation::default();
    let mut ret_len = 0u32;
    // SAFETY: querying ProcessBasicInformation (0) into pbi.
    let status = unsafe {
        NtQueryInformationProcess(
            handle,
            0,
            (&mut pbi as *mut ProcessBasicInformation).cast(),
            size_of::<ProcessBasicInformation>() as u32,
            &mut ret_len,
        )
    };
    nt::process_status(status)?;
    if pbi.peb_base_address == 0 {
        return Err(CoreError::NotFound);
    }

    // x64 PEB.ProcessParameters offset = 0x20
    let params_ptr = read_remote_usize(handle, pbi.peb_base_address + 0x20)?;
    if params_ptr == 0 {
        return Err(CoreError::NotFound);
    }

    // x64 RTL_USER_PROCESS_PARAMETERS offsets:
    // CurrentDirectory.DosPath = 0x38, CommandLine = 0x70, Environment = 0x80, EnvironmentSize = 0x3F0
    let current_directory =
        read_remote_unicode_string(handle, params_ptr + 0x38).unwrap_or_default();
    let command_line = read_remote_unicode_string(handle, params_ptr + 0x70)
        .or_else(|_| nt::command_line(handle))
        .unwrap_or_default();
    let env_ptr = read_remote_usize(handle, params_ptr + 0x80).unwrap_or(0);
    let env_size = read_remote_usize(handle, params_ptr + 0x3F0)
        .unwrap_or(0)
        .min(256 * 1024);

    let env_vars = if env_ptr != 0 && env_size >= 4 {
        let mut bytes = vec![0u8; env_size];
        if read_remote_bytes(handle, env_ptr, &mut bytes).is_ok() {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect();
            parse_env_block(&units)
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    Ok(ProcessEnvInfo {
        command_line,
        current_directory,
        env_vars,
        status_note: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_env_block_splits_key_value_pairs_until_double_nul() {
        let raw = "PATH=C:\\Windows\0USER=Velt\0\0EXTRA=ignored\0\0";
        let units: Vec<u16> = raw.encode_utf16().collect();
        let parsed = parse_env_block(&units);
        assert_eq!(
            parsed,
            vec![
                ("PATH".to_owned(), "C:\\Windows".to_owned()),
                ("USER".to_owned(), "Velt".to_owned()),
            ]
        );
    }

    #[test]
    fn inspect_current_process_env_reads_cwd_and_vars() -> Result<(), CoreError> {
        let info = inspect_process_env(std::process::id())?;
        assert!(!info.current_directory.is_empty());
        assert!(!info.command_line.is_empty());
        assert!(!info.env_vars.is_empty());
        Ok(())
    }
}
