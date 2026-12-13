//! Win32 windowing shell for Velt: borderless rounded main window, Per-Monitor V2 DPI,
//! Chinese IME candidate positioning, floating pill window, popup menus, and tray lifecycle.

mod hotkey;
use hotkey::{
    HUNTER_HOTKEY_ID, MEMORY_CLEAN_HOTKEY_ID, TOGGLE_PILL_HOTKEY_ID, TOGGLE_WINDOW_HOTKEY_ID,
    key_modifiers,
};
pub use hotkey::{
    HUNTER_HOTKEY_ID as HOTKEY_ID_HUNTER, MEMORY_CLEAN_HOTKEY_ID as HOTKEY_ID_MEMORY_CLEAN,
    TOGGLE_PILL_HOTKEY_ID as HOTKEY_ID_TOGGLE_PILL,
    TOGGLE_WINDOW_HOTKEY_ID as HOTKEY_ID_TOGGLE_WINDOW, register_free_hotkey,
    release_registered_hotkey, set_global_hotkey, set_memory_clean_hotkey,
};
mod pill;
mod popup_menu;
pub use pill::{
    PillHandler, create_pill_window, destroy_pill_window, is_foreground_fullscreen,
    resize_pill_window, set_pill_click_through, set_pill_opacity, set_pill_visible,
    sync_floating_pill_position, sync_pill_exact_rect, toggle_main_window_visibility,
};
pub use popup_menu::{PopupMenuHandler, show_popup_menu, show_tray_popup_menu};
use velt_core::{Fixed, HotkeyConfig, to_wide_null as to_wide};

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT,
    RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CreateBitmap, CreateDIBSection, DEVMODEW,
    DIB_RGB_COLORS, DeleteObject, ENUM_CURRENT_SETTINGS, EndPaint, EnumDisplaySettingsW,
    GetMonitorInfoW, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MONITORINFOEXW, MonitorFromPoint, MonitorFromRect, MonitorFromWindow, PAINTSTRUCT,
    ScreenToClient,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
    OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow,
    MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::{
    CANDIDATEFORM, CFS_CANDIDATEPOS, CFS_POINT, COMPOSITIONFORM, ImmGetContext, ImmReleaseContext,
    ImmSetCandidateWindow, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
    FileOpenDialog, HDROP, IFileOpenDialog, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO,
    NIIF_NOSOUND, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, SIGDN_FILESYSPATH,
    Shell_NotifyIconW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT,
    ChangeWindowMessageFilterEx, CreateIconIndirect, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyWindow, DispatchMessageW, EnumWindows, FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO,
    FindWindowW, FlashWindowEx, GA_ROOT, GWLP_USERDATA, GetAncestor, GetClassNameW, GetClientRect,
    GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
    GetWindowThreadProcessId, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT,
    HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG, ICON_SMALL,
    ICONINFO, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEWE, IDI_APPLICATION, IMAGE_ICON,
    IsIconic, IsWindowVisible, IsZoomed, KillTimer, LR_DEFAULTCOLOR, LR_DEFAULTSIZE, LR_SHARED,
    LoadCursorW, LoadIconW, LoadImageW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG, MSGFLT_ALLOW,
    MessageBoxW, NCCALCSIZE_PARAMS, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SC_MAXIMIZE, SC_RESTORE, SIZE_MINIMIZED, SPI_SETHIGHCONTRAST, SW_HIDE,
    SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WINDOWPLACEMENT, WM_APP,
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_CONTEXTMENU, WM_CREATE, WM_DESTROY,
    WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_HOTKEY,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SETFOCUS, WM_SETICON, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE,
    WM_SYSCOLORCHANGE, WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_THEMECHANGED, WM_TIMER,
    WNDCLASSEXW, WS_CLIPCHILDREN, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
    WS_THICKFRAME, WindowFromPoint,
};
use windows_core::{PCWSTR, PWSTR, w};

pub const WM_APP_SNAPSHOT: u32 = WM_APP + 1;
const WM_APP_TRAY: u32 = WM_APP + 2;
pub const WM_APP_ICON_READY: u32 = WM_APP + 3;
const WM_APP_VISIBILITY: u32 = WM_APP + 4;
const FORCE_CLOSE_WPARAM: usize = 0x5055_4C53;
pub const WM_APP_ACTIVATE_INSTANCE: u32 = WM_APP + 5;
pub const WM_APP_DEFERRED_INIT: u32 = WM_APP + 6;
pub const WM_APP_CHECK_UPDATE: u32 = WM_APP + 7;
const ANIM_TIMER_ID: usize = 1;
const CARET_TIMER_ID: usize = 2;
const ICON_TIMER_ID: usize = 3;
const TRAY_RETRY_TIMER_ID: usize = 4;
const TRAY_RETRY_INTERVAL_MS: u32 = 500;
const TRAY_RETRY_MAX_ATTEMPTS: u8 = 120;
const TRAY_ICON_ID: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayIconStyle {
    AppIcon = 0,
    Sparkline = 1,
    Bar = 2,
    Number = 3,
}

impl TrayIconStyle {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Sparkline,
            2 => Self::Bar,
            3 => Self::Number,
            _ => Self::AppIcon,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuCmd {
    ToggleMainWindow,
    ToggleFloatingPill,
    CleanMemoryGentle,
    CleanMemoryDeep,
    FlushDns,
    ToggleAlwaysOnTop,
    RestartElevated,
    Exit,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TrayMenuState {
    pub pill_enabled: bool,
    pub always_on_top: bool,
    pub is_elevated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorKind {
    Arrow,
    Hand,
    IBeam,
    Cross,
    SizeWE,
}

pub struct WindowConfig {
    pub title: String,
    /// None is a DIP size, Some(0) is a legacy physical size, otherwise source DPI.
    pub source_dpi: Option<u32>,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: i32,
    pub height: i32,
    pub min_width: i32,
    pub min_height: i32,
    pub maximized: bool,
    pub start_minimized: bool,
    pub tray_icon: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "Velvet Light".to_string(),
            source_dpi: None,
            x: None,
            y: None,
            width: 1240,
            height: 780,
            min_width: 720,
            min_height: 480,
            maximized: false,
            start_minimized: false,
            tray_icon: true,
        }
    }
}

/// Win32 event callbacks implemented by the application shell on the UI thread.
pub trait WindowHandler: 'static {
    fn on_get_object(&mut self, _hwnd: HWND, _wparam: WPARAM, _lparam: LPARAM) -> Option<LRESULT> {
        None
    }
    fn on_create(&mut self, hwnd: HWND, dpi: u32);
    fn on_paint(&mut self, hwnd: HWND);
    fn on_resize(&mut self, hwnd: HWND, width: u32, height: u32);
    fn on_dpi_changed(&mut self, hwnd: HWND, dpi: u32);
    fn on_mouse_move(&mut self, hwnd: HWND, x: f32, y: f32);
    fn on_mouse_down(&mut self, hwnd: HWND, x: f32, y: f32);
    fn on_mouse_up(&mut self, hwnd: HWND, x: f32, y: f32);
    fn on_mouse_right_up(&mut self, hwnd: HWND, x: f32, y: f32);
    fn on_mouse_double_click(&mut self, hwnd: HWND, x: f32, y: f32);
    fn on_mouse_wheel(&mut self, hwnd: HWND, x: f32, y: f32, delta: f32);
    fn on_capture_lost(&mut self, _hwnd: HWND) {}
    fn on_focus_changed(&mut self, _hwnd: HWND, _focused: bool) {}
    fn on_system_theme_changed(&mut self, _hwnd: HWND) {}
    /// Returns true while shortcut recording owns keyboard input.
    fn on_shortcut_key(&mut self, _hwnd: HWND, _vk: u16, _modifiers: u8) -> bool {
        false
    }
    fn on_memory_clean_hotkey(&mut self, _hwnd: HWND, _hotkey: HotkeyConfig) {}
    fn on_global_hotkey(&mut self, _hwnd: HWND, _id: i32, _hotkey: HotkeyConfig) {}
    fn on_hotkey_overflow(&mut self, _hwnd: HWND) {}
    fn on_key_down(&mut self, hwnd: HWND, vk: u16, ctrl: bool);
    fn on_key_up(&mut self, _hwnd: HWND, _vk: u16, _ctrl: bool) {}
    fn on_char(&mut self, hwnd: HWND, ch: char);
    fn on_timer(&mut self, hwnd: HWND);
    fn on_caret_timer(&mut self, _hwnd: HWND) {}
    fn on_files_dropped(&mut self, hwnd: HWND, paths: Vec<String>);
    fn on_snapshot_ready(&mut self, hwnd: HWND);
    fn on_icon_ready(&mut self, hwnd: HWND) {
        let _ = hwnd;
    }
    fn on_deferred_init(&mut self, hwnd: HWND) {
        let _ = hwnd;
    }
    fn on_hidden_to_tray(&mut self);
    fn on_shown_from_tray(&mut self, _hwnd: HWND) {}
    fn on_update_check_requested(&mut self, _hwnd: HWND) {}
    fn on_window_destroying(&mut self) {}
    fn on_close_requested(&mut self, _hwnd: HWND) -> bool {
        true
    }
    fn is_drag_region(&self, x: f32, y: f32) -> bool;
    fn cursor_at(&self, _x: f32, _y: f32) -> CursorKind {
        CursorKind::Arrow
    }
    fn ime_position(&self) -> Option<(f32, f32)>;
    fn tray_menu_state(&self) -> TrayMenuState {
        TrayMenuState::default()
    }
    fn on_tray_menu_cmd(&mut self, _hwnd: HWND, _cmd: TrayMenuCmd) {}
    fn on_tray_right_click(&mut self, _hwnd: HWND) {}
    fn on_tray_recreated(&mut self, _hwnd: HWND) {}
}

static ANIM_PERIOD_ACTIVE: AtomicBool = AtomicBool::new(false);

fn monitor_frame_interval_ms(hwnd: HWND) -> u32 {
    // SAFETY: MonitorFromWindow, GetMonitorInfoW, and EnumDisplaySettingsW operate on
    // stack-allocated MONITORINFOEXW and DEVMODEW structs with size fields initialized.
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
            let mut dm = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            if EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm)
                .as_bool()
                && dm.dmDisplayFrequency >= 24
            {
                let hz = dm.dmDisplayFrequency.clamp(24, 240);
                return (1000 / hz).max(4);
            }
        }
    }
    16
}

pub fn set_animation_timer(hwnd: HWND, active: bool) {
    // SAFETY: SetTimer/KillTimer manage a refresh-aligned UI timer on the window handle only
    // while animating, paired with timeBeginPeriod(1)/timeEndPeriod(1) to avoid 15.6ms jitter.
    unsafe {
        if active {
            if !ANIM_PERIOD_ACTIVE.swap(true, Ordering::Relaxed) {
                let _ = timeBeginPeriod(1);
            }
            let interval_ms = monitor_frame_interval_ms(hwnd);
            let _ = SetTimer(Some(hwnd), ANIM_TIMER_ID, interval_ms, None);
        } else {
            let _ = KillTimer(Some(hwnd), ANIM_TIMER_ID);
            if ANIM_PERIOD_ACTIVE.swap(false, Ordering::Relaxed) {
                let _ = timeEndPeriod(1);
            }
        }
    }
}

pub fn set_caret_timer(hwnd: HWND, active: bool) {
    // SAFETY: SetTimer/KillTimer manage a 530ms caret blink timer only while a text input is focused.
    unsafe {
        if active {
            let _ = SetTimer(Some(hwnd), CARET_TIMER_ID, 530, None);
        } else {
            let _ = KillTimer(Some(hwnd), CARET_TIMER_ID);
        }
    }
}

fn dialog_failure(code: u32) -> Option<String> {
    match code {
        0 => None,
        0x3003 => Some("文件名或多选路径总长度超限，请减少选择数量".into()),
        value => Some(format!("文件对话框失败（0x{value:04X}），未执行操作")),
    }
}
fn report_dialog_failure() {
    // SAFETY: queried immediately after a failed common file dialog on this thread.
    let code = unsafe { windows::Win32::UI::Controls::Dialogs::CommDlgExtendedError().0 };
    if let Some(message) = dialog_failure(code) {
        show_message_box("Velvet Light", &message, true);
    }
}
fn decode_dialog_path(raw: &[u16]) -> Option<String> {
    let end = raw.iter().position(|unit| *unit == 0)?;
    String::from_utf16(&raw[..end])
        .ok()
        .filter(|path| !path.is_empty())
}
fn dropped_paths(
    count: u32,
    mut query: impl FnMut(u32, Option<&mut [u16]>) -> u32,
) -> Option<Vec<String>> {
    if count == 0 || count > 65536 {
        return None;
    }
    let mut paths = Vec::with_capacity(count as usize);
    let mut remaining = 4 * 1024 * 1024usize;
    for i in 0..count {
        let length = query(i, None) as usize;
        if !(1..=32767).contains(&length) {
            return None;
        }
        remaining = remaining.checked_sub(length + 1)?;
        let mut buf = vec![0xffffu16; length + 1];
        if query(i, Some(&mut buf)) as usize != length
            || buf[length] != 0
            || buf[..length].contains(&0)
        {
            return None;
        }
        paths.push(decode_dialog_path(&buf)?);
    }
    Some(paths)
}

