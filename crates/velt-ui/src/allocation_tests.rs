use super::*;

fn watch_process() -> velt_core::ProcessSample {
    velt_core::ProcessSample {
        pid: 4000,
        ppid: 0,
        name: "sample.exe".into(),
        group: velt_core::ProcessGroup::App,
        cpu_percent: 0.0,
        private_working_set: 0,
        working_set_size: 0,
        disk_bytes_per_sec: 0,
        net_bps: 0,
        threads: 1,
        handles: 1,
        priority_base: 8,
        is_suspended: false,
        session_id: 1,
        commit_bytes: 0,
        kernel_percent: 0.0,
        user_percent: 0.0,
        read_total_bytes: 0,
        write_total_bytes: 0,
        create_time: 100,
        exe_path: r"C:\Apps\sample.exe".into(),
        file_description: "".into(),
        window_title: String::new(),
        subprocess_role: String::new(),
        semantic_tag: String::new(),
        user: "USER".into(),
        arch: "x64".into(),
        integrity: "中".into(),
        is_efficiency_mode: false,
        is_hung: false,
        has_visible_window: false,
        category: velt_core::ProcessCategory::App,
        gpu_percent: 0.0,
        context_switches: 0,
        hard_faults: 0,
        paged_pool_bytes: 0,
        non_paged_pool_bytes: 0,
        gpu_dedicated_bytes: 0,
        gpu_shared_bytes: 0,
        command_line: "".into(),
        file_version: "".into(),
    }
}

#[path = "anomaly_allocation_tests.rs"]
mod anomaly_allocation_tests;
#[path = "performance_allocation_tests.rs"]
mod performance_allocation_tests;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static COUNT: Cell<Option<usize>> = const { Cell::new(None) };
}

struct CountingAllocator;

// SAFETY: allocation and deallocation are delegated to System with unchanged layouts.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = COUNT.try_with(|count| {
            if let Some(n) = count.get() {
                count.set(Some(n + 1));
            }
        });
        // SAFETY: forwards the allocator contract unchanged.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: ptr and layout originate from this allocator's System allocation.
        unsafe {
            System.dealloc(ptr, layout);
        }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let _ = COUNT.try_with(|count| {
            if let Some(n) = count.get() {
                count.set(Some(n + 1));
            }
        });
        // SAFETY: forwards the allocator contract unchanged.
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn with_render_window(
    width: i32,
    height: i32,
    test: impl FnOnce(HWND) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    // SAFETY: STATIC is built in; this test owns the hidden window until rendering finishes.
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            windows::core::w!("STATIC"),
            windows::core::w!("Velt regression"),
            WS_POPUP,
            0,
            0,
            width,
            height,
            None,
            None,
            None,
            None,
        )?
    };
    let result = test(hwnd);
    // SAFETY: the test closure has finished using its owned window.
    unsafe {
        DestroyWindow(hwnd)?;
    }
    result
}

fn assert_warmed_no_alloc(mut paint: impl FnMut()) {
    paint();
    paint();
    COUNT.with(|count| count.set(Some(0)));
    for _ in 0..3 {
        paint();
    }
    let allocations = COUNT.with(|count| count.replace(None)).unwrap_or(0);
    assert_eq!(
        allocations, 0,
        "warmed rendering must reuse Rust heap storage"
    );
}

#[test]
fn settings_pages_reflow_and_scroll_without_allocating_or_overlapping()
-> Result<(), Box<dyn std::error::Error>> {
    for (width, height, dpi) in [(720, 480, 96), (992, 624, 144), (1240, 780, 192)] {
        let scale = dpi as f32 / 96.0;
        let (w, h) = (
            (width as f32 * scale) as i32,
            (height as f32 * scale) as i32,
        );
        with_render_window(w, h, |hwnd| {
            let mut ui = VeltUi::new_with_font_scale(dpi, 110)?;
            ui.set_render_preference(RenderPreference::Software);
            ui.resize(w as u32, h as u32, dpi);
            ui.set_active_tab(ActiveTab::Settings);
            ui.floating_pill_enabled = true;
            ui.leak_ignored_processes = vec!["程序名称很长的示例.exe".into(), "example.exe".into()];
            let state = AppState::new();
            for theme in [Theme::light()] {
                ui.theme = theme;
                for category in 0..tabs::settings::SETTINGS_CATEGORIES.len() {
                    ui.set_settings_category(category);
                    ui.paint(hwnd, &state);
                    for fraction in [0.0, 0.5, 1.0] {
                        ui.list_scroll.offset = ui.list_scroll.max_scroll() * fraction;
                        ui.list_scroll.target = ui.list_scroll.offset;
                        assert_warmed_no_alloc(|| ui.paint(hwnd, &state));
                        for (i, a) in ui.hit_regions.iter().enumerate() {
                            for b in ui.hit_regions.iter().skip(i + 1) {
                                let (a_rect, b_rect) = (a.rect, b.rect);
                                assert!(
                                    a_rect.x + a_rect.w <= b_rect.x + 0.01
                                        || b_rect.x + b_rect.w <= a_rect.x + 0.01
                                        || a_rect.y + a_rect.h <= b_rect.y + 0.01
                                        || b_rect.y + b_rect.h <= a_rect.y + 0.01,
                                    "{width}x{height}@{dpi}, page {category}: {:?} overlaps {:?}",
                                    a.action,
                                    b.action
                                );
                            }
                        }
                        let viewport = ui.list_scroll.viewport;
                        let expected_width = (viewport.w - 48.0).clamp(260.0, 820.0);
                        let left = (viewport.x + (viewport.w - expected_width) * 0.5).floor();
                        let right = left + expected_width;
                        let bounds = ui.settings_row_bounds.borrow();
                        assert!(!bounds.is_empty());
                        assert!(bounds.iter().any(|row| row.x == left));
                        for row in bounds.iter() {
                            assert!(
                                row.x >= left - 0.01 && row.x + row.w <= right + 0.01,
                                "{width}x{height}@{dpi}, page {category}: row {:?} outside [{left}, {right}]",
                                row
                            );
                        }
                        for hit in &ui.hit_regions {
                            if hit.rect.y >= viewport.y {
                                assert!(hit.rect.y + hit.rect.h <= viewport.y + viewport.h + 0.01);
                            }
                        }
                    }
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn ui_display_defaults_match_persisted_settings() -> Result<(), Box<dyn std::error::Error>> {
    let ui = VeltUi::new(96)?;
    let defaults = velt_core::VeltSettings::default();
    assert_eq!(ui.show_col_gpu, defaults.proc_col_gpu);
    assert_eq!(ui.show_col_net, defaults.proc_col_net);
    assert_eq!(ui.tray_icon_style, defaults.tray_icon_style);
    Ok(())
}
