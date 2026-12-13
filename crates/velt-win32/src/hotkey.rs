//! Message-driven memory-clean shortcut registration.

use velt_core::HotkeyConfig;
use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, HWND};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_CONTROL,
    VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};

pub const TOGGLE_WINDOW_HOTKEY_ID: i32 = 0x564B;
pub const TOGGLE_PILL_HOTKEY_ID: i32 = 0x564C;
pub const MEMORY_CLEAN_HOTKEY_ID: i32 = 0x564D;
pub const HUNTER_HOTKEY_ID: i32 = 0x564E;

/// A known registration must be released successfully before rebinding.
pub fn release_registered_hotkey(hwnd: HWND, id: i32) -> Result<(), &'static str> {
    // SAFETY: called by the owning window thread for a tracked registration.
    unsafe {
        UnregisterHotKey(Some(hwnd), id).map_err(|_| "未能取消原快捷键，保持原配置")
    }
}

/// Replaces or disables a registered global shortcut on this window.
#[inline(never)]
pub fn set_global_hotkey(
    hwnd: HWND,
    id: i32,
    hotkey: Option<HotkeyConfig>,
) -> Result<(), &'static str> {
    // SAFETY: hwnd belongs to the calling UI thread; id is one of our reserved hotkey slots.
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), id);
    }
    register_free_hotkey(hwnd, id, hotkey)
}

pub fn register_free_hotkey(
    hwnd: HWND,
    id: i32,
    hotkey: Option<HotkeyConfig>,
) -> Result<(), &'static str> {
    // SAFETY: the caller has released the tracked binding on its own window.
    unsafe {
        if let Some(hotkey) = hotkey {
            RegisterHotKey(
                Some(hwnd),
                id,
                HOT_KEY_MODIFIERS(hotkey.modifiers() as u32) | MOD_NOREPEAT,
                hotkey.key() as u32,
            )
            .map_err(|error| {
                if error.code() == ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult() {
                    "快捷键已被其他程序占用，请换一组"
                } else {
                    "无法启用快捷键，请换一组重试"
                }
            })?;
        }
    }
    Ok(())
}

/// Replaces or disables this window's memory-clean shortcut. A failed replacement leaves it disabled.
#[inline(never)]
pub fn set_memory_clean_hotkey(
    hwnd: HWND,
    hotkey: Option<HotkeyConfig>,
) -> Result<(), &'static str> {
    set_global_hotkey(hwnd, MEMORY_CLEAN_HOTKEY_ID, hotkey)
}

pub(crate) fn key_modifiers() -> u8 {
    let down = |vk: u16| {
        // SAFETY: GetKeyState reads the calling thread's keyboard state without pointers.
        unsafe { GetKeyState(vk as i32) < 0 }
    };
    (u8::from(down(VK_MENU.0)) * HotkeyConfig::ALT)
        | (u8::from(down(VK_CONTROL.0)) * HotkeyConfig::CTRL)
        | (u8::from(down(VK_SHIFT.0)) * HotkeyConfig::SHIFT)
        | (u8::from(down(VK_LWIN.0) || down(VK_RWIN.0)) * HotkeyConfig::WIN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    use windows::core::w;

    #[test]
    fn register_conflict_replace_disable_and_release() -> windows::core::Result<()> {
        // SAFETY: STATIC is built in; both hidden windows are owned by this test.
        let (first, second) = unsafe {
            let create = || {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    None,
                    WS_POPUP,
                    0,
                    0,
                    100,
                    100,
                    None,
                    None,
                    None,
                    None,
                )
            };
            (create()?, create()?)
        };
        let available = |hwnd, except| {
            (0x70..=0x7A)
                .filter_map(|key| HotkeyConfig::new(7, key))
                .find(|candidate| {
                    Some(*candidate) != except
                        && set_memory_clean_hotkey(hwnd, Some(*candidate)).is_ok()
                })
        };
        let a = available(first, None).expect("one free test shortcut");
        assert!(set_memory_clean_hotkey(second, Some(a)).is_err());
        let b = available(first, Some(a)).expect("a second free test shortcut");
        assert!(set_memory_clean_hotkey(second, Some(a)).is_ok());
        assert!(set_memory_clean_hotkey(second, Some(b)).is_err());
        assert!(set_memory_clean_hotkey(first, None).is_ok());
        assert!(set_memory_clean_hotkey(second, Some(b)).is_ok());
        assert!(set_memory_clean_hotkey(second, None).is_ok());
        assert!(set_memory_clean_hotkey(first, Some(b)).is_ok());
        // SAFETY: No event handler borrows these test-owned windows.
        unsafe {
            DestroyWindow(first)?;
        }
        assert!(set_memory_clean_hotkey(second, Some(b)).is_ok());
        let _ = set_memory_clean_hotkey(second, None);
        // SAFETY: Registration has been released and the test owns second.
        unsafe {
            DestroyWindow(second)?;
        }
        Ok(())
    }
}