pub fn pick_files_dialog(hwnd: HWND) -> Vec<String> {
    let mut buf = vec![0u16; 32768];
    let filter = to_wide("所有文件 (*.*)\0*.*\0");
    let title = to_wide("选择要检查占用的文件（可多选）");
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_ALLOWMULTISELECT
            | OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: ofn points to valid NUL-terminated strings and a writable 32K UTF-16 buffer.
    let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
    if !ok {
        report_dialog_failure();
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    for (idx, &ch) in buf.iter().enumerate() {
        if ch == 0 {
            if idx == start {
                break;
            }
            let Ok(path) = String::from_utf16(&buf[start..idx]) else {
                show_message_box("Velvet Light", "无法无损读取路径，未处理任何文件", true);
                return Vec::new();
            };
            parts.push(path);
            start = idx + 1;
        }
    }
    match parts.len() {
        0 => Vec::new(),
        1 => parts,
        _ => {
            let dir = &parts[0];
            parts[1..]
                .iter()
                .map(|name| format!("{}\\{}", dir.trim_end_matches(['\\', '/']), name))
                .collect()
        }
    }
}

pub fn pick_startup_file_dialog(hwnd: HWND) -> Option<String> {
    let mut buf = vec![0u16; 32768];
    let filter = to_wide(
        "可执行与脚本文件 (*.exe;*.lnk;*.bat;*.cmd;*.vbs;*.ps1)\0*.exe;*.lnk;*.bat;*.cmd;*.vbs;*.ps1\0所有文件 (*.*)\0*.*\0",
    );
    let title = to_wide("选择要添加到开机启动的程序或脚本");
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: ofn points to valid NUL-terminated strings and a writable 32K UTF-16 buffer.
    let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
    if !ok {
        report_dialog_failure();
        return None;
    }
    let Some(path) = decode_dialog_path(&buf) else {
        show_message_box("Velvet Light", "未能完整读取路径", true);
        return None;
    };
    (!path.is_empty()).then_some(path)
}

pub fn pick_save_csv_dialog(hwnd: HWND, default_name: &str) -> Option<String> {
    let mut buf = vec![0u16; 32768];
    for (dst, src) in buf.iter_mut().zip(default_name.encode_utf16()) {
        *dst = src;
    }
    let filter = to_wide("CSV 文件 (*.csv)\0*.csv\0所有文件 (*.*)\0*.*\0");
    let title = to_wide("导出当前页为 CSV");
    let def_ext = to_wide("csv");
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        Flags: OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: ofn points to valid NUL-terminated strings and a writable 32K UTF-16 buffer.
    let ok = unsafe { GetSaveFileNameW(&mut ofn).as_bool() };
    if !ok {
        report_dialog_failure();
        return None;
    }
    let Some(path) = decode_dialog_path(&buf) else {
        show_message_box("Velvet Light", "未能完整读取路径", true);
        return None;
    };
    (!path.is_empty()).then_some(path)
}

pub fn pick_save_json_dialog(hwnd: HWND, default_name: &str) -> Option<String> {
    let mut buf = vec![0u16; 32768];
    for (dst, src) in buf.iter_mut().zip(default_name.encode_utf16()) {
        *dst = src;
    }
    let filter = to_wide("JSON 配置文件 (*.json)\0*.json\0所有文件 (*.*)\0*.*\0");
    let title = to_wide("导出 Velt 配置文件");
    let def_ext = to_wide("json");
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        Flags: OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: ofn points to valid NUL-terminated strings and a writable 32K UTF-16 buffer.
    let ok = unsafe { GetSaveFileNameW(&mut ofn).as_bool() };
    if !ok {
        report_dialog_failure();
        return None;
    }
    let Some(path) = decode_dialog_path(&buf) else {
        show_message_box("Velvet Light", "未能完整读取路径", true);
        return None;
    };
    (!path.is_empty()).then_some(path)
}

pub fn pick_open_json_dialog(hwnd: HWND) -> Option<String> {
    let mut buf = vec![0u16; 32768];
    let filter = to_wide("JSON 配置文件 (*.json)\0*.json\0所有文件 (*.*)\0*.*\0");
    let title = to_wide("导入 Velt 配置文件");
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: ofn points to valid NUL-terminated strings and a writable 32K UTF-16 buffer.
    let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
    if !ok {
        report_dialog_failure();
        return None;
    }
    let Some(path) = decode_dialog_path(&buf) else {
        show_message_box("Velvet Light", "未能完整读取路径", true);
        return None;
    };
    (!path.is_empty()).then_some(path)
}

pub fn pick_folder_dialog(hwnd: HWND) -> Option<String> {
    // SAFETY: Standard STA COM FileOpenDialog with FOS_PICKFOLDERS; paired CoUninitialize on exit.
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let need_uninit = hr.is_ok();
        let result = (|| -> Option<String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_PATHMUSTEXIST)
                .ok()?;
            dialog.SetTitle(w!("选择要检查占用的文件夹")).ok()?;
            if dialog.Show(Some(hwnd)).is_err() {
                return None;
            }
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = pwstr.to_string().ok();
            CoTaskMemFree(Some(pwstr.0.cast()));
            path
        })();
        if need_uninit {
            CoUninitialize();
        }
        result
    }
}

/// Opens a URL with the registered shell handler.
pub fn open_url(url: &str) -> bool {
    if url.contains('\0') {
        return false;
    }
    let url = to_wide(url);
    // SAFETY: url is a live, terminated UTF-16 buffer; no parameter string is interpreted.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(url.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    result.0 as isize > 32
}

pub fn open_file_location(exe_path: &str) -> bool {
    if exe_path.is_empty() {
        return false;
    }
    let args = to_wide(&format!("/select,\"{exe_path}\""));
    // SAFETY: explorer.exe /select,"path" opens Explorer highlighting the target binary.
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            w!("explorer.exe"),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    res.0 as isize > 32
}

struct WindowState<H: WindowHandler> {
    handler: RefCell<H>,
    min_width: i32,
    min_height: i32,
    dpi: Cell<u32>,
    tray_added: Cell<bool>,
    tray_icon: bool,
    tray_retry_attempts: Cell<u8>,
    resources_released: Cell<bool>,
    pending_surrogate: Cell<Option<u16>>,
    icon_pending: Cell<bool>,
    size: Cell<(u32, u32, u32)>,
    deferred_size: Cell<Option<(u32, u32, u32)>>,
    deferred_tray_recreated: Cell<bool>,
    deferred_snapshot: Cell<bool>,
    deferred_icon_ready: Cell<bool>,
    deferred_anim_timer: Cell<bool>,
    deferred_caret_timer: Cell<bool>,
    deferred_repaint: Cell<bool>,
    deferred_activate: Cell<bool>,
    deferred_update_check: Cell<bool>,
    deferred_hidden: Cell<Option<bool>>,
    deferred_close: Cell<bool>,
    deferred_hotkey: RefCell<std::collections::VecDeque<(i32, HotkeyConfig)>>,
    hotkey_overflow: Cell<bool>,
    deferred_init: Cell<bool>,
}

impl<H: WindowHandler> WindowState<H> {
    fn new(handler: H, config: &WindowConfig) -> Self {
        Self {
            handler: RefCell::new(handler),
            deferred_hotkey: RefCell::default(),
            hotkey_overflow: Cell::new(false),
            deferred_init: Cell::new(false),
            deferred_size: Cell::new(None),
            min_width: config.min_width,
            min_height: config.min_height,
            dpi: Cell::new(96),
            tray_added: Cell::new(false),
            tray_icon: config.tray_icon,
            tray_retry_attempts: Cell::new(0),
            resources_released: Cell::new(true),
            deferred_tray_recreated: Cell::new(false),
            pending_surrogate: Cell::new(None),
            icon_pending: Cell::new(false),
            size: Cell::new((0, 0, 0)),
            deferred_snapshot: Cell::new(false),
            deferred_icon_ready: Cell::new(false),
            deferred_anim_timer: Cell::new(false),
            deferred_caret_timer: Cell::new(false),
            deferred_repaint: Cell::new(false),
            deferred_activate: Cell::new(false),
            deferred_update_check: Cell::new(false),
            deferred_hidden: Cell::new(None),
            deferred_close: Cell::new(false),
        }
    }

    fn queue_hotkey(&self, id: i32, hotkey: HotkeyConfig) {
        let mut events = self.deferred_hotkey.borrow_mut();
        if events.len() < 32 {
            events.push_back((id, hotkey));
        } else {
            self.hotkey_overflow.set(true);
        }
    }

    fn queue_icons(&self, hwnd: HWND, arm: impl FnOnce() -> bool) {
        if self.handler.try_borrow_mut().is_err() {
            self.deferred_icon_ready.set(true);
        } else if !self.icon_pending.get() {
            if arm() {
                self.icon_pending.set(true);
            } else {
                self.with_handler(hwnd, |h| h.on_icon_ready(hwnd));
            }
        }
    }
    fn try_with_handler<R>(&self, f: impl FnOnce(&mut H) -> R) -> Option<R> {
        let Ok(mut handler) = self.handler.try_borrow_mut() else {
            return None;
        };
        Some(f(&mut handler))
    }

    fn with_handler(&self, hwnd: HWND, f: impl FnOnce(&mut H)) {
        if let Ok(mut handler) = self.handler.try_borrow_mut() {
            f(&mut handler);
        }
        self.flush_deferred(hwnd);
    }

    fn flush_deferred(&self, hwnd: HWND) {
        if self.handler.try_borrow_mut().is_err() {
            return;
        }
        if self.deferred_close.replace(false) {
            self.deferred_hotkey.borrow_mut().clear();
            force_close_window(hwnd);
            return;
        }
        if let Some((width, height, dpi)) = self.deferred_size.take()
            && let Ok(mut handler) = self.handler.try_borrow_mut()
            && self.size.get() != (width, height, dpi)
        {
            if self.size.get().2 != dpi {
                handler.on_dpi_changed(hwnd, dpi);
            }
            self.size.set((width, height, dpi));
            handler.on_resize(hwnd, width, height);
        }
        if self.deferred_activate.replace(false) {
            restore_from_tray(hwnd);
            self.deferred_repaint.set(true);
        }
        if self.deferred_update_check.replace(false)
            && let Ok(mut handler) = self.handler.try_borrow_mut()
        {
            handler.on_update_check_requested(hwnd);
        }
        if let Some(hidden) = self.deferred_hidden.take() {
            if !hidden {
                if self.resources_released.replace(false)
                    && let Ok(mut handler) = self.handler.try_borrow_mut()
                {
                    handler.on_shown_from_tray(hwnd);
                }
            } else if !self.resources_released.get() {
                self.resources_released.set(true);
                if let Ok(mut handler) = self.handler.try_borrow_mut() {
                    handler.on_hidden_to_tray();
                }
            }
        }
        if self.deferred_tray_recreated.replace(false)
            && let Ok(mut handler) = self.handler.try_borrow_mut()
        {
            handler.on_tray_recreated(hwnd);
        }
        if self.deferred_init.replace(false)
            && let Ok(mut handler) = self.handler.try_borrow_mut()
        {
            handler.on_deferred_init(hwnd);
        }
        while !self.deferred_close.get() {
            // Drop the queue borrow before dispatching: a nested modal callback
            // may enqueue another toggle rather than overwrite the earlier one.
            let Some((id, hotkey)) = self.deferred_hotkey.borrow_mut().pop_front() else {
                break;
            };
            let mut handler = self.handler.borrow_mut();
            if id == MEMORY_CLEAN_HOTKEY_ID {
                handler.on_memory_clean_hotkey(hwnd, hotkey);
            } else {
                handler.on_global_hotkey(hwnd, id, hotkey);
            }
        }
        if self.deferred_close.get() {
            self.deferred_hotkey.borrow_mut().clear();
            self.deferred_close.set(false);
            force_close_window(hwnd);
            return;
        }
        if self.hotkey_overflow.replace(false) {
            self.handler.borrow_mut().on_hotkey_overflow(hwnd);
        }
        if self.deferred_snapshot.replace(false)
            && let Ok(mut handler) = self.handler.try_borrow_mut()
        {
            handler.on_snapshot_ready(hwnd);
        }
        if self.deferred_icon_ready.replace(false)
            && let Ok(mut handler) = self.handler.try_borrow_mut()
        {
            handler.on_icon_ready(hwnd);
        }
        if self.deferred_anim_timer.replace(false)
            && ANIM_PERIOD_ACTIVE.load(Ordering::Relaxed)
            && let Ok(mut handler) = self.handler.try_borrow_mut()
        {
            handler.on_timer(hwnd);
        }
        if self.deferred_caret_timer.replace(false)
            && let Ok(mut handler) = self.handler.try_borrow_mut()
        {
            handler.on_caret_timer(hwnd);
        }
        if self.deferred_repaint.replace(false) {
            invalidate(hwnd);
        }
        if self.deferred_close.replace(false) {
            force_close_window(hwnd);
        }
    }
}

pub fn post_snapshot_ready(raw_hwnd: isize) {
    let hwnd = HWND(raw_hwnd as *mut c_void);
    if !hwnd.0.is_null() {
        // SAFETY: PostMessageW with WM_APP_SNAPSHOT is thread-safe for a live window handle.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_SNAPSHOT, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn post_icon_ready(raw_hwnd: isize) -> bool {
    post_window_event(raw_hwnd, WM_APP_ICON_READY)
}
pub fn post_deferred_init(raw_hwnd: isize) -> bool {
    post_window_event(raw_hwnd, WM_APP_DEFERRED_INIT)
}
fn post_window_event(raw_hwnd: isize, event: u32) -> bool {
    let hwnd = HWND(raw_hwnd as *mut c_void);
    // SAFETY: no borrowed payload is posted to the application window.
    !hwnd.0.is_null() && unsafe { PostMessageW(Some(hwnd), event, WPARAM(0), LPARAM(0)).is_ok() }
}

pub fn invalidate(hwnd: HWND) {
    // SAFETY: InvalidateRect marks the client area dirty without erasing background.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Quiet tray feedback without restoring or activating the main window.
pub fn show_tray_notification(hwnd: HWND, message: &str) {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_INFO,
        dwInfoFlags: NIIF_INFO | NIIF_NOSOUND,
        ..Default::default()
    };
    for (dst, src) in data.szInfoTitle.iter_mut().zip("内存清理".encode_utf16()) {
        *dst = src;
    }
    for (dst, src) in data.szInfo[..255].iter_mut().zip(message.encode_utf16()) {
        *dst = src;
    }
    // SAFETY: The initialized structure owns its terminated buffers for the synchronous shell call.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

pub fn hide_window(hwnd: HWND) {
    // SAFETY: hwnd is a live main window on the UI thread.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

pub fn hide_to_tray(hwnd: HWND) {
    // If the shell has no icon, minimize to a normal taskbar button
    // instead of leaving a live application with no way to restore it.
    let registered = REGISTERED_TRAY_WINDOW.with(|window| window.get() == Some(hwnd));
    // SAFETY: hwnd is a valid live main window handle on the UI thread.
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if registered {
                SW_HIDE
            } else {
                windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE
            },
        );
    }
}

pub fn restore_from_tray(hwnd: HWND) {
    // SAFETY: hwnd is a live main window handle on the UI thread.
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn restore_and_focus_window(hwnd: HWND) {
    // SAFETY: hwnd is a valid live main window handle.
    unsafe {
        if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = BringWindowToTop(hwnd);
        if !SetForegroundWindow(hwnd).as_bool() {
            let fi = FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd,
                dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
                uCount: 3,
                dwTimeout: 0,
            };
            let _ = FlashWindowEx(&fi);
        }
    }
}

pub fn init_dpi_awareness() {
    // SAFETY: Setting Per-Monitor V2 DPI awareness before any window/DPI query is safe and idempotent.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub(crate) fn physical_to_dip(coord: i16, dpi: u32) -> f32 {
    let scale = dpi.max(96) as f32 / 96.0;
    coord as f32 / scale
}

pub(crate) fn dip_to_physical(dip: f32, dpi: u32) -> i32 {
    let scale = dpi.max(96) as f32 / 96.0;
    (dip * scale).round() as i32
}

pub fn is_window_maximized(hwnd: HWND) -> bool {
    // SAFETY: hwnd is a valid window handle on the UI thread.
    unsafe { IsZoomed(hwnd).as_bool() }
}

pub fn toggle_maximize_window(hwnd: HWND) {
    // SAFETY: hwnd is a valid window handle on the UI thread.
    unsafe {
        let cmd = if IsZoomed(hwnd).as_bool() {
            SC_RESTORE
        } else {
            SC_MAXIMIZE
        };
        // Dispatch after the input handler releases its mutable borrow.
        let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0));
    }
}

