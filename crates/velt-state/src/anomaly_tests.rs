//! Time-based anomaly regression coverage.

use super::*;
use crate::anomaly::*;
use velt_core::{ProcessKey, RuleAction, WatchdogRule};

const MB: u64 = 1024 * 1024;

fn sample() -> ProcessSample {
    process(100, "worker.exe", 100 * MB, 0.0)
}
fn tick(d: &mut AnomalyDetector, p: &ProcessSample, seconds: u64) {
    d.update(std::slice::from_ref(p), seconds * 1000);
}

#[test]
fn cpu_hysteresis_requires_real_durations_and_rearms() {
    let mut d = AnomalyDetector::new();
    let mut p = sample();
    p.cpu_percent = 80.0;
    for t in 0..30 {
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
    tick(&mut d, &p, 30);
    assert_eq!(d.alerts()[0].kind, AnomalyKind::Cpu);
    p.cpu_percent = 70.0;
    tick(&mut d, &p, 32);
    assert_eq!(d.alerts()[0].phase, AnomalyPhase::Active);
    p.cpu_percent = 60.0;
    for t in 33..48 {
        tick(&mut d, &p, t);
    }
    assert_eq!(d.alerts()[0].phase, AnomalyPhase::Recovering);
    p.cpu_percent = 61.0;
    tick(&mut d, &p, 48);
    assert_eq!(d.alerts()[0].phase, AnomalyPhase::Active);
    p.cpu_percent = 0.0;
    for t in 49..=64 {
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
    p.cpu_percent = 90.0;
    for t in 65..=95 {
        tick(&mut d, &p, t);
    }
    assert_eq!(d.alerts().len(), 1);
}

#[test]
fn memory_and_handles_coexist_without_working_set_switches() {
    let mut d = AnomalyDetector::new();
    let mut p = sample();
    for t in 0..=90 {
        p.commit_bytes = (100 + t * 5) * MB;
        p.handles = 900 + t as u32 * 40;
        p.private_working_set = if t % 2 == 0 { 0 } else { MB };
        tick(&mut d, &p, t);
    }
    let key = ProcessKey::from(&p);
    assert_eq!(d.alerts_for(key).count(), 2);
    assert_eq!(d.active_process_count(), 1);
    assert!(d.alerts().iter().any(|a| a.kind == AnomalyKind::Memory));
    assert!(d.alerts().iter().any(|a| a.kind == AnomalyKind::Handles));
    p.commit_bytes = 100 * MB;
    p.handles = 900;
    for t in 91..=106 {
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
}

#[test]
fn gc_cancels_pending_and_stable_commit_never_uses_working_set() {
    let mut d = AnomalyDetector::new();
    let mut p = sample();
    for t in 0..=65 {
        p.commit_bytes = (100 + t * 5) * MB;
        tick(&mut d, &p, t);
    }
    p.commit_bytes = 100 * MB;
    for t in 66..=150 {
        p.private_working_set = t * 100 * MB;
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
}

#[test]
fn handle_growth_needs_time_baseline_and_absolute_delta() {
    let mut d = AnomalyDetector::new();
    let mut p = sample();
    for t in 0..=120 {
        p.handles = 10_000 + t as u32 * 4;
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
    for t in 121..=125 {
        p.handles += 500;
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
}

#[test]
fn stable_large_child_count_is_not_an_anomaly_but_growth_is() {
    let mut d = AnomalyDetector::new();
    let parent = sample();
    let mut samples = vec![parent];
    for pid in 200..232 {
        let mut child = process(pid, "child.exe", MB, 0.0);
        child.ppid = 100;
        samples.push(child);
    }
    for t in 0..=120 {
        d.update(&samples, t * 1000);
    }
    assert!(d.alerts().is_empty());
    for t in 121..=230 {
        let mut child = process(1000 + t as u32, "child.exe", MB, 0.0);
        child.ppid = 100;
        samples.push(child);
        d.update(&samples, t * 1000);
    }
    assert_eq!(d.alerts().len(), 1);
    assert_eq!(d.alerts()[0].kind, AnomalyKind::ChildProcesses);
}

#[test]
fn hung_requires_confirmation_and_excludes_suspended_processes() {
    let mut d = AnomalyDetector::new();
    let mut p = sample();
    p.is_hung = true;
    p.is_suspended = true;
    for t in 0..20 {
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
    p.is_suspended = false;
    for t in 20..30 {
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
    tick(&mut d, &p, 30);
    assert_eq!(d.alerts()[0].kind, AnomalyKind::Hung);
    p.is_suspended = true;
    for t in 31..=36 {
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
}

#[test]
fn rule_memory_uses_same_recovery_and_can_fire_again() {
    let mut d = AnomalyDetector::new();
    let mut p = sample();
    d.set_rules(&[WatchdogRule {
        id: 1,
        process_pattern: " WORKER.EXE ".into(),
        action: RuleAction::MemoryAlertMb(80),
        enabled: true,
    }]);
    for t in 0..=4 {
        tick(&mut d, &p, t);
    }
    assert_eq!(d.alerts()[0].kind, AnomalyKind::RuleMemory);
    p.commit_bytes = 64 * MB;
    for t in 5..=20 {
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
    p.commit_bytes = 100 * MB;
    for t in 21..=23 {
        tick(&mut d, &p, t);
    }
    assert_eq!(d.alerts().len(), 1);
    d.set_rules(&[]);
    assert!(d.alerts().is_empty());
}

#[test]
fn unrelated_rule_edits_preserve_active_anomalies_and_late_alerts_stay_stale() {
    let mut d = AnomalyDetector::new();
    let p = sample();
    let mut rules = vec![WatchdogRule {
        id: 1,
        process_pattern: "worker.exe".into(),
        action: RuleAction::MemoryAlertMb(80),
        enabled: true,
    }];
    d.set_rules(&rules);
    for t in 0..=3 {
        tick(&mut d, &p, t);
    }
    let active = d.alerts()[0];
    while d.pop_event().is_some() {}
    rules.push(WatchdogRule {
        id: 2,
        process_pattern: "other.exe".into(),
        action: RuleAction::MemoryAlertMb(20),
        enabled: true,
    });
    d.set_rules(&rules);
    assert_eq!(d.alerts(), &[active]);
    for t in 4..=6 {
        tick(&mut d, &p, t);
    }
    assert!(d.pop_event().is_none());
    rules[0].enabled = false;
    d.set_rules(&rules);
    d.observe_rule_alert(
        velt_core::RuleAlert {
            key: ProcessKey::from(&p),
            rule_id: 1,
            threshold_bytes: 80 * MB,
            current_bytes: p.commit_bytes,
            active: true,
        },
        6000,
    );
    for t in 7..=10 {
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
    assert!(d.pop_event().is_none());
}

#[test]
fn gaps_rollback_duplicate_timestamps_and_pid_reuse_break_continuity() {
    let mut d = AnomalyDetector::new();
    let mut p = sample();
    p.cpu_percent = 90.0;
    for t in 0..25 {
        tick(&mut d, &p, t);
    }
    for _ in 0..50 {
        tick(&mut d, &p, 24);
    }
    assert!(d.alerts().is_empty());
    for t in 40..65 {
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
    for t in 0..=31 {
        tick(&mut d, &p, t);
    }
    assert_eq!(d.alerts().len(), 1);
    let old = ProcessKey::from(&p);
    d.mute_instance(old);
    p.create_time += 1;
    tick(&mut d, &p, 32);
    assert!(d.alerts().is_empty());
    for t in 33..=63 {
        tick(&mut d, &p, t);
    }
    assert!(!d.alerts()[0].muted);
    d.update(&[], 64_000);
    assert!(d.alerts().is_empty());
    assert!(
        std::iter::from_fn(|| d.pop_event()).any(|e| e.transition == AnomalyTransition::Exited)
    );
}

#[test]
fn paused_and_ctrl_frozen_views_do_not_pause_detection_or_drop_empty_filter() {
    for ctrl in [false, true] {
        let mut p = sample();
        p.cpu_percent = 90.0;
        let key = ProcessKey::from(&p);
        let mut app = AppState::new();
        app.paused = !ctrl;
        app.ctrl_frozen = ctrl;
        app.leak_filter_only = true;
        for t in 0..=31 {
            let mut snap = snapshot(vec![p.clone()]);
            snap.timestamp_ms = t * 1000;
            app.apply_snapshot(Arc::new(snap));
        }
        assert_eq!(app.leak_alerts().len(), 1);
        assert!(app.reveal_anomaly(key));
        assert_eq!(app.selected_process, Some((p.pid, p.create_time)));
        let mut snap = snapshot(vec![]);
        snap.timestamp_ms = 32_000;
        app.apply_snapshot(Arc::new(snap));
        assert!(app.leak_filter_only);
        assert!(app.visible_rows().is_empty());
        assert!(app.visible_process_items().is_empty());
        assert!(!app.reveal_anomaly(key));
    }
}

#[test]
fn ignored_programs_and_muted_instances_do_not_leak_notifications() {
    let mut d = AnomalyDetector::new();
    let mut p = sample();
    p.cpu_percent = 90.0;
    for t in 0..=31 {
        tick(&mut d, &p, t);
    }
    d.mute_instance(ProcessKey::from(&p));
    assert!(d.pop_event().is_none());
    assert!(d.alerts()[0].muted);
    assert!(d.ignore_process("WORKER.EXE"));
    assert!(d.alerts().is_empty());
    for t in 32..=100 {
        tick(&mut d, &p, t);
    }
    assert!(d.alerts().is_empty());
    assert!(d.unignore_process("worker.exe"));
    for t in 101..=132 {
        tick(&mut d, &p, t);
    }
    assert_eq!(d.alerts().len(), 1);
    d.set_enabled(false);
    assert!(d.alerts().is_empty());
}

#[test]
fn irregular_sampling_cannot_turn_samples_into_elapsed_time() {
    let mut d = AnomalyDetector::new();
    let mut p = sample();
    p.cpu_percent = 90.0;
    let mut now = 0;
    while now < 30_000 {
        d.update(std::slice::from_ref(&p), now);
        assert!(d.alerts().is_empty());
        now += if now % 3 == 0 { 500 } else { 2000 };
    }
    d.update(std::slice::from_ref(&p), 33_000);
    assert_eq!(d.alerts().len(), 1);
}

#[test]
fn event_ring_is_bounded_and_retains_latest_transitions() {
    let mut d = AnomalyDetector::new();
    let mut p = sample();
    p.cpu_percent = 90.0;
    for instance in 0..300 {
        p.create_time = instance;
        for t in 0..=31 {
            tick(&mut d, &p, instance as u64 * 32 + t);
        }
    }
    let events: Vec<_> = std::iter::from_fn(|| d.pop_event()).collect();
    assert_eq!(events.len(), 256);
    assert!(
        events.iter().any(|e| e.anomaly.key == ProcessKey::from(&p)
            && e.transition == AnomalyTransition::Activated)
    );
}
