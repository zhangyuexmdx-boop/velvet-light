//! Checked NT process, thread, handle, and per-processor queries.

use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_INVALID_DATA, ERROR_NOT_ENOUGH_MEMORY, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    FILE_NAME_NORMALIZED, FILE_TYPE_DISK, GetFileType, GetFinalPathNameByHandleW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

use crate::{
    CoreError, ProcessCategory, ProcessCounters, ProcessGroup, ProcessHandleItem, ProcessSample,
    ThreadInfo, ThreadState,
};

const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xc0000004_u32 as i32;
const SYSTEM_STORE_INFORMATION: u32 = 109;
const SYSTEM_STORE_INFORMATION_VERSION: u32 = 1;
const MEM_COMPRESSION_INFO_REQUEST: u32 = 20;
const SM_MEM_COMPRESSION_INFO_VERSION: u32 = 3;

#[repr(C)]
struct SystemStoreInformation {
    version: u32,
    information_class: u32,
    data: *mut c_void,
    length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmStoreCompressionInformation {
    version: u32,
    compression_pid: u32,
    working_set_size: u64,
    total_data_compressed: u64,
    total_compressed_size: u64,
    total_unique_data_compressed: u64,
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
    fn NtSetInformationProcess(
        process: HANDLE,
        information_class: u32,
        information: *const c_void,
        information_length: u32,
    ) -> i32;
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
    fn NtQuerySystemInformationEx(
        information_class: u32,
        input: *const c_void,
        input_length: u32,
        information: *mut c_void,
        information_length: u32,
        return_length: *mut u32,
    ) -> i32;
    fn NtQuerySystemInformation(
        information_class: u32,
        information: *mut c_void,
        information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

// SYSTEM_PROCESS_INFORMATION, followed by NumberOfThreads thread records.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SystemProcessInformation {
    next_entry_offset: u32,
    number_of_threads: u32,
    working_set_private_size: u64,
    hard_fault_count: u32,
    number_of_threads_high_watermark: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UnicodeString,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
    handle_count: u32,
    session_id: u32,
    unique_process_key: usize,
    peak_virtual_size: usize,
    virtual_size: usize,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_page_count: usize,
    read_operation_count: i64,
    write_operation_count: i64,
    other_operation_count: i64,
    read_transfer_count: i64,
    write_transfer_count: i64,
    other_transfer_count: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SystemThreadInformation {
    kernel_time: i64,
    user_time: i64,
    create_time: i64,
    wait_time: u32,
    start_address: usize,
    process_id: usize,
    thread_id: usize,
    priority: i32,
    base_priority: i32,
    context_switches: u32,
    thread_state: u32,
    wait_reason: u32,
}

fn invalid_data() -> CoreError {
    CoreError::Win32(ERROR_INVALID_DATA.0)
}

pub(super) fn process_status(status: i32) -> Result<(), CoreError> {
    match status as u32 {
        0xc0000022 => Err(CoreError::AccessDenied),
        0xc000000b | 0xc000010a => Err(CoreError::NotFound),
        _ if status < 0 => Err(CoreError::NtStatus(status)),
        _ => Ok(()),
    }
}

pub(super) fn suspend(handle: HANDLE) -> Result<(), CoreError> {
    // SAFETY: caller holds a live process handle with PROCESS_SUSPEND_RESUME rights.
    process_status(unsafe { NtSuspendProcess(handle) })
}

pub(super) fn resume(handle: HANDLE) -> Result<(), CoreError> {
    // SAFETY: caller holds a live process handle with PROCESS_SUSPEND_RESUME rights.
    process_status(unsafe { NtResumeProcess(handle) })
}

pub(crate) const PROCESS_IO_PRIORITY: u32 = 33;
pub(crate) const PROCESS_PAGE_PRIORITY: u32 = 39;

pub(crate) fn query_process_u32_info(handle: HANDLE, info_class: u32) -> Result<u32, CoreError> {
    let mut value: u32 = 0;
    let mut ret_len: u32 = 0;
    // SAFETY: handle is a live process handle with query rights; value and ret_len are valid writable 4-byte targets.
    let status = unsafe {
        NtQueryInformationProcess(
            handle,
            info_class,
            (&raw mut value).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
            &mut ret_len,
        )
    };
    process_status(status)?;
    Ok(value)
}

pub(crate) fn set_process_u32_info(
    handle: HANDLE,
    info_class: u32,
    value: u32,
) -> Result<(), CoreError> {
    // SAFETY: handle is a live process handle with PROCESS_SET_INFORMATION rights; value is a 4-byte stack scalar.
    let status = unsafe {
        NtSetInformationProcess(
            handle,
            info_class,
            (&raw const value).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    process_status(status)
}

pub(super) fn command_line(handle: HANDLE) -> Result<String, CoreError> {
    let mut buffer = vec![0u8; 512];
    loop {
        let length =
            u32::try_from(buffer.len()).map_err(|_| CoreError::Win32(ERROR_NOT_ENOUGH_MEMORY.0))?;
        let mut returned = 0;
        // SAFETY: handle is live; buffer and returned are writable for the given sizes.
        let status = unsafe {
            NtQueryInformationProcess(
                handle,
                60,
                buffer.as_mut_ptr().cast(),
                length,
                &mut returned,
            )
        };
        if matches!(status as u32, 0xc0000004 | 0xc0000023 | 0x80000005) && returned > length {
            buffer.resize(returned as usize, 0);
            continue;
        }
        process_status(status)?;
        let bytes = buffer.get(..returned as usize).ok_or_else(invalid_data)?;
        return parse_command_line(bytes);
    }
}

fn parse_command_line(buffer: &[u8]) -> Result<String, CoreError> {
    let header = buffer
        .get(..size_of::<UnicodeString>())
        .ok_or_else(invalid_data)?;
    // SAFETY: header covers the integer/pointer-only layout; alignment is not assumed.
    let name = unsafe { header.as_ptr().cast::<UnicodeString>().read_unaligned() };
    if name.length == 0 {
        return Ok(String::new());
    }
    decode_name(buffer, &name, size_of::<UnicodeString>())
}

pub(crate) fn query_memory_compression_store_bytes() -> Result<u64, CoreError> {
    static COMPRESSION_PRIV_INIT: std::sync::Once = std::sync::Once::new();
    if crate::is_elevated() {
        COMPRESSION_PRIV_INIT.call_once(|| {
            let _ = crate::memory::enable_privilege(
                windows::Win32::Security::SE_PROF_SINGLE_PROCESS_NAME,
            );
        });
    }

    let mut info = SmStoreCompressionInformation {
        version: SM_MEM_COMPRESSION_INFO_VERSION,
        ..Default::default()
    };
    let mut store = SystemStoreInformation {
        version: SYSTEM_STORE_INFORMATION_VERSION,
        information_class: MEM_COMPRESSION_INFO_REQUEST,
        data: (&raw mut info).cast::<c_void>(),
        length: size_of::<SmStoreCompressionInformation>() as u32,
    };
    let mut returned = 0u32;
    // SAFETY: store points to a valid SystemStoreInformation header whose data pointer
    // references the live SmStoreCompressionInformation struct for the duration of the call.
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_STORE_INFORMATION,
            (&raw mut store).cast::<c_void>(),
            size_of::<SystemStoreInformation>() as u32,
            &mut returned,
        )
    };
    parse_memory_compression_store_result(status, &info, returned, SM_MEM_COMPRESSION_INFO_VERSION)
}

fn parse_memory_compression_store_result(
    status: i32,
    info: &SmStoreCompressionInformation,
    returned: u32,
    expected_version: u32,
) -> Result<u64, CoreError> {
    process_status(status)?;
    let store_len = size_of::<SystemStoreInformation>() as u32;
    let info_len = size_of::<SmStoreCompressionInformation>() as u32;
    if returned != 0 && returned < store_len && returned < info_len {
        return Err(invalid_data());
    }
    if info.version != expected_version {
        return Err(invalid_data());
    }
    Ok(info.working_set_size)
}

pub(super) fn query_processes(buffer: &mut Vec<u8>) -> Result<usize, CoreError> {
    loop {
        let length =
            u32::try_from(buffer.len()).map_err(|_| CoreError::Win32(ERROR_NOT_ENOUGH_MEMORY.0))?;
        let mut returned = 0;
        // SAFETY: buffer and returned are writable for the supplied lengths.
        let status = unsafe {
            NtQuerySystemInformation(5, buffer.as_mut_ptr().cast(), length, &mut returned)
        };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            let new_length = u64::from(returned).max(u64::from(length) * 2);
            let new_length = u32::try_from(new_length)
                .map_err(|_| CoreError::Win32(ERROR_NOT_ENOUGH_MEMORY.0))?;
            buffer.resize(new_length as usize, 0);
            continue;
        }
        if status < 0 {
            return Err(CoreError::NtStatus(status));
        }
        if returned == 0 || returned > length {
            return Err(invalid_data());
        }
        return Ok(returned as usize);
    }
}

// Call after parsing: NT image-name pointers refer into the original allocation.
pub(super) fn shrink_process_buffer(buffer: &mut Vec<u8>, returned: usize) {
    if buffer.capacity() > 512 * 1024 && returned < buffer.capacity() / 2 {
        let target = (returned + returned / 4).max(64 * 1024);
        buffer.truncate(target);
        buffer.shrink_to(target);
    }
}

pub(super) fn parse_processes(
    buffer: &[u8],
) -> Result<Vec<(ProcessSample, ProcessCounters)>, CoreError> {
    parse_processes_with_options(buffer, false)
}

pub(super) fn parse_processes_with_options(
    buffer: &[u8],
    collect_context_switches: bool,
) -> Result<Vec<(ProcessSample, ProcessCounters)>, CoreError> {
    let mut processes = Vec::new();
    let mut offset = 0usize;
    loop {
        let remaining = buffer.get(offset..).ok_or_else(invalid_data)?;
        let header = remaining
            .get(..size_of::<SystemProcessInformation>())
            .ok_or_else(invalid_data)?;
        // SAFETY: header covers the integer/pointer-only layout; alignment is not assumed.
        let info = unsafe {
            header
                .as_ptr()
                .cast::<SystemProcessInformation>()
                .read_unaligned()
        };
        let record_length = if info.next_entry_offset == 0 {
            remaining.len()
        } else {
            info.next_entry_offset as usize
        };
        let record = remaining.get(..record_length).ok_or_else(invalid_data)?;
        let thread_bytes = (info.number_of_threads as usize)
            .checked_mul(size_of::<SystemThreadInformation>())
            .ok_or_else(invalid_data)?;
        let threads_end = size_of::<SystemProcessInformation>()
            .checked_add(thread_bytes)
            .ok_or_else(invalid_data)?;
        let threads = record
            .get(size_of::<SystemProcessInformation>()..threads_end)
            .ok_or_else(invalid_data)?;
        let mut is_suspended = info.number_of_threads != 0;
        let mut context_switches = 0u64;
        for bytes in threads
            .as_chunks::<{ size_of::<SystemThreadInformation>() }>()
            .0
        {
            // SAFETY: each chunk covers the integer-only thread layout.
            let thread = unsafe {
                bytes
                    .as_ptr()
                    .cast::<SystemThreadInformation>()
                    .read_unaligned()
            };
            if is_suspended && !(thread.thread_state == 5 && matches!(thread.wait_reason, 5 | 12)) {
                is_suspended = false;
                if !collect_context_switches {
                    break;
                }
            }
            if collect_context_switches {
                context_switches =
                    context_switches.saturating_add(u64::from(thread.context_switches));
            }
        }
        let pid = u32::try_from(info.unique_process_id).map_err(|_| invalid_data())?;
        let ppid =
            u32::try_from(info.inherited_from_unique_process_id).map_err(|_| invalid_data())?;
        let name = if info.image_name.length == 0 {
            match pid {
                0 => "System Idle Process".to_owned(),
                4 => "System".to_owned(),
                _ => format!("PID {pid}"),
            }
        } else {
            decode_name(record, &info.image_name, threads_end)?
        };
        let group = if pid == 0 || pid == 4 {
            ProcessGroup::System
        } else if info.session_id == 0 {
            ProcessGroup::Background
        } else {
            ProcessGroup::App
        };
        processes.push((
            ProcessSample {
                pid,
                ppid,
                name,
                group,
                cpu_percent: 0.0,
                private_working_set: info.working_set_private_size,
                working_set_size: info.working_set_size as u64,
                disk_bytes_per_sec: 0,
                net_bps: 0,
                threads: info.number_of_threads,
                handles: info.handle_count,
                priority_base: info.base_priority,
                is_suspended,
                session_id: info.session_id,
                commit_bytes: info.pagefile_usage as u64,
                kernel_percent: 0.0,
                user_percent: 0.0,
                read_total_bytes: info.read_transfer_count.max(0) as u64,
                write_total_bytes: info.write_transfer_count.max(0) as u64,
                create_time: info.create_time,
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
                category: if pid == 0 || pid == 4 {
                    ProcessCategory::Windows
                } else {
                    ProcessCategory::Background
                },
                gpu_percent: 0.0,
                context_switches,
                hard_faults: info.hard_fault_count,
                paged_pool_bytes: info.quota_paged_pool_usage as u64,
                non_paged_pool_bytes: info.quota_non_paged_pool_usage as u64,
                gpu_dedicated_bytes: 0,
                gpu_shared_bytes: 0,
                command_line: Default::default(),
                file_version: Default::default(),
            },
            ProcessCounters {
                create_time: info.create_time,
                kernel_time: info.kernel_time.max(0) as u64,
                user_time: info.user_time.max(0) as u64,
                read_bytes: info.read_transfer_count.max(0) as u64,
                write_bytes: info.write_transfer_count.max(0) as u64,
            },
        ));
        if info.next_entry_offset == 0 {
            return Ok(processes);
        }
        offset = offset.checked_add(record_length).ok_or_else(invalid_data)?;
    }
}

fn decode_name(
    record: &[u8],
    name: &UnicodeString,
    threads_end: usize,
) -> Result<String, CoreError> {
    if !name.length.is_multiple_of(2) || name.length > name.maximum_length {
        return Err(invalid_data());
    }
    let start = (name.buffer as usize)
        .checked_sub(record.as_ptr() as usize)
        .filter(|start| *start >= threads_end)
        .ok_or_else(invalid_data)?;
    let end = start
        .checked_add(name.length as usize)
        .ok_or_else(invalid_data)?;
    let bytes = record.get(start..end).ok_or_else(invalid_data)?;
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
    Ok(char::decode_utf16(units)
        .map(|ch| ch.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect())
}

fn thread_state_from_raw(raw: u32) -> ThreadState {
    match raw {
        0 => ThreadState::Initialized,
        1 => ThreadState::Ready,
        2 => ThreadState::Running,
        3 => ThreadState::Standby,
        4 => ThreadState::Terminated,
        5 => ThreadState::Waiting,
        6 => ThreadState::Transition,
        _ => ThreadState::Unknown,
    }
}

fn wait_reason_name(raw: u32) -> &'static str {
    match raw {
        0 => "Executive",
        1 => "FreePage",
        2 => "PageIn",
        3 => "PoolAllocation",
        4 => "DelayExecution",
        5 => "Suspended",
        6 => "UserRequest",
        7 => "WrExecutive",
        8 => "WrFreePage",
        9 => "WrPageIn",
        10 => "WrPoolAllocation",
        11 => "WrDelayExecution",
        12 => "WrSuspended",
        13 => "WrUserRequest",
        15 => "WrQueue",
        16 => "WrLpcReceive",
        17 => "WrLpcReply",
        18 => "WrVirtualMemory",
        19 => "WrPageOut",
        20 => "WrRendezvous",
        31 => "WrFastMutex",
        34 => "WrPushLock",
        _ => "Other",
    }
}

pub(super) fn query_process_threads_for_instance(
    target_pid: u32,
    expected_create_time: Option<i64>,
) -> Result<Vec<ThreadInfo>, CoreError> {
    let mut buffer = vec![0u8; 64 * 1024];
    let len = query_processes(&mut buffer)?;
    let slice = buffer.get(..len).ok_or_else(invalid_data)?;
    let mut offset = 0usize;
    loop {
        let remaining = slice.get(offset..).ok_or_else(invalid_data)?;
        let header = remaining
            .get(..size_of::<SystemProcessInformation>())
            .ok_or_else(invalid_data)?;
        // SAFETY: header covers the integer/pointer-only layout; alignment is not assumed.
        let info = unsafe {
            header
                .as_ptr()
                .cast::<SystemProcessInformation>()
                .read_unaligned()
        };
        let record_length = if info.next_entry_offset == 0 {
            remaining.len()
        } else {
            info.next_entry_offset as usize
        };
        let record = remaining.get(..record_length).ok_or_else(invalid_data)?;
        let pid = u32::try_from(info.unique_process_id).map_err(|_| invalid_data())?;
        if pid == target_pid {
            if let Some(expected) = expected_create_time
                && info.create_time != expected
            {
                return Err(CoreError::NotFound);
            }
            let thread_bytes = (info.number_of_threads as usize)
                .checked_mul(size_of::<SystemThreadInformation>())
                .ok_or_else(invalid_data)?;
            let threads_end = size_of::<SystemProcessInformation>()
                .checked_add(thread_bytes)
                .ok_or_else(invalid_data)?;
            let threads = record
                .get(size_of::<SystemProcessInformation>()..threads_end)
                .ok_or_else(invalid_data)?;
            let mut result = Vec::with_capacity(info.number_of_threads as usize);
            for bytes in threads
                .as_chunks::<{ size_of::<SystemThreadInformation>() }>()
                .0
            {
                // SAFETY: each chunk covers SystemThreadInformation.
                let th = unsafe {
                    bytes
                        .as_ptr()
                        .cast::<SystemThreadInformation>()
                        .read_unaligned()
                };
                result.push(ThreadInfo {
                    tid: th.thread_id as u32,
                    state: thread_state_from_raw(th.thread_state),
                    wait_reason: if th.thread_state == 5 {
                        wait_reason_name(th.wait_reason)
                    } else {
                        "—"
                    },
                    priority: th.priority,
                    base_priority: th.base_priority,
                    kernel_time_100ns: th.kernel_time.max(0) as u64,
                    user_time_100ns: th.user_time.max(0) as u64,
                    start_address: th.start_address,
                    context_switches: th.context_switches,
                });
            }
            return Ok(result);
        }
        if info.next_entry_offset == 0 {
            return Err(CoreError::NotFound);
        }
        offset = offset.checked_add(record_length).ok_or_else(invalid_data)?;
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SystemHandleInformationExHeader {
    number_of_handles: usize,
    reserved: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SystemHandleTableEntryInfoEx {
    object: usize,
    unique_process_id: usize,
    handle_value: usize,
    granted_access: u32,
    creator_back_trace_index: u16,
    object_type_index: u16,
    handle_attributes: u32,
    reserved: u32,
}

pub(super) fn query_process_handles(target_pid: u32) -> Result<Vec<ProcessHandleItem>, CoreError> {
    let mut buffer = vec![0u8; 512 * 1024];
    loop {
        let length =
            u32::try_from(buffer.len()).map_err(|_| CoreError::Win32(ERROR_NOT_ENOUGH_MEMORY.0))?;
        let mut returned = 0;
        // SAFETY: querying SystemExtendedHandleInformation (64) into writable buffer.
        let status = unsafe {
            NtQuerySystemInformation(64, buffer.as_mut_ptr().cast(), length, &mut returned)
        };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            let new_length = u64::from(returned).max(u64::from(length) * 2);
            let new_length = u32::try_from(new_length)
                .map_err(|_| CoreError::Win32(ERROR_NOT_ENOUGH_MEMORY.0))?;
            buffer.resize(new_length as usize, 0);
            continue;
        }
        if status < 0 {
            return Err(CoreError::NtStatus(status));
        }
        let used = (returned as usize).min(buffer.len());
        let slice = buffer.get(..used).ok_or_else(invalid_data)?;
        let hdr_bytes = slice
            .get(..size_of::<SystemHandleInformationExHeader>())
            .ok_or_else(invalid_data)?;
        // SAFETY: hdr_bytes covers SystemHandleInformationExHeader.
        let hdr = unsafe {
            hdr_bytes
                .as_ptr()
                .cast::<SystemHandleInformationExHeader>()
                .read_unaligned()
        };
        let entries_bytes = slice
            .get(size_of::<SystemHandleInformationExHeader>()..)
            .ok_or_else(invalid_data)?;
        let source_proc = if target_pid > 4 {
            // SAFETY: PROCESS_DUP_HANDLE is requested only to duplicate handles for file-path inspection.
            unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, target_pid) }
                .ok()
                // SAFETY: OpenProcess returned a newly owned process handle.
                .map(|h| unsafe { OwnedHandle::from_raw_handle(h.0) })
        } else {
            None
        };
        let mut items = Vec::new();
        let mut probe_budget = FileProbeBudget::default();
        let probe_start = Instant::now();
        for chunk in entries_bytes
            .as_chunks::<{ size_of::<SystemHandleTableEntryInfoEx>() }>()
            .0
            .iter()
            .take(hdr.number_of_handles)
        {
            // SAFETY: chunk covers SystemHandleTableEntryInfoEx.
            let entry = unsafe {
                chunk
                    .as_ptr()
                    .cast::<SystemHandleTableEntryInfoEx>()
                    .read_unaligned()
            };
            if entry.unique_process_id == target_pid as usize {
                let mut kind = "Handle".to_owned();
                let mut target = format!(
                    "0x{:X} · Type #{} (0x{:06X})",
                    entry.handle_value, entry.object_type_index, entry.granted_access
                );
                if probe_budget.can_probe(probe_start.elapsed())
                    && let Some(proc_guard) = &source_proc
                {
                    let res = resolve_disk_file_handle_path(
                        HANDLE(proc_guard.as_raw_handle()),
                        entry.handle_value,
                    );
                    probe_budget.record(&res);
                    if let FileProbeResult::Resolved(path) = res {
                        kind = "File".to_owned();
                        target = path;
                    }
                }
                items.push(ProcessHandleItem {
                    kind,
                    target,
                    handle_value: entry.handle_value,
                });
                if items.len() >= 128 {
                    break;
                }
            }
        }
        items.sort_unstable_by(|a, b| {
            let a_is_file = a.kind == "File";
            let b_is_file = b.kind == "File";
            b_is_file
                .cmp(&a_is_file)
                .then_with(|| a.target.cmp(&b.target))
        });
        return Ok(items);
    }
}

const MAX_FILE_PROBES: usize = 32;
const MAX_FILE_PROBE_TIMEOUTS: usize = 2;
const MAX_FILE_PROBE_BUDGET: Duration = Duration::from_millis(120);

pub(crate) enum FileProbeResult {
    Resolved(String),
    NotDisk,
    Failed,
    TimedOut,
}

#[derive(Default)]
pub(crate) struct FileProbeBudget {
    pub(crate) probes: usize,
    pub(crate) timeouts: usize,
}

impl FileProbeBudget {
    pub(crate) fn can_probe(&self, elapsed: Duration) -> bool {
        self.probes < MAX_FILE_PROBES
            && self.timeouts < MAX_FILE_PROBE_TIMEOUTS
            && elapsed < MAX_FILE_PROBE_BUDGET
    }

    pub(crate) fn record(&mut self, result: &FileProbeResult) {
        match result {
            FileProbeResult::Resolved(_) | FileProbeResult::Failed => {
                self.probes += 1;
            }
            FileProbeResult::TimedOut => {
                self.probes += 1;
                self.timeouts += 1;
            }
            FileProbeResult::NotDisk => {}
        }
    }
}

const MAX_FILE_PROBE_WORKERS: usize = 4;
static FILE_PROBE_WORKERS: AtomicUsize = AtomicUsize::new(0);

struct FileProbePermit<'a>(&'a AtomicUsize);

impl<'a> FileProbePermit<'a> {
    fn acquire(active: &'a AtomicUsize) -> Option<Self> {
        let mut count = active.load(Ordering::Acquire);
        while count < MAX_FILE_PROBE_WORKERS {
            match active.compare_exchange_weak(
                count,
                count + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self(active)),
                Err(current) => count = current,
            }
        }
        None
    }
}