pub fn close_window(hwnd: HWND) {
    // SAFETY: Posting WM_CLOSE to a valid window handle is thread-safe.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

pub fn force_close_window(hwnd: HWND) {
    // SAFETY: Posting WM_CLOSE with FORCE_CLOSE_WPARAM to a valid window handle.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(FORCE_CLOSE_WPARAM), LPARAM(0));
    }
}

pub fn set_capture(hwnd: HWND) {
    // SAFETY: hwnd is a valid window handle on the UI thread.
    unsafe {
        SetCapture(hwnd);
    }
}

pub fn release_capture() {
    // SAFETY: Releases mouse capture held by the calling thread.
    unsafe {
        let _ = ReleaseCapture();
    }
}

/// The OS sequence can be zero when access is unavailable. In that case do
/// not commit delayed copies: there is no way to prove the old request is current.
pub fn clipboard_sequence() -> u32 {
    // SAFETY: Reads a system counter, no pointers or clipboard payloads.
    unsafe { GetClipboardSequenceNumber() }
}

pub fn copy_to_clipboard(hwnd: HWND, text: &str) -> bool {
    copy_to_clipboard_if_current(hwnd, text, None)
}

struct PreparedText(HGLOBAL);
impl Drop for PreparedText {
    fn drop(&mut self) {
        // SAFETY: we own this allocation until SetClipboardData succeeds.
        unsafe {
            let _ = GlobalFree(Some(self.0));
        }
    }
}

fn publish_prepared<T>(item: Option<T>, send: impl FnOnce(&T) -> bool) -> bool {
    let Some(item) = item else { return false };
    if !send(&item) {
        return false;
    }
    // Ownership transferred to the system. All failure paths drop exactly once.
    std::mem::forget(item);
    true
}

fn prepare_text(text: &str) -> Option<PreparedText> {
    let wide = to_wide(text);
    let byte_len = wide.len().checked_mul(size_of::<u16>())?;
    // SAFETY: allocate, initialize and unlock the entire buffer before opening
    // the clipboard, so local preparation failures leave prior data intact.
    unsafe {
        let mem = PreparedText(GlobalAlloc(GMEM_MOVEABLE, byte_len).ok()?);
        let ptr = GlobalLock(mem.0) as *mut u16;
        if ptr.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(mem.0);
        Some(mem)
    }
}

pub fn copy_to_clipboard_if_current(hwnd: HWND, text: &str, expected: Option<u32>) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    publish_prepared(prepare_text(text), |item| {
        // SAFETY: serialized by OpenClipboard. Check the sequence while holding
        // it, not just before opening, and close even if commit fails.
        unsafe {
            if OpenClipboard(Some(hwnd)).is_err() {
                return false;
            }
            let ok = expected.is_none_or(|seq| seq != 0 && seq == clipboard_sequence())
                && EmptyClipboard().is_ok()
                && SetClipboardData(
                    CF_UNICODETEXT,
                    Some(windows::Win32::Foundation::HANDLE(item.0.0)),
                )
                .is_ok();
            let _ = CloseClipboard();
            ok
        }
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum ClipboardRead {
    Text(String),
    TooLong,
    Invalid,
}

fn decode_clipboard(raw: &[u16]) -> ClipboardRead {
    let Some(end) = raw.iter().position(|unit| *unit == 0) else {
        return if raw.len() > 32768 {
            ClipboardRead::TooLong
        } else {
            ClipboardRead::Invalid
        };
    };
    if end > 32768 {
        return ClipboardRead::TooLong;
    }
    String::from_utf16(&raw[..end]).map_or(ClipboardRead::Invalid, ClipboardRead::Text)
}

pub fn read_from_clipboard(hwnd: HWND) -> Option<String> {
    match read_from_clipboard_checked(hwnd)? {
        ClipboardRead::Text(t) => Some(t),
        _ => None,
    }
}

pub fn read_from_clipboard_checked(hwnd: HWND) -> Option<ClipboardRead> {
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: Standard Win32 clipboard read for CF_UNICODETEXT, bounded by GlobalSize.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return None;
        }
        if OpenClipboard(Some(hwnd)).is_err() {
            return None;
        }
        let result = GetClipboardData(CF_UNICODETEXT).ok().and_then(|handle| {
            let hglobal = HGLOBAL(handle.0);
            let max_units = (GlobalSize(hglobal) / size_of::<u16>()).min(32769);
            if max_units == 0 {
                return None;
            }
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let raw = std::slice::from_raw_parts(ptr, max_units);
            let text = decode_clipboard(raw);
            let _ = GlobalUnlock(hglobal);
            Some(text)
        });
        let _ = CloseClipboard();
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowBounds {
    pub dpi: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
}

pub struct SingleInstanceGuard(#[allow(dead_code)] OwnedHandle);

pub fn try_acquire_single_instance() -> Option<SingleInstanceGuard> {
    acquire_single_instance_checked().ok().flatten()
}
pub fn acquire_single_instance_checked() -> Result<Option<SingleInstanceGuard>, String> {
    // SAFETY: take ownership only of valid handles. Capture the creation status
    // before any other Win32 work can alter it.
    unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\VeltTaskManagerSingleInstance"))
            .map_err(|error| error.to_string())?;
        let status = GetLastError();
        if handle.is_invalid() {
            return Err("单实例锁句柄无效".into());
        }
        let owned = OwnedHandle::from_raw_handle(handle.0);
        if status == ERROR_ALREADY_EXISTS {
            return Ok(None);
        }
        Ok(Some(SingleInstanceGuard(owned)))
    }
}

fn activate_with_retry(mut send: impl FnMut() -> bool, mut pause: impl FnMut()) -> bool {
    for n in 0..8 {
        if send() {
            return true;
        }
        if n < 7 {
            pause();
        }
    }
    false
}

pub fn activate_existing_instance() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW,
    };
    // SAFETY: message carries no pointer and waits for the current instance to
    // acknowledge activation, with an upper bound even if its UI is busy.
    activate_with_retry(
        || unsafe {
            let Ok(hwnd) = FindWindowW(w!("VeltMainWindowClass"), None) else {
                return false;
            };
            if hwnd.0.is_null() {
                return false;
            }
            let mut ack = 0usize;
            SendMessageTimeoutW(
                hwnd,
                WM_APP_ACTIVATE_INSTANCE,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                150,
                Some(&mut ack),
            )
            .0 != 0
                && ack == 1
        },
        || std::thread::sleep(std::time::Duration::from_millis(50)),
    )
}

pub fn trigger_existing_instance_update_check() -> bool {
    // SAFETY: FindWindowW + PostMessageW with a custom WM_APP message is safe.
    unsafe {
        let Ok(hwnd) = FindWindowW(w!("VeltMainWindowClass"), None) else {
            return false;
        };
        if hwnd.0.is_null() {
            return false;
        }
        PostMessageW(Some(hwnd), WM_APP_CHECK_UPDATE, WPARAM(0), LPARAM(0)).is_ok()
    }
}

fn placement_origin(bounds: RECT, work: RECT, monitor: RECT) -> (i32, i32) {
    (
        bounds
            .left
            .saturating_add(work.left.saturating_sub(monitor.left)),
        bounds
            .top
            .saturating_add(work.top.saturating_sub(monitor.top)),
    )
}

fn initial_bounds(config: &WindowConfig, dpi: u32, work: Option<RECT>) -> (i32, i32, i32, i32) {
    let dpi = dpi.max(96);
    let source = match config.source_dpi {
        None => 96,
        Some(0) => dpi,
        Some(n) => n,
    };
    let scaled = |size: i32, base: u32| {
        let scaled = (i64::from(size) * i64::from(dpi) + i64::from(base / 2)) / i64::from(base);
        scaled.clamp(1, i64::from(i32::MAX)) as i32
    };
    let mut width = scaled(config.width, source).max(scaled(config.min_width, 96));
    let mut height = scaled(config.height, source).max(scaled(config.min_height, 96));
    let Some(r) = work else {
        return (
            config.x.unwrap_or(CW_USEDEFAULT),
            config.y.unwrap_or(CW_USEDEFAULT),
            width,
            height,
        );
    };
    width = width.min(r.right.saturating_sub(r.left).max(1));
    height = height.min(r.bottom.saturating_sub(r.top).max(1));
    let (cx, cy) = center_in_work_area(r, width, height);
    let x = config
        .x
        .unwrap_or(cx)
        .clamp(r.left, r.right.saturating_sub(width).max(r.left));
    let y = config
        .y
        .unwrap_or(cy)
        .clamp(r.top, r.bottom.saturating_sub(height).max(r.top));
    (x, y, width, height)
}

pub fn get_window_bounds(hwnd: HWND) -> Option<WindowBounds> {
    // SAFETY: Standard GetWindowRect / IsZoomed / GetWindowPlacement queries on a valid HWND.
    unsafe {
        let maximized = IsZoomed(hwnd).as_bool();
        if maximized {
            let mut wp = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if GetWindowPlacement(hwnd, &mut wp).is_ok() {
                let r = wp.rcNormalPosition;
                // WINDOWPLACEMENT uses workspace coordinates for a normal
                // top-level window. CreateWindowEx expects screen coordinates.
                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let (x, y) = if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                    placement_origin(r, mi.rcWork, mi.rcMonitor)
                } else {
                    (r.left, r.top)
                };
                return Some(WindowBounds {
                    dpi: GetDpiForWindow(hwnd),
                    x,
                    y,
                    w: (r.right - r.left).max(1),
                    h: (r.bottom - r.top).max(1),
                    maximized: true,
                });
            }
        }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        Some(WindowBounds {
            dpi: GetDpiForWindow(hwnd),
            x: rect.left,
            y: rect.top,
            w: (rect.right - rect.left).max(1),
            h: (rect.bottom - rect.top).max(1),
            maximized,
        })
    }
}

pub fn close_and_wait_takeover(old_pid: u32) -> Option<SingleInstanceGuard> {
    unsafe extern "system" fn enum_close_cb(hwnd: HWND, lparam: LPARAM) -> windows_core::BOOL {
        let target_pid = lparam.0 as u32;
        let mut pid = 0u32;
        // SAFETY: Standard Win32 window enumeration callback inspecting PID and class name.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == target_pid {
                let mut cls = [0u16; 64];
                let len = GetClassNameW(hwnd, &mut cls);
                if len > 0
                    && String::from_utf16_lossy(&cls[..len as usize]) == "VeltMainWindowClass"
                {
                    let _ =
                        PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(FORCE_CLOSE_WPARAM), LPARAM(0));
                }
            }
        }
        windows_core::BOOL(1)
    }

    if old_pid != 0 && old_pid != std::process::id() {
        // SAFETY: EnumWindows + OpenProcess(PROCESS_SYNCHRONIZE) + WaitForSingleObject are safe on valid PIDs.
        unsafe {
            let _ = EnumWindows(Some(enum_close_cb), LPARAM(old_pid as isize));
            if let Ok(proc_handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, old_pid) {
                let owned = OwnedHandle::from_raw_handle(proc_handle.0);
                let _ = WaitForSingleObject(HANDLE(owned.as_raw_handle()), 5000);
            }
        }
    }

    for _ in 0..20 {
        if let Some(guard) = try_acquire_single_instance() {
            return Some(guard);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    None
}

pub fn relaunch_elevated_with_args(args: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_w = to_wide(&exe.to_string_lossy());
    let args_w = to_wide(args);
    let params = if args.is_empty() {
        PCWSTR::null()
    } else {
        PCWSTR(args_w.as_ptr())
    };
    // SAFETY: Standard ShellExecuteW("runas") UAC elevation request for the current binary.
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_w.as_ptr()),
            params,
            None,
            SW_SHOW,
        )
    };
    res.0 as isize > 32
}

pub fn relaunch_elevated() -> bool {
    relaunch_elevated_with_args("")
}

fn load_app_icon(size: i32) -> HICON {
    // SAFETY: Loads the embedded application icon (ID 1) from the current module or falls back to IDI_APPLICATION.
    unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            return LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        };
        let flags = if size == 0 {
            LR_DEFAULTSIZE | LR_DEFAULTCOLOR | LR_SHARED
        } else {
            LR_DEFAULTCOLOR | LR_SHARED
        };
        if let Ok(handle) = LoadImageW(
            Some(hinstance.into()),
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
            IMAGE_ICON,
            size,
            size,
            flags,
        ) && !handle.is_invalid()
        {
            return HICON(handle.0);
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

pub fn is_shift_down() -> bool {
    // SAFETY: GetKeyState reads the thread message queue key state for VK_SHIFT.
    unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 }
}

