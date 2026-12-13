use windows::Win32::Foundation::{ERROR_NOT_FOUND, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindowVisible, SW_RESTORE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow, WS_EX_TOPMOST,
};
use windows::core::BOOL;

use crate::{CoreError, win32_error};

struct FindWindowCtx {
    target_pid: u32,
    unowned: Option<HWND>,
    fallback: Option<HWND>,
}

unsafe extern "system" fn enum_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam carries &mut FindWindowCtx from EnumWindows for the duration of this synchronous callback.
    let ctx = unsafe { &mut *(lparam.0 as *mut FindWindowCtx) };
    let mut pid = 0u32;
    // SAFETY: hwnd is provided by EnumWindows and pid is a valid stack u32.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid != ctx.target_pid {
        return BOOL(1);
    }
    // SAFETY: hwnd is a valid window handle from EnumWindows.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    // SAFETY: hwnd is a valid window handle from EnumWindows.
    let has_owner = unsafe { GetWindow(hwnd, GW_OWNER) }
        .map(|h| !h.is_invalid())
        .unwrap_or(false);
    if !has_owner && ctx.unowned.is_none() {
        ctx.unowned = Some(hwnd);
        return BOOL(0);
    }
    if ctx.fallback.is_none() {
        ctx.fallback = Some(hwnd);
    }
    BOOL(1)
}

pub fn find_main_window_for_pid(pid: u32) -> Option<isize> {
    if pid <= 4 {
        return None;
    }
    let mut ctx = FindWindowCtx {
        target_pid: pid,
        unowned: None,
        fallback: None,
    };
    // SAFETY: enum_window_cb is a valid WNDENUMPROC and ctx lives on the stack for the synchronous call.
    unsafe {
        let _ = EnumWindows(Some(enum_window_cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.unowned.or(ctx.fallback).map(|h| h.0 as isize)
}

pub fn is_window_topmost(pid: u32) -> bool {
    let Some(raw) = find_main_window_for_pid(pid) else {
        return false;
    };
    let hwnd = HWND(raw as *mut _);
    // SAFETY: GetWindowLongPtrW safely returns 0 if the HWND closed concurrently.
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    (ex & WS_EX_TOPMOST.0 as isize) != 0
}

pub fn toggle_window_topmost(pid: u32) -> Result<bool, CoreError> {
    let raw = find_main_window_for_pid(pid).ok_or(CoreError::NotFound)?;
    let hwnd = HWND(raw as *mut _);
    let currently_topmost =
        // SAFETY: GetWindowLongPtrW safely returns 0 if the HWND closed concurrently.
        (unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } & WS_EX_TOPMOST.0 as isize) != 0;
    let next_topmost = !currently_topmost;
    let insert_after = if next_topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    // SAFETY: hwnd is a top-level HWND; SetWindowPos returns Err if the window is no longer valid.
    unsafe {
        SetWindowPos(
            hwnd,
            Some(insert_after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    }
    .map_err(win32_error)?;
    Ok(next_topmost)
}

pub fn center_process_window(pid: u32) -> Result<(), CoreError> {
    let raw = find_main_window_for_pid(pid).ok_or(CoreError::NotFound)?;
    let hwnd = HWND(raw as *mut _);
    // SAFETY: hwnd is a top-level HWND; Win32 window/monitor queries validate the handle and return errors on failure.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let mut wr = RECT::default();
        GetWindowRect(hwnd, &mut wr).map_err(win32_error)?;
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return Err(CoreError::Win32(ERROR_NOT_FOUND.0));
        }
        let work = mi.rcWork;
        let win_w = (wr.right - wr.left).max(1);
        let win_h = (wr.bottom - wr.top).max(1);
        let nx = work.left + ((work.right - work.left) - win_w) / 2;
        let ny = work.top + ((work.bottom - work.top) - win_h) / 2;
        SetWindowPos(
            hwnd,
            None,
            nx,
            ny,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .map_err(win32_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_pid_has_no_controllable_window() {
        assert_eq!(find_main_window_for_pid(0), None);
        assert_eq!(find_main_window_for_pid(4), None);
        assert!(!is_window_topmost(4));
        assert!(matches!(toggle_window_topmost(4), Err(CoreError::NotFound)));
        assert!(matches!(center_process_window(4), Err(CoreError::NotFound)));
    }
}
