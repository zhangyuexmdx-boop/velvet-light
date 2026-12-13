//! Compact shell, processor graphs, and warmed history allocation regressions.

use super::*;

fn performance_state(count: usize) -> AppState {
    let mut state = AppState::new();
    for second in 0..65 {
        state.apply_snapshot(Arc::new(velt_core::SystemSnapshot {
            timestamp_ms: second * 1000,
            summary: velt_core::SystemSummary {
                cpu_name: "Sample processor".into(),
                logical_cpus: count as u32,
                per_core_cpu: (0..count)
                    .map(|c| ((c * 7 + second as usize * 3) % 100) as f32)
                    .collect(),
                npus: vec![velt_core::NpuAdapterSample {
                    name: "Sample NPU".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            processes: Vec::new(),
            ports: Vec::new(),
        }));
    }
    state
}

#[test]
fn compact_performance_layout_and_all_resources_have_zero_allocation_frames()
-> Result<(), Box<dyn std::error::Error>> {
    for (w, h, dpi) in [(720, 480, 96), (960, 540, 96), (1440, 960, 192)] {
        with_render_window(w, h, |hwnd| {
            let mut ui = VeltUi::new(dpi)?;
            ui.resize(w as u32, h as u32, dpi);
            ui.set_render_preference(RenderPreference::Software);
            ui.set_active_tab(ActiveTab::Performance);
            let state = performance_state(8);
            for theme in [Theme::light()] {
                ui.theme = theme;
                for metric in [
                    PerfMetric::Cpu,
                    PerfMetric::Memory,
                    PerfMetric::Disk,
                    PerfMetric::Network,
                    PerfMetric::Gpu,
                ] {
                    ui.active_metric = metric;
                    ui.set_perf_compact(false);
                    assert_warmed_no_alloc(|| ui.paint(hwnd, &state));
                    let full = ui.perf_chart_rect;
                    assert!(full.w > 0.0);
                    if metric == PerfMetric::Cpu {
                        let title = &ui.perf_text.as_ref().unwrap().0;
                        assert!(title.contains("Sample processor") && title.contains("8 逻辑核心"));
                        for region in &ui.hit_regions {
                            if matches!(region.action, UiAction::SetCpuGrid(_)) {
                                assert!(region.rect.y >= HEADER_H + 74.0);
                                assert!(region.rect.y + region.rect.h <= full.y);
                            }
                        }
                    }
                    assert_eq!(
                        ui.double_click_at(full.x + 1.0, full.y + 1.0),
                        Some(DoubleClickAction::TogglePerfCompact)
                    );
                    assert_eq!(ui.hit_test(full.x + 1.0, full.y + 1.0), UiAction::None);
                    assert!(!ui.is_drag_region(full.x + 1.0, full.y + 1.0));
                    ui.set_perf_compact(true);
                    assert_warmed_no_alloc(|| ui.paint(hwnd, &state));
                    let compact = ui.perf_chart_rect;
                    let (sidebar, header, body) = ui.compute_shell_layout();
                    assert_eq!(sidebar.w, 0.0);
                    assert_eq!(header.x, 0.0);
                    assert_eq!(body.x, 0.0);
                    assert_eq!(body.w, ui.width);
                    assert_eq!(compact.x, 26.0);
                    assert!(compact.w > full.w);
                    assert_eq!(compact.y + compact.h, ui.height - 20.0);
                    assert!(ui.is_drag_region(200.0, 20.0));
                    assert_eq!(
                        ui.double_click_at(compact.x + 1.0, compact.y + 1.0),
                        Some(DoubleClickAction::TogglePerfCompact)
                    );
                    assert_eq!(ui.perf_nav_scroll.viewport.w, 0.0);
                    assert_eq!(ui.mem_comp_rect.w, 0.0);
                    assert_eq!(ui.search_rect.w, 0.0);
                    assert!(
                        ui.hit_regions
                            .iter()
                            .any(|r| r.action == UiAction::TogglePerfCompact)
                    );
                    assert!(!ui.hit_regions.iter().any(|r| matches!(
                        r.action,
                        UiAction::SelectTab(_)
                            | UiAction::SelectMetric(_)
                            | UiAction::FocusSearch
                            | UiAction::OpenRunModal
                            | UiAction::CleanSystemMemory
                            | UiAction::FlushDnsCache
                            | UiAction::SelectNetAdapter(_)
                    )));
                    ui.set_perf_compact(false);
                    ui.paint(hwnd, &state);
                    assert_eq!(ui.perf_chart_rect.x, full.x);
                    assert_eq!(ui.perf_chart_rect.w, full.w);
                }
            }
            ui.active_metric = PerfMetric::History;
            ui.set_perf_compact(true);
            assert!(!ui.perf_compact());
            ui.paint(hwnd, &state);
            assert!(
                !ui.dbl_regions
                    .iter()
                    .any(|r| r.action == DoubleClickAction::TogglePerfCompact)
            );
            ui.active_metric = PerfMetric::Cpu;
            ui.set_perf_compact(true);
            ui.set_active_tab(ActiveTab::Processes);
            assert!(!ui.perf_compact());
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn logical_processor_graphs_and_hover_have_zero_allocation_frames()
-> Result<(), Box<dyn std::error::Error>> {
    with_render_window(1440, 960, |hwnd| {
        let mut ui = VeltUi::new(192)?;
        ui.resize(1440, 960, 192);
        ui.set_render_preference(RenderPreference::Software);
        ui.set_active_tab(ActiveTab::Performance);
        ui.cpu_grid_mode = true;
        for count in [4, 6, 8, 12, 16, 24, 32, 64, 128] {
            let state = performance_state(count);
            for theme in [Theme::light()] {
                ui.theme = theme;
                for compact in [false, true] {
                    ui.set_perf_compact(compact);
                    assert_warmed_no_alloc(|| ui.paint(hwnd, &state));
                    assert!(ui.cpu_grid_mode);
                    assert_eq!(ui.painter.chart_revision(count + 2), Some(state.view_rev));
                    let r = ui.perf_chart_rect;
                    assert!(ui.update_hover(r.x + 14.0, r.y + 32.0));
                    assert_eq!(ui.cpu_grid.hit(r.x + 14.0, r.y + 32.0), Some(0));
                    assert_warmed_no_alloc(|| ui.paint(hwnd, &state));
                    assert!(ui.update_hover(0.0, 0.0));
                    assert_warmed_no_alloc(|| ui.paint(hwnd, &state));
                }
            }
        }
        Ok(())
    })
}

#[test]
fn per_core_history_updates_reuse_storage_without_allocating() {
    let mut state = AppState::new();
    let mut snapshots = Vec::new();
    for second in 0..70 {
        snapshots.push(Arc::new(velt_core::SystemSnapshot {
            timestamp_ms: second * 1000,
            summary: velt_core::SystemSummary {
                per_core_cpu: vec![second as f32; 128],
                ..Default::default()
            },
            processes: Vec::new(),
            ports: Vec::new(),
        }));
    }
    state.apply_snapshot(snapshots[0].clone());
    COUNT.with(|count| count.set(Some(0)));
    for snapshot in &snapshots[1..] {
        state.apply_snapshot(snapshot.clone());
    }
    let allocations = COUNT.with(|count| count.replace(None)).unwrap_or(0);
    assert_eq!(allocations, 0);
    assert_eq!(state.per_core_cpu_history.len(), 128);
    assert_eq!(state.per_core_cpu_history[127].len(), 60);
}