fn taskbar_created_message() -> u32 {
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| {
        // SAFETY: the registered message name is a static, terminated UTF-16 string.
        unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayEvent {
    Initial,
    ShellRestart,
    Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayStep {
    Registered,
    Retry(u8),
    VisibleFallback,
}

fn tray_step(event: TrayEvent, attempts: u8, added: bool, arm: impl FnOnce() -> bool) -> TrayStep {
    if added {
        return TrayStep::Registered;
    }
    match event {
        TrayEvent::Initial | TrayEvent::ShellRestart => {
            if arm() {
                TrayStep::Retry(0)
            } else {
                TrayStep::VisibleFallback
            }
        }
        TrayEvent::Retry if attempts.saturating_add(1) < TRAY_RETRY_MAX_ATTEMPTS => {
            TrayStep::Retry(attempts + 1)
        }
        _ => TrayStep::VisibleFallback,
    }
}

fn reconcile_tray<H: WindowHandler>(hwnd: HWND, state: &WindowState<H>, event: TrayEvent) {
    let step = tray_step(
        event,
        state.tray_retry_attempts.get(),
        recover_tray_icon(hwnd),
        || {
            // SAFETY: setting the same per-window timer resets the retry interval.
            unsafe {
                SetTimer(
                    Some(hwnd),
                    TRAY_RETRY_TIMER_ID,
                    TRAY_RETRY_INTERVAL_MS,
                    None,
                ) != 0
            }
        },
    );
    let ready = step == TrayStep::Registered;
    REGISTERED_TRAY_WINDOW.with(|owner| owner.set(ready.then_some(hwnd)));
    state.tray_added.set(ready);
    state
        .deferred_tray_recreated
        .set(ready && event != TrayEvent::Initial);
    state.tray_retry_attempts.set(match step {
        TrayStep::Registered => 0,
        TrayStep::Retry(n) => n,
        TrayStep::VisibleFallback => TRAY_RETRY_MAX_ATTEMPTS,
    });
    if !matches!(step, TrayStep::Retry(_)) {
        // SAFETY: the handler owns this window and its retry timer.
        unsafe {
            let _ = KillTimer(Some(hwnd), TRAY_RETRY_TIMER_ID);
            if step == TrayStep::VisibleFallback
                && event != TrayEvent::Initial
                && !IsWindowVisible(hwnd).as_bool()
            {
                let _ = ShowWindow(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE,
                );
            }
        }
    }
}

fn recover_tray_icon(hwnd: HWND) -> bool {
    LAST_TRAY_ICON.with(|last| last.set(None));
    add_tray_icon(hwnd)
}

fn add_tray_icon(hwnd: HWND) -> bool {
    // SAFETY: Registers a standard Win32 taskbar notification icon for this HWND.
    unsafe {
        let icon = load_app_icon(16);
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        let tip_w = w!("Velvet Light 任务管理器");
        let tip = tip_w.as_wide();
        let copy_len = tip.len().min(nid.szTip.len().saturating_sub(1));
        nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
        Shell_NotifyIconW(NIM_ADD, &nid).as_bool()
    }
}

fn remove_tray_icon(hwnd: HWND) {
    // SAFETY: hwnd is the window handle that registered TRAY_ICON_ID via Shell_NotifyIconW(NIM_ADD).
    unsafe {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

pub fn set_window_topmost(hwnd: HWND, topmost: bool) {
    // SAFETY: hwnd is a valid window handle on the UI thread.
    unsafe {
        let insert = if topmost {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        let _ = SetWindowPos(
            hwnd,
            Some(insert),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

const TRAY_AMBER_COLOR: u32 = 0xFFD9_7706;
const TRAY_AMBER_SOFT_COLOR: u32 = 0xFFFE_F3C7;
const TRAY_COBALT_COLOR: u32 = 0xFF25_63EB;
const TRAY_COBALT_SOFT_COLOR: u32 = 0xFFDB_EAFE;

const TRAY_SPARK_SAMPLES: usize = 12;

fn tray_spark_heights(size: usize, cpu_pct: f32, history: &[f32]) -> [u8; TRAY_SPARK_SAMPLES] {
    let scale = (size.max(16) / 16).max(1);
    let height = size.max(16) - 4 * scale;
    let samples = &history[history.len().saturating_sub(TRAY_SPARK_SAMPLES)..];
    std::array::from_fn(|col| {
        let value = if samples.is_empty() {
            cpu_pct
        } else {
            samples[col.saturating_sub(TRAY_SPARK_SAMPLES - samples.len())]
        };
        (((value.clamp(0.0, 100.0) / 100.0) * height as f32).round() as usize).clamp(scale, height)
            as u8
    })
}

fn tray_bar_rows(size: usize, percent: f32) -> u32 {
    let scale = (size.max(16) / 16).max(1);
    let span = size.max(16) - 6 * scale;
    (((percent.clamp(0.0, 100.0) / 100.0) * span as f32).round() as u32).max(scale as u32)
}

/// Renders 32bpp BGRA pixels for a `size x size` (`16` or `32`) dynamic tray icon.
pub fn render_tray_icon_pixels(
    size: usize,
    style: TrayIconStyle,
    cpu_pct: f32,
    mem_pct: f32,
    spark_history: &[f32],
) -> Vec<u32> {
    let s = size.max(16);
    let scale = (s / 16).max(1);
    let mut pixels = vec![0u32; s * s];

    let is_corner = |x: usize, y: usize| -> bool {
        (x < scale || x >= s - scale) && (y < scale || y >= s - scale)
    };

    for y in 0..s {
        for x in 0..s {
            if is_corner(x, y) {
                pixels[y * s + x] = 0x0000_0000;
                continue;
            }
            let rim = x < scale
                || x >= s - scale
                || y < scale
                || y >= s - scale
                || ((x < 2 * scale || x >= s - 2 * scale) && (y < 2 * scale || y >= s - 2 * scale));
            pixels[y * s + x] = if rim {
                0xFFD4_D8E1
            } else if y < (s * 10) / 16 {
                0xFFFF_FFFF
            } else {
                0xFFF2_F4F8
            };
        }
    }

    let high_load = cpu_pct >= 80.0;
    let primary_col = if high_load {
        TRAY_AMBER_COLOR
    } else {
        TRAY_COBALT_COLOR
    };
    let fill_tint = if high_load {
        TRAY_AMBER_SOFT_COLOR
    } else {
        TRAY_COBALT_SOFT_COLOR
    };

    match style {
        TrayIconStyle::AppIcon => {}
        TrayIconStyle::Sparkline => {
            let pad = 2 * scale;
            let inner_w = s.saturating_sub(pad * 2);
            let bottom_y = s - pad;
            let heights = tray_spark_heights(s, cpu_pct, spark_history);
            for col in 0..inner_w {
                let x = pad + col;
                let sample_idx = col * TRAY_SPARK_SAMPLES / inner_w;
                let clamped_h = usize::from(heights[sample_idx]);
                let line_y = bottom_y.saturating_sub(clamped_h);
                for y in line_y..bottom_y {
                    pixels[y * s + x] = if y < line_y + scale {
                        primary_col
                    } else {
                        fill_tint
                    };
                }
            }
        }
        TrayIconStyle::Bar => {
            let bar_top = 3 * scale;
            let bar_bottom = s - 3 * scale;
            let cpu_filled = tray_bar_rows(s, cpu_pct) as usize;
            let mem_filled = tray_bar_rows(s, mem_pct) as usize;
            for y in bar_top..bar_bottom {
                let from_bottom = (bar_bottom - 1).saturating_sub(y);
                for x in (3 * scale)..(7 * scale) {
                    pixels[y * s + x] = if from_bottom < cpu_filled {
                        primary_col
                    } else {
                        0xFFE5_E7EB
                    };
                }
                for x in (9 * scale)..(13 * scale) {
                    pixels[y * s + x] = if from_bottom < mem_filled {
                        0xFF18_181B
                    } else {
                        0xFFE5_E7EB
                    };
                }
            }
        }
        TrayIconStyle::Number => {
            let cpu_val = (cpu_pct.round().clamp(0.0, 99.0)) as u8;
            let d1 = cpu_val / 10;
            let d2 = cpu_val % 10;
            if high_load {
                for y in scale..(s - scale) {
                    for x in scale..(s - scale) {
                        if !((x < 2 * scale || x >= s - 2 * scale)
                            && (y < 2 * scale || y >= s - 2 * scale))
                        {
                            pixels[y * s + x] = TRAY_AMBER_COLOR;
                        }
                    }
                }
            }
            let fg = if high_load { 0xFFFF_FFFF } else { 0xFF11_1827 };
            const DIGITS: [[u8; 5]; 10] = [
                [0b111, 0b101, 0b101, 0b101, 0b111],
                [0b010, 0b110, 0b010, 0b010, 0b111],
                [0b111, 0b001, 0b111, 0b100, 0b111],
                [0b111, 0b001, 0b111, 0b001, 0b111],
                [0b101, 0b101, 0b111, 0b001, 0b001],
                [0b111, 0b100, 0b111, 0b001, 0b111],
                [0b111, 0b100, 0b111, 0b101, 0b111],
                [0b111, 0b001, 0b001, 0b010, 0b010],
                [0b111, 0b101, 0b111, 0b101, 0b111],
                [0b111, 0b101, 0b111, 0b001, 0b111],
            ];
            let mut draw_digit = |digit: u8, ox: usize, oy: usize| {
                let rows = DIGITS[(digit as usize).min(9)];
                for (dy, &bits) in rows.iter().enumerate() {
                    for dx in 0..3 {
                        if (bits & (1 << (2 - dx))) != 0 {
                            for sy in 0..scale {
                                for sx in 0..scale {
                                    let px = ox + dx * scale + sx;
                                    let py = oy + dy * scale + sy;
                                    if px < s && py < s {
                                        pixels[py * s + px] = fg;
                                    }
                                }
                            }
                        }
                    }
                }
            };
            draw_digit(d1, 4 * scale, 5 * scale);
            draw_digit(d2, 9 * scale, 5 * scale);
        }
    }

    pixels
}

type TrayIconKey = (
    isize,
    TrayIconStyle,
    usize,
    u32,
    u32,
    u32,
    u32,
    bool,
    [u8; TRAY_SPARK_SAMPLES],
    usize,
);
thread_local! {
    static LAST_TRAY_ICON: Cell<Option<TrayIconKey>> = const { Cell::new(None) };
    static REGISTERED_TRAY_WINDOW: Cell<Option<HWND>> = const {Cell::new(None)};
}

#[cfg(test)]
mod anomaly_tip_tests {
    #[test]
    fn tooltip_includes_live_process_count_and_nul_terminator() {
        let mut buffer = [0u16; 128];
        super::write_tray_tip(&mut buffer, Some(42.0), 60.0, 3);
        let end = buffer.iter().position(|u| *u == 0).unwrap();
        let text = String::from_utf16(&buffer[..end]).unwrap();
        assert!(text.contains("3 个异常进程"));
        assert!(text.contains("CPU 42%"));
        super::write_tray_tip(&mut buffer, None, 0.0, 0);
        let end = buffer.iter().position(|u| *u == 0).unwrap();
        assert!(
            String::from_utf16(&buffer[..end])
                .unwrap()
                .contains("CPU 待采样")
        );
        super::write_tray_tip(&mut buffer, Some(0.0), 0.0, 0);
        assert!(String::from_utf16_lossy(&buffer).contains("CPU 0%"));
        let end = buffer.iter().position(|u| *u == 0).unwrap();
        assert!(
            String::from_utf16(&buffer[..end])
                .unwrap()
                .ends_with("0 个异常进程")
        );
    }
}

fn write_tray_tip(out: &mut [u16; 128], cpu: Option<f32>, mem: f32, anomalies: usize) {
    use std::fmt::Write;
    struct Tip<'a> {
        out: &'a mut [u16; 128],
        len: usize,
    }
    impl std::fmt::Write for Tip<'_> {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            for unit in text.encode_utf16() {
                if self.len >= 127 {
                    return Err(std::fmt::Error);
                }
                self.out[self.len] = unit;
                self.len += 1;
            }
            self.out[self.len] = 0;
            Ok(())
        }
    }
    let mut writer = Tip { out, len: 0 };
    let _ = write!(writer, "Velvet Light · CPU ");
    if let Some(value) = cpu {
        let _ = write!(writer, "{:.0}%", Fixed::new(value));
    } else {
        let _ = writer.write_str("待采样");
    }
    let _ = write!(
        writer,
        " · 内存 {mem:.0}% · {anomalies} 个异常进程",
        mem = Fixed::new(mem)
    );
}

pub fn update_tray_icon_metrics(
    hwnd: HWND,
    cpu: Option<f32>,
    mem_pct: f32,
    style: TrayIconStyle,
    spark_history: &[f32],
    anomaly_count: usize,
) {
    // SAFETY: GetDpiForWindow reads DPI for the live main window handle.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let icon_size: usize = if dpi >= 144 { 32 } else { 16 };
    let style = if cpu.is_some() {
        style
    } else {
        TrayIconStyle::AppIcon
    };
    let cpu_pct = cpu.unwrap_or_default();
    let spark_heights = if style == TrayIconStyle::Sparkline {
        tray_spark_heights(icon_size, cpu_pct, spark_history)
    } else {
        [0; TRAY_SPARK_SAMPLES]
    };
    let key = (
        hwnd.0 as isize,
        style,
        icon_size,
        cpu.map_or(u32::MAX, |v| v.round() as u32),
        mem_pct.round() as u32,
        tray_bar_rows(icon_size, cpu_pct),
        tray_bar_rows(icon_size, mem_pct),
        cpu_pct >= 80.0,
        spark_heights,
        anomaly_count,
    );
    let previous = LAST_TRAY_ICON.with(Cell::get);
    if previous == Some(key) {
        return;
    }
    let icon_changed = previous.is_none_or(|old| {
        old.0 != key.0
            || old.1 != key.1
            || old.2 != key.2
            || match style {
                TrayIconStyle::AppIcon => false,
                TrayIconStyle::Sparkline => (old.7, old.8) != (key.7, key.8),
                TrayIconStyle::Bar => (old.5, old.6, old.7) != (key.5, key.6, key.7),
                TrayIconStyle::Number => (old.3.min(99), old.7) != (key.3.min(99), key.7),
            }
    });
    let mut tip = [0u16; 128];
    write_tray_tip(&mut tip, cpu, mem_pct, anomaly_count);
    // SAFETY: Shell copies the icon; only dynamically created icons are owned here.
    let set_icon_and_tip = |hicon: HICON| unsafe {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: if icon_changed {
                NIF_ICON | NIF_TIP
            } else {
                NIF_TIP
            },
            hIcon: hicon,
            ..Default::default()
        };
        nid.szTip = tip;
        if Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() {
            LAST_TRAY_ICON.with(|last| last.set(Some(key)));
        }
        if icon_changed && style != TrayIconStyle::AppIcon {
            let _ = DestroyIcon(hicon);
        }
    };

    if !icon_changed {
        set_icon_and_tip(HICON::default());
        return;
    }

    if style == TrayIconStyle::AppIcon {
        set_icon_and_tip(load_app_icon(icon_size as i32));
        return;
    }

    let pixels = render_tray_icon_pixels(icon_size, style, cpu_pct, mem_pct, spark_history);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: icon_size as i32,
            biHeight: -(icon_size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mask = [0u32; 32];
    // SAFETY: CreateDIBSection allocates a top-down 32bpp BGRA DIB of icon_size x icon_size;
    // pixels has icon_size * icon_size elements; mask is 1bpp; all GDI handles are freed below.
    unsafe {
        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        if let Ok(hbm_color) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            && !hbm_color.is_invalid()
        {
            if !bits_ptr.is_null() {
                std::ptr::copy_nonoverlapping(
                    pixels.as_ptr(),
                    bits_ptr.cast::<u32>(),
                    pixels.len(),
                );
            }
            let hbm_mask = CreateBitmap(
                icon_size as i32,
                icon_size as i32,
                1,
                1,
                Some(mask.as_ptr().cast::<c_void>()),
            );
            if !hbm_mask.is_invalid() {
                let ii = ICONINFO {
                    fIcon: true.into(),
                    xHotspot: 0,
                    yHotspot: 0,
                    hbmMask: hbm_mask,
                    hbmColor: hbm_color,
                };
                if let Ok(hicon) = CreateIconIndirect(&ii) {
                    set_icon_and_tip(hicon);
                }
                let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
            }
            let _ = DeleteObject(HGDIOBJ(hbm_color.0));
        }
    }
}

fn update_ime_candidate_pos(hwnd: HWND, x: i32, y: i32) {
    // SAFETY: Standard IMM32 composition and candidate window positioning.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if !himc.is_invalid() {
            let form = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT { x, y },
                rcArea: RECT::default(),
            };
            let _ = ImmSetCompositionWindow(himc, &form);
            let cand = CANDIDATEFORM {
                dwIndex: 0,
                dwStyle: CFS_CANDIDATEPOS,
                ptCurrentPos: POINT { x, y },
                rcArea: RECT::default(),
            };
            let _ = ImmSetCandidateWindow(himc, &cand);
            let _ = ImmReleaseContext(hwnd, himc);
        }
    }
}

pub fn begin_window_spy(hwnd: HWND) {
    // SAFETY: hwnd is a valid window handle on the UI thread; IDC_CROSS is a standard system cursor.
    unsafe {
        SetCapture(hwnd);
        if let Ok(cur) = LoadCursorW(None, IDC_CROSS) {
            SetCursor(Some(cur));
        }
    }
}

pub fn end_window_spy_at_cursor(main_hwnd: HWND) -> Option<u32> {
    end_window_spy_instance_at_cursor(main_hwnd).map(|key| key.0)
}
pub fn end_window_spy_instance_at_cursor(main_hwnd: HWND) -> Option<(u32, i64)> {
    // SAFETY: Releases capture and queries the window/PID at the current cursor position.
    unsafe {
        let _ = ReleaseCapture();
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return None;
        }
        let target = WindowFromPoint(pt);
        if target.is_invalid() {
            return None;
        }
        let root = GetAncestor(target, GA_ROOT);
        let picked = if root.is_invalid() { target } else { root };
        if picked == main_hwnd {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(picked, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{
            GetProcessTimes, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let _owned = OwnedHandle::from_raw_handle(process.0);
        let mut created = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user).ok()?;
        let mut current = 0;
        GetWindowThreadProcessId(picked, Some(&mut current));
        let time = ((created.dwHighDateTime as i64) << 32) | created.dwLowDateTime as i64;
        (current == pid && time > 0).then_some((pid, time))
    }
}

pub fn show_message_box(title: &str, text: &str, is_error: bool) {
    let title_w = to_wide(title);
    let text_w = to_wide(text);
    let flags = MB_OK
        | if is_error {
            MB_ICONERROR
        } else {
            MB_ICONINFORMATION
        };
    // SAFETY: text_w and title_w are NUL-terminated UTF-16 buffers that outlive MessageBoxW.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            flags,
        );
    }
}

pub fn launch_native_taskmgr() -> bool {
    // SAFETY: "open" and "taskmgr.exe" are static NUL-terminated wide literals.
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            w!("taskmgr.exe"),
            None,
            None,
            SW_SHOWNORMAL,
        )
        .0 as isize
            > 32
    }
}

