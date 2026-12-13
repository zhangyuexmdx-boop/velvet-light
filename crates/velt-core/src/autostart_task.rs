//! Current-user, full-path-owned elevated logon task. No shell or stored credentials.

use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};

use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER,
    ERROR_INVALID_DATA, ERROR_INVALID_PARAMETER, ERROR_PATH_NOT_FOUND, HANDLE, HLOCAL, LocalFree,
    RPC_E_CHANGED_MODE,
};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows::Win32::Security::{
    CopySid, EqualSid, GetLengthSid, GetTokenInformation, LookupAccountNameW, PSID, SID_NAME_USE,
    TOKEN_ACCESS_MASK, TOKEN_ELEVATION, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER,
    TokenElevation, TokenUser,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ILogonTrigger, IRegisteredTask, ITaskDefinition, ITaskFolder, ITaskService,
    TASK_ACTION_EXEC, TASK_CREATE, TASK_DONT_ADD_PRINCIPAL_ACE, TASK_INSTANCES_IGNORE_NEW,
    TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_HIGHEST, TASK_TRIGGER_LOGON, TASK_UPDATE,
    TaskScheduler,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, HRESULT, Interface, PCWSTR, PWSTR, Result};

const TASK_NAME: &str = "VeltElevatedAutostart";
const ARGUMENTS: &str = "--no-elevate --minimized";
const LEGACY_ARGUMENTS: &str = "--no-elevate";

fn arguments_owned(args: &str) -> bool {
    let trimmed = args.trim();
    trimmed.eq_ignore_ascii_case(ARGUMENTS) || trimmed.eq_ignore_ascii_case(LEGACY_ARGUMENTS)
}

fn arguments_current(args: &str) -> bool {
    args.trim().eq_ignore_ascii_case(ARGUMENTS)
}

/// Only Enabled/Disabled refer to a correctly configured task owned by this installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Missing,
    Enabled,
    Disabled,
    Foreign,
    InvalidConfiguration,
}

/// Missing and Foreign never authorize deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveOutcome {
    Removed,
    Missing,
    Foreign,
}

/// Boundary at which a task operation failed; the original HRESULT is kept separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskQueryStage {
    ValidatePath,
    ReadCurrentUser,
    InitializeCom,
    CreateService,
    ConnectService,
    OpenFolder,
    ReadTask,
    ReadDefinition,
    ReadBinding,
    ResolvePrincipal,
    ReadConfiguration,
    ResolveTrigger,
    ReadEnabled,
    WriteDefinition,
    RegisterTask,
    RepairSecurity,
    SetEnabled,
    RemoveTask,
}

impl TaskQueryStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::ValidatePath => "检查程序位置",
            Self::ReadCurrentUser => "读取当前账户",
            Self::InitializeCom | Self::CreateService | Self::ConnectService | Self::OpenFolder => {
                "连接启动服务"
            }
            Self::ReadTask | Self::ReadDefinition | Self::ReadBinding => "读取启动项",
            Self::ResolvePrincipal | Self::ResolveTrigger => "确认启动账户",
            Self::ReadConfiguration | Self::ReadEnabled => "读取启动设置",
            Self::WriteDefinition | Self::RegisterTask | Self::SetEnabled => "保存启动设置",
            Self::RepairSecurity => "更新访问权限",
            Self::RemoveTask => "移除启动项",
        }
    }
}

/// Original Windows failure together with the operation that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskQueryError {
    pub stage: TaskQueryStage,
    pub code: HRESULT,
}

impl TaskQueryError {
    fn at(stage: TaskQueryStage) -> impl FnOnce(windows::core::Error) -> Self {
        move |error| Self {
            stage,
            code: error.code(),
        }
    }
}

impl std::fmt::Display for TaskQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}失败（0x{:08X}）",
            self.stage.label(),
            self.code.0 as u32
        )
    }
}

impl std::error::Error for TaskQueryError {}

type TaskResult<T> = std::result::Result<T, TaskQueryError>;

