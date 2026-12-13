//! Unified anomaly sampling, rendering, and navigation regressions.

use super::*;
use velt_core::{ProcessKey, RuleAction, WatchdogRule};
use velt_state::{AnomalyDetector, AnomalyKind, AnomalyPhase, AnomalyTransition};

const MB: u64 = 1024 * 1024;

fn memory_rule() -> WatchdogRule {
    WatchdogRule {
        id: 77,
        process_pattern: "SAMPLE.EXE".into(),
        action: RuleAction::MemoryAlertMb(80),
        enabled: true,
    }
}

#[test]
fn anomaly_sampling_and_transitions_reuse_all_storage() {
    let mut detector = AnomalyDetector::new();
    let mut p = watch_process();
    p.cpu_percent = 90.0;
    p.is_hung = true;
    detector.set_rules(&[memory_rule()]);
    detector.update(std::slice::from_ref(&p), 0);
    COUNT.with(|c| c.set(Some(0)));
    for t in 1..=240 {
        p.commit_bytes = (100 + t * 5) * MB;
        p.handles = 1000 + t as u32 * 40;
        detector.update(std::slice::from_ref(&p), t * 1000);
    }
    let count = COUNT.with(|c| c.replace(None)).unwrap_or(0);
    assert_eq!(count, 0);
    assert_eq!(detector.alerts().len(), 5);
    assert_eq!(detector.active_process_count(), 1);
}

fn anomalous_state() -> AppState {
    let mut state = AppState::new();
    let mut p = watch_process();
    p.cpu_percent = 90.0;
    p.is_hung = true;
    state.leak_detector.set_rules(&[memory_rule()]);
    for t in 0..=90 {
        p.commit_bytes = (100 + t * 5) * MB;
        p.handles = 1000 + t as u32 * 40;
        let mut healthy = p.clone();
        healthy.pid += 1;
        healthy.cpu_percent = 0.0;
        healthy.is_hung = false;
        healthy.commit_bytes = MB;
        healthy.handles = 10;
        state.apply_snapshot(Arc::new(velt_core::SystemSnapshot {
            timestamp_ms: t * 1000,
            summary: Default::default(),
            processes: vec![p.clone(), healthy],
            ports: vec![],
        }));
    }
    state
}

#[test]
fn each_diagnosis_offers_only_appropriate_actions() {
    let state = anomalous_state();
    let p = &state.latest.as_ref().unwrap().processes[0];
    let row = velt_state::ProcessRow::from(p);
    for alert in state.leak_alerts() {
        let (_, action) = crate::tabs::processes::anomaly_suggestion(alert, &row);
        assert_eq!(
            matches!(action, UiAction::EmptyWorkingSetPid(..)),
            alert.kind.is_memory()
        );
        if alert.kind == AnomalyKind::Hung {
            assert_eq!(action, UiAction::RevealAnomaly(ProcessKey::from(p)));
        }
    }
    assert_eq!(row.status_label(), Some("无响应"));
}

#[test]
fn anomaly_toasts_preserve_instance_targets_across_ordinary_messages() -> windows_core::Result<()> {
    let mut ui = VeltUi::new(96)?;
    let mut state = anomalous_state();
    let event = std::iter::from_fn(|| state.leak_detector.pop_event())
        .find(|e| e.transition == AnomalyTransition::Activated)
        .unwrap();
    ui.queue_anomaly_alert(event);
    assert_eq!(
        ui.toast_target,
        Some((event.anomaly.key, event.anomaly.kind))
    );
    ui.show_toast("已保存");
    assert_eq!(ui.toast_target, None);
    ui.toast_hold_ticks = 0;
    ui.toast_alpha = 0.0;
    ui.tick_animations(&state);
    assert_eq!(
        ui.toast_target,
        Some((event.anomaly.key, event.anomaly.kind))
    );
    ui.dismiss_anomaly_notifications(event.anomaly.key);
    assert!(ui.status_toast.is_none());
    assert!(ui.pending_alerts.is_empty());
    assert_eq!(event.anomaly.phase, AnomalyPhase::Active);
    ui.queue_anomaly_alert(event);
    let mut recovered = state.latest.as_ref().unwrap().processes[0].clone();
    recovered.commit_bytes = MB;
    recovered.handles = 10;
    recovered.is_hung = false;
    for t in 91..=107 {
        state
            .leak_detector
            .update(std::slice::from_ref(&recovered), t * 1000);
    }
    assert_eq!(state.leak_alerts().len(), 1);
    assert_eq!(state.leak_alerts()[0].kind, AnomalyKind::Cpu);
    ui.sync_anomaly_notifications(&state.leak_detector);
    assert!(ui.toast_target.is_none());
    Ok(())
}

#[test]
fn toast_hit_target_and_frozen_filter_follow_live_anomalies()
-> Result<(), Box<dyn std::error::Error>> {
    with_render_window(1240, 780, |hwnd| {
        let mut ui = VeltUi::new(96)?;
        ui.set_render_preference(RenderPreference::Software);
        ui.resize(1240, 780, 96);
        let mut state = anomalous_state();
        state.leak_filter_only = true;
        state.paused = true;
        let event = std::iter::from_fn(|| state.leak_detector.pop_event())
            .find(|e| e.transition == AnomalyTransition::Activated)
            .unwrap();
        ui.queue_anomaly_alert(event);
        assert_warmed_no_alloc(|| ui.paint(hwnd, &state));
        let rect = ui
            .hit_regions
            .iter()
            .find(|h| h.action == UiAction::RevealAnomaly(event.anomaly.key))
            .unwrap()
            .rect;
        assert_eq!(
            ui.hit_test(rect.x + 4.0, rect.y + 4.0),
            UiAction::RevealAnomaly(event.anomaly.key)
        );
        assert!(
            ui.cached_proc_items
                .iter()
                .any(|i| i.category_header.is_none())
        );
        let displayed = state.latest.as_ref().unwrap().clone();
        state.apply_snapshot(Arc::new(velt_core::SystemSnapshot {
            timestamp_ms: 91_000,
            summary: Default::default(),
            processes: vec![],
            ports: vec![],
        }));
        assert!(Arc::ptr_eq(state.latest.as_ref().unwrap(), &displayed));
        ui.sync_anomaly_notifications(&state.leak_detector);
        assert!(ui.status_toast.is_none());
        assert_warmed_no_alloc(|| ui.paint(hwnd, &state));
        assert!(ui.cached_proc_items.is_empty());
        assert!(state.paused && state.leak_filter_only);
        Ok(())
    })
}