/// Computes the centered `(x, y)` origin inside `work` for a window of size `(win_w, win_h)`,
/// clamping to `work.left`/`work.top` when the window exceeds the work area.
pub(crate) fn compute_maximized_minmax(monitor: RECT, work: RECT) -> (POINT, POINT) {
    (
        POINT {
            x: work.left - monitor.left,
            y: work.top - monitor.top,
        },
        POINT {
            x: (work.right - work.left).max(1),
            y: (work.bottom - work.top).max(1),
        },
    )
}

pub(crate) fn clamp_maximized_client_rect(proposed: RECT, work: RECT) -> RECT {
    RECT {
        left: proposed.left.max(work.left),
        top: proposed.top.max(work.top),
        right: proposed.right.min(work.right),
        bottom: proposed.bottom.min(work.bottom),
    }
}

fn center_in_work_area(work: RECT, win_w: i32, win_h: i32) -> (i32, i32) {
    let work_w = (work.right - work.left).max(0);
    let work_h = (work.bottom - work.top).max(0);
    let x = work.left + ((work_w - win_w) / 2).max(0);
    let y = work.top + ((work_h - win_h) / 2).max(0);
    (x, y)
}

/// Reuses a class only when its window procedure has the same state type.
///
/// # Safety
/// All pointer fields in `class` must remain valid for registration and lookup.
unsafe fn register_window_class(class: &WNDCLASSEXW) -> windows_core::Result<()> {
    use windows::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError};
    use windows::Win32::UI::WindowsAndMessaging::GetClassInfoExW;

    // SAFETY: The caller supplies live, NUL-terminated class data and a valid window procedure.
    if unsafe { RegisterClassExW(class) } != 0 {
        return Ok(());
    }
    // SAFETY: Read immediately after failed class registration.
    let error = unsafe { GetLastError() };
    if error != ERROR_CLASS_ALREADY_EXISTS {
        return Err(error.into());
    }
    let mut existing = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        ..Default::default()
    };
    // SAFETY: The name is live and existing is writable with the required structure size.
    unsafe { GetClassInfoExW(Some(class.hInstance), class.lpszClassName, &mut existing) }?;
    match (existing.lpfnWndProc, class.lpfnWndProc) {
        (Some(a), Some(b)) if std::ptr::fn_addr_eq(a, b) => Ok(()),
        _ => Err(ERROR_CLASS_ALREADY_EXISTS.into()),
    }
}

fn dispatch_message_status(status: i32) -> Result<bool, ()> {
    match status {
        n if n > 0 => Ok(true),
        0 => Ok(false),
        _ => Err(()),
    }
}

/// Creates the borderless main window, initializes DWM/tray/IME, and runs the Win32 message loop.
pub fn run_window<H: WindowHandler>(config: WindowConfig, handler: H) -> windows_core::Result<()> {
    init_dpi_awareness();
    // SAFETY: Standard Win32 window class registration and message loop.
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name = to_wide("VeltMainWindowClass");
        let title_wide = to_wide(&config.title);

        let icon_big = load_app_icon(0);
        let icon_sm = load_app_icon(16);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc::<H>),
            hInstance: hinstance.into(),
            hIcon: icon_big,
            hIconSm: icon_sm,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        register_window_class(&wc)?;

        let state = Box::new(WindowState::new(handler, &config));
        let state_ptr = (&*state as *const WindowState<H>).cast_mut();

        let style = WS_POPUP
            | WS_THICKFRAME
            | WS_MINIMIZEBOX
            | WS_MAXIMIZEBOX
            | WS_SYSMENU
            | WS_CLIPCHILDREN;

        let mut dpi = GetDpiForSystem();
        let mut work_rect: Option<RECT> = None;
        let target_pt = match (config.x, config.y) {
            (Some(x), Some(y)) => POINT { x, y },
            _ => {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    POINT {
                        x: config.x.unwrap_or(pt.x),
                        y: config.y.unwrap_or(pt.y),
                    }
                } else {
                    POINT {
                        x: config.x.unwrap_or(0),
                        y: config.y.unwrap_or(0),
                    }
                }
            }
        };
        let hmon = MonitorFromPoint(target_pt, MONITOR_DEFAULTTONEAREST);
        if !hmon.is_invalid() {
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                work_rect = Some(mi.rcWork);
            }
            let mut dpi_x = 0u32;
            let mut dpi_y = 0u32;
            if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
                && dpi_x >= 96
            {
                dpi = dpi_x;
            }
        }
        let (init_x, init_y, init_w, init_h) = initial_bounds(&config, dpi, work_rect);

        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            style,
            init_x,
            init_y,
            init_w,
            init_h,
            None,
            None,
            Some(hinstance.into()),
            Some(state_ptr as *const c_void),
        )?;

        let _ = SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(icon_big.0 as isize)),
        );
        let _ = SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(icon_sm.0 as isize)),
        );

        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_APP_ACTIVATE_INSTANCE, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_APP_CHECK_UPDATE, MSGFLT_ALLOW, None);
        let margins = MARGINS {
            cxLeftWidth: 1,
            cxRightWidth: 1,
            cyTopHeight: 1,
            cyBottomHeight: 1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if config.start_minimized && state.tray_icon && !state.tray_added.get() {
            let _ = ShowWindow(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE,
            );
        } else if config.start_minimized && !state.tray_icon {
            let _ = ShowWindow(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINIMIZED,
            );
        } else if !config.start_minimized {
            let _ = ShowWindow(
                hwnd,
                if config.maximized {
                    SW_SHOWMAXIMIZED
                } else {
                    SW_SHOW
                },
            );
        }

        let mut msg = MSG::default();
        loop {
            match dispatch_message_status(GetMessageW(&mut msg, None, 0, 0).0) {
                Ok(false) => break,
                Ok(true) => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                Err(()) => {
                    let error = GetLastError();
                    if DestroyWindow(hwnd).is_err() {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    }
                    return Err(error.into());
                }
            }
        }
    }
    Ok(())
}