impl Drop for FileProbePermit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

fn resolve_disk_file_handle_path(source_proc: HANDLE, remote_handle: usize) -> FileProbeResult {
    if remote_handle == 0 {
        return FileProbeResult::NotDisk;
    }
    let Some(permit) = FileProbePermit::acquire(&FILE_PROBE_WORKERS) else {
        return FileProbeResult::TimedOut;
    };
    let mut dup = HANDLE::default();
    // SAFETY: GetCurrentProcess returns a pseudo-handle; dup receives a newly duplicated handle.
    let current_proc = unsafe { GetCurrentProcess() };
    // SAFETY: source_proc has PROCESS_DUP_HANDLE; dup is writable and wrapped in OwnedHandle below.
    if unsafe {
        DuplicateHandle(
            source_proc,
            HANDLE(remote_handle as *mut c_void),
            current_proc,
            &mut dup,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )
    }
    .is_err()
        || dup.is_invalid()
    {
        return FileProbeResult::NotDisk;
    }
    // SAFETY: dup is a newly duplicated handle owned by this function.
    let owned_dup = unsafe { OwnedHandle::from_raw_handle(dup.0) };
    // SAFETY: GetFileType inspects the duplicated handle; non-disk types (including FILE_TYPE_PIPE) are skipped to avoid blocking.
    if unsafe { GetFileType(HANDLE(owned_dup.as_raw_handle())) } != FILE_TYPE_DISK {
        return FileProbeResult::NotDisk;
    }
    let (tx, rx) = mpsc::channel();
    let spawned = thread::Builder::new()
        .name("velt-file-path".into())
        .spawn(Box::new(move || {
            let _permit = permit;
            let mut buf = [0u16; 1024];
            // SAFETY: owned_dup stays alive inside this worker thread for the duration of GetFinalPathNameByHandleW.
            let len = unsafe {
                GetFinalPathNameByHandleW(
                    HANDLE(owned_dup.as_raw_handle()),
                    &mut buf,
                    FILE_NAME_NORMALIZED,
                )
            } as usize;
            let path = if len > 0 && len < buf.len() {
                let raw = crate::decode_utf16_nul(&buf[..len]);
                Some(strip_win32_device_prefix(&raw).to_owned())
            } else {
                None
            };
            drop(owned_dup);
            let _ = tx.send(path);
        }) as Box<dyn FnOnce() + Send>);
    if spawned.is_err() {
        return FileProbeResult::Failed;
    }
    match rx.recv_timeout(Duration::from_millis(35)) {
        Ok(Some(path)) => FileProbeResult::Resolved(path),
        Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => FileProbeResult::Failed,
        Err(mpsc::RecvTimeoutError::Timeout) => FileProbeResult::TimedOut,
    }
}

