//! Win32 borderless popup menu window and modal message loop.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, MonitorFromRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    IDC_ARROW, IDC_HAND, LoadCursorW, MSG, PostMessageW, PostQuitMessage, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_CANCELMODE, WM_CREATE, WM_DESTROY,
    WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
    WM_SETCURSOR, WM_SIZE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{PCWSTR, w};

use crate::to_wide;

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

struct ActiveMenu {
    owner: HWND,
    hwnd: HWND,
    tray_left_down: Option<Cell<bool>>,
    cancelled: Rc<Cell<bool>>,
}

thread_local! {
    static ACTIVE_MENUS: RefCell<Vec<ActiveMenu>> = const { RefCell::new(Vec::new()) };
}

/// The popup runs a nested message loop. A loose release from before the
/// menu opened is not a new click. Outside that loop retain the Shell's
/// legacy single-release and double-click behavior.
pub(crate) fn tray_left_activates(owner: HWND, event: u32) -> bool {
    ACTIVE_MENUS.with_borrow(|menus| {
        let down = menus
            .iter()
            .rev()
            .find(|menu| menu.owner == owner)
            .and_then(|menu| menu.tray_left_down.as_ref());
        match event {
            WM_LBUTTONDOWN => {
                if let Some(down) = down {
                    down.set(true);
                }
                false
            }
            WM_LBUTTONUP => down.is_none_or(Cell::take),
            _ => true,
        }
    })
}

pub(crate) fn cancel_owner_menus(owner: HWND) -> bool {
    ACTIVE_MENUS.with_borrow(|menus| {
        let mut found = false;
        for menu in menus.iter().filter(|menu| menu.owner == owner) {
            found = true;
            menu.cancelled.set(true);
            // SAFETY: Posted cancellation wakes the menu pump without reentering its handler.
            unsafe {
                let _ = PostMessageW(Some(menu.hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0));
            }
        }
        found
    })
}

pub trait PopupMenuHandler: 'static {
    fn on_menu_paint(&mut self, hwnd: HWND, hover: Option<(f32, f32)>, pressed: bool);
    fn on_menu_size(&mut self, hwnd: HWND, width: u32, height: u32);
    fn on_menu_dpi_changed(&mut self, hwnd: HWND, dpi: u32);
    fn hit_test_command(&self, lx: f32, ly: f32) -> Option<usize>;
}

struct MenuState {
    handler: RefCell<Box<dyn PopupMenuHandler>>,
    dpi: Cell<u32>,
    hover: Cell<Option<(f32, f32)>>,
    pressed: Cell<bool>,
    // Tray actions require a fresh press and release on the same command.
    tray_press: Option<Cell<Option<usize>>>,
    tracking_leave: Cell<bool>,
    selected: Cell<Option<usize>>,
    done: Cell<bool>,
    destroyed: Cell<bool>,
    deferred_repaint: Cell<bool>,
}

impl MenuState {
    fn with_handler<R>(
        &self,
        hwnd: HWND,
        f: impl FnOnce(&mut dyn PopupMenuHandler) -> R,
    ) -> Option<R> {
        if self.destroyed.get() {
            return None;
        }
        let mut handler = self.handler.try_borrow_mut().ok()?;
        let result = f(handler.as_mut());
        drop(handler);
        if !self.destroyed.get() && self.deferred_repaint.replace(false) {
            crate::invalidate(hwnd);
        }
        Some(result)
    }