unsafe extern "system" fn wnd_proc<H: WindowHandler>(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        // SAFETY: Win32 passes a valid CREATESTRUCTW pointer in lparam during WM_CREATE.
        let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let state_ptr = cs.lpCreateParams as *mut WindowState<H>;
        // SAFETY: run_window owns the boxed state until all message loops return.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
            if let Some(state) = state_ptr.as_ref() {
                let dpi = GetDpiForWindow(hwnd);
                let resolved_dpi = if dpi == 0 { 96 } else { dpi };
                state.dpi.set(resolved_dpi);
                if state.tray_icon {
                    reconcile_tray(hwnd, state, TrayEvent::Initial);
                }
                let message = taskbar_created_message();
                if message != 0 {
                    let _ = ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, None);
                }
                DragAcceptFiles(hwnd, true);
                state.with_handler(hwnd, |handler| handler.on_create(hwnd, resolved_dpi));
            }
        }
        return LRESULT(0);
    }

    // SAFETY: GWLP_USERDATA holds the WindowState pointer from WM_CREATE until WM_DESTROY.
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState<H> };
    // SAFETY: state_ptr is null before WM_CREATE / after WM_DESTROY, otherwise valid on the UI thread;
    // using a shared reference with RefCell<H> prevents aliasing &mut UB across nested modal loops.
    let Some(state) = (unsafe { state_ptr.as_ref() }) else {
        // SAFETY: No WindowState attached yet or already destroyed; forward to DefWindowProcW.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    if msg != 0 && msg == taskbar_created_message() {
        if state.tray_icon {
            reconcile_tray(hwnd, state, TrayEvent::ShellRestart);
        }
        state.flush_deferred(hwnd);
        return LRESULT(0);
    }

    match msg {
        windows::Win32::UI::WindowsAndMessaging::WM_GETOBJECT => {
            // The accessibility provider accepts only its root object ID.
            // Reentrant or unrelated requests retain normal Win32 semantics.
            if let Some(value) = state
                .try_with_handler(|handler| handler.on_get_object(hwnd, wparam, lparam))
                .flatten()
            {
                value
            } else {
                // SAFETY: forward the original parameters to the system provider.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_NCCALCSIZE => {
            // SAFETY: hwnd is valid; when wparam != 0 Win32 passes a valid NCCALCSIZE_PARAMS pointer.
            if wparam.0 != 0 && unsafe { IsZoomed(hwnd).as_bool() } {
                // SAFETY: wparam != 0 guarantees lparam points to a valid NCCALCSIZE_PARAMS struct.
                let params = unsafe { &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS) };
                // SAFETY: params.rgrc[0] is a valid RECT initialized by Win32.
                let hmon = unsafe { MonitorFromRect(&params.rgrc[0], MONITOR_DEFAULTTONEAREST) };
                if !hmon.is_invalid() {
                    let mut mi = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    // SAFETY: mi.cbSize is initialized above.
                    if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
                        params.rgrc[0] = clamp_maximized_client_rect(params.rgrc[0], mi.rcWork);
                    }
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_GETMINMAXINFO => {
            // SAFETY: Win32 passes a valid MINMAXINFO pointer in lparam for WM_GETMINMAXINFO.
            let mmi = unsafe {
                &mut *(lparam.0 as *mut windows::Win32::UI::WindowsAndMessaging::MINMAXINFO)
            };
            let scale = state.dpi.get().max(96) as f32 / 96.0;
            mmi.ptMinTrackSize.x = (state.min_width as f32 * scale).round() as i32;
            mmi.ptMinTrackSize.y = (state.min_height as f32 * scale).round() as i32;
            // SAFETY: hwnd is a valid window handle and mi.cbSize is initialized.
            unsafe {
                let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                if !hmon.is_invalid() {
                    let mut mi = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                        let (max_pos, max_size) = compute_maximized_minmax(mi.rcMonitor, mi.rcWork);
                        mmi.ptMaxPosition = max_pos;
                        mmi.ptMaxSize = max_size;
                    }
                }
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let mut rect = RECT::default();
            // SAFETY: hwnd is valid and pt/rect are stack-allocated Win32 structs.
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
                let _ = GetClientRect(hwnd, &mut rect);
            }
            let border = ((6.0 * state.dpi.get() as f32) / 96.0).round() as i32;
            // SAFETY: hwnd is a valid window handle on the UI thread.
            let maximized = unsafe { IsZoomed(hwnd).as_bool() };

            if !maximized {
                let left = pt.x < border;
                let right = pt.x >= rect.right - border;
                let top = pt.y < border;
                let bottom = pt.y >= rect.bottom - border;
                let hit = match (left, right, top, bottom) {
                    (true, _, true, _) => Some(HTTOPLEFT),
                    (_, true, true, _) => Some(HTTOPRIGHT),
                    (true, _, _, true) => Some(HTBOTTOMLEFT),
                    (_, true, _, true) => Some(HTBOTTOMRIGHT),
                    (true, _, _, _) => Some(HTLEFT),
                    (_, true, _, _) => Some(HTRIGHT),
                    (_, _, true, _) => Some(HTTOP),
                    (_, _, _, true) => Some(HTBOTTOM),
                    _ => None,
                };
                if let Some(h) = hit {
                    return LRESULT(h as isize);
                }
            }

            let scale = state.dpi.get() as f32 / 96.0;
            if state
                .handler
                .try_borrow()
                .is_ok_and(|h| h.is_drag_region(pt.x as f32 / scale, pt.y as f32 / scale))
            {
                LRESULT(HTCAPTION as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_SIZE => {
            // SAFETY: defer cleanup until ShowWindow and any active handler have returned.
            unsafe {
                let hidden =
                    wparam.0 == SIZE_MINIMIZED as usize || !IsWindowVisible(hwnd).as_bool();
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_APP_VISIBILITY,
                    WPARAM(hidden as usize),
                    LPARAM(0),
                );
            }
            if wparam.0 != SIZE_MINIMIZED as usize {
                let width = (lparam.0 & 0xFFFF) as u32;
                let height = ((lparam.0 >> 16) & 0xFFFF) as u32;
                // SAFETY: hwnd is a valid window handle on the UI thread.
                let live_dpi = unsafe { GetDpiForWindow(hwnd) };
                let resolved_dpi = if live_dpi >= 96 {
                    live_dpi
                } else {
                    state.dpi.get().max(96)
                };
                state.dpi.set(resolved_dpi);
                if width > 0 && height > 0 {
                    state.deferred_size.set(Some((width, height, resolved_dpi)));
                    state.flush_deferred(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW => {
            // SAFETY: hwnd owns this message queue; cleanup runs after ShowWindow returns.
            unsafe {
                let hidden = wparam.0 == 0 || IsIconic(hwnd).as_bool();
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_APP_VISIBILITY,
                    WPARAM(hidden as usize),
                    LPARAM(0),
                );
            }
            LRESULT(0)
        }
        WM_APP_VISIBILITY => {
            state.deferred_hidden.set(Some(wparam.0 != 0));
            state.flush_deferred(hwnd);
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            if msg != WM_SETTINGCHANGE
                || wparam.0 as u32 == SPI_SETHIGHCONTRAST.0
                || lparam.0 == 0
                || is_immersive_color_set_lparam(lparam)
            {
                state.with_handler(hwnd, |handler| handler.on_system_theme_changed(hwnd));
            }
            // SAFETY: Allow default Win32 processing for setting changes.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            let resolved_dpi = if dpi == 0 { 96 } else { dpi };
            state.dpi.set(resolved_dpi);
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
                let mut rc = RECT::default();
                if GetClientRect(hwnd, &mut rc).is_ok() {
                    let cw = (rc.right - rc.left).max(0) as u32;
                    let ch = (rc.bottom - rc.top).max(0) as u32;
                    if cw > 0 && ch > 0 {
                        state.deferred_size.set(Some((cw, ch, resolved_dpi)));
                    }
                }
            }
            state.flush_deferred(hwnd);
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            if let Ok(handler) = state.handler.try_borrow()
                && let Some((lx, ly)) = handler.ime_position()
            {
                let dpi = state.dpi.get();
                update_ime_candidate_pos(hwnd, dip_to_physical(lx, dpi), dip_to_physical(ly, dpi));
            }
            // SAFETY: Standard Win32 IME default processing after positioning the candidate window.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: hwnd is a valid window handle in WM_PAINT; BeginPaint/EndPaint are paired.
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            // SAFETY: only a visible, restored window needs a render target.
            if unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
                && state
                    .try_with_handler(|handler| handler.on_paint(hwnd))
                    .is_none()
            {
                state.deferred_repaint.set(true);
            }
            // SAFETY: ps was initialized by BeginPaint for hwnd above.
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            state.flush_deferred(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let dpi = state.dpi.get();
            let x = physical_to_dip((lparam.0 & 0xFFFF) as i16, dpi);
            let y = physical_to_dip(((lparam.0 >> 16) & 0xFFFF) as i16, dpi);
            state.with_handler(hwnd, |handler| handler.on_mouse_move(hwnd, x, y));
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let dpi = state.dpi.get();
            let x = physical_to_dip((lparam.0 & 0xFFFF) as i16, dpi);
            let y = physical_to_dip(((lparam.0 >> 16) & 0xFFFF) as i16, dpi);
            state.with_handler(hwnd, |handler| handler.on_mouse_down(hwnd, x, y));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let dpi = state.dpi.get();
            let x = physical_to_dip((lparam.0 & 0xFFFF) as i16, dpi);
            let y = physical_to_dip(((lparam.0 >> 16) & 0xFFFF) as i16, dpi);
            state.with_handler(hwnd, |handler| handler.on_mouse_up(hwnd, x, y));
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let dpi = state.dpi.get();
            let x = physical_to_dip((lparam.0 & 0xFFFF) as i16, dpi);
            let y = physical_to_dip(((lparam.0 >> 16) & 0xFFFF) as i16, dpi);
            state.with_handler(hwnd, |handler| handler.on_mouse_right_up(hwnd, x, y));
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let dpi = state.dpi.get();
            let x = physical_to_dip((lparam.0 & 0xFFFF) as i16, dpi);
            let y = physical_to_dip(((lparam.0 >> 16) & 0xFFFF) as i16, dpi);
            state.with_handler(hwnd, |handler| handler.on_mouse_double_click(hwnd, x, y));
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == ANIM_TIMER_ID {
                // KillTimer can leave an already queued WM_TIMER behind.
                if ANIM_PERIOD_ACTIVE.load(Ordering::Relaxed)
                    && state
                        .try_with_handler(|handler| handler.on_timer(hwnd))
                        .is_none()
                {
                    state.deferred_anim_timer.set(true);
                }
            } else if wparam.0 == CARET_TIMER_ID {
                if state
                    .try_with_handler(|handler| handler.on_caret_timer(hwnd))
                    .is_none()
                {
                    state.deferred_caret_timer.set(true);
                }
            } else if wparam.0 == ICON_TIMER_ID {
                // SAFETY: this window owns the one-shot icon timer.
                unsafe {
                    let _ = KillTimer(Some(hwnd), ICON_TIMER_ID);
                }
                state.icon_pending.set(false);
                if state
                    .try_with_handler(|handler| handler.on_icon_ready(hwnd))
                    .is_none()
                {
                    state.deferred_icon_ready.set(true);
                }
            } else if state.tray_icon
                && wparam.0 == TRAY_RETRY_TIMER_ID
                && !state.tray_added.get()
                && state.tray_retry_attempts.get() < TRAY_RETRY_MAX_ATTEMPTS
            {
                reconcile_tray(hwnd, state, TrayEvent::Retry);
            }
            state.flush_deferred(hwnd);
            LRESULT(0)
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut c_void);
            // SAFETY: hdrop is a valid HDROP handle from WM_DROPFILES; DragFinish releases it.
            let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
            // SAFETY: both passes use the same live HDROP and the exact buffer size.
            let paths = dropped_paths(count, |i, buf| unsafe { DragQueryFileW(hdrop, i, buf) });
            // SAFETY: hdrop ownership ends here.
            unsafe {
                DragFinish(hdrop);
            }
            if let Some(paths) = paths {
                state.with_handler(hwnd, |handler| handler.on_files_dropped(hwnd, paths));
            } else {
                show_message_box("Velvet Light", "无法完整读取拖入路径，未处理任何文件", true);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16 as f32) / 120.0;
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            // SAFETY: hwnd is valid and pt is stack-allocated.
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let scale = state.dpi.get() as f32 / 96.0;
            state.with_handler(hwnd, |handler| {
                handler.on_mouse_wheel(hwnd, pt.x as f32 / scale, pt.y as f32 / scale, delta);
            });
            LRESULT(0)
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            state.with_handler(hwnd, |handler| handler.on_capture_lost(hwnd));
            LRESULT(0)
        }
        WM_SETFOCUS => {
            state.pending_surrogate.set(None);
            state.with_handler(hwnd, |handler| handler.on_focus_changed(hwnd, true));
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            state.pending_surrogate.set(None);
            state.with_handler(hwnd, |handler| handler.on_focus_changed(hwnd, false));
            LRESULT(0)
        }
        WM_HOTKEY
            if matches!(
                wparam.0 as i32,
                TOGGLE_WINDOW_HOTKEY_ID
                    | TOGGLE_PILL_HOTKEY_ID
                    | MEMORY_CLEAN_HOTKEY_ID
                    | HUNTER_HOTKEY_ID
            ) =>
        {
            if let Some(hotkey) =
                HotkeyConfig::new((lparam.0 & 0xFFFF) as u8, (lparam.0 >> 16) as u16)
            {
                state.queue_hotkey(wparam.0 as i32, hotkey);
                state.flush_deferred(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            // Ignore repeated activation while preserving WM_CHAR text input
            // and native Alt shortcuts. Bit 30 is the previous key state.
            if msg == WM_KEYDOWN && matches!(wparam.0, 13 | 32) && lparam.0 & (1 << 30) != 0 {
                return LRESULT(0);
            }
            let modifiers = key_modifiers();
            let mut consumed = false;
            state.with_handler(hwnd, |handler| {
                consumed = handler.on_shortcut_key(hwnd, wparam.0 as u16, modifiers);
                if !consumed && msg == WM_KEYDOWN {
                    handler.on_key_down(hwnd, wparam.0 as u16, modifiers & HotkeyConfig::CTRL != 0);
                }
            });
            if msg == WM_SYSKEYDOWN && !consumed {
                // SAFETY: Preserve native Alt shortcuts when no recorder consumes the key.
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            LRESULT(0)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            // SAFETY: GetKeyState checks current thread keyboard state for Ctrl.
            let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
            state.with_handler(hwnd, |handler| {
                handler.on_key_up(hwnd, wparam.0 as u16, ctrl);
            });
            LRESULT(0)
        }
        WM_CHAR => {
            let unit = wparam.0 as u32;
            if (0xD800..=0xDBFF).contains(&unit) {
                state.pending_surrogate.set(Some(unit as u16));
            } else if (0xDC00..=0xDFFF).contains(&unit) {
                if let Some(hi) = state.pending_surrogate.take() {
                    let cp = 0x10000 + (((hi as u32 - 0xD800) << 10) | (unit - 0xDC00));
                    if let Some(ch) = char::from_u32(cp) {
                        state.with_handler(hwnd, |handler| handler.on_char(hwnd, ch));
                    }
                }
            } else {
                state.pending_surrogate.set(None);
                if let Some(ch) = char::from_u32(unit) {
                    state.with_handler(hwnd, |handler| handler.on_char(hwnd, ch));
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                let mut pt = POINT::default();
                // SAFETY: hwnd is valid and pt is stack-allocated.
                unsafe {
                    if GetCursorPos(&mut pt).is_ok() {
                        let _ = ScreenToClient(hwnd, &mut pt);
                    }
                }
                let scale = state.dpi.get() as f32 / 96.0;
                let cursor = state.handler.try_borrow().map_or(CursorKind::Arrow, |h| {
                    h.cursor_at(pt.x as f32 / scale, pt.y as f32 / scale)
                });
                let cursor_id = match cursor {
                    CursorKind::Arrow => IDC_ARROW,
                    CursorKind::Hand => IDC_HAND,
                    CursorKind::IBeam => IDC_IBEAM,
                    CursorKind::SizeWE => IDC_SIZEWE,
                    CursorKind::Cross => IDC_CROSS,
                };
                // SAFETY: cursor_id is a standard system cursor resource ID.
                unsafe {
                    if let Ok(hcursor) = LoadCursorW(None, cursor_id) {
                        SetCursor(Some(hcursor));
                    }
                }
                return LRESULT(1);
            }
            // SAFETY: Standard Win32 default cursor handling for non-client areas.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_APP_SNAPSHOT => {
            if state
                .try_with_handler(|handler| handler.on_snapshot_ready(hwnd))
                .is_none()
            {
                state.deferred_snapshot.set(true);
            } else {
                state.flush_deferred(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_ICON_READY => {
            // SAFETY: coalesces completions on this window's UI thread.
            state.queue_icons(hwnd, || unsafe {
                SetTimer(Some(hwnd), ICON_TIMER_ID, 32, None) != 0
            });
            LRESULT(0)
        }
        WM_APP_ACTIVATE_INSTANCE => {
            if state.handler.try_borrow_mut().is_err() {
                state.deferred_activate.set(true);
                return LRESULT(1);
            }
            restore_from_tray(hwnd);
            invalidate(hwnd);
            LRESULT(1)
        }
        WM_APP_CHECK_UPDATE => {
            if state.handler.try_borrow_mut().is_err() {
                state.deferred_update_check.set(true);
                return LRESULT(0);
            }
            state.with_handler(hwnd, |handler| handler.on_update_check_requested(hwnd));
            LRESULT(0)
        }
        WM_APP_DEFERRED_INIT => {
            state.deferred_init.set(true);
            state.flush_deferred(hwnd);
            LRESULT(0)
        }
        WM_APP_TRAY => {
            // Legacy callbacks use the full LPARAM. The context-menu notification
            // can also arrive packed with the icon id in its high word.
            let event = lparam.0 as u16 as u32;
            match event {
                WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    if popup_menu::tray_left_activates(hwnd, event) {
                        restore_from_tray(hwnd);
                        invalidate(hwnd);
                    }
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    state.with_handler(hwnd, |handler| handler.on_tray_right_click(hwnd));
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if wparam.0 == FORCE_CLOSE_WPARAM {
                let menu_active = popup_menu::cancel_owner_menus(hwnd);
                if menu_active || state.handler.try_borrow_mut().is_err() {
                    state.deferred_close.set(true);
                    return LRESULT(0);
                }
            }
            let should_close = wparam.0 == FORCE_CLOSE_WPARAM
                || state
                    .try_with_handler(|handler| handler.on_close_requested(hwnd))
                    .unwrap_or(false);
            if should_close {
                state.deferred_close.set(false);
                state.try_with_handler(|handler| handler.on_window_destroying());
                // SAFETY: No handler or menu borrow is active; run_window retains the state through dispatch.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            } else {
                state.flush_deferred(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = set_memory_clean_hotkey(hwnd, None);
            LAST_TRAY_ICON.with(|last| last.set(None));
            if ANIM_PERIOD_ACTIVE.swap(false, Ordering::Relaxed) {
                // SAFETY: Balances the matching timeBeginPeriod(1) call when animation timer started.
                unsafe {
                    let _ = timeEndPeriod(1);
                }
            }
            REGISTERED_TRAY_WINDOW.with(|window| {
                if window.get() == Some(hwnd) {
                    window.set(None);
                }
            });
            if state.tray_added.get() {
                remove_tray_icon(hwnd);
            }
            // SAFETY: Detach the pointer; run_window retains ownership until dispatch has unwound.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // SAFETY: Standard Win32 default window procedure for unhandled messages.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
/// Returns true when a `WM_SETTINGCHANGE` `lparam` points to `"ImmersiveColorSet"` (zero allocations).
fn is_immersive_color_set_lparam(lparam: LPARAM) -> bool {
    const TARGET: &[u16] = &[
        b'I' as u16,
        b'm' as u16,
        b'm' as u16,
        b'e' as u16,
        b'r' as u16,
        b's' as u16,
        b'i' as u16,
        b'v' as u16,
        b'e' as u16,
        b'C' as u16,
        b'o' as u16,
        b'l' as u16,
        b'o' as u16,
        b'r' as u16,
        b'S' as u16,
        b'e' as u16,
        b't' as u16,
    ];
    if lparam.0 == 0 {
        return false;
    }
    let ptr = lparam.0 as *const u16;
    for (idx, &expected) in TARGET.iter().enumerate() {
        // SAFETY: Win32 passes a NUL-terminated UTF-16 string pointer in WM_SETTINGCHANGE lparam.
        let ch = unsafe { *ptr.add(idx) };
        if ch != expected {
            return false;
        }
    }
    // SAFETY: All 17 preceding code units matched non-NUL characters, so the next code unit is in-bounds.
    unsafe { *ptr.add(TARGET.len()) == 0 }
}

#[cfg(test)]
mod tray_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_window_dispatch_keeps_nested_events_and_limits_busy_work() {
        #[derive(Default)]
        struct Fake {
            sequence: Vec<i32>,
            overflow: usize,
            init: usize,
            shown: usize,
            hidden: usize,
            icons: usize,
        }
        impl WindowHandler for Fake {
            fn on_create(&mut self, _: HWND, _: u32) {}
            fn on_paint(&mut self, _: HWND) {}
            fn on_resize(&mut self, _: HWND, _: u32, _: u32) {}
            fn on_dpi_changed(&mut self, _: HWND, _: u32) {}
            fn on_mouse_move(&mut self, _: HWND, _: f32, _: f32) {}
            fn on_mouse_down(&mut self, _: HWND, _: f32, _: f32) {}
            fn on_mouse_up(&mut self, _: HWND, _: f32, _: f32) {}
            fn on_mouse_right_up(&mut self, _: HWND, _: f32, _: f32) {}
            fn on_mouse_double_click(&mut self, _: HWND, _: f32, _: f32) {}
            fn on_mouse_wheel(&mut self, _: HWND, _: f32, _: f32, _: f32) {}
            fn on_key_down(&mut self, _: HWND, _: u16, _: bool) {}
            fn on_char(&mut self, _: HWND, _: char) {}
            fn on_timer(&mut self, _: HWND) {}
            fn on_files_dropped(&mut self, _: HWND, _: Vec<String>) {}
            fn on_snapshot_ready(&mut self, _: HWND) {}
            fn on_hidden_to_tray(&mut self) {
                self.hidden += 1;
            }
            fn on_shown_from_tray(&mut self, _: HWND) {
                self.shown += 1;
            }
            fn is_drag_region(&self, _: f32, _: f32) -> bool {
                false
            }
            fn ime_position(&self) -> Option<(f32, f32)> {
                None
            }
            fn on_global_hotkey(&mut self, _: HWND, id: i32, _: HotkeyConfig) {
                self.sequence.push(id);
            }
            fn on_hotkey_overflow(&mut self, _: HWND) {
                self.overflow += 1;
            }
            fn on_deferred_init(&mut self, _: HWND) {
                self.init += 1;
            }
            fn on_icon_ready(&mut self, _: HWND) {
                self.icons += 1;
            }
        }
        let state = WindowState::new(Fake::default(), &WindowConfig::default());
        let hwnd = HWND::default();
        let key = HotkeyConfig::new(3, 0x4d).unwrap();
        let ids = [
            TOGGLE_WINDOW_HOTKEY_ID,
            TOGGLE_PILL_HOTKEY_ID,
            TOGGLE_PILL_HOTKEY_ID,
        ];
        state.with_handler(hwnd, |handler| {
            for id in ids {
                state.queue_hotkey(id, key);
            }
            state.deferred_hidden.set(Some(false));
            state.deferred_init.set(true);
            state.deferred_init.set(true);
            state.queue_icons(hwnd, || panic!("nested dispatch must defer"));
            state.flush_deferred(hwnd);
            assert!(handler.sequence.is_empty());
        });
        state.deferred_hidden.set(Some(false));
        state.flush_deferred(hwnd);
        assert_eq!(state.handler.borrow().sequence, ids);
        assert_eq!(state.handler.borrow().shown, 1);
        assert_eq!(state.handler.borrow().init, 1);
        state.deferred_hidden.set(Some(true));
        state.flush_deferred(hwnd);
        assert_eq!(state.handler.borrow().hidden, 1);
        state.queue_icons(hwnd, || false);
        assert!(!state.icon_pending.get());
        assert_eq!(state.handler.borrow().icons, 2);
        for _ in 0..35 {
            state.queue_hotkey(TOGGLE_WINDOW_HOTKEY_ID, key);
        }
        state.flush_deferred(hwnd);
        assert_eq!(state.handler.borrow().overflow, 1);
        assert_eq!(state.handler.borrow().sequence.len(), 35);
        assert_eq!(dispatch_message_status(1), Ok(true));
        assert_eq!(dispatch_message_status(-1), Err(()));
        assert_eq!(dispatch_message_status(0), Ok(false));
    }

    #[test]
    fn isolated_window_activation_requires_ack_and_dpi_is_applied_once() {
        let mut attempts = 0;
        assert!(activate_with_retry(
            || {
                attempts += 1;
                attempts == 3
            },
            || {}
        ));
        assert_eq!(attempts, 3);
        let mut delay = 0;
        assert!(!activate_with_retry(|| false, || delay += 1));
        assert_eq!(delay, 7);
        let monitor = RECT {
            left: 0,
            top: 0,
            right: 4000,
            bottom: 3000,
        };
        let work = RECT { top: 42, ..monitor };
        assert_eq!(placement_origin(monitor, work, monitor), (0, 42));
        for dpi in [96, 120, 144, 192] {
            let c = WindowConfig {
                x: Some(-2000),
                y: Some(-1000),
                width: 1100,
                height: 700,
                min_width: 320,
                min_height: 240,
                source_dpi: Some(dpi),
                ..Default::default()
            };
            assert_eq!(initial_bounds(&c, dpi, Some(work)), (0, 42, 1100, 700));
            let (_, _, w, h) = initial_bounds(&c, 96, Some(work));
            assert_eq!(w, ((1100 * 96 + dpi / 2) / dpi) as i32);
            assert_eq!(h, ((700 * 96 + dpi / 2) / dpi) as i32);
        }
        let small = RECT {
            left: -800,
            top: 24,
            right: 0,
            bottom: 480,
        };
        assert_eq!(
            initial_bounds(&WindowConfig::default(), 192, Some(small)),
            (-800, 24, 800, 456)
        );
    }

    #[test]
    fn isolated_window_file_picker_checks_full_paths_and_cancel() {
        let path = format!("{}😀.txt", "A".repeat(4096));
        let wide: Vec<u16> = path.encode_utf16().collect();
        let got = dropped_paths(2, |_, buf| {
            if let Some(buf) = buf {
                assert_eq!(buf.len(), wide.len() + 1);
                buf[..wide.len()].copy_from_slice(&wide);
                buf[wide.len()] = 0;
            }
            wide.len() as u32
        });
        assert_eq!(got, Some(vec![path.clone(), path]));
        assert!(dropped_paths(1, |_, buf| if buf.is_none() { 1024 } else { 1023 }).is_none());
        assert!(dropped_paths(1, |_, _| 32768).is_none());
        assert!(decode_dialog_path(&[0xd83d, 0]).is_none());
        assert!(dialog_failure(0).is_none());
        assert!(dialog_failure(0x3003).unwrap().contains("超限"));
        assert!(dialog_failure(0x1234).unwrap().contains("1234"));
    }

    #[test]
    fn isolated_clipboard_preparation_and_limits_are_loss_aware() {
        use std::cell::Cell;
        struct Fake<'a>(&'a Cell<u32>);
        impl Drop for Fake<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1)
            }
        }
        let drops = Cell::new(0);
        assert!(!publish_prepared::<Fake>(None, |_| panic!(
            "no open or clear on allocation failure"
        )));
        assert!(!publish_prepared(Some(Fake(&drops)), |_| false));
        assert_eq!(drops.get(), 1);
        assert!(publish_prepared(Some(Fake(&drops)), |_| true));
        assert_eq!(drops.get(), 1);
        let mut text = vec![65u16; 32767];
        text.extend([0xd83d, 0xde00]);
        assert_eq!(decode_clipboard(&text), ClipboardRead::TooLong);
        text[32768] = 0;
        assert_eq!(decode_clipboard(&text), ClipboardRead::Invalid);
        text[32767] = 66;
        assert!(matches!(decode_clipboard(&text),ClipboardRead::Text(t) if t.len()==32768));
    }

    #[test]
    fn isolated_tray_restart_retries_and_falls_back_without_shell_calls() {
        assert_eq!(
            tray_step(TrayEvent::Initial, 0, true, || panic!()),
            TrayStep::Registered
        );
        assert_eq!(
            tray_step(TrayEvent::ShellRestart, 120, false, || true),
            TrayStep::Retry(0)
        );
        assert_eq!(
            tray_step(TrayEvent::Retry, 0, false, || panic!()),
            TrayStep::Retry(1)
        );
        assert_eq!(
            tray_step(TrayEvent::Retry, 1, true, || panic!()),
            TrayStep::Registered
        );
        assert_eq!(
            tray_step(TrayEvent::ShellRestart, 0, false, || false),
            TrayStep::VisibleFallback
        );
        assert_eq!(
            tray_step(TrayEvent::Initial, 0, false, || false),
            TrayStep::VisibleFallback
        );
        assert_eq!(
            tray_step(TrayEvent::Retry, 119, false, || panic!()),
            TrayStep::VisibleFallback
        );
    }

    #[test]
    fn immersive_color_set_lparam_matches_exact_utf16_only() {
        let mut exact: Vec<u16> = "ImmersiveColorSet".encode_utf16().collect();
        exact.push(0);
        assert!(is_immersive_color_set_lparam(LPARAM(
            exact.as_ptr() as isize
        )));
        let mut prefix: Vec<u16> = "ImmersiveColorSetExtra".encode_utf16().collect();
        prefix.push(0);
        assert!(!is_immersive_color_set_lparam(LPARAM(
            prefix.as_ptr() as isize
        )));
        let mut other: Vec<u16> = "Environment".encode_utf16().collect();
        other.push(0);
        assert!(!is_immersive_color_set_lparam(LPARAM(
            other.as_ptr() as isize
        )));
        assert!(!is_immersive_color_set_lparam(LPARAM(0)));
    }

    #[test]
    fn explorer_restart_clears_tray_render_cache() -> windows_core::Result<()> {
        // SAFETY: STATIC is built in; this test owns the hidden window and its notification icon.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("Velt tray test"),
                WS_POPUP,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )?
        };
        let key = (
            0,
            TrayIconStyle::AppIcon,
            16,
            20,
            40,
            3,
            6,
            false,
            [0; TRAY_SPARK_SAMPLES],
            0,
        );
        LAST_TRAY_ICON.with(|last| last.set(Some(key)));
        assert!(taskbar_created_message() >= 0xC000);
        assert_eq!(taskbar_created_message(), taskbar_created_message());
        recover_tray_icon(hwnd);
        assert_eq!(LAST_TRAY_ICON.with(Cell::get), None);
        remove_tray_icon(hwnd);
        // SAFETY: the notification icon no longer refers to the owned test window.
        unsafe {
            DestroyWindow(hwnd)?;
        }
        Ok(())
    }

    #[test]
    fn window_class_reuse_rejects_a_different_procedure() -> windows_core::Result<()> {
        unsafe extern "system" fn first(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            // SAFETY: Forwards the original Win32 callback arguments.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        unsafe extern "system" fn second(_: HWND, _: u32, _: WPARAM, _: LPARAM) -> LRESULT {
            LRESULT(0)
        }
        // SAFETY: Static names and procedure addresses remain live; no window is created.
        unsafe {
            let mut class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                hInstance: GetModuleHandleW(None)?.into(),
                lpszClassName: w!("VeltClassIdentityTest"),
                lpfnWndProc: Some(first),
                ..Default::default()
            };
            register_window_class(&class)?;
            register_window_class(&class)?;
            class.lpfnWndProc = Some(second);
            assert!(register_window_class(&class).is_err());
            windows::Win32::UI::WindowsAndMessaging::UnregisterClassW(
                class.lpszClassName,
                Some(class.hInstance),
            )?;
        }
        Ok(())
    }

    use windows::Win32::UI::WindowsAndMessaging::GWLP_WNDPROC;

    #[test]
    fn reentrant_updates_and_forced_close_defer_until_menu_handler_returns()
    -> windows_core::Result<()> {
        struct ReentrantHandler {
            hotkeys: usize,
            viewport: (u32, u32),
            viewport_dpi: u32,
            tray_recreated: usize,
            snapshots: usize,
            timers: usize,
            active_borrows: usize,
            max_concurrent_borrows: usize,
        }
        impl WindowHandler for ReentrantHandler {
            fn on_tray_recreated(&mut self, _: HWND) {
                assert_eq!(LAST_TRAY_ICON.with(Cell::get), None);
                self.tray_recreated += 1;
            }
            fn on_memory_clean_hotkey(&mut self, hwnd: HWND, hotkey: HotkeyConfig) {
                // SAFETY: The test window remains live during dispatch.
                assert!(!unsafe { IsWindowVisible(hwnd).as_bool() });
                assert_eq!(hotkey, HotkeyConfig::new(3, 0x4D).unwrap());
                self.hotkeys += 1;
            }
            fn on_create(&mut self, _hwnd: HWND, _dpi: u32) {}
            fn on_resize(&mut self, _hwnd: HWND, width: u32, height: u32) {
                self.viewport = (width, height);
            }
            fn on_dpi_changed(&mut self, _hwnd: HWND, dpi: u32) {
                self.viewport_dpi = dpi;
            }
            fn on_paint(&mut self, _hwnd: HWND) {}
            fn is_drag_region(&self, _x: f32, _y: f32) -> bool {
                false
            }
            fn on_mouse_move(&mut self, _hwnd: HWND, _x: f32, _y: f32) {}
            fn on_mouse_down(&mut self, _hwnd: HWND, _x: f32, _y: f32) {}
            fn on_mouse_up(&mut self, _hwnd: HWND, _x: f32, _y: f32) {}
            fn on_mouse_right_up(&mut self, hwnd: HWND, _x: f32, _y: f32) {
                struct ClosingMenu(HWND);
                impl PopupMenuHandler for ClosingMenu {
                    fn on_menu_paint(&mut self, _: HWND, _: Option<(f32, f32)>, _: bool) {}
                    fn on_menu_size(&mut self, _: HWND, _: u32, _: u32) {
                        force_close_window(self.0);
                    }
                    fn on_menu_dpi_changed(&mut self, _: HWND, _: u32) {}
                    fn hit_test_command(&self, _: f32, _: f32) -> Option<usize> {
                        None
                    }
                }
                assert_eq!(
                    show_popup_menu(hwnd, 100.0, 100.0, false, ClosingMenu(hwnd)),
                    None
                );
                // SAFETY: Destruction must be deferred until this borrowed handler returns.
                assert_ne!(unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }, 0);
                self.snapshots += 1;
            }
            fn on_mouse_double_click(&mut self, _hwnd: HWND, _x: f32, _y: f32) {}
            fn on_mouse_wheel(&mut self, _hwnd: HWND, _x: f32, _y: f32, _delta: f32) {}
            fn on_key_down(&mut self, _hwnd: HWND, _vk: u16, _ctrl: bool) {}
            fn on_char(&mut self, _hwnd: HWND, _ch: char) {}
            fn on_files_dropped(&mut self, _hwnd: HWND, _paths: Vec<String>) {}
            fn on_hidden_to_tray(&mut self) {}
            fn ime_position(&self) -> Option<(f32, f32)> {
                None
            }
            fn on_snapshot_ready(&mut self, _hwnd: HWND) {
                self.active_borrows += 1;
                self.max_concurrent_borrows = self.max_concurrent_borrows.max(self.active_borrows);
                self.snapshots += 1;
                self.active_borrows -= 1;
            }
            fn on_timer(&mut self, _hwnd: HWND) {
                self.active_borrows += 1;
                self.max_concurrent_borrows = self.max_concurrent_borrows.max(self.active_borrows);
                self.timers += 1;
                self.active_borrows -= 1;
            }
            fn on_tray_right_click(&mut self, hwnd: HWND) {
                self.active_borrows += 1;
                self.max_concurrent_borrows = self.max_concurrent_borrows.max(self.active_borrows);
                ANIM_PERIOD_ACTIVE.store(true, Ordering::Relaxed);
                // Simulate nested modal message loop dispatching WM_APP_SNAPSHOT and WM_TIMER back to hwnd.
                remove_tray_icon(hwnd);
                // SAFETY: hwnd is a valid test window with WindowState attached in GWLP_USERDATA.
                unsafe {
                    SendMessageW(hwnd, taskbar_created_message(), None, None);
                    SendMessageW(
                        hwnd,
                        WM_HOTKEY,
                        Some(WPARAM(MEMORY_CLEAN_HOTKEY_ID as usize)),
                        Some(LPARAM((0x4D << 16) | 3)),
                    );
                    assert_eq!(self.hotkeys, 0);
                    let _ = SendMessageW(hwnd, WM_APP_SNAPSHOT, Some(WPARAM(0)), Some(LPARAM(0)));
                    let _ =
                        SendMessageW(hwnd, WM_TIMER, Some(WPARAM(ANIM_TIMER_ID)), Some(LPARAM(0)));
                }
                assert_eq!(self.snapshots, 0);
                assert_eq!(self.timers, 0);
                assert_eq!(self.tray_recreated, 2);
                self.active_borrows -= 1;
            }
        }

        // SAFETY: STATIC is a built-in window class; this test owns the hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("Velt reentrancy test"),
                WS_POPUP,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )?
        };
        let state = Box::new(WindowState {
            tray_icon: true,
            deferred_size: Cell::new(None),
            deferred_hotkey: RefCell::default(),
            hotkey_overflow: Cell::new(false),
            deferred_init: Cell::new(false),
            handler: RefCell::new(ReentrantHandler {
                hotkeys: 0,
                viewport: (0, 0),
                viewport_dpi: 0,
                tray_recreated: 0,
                snapshots: 0,
                timers: 0,
                active_borrows: 0,
                max_concurrent_borrows: 0,
            }),
            min_width: 100,
            min_height: 100,
            dpi: Cell::new(96),
            tray_added: Cell::new(false),
            tray_retry_attempts: Cell::new(0),
            resources_released: Cell::new(false),
            deferred_tray_recreated: Cell::new(false),
            pending_surrogate: Cell::new(None),
            icon_pending: Cell::new(false),
            size: Cell::new((0, 0, 0)),
            deferred_snapshot: Cell::new(false),
            deferred_icon_ready: Cell::new(false),
            deferred_anim_timer: Cell::new(false),
            deferred_caret_timer: Cell::new(false),
            deferred_repaint: Cell::new(false),
            deferred_activate: Cell::new(false),
            deferred_update_check: Cell::new(false),
            deferred_hidden: Cell::new(None),
            deferred_close: Cell::new(false),
        });
        let state_ptr = Box::into_raw(state);
        // SAFETY: Test owns the state until nested dispatch and deferred destruction both finish.
        unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_WNDPROC,
                wnd_proc::<ReentrantHandler> as *const () as isize,
            );
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
            let st = &*state_ptr;
            // WM_SIZE can arrive while a click or a modal handler still owns the app.
            for (width, height) in [(1920, 1080), (1240, 780), (2560, 1440), (1240, 780)] {
                st.with_handler(hwnd, |handler| {
                    let previous = handler.viewport;
                    SendMessageW(
                        hwnd,
                        WM_SIZE,
                        Some(WPARAM(0)),
                        Some(LPARAM((height << 16) | width)),
                    );
                    assert_eq!(handler.viewport, previous);
                    assert!(st.deferred_size.get().is_some());
                });
                assert_eq!(st.handler.borrow().viewport, (width as u32, height as u32));
                assert_eq!(st.handler.borrow().viewport_dpi, st.dpi.get());
                assert!(st.deferred_size.get().is_none());
            }
            st.with_handler(hwnd, |_| toggle_maximize_window(hwnd));
            let mut command = MSG::default();
            assert!(
                windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
                    &mut command,
                    Some(hwnd),
                    WM_SYSCOMMAND,
                    WM_SYSCOMMAND,
                    windows::Win32::UI::WindowsAndMessaging::PM_REMOVE,
                )
                .as_bool()
            );
            assert_eq!(command.wParam.0, SC_MAXIMIZE as usize);
            for _ in 0..2 {
                remove_tray_icon(hwnd);
                LAST_TRAY_ICON.with(|last| {
                    last.set(Some((
                        hwnd.0 as isize,
                        TrayIconStyle::AppIcon,
                        16,
                        0,
                        0,
                        0,
                        0,
                        false,
                        [0; TRAY_SPARK_SAMPLES],
                        0,
                    )))
                });
                SendMessageW(hwnd, taskbar_created_message(), None, None);
            }
            assert_eq!(st.handler.borrow().tray_recreated, 2);
            let _ = SendMessageW(
                hwnd,
                WM_APP_TRAY,
                Some(WPARAM(0)),
                Some(LPARAM(WM_RBUTTONUP as isize)),
            );
            ANIM_PERIOD_ACTIVE.store(false, Ordering::Relaxed);
            let st = &*state_ptr;
            let h = st.handler.borrow();
            assert_eq!(h.tray_recreated, 3);
            assert_eq!(h.max_concurrent_borrows, 1, "handler was never called");
            assert_eq!(h.snapshots, 1);
            assert_eq!(h.timers, 1);
            assert_eq!(h.hotkeys, 1);
            drop(h);
            let _ = SendMessageW(hwnd, WM_RBUTTONUP, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_eq!(st.handler.borrow().snapshots, 2);
            assert_ne!(GetWindowLongPtrW(hwnd, GWLP_USERDATA), 0);
            let mut message = MSG::default();
            use windows::Win32::UI::WindowsAndMessaging::{
                IsWindow, PM_REMOVE, PeekMessageW, WM_QUIT,
            };
            assert!(
                PeekMessageW(&mut message, Some(hwnd), WM_CLOSE, WM_CLOSE, PM_REMOVE).as_bool()
            );
            DispatchMessageW(&message);
            assert!(!IsWindow(Some(hwnd)).as_bool());
            while PeekMessageW(&mut message, None, WM_CLOSE, WM_CLOSE, PM_REMOVE).as_bool() {}
            let _ = PeekMessageW(&mut message, None, WM_QUIT, WM_QUIT, PM_REMOVE);
            drop(Box::from_raw(state_ptr));
        }
        Ok(())
    }

    #[test]
    fn center_in_work_area_primary_monitor() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        assert_eq!(center_in_work_area(work, 1240, 780), (340, 126));
    }

    #[test]
    fn center_in_work_area_secondary_monitors() {
        let left_monitor = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        assert_eq!(center_in_work_area(left_monitor, 1240, 780), (-1580, 130));

        let right_monitor = RECT {
            left: 1920,
            top: 120,
            right: 3840,
            bottom: 1160,
        };
        assert_eq!(center_in_work_area(right_monitor, 1240, 780), (2260, 250));
    }

    #[test]
    fn center_in_work_area_clamps_when_window_exceeds_work_area() {
        let small_work = RECT {
            left: 100,
            top: 48,
            right: 900,
            bottom: 648,
        };
        assert_eq!(center_in_work_area(small_work, 1240, 780), (100, 48));
    }

    #[test]
    fn maximized_minmax_respects_work_area_on_primary_and_secondary_monitors() {
        let primary_mon = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let primary_work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let (pos, size) = compute_maximized_minmax(primary_mon, primary_work);
        assert_eq!((pos.x, pos.y), (0, 0));
        assert_eq!((size.x, size.y), (1920, 1032));

        let left_top_taskbar_mon = RECT {
            left: -2560,
            top: 0,
            right: 0,
            bottom: 1440,
        };
        let left_top_taskbar_work = RECT {
            left: -2560,
            top: 48,
            right: -60,
            bottom: 1440,
        };
        let (pos2, size2) = compute_maximized_minmax(left_top_taskbar_mon, left_top_taskbar_work);
        assert_eq!((pos2.x, pos2.y), (0, 48));
        assert_eq!((size2.x, size2.y), (2500, 1392));
    }

    #[test]
    fn clamp_maximized_client_rect_trims_invisible_resize_frame() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let proposed_with_frame = RECT {
            left: -8,
            top: -8,
            right: 1928,
            bottom: 1040,
        };
        let clamped = clamp_maximized_client_rect(proposed_with_frame, work);
        assert_eq!(clamped.left, 0);
        assert_eq!(clamped.top, 0);
        assert_eq!(clamped.right, 1920);
        assert_eq!(clamped.bottom, 1032);
    }

    #[test]
    fn dpi_coordinate_conversions_round_trip_across_scales() {
        for dpi in [96u32, 120, 144, 192] {
            let dip = physical_to_dip(1500, dpi);
            let phys = dip_to_physical(dip, dpi);
            assert_eq!(phys, 1500);
        }
        assert!((physical_to_dip(144, 144) - 96.0).abs() < 0.01);
        assert!((physical_to_dip(192, 192) - 96.0).abs() < 0.01);
        assert!((physical_to_dip(120, 120) - 96.0).abs() < 0.01);
    }

    #[test]
    fn tray_spark_cache_uses_exact_twelve_sample_pixel_heights() {
        for size in [16, 32] {
            let mut history = [30.0; 24];
            let key = tray_spark_heights(size, 30.0, &history);
            let pixels =
                render_tray_icon_pixels(size, TrayIconStyle::Sparkline, 30.0, 0.0, &history);
            history[..12].fill(100.0);
            assert_eq!(key, tray_spark_heights(size, 30.0, &history));
            assert_eq!(
                pixels,
                render_tray_icon_pixels(size, TrayIconStyle::Sparkline, 30.0, 0.0, &history)
            );
            history[12] = 75.0;
            assert_ne!(key, tray_spark_heights(size, 30.0, &history));
            assert_ne!(
                pixels,
                render_tray_icon_pixels(size, TrayIconStyle::Sparkline, 30.0, 0.0, &history)
            );
            assert_eq!(
                tray_spark_heights(size, 50.0, &[]),
                tray_spark_heights(size, 0.0, &[50.0])
            );
            for value in [0.0, 5.0, 17.0, 51.0, 100.0] {
                let heights = tray_spark_heights(size, 30.0, &[value]);
                let image =
                    render_tray_icon_pixels(size, TrayIconStyle::Sparkline, 30.0, 0.0, &[value]);
                let scale = size / 16;
                for (column, height) in heights.into_iter().enumerate() {
                    let x = 2 * scale + column * scale;
                    let filled = (2 * scale..size - 2 * scale)
                        .filter(|&y| {
                            matches!(
                                image[y * size + x],
                                TRAY_COBALT_COLOR | TRAY_COBALT_SOFT_COLOR
                            )
                        })
                        .count();
                    assert_eq!(filled, usize::from(height));
                }
            }
        }
    }

    #[test]
    fn tray_bar_cache_matches_sixteen_and_thirty_two_pixel_rows() {
        assert_eq!(tray_bar_rows(16, 11.0), tray_bar_rows(16, 14.0));
        assert_ne!(tray_bar_rows(32, 11.0), tray_bar_rows(32, 14.0));
        for size in [16, 32] {
            for value in [0.0, 11.0, 14.0, 25.0, 62.5, 100.0] {
                let image = render_tray_icon_pixels(size, TrayIconStyle::Bar, value, value, &[]);
                let scale = size / 16;
                for (x, color) in [
                    (
                        3 * scale,
                        if value >= 80.0 {
                            TRAY_AMBER_COLOR
                        } else {
                            TRAY_COBALT_COLOR
                        },
                    ),
                    (9 * scale, 0xFF18_181B),
                ] {
                    let rows = (3 * scale..size - 3 * scale)
                        .filter(|&y| image[y * size + x] == color)
                        .count();
                    assert_eq!(rows as u32, tray_bar_rows(size, value));
                }
            }
        }
    }

    #[test]
    fn tray_icon_pixels_render_all_styles_and_amber_high_load() {
        let spark = [12.0, 25.0, 40.0, 62.0, 84.0];
        let p16 = render_tray_icon_pixels(16, TrayIconStyle::Sparkline, 84.0, 50.0, &spark);
        assert_eq!(p16.len(), 16 * 16);
        assert!(p16.contains(&TRAY_AMBER_COLOR));

        let p32 = render_tray_icon_pixels(32, TrayIconStyle::Sparkline, 35.0, 50.0, &[20.0, 35.0]);
        assert_eq!(p32.len(), 32 * 32);
        assert!(p32.contains(&TRAY_COBALT_COLOR));
        assert!(!p32.contains(&TRAY_AMBER_COLOR));

        let bar_hi = render_tray_icon_pixels(16, TrayIconStyle::Bar, 80.0, 40.0, &[]);
        assert!(bar_hi.contains(&TRAY_AMBER_COLOR));

        let num_hi = render_tray_icon_pixels(16, TrayIconStyle::Number, 92.0, 40.0, &[]);
        assert!(num_hi.contains(&TRAY_AMBER_COLOR));
        assert!(num_hi.contains(&0xFFFF_FFFF));
    }
}
