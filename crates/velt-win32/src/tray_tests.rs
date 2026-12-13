//! Exercise the production tray notification route and popup HWND on a private,
//! non-input desktop. No Shell notification icon, global hotkeys or app startup.
use super::*;
use std::rc::Rc;
use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GW_OWNER, GWLP_WNDPROC, GetWindow, SW_SHOWMINNOACTIVE, WM_CONTEXTMENU,
};

#[derive(Clone, Copy, Debug)]
enum Gesture {
    Dismiss,
    ReleaseOnly,
    NestedRelease,
    MovedPress,
    Open,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Observation {
    painted: bool,
    owned: bool,
    visible: bool,
    iconic: bool,
    raised: bool,
}

struct Menu {
    main: HWND,
    cover: HWND,
    gesture: Gesture,
    seen: Rc<Cell<Observation>>,
    queued: bool,
}

impl PopupMenuHandler for Menu {
    fn on_menu_paint(&mut self, hwnd: HWND, _: Option<(f32, f32)>, _: bool) {
        // SAFETY: These windows belong to this test thread and remain live during paint.
        unsafe {
            self.seen.set(Observation {
                painted: IsWindowVisible(hwnd).as_bool(),
                owned: GetWindow(hwnd, GW_OWNER).ok() == Some(self.main),
                visible: IsWindowVisible(self.main).as_bool(),
                iconic: IsIconic(self.main).as_bool(),
                raised: GetWindow(self.cover, GW_HWNDPREV).ok() == Some(self.main),
            });
        }
    }
    fn on_menu_size(&mut self, hwnd: HWND, _: u32, _: u32) {
        if std::mem::replace(&mut self.queued, true) {
            return;
        }
        // SAFETY: Queue rather than dispatch while the handler is borrowed. An
        // unconditional dismissal also terminates the modal pump on a miss.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_PAINT, WPARAM(0), LPARAM(0));
            if matches!(self.gesture, Gesture::NestedRelease) {
                let _ = PostMessageW(
                    Some(self.main),
                    WM_APP_TRAY,
                    WPARAM(1),
                    LPARAM(WM_LBUTTONUP as isize),
                );
            }
            if matches!(self.gesture, Gesture::Open | Gesture::MovedPress) {
                let y = if matches!(self.gesture, Gesture::MovedPress) {
                    86
                } else {
                    2
                };
                let _ = PostMessageW(Some(hwnd), WM_LBUTTONDOWN, WPARAM(1), LPARAM(y << 16));
            }
            if matches!(
                self.gesture,
                Gesture::Open | Gesture::MovedPress | Gesture::ReleaseOnly
            ) {
                let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(2 << 16));
            }
            let _ = PostMessageW(Some(hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0));
        }
    }
    fn on_menu_dpi_changed(&mut self, _: HWND, _: u32) {}
    fn hit_test_command(&self, _: f32, y: f32) -> Option<usize> {
        Some(if y < 10.0 { 1 } else { 2 })
    }
}

struct Probe {
    cover: HWND,
    gesture: Gesture,
    seen: Rc<Cell<Observation>>,
    selected: Option<usize>,
}

impl WindowHandler for Probe {
    fn on_tray_right_click(&mut self, hwnd: HWND) {
        let menu = Menu {
            main: hwnd,
            cover: self.cover,
            gesture: self.gesture,
            seen: self.seen.clone(),
            queued: false,
        };
        self.selected = show_tray_popup_menu(hwnd, 180.0, 100.0, menu);
        if self.selected == Some(1) {
            toggle_main_window_visibility(hwnd);
        }
    }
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
    fn on_hidden_to_tray(&mut self) {}
    fn is_drag_region(&self, _: f32, _: f32) -> bool {
        false
    }
    fn ime_position(&self) -> Option<(f32, f32)> {
        None
    }
}

