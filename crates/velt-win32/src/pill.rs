//! Win32 floating pill window management, monitor edge snapping, and taskbar docking.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateRoundRectRgn, DeleteObject, EndPaint, GetMonitorInfoW, HRGN,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromRect, MonitorFromWindow,
    PAINTSTRUCT, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GWL_EXSTYLE, GWLP_USERDATA, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetShellWindow, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, IDC_ARROW, IsIconic,
    IsWindowVisible, LWA_ALPHA, LoadCursorW, SIZE_MINIMIZED, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CANCELMODE,
    WM_CAPTURECHANGED, WM_CREATE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_SIZE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows_core::{PCWSTR, w};

use crate::{restore_from_tray, to_wide};

const SNAP_THRESHOLD_PX: i32 = 18;
const WM_MOUSELEAVE: u32 = 0x02A3;

pub trait PillHandler: 'static {
    fn on_pill_paint(&mut self, hwnd: HWND);
    fn on_pill_size(&mut self, _hwnd: HWND, _width: u32, _height: u32) {}
    fn on_pill_dpi_changed(&mut self, hwnd: HWND, dpi: u32);
    fn on_pill_double_click(&mut self);
    fn on_pill_moved(&mut self, x: i32, y: i32);
    fn on_pill_right_click(&mut self, hwnd: HWND);
    fn on_pill_hover(&mut self, _hwnd: HWND, _lx: f32, _ly: f32) {}
    fn on_pill_mouse_leave(&mut self, _hwnd: HWND) {}
    fn on_pill_quick_action(&mut self, _lx: f32, _ly: f32) -> bool {
        false
    }
    fn is_pill_locked(&self) -> bool;
    fn pill_snap_edge(&self) -> bool {
        true
    }
    fn on_pill_workarea_changed(&mut self, _hwnd: HWND) {}
}

struct PillState {
    handler: RefCell<Box<dyn PillHandler>>,
    dpi: Cell<u32>,
    dragging: Cell<bool>,
    moved_during_drag: Cell<bool>,
    tracking_leave: Cell<bool>,
    drag_start_cursor: Cell<POINT>,
    drag_start_win: Cell<POINT>,
    destroyed: Cell<bool>,
    deferred_repaint: Cell<bool>,
    pending_dpi: Cell<Option<u32>>,
    pending_size: Cell<Option<(u32, u32)>>,
}

impl PillState {
    fn try_with_handler<R>(&self, f: impl FnOnce(&mut dyn PillHandler) -> R) -> Option<R> {
        if self.destroyed.get() {
            return None;
        }
        let Ok(mut handler) = self.handler.try_borrow_mut() else {
            return None;
        };
        Some(f(handler.as_mut()))
    }

    fn flush_updates(&self, hwnd: HWND) {
        self.try_with_handler(|h| {
            if let Some(dpi) = self.pending_dpi.take() {
                h.on_pill_dpi_changed(hwnd, dpi);
            }
            if !self.destroyed.get()
                && let Some((w, hgt)) = self.pending_size.take()
            {
                h.on_pill_size(hwnd, w, hgt);
            }
        });
    }

    fn with_handler(&self, hwnd: HWND, f: impl FnOnce(&mut dyn PillHandler)) {
        self.try_with_handler(f);
        self.flush_updates(hwnd);
        if !self.destroyed.get()
            && self.handler.try_borrow_mut().is_ok()
            && self.deferred_repaint.replace(false)
        {
            super::invalidate(hwnd);
        }
    }
}

fn clamp_pos_to_nearest_monitor(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    // SAFETY: MonitorFromRect and GetMonitorInfoW read stack-allocated RECT/MONITORINFO with cbSize initialized.
    unsafe {
        let rc = RECT {
            left: x,
            top: y,
            right: x.saturating_add(w),
            bottom: y.saturating_add(h),
        };
        let mon = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return default_pill_pos(w, h);
        }
        let work = mi.rcWork;
        let max_x = (work.right - w).max(work.left);
        let max_y = (work.bottom - h).max(work.top);
        (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
    }
}