pub(crate) fn strip_win32_device_prefix(path: &str) -> &str {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return unc;
    }
    path.strip_prefix(r"\\?\").unwrap_or(path)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct CorePerfCounters {
    pub idle_time: i64,
    pub kernel_time: i64,
    pub user_time: i64,
    dpc_time: i64,
    interrupt_time: i64,
    interrupt_count: u32,
}

pub(super) fn query_core_counters(logical_cpus: u32) -> Vec<CorePerfCounters> {
    use windows::Win32::System::Threading::{
        GetActiveProcessorCount, GetActiveProcessorGroupCount,
    };
    let mut counters = Vec::with_capacity(logical_cpus as usize);
    // SAFETY: processor group queries have no pointer arguments.
    let groups = unsafe { GetActiveProcessorGroupCount() };
    for group in 0..groups {
        // SAFETY: group is an active processor group index.
        let count = unsafe { GetActiveProcessorCount(group) } as usize;
        let start = counters.len();
        counters.resize(start + count, CorePerfCounters::default());
        let len = (count * size_of::<CorePerfCounters>()) as u32;
        let mut returned = 0;
        // SAFETY: group is a USHORT input; the output slice holds count initialized counter records.
        let status = unsafe {
            NtQuerySystemInformationEx(
                8,
                (&group as *const u16).cast(),
                size_of::<u16>() as u32,
                counters[start..].as_mut_ptr().cast(),
                len,
                &mut returned,
            )
        };
        if status < 0 || returned != len {
            return Vec::new();
        }
    }
    counters
}