fn exercise() -> windows_core::Result<()> {
    // SAFETY: The STATIC windows are test-only and owned by this thread. Subclass
    // after creation, detach before destruction: no WM_CREATE/WM_DESTROY Shell calls.
    unsafe {
        let window = || {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("Velt tray test"),
                WS_POPUP | WS_MINIMIZEBOX,
                0,
                0,
                200,
                200,
                None,
                None,
                None,
                None,
            )
        };
        let main = window()?;
        let cover = window()?;
        let seen = Rc::new(Cell::new(Observation::default()));
        let state = Box::new(WindowState::new(
            Probe {
                cover,
                gesture: Gesture::Dismiss,
                seen: seen.clone(),
                selected: None,
            },
            &WindowConfig::default(),
        ));
        let old = SetWindowLongPtrW(main, GWLP_WNDPROC, wnd_proc::<Probe> as *const () as isize);
        assert_ne!(old, 0);
        SetWindowLongPtrW(
            main,
            GWLP_USERDATA,
            (&*state as *const WindowState<Probe>) as isize,
        );
        let notify = |event| {
            SendMessageW(
                main,
                WM_APP_TRAY,
                Some(WPARAM(1)),
                Some(LPARAM(event as isize)),
            );
        };
        let mut failures = Vec::new();
        for (mode, event, gesture) in [
            (SW_HIDE, WM_RBUTTONUP, Gesture::Dismiss),
            (SW_SHOWMINNOACTIVE, WM_RBUTTONUP, Gesture::Dismiss),
            (SW_SHOW, WM_RBUTTONUP, Gesture::Dismiss),
            (SW_HIDE, WM_CONTEXTMENU, Gesture::Dismiss),
            (SW_HIDE, WM_CONTEXTMENU | (1 << 16), Gesture::Dismiss),
            (SW_HIDE, WM_RBUTTONUP, Gesture::ReleaseOnly),
            (SW_HIDE, WM_RBUTTONUP, Gesture::MovedPress),
            (SW_HIDE, WM_RBUTTONUP, Gesture::NestedRelease),
            (SW_HIDE, WM_RBUTTONUP, Gesture::Open),
        ] {
            let _ = ShowWindow(main, SW_RESTORE);
            let _ = ShowWindow(main, mode);
            let _ = ShowWindow(cover, SW_SHOW);
            let _ = BringWindowToTop(cover);
            SetWindowPos(
                main,
                Some(cover),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )?;
            assert_ne!(GetWindow(cover, GW_HWNDPREV).ok(), Some(main));
            let expected = Observation {
                painted: true,
                owned: false,
                visible: IsWindowVisible(main).as_bool(),
                iconic: IsIconic(main).as_bool(),
                raised: false,
            };
            state.handler.borrow_mut().gesture = gesture;
            seen.set(Observation::default());
            notify(event);
            let opens = matches!(gesture, Gesture::Open);
            let visible = IsWindowVisible(main).as_bool();
            let cmd = state.handler.borrow().selected;
            let raised = GetWindow(cover, GW_HWNDPREV).ok() == Some(main);
            if seen.get() != expected
                || visible != (opens || expected.visible)
                || IsIconic(main).as_bool() != expected.iconic
                || cmd != opens.then_some(1)
                || (raised && !opens)
            {
                failures.push((expected, event, gesture, seen.get(), cmd, visible, raised));
            }
        }
        for event in [WM_LBUTTONUP, WM_LBUTTONDBLCLK] {
            let _ = ShowWindow(main, SW_HIDE);
            notify(event);
            assert!(IsWindowVisible(main).as_bool() && !IsIconic(main).as_bool());
        }
        SetWindowLongPtrW(main, GWLP_WNDPROC, old);
        SetWindowLongPtrW(main, GWLP_USERDATA, 0);
        DestroyWindow(main)?;
        DestroyWindow(cover)?;
        assert!(
            failures.is_empty(),
            "expected/event/gesture/during/cmd/visible/raised: {failures:?}"
        );
    }
    Ok(())
}

#[test]
fn isolated_tray_menu_preserves_main_until_explicit_open() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateDesktopW(
            name: *const u16,
            device: *const u16,
            mode: *const c_void,
            flags: u32,
            access: u32,
            sa: *const c_void,
        ) -> isize;
        fn SetThreadDesktop(desktop: isize) -> i32;
        fn CloseDesktop(desktop: isize) -> i32;
    }
    let name = to_wide(&format!("VeltTrayTest{}", std::process::id()));
    // SAFETY: Name is terminated, optional arguments null. The new thread
    // binds before creating any windows; the input desktop is never switched.
    unsafe {
        let desktop = CreateDesktopW(
            name.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0xc3,
            std::ptr::null(),
        );
        assert_ne!(desktop, 0, "{}", std::io::Error::last_os_error());
        let result = std::thread::spawn(move || {
            assert_ne!(
                SetThreadDesktop(desktop),
                0,
                "{}",
                std::io::Error::last_os_error()
            );
            exercise().unwrap();
        })
        .join();
        assert_ne!(CloseDesktop(desktop), 0);
        result.unwrap();
    }
}