fn validate_executable(path: &Path) -> Result<PathBuf> {
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if !path.is_absolute()
        || units.iter().any(|c| [0, 10, 13, 34].contains(c))
        || path.components().any(|c| matches!(c, Component::ParentDir))
        || path.file_name().is_none()
        || path.to_str().is_none()
    {
        return Err(ERROR_INVALID_PARAMETER.into());
    }
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return Err(ERROR_INVALID_PARAMETER.into());
    };
    let mut normalized = match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
            PathBuf::from(format!("{}:\\", drive as char))
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => PathBuf::from(format!(
            r"\\{}\{}\",
            server.to_string_lossy(),
            share.to_string_lossy()
        )),
        _ => return Err(ERROR_INVALID_PARAMETER.into()),
    };
    for component in components {
        if let Component::Normal(name) = component {
            normalized.push(name);
        }
    }
    Ok(normalized)
}

struct ComApartment(bool);
impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balances this thread's successful CoInitializeEx after all COM interfaces drop.
            unsafe { CoUninitialize() };
        }
    }
}

#[inline(never)]
pub(crate) fn open_process_token(handle: HANDLE, rights: TOKEN_ACCESS_MASK) -> Result<OwnedHandle> {
    let mut token = HANDLE::default();
    // SAFETY: handle is live; token receives an owned token handle.
    unsafe { OpenProcessToken(handle, rights, &mut token) }?;
    // SAFETY: OpenProcessToken transferred ownership on success.
    Ok(unsafe { OwnedHandle::from_raw_handle(token.0) })
}

