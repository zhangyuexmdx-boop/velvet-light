//! Service enumeration and guarded SCM control.

use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, ERROR_TIMEOUT};
use windows::Win32::Storage::FileSystem::DELETE;
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, DeleteService, ENUM_SERVICE_STATUS_PROCESSW,
    EnumServicesStatusExW, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW,
    QueryServiceConfig2W, QueryServiceConfigW, QueryServiceStatus, SC_ENUM_PROCESS_INFO, SC_HANDLE,
    SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_AUTO_START, SERVICE_BOOT_START,
    SERVICE_CONFIG_DELAYED_AUTO_START_INFO, SERVICE_CONFIG_DESCRIPTION,
    SERVICE_CONFIG_LAUNCH_PROTECTED, SERVICE_CONTROL_STOP, SERVICE_DELAYED_AUTO_START_INFO,
    SERVICE_DEMAND_START, SERVICE_DESCRIPTIONW, SERVICE_DISABLED, SERVICE_FILE_SYSTEM_DRIVER,
    SERVICE_KERNEL_DRIVER, SERVICE_LAUNCH_PROTECTED_INFO, SERVICE_PAUSED, SERVICE_QUERY_CONFIG,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATE_ALL,
    SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STOP, SERVICE_STOP_PENDING,
    SERVICE_STOPPED, SERVICE_SYSTEM_START, SERVICE_WIN32, StartServiceW,
};
use windows::core::PCWSTR;

use crate::{CoreError, decode_utf16_nul, win32_error};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceStatus {
    Running,
    Stopped,
    Paused,
    StartPending,
    StopPending,
    Other(u32),
}

