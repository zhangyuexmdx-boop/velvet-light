//! Per-processor history cadence and topology regressions.

use super::*;

fn sample(timestamp_ms: u64, values: Vec<f32>) -> Arc<SystemSnapshot> {
    Arc::new(SystemSnapshot {
        timestamp_ms,
        summary: SystemSummary {
            per_core_cpu: values,
            ..Default::default()
        },
        processes: Vec::new(),
        ports: Vec::new(),
    })
}

#[test]
fn per_core_histories_retain_sixty_independent_seconds() {
    for count in [1, 4, 8, 12, 16, 24, 32, 64, 128] {
        let mut state = AppState::new();
        state.apply_snapshot(sample(0, vec![0.0; count]));
        let storage = state.per_core_cpu_history.as_ptr();
        for second in 1..65 {
            state.apply_snapshot(sample(
                second * 1000,
                (0..count)
                    .map(|core| ((core + second as usize) % 101) as f32)
                    .collect(),
            ));
            assert_eq!(state.per_core_cpu_history.as_ptr(), storage);
        }
        for (core, history) in state.per_core_cpu_history.iter().enumerate() {
            assert_eq!(history.len(), 60);
            assert_eq!(
                history.to_vec(),
                (5..65)
                    .map(|s| ((core + s) % 101) as f32)
                    .collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn per_core_history_uses_seconds_not_sample_count() {
    let mut state = AppState::new();
    state.apply_snapshot(sample(1000, vec![10.0, 20.0]));
    state.apply_snapshot(sample(1500, vec![30.0, 40.0]));
    assert_eq!(state.per_core_cpu_history[0].to_vec(), [30.0]);
    state.apply_snapshot(sample(3500, vec![50.0, 60.0]));
    assert_eq!(state.per_core_cpu_history[1].to_vec(), [40.0, 50.0, 60.0]);
    state.apply_snapshot(sample(100_000, vec![70.0, 80.0]));
    let readings = state.per_core_cpu_history[0].to_vec();
    assert_eq!(readings.len(), 60);
    assert!(readings[..59].iter().all(|n| n.is_nan()));
    assert_eq!(readings[59], 70.0);
    state.apply_snapshot(sample(99_000, vec![90.0, 95.0]));
    assert_eq!(state.per_core_cpu_history[0].len(), 1);
    assert_eq!(state.per_core_cpu_history[0].latest(), 90.0);
}

#[test]
fn per_core_history_handles_pending_paused_missing_and_changed_topology() {
    let mut state = AppState::new();
    let mut pending = (*sample(0, vec![0.0; 8])).clone();
    pending.summary.telemetry_pending = true;
    state.apply_snapshot(Arc::new(pending));
    assert!(state.per_core_cpu_history.is_empty());
    state.apply_snapshot(sample(1000, vec![25.0; 4]));
    state.paused = true;
    state.apply_snapshot(sample(2000, vec![50.0; 4]));
    state.paused = false;
    state.ctrl_frozen = true;
    state.apply_snapshot(sample(2500, vec![60.0; 4]));
    assert_eq!(state.per_core_cpu_history[0].to_vec(), [25.0]);
    state.ctrl_frozen = false;
    state.apply_snapshot(sample(3000, Vec::new()));
    assert_eq!(state.per_core_cpu_history.len(), 4);
    state.apply_snapshot(sample(4000, vec![75.0; 8]));
    assert_eq!(state.per_core_cpu_history.len(), 8);
    assert_eq!(state.per_core_cpu_history[7].latest(), 75.0);
    state.apply_snapshot(sample(4500, vec![85.0; 12]));
    assert_eq!(state.per_core_cpu_history[11].to_vec(), [85.0]);
    state.apply_snapshot(sample(5000, vec![95.0; 2]));
    assert_eq!(state.per_core_cpu_history.len(), 2);
    assert_eq!(state.per_core_cpu_history[0].latest(), 95.0);
}