pub fn create_pill_window<P: PillHandler>(
    width: i32,
    height: i32,
    pos: Option<(i32, i32)>,
    opacity_pct: u8,
    handler: P,
) -> windows_core::Result<HWND> {
    // SAFETY: Registers the pill window class and creates a layered topmost tool window on the UI thread.
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name = to_wide("VeltFloatingPillClass");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(pill_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        crate::register_window_class(&wc)?;

        let (x, y) = match pos {
            Some((px, py)) => clamp_pos_to_nearest_monitor(px, py, width, height),
            None => default_pill_pos(width, height),
        };
        let state = Rc::new(PillState {
            handler: RefCell::new(Box::new(handler)),
            dpi: Cell::new(96),
            dragging: Cell::new(false),
            moved_during_drag: Cell::new(false),
            tracking_leave: Cell::new(false),
            drag_start_cursor: Cell::new(POINT::default()),
            drag_start_win: Cell::new(POINT::default()),
            destroyed: Cell::new(false),
            deferred_repaint: Cell::new(false),
            pending_dpi: Cell::new(None),
            pending_size: Cell::new(None),
        });
        let state_ptr = Rc::as_ptr(&state);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            PCWSTR(class_name.as_ptr()),
            w!("Velt Monitor"),
            WS_POPUP | WS_CLIPCHILDREN,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(hinstance.into()),
            Some(state_ptr as *const c_void),
        )?;

        set_pill_opacity(hwnd, opacity_pct);

        let dpi = GetDpiForWindow(hwnd);
        if !state.destroyed.get() {
            let st = &state;
            if dpi > 0 {
                st.dpi.set(dpi);
                st.with_handler(hwnd, |h| h.on_pill_dpi_changed(hwnd, dpi));
            }
            let mut client = RECT::default();
            if GetClientRect(hwnd, &mut client).is_ok() {
                let cw = (client.right - client.left).max(0) as u32;
                let ch = (client.bottom - client.top).max(0) as u32;
                if cw > 0 && ch > 0 {
                    st.with_handler(hwnd, |h| h.on_pill_size(hwnd, cw, ch));
                }
            }
        }

        if state.destroyed.get() {
            return Err(windows::Win32::Foundation::ERROR_INVALID_WINDOW_HANDLE.into());
        }
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let no_border: u32 = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &no_border as *const _ as *const c_void,
            size_of::<u32>() as u32,
        );
        apply_pill_region(hwnd, width, height, height / 2);

        Ok(hwnd)
    }
}

thread_local! {
    static PILL_REGION_CACHE: RefCell<Vec<(isize, i32, i32, i32)>> = const { RefCell::new(Vec::new()) };
}

pub fn apply_pill_region(hwnd: HWND, width: i32, height: i32, radius_px: i32) {
    // SAFETY: Queries actual window rect via GetWindowRect and transfers HRGN ownership to SetWindowRgn.
    unsafe {
        let mut rc = RECT::default();
        let (w, h) = if GetWindowRect(hwnd, &mut rc).is_ok()
            && (rc.right - rc.left) > 0
            && (rc.bottom - rc.top) > 0
        {
            (rc.right - rc.left, rc.bottom - rc.top)
        } else {
            (width, height)
        };
        if w <= 0 || h <= 0 {
            return;
        }
        let d = if radius_px <= 0 {
            0
        } else {
            (radius_px * 2).min(h.max(2))
        };
        let key = (hwnd.0 as isize, w, h, d);
        let unchanged = PILL_REGION_CACHE.with(|cache| cache.borrow().contains(&key));
        if unchanged {
            return;
        }
        let applied = if d == 0 {
            SetWindowRgn(hwnd, None, true) != 0
        } else {
            let rgn: HRGN = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
            if rgn.is_invalid() {
                false
            } else if SetWindowRgn(hwnd, Some(rgn), true) == 0 {
                let _ = DeleteObject(rgn.into());
                false
            } else {
                true
            }
        };
        if applied {
            PILL_REGION_CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                if let Some(slot) = cache.iter_mut().find(|entry| entry.0 == key.0) {
                    *slot = key;
                } else {
                    cache.push(key);
                }
            });
        }
    }
}