impl ServiceStatus {
    fn from_raw(state: SERVICE_STATUS_CURRENT_STATE) -> Self {
        match state {
            SERVICE_RUNNING => Self::Running,
            SERVICE_STOPPED => Self::Stopped,
            SERVICE_PAUSED => Self::Paused,
            SERVICE_START_PENDING => Self::StartPending,
            SERVICE_STOP_PENDING => Self::StopPending,
            other => Self::Other(other.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceStartType {
    Auto,
    AutoDelayed,
    Manual,
    Disabled,
    Boot,
    System,
    Unknown,
}

impl ServiceStartType {
    fn from_raw(raw: u32, delayed: bool) -> Self {
        match raw {
            x if x == SERVICE_AUTO_START.0 => {
                if delayed {
                    Self::AutoDelayed
                } else {
                    Self::Auto
                }
            }
            x if x == SERVICE_DEMAND_START.0 => Self::Manual,
            x if x == SERVICE_DISABLED.0 => Self::Disabled,
            x if x == SERVICE_BOOT_START.0 => Self::Boot,
            x if x == SERVICE_SYSTEM_START.0 => Self::System,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ServiceInfo {
    pub name: String,
    pub display_name: String,
    pub pid: Option<u32>,
    pub status: ServiceStatus,
    pub start_type: ServiceStartType,
    pub description: String,
}

struct ScHandle(SC_HANDLE);
impl Drop for ScHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: self.0 is a valid SC_HANDLE owned by this wrapper.
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

fn read_wide_in_buffer(buffer: &[u8], ptr: *const u16) -> String {
    let Some(offset) = (ptr as usize).checked_sub(buffer.as_ptr() as usize) else {
        return String::new();
    };
    let Some(bytes) = buffer.get(offset..) else {
        return String::new();
    };
    let wide: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_ne_bytes)
        .take_while(|&ch| ch != 0)
        .collect();
    decode_utf16_nul(&wide)
}

pub fn list_services() -> Result<Vec<ServiceInfo>, CoreError> {
    // SAFETY: OpenSCManagerW opens local SCM for enumeration.
    let scm = ScHandle(
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) }
            .map_err(win32_error)?,
    );

    let mut needed = 0u32;
    let mut count = 0u32;
    let mut resume = 0u32;
    // SAFETY: querying required buffer size with None buffer.
    let first = unsafe {
        EnumServicesStatusExW(
            scm.0,
            SC_ENUM_PROCESS_INFO,
            SERVICE_WIN32,
            SERVICE_STATE_ALL,
            None,
            &mut needed,
            &mut count,
            Some(&mut resume),
            PCWSTR::null(),
        )
    };
    if let Err(err) = first {
        let code = err.code().0 as u32 & 0xffff;
        if code != ERROR_MORE_DATA.0 && code != ERROR_INSUFFICIENT_BUFFER.0 {
            return Err(win32_error(err));
        }
    }

    let mut buffer = vec![0u8; needed.max(1) as usize];
    resume = 0;
    // SAFETY: buffer is writable for buffer.len() bytes.
    unsafe {
        EnumServicesStatusExW(
            scm.0,
            SC_ENUM_PROCESS_INFO,
            SERVICE_WIN32,
            SERVICE_STATE_ALL,
            Some(&mut buffer),
            &mut needed,
            &mut count,
            Some(&mut resume),
            PCWSTR::null(),
        )
    }
    .map_err(win32_error)?;

    let entry_size = size_of::<ENUM_SERVICE_STATUS_PROCESSW>();
    let total_bytes = (count as usize).saturating_mul(entry_size);
    let slice = buffer.get(..total_bytes).unwrap_or(&buffer);

    let mut config_buf = vec![0u8; 4096];
    let mut desc_buf = vec![0u8; 4096];
    let mut services = Vec::with_capacity(count as usize);

    for chunk in slice.chunks_exact(entry_size) {
        // SAFETY: chunk has exact size of ENUM_SERVICE_STATUS_PROCESSW.
        let entry = unsafe {
            chunk
                .as_ptr()
                .cast::<ENUM_SERVICE_STATUS_PROCESSW>()
                .read_unaligned()
        };
        let name = read_wide_in_buffer(&buffer, entry.lpServiceName.0);
        let display_name = read_wide_in_buffer(&buffer, entry.lpDisplayName.0);
        let pid = (entry.ServiceStatusProcess.dwProcessId != 0)
            .then_some(entry.ServiceStatusProcess.dwProcessId);
        let status = ServiceStatus::from_raw(entry.ServiceStatusProcess.dwCurrentState);
        let (start_type, description) =
            query_service_meta(scm.0, &name, &mut config_buf, &mut desc_buf);

        services.push(ServiceInfo {
            name,
            display_name,
            pid,
            status,
            start_type,
            description,
        });
    }

    services.sort_unstable_by(|a, b| {
        let a_run = matches!(a.status, ServiceStatus::Running);
        let b_run = matches!(b.status, ServiceStatus::Running);
        b_run.cmp(&a_run).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });
    Ok(services)
}

fn query_service_buffer(
    buffer: &mut Vec<u8>,
    mut query: impl FnMut(&mut [u8], &mut u32) -> windows::core::Result<()>,
) -> windows::core::Result<&[u8]> {
    let mut needed = 0;
    let mut result = query(buffer, &mut needed);
    if result
        .as_ref()
        .is_err_and(|e| e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult())
        && needed as usize > buffer.len()
    {
        buffer.resize(needed as usize, 0);
        result = query(buffer, &mut needed);
    }
    result?;
    Ok(buffer)
}

fn query_service_meta(
    scm: SC_HANDLE,
    name: &str,
    config_buf: &mut Vec<u8>,
    desc_buf: &mut Vec<u8>,
) -> (ServiceStartType, String) {
    let wide = crate::to_wide_null(name);
    // SAFETY: wide is NUL-terminated; requesting read-only query config rights.
    let svc = match unsafe { OpenServiceW(scm, PCWSTR(wide.as_ptr()), SERVICE_QUERY_CONFIG) } {
        Ok(svc) => ScHandle(svc),
        Err(_) => return (ServiceStartType::Unknown, String::new()),
    };

    let config = query_service_buffer(config_buf, |buffer, needed| {
        // SAFETY: svc is live; the writable buffer and its byte length agree.
        unsafe {
            QueryServiceConfigW(
                svc.0,
                Some(buffer.as_mut_ptr().cast()),
                buffer.len() as u32,
                needed,
            )
        }
    });
    let mut start_type = ServiceStartType::Unknown;
    if let Ok(config) = config
        && config.len() >= size_of::<QUERY_SERVICE_CONFIGW>()
    {
        // SAFETY: The successful query returned a complete config header; no alignment is assumed.
        let cfg = unsafe {
            config
                .as_ptr()
                .cast::<QUERY_SERVICE_CONFIGW>()
                .read_unaligned()
        };
        let mut delayed = false;
        if cfg.dwStartType == SERVICE_AUTO_START {
            let mut dinfo = SERVICE_DELAYED_AUTO_START_INFO::default();
            let mut dneed = 0u32;
            // SAFETY: dinfo is writable for its exact size.
            if unsafe {
                QueryServiceConfig2W(
                    svc.0,
                    SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                    Some(std::slice::from_raw_parts_mut(
                        (&mut dinfo as *mut SERVICE_DELAYED_AUTO_START_INFO).cast::<u8>(),
                        size_of::<SERVICE_DELAYED_AUTO_START_INFO>(),
                    )),
                    &mut dneed,
                )
            }
            .is_ok()
            {
                delayed = dinfo.fDelayedAutostart.as_bool();
            }
        }
        start_type = ServiceStartType::from_raw(cfg.dwStartType.0, delayed);
    }

    let description = query_service_buffer(desc_buf, |buffer, needed| {
        // SAFETY: svc is live; buffer is writable for its full length.
        unsafe { QueryServiceConfig2W(svc.0, SERVICE_CONFIG_DESCRIPTION, Some(buffer), needed) }
    });
    let description = if let Ok(buffer) = description
        && buffer.len() >= size_of::<SERVICE_DESCRIPTIONW>()
    {
        // SAFETY: Only a successful query exposes the complete description header.
        let desc = unsafe {
            buffer
                .as_ptr()
                .cast::<SERVICE_DESCRIPTIONW>()
                .read_unaligned()
        };
        read_wide_in_buffer(buffer, desc.lpDescription.0)
    } else {
        String::new()
    };

    (start_type, description)
}

pub fn start_service(name: &str) -> Result<(), CoreError> {
    let wide = crate::to_wide_null(name);
    // SAFETY: OpenSCManagerW opens local SCM for connecting to services.
    let scm = ScHandle(
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
            .map_err(win32_error)?,
    );
    // SAFETY: wide is NUL-terminated.
    let svc = ScHandle(
        unsafe { OpenServiceW(scm.0, PCWSTR(wide.as_ptr()), SERVICE_START) }
            .map_err(win32_error)?,
    );
    // SAFETY: svc is open with SERVICE_START.
    unsafe { StartServiceW(svc.0, None) }.map_err(win32_error)
}

pub fn stop_service(name: &str) -> Result<(), CoreError> {
    let wide = crate::to_wide_null(name);
    // SAFETY: OpenSCManagerW opens local SCM for connecting to services.
    let scm = ScHandle(
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
            .map_err(win32_error)?,
    );
    // SAFETY: wide is NUL-terminated.
    let svc = ScHandle(
        unsafe {
            OpenServiceW(
                scm.0,
                PCWSTR(wide.as_ptr()),
                SERVICE_STOP | SERVICE_QUERY_STATUS,
            )
        }
        .map_err(win32_error)?,
    );
    let mut status = SERVICE_STATUS::default();
    // SAFETY: svc is open with SERVICE_STOP and status is writable.
    unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) }.map_err(win32_error)
}

pub fn restart_service(name: &str) -> Result<(), CoreError> {
    let wide = crate::to_wide_null(name);
    // SAFETY: OpenSCManagerW opens local SCM for connecting to services.
    let scm = ScHandle(
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
            .map_err(win32_error)?,
    );
    // SAFETY: wide is NUL-terminated.
    let svc = ScHandle(
        unsafe {
            OpenServiceW(
                scm.0,
                PCWSTR(wide.as_ptr()),
                SERVICE_START | SERVICE_STOP | SERVICE_QUERY_STATUS,
            )
        }
        .map_err(win32_error)?,
    );
    let mut status = SERVICE_STATUS::default();
    // SAFETY: svc has SERVICE_STOP; ignore if already stopped.
    let _ = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) };

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        // SAFETY: svc has SERVICE_QUERY_STATUS; status is writable.
        if unsafe { windows::Win32::System::Services::QueryServiceStatus(svc.0, &mut status) }
            .is_err()
        {
            break;
        }
        if status.dwCurrentState == SERVICE_STOPPED {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    // SAFETY: svc has SERVICE_START.
    unsafe { StartServiceW(svc.0, None) }.map_err(win32_error)
}

fn check_service_deletion(
    name: &str,
    service_type: u32,
    start_type: u32,
    protection: u32,
) -> Result<(), CoreError> {
    const CRITICAL: &[&str] = &[
        "RpcSs",
        "RpcEptMapper",
        "DcomLaunch",
        "PlugPlay",
        "Power",
        "EventLog",
        "SamSs",
        "LSM",
        "ProfSvc",
        "UserManager",
        "BrokerInfrastructure",
        "SystemEventsBroker",
        "Schedule",
        "Winmgmt",
        "BFE",
        "MpsSvc",
        "WinDefend",
        "WdNisSvc",
        "SecurityHealthService",
        "wscsvc",
        "CryptSvc",
        "KeyIso",
        "gpsvc",
        "nsi",
        "Dhcp",
        "Dnscache",
        "Appinfo",
        "TrustedInstaller",
        "Wininit",
        "Winlogon",
    ];
    if CRITICAL
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(name))
        || service_type & (SERVICE_KERNEL_DRIVER.0 | SERVICE_FILE_SYSTEM_DRIVER.0) != 0
        || start_type == SERVICE_BOOT_START.0
        || start_type == SERVICE_SYSTEM_START.0
        || protection != 0
    {
        return Err(CoreError::AccessDenied);
    }
    Ok(())
}