#[inline(never)]
pub(crate) fn query_token_buffer(
    token: HANDLE,
    class: TOKEN_INFORMATION_CLASS,
) -> Result<Vec<usize>> {
    let mut needed = 0;
    // SAFETY: token is live; None queries the required byte count.
    let _ = unsafe { GetTokenInformation(token, class, None, 0, &mut needed) };
    if needed == 0 {
        return Err(windows::core::Error::from_thread());
    }
    let mut data = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
    // SAFETY: data is pointer-aligned and covers needed writable bytes.
    unsafe {
        GetTokenInformation(
            token,
            class,
            Some(data.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }?;
    Ok(data)
}

fn current_user_sid(require_elevated: bool) -> Result<BSTR> {
    // SAFETY: The current process is live.
    let token = open_process_token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)
        .map_err(|_| windows::core::Error::from(ERROR_ACCESS_DENIED))?;
    let raw_token = HANDLE(token.as_raw_handle());
    if require_elevated {
        let data = query_token_buffer(raw_token, TokenElevation)
            .map_err(|_| windows::core::Error::from(ERROR_ACCESS_DENIED))?;
        if std::mem::size_of_val(data.as_slice()) < size_of::<TOKEN_ELEVATION>() {
            return Err(ERROR_INVALID_DATA.into());
        }
        // SAFETY: query_token_buffer returned an aligned buffer at least TOKEN_ELEVATION in size.
        let elevation = unsafe { &*data.as_ptr().cast::<TOKEN_ELEVATION>() };
        if elevation.TokenIsElevated == 0 {
            return Err(ERROR_ACCESS_DENIED.into());
        }
    }
    let buffer = query_token_buffer(raw_token, TokenUser)
        .map_err(|_| windows::core::Error::from(ERROR_INVALID_DATA))?;
    if std::mem::size_of_val(buffer.as_slice()) < size_of::<TOKEN_USER>() {
        return Err(ERROR_INVALID_DATA.into());
    }
    // SAFETY: Successful TokenUser query initialized the aligned structure and its in-buffer SID.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let mut sid = PWSTR::null();
    // SAFETY: The SID remains live in buffer; the API allocates the terminated output string.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) }?;
    // SAFETY: sid is the terminated allocation returned by ConvertSidToStringSidW.
    let result = unsafe { sid.to_string() };
    // SAFETY: ConvertSidToStringSidW transfers a LocalAlloc string freed exactly once.
    unsafe { LocalFree(Some(HLOCAL(sid.0.cast()))) };
    result
        .map(BSTR::from)
        .map_err(|_| ERROR_INVALID_DATA.into())
}

fn resolve_sid(identity: &str) -> Result<Vec<u32>> {
    if identity.is_empty() || identity.contains('\0') {
        return Err(ERROR_INVALID_DATA.into());
    }
    let name: Vec<u16> = identity.encode_utf16().chain(Some(0)).collect();
    if identity
        .get(..2)
        .is_some_and(|s| s.eq_ignore_ascii_case("S-"))
    {
        let mut sid = PSID::default();
        // SAFETY: name is terminated and live; sid receives a LocalAlloc SID on success.
        unsafe { ConvertStringSidToSidW(PCWSTR(name.as_ptr()), &mut sid) }?;
        // SAFETY: Conversion succeeded and returned a valid SID.
        let length = unsafe { GetLengthSid(sid) };
        let mut bytes = vec![0u32; (length as usize).div_ceil(size_of::<u32>())];
        // SAFETY: Both SIDs are aligned; destination has at least length writable bytes.
        let copied = unsafe { CopySid(length, PSID(bytes.as_mut_ptr().cast()), sid) };
        // SAFETY: The converted SID is a LocalAlloc allocation freed exactly once.
        unsafe { LocalFree(Some(HLOCAL(sid.0))) };
        copied?;
        return Ok(bytes);
    }
    let mut size = 0;
    let mut domain_size = 0;
    let mut usage = SID_NAME_USE::default();
    // SAFETY: Null buffers request sizes; name is terminated and all outputs are writable.
    if let Err(error) = unsafe {
        LookupAccountNameW(
            None,
            PCWSTR(name.as_ptr()),
            None,
            &mut size,
            None,
            &mut domain_size,
            &mut usage,
        )
    } && error.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult()
    {
        return Err(error);
    }
    if size == 0 {
        return Err(ERROR_INVALID_DATA.into());
    }
    let mut bytes = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
    let mut domain = vec![0u16; domain_size as usize];
    // SAFETY: Aligned SID and UTF-16 buffers match the queried sizes; inputs live through the call.
    unsafe {
        LookupAccountNameW(
            None,
            PCWSTR(name.as_ptr()),
            Some(PSID(bytes.as_mut_ptr().cast())),
            &mut size,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_size,
            &mut usage,
        )
    }?;
    Ok(bytes)
}

fn identities_match(identity: &str, expected_sid: &str) -> Result<bool> {
    let identity = resolve_sid(identity)?;
    let expected = resolve_sid(expected_sid)?;
    // SAFETY: Both aligned buffers contain complete SIDs returned by successful Windows APIs.
    Ok(unsafe {
        EqualSid(
            PSID(identity.as_ptr().cast_mut().cast()),
            PSID(expected.as_ptr().cast_mut().cast()),
        )
    }
    .is_ok())
}

fn with_scheduler<T>(
    require_elevated: bool,
    f: impl FnOnce(&ITaskService, &ITaskFolder, &BSTR) -> TaskResult<T>,
) -> TaskResult<T> {
    use TaskQueryStage::*;
    // SAFETY: Initializes COM on the calling thread; an existing apartment is also supported.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        return Err(TaskQueryError {
            stage: InitializeCom,
            code: hr,
        });
    }
    let _apartment = ComApartment(hr.is_ok());
    let sid = current_user_sid(require_elevated).map_err(TaskQueryError::at(ReadCurrentUser))?;
    // SAFETY: Creates the local Task Scheduler service in the initialized apartment.
    let service: ITaskService =
        unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }
            .map_err(TaskQueryError::at(CreateService))?;
    let empty = VARIANT::default();
    // SAFETY: Live COM interface and empty variants select the local service and current token.
    unsafe { service.Connect(&empty, &empty, &empty, &empty) }
        .map_err(TaskQueryError::at(ConnectService))?;
    // SAFETY: The service is connected; the root folder BSTR lives through the call.
    let folder =
        unsafe { service.GetFolder(&BSTR::from("\\")) }.map_err(TaskQueryError::at(OpenFolder))?;
    f(&service, &folder, &sid)
}

fn is_missing(code: HRESULT) -> bool {
    code == ERROR_FILE_NOT_FOUND.to_hresult() || code == ERROR_PATH_NOT_FOUND.to_hresult()
}

fn get_task(folder: &ITaskFolder) -> TaskResult<Option<IRegisteredTask>> {
    // SAFETY: folder is a connected local COM interface; name is a live BSTR.
    match unsafe { folder.GetTask(&BSTR::from(TASK_NAME)) } {
        Ok(task) => Ok(Some(task)),
        Err(e) if is_missing(e.code()) => Ok(None),
        Err(e) => Err(TaskQueryError::at(TaskQueryStage::ReadTask)(e)),
    }
}