pub(super) fn compute_total_cpu(
    prev: &[CorePerfCounters],
    curr: &[CorePerfCounters],
) -> Option<f32> {
    if prev.len() != curr.len() || curr.is_empty() {
        return None;
    }
    let mut delta = (0_u64, 0_u64, 0_u64);
    for (p, c) in prev.iter().zip(curr) {
        if c.idle_time < p.idle_time || c.kernel_time < p.kernel_time || c.user_time < p.user_time {
            return None;
        }
        delta.0 = delta
            .0
            .saturating_add(c.idle_time.saturating_sub(p.idle_time).max(0) as u64);
        delta.1 = delta
            .1
            .saturating_add(c.kernel_time.saturating_sub(p.kernel_time).max(0) as u64);
        delta.2 = delta
            .2
            .saturating_add(c.user_time.saturating_sub(p.user_time).max(0) as u64);
    }
    let elapsed = delta.1.saturating_add(delta.2);
    (elapsed > 0 && delta.0 <= elapsed)
        .then(|| crate::cpu::cpu_percent_from_system_times((0, 0, 0), delta))
}

pub(super) fn compute_per_core_cpu(
    prev: &[CorePerfCounters],
    curr: &[CorePerfCounters],
) -> Vec<f32> {
    if prev.len() != curr.len() || curr.is_empty() {
        return vec![0.0; curr.len()];
    }
    prev.iter()
        .zip(curr.iter())
        .map(|(p, c)| {
            let idle = (c.idle_time.saturating_sub(p.idle_time)).max(0) as f64;
            let kernel = (c.kernel_time.saturating_sub(p.kernel_time)).max(0) as f64;
            let user = (c.user_time.saturating_sub(p.user_time)).max(0) as f64;
            let total = kernel + user;
            if total <= 0.0 {
                0.0
            } else {
                (((total - idle) / total) * 100.0).clamp(0.0, 100.0) as f32
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