    fn command_at(&self, lparam: LPARAM) -> Option<usize> {
        let dpi = self.dpi.get().max(96);
        self.hit_test(
            crate::physical_to_dip(lparam.0 as i16, dpi),
            crate::physical_to_dip((lparam.0 >> 16) as i16, dpi),
        )
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<usize> {
        self.handler.try_borrow().ok()?.hit_test_command(x, y)
    }
}

fn clamp_popup_rect(rect: RECT, work: RECT) -> RECT {
    let w = (rect.right - rect.left).clamp(1, (work.right - work.left - 8).max(1));
    let h = (rect.bottom - rect.top).clamp(1, (work.bottom - work.top - 8).max(1));
    let x = rect
        .left
        .clamp(work.left + 4, (work.right - w - 4).max(work.left + 4));
    let y = rect
        .top
        .clamp(work.top + 4, (work.bottom - h - 4).max(work.top + 4));
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn popup_rect(pt: POINT, w: f32, h: f32, dpi: u32, above: bool, work: Option<RECT>) -> RECT {
    let scale = dpi.max(96) as f32 / 96.0;
    let w = (w * scale).round() as i32;
    let h = (h * scale).round() as i32;
    let mut y = if above { pt.y - h - 6 } else { pt.y + 4 };
    if let Some(work) = work {
        if above && y < work.top + 4 {
            y = pt.y + 6;
        }
        if !above && y + h > work.bottom - 4 {
            y = pt.y - h - 4;
        }
    }
    let rect = RECT {
        left: pt.x,
        top: y,
        right: pt.x + w,
        bottom: y + h,
    };
    work.map_or(rect, |work| clamp_popup_rect(rect, work))
}

pub fn show_popup_menu<H: PopupMenuHandler>(
    owner: HWND,
    logical_w: f32,
    logical_h: f32,
    prefer_above: bool,
    handler: H,
) -> Option<usize> {
    show_menu(
        owner,
        logical_w,
        logical_h,
        MenuSource::Window { prefer_above },
        handler,
    )
}

/// The application HWND remains the logical owner for DPI and forced shutdown,
/// but is not a native owner: activating an owned popup also raises its owner.
pub fn show_tray_popup_menu<H: PopupMenuHandler>(
    owner: HWND,
    logical_w: f32,
    logical_h: f32,
    handler: H,
) -> Option<usize> {
    show_menu(owner, logical_w, logical_h, MenuSource::Tray, handler)
}

enum MenuSource {
    Window { prefer_above: bool },
    Tray,
}

fn show_menu<H: PopupMenuHandler>(
    owner: HWND,
    logical_w: f32,
    logical_h: f32,
    source: MenuSource,
    mut handler: H,
) -> Option<usize> {
    let (native_owner, prefer_above) = match source {
        MenuSource::Window { prefer_above } => (Some(owner), prefer_above),
        MenuSource::Tray => (None, true),
    };
    // SAFETY: Win32 popup window creation, cursor/monitor queries, and modal message pump run on the owner UI thread.
    unsafe {
        let hinstance = GetModuleHandleW(None).ok()?;
        let class_name = to_wide("VeltD2DPopupMenuClass");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(menu_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).ok()?,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        crate::register_window_class(&wc).ok()?;

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut dpi = GetDpiForWindow(owner).max(96);
        let mut dpi_y = dpi;
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        dpi = dpi.max(96);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = GetMonitorInfoW(mon, &mut mi).as_bool().then_some(mi.rcWork);
        let rect = popup_rect(pt, logical_w, logical_h, dpi, prefer_above, work);
        let (x, y, pw, ph) = (
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        );

        handler.on_menu_dpi_changed(owner, dpi);
        let state = Box::new(MenuState {
            handler: RefCell::new(Box::new(handler)),
            dpi: Cell::new(dpi),
            hover: Cell::new(None),
            pressed: Cell::new(false),
            tray_press: native_owner.is_none().then(Cell::default),
            tracking_leave: Cell::new(false),
            selected: Cell::new(None),
            done: Cell::new(false),
            destroyed: Cell::new(false),
            deferred_repaint: Cell::new(false),
        });
        let state_ptr = &*state as *const MenuState;

        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(class_name.as_ptr()),
            w!("Velt Menu"),
            WS_POPUP | WS_CLIPCHILDREN,
            x,
            y,
            pw,
            ph,
            native_owner,
            None,
            Some(hinstance.into()),
            Some(state_ptr as *const c_void),
        ) {
            Ok(h) => h,
            Err(_) => return None,
        };

        let cancelled = Rc::new(Cell::new(false));
        ACTIVE_MENUS.with_borrow_mut(|menus| {
            menus.push(ActiveMenu {
                owner,
                hwnd,
                tray_left_down: native_owner.is_none().then(Cell::default),
                cancelled: cancelled.clone(),
            })
        });

        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let margins = MARGINS {
            cxLeftWidth: 1,
            cxRightWidth: 1,
            cyTopHeight: 1,
            cyBottomHeight: 1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let actual_dpi = GetDpiForWindow(hwnd);
        if actual_dpi > 0 && actual_dpi != dpi {
            state.dpi.set(actual_dpi);
            state.with_handler(hwnd, |h| h.on_menu_dpi_changed(hwnd, actual_dpi));
            let rect = popup_rect(pt, logical_w, logical_h, actual_dpi, prefer_above, work);
            let _ = SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        let mut client = RECT::default();
        if GetClientRect(hwnd, &mut client).is_ok() {
            let cw = (client.right - client.left).max(0) as u32;
            let ch = (client.bottom - client.top).max(0) as u32;
            if cw > 0 && ch > 0 {
                state.with_handler(hwnd, |h| h.on_menu_size(hwnd, cw, ch));
            }
        }

        if state.destroyed.get() {
            ACTIVE_MENUS.with_borrow_mut(|menus| menus.retain(|menu| menu.hwnd != hwnd));
            return None;
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));

        let mut msg = MSG::default();
        loop {
            if cancelled.get() {
                break;
            }
            if state.destroyed.get() || state.done.get() {
                break;
            }
            let ret = GetMessageW(&mut msg, None, 0, 0).0;
            if ret <= 0 {
                if ret == 0 {
                    PostQuitMessage(msg.wParam.0 as i32);
                }
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if state.destroyed.get() || state.done.get() {
                break;
            }
        }

        let selected = if !cancelled.get() && !state.destroyed.get() {
            state.selected.get()
        } else {
            None
        };
        if !state.destroyed.get() {
            let _ = DestroyWindow(hwnd);
        }
        ACTIVE_MENUS.with_borrow_mut(|menus| menus.retain(|menu| menu.hwnd != hwnd));
        if cancelled.get() {
            crate::force_close_window(owner);
        }
        selected
    }
}

unsafe extern "system" fn menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        // SAFETY: Win32 passes a valid CREATESTRUCTW pointer in lparam during WM_CREATE.
        let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let state_ptr = cs.lpCreateParams as *mut MenuState;
        // SAFETY: show_popup_menu retains the Box until this window is destroyed and dispatch returns.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        }
        return LRESULT(0);
    }

    // SAFETY: GWLP_USERDATA holds the MenuState pointer from WM_CREATE until WM_DESTROY.
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut MenuState;
    if state_ptr.is_null() {
        // SAFETY: state_ptr is null before WM_CREATE / after WM_DESTROY; forward to DefWindowProcW.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: The modal caller owns the Box across dispatch; interior mutability guards reentrant callbacks.
    let state = unsafe { &*state_ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                state.with_handler(hwnd, |hnd| hnd.on_menu_size(hwnd, w, h));
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            if dpi > 0 {
                state.dpi.set(dpi);
                state.with_handler(hwnd, |h| h.on_menu_dpi_changed(hwnd, dpi));
            }
            if lparam.0 != 0 {
                // SAFETY: WM_DPICHANGED supplies a RECT valid for the duration of this callback.
                unsafe {
                    let mut rect = *(lparam.0 as *const RECT);
                    let mon = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(mon, &mut mi).as_bool() {
                        rect = clamp_popup_rect(rect, mi.rcWork);
                    }
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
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
                .with_handler(hwnd, |h| {
                    h.on_menu_paint(hwnd, state.hover.get(), state.pressed.get())
                })
                .is_none()
            {
                state.deferred_repaint.set(true);
            }
            // SAFETY: ps was initialized by BeginPaint for hwnd above.
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CANCELMODE => {
            state.done.set(true);
            state.selected.set(None);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                state.done.set(true);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE.0 as usize {
                state.done.set(true);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let over_cmd = state
                .hover
                .get()
                .and_then(|(x, y)| state.hit_test(x, y))
                .is_some();
            let id = if over_cmd { IDC_HAND } else { IDC_ARROW };
            // SAFETY: id is a standard system cursor resource ID.
            if let Ok(c) = unsafe { LoadCursorW(None, id) } {
                // SAFETY: c is a valid HCURSOR returned by LoadCursorW.
                unsafe {
                    SetCursor(Some(c));
                }
            }
            LRESULT(1)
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
            let px = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let prev_cmd = state.hover.get().and_then(|(x, y)| state.hit_test(x, y));
            state.hover.set(Some((px, py)));
            let next_cmd = state.hit_test(px, py);
            if prev_cmd != next_cmd {
                // SAFETY: hwnd is a live window handle.
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            state.tracking_leave.set(false);
            state.hover.set(None);
            state.pressed.set(false);
            // SAFETY: hwnd is a live window handle.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            state.pressed.set(true);
            if let Some(start) = &state.tray_press {
                start.set(state.command_at(lparam));
            }
            // SAFETY: hwnd is a live window handle.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let pressed = state.pressed.replace(false);
            let command = state.command_at(lparam);
            if let Some(cmd) = command
                && state
                    .tray_press
                    .as_ref()
                    .is_none_or(|start| pressed && start.take() == command)
            {
                state.selected.set(Some(cmd));
                state.done.set(true);
            } else {
                // SAFETY: hwnd is a live window handle.
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            state.destroyed.set(true);
            state.done.set(true);
            // SAFETY: Detach only; the modal caller retains ownership through all active callbacks.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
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

    #[test]
    fn popup_uses_destination_dpi_and_stays_inside_offset_work_area() {
        let work = RECT {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 880,
        };
        for dpi in [96, 120, 144, 192] {
            for above in [false, true] {
                let rect = popup_rect(
                    POINT { x: -10, y: 870 },
                    240.0,
                    300.0,
                    dpi,
                    above,
                    Some(work),
                );
                assert_eq!(rect.right - rect.left, 240 * dpi as i32 / 96);
                assert_eq!(rect.bottom - rect.top, 300 * dpi as i32 / 96);
                assert!(rect.left >= work.left && rect.top >= work.top);
                assert!(rect.right <= work.right && rect.bottom <= work.bottom);
            }
        }
        let rect = popup_rect(POINT { x: 0, y: 0 }, 4000.0, 4000.0, 192, false, Some(work));
        assert_eq!(rect.right - rect.left, 1912);
        assert_eq!(rect.bottom - rect.top, 1072);
    }

    #[test]
    fn dpi_message_resizes_popup_and_updates_handler_geometry() -> windows_core::Result<()> {
        struct GeometryHandler {
            dpi: Rc<Cell<u32>>,
            size: Rc<Cell<(u32, u32)>>,
        }
        impl PopupMenuHandler for GeometryHandler {
            fn on_menu_paint(&mut self, _: HWND, _: Option<(f32, f32)>, _: bool) {}
            fn on_menu_dpi_changed(&mut self, _: HWND, dpi: u32) {
                self.dpi.set(dpi);
            }
            fn on_menu_size(&mut self, _: HWND, w: u32, h: u32) {
                self.size.set((w, h));
            }
            fn hit_test_command(&self, _: f32, _: f32) -> Option<usize> {
                None
            }
        }
        let dpi = Rc::new(Cell::new(96));
        let size = Rc::new(Cell::new((0, 0)));
        let state = Box::new(MenuState {
            handler: RefCell::new(Box::new(GeometryHandler {
                dpi: dpi.clone(),
                size: size.clone(),
            })),
            dpi: Cell::new(96),
            hover: Cell::new(None),
            pressed: Cell::new(false),
            tray_press: None,
            tracking_leave: Cell::new(false),
            selected: Cell::new(None),
            done: Cell::new(false),
            destroyed: Cell::new(false),
            deferred_repaint: Cell::new(false),
        });
        // SAFETY: the hidden window and its state remain owned throughout synchronous dispatch and destruction.
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                GWLP_WNDPROC, GetWindowRect, SendMessageW,
            };
            let hwnd = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("Velt menu DPI test"),
                WS_POPUP,
                100,
                100,
                120,
                80,
                None,
                None,
                None,
                None,
            )?;
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, menu_wnd_proc as *const () as isize);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, std::ptr::from_ref(&*state) as isize);
            let suggested = RECT {
                left: 100,
                top: 100,
                right: 340,
                bottom: 260,
            };
            SendMessageW(
                hwnd,
                WM_DPICHANGED,
                Some(WPARAM(192 | (192 << 16))),
                Some(LPARAM(std::ptr::from_ref(&suggested) as isize)),
            );
            let mut actual = RECT::default();
            GetWindowRect(hwnd, &mut actual)?;
            assert_eq!(dpi.get(), 192);
            assert_eq!(size.get(), (240, 160));
            assert_eq!(
                (actual.right - actual.left, actual.bottom - actual.top),
                (240, 160)
            );
            DestroyWindow(hwnd)?;
        }
        assert!(state.destroyed.get());
        Ok(())
    }

    struct ReentrantHandler(Rc<Cell<bool>>);
    impl Drop for ReentrantHandler {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    impl PopupMenuHandler for ReentrantHandler {
        fn on_menu_paint(&mut self, _: HWND, _: Option<(f32, f32)>, _: bool) {}
        fn on_menu_dpi_changed(&mut self, _: HWND, _: u32) {}
        fn hit_test_command(&self, _: f32, _: f32) -> Option<usize> {
            None
        }
        fn on_menu_size(&mut self, hwnd: HWND, _: u32, _: u32) {
            // SAFETY: This test owns the popup; nested painting and destruction finish synchronously.
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(hwnd, WM_PAINT, None, None);
                DestroyWindow(hwnd).expect("destroy test popup");
            }
            assert!(!self.0.get());
        }
    }

    #[test]
    fn reentrant_paint_and_destruction_keep_modal_state_alive() {
        let dropped = Rc::new(Cell::new(false));
        assert_eq!(
            show_popup_menu(
                HWND::default(),
                160.0,
                80.0,
                false,
                ReentrantHandler(dropped.clone())
            ),
            None
        );
        assert!(dropped.get());
    }
}
