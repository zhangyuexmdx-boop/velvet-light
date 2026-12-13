//! Instance-checked WCT queries with explicit partial-observation counts.

use crate::{CoreError, ProcessKey, decode_utf16_nul, inspect_process_threads_for_instance};
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    GetProcessIdOfThread, OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION,
    THREAD_QUERY_LIMITED_INFORMATION,
};

#[derive(Debug, Clone)]
pub struct WaitChainNode {
    pub tid: u32,
    pub object_type: &'static str,
    pub object_status: &'static str,
    pub object_name: String,
    pub is_deadlock: bool,
}

/// Query coverage distinguishes a clean observation from an incomplete result.
#[derive(Debug, Clone)]
pub struct WaitChainReport {
    pub key: ProcessKey,
    pub queried_threads: usize,
    pub failed_threads: usize,
    pub skipped_threads: usize,
    pub is_deadlock: bool,
    pub nodes: Vec<WaitChainNode>,
    pub summary: String,
}

const WCT_SYNC_OPEN_FLAG: u32 = 0;
const WCT_OUT_OF_PROC_FLAG: u32 = 1;
const WCT_OUT_OF_PROC_COM_FLAG: u32 = 2;
const WCT_OUT_OF_PROC_CS_FLAG: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy)]
struct WaitChainLockObject {
    object_name: [u16; 128],
    timeout: i64,
    alertable: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WaitChainThreadObject {
    process_id: u32,
    thread_id: u32,
    wait_time: u32,
    context_switches: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union WaitChainObjectUnion {
    lock_object: WaitChainLockObject,
    thread_object: WaitChainThreadObject,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WaitChainNodeInfo {
    object_type: u32,
    object_status: u32,
    union_data: WaitChainObjectUnion,
}

impl Default for WaitChainNodeInfo {
    fn default() -> Self {
        // SAFETY: zero-initialized WaitChainNodeInfo is valid for output buffer.
        unsafe { std::mem::zeroed() }
    }
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenThreadWaitChainSession(flags: u32, callback: *const c_void) -> *mut c_void;
    fn CloseThreadWaitChainSession(wct_handle: *mut c_void);
    fn GetThreadWaitChain(
        wct_handle: *mut c_void,
        context: usize,
        flags: u32,
        thread_id: u32,
        node_count: *mut u32,
        node_info_array: *mut WaitChainNodeInfo,
        is_cycle: *mut i32,
    ) -> i32;
}

struct WctSession(*mut c_void);
impl Drop for WctSession {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: self.0 was opened by OpenThreadWaitChainSession.
            unsafe {
                CloseThreadWaitChainSession(self.0);
            }
        }
    }
}

fn object_type_label(ty: u32) -> &'static str {
    match ty {
        1 => "CriticalSection",
        2 => "SendMessage",
        3 => "Mutex",
        4 => "ALPC",
        5 => "COM",
        6 => "ThreadWait",
        7 => "ProcessWait",
        8 => "Thread",
        9 => "ComActivation",
        10 => "Unknown",
        11 => "SocketIO",
        12 => "SmbIO",
        _ => "Other",
    }
}

fn object_status_label(st: u32) -> &'static str {
    match st {
        1 => "NoAccess",
        2 => "Running",
        3 => "Blocked",
        4 => "PidOnly",
        5 => "PidOnlyRpcss",
        6 => "Owned",
        7 => "NotOwned",
        8 => "Abandoned",
        _ => "Unknown",
    }
}

pub fn analyze_wait_chain(pid: u32) -> Result<WaitChainReport, CoreError> {
    let process = open_query_handle(pid)?;
    let created = crate::process::process_create_time_from_handle(HANDLE(process.as_raw_handle()))?;
    analyze_process_wait_chain(ProcessKey::new(pid, created))
}