fn paths_match(path: &str, expected: &Path) -> bool {
    let Ok(path) = validate_executable(Path::new(path)) else {
        return false;
    };
    path.to_string_lossy().to_ascii_lowercase() == expected.to_string_lossy().to_ascii_lowercase()
}

fn owns_definition(def: &ITaskDefinition, exe: &Path, sid: &BSTR) -> TaskResult<bool> {
    let binding = (|| -> Result<Option<BSTR>> {
        // SAFETY: Live task interfaces populate typed outputs; action index is checked by Count.
        unsafe {
            let actions = def.Actions()?;
            let mut count = 0;
            actions.Count(&mut count)?;
            if count != 1 {
                return Ok(None);
            }
            let action = actions.get_Item(1)?;
            let mut kind = Default::default();
            action.Type(&mut kind)?;
            if kind != TASK_ACTION_EXEC {
                return Ok(None);
            }
            let exec: IExecAction = action.cast()?;
            let mut path = BSTR::new();
            let mut args = BSTR::new();
            exec.Path(&mut path)?;
            exec.Arguments(&mut args)?;
            if !paths_match(&path.to_string(), exe) || !arguments_owned(&args.to_string()) {
                return Ok(None);
            }
            let mut user = BSTR::new();
            def.Principal()?.UserId(&mut user)?;
            Ok(Some(user))
        }
    })()
    .map_err(TaskQueryError::at(TaskQueryStage::ReadBinding))?;
    let Some(user) = binding else {
        return Ok(false);
    };
    identities_match(&user.to_string(), &sid.to_string())
        .map_err(TaskQueryError::at(TaskQueryStage::ResolvePrincipal))
}

fn has_current_arguments(def: &ITaskDefinition) -> TaskResult<bool> {
    (|| -> Result<bool> {
        // SAFETY: Live task interfaces populate typed outputs; action index is checked by Count.
        unsafe {
            let actions = def.Actions()?;
            let mut count = 0;
            actions.Count(&mut count)?;
            if count != 1 {
                return Ok(false);
            }
            let action = actions.get_Item(1)?;
            let mut kind = Default::default();
            action.Type(&mut kind)?;
            if kind != TASK_ACTION_EXEC {
                return Ok(false);
            }
            let exec: IExecAction = action.cast()?;
            let mut args = BSTR::new();
            exec.Arguments(&mut args)?;
            Ok(arguments_current(&args.to_string()))
        }
    })()
    .map_err(TaskQueryError::at(TaskQueryStage::ReadBinding))
}

fn configuration_matches(def: &ITaskDefinition, sid: &BSTR) -> TaskResult<bool> {
    let trigger_user = (|| -> Result<Option<BSTR>> {
        // SAFETY: Live COM interfaces populate typed outputs; trigger indexing follows Count.
        unsafe {
            let principal = def.Principal()?;
            let mut level = Default::default();
            let mut logon = Default::default();
            principal.RunLevel(&mut level)?;
            principal.LogonType(&mut logon)?;
            let triggers = def.Triggers()?;
            let mut count = 0;
            triggers.Count(&mut count)?;
            if count != 1 || level != TASK_RUNLEVEL_HIGHEST || logon != TASK_LOGON_INTERACTIVE_TOKEN
            {
                return Ok(None);
            }
            let trigger = triggers.get_Item(1)?;
            let mut kind = Default::default();
            let mut enabled = Default::default();
            trigger.Type(&mut kind)?;
            trigger.Enabled(&mut enabled)?;
            if kind != TASK_TRIGGER_LOGON || !enabled.as_bool() {
                return Ok(None);
            }
            let trigger: ILogonTrigger = trigger.cast()?;
            let mut user = BSTR::new();
            trigger.UserId(&mut user)?;
            let settings = def.Settings()?;
            let mut disallow_battery = Default::default();
            let mut stop_battery = Default::default();
            settings.DisallowStartIfOnBatteries(&mut disallow_battery)?;
            settings.StopIfGoingOnBatteries(&mut stop_battery)?;
            if disallow_battery.as_bool() || stop_battery.as_bool() {
                return Ok(None);
            }
            Ok(Some(user))
        }
    })()
    .map_err(TaskQueryError::at(TaskQueryStage::ReadConfiguration))?;
    let Some(user) = trigger_user else {
        return Ok(false);
    };
    identities_match(&user.to_string(), &sid.to_string())
        .map_err(TaskQueryError::at(TaskQueryStage::ResolveTrigger))
}