pub fn set_pill_opacity(hwnd: HWND, opacity_pct: u8) {
    let pct = opacity_pct.clamp(40, 100);
    let alpha = ((pct as u32 * 255) / 100) as u8;
    // SAFETY: hwnd is created with WS_EX_LAYERED; LWA_ALPHA updates window alpha cleanly.
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    }
}

pub fn set_pill_click_through(hwnd: HWND, click_through: bool) {
    // SAFETY: hwnd is a valid pill window handle; toggles WS_EX_TRANSPARENT on GWL_EXSTYLE.
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let transparent_bit = WS_EX_TRANSPARENT.0 as isize;
        let next_style = if click_through {
            ex_style | transparent_bit
        } else {
            ex_style & !transparent_bit
        };
        if next_style != ex_style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next_style);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

pub fn set_pill_visible(hwnd: HWND, visible: bool) {
    // SAFETY: hwnd is a valid pill window handle on the UI thread.
    unsafe {
        let currently_visible = IsWindowVisible(hwnd).as_bool();
        if visible && !currently_visible {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else if !visible && currently_visible {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

pub fn destroy_pill_window(hwnd: HWND) {
    PILL_REGION_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .retain(|entry| entry.0 != hwnd.0 as isize);
    });
    // SAFETY: hwnd is checked non-invalid and destroyed on its owning UI thread.
    unsafe {
        if !hwnd.is_invalid() {
            let _ = DestroyWindow(hwnd);
        }
    }
}

pub fn resize_pill_window(hwnd: HWND, width: i32, height: i32) {
    // SAFETY: hwnd is a valid pill window handle on the UI thread.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            width,
            height,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

pub fn sync_pill_exact_rect(hwnd: HWND, x: i32, y: i32, w: i32, h: i32, keep_topmost: bool) {
    // SAFETY: hwnd is a valid pill window handle; cur is a stack-allocated RECT.
    unsafe {
        let mut cur = RECT::default();
        let changed = GetWindowRect(hwnd, &mut cur).is_err()
            || cur.left != x
            || cur.top != y
            || (cur.right - cur.left) != w
            || (cur.bottom - cur.top) != h;
        if changed {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
        } else if keep_topmost {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

/// Restores a floating pill within its monitor's work area; never used for taskbar docking.
pub fn sync_floating_pill_position(
    hwnd: HWND,
    pill_w: i32,
    pill_h: i32,
    saved_pos: Option<(i32, i32)>,
) {
    let (x, y) = match saved_pos {
        Some((px, py)) => clamp_pos_to_nearest_monitor(px, py, pill_w, pill_h),
        None => default_pill_pos(pill_w, pill_h),
    };
    sync_pill_exact_rect(hwnd, x, y, pill_w, pill_h, false);
}

pub fn toggle_main_window_visibility(hwnd: HWND) {
    // SAFETY: hwnd is the main window handle on the UI thread.
    unsafe {
        if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
            super::hide_to_tray(hwnd);
        } else {
            restore_from_tray(hwnd);
        }
    }
}

pub fn is_foreground_fullscreen(main_hwnd: HWND, pill_hwnd: HWND) -> bool {
    // SAFETY: Queries foreground/shell window rects and monitor bounds with valid stack structs.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == main_hwnd || fg == pill_hwnd {
            return false;
        }
        let shell = GetShellWindow();
        if fg == shell {
            return false;
        }
        let mut fg_rect = RECT::default();
        if GetWindowRect(fg, &mut fg_rect).is_err() {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        let m = mi.rcMonitor;
        fg_rect.left <= m.left
            && fg_rect.top <= m.top
            && fg_rect.right >= m.right
            && fg_rect.bottom >= m.bottom
    }
}

fn default_pill_pos(width: i32, height: i32) -> (i32, i32) {
    // SAFETY: Queries cursor position and nearest monitor work area with valid stack structs.
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let work = mi.rcWork;
            return (work.right - width - 16, work.bottom - height - 16);
        }
        (32, 32)
    }
}

fn snap_to_monitor_edges(
    hwnd: HWND,
    mut x: i32,
    mut y: i32,
    w: i32,
    h: i32,
    snap_edge: bool,
) -> (i32, i32) {
    // SAFETY: hwnd is a valid window handle and mi.cbSize is initialized for GetMonitorInfoW.
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return (x, y);
        }
        let work = mi.rcWork;
        let max_x = (work.right - w).max(work.left);
        let max_y = (work.bottom - h).max(work.top);
        x = x.clamp(work.left, max_x);
        y = y.clamp(work.top, max_y);

        if snap_edge {
            if (x - work.left).abs() <= SNAP_THRESHOLD_PX {
                x = work.left + 8;
            } else if (max_x - x).abs() <= SNAP_THRESHOLD_PX {
                x = (max_x - 8).max(work.left);
            }
            if (y - work.top).abs() <= SNAP_THRESHOLD_PX {
                y = work.top + 8;
            } else if (max_y - y).abs() <= SNAP_THRESHOLD_PX {
                y = (max_y - 8).max(work.top);
            }
        }
        (x, y)
    }
}