fn open_query_handle(pid: u32) -> Result<OwnedHandle, CoreError> {
    // SAFETY: query-only handle, owned until the complete WCT request finishes.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map_err(crate::win32_error)?;
    // SAFETY: OpenProcess returned a new owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

/// Rejects PID reuse and retains process/thread handles throughout the queries.
pub fn analyze_process_wait_chain(key: ProcessKey) -> Result<WaitChainReport, CoreError> {
    if key.pid == 0 || key.pid == 4 {
        return Err(CoreError::AccessDenied);
    }
    let process = open_query_handle(key.pid)?;
    if crate::process::process_create_time_from_handle(HANDLE(process.as_raw_handle()))? as u64
        != key.create_time
    {
        return Err(CoreError::NotFound);
    }
    let threads = inspect_process_threads_for_instance(key.pid, Some(key.create_time as i64))?;
    // SAFETY: synchronous WCT session without callback.
    let raw = unsafe { OpenThreadWaitChainSession(WCT_SYNC_OPEN_FLAG, std::ptr::null()) };
    if raw.is_null() {
        return Err(crate::win32_error(windows::core::Error::from_thread()));
    }
    let session = WctSession(raw);

    let flags = WCT_OUT_OF_PROC_FLAG | WCT_OUT_OF_PROC_COM_FLAG | WCT_OUT_OF_PROC_CS_FLAG;
    let mut is_deadlock = false;
    let mut nodes = Vec::new();
    let max_threads = threads.len().min(64);
    let mut queried_threads = 0;
    let mut failed_threads = 0;

    for th in threads.iter().take(max_threads) {
        // SAFETY: query-only access to the enumerated TID; ownership is checked before WCT.
        let handle = match unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, th.tid) } {
            Ok(handle) => handle,
            Err(_) => {
                failed_threads += 1;
                continue;
            }
        };
        // SAFETY: OpenThread returned a new owned handle; holding it prevents TID reuse.
        let thread = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        // SAFETY: thread is live and has query rights.
        if unsafe { GetProcessIdOfThread(HANDLE(thread.as_raw_handle())) } != key.pid {
            failed_threads += 1;
            continue;
        }
        let mut raw_nodes = [WaitChainNodeInfo::default(); 16];
        let mut count = raw_nodes.len() as u32;
        let mut cycle = 0i32;
        // SAFETY: raw_nodes matches the 280-byte Win32 WAITCHAIN_NODE_INFO ABI and count == 16.
        let ok = unsafe {
            GetThreadWaitChain(
                session.0,
                0,
                flags,
                th.tid,
                &mut count,
                raw_nodes.as_mut_ptr(),
                &mut cycle,
            )
        };
        if ok == 0 {
            failed_threads += 1;
            continue;
        }
        queried_threads += 1;
        let thread_cycle = cycle != 0;
        is_deadlock |= thread_cycle;

        let n = (count as usize).min(raw_nodes.len());
        if n > 1 || thread_cycle {
            for node in &raw_nodes[..n] {
                let (node_tid, object_name) = if node.object_type == 8 {
                    // SAFETY: thread_object union variant is active when object_type == 8 (WctThreadType).
                    let tid = unsafe { node.union_data.thread_object.thread_id };
                    (tid, String::new())
                } else {
                    // SAFETY: lock_object union variant is active for non-thread WCT nodes.
                    let name =
                        unsafe { decode_utf16_nul(&node.union_data.lock_object.object_name) };
                    (th.tid, name)
                };
                nodes.push(WaitChainNode {
                    tid: node_tid,
                    object_type: object_type_label(node.object_type),
                    object_status: object_status_label(node.object_status),
                    object_name,
                    is_deadlock: thread_cycle,
                });
                if nodes.len() >= 24 {
                    break;
                }
            }
        }
        if nodes.len() >= 24 {
            break;
        }
    }

    let skipped_threads = threads
        .len()
        .saturating_sub(queried_threads + failed_threads);
    let summary = wait_summary(
        is_deadlock,
        nodes.len(),
        queried_threads,
        failed_threads,
        skipped_threads,
    );

    Ok(WaitChainReport {
        key,
        queried_threads,
        failed_threads,
        skipped_threads,
        is_deadlock,
        nodes,
        summary,
    })
}

fn wait_summary(
    deadlock: bool,
    nodes: usize,
    queried: usize,
    failed: usize,
    skipped: usize,
) -> String {
    if deadlock {
        return format!(
            "检测到死锁环 · {nodes} 个等待节点 · {queried} 个线程已检查，{failed} 个失败，{skipped} 个未检查"
        );
    }
    if queried == 0 {
        return format!("无法判断是否存在死锁 · {failed} 个线程查询失败，{skipped} 个未检查");
    }
    if failed + skipped > 0 {
        return format!(
            "已检查的 {queried} 个线程中未发现死锁 · {failed} 个查询失败，{skipped} 个未检查"
        );
    }
    format!("已检查 {queried} 个线程，未发现死锁 · {nodes} 个等待节点")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_queries_never_claim_a_clean_process() {
        assert!(wait_summary(false, 0, 0, 3, 1).contains("无法判断"));
        assert!(wait_summary(false, 0, 2, 1, 3).contains("已检查的"));
        assert!(wait_summary(true, 4, 2, 1, 3).contains("死锁环"));
    }

    #[test]
    fn rejects_reused_pid_identity() -> Result<(), CoreError> {
        let report = analyze_wait_chain(std::process::id())?;
        let invalid = ProcessKey {
            create_time: report.key.create_time + 1,
            ..report.key
        };
        assert!(matches!(
            analyze_process_wait_chain(invalid),
            Err(CoreError::NotFound)
        ));
        Ok(())
    }

    #[test]
    fn waitchain_node_info_matches_windows_x64_abi_size() {
        assert_eq!(size_of::<WaitChainNodeInfo>(), 280);
    }

    #[test]
    fn analyzes_current_process_wait_chain_without_crash() -> Result<(), CoreError> {
        let report = analyze_wait_chain(std::process::id())?;
        assert_eq!(report.key.pid, std::process::id());
        assert!(!report.is_deadlock);
        assert!(!report.summary.is_empty());
        Ok(())
    }
}