fn definition_status(def: &ITaskDefinition, exe: &Path, sid: &BSTR) -> TaskResult<TaskStatus> {
    if !owns_definition(def, exe, sid)? {
        return Ok(TaskStatus::Foreign);
    }
    if !configuration_matches(def, sid)? {
        return Ok(TaskStatus::InvalidConfiguration);
    }
    let mut enabled = Default::default();
    // SAFETY: Settings belongs to the live definition; enabled is writable.
    unsafe {
        def.Settings()
            .and_then(|settings| settings.Enabled(&mut enabled))
    }
    .map_err(TaskQueryError::at(TaskQueryStage::ReadEnabled))?;
    Ok(if enabled.as_bool() {
        TaskStatus::Enabled
    } else {
        TaskStatus::Disabled
    })
}

fn task_definition(task: &IRegisteredTask) -> TaskResult<ITaskDefinition> {
    // SAFETY: task is a live interface returned by the connected scheduler.
    unsafe { task.Definition() }.map_err(TaskQueryError::at(TaskQueryStage::ReadDefinition))
}

/// Read-only query. Neither ownership checks nor cleanup require the executable to exist.
pub fn query(exe: &Path) -> TaskResult<TaskStatus> {
    let exe = validate_executable(exe).map_err(TaskQueryError::at(TaskQueryStage::ValidatePath))?;
    with_scheduler(false, |_, folder, sid| {
        let Some(task) = get_task(folder)? else {
            return Ok(TaskStatus::Missing);
        };
        definition_status(&task_definition(&task)?, &exe, sid)
    })
}

fn task_sddl(sid: &BSTR) -> BSTR {
    BSTR::from(format!(
        "O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{sid})"
    ))
}

fn set_task_security(task: &IRegisteredTask, sid: &BSTR) -> TaskResult<()> {
    // SAFETY: Caller verified task ownership; SDDL is built from the current token's SID.
    unsafe { task.SetSecurityDescriptor(&task_sddl(sid), TASK_DONT_ADD_PRINCIPAL_ACE.0) }
        .map_err(TaskQueryError::at(TaskQueryStage::RepairSecurity))
}

/// Repairs legacy ACLs and upgrades legacy autostart arguments without enabling disabled tasks
/// or touching another installation.
pub fn repair_security(exe: &Path) -> TaskResult<TaskStatus> {
    let exe = validate_executable(exe).map_err(TaskQueryError::at(TaskQueryStage::ValidatePath))?;
    with_scheduler(true, |service, folder, sid| {
        let Some(task) = get_task(folder)? else {
            return Ok(TaskStatus::Missing);
        };
        let def = task_definition(&task)?;
        let status = definition_status(&def, &exe, sid)?;
        if status != TaskStatus::Foreign {
            set_task_security(&task, sid)?;
            if matches!(status, TaskStatus::Enabled | TaskStatus::Disabled)
                && !has_current_arguments(&def)?
            {
                let updated = new_definition(service, &exe, sid)
                    .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
                if status == TaskStatus::Disabled {
                    // SAFETY: Live task settings interface owned by updated definition.
                    unsafe { updated.Settings().and_then(|s| s.SetEnabled(false.into())) }
                        .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
                }
                let empty = VARIANT::default();
                // SAFETY: Live interfaces and variants; existing owned task is upgraded in place
                // while preserving its enabled/disabled state and protected SDDL.
                unsafe {
                    folder.RegisterTaskDefinition(
                        &BSTR::from(TASK_NAME),
                        &updated,
                        TASK_UPDATE.0 | TASK_DONT_ADD_PRINCIPAL_ACE.0,
                        &VARIANT::from(sid.clone()),
                        &empty,
                        TASK_LOGON_INTERACTIVE_TOKEN,
                        &VARIANT::from(task_sddl(sid)),
                    )
                }
                .map_err(TaskQueryError::at(TaskQueryStage::RegisterTask))?;
            }
        }
        Ok(status)
    })
}