unsafe extern "system" fn pill_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        // SAFETY: Win32 passes a valid CREATESTRUCTW pointer in lparam during WM_CREATE.
        let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let state_ptr = cs.lpCreateParams as *mut PillState;
        // SAFETY: The constructor owns an Rc; add the window's reference before publishing its pointer.
        unsafe {
            Rc::increment_strong_count(state_ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        }
        return LRESULT(0);
    }

    // SAFETY: GWLP_USERDATA holds the PillState pointer from WM_CREATE until WM_DESTROY.
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PillState;
    if state_ptr.is_null() {
        // SAFETY: state_ptr is null before WM_CREATE / after WM_DESTROY; forward to DefWindowProcW.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: GWLP_USERDATA owns an Rc; keep a callback reference across reentrant destruction.
    let state = unsafe {
        Rc::increment_strong_count(state_ptr);
        Rc::from_raw(state_ptr)
    };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            if wparam.0 != SIZE_MINIMIZED as usize {
                let w = (lparam.0 & 0xFFFF) as u32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                if w > 0 && h > 0 {
                    state.pending_size.set(Some((w, h)));
                    state.flush_updates(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: hwnd is a valid window handle in WM_PAINT; BeginPaint/EndPaint are paired.
            unsafe {
                BeginPaint(hwnd, &mut ps);
            }
            if state
                .try_with_handler(|handler| handler.on_pill_paint(hwnd))
                .is_none()
            {
                state.deferred_repaint.set(true);
            }
            // SAFETY: ps was initialized by BeginPaint for hwnd above.
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            state.with_handler(hwnd, |_| {});
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xffff) as u32;
            // SAFETY: Win32 passes a valid suggested RECT pointer in lparam for WM_DPICHANGED.
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            // SAFETY: hwnd is a valid window handle and suggested bounds are finite screen coordinates.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            // SAFETY: hwnd is a valid window handle on the UI thread.
            let actual_dpi = unsafe { GetDpiForWindow(hwnd) };
            let final_dpi = if actual_dpi > 0 { actual_dpi } else { dpi };
            state.dpi.set(final_dpi);
            state.pending_dpi.set(Some(final_dpi));
            state.flush_updates(hwnd);
            super::invalidate(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let scale = state.dpi.get().max(96) as f32 / 96.0;
            let lx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            if state
                .try_with_handler(|handler| handler.on_pill_quick_action(lx, ly))
                .unwrap_or(false)
            {
                return LRESULT(0);
            }
            let locked = state
                .handler
                .try_borrow()
                .is_ok_and(|handler| handler.is_pill_locked());
            if !locked {
                let mut cursor = POINT::default();
                let mut rect = RECT::default();
                // SAFETY: hwnd is valid and cursor/rect are stack-allocated Win32 structs.
                unsafe {
                    let _ = GetCursorPos(&mut cursor);
                    let _ = GetWindowRect(hwnd, &mut rect);
                    SetCapture(hwnd);
                }
                state.dragging.set(true);
                state.moved_during_drag.set(false);
                state.drag_start_cursor.set(cursor);
                state.drag_start_win.set(POINT {
                    x: rect.left,
                    y: rect.top,
                });
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_leave.get() {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: hwnd is valid and tme.cbSize matches TRACKMOUSEEVENT.
                unsafe {
                    if TrackMouseEvent(&mut tme).is_ok() {
                        state.tracking_leave.set(true);
                    }
                }
            }
            let scale = state.dpi.get().max(96) as f32 / 96.0;
            let lx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            state.with_handler(hwnd, |handler| handler.on_pill_hover(hwnd, lx, ly));

            if state.dragging.get() {
                let mut cursor = POINT::default();
                // SAFETY: hwnd is valid and cursor is a stack-allocated POINT.
                unsafe {
                    let _ = GetCursorPos(&mut cursor);
                    let start_cursor = state.drag_start_cursor.get();
                    let start_win = state.drag_start_win.get();
                    let dx = cursor.x - start_cursor.x;
                    let dy = cursor.y - start_cursor.y;
                    if dx.abs() > 2 || dy.abs() > 2 {
                        state.moved_during_drag.set(true);
                    }
                    let nx = start_win.x + dx;
                    let ny = start_win.y + dy;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        nx,
                        ny,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_leave.set(false);
            state.with_handler(hwnd, |handler| handler.on_pill_mouse_leave(hwnd));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if state.dragging.get() {
                state.dragging.set(false);
                // SAFETY: Releases mouse capture acquired in WM_LBUTTONDOWN.
                unsafe {
                    let _ = ReleaseCapture();
                }
                if state.moved_during_drag.get() {
                    let mut rect = RECT::default();
                    // SAFETY: hwnd is valid and rect is a stack-allocated RECT.
                    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
                        let w = rect.right - rect.left;
                        let h = rect.bottom - rect.top;
                        let snap_edge = state
                            .handler
                            .try_borrow()
                            .map_or(true, |handler| handler.pill_snap_edge());
                        let (sx, sy) =
                            snap_to_monitor_edges(hwnd, rect.left, rect.top, w, h, snap_edge);
                        // SAFETY: hwnd is a valid window handle on the UI thread.
                        unsafe {
                            let _ = SetWindowPos(
                                hwnd,
                                None,
                                sx,
                                sy,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                            );
                        }
                        state.with_handler(hwnd, |handler| handler.on_pill_moved(sx, sy));
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if state.dragging.get() {
                state.dragging.set(false);
                // SAFETY: Releases mouse capture if a drag was active before double-click.
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            state.with_handler(hwnd, |handler| handler.on_pill_double_click());
            LRESULT(0)
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            state.dragging.set(false);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            state.with_handler(hwnd, |handler| handler.on_pill_right_click(hwnd));
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            state.with_handler(hwnd, |handler| handler.on_pill_workarea_changed(hwnd));
            LRESULT(0)
        }
        WM_DESTROY => {
            state.destroyed.set(true);
            // SAFETY: Detach and release only the window's Rc; active callbacks and construction retain theirs.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(state_ptr));
            }
            LRESULT(0)
        }
        // SAFETY: Standard Win32 default window procedure for unhandled messages.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    struct DpiHandler(Rc<RefCell<Vec<(u32, u32)>>>);
    impl PillHandler for DpiHandler {
        fn on_pill_paint(&mut self, _: HWND) {}
        fn on_pill_dpi_changed(&mut self, _: HWND, dpi: u32) {
            self.0.borrow_mut().push((dpi, 0));
        }
        fn on_pill_size(&mut self, _: HWND, w: u32, h: u32) {
            self.0.borrow_mut().push((w, h));
        }
        fn on_pill_double_click(&mut self) {}
        fn on_pill_moved(&mut self, _: i32, _: i32) {}
        fn on_pill_right_click(&mut self, _: HWND) {}
        fn is_pill_locked(&self) -> bool {
            false
        }
    }

    #[test]
    fn nested_pill_dpi_and_size_updates_are_delivered_after_outer_borrow() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let hwnd = create_pill_window(160, 40, None, 100, DpiHandler(events.clone())).unwrap();
        // SAFETY: the test owns a live pill whose GWLP_USERDATA retains its PillState.
        let state = unsafe { &*(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PillState) };
        events.borrow_mut().clear();
        state.with_handler(hwnd, |_| {
            for dpi in [144, 192] {
                state.pending_dpi.set(Some(dpi));
                state.pending_size.set(Some((dpi * 2, dpi / 2)));
                state.flush_updates(hwnd);
            }
            assert!(events.borrow().is_empty());
        });
        assert_eq!(&*events.borrow(), &[(192, 0), (384, 96)]);
        assert!(state.pending_dpi.get().is_none());
        assert!(state.pending_size.get().is_none());
        events.borrow_mut().clear();
        let suggested = RECT {
            left: 100,
            top: 100,
            right: 300,
            bottom: 150,
        };
        state.with_handler(hwnd, |_| {
            // SAFETY: the test owns hwnd; suggested remains live throughout synchronous nested dispatch.
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    hwnd,
                    WM_DPICHANGED,
                    Some(WPARAM(144 | (144 << 16))),
                    Some(LPARAM(std::ptr::from_ref(&suggested) as isize)),
                );
            }
            assert!(events.borrow().is_empty());
        });
        // SAFETY: hwnd remains live until the test explicitly destroys it below.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        assert_eq!(&*events.borrow(), &[(dpi, 0), (200, 50)]);
        destroy_pill_window(hwnd);
    }

    struct DestroyingHandler {
        dropped: Rc<Cell<bool>>,
        destroy_during_creation: bool,
    }

    impl Drop for DestroyingHandler {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    impl PillHandler for DestroyingHandler {
        fn on_pill_paint(&mut self, _: HWND) {}
        fn on_pill_dpi_changed(&mut self, hwnd: HWND, _: u32) {
            if self.destroy_during_creation {
                destroy_pill_window(hwnd);
                assert!(!self.dropped.get());
            }
        }
        fn on_pill_double_click(&mut self) {}
        fn on_pill_moved(&mut self, _: i32, _: i32) {}
        fn on_pill_right_click(&mut self, hwnd: HWND) {
            // SAFETY: hwnd is this test's live pill; nested paint must not reborrow the handler.
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(hwnd, WM_PAINT, None, None);
            }
            destroy_pill_window(hwnd);
            assert!(!self.dropped.get());
        }
        fn is_pill_locked(&self) -> bool {
            false
        }
    }

    #[test]
    fn destruction_waits_for_constructor_and_outer_callback() {
        for during_creation in [true, false] {
            let dropped = Rc::new(Cell::new(false));
            let result = create_pill_window(
                160,
                40,
                None,
                100,
                DestroyingHandler {
                    dropped: dropped.clone(),
                    destroy_during_creation: during_creation,
                },
            );
            if during_creation {
                assert!(result.is_err());
            } else {
                let hwnd = result.expect("create test pill");
                assert!(!dropped.get());
                // SAFETY: This test owns hwnd; the callback synchronously destroys it.
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        hwnd,
                        WM_RBUTTONUP,
                        None,
                        None,
                    );
                }
            }
            assert!(dropped.get());
        }
    }
}