fn delete_after_stop(
    stop: impl FnOnce() -> Result<(), CoreError>,
    delete: impl FnOnce() -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    stop()?;
    delete()
}

/// Refuses critical/protected services and drivers before stopping or deleting.
pub fn delete_service(name: &str) -> Result<(), CoreError> {
    check_service_deletion(name, 0, SERVICE_DEMAND_START.0, 0)?;
    let wide = crate::registry::wide_name(name)?;
    // SAFETY: OpenSCManagerW opens local SCM for connecting to services.
    let scm = ScHandle(
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
            .map_err(win32_error)?,
    );
    // SAFETY: wide is NUL-terminated.
    let svc = ScHandle(
        unsafe {
            OpenServiceW(
                scm.0,
                PCWSTR(wide.as_ptr()),
                SERVICE_STOP | SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG | DELETE.0,
            )
        }
        .map_err(win32_error)?,
    );
    let mut buffer = vec![0u8; 4096];
    let config = query_service_buffer(&mut buffer, |buffer, needed| {
        // SAFETY: svc has query rights; the buffer is writable for the supplied byte count.
        unsafe {
            QueryServiceConfigW(
                svc.0,
                Some(buffer.as_mut_ptr().cast()),
                buffer.len() as u32,
                needed,
            )
        }
    })
    .map_err(win32_error)?;
    let header = config
        .get(..size_of::<QUERY_SERVICE_CONFIGW>())
        .ok_or(CoreError::Win32(13))?;
    // SAFETY: a successful query returned a full header; reading it unaligned is permitted.
    let config = unsafe {
        header
            .as_ptr()
            .cast::<QUERY_SERVICE_CONFIGW>()
            .read_unaligned()
    };
    let mut protection = SERVICE_LAUNCH_PROTECTED_INFO::default();
    let mut needed = 0;
    // SAFETY: protection is writable for its exact size and svc has SERVICE_QUERY_CONFIG.
    unsafe {
        QueryServiceConfig2W(
            svc.0,
            SERVICE_CONFIG_LAUNCH_PROTECTED,
            Some(std::slice::from_raw_parts_mut(
                (&raw mut protection).cast(),
                size_of::<SERVICE_LAUNCH_PROTECTED_INFO>(),
            )),
            &mut needed,
        )
    }
    .map_err(win32_error)?;
    check_service_deletion(
        name,
        config.dwServiceType.0,
        config.dwStartType.0,
        protection.dwLaunchProtected,
    )?;

    delete_after_stop(
        || {
            let mut status = SERVICE_STATUS::default();
            // SAFETY: svc has query rights and status is writable.
            unsafe { QueryServiceStatus(svc.0, &mut status) }.map_err(win32_error)?;
            if status.dwCurrentState == SERVICE_STOPPED {
                return Ok(());
            }
            if status.dwCurrentState != SERVICE_STOP_PENDING {
                // SAFETY: svc has stop rights and status is writable.
                unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) }
                    .map_err(win32_error)?;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                // SAFETY: svc has query rights and status is writable.
                unsafe { QueryServiceStatus(svc.0, &mut status) }.map_err(win32_error)?;
                if status.dwCurrentState == SERVICE_STOPPED {
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Err(CoreError::Win32(ERROR_TIMEOUT.0));
                }
                thread::sleep(Duration::from_millis(100));
            }
        },
        || {
            // SAFETY: the same validated service handle has DELETE access.
            unsafe { DeleteService(svc.0) }.map_err(win32_error)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletion_blocks_critical_services_drivers_and_protected_services() {
        for (name, kind, start, protection) in [
            ("rPcSs", SERVICE_WIN32.0, SERVICE_AUTO_START.0, 0),
            ("driver", SERVICE_KERNEL_DRIVER.0, SERVICE_DEMAND_START.0, 0),
            (
                "filter",
                SERVICE_FILE_SYSTEM_DRIVER.0,
                SERVICE_DEMAND_START.0,
                0,
            ),
            ("boot", SERVICE_WIN32.0, SERVICE_BOOT_START.0, 0),
            ("system", SERVICE_WIN32.0, SERVICE_SYSTEM_START.0, 0),
            ("protected", SERVICE_WIN32.0, SERVICE_DEMAND_START.0, 3),
        ] {
            assert!(matches!(
                check_service_deletion(name, kind, start, protection),
                Err(CoreError::AccessDenied)
            ));
        }
        assert!(
            check_service_deletion("Example", SERVICE_WIN32.0, SERVICE_DEMAND_START.0, 0).is_ok()
        );
    }

    #[test]
    fn deletion_does_not_continue_after_stop_failure_or_cancellation() {
        for error in [
            CoreError::AccessDenied,
            CoreError::Win32(1223),
            CoreError::Win32(ERROR_TIMEOUT.0),
        ] {
            assert!(
                delete_after_stop(|| Err(error), || panic!("delete after failed stop")).is_err()
            );
        }
        assert!(matches!(
            delete_after_stop(|| Ok(()), || Err(CoreError::AccessDenied)),
            Err(CoreError::AccessDenied)
        ));
    }

    #[test]
    fn failed_queries_never_expose_reused_or_reallocated_buffers() {
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
        let mut buffer = vec![0xff; 8];
        let mut calls = 0;
        let result = query_service_buffer(&mut buffer, |_, needed| {
            calls += 1;
            *needed = 8192;
            Err(if calls == 1 {
                ERROR_INSUFFICIENT_BUFFER
            } else {
                ERROR_ACCESS_DENIED
            }
            .into())
        });
        assert!(result.is_err());
        assert_eq!(calls, 2);
        assert_eq!(buffer.len(), 8192);

        let result = query_service_buffer(&mut buffer, |_, _| Err(ERROR_ACCESS_DENIED.into()));
        assert!(result.is_err());
        let result = query_service_buffer(&mut buffer, |bytes, _| {
            bytes.fill(0);
            Ok(())
        });
        assert!(result.unwrap().iter().all(|&byte| byte == 0));
    }

    #[test]
    fn service_query_retries_only_once_for_a_growing_buffer() {
        let mut buffer = vec![0; 8];
        let mut calls = 0;
        let result = query_service_buffer(&mut buffer, |bytes, needed| {
            calls += 1;
            *needed = bytes.len() as u32 + 8;
            Err(ERROR_INSUFFICIENT_BUFFER.into())
        });
        assert!(result.is_err());
        assert_eq!(calls, 2);
    }

    #[test]
    fn service_strings_stay_inside_the_current_buffer() {
        let bytes = [b'A', 0, 0, 0, b'B', 0];
        assert_eq!(read_wide_in_buffer(&bytes, bytes.as_ptr().cast()), "A");
        let tail = [b'X', 0, b'Y'];
        assert_eq!(read_wide_in_buffer(&tail, tail.as_ptr().cast()), "X");
        assert!(read_wide_in_buffer(&bytes, std::ptr::null()).is_empty());
        assert!(read_wide_in_buffer(&bytes, std::ptr::dangling()).is_empty());
        assert!(
            read_wide_in_buffer(&bytes, bytes.as_ptr().wrapping_add(bytes.len()).cast()).is_empty()
        );
    }

    #[test]
    fn service_status_and_start_type_map_correctly() {
        assert_eq!(
            ServiceStatus::from_raw(SERVICE_RUNNING),
            ServiceStatus::Running
        );
        assert_eq!(
            ServiceStatus::from_raw(SERVICE_STOPPED),
            ServiceStatus::Stopped
        );
        assert_eq!(
            ServiceStartType::from_raw(SERVICE_AUTO_START.0, false),
            ServiceStartType::Auto
        );
        assert_eq!(
            ServiceStartType::from_raw(SERVICE_AUTO_START.0, true),
            ServiceStartType::AutoDelayed
        );
        assert_eq!(
            ServiceStartType::from_raw(SERVICE_DEMAND_START.0, false),
            ServiceStartType::Manual
        );
        assert_eq!(
            ServiceStartType::from_raw(SERVICE_DISABLED.0, false),
            ServiceStartType::Disabled
        );
    }

    #[test]
    fn list_services_returns_local_windows_services() -> Result<(), CoreError> {
        let services = list_services()?;
        assert!(!services.is_empty());
        assert!(services.iter().any(|s| !s.name.is_empty()));
        Ok(())
    }
}