fn new_definition(service: &ITaskService, exe: &Path, sid: &BSTR) -> Result<ITaskDefinition> {
    // SAFETY: Connected service and owned child interfaces; all BSTR inputs live through each call.
    unsafe {
        let def = service.NewTask(0)?;
        let principal = def.Principal()?;
        principal.SetUserId(sid)?;
        principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
        principal.SetRunLevel(TASK_RUNLEVEL_HIGHEST)?;
        let trigger = def.Triggers()?.Create(TASK_TRIGGER_LOGON)?;
        trigger.SetEnabled(true.into())?;
        let logon: ILogonTrigger = trigger.cast()?;
        logon.SetUserId(sid)?;
        logon.SetDelay(&BSTR::from("PT2S"))?;
        let settings = def.Settings()?;
        settings.SetEnabled(true.into())?;
        settings.SetDisallowStartIfOnBatteries(false.into())?;
        settings.SetStopIfGoingOnBatteries(false.into())?;
        settings.SetRunOnlyIfIdle(false.into())?;
        settings.SetRunOnlyIfNetworkAvailable(false.into())?;
        settings.SetExecutionTimeLimit(&BSTR::from("PT0S"))?;
        settings.SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW)?;
        let exec: IExecAction = def.Actions()?.Create(TASK_ACTION_EXEC)?.cast()?;
        exec.SetPath(&BSTR::from(exe.to_string_lossy().as_ref()))?;
        exec.SetArguments(&BSTR::from(ARGUMENTS))?;
        Ok(def)
    }
}

/// Enables or repairs the current user's owned task with a protected, read-only user ACE.
pub fn enable(exe: &Path) -> TaskResult<()> {
    let exe = validate_executable(exe).map_err(TaskQueryError::at(TaskQueryStage::ValidatePath))?;
    with_scheduler(true, |service, folder, sid| {
        let flags = if let Some(task) = get_task(folder)? {
            let def = task_definition(&task)?;
            if !owns_definition(&def, &exe, sid)? {
                return Err(TaskQueryError {
                    stage: TaskQueryStage::ReadBinding,
                    code: ERROR_ALREADY_EXISTS.to_hresult(),
                });
            }
            set_task_security(&task, sid)?;
            if configuration_matches(&def, sid)? && has_current_arguments(&def)? {
                // SAFETY: Only the task verified for this path and SID is enabled.
                return unsafe { task.SetEnabled(true.into()) }
                    .map_err(TaskQueryError::at(TaskQueryStage::SetEnabled));
            }
            TASK_UPDATE
        } else {
            TASK_CREATE
        };
        let def = new_definition(service, &exe, sid)
            .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
        let empty = VARIANT::default();
        // SAFETY: Live interfaces and variants; an existing task was verified before update.
        unsafe {
            folder.RegisterTaskDefinition(
                &BSTR::from(TASK_NAME),
                &def,
                flags.0 | TASK_DONT_ADD_PRINCIPAL_ACE.0,
                &VARIANT::from(sid.clone()),
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &VARIANT::from(task_sddl(sid)),
            )
        }
        .map_err(TaskQueryError::at(TaskQueryStage::RegisterTask))?;
        Ok(())
    })
}

/// Removes only the full-path/current-user task; Foreign is never reported as a successful removal.
pub fn remove(exe: &Path) -> TaskResult<RemoveOutcome> {
    let exe = validate_executable(exe).map_err(TaskQueryError::at(TaskQueryStage::ValidatePath))?;
    with_scheduler(false, |_, folder, sid| {
        let Some(task) = get_task(folder)? else {
            return Ok(RemoveOutcome::Missing);
        };
        if !owns_definition(&task_definition(&task)?, &exe, sid)? {
            return Ok(RemoveOutcome::Foreign);
        }
        // SAFETY: Only the task just verified for this installation and current SID is removed.
        match unsafe { folder.DeleteTask(&BSTR::from(TASK_NAME), 0) } {
            Ok(()) => Ok(RemoveOutcome::Removed),
            Err(e) if is_missing(e.code()) => Ok(RemoveOutcome::Missing),
            Err(e) => Err(TaskQueryError::at(TaskQueryStage::RemoveTask)(e)),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_arguments_recognize_legacy_and_current_only() {
        assert!(arguments_owned("--no-elevate --minimized"));
        assert!(arguments_owned("--NO-ELEVATE --MINIMIZED"));
        assert!(arguments_owned("--no-elevate"));
        assert!(!arguments_owned(""));
        assert!(!arguments_owned("--minimized"));
        assert!(!arguments_owned("--no-elevate --minimized --extra"));

        assert!(arguments_current("--no-elevate --minimized"));
        assert!(arguments_current("  --NO-ELEVATE --MINIMIZED "));
        assert!(!arguments_current("--no-elevate"));
    }

    #[test]
    fn validates_and_normalizes_portable_paths_without_requiring_a_file() {
        for path in [
            "velt.exe",
            "C:velt.exe",
            r"\Apps\velt.exe",
            r"C:\Apps\..\velt.exe",
            r"\\?\C:\Apps\..\velt.exe",
            r"\\.\C:\Apps\velt.exe",
            r"\\?\GLOBALROOT\Device\velt.exe",
            "C:\\Apps\\bad\"\\velt.exe",
            "C:\\Apps\\bad\0\\velt.exe",
            "C:\\Apps\\bad\r\n\\velt.exe",
            r"C:\",
            r"\\server\share\",
        ] {
            assert!(validate_executable(Path::new(path)).is_err(), "{path:?}");
        }
        for (path, expected) in [
            (r"C:\Apps\velt-nightly.exe", r"C:\Apps\velt-nightly.exe"),
            (
                r"\\?\C:\Apps\velt-v0.2.x-x64.exe",
                r"C:\Apps\velt-v0.2.x-x64.exe",
            ),
            (
                r"\\?\UNC\server\share\工具\renamed.exe",
                r"\\server\share\工具\renamed.exe",
            ),
            (r"C:/Apps/./other.exe", r"C:\Apps\other.exe"),
        ] {
            assert_eq!(
                validate_executable(Path::new(path)).ok().as_deref(),
                Some(Path::new(expected))
            );
        }
        assert!(paths_match(
            r"\\?\c:\apps\VELT.EXE",
            Path::new(r"C:\Apps\velt.exe")
        ));
        assert!(!paths_match(
            r"D:\Apps\velt.exe",
            Path::new(r"C:\Apps\velt.exe")
        ));
    }

    #[test]
    fn sid_comparison_uses_binary_identity_and_keeps_resolution_errors() -> Result<()> {
        assert!(identities_match("S-1-5-18", "S-1-5-18")?);
        assert!(!identities_match("S-1-5-18", "S-1-5-19")?);
        assert!(identities_match("S-1-bad", "S-1-5-18").is_err());
        assert!(identities_match("", "S-1-5-18").is_err());
        assert!(identities_match("VeltNonexistentAccount-943b846f", "S-1-5-18").is_err());
        Ok(())
    }

    #[test]
    fn account_names_and_sid_strings_match_the_current_token() -> Result<()> {
        use windows::Win32::Security::LookupAccountSidW;
        let sid = current_user_sid(false)?.to_string();
        let binary = resolve_sid(&sid)?;
        let ptr = PSID(binary.as_ptr().cast_mut().cast());
        let mut name_len = 0;
        let mut domain_len = 0;
        let mut usage = SID_NAME_USE::default();
        // SAFETY: Valid SID and writable size outputs; null buffers request required lengths.
        let _ = unsafe {
            LookupAccountSidW(
                None,
                ptr,
                None,
                &mut name_len,
                None,
                &mut domain_len,
                &mut usage,
            )
        };
        let mut name = vec![0u16; name_len as usize];
        let mut domain = vec![0u16; domain_len as usize];
        // SAFETY: SID remains live and both output buffers have the queried UTF-16 capacities.
        unsafe {
            LookupAccountSidW(
                None,
                ptr,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                Some(PWSTR(domain.as_mut_ptr())),
                &mut domain_len,
                &mut usage,
            )
        }?;
        let name =
            String::from_utf16_lossy(name.get(..name_len as usize).ok_or(ERROR_INVALID_DATA)?);
        let domain = String::from_utf16_lossy(
            domain
                .get(..domain_len as usize)
                .ok_or(ERROR_INVALID_DATA)?,
        );
        assert!(identities_match(&name, &sid)?);
        assert!(identities_match(&format!(r"{domain}\{name}"), &sid)?);
        Ok(())
    }

    #[test]
    fn errors_keep_stage_and_original_hresult() {
        for code in [
            ERROR_ACCESS_DENIED.to_hresult(),
            HRESULT(0x80041315u32 as i32),
        ] {
            assert!(!is_missing(code));
            let error = TaskQueryError::at(TaskQueryStage::ReadTask)(code.into());
            assert_eq!(error.stage, TaskQueryStage::ReadTask);
            assert_eq!(error.code, code);
            assert!(
                error
                    .to_string()
                    .contains(&format!("0x{:08X}", code.0 as u32))
            );
        }
        assert!(is_missing(ERROR_FILE_NOT_FOUND.to_hresult()));
        assert!(is_missing(ERROR_PATH_NOT_FOUND.to_hresult()));
        let error = query(Path::new("relative.exe")).unwrap_err();
        assert_eq!(error.stage, TaskQueryStage::ValidatePath);
        assert_eq!(error.code, ERROR_INVALID_PARAMETER.to_hresult());
    }

    #[test]
    fn definition_classifies_owned_disabled_foreign_and_invalid_tasks() -> TaskResult<()> {
        with_scheduler(false, |service, _, sid| {
            let exe = Path::new(r"C:\Velt-test-not-installed\renamed.exe");
            let def = new_definition(service, exe, sid)
                .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
            assert_eq!(definition_status(&def, exe, sid)?, TaskStatus::Enabled);
            assert_eq!(
                definition_status(&def, Path::new(r"D:\other.exe"), sid)?,
                TaskStatus::Foreign
            );
            // SAFETY: In-memory definition only; no task is registered or changed on the host.
            unsafe {
                def.Settings()
                    .and_then(|settings| settings.SetEnabled(false.into()))
            }
            .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
            assert_eq!(definition_status(&def, exe, sid)?, TaskStatus::Disabled);
            let (trigger, exec) = (|| -> Result<(ILogonTrigger, IExecAction)> {
                // SAFETY: This in-memory definition has exactly one logon trigger and exec action.
                unsafe {
                    Ok((
                        def.Triggers()?.get_Item(1)?.cast()?,
                        def.Actions()?.get_Item(1)?.cast()?,
                    ))
                }
            })()
            .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
            // SAFETY: Only the unregistered test definition's live trigger is modified.
            unsafe { trigger.SetUserId(&BSTR::from("S-1-0-0")) }
                .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
            assert_eq!(
                definition_status(&def, exe, sid)?,
                TaskStatus::InvalidConfiguration
            );
            // SAFETY: Only the unregistered test definition's live trigger is modified.
            unsafe { trigger.SetUserId(&BSTR::from("S-1-bad")) }
                .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
            let error = definition_status(&def, exe, sid).unwrap_err();
            assert_eq!(error.stage, TaskQueryStage::ResolveTrigger);
            assert_eq!(error.code, resolve_sid("S-1-bad").unwrap_err().code());
            // SAFETY: Both child interfaces belong to the unregistered test definition.
            unsafe {
                trigger
                    .SetUserId(sid)
                    .and_then(|_| exec.SetArguments(&BSTR::from("--other")))
            }
            .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
            assert_eq!(definition_status(&def, exe, sid)?, TaskStatus::Foreign);
            // SAFETY: Only the unregistered test definition's exec action is modified.
            unsafe { exec.SetArguments(&BSTR::from(ARGUMENTS)) }
                .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
            // SAFETY: Only the unregistered test definition's principal is modified.
            unsafe {
                def.Principal()
                    .and_then(|p| p.SetUserId(&BSTR::from("S-1-0-0")))
            }
            .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
            assert_eq!(definition_status(&def, exe, sid)?, TaskStatus::Foreign);
            // SAFETY: Only the unregistered test definition's principal is modified.
            unsafe {
                def.Principal()
                    .and_then(|p| p.SetUserId(&BSTR::from("S-1-bad")))
            }
            .map_err(TaskQueryError::at(TaskQueryStage::WriteDefinition))?;
            let error = definition_status(&def, exe, sid).unwrap_err();
            assert_eq!(error.stage, TaskQueryStage::ResolvePrincipal);
            assert_eq!(error.code, resolve_sid("S-1-bad").unwrap_err().code());
            Ok(())
        })
    }

    #[test]
    fn protected_acl_grants_the_user_read_only_access() {
        assert_eq!(
            task_sddl(&BSTR::from("S-1-5-21-123")).to_string(),
            "O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;S-1-5-21-123)"
        );
    }
}
