use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use velt_core::SystemSummary;

#[test]
fn telemetry_review_collector_stop_is_bounded_and_signals_immediately() {
    let (command_sender, commands) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let stopping = Arc::new(AtomicBool::new(false));
    let stop = stopping.clone();
    let thread = thread::spawn(move || {
        blocked.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(stop.load(Ordering::Acquire));
        assert!(matches!(commands.try_recv(), Ok(CollectorCommand::Stop)));
    });
    let mut collector = CollectorLoop {
        command_sender,
        stopping,
        collect_ports: false,
        thread: Some(thread),
    };
    assert!(!collector.stop_with_timeout(Duration::ZERO));
    assert!(collector.stopping.load(Ordering::Acquire));
    release.send(()).unwrap();
    assert!(collector.stop_with_timeout(Duration::from_secs(5)));
    assert!(collector.thread.is_none());
}

#[test]
fn telemetry_review_cadence_switch_stall_and_optional_failure() {
    for interval in [500, 1000, 2000] {
        let mut app = AppState::new();
        for now in (0..=60_000).step_by(interval) {
            let mut frame = snapshot(vec![]);
            frame.timestamp_ms = now;
            frame.summary.total_cpu_percent = now as f32 / 1000.0;
            frame.summary.per_core_cpu = vec![frame.summary.total_cpu_percent];
            frame.summary.gpus = vec![velt_core::GpuAdapterSample {
                luid: 9,
                utilization_percent: 80.0,
                engine_copy: 80.0,
                engine_3d: 10.0,
                ..Default::default()
            }];
            app.apply_snapshot(Arc::new(frame));
        }
        assert_eq!(app.cpu_history.len(), 60);
        assert_eq!(
            app.cpu_history.to_vec(),
            app.per_core_cpu_history[0].to_vec()
        );
        assert_eq!(app.mem_history.len(), 60);
        assert_eq!(app.disk_history.len(), 60);
        assert_eq!(app.net_history.len(), 60);
        app.select_gpu(Some(9));
        assert_eq!(app.active_gpu_history().latest(), 80.0);
        let mut missed = snapshot(vec![]);
        missed.timestamp_ms = 121_000;
        missed.summary.network_status = velt_core::SampleStatus::Unavailable;
        missed.summary.total_cpu_percent = 13.0;
        app.apply_snapshot(Arc::new(missed));
        assert!(app.net_history.is_empty());
        assert!(app.cpu_history.to_vec()[..59].iter().all(|v| v.is_nan()));
        assert_eq!(app.cpu_history.latest(), 13.0);
    }
}

#[test]
fn telemetry_review_unicode_rules_keep_all_matching_limits() {
    use velt_core::{ProcessKey, RuleAction, WatchdogRule};
    let mut d = AnomalyDetector::new();
    let p = process(44, "Éditeur.exe", 3 << 20, 1.0);
    let key = ProcessKey::from(&p);
    let mut rules = [1, 2].map(|mb| WatchdogRule {
        id: mb + 100,
        process_pattern: "ÉDITEUR".into(),
        action: RuleAction::MemoryAlertMb(mb),
        enabled: true,
    });
    let mut evaluator = velt_core::RuleEvaluator::new();
    assert_eq!(
        evaluator.evaluate(&rules, std::slice::from_ref(&p)).len(),
        2
    );
    assert!(velt_core::process_name_matches("程序.EXE", "程序.exe"));
    assert!(velt_core::process_name_matches("TOOL.exe", "tool.EXE"));
    d.set_rules(&rules);
    for now in [0, 1000, 2000, 3000] {
        d.update(std::slice::from_ref(&p), now);
    }
    assert_eq!(d.alert_for(key).unwrap().threshold, 1 << 20);
    rules.reverse();
    d.set_rules(&rules);
    assert_eq!(
        d.memory_rule_matches(key).collect::<Vec<_>>(),
        [(101, 1 << 20), (102, 2 << 20)]
    );
    d.set_rules(&rules[1..]);
    assert_eq!(
        d.memory_rule_matches(key).collect::<Vec<_>>(),
        [(101, 1 << 20)]
    );
    assert!(d.alert_for(key).is_some());
    d.set_rules(&rules);
    d.set_rules(&rules[..1]);
    assert_eq!(d.alert_for(key).unwrap().threshold, 2 << 20);
    assert_eq!(
        d.memory_rule_matches(key).collect::<Vec<_>>(),
        [(102, 2 << 20)]
    );
    d.set_rules(&[]);
    assert!(d.alert_for(key).is_none());
}

#[test]
fn telemetry_review_growth_baseline_is_clock_aligned() {
    for interval in [500, 1000, 2000] {
        let mut d = AnomalyDetector::new();
        let mut first = None;
        for now in (0..=90_000u64).step_by(interval) {
            let p = process(40, "ramp.exe", (100 << 20) + ((now * 2) << 20) / 1000, 1.0);
            d.update(&[p], now + 4_900);
            if d.alerts().iter().any(|a| a.kind == AnomalyKind::Memory) {
                first = Some(now);
                break;
            }
        }
        assert!(
            (75_000..=76_000).contains(&first.unwrap()),
            "{interval} => {first:?}"
        );
    }
}

use super::*;

#[test]
fn text_sort_keeps_case_folding_pid_ties_and_stability() {
    let rows: Vec<_> = [("é", 9), ("A", 2), ("a", 1), ("a", 1), ("中", 4), ("É", 7)]
        .into_iter()
        .enumerate()
        .map(|(index, (text, pid))| {
            let mut row = ProcessRow::from(&process(pid, text, index as u64, 0.0));
            row.user = text.into();
            row.desc = text.into();
            row
        })
        .collect();
    for column in [SortColumn::Name, SortColumn::User, SortColumn::Description] {
        for (asc, expected) in [(true, [2, 3, 1, 5, 0, 4]), (false, [4, 5, 0, 2, 3, 1])] {
            let mut sorted = rows.clone();
            sort_rows(&mut sorted, column, asc);
            assert_eq!(
                sorted
                    .iter()
                    .map(|row| row.memory_bytes)
                    .collect::<Vec<_>>(),
                expected,
                "{column:?}, ascending={asc}",
            );
        }
    }
}

#[test]
fn float_sort_retains_total_order_and_ascending_pid_ties() {
    let rows: Vec<_> = [
        f32::NAN,
        0.0,
        -0.0,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::from_bits(0xffc00000),
        12.5,
        12.5,
    ]
    .into_iter()
    .enumerate()
    .map(|(i, cpu)| {
        let mut row = ProcessRow::from(&process(i as u32 + 1, "test", 0, cpu));
        row.gpu_percent = cpu;
        row
    })
    .collect();
    for asc in [false, true] {
        let mut expected = rows.clone();
        expected.sort_by(|a, b| {
            let cmp = a.cpu_percent.total_cmp(&b.cpu_percent);
            (if asc { cmp } else { cmp.reverse() }).then(a.pid.cmp(&b.pid))
        });
        for column in [SortColumn::Cpu, SortColumn::Gpu] {
            let mut sorted = rows.clone();
            sort_rows(&mut sorted, column, asc);
            assert_eq!(
                sorted.iter().map(|row| row.pid).collect::<Vec<_>>(),
                expected.iter().map(|row| row.pid).collect::<Vec<_>>(),
            );
        }
    }
}

#[test]
fn pid_reuse_resets_selection_collapse_and_lifecycle_identity() {
    let old = process(10, "old.exe", 100, 1.0);
    let mut app = state(vec![old]);
    app.select_process(10);
    app.toggle_tree_node(10);
    let mut replacement = process(10, "new.exe", 100, 1.0);
    replacement.create_time = 2000;
    let mut next = snapshot(vec![replacement]);
    next.timestamp_ms = 2000;
    app.apply_snapshot(Arc::new(next));
    assert_eq!(app.selected_process, None);
    assert!(app.collapsed_tree_pids.is_empty());
    app.select_process_instance(10, 1000);
    assert_eq!(app.selected_process, None);
    app.select_process_instance(10, 2000);
    assert_eq!(app.selected_process, Some((10, 2000)));
    assert!(app.new_pids.contains_key(&(10, 2000)));
    assert_eq!(app.exited_rows[0].0.create_time, 1000);
    assert!(
        app.visible_process_items()
            .iter()
            .any(|i| i.row.create_time == 2000 && i.lifecycle == LifecycleState::New)
    );
}

#[test]
fn reused_pid_ignored_process_cannot_keep_old_leak_alert() {
    let mut detector = LeakDetector::new();
    detector.ignore_process("ignored.exe");
    for i in 0..90 {
        detector.update(
            &[process(10, "leak.exe", (80 + i * 5) * 1024 * 1024, 0.0)],
            i * 1000,
        );
    }
    assert_eq!(detector.alerts().len(), 1);
    let mut replacement = process(10, "ignored.exe", 200 * 1024 * 1024, 0.0);
    replacement.create_time = 2000;
    detector.update(&[replacement], 90_000);
    assert!(detector.alerts().is_empty());
}

#[test]
fn younger_reused_parent_is_not_a_tree_parent_or_child_leak() {
    let mut parent = process(10, "parent.exe", 100, 1.0);
    parent.ppid = 0;
    parent.create_time = 2000;
    let mut child = process(11, "child.exe", 100, 1.0);
    child.ppid = 10;
    let mut app = state(vec![parent.clone(), child]);
    app.mode = ViewMode::Pro;
    app.tree_view = true;
    assert!(app.visible_rows().iter().all(|r| r.depth == 0));
    let mut detector = LeakDetector::new();
    for step in 0..6 {
        let mut processes = vec![parent.clone()];
        for pid in 20..24 + step * 2 {
            let mut child = process(pid, "child.exe", 100, 1.0);
            child.ppid = 10;
            processes.push(child);
        }
        detector.update(&processes, u64::from(step) * 5_000);
    }
    assert!(detector.alerts().is_empty());
}

#[test]
fn aggregate_representative_keeps_its_identity_and_metadata() {
    let a = process(10, "app.exe", 100, 1.0);
    let mut b = process(20, "app.exe", 200, 2.0);
    b.create_time = 2000;
    b.exe_path = Arc::from("new.exe");
    b.user = Arc::from("Other");
    b.session_id = 7;
    b.arch = "x86".into();
    let rows = aggregate(&[a, b.clone()], &HashMap::new(), &[]);
    let row = &rows[0];
    assert_eq!((row.pid, row.create_time), (b.pid, b.create_time));
    assert_eq!(
        (&row.exe_path, &row.user, row.session_id, &row.arch),
        (&b.exe_path, &b.user, b.session_id, &b.arch)
    );
    assert_eq!(row.memory_bytes, 300);
}

fn nic(luid: u64, rx: u64, tx: u64, hardware: bool) -> NetworkAdapterSample {
    NetworkAdapterSample {
        luid,
        name: format!("网卡 {luid}"),
        description: String::new(),
        is_hardware: hardware,
        is_default_egress: false,
        rx_bytes_per_sec: rx,
        tx_bytes_per_sec: tx,
        link_speed_bps: 1_000_000_000,
    }
}

fn network_snapshot(adapters: Vec<NetworkAdapterSample>) -> Arc<SystemSnapshot> {
    Arc::new(SystemSnapshot {
        timestamp_ms: 1_000,
        summary: SystemSummary {
            net_adapters: adapters,
            network_status: velt_core::SampleStatus::Ready,
            ..Default::default()
        },
        processes: Vec::new(),
        ports: Vec::new(),
    })
}

#[test]
fn nic_histories_wrap_independently_and_switch_without_new_samples() {
    const MB: u64 = 1024 * 1024;
    let mut state = AppState::new();
    assert!(state.net_histories.is_empty());
    assert!(state.active_net_history().unwrap().rx.is_empty());
    for i in 0..125 {
        let mut sample = network_snapshot(vec![
            nic(11, i * MB, 2 * i * MB, true),
            nic(22, 3 * i * MB, i * MB, true),
        ]);
        let snapshot = Arc::get_mut(&mut sample).unwrap();
        snapshot.timestamp_ms = (i + 1) * 1000;
        if i % 2 == 0 {
            snapshot.summary.net_adapters.reverse();
        }
        state.apply_snapshot(sample);
    }
    for (luid, rx_factor, tx_factor) in [(11, 1, 2), (22, 3, 1), (11, 1, 2)] {
        state.select_net_adapter(Some(luid));
        let history = state.active_net_history().unwrap();
        assert_eq!(
            history.rx.to_vec(),
            (65..125)
                .map(|i| (i * rx_factor) as f32)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            history.tx.to_vec(),
            (65..125)
                .map(|i| (i * tx_factor) as f32)
                .collect::<Vec<_>>()
        );
        assert_eq!(state.active_net_adapter().unwrap().luid, luid);
    }
    let revision = state.view_rev;
    state.select_net_adapter(Some(11));
    assert_eq!(state.view_rev, revision);
    state.select_net_adapter(None);
    assert_eq!(state.view_rev, revision + 1);
    let all = state.active_net_history().unwrap();
    assert_eq!(all.rx.latest(), 496.0);
    assert_eq!(all.tx.latest(), 372.0);
}

#[test]
fn nic_history_lifecycle_handles_rename_removal_and_reconnection() {
    let mut state = AppState::new();
    state.apply_snapshot(network_snapshot(vec![nic(1, 1024, 2048, true)]));
    let mut renamed = nic(1, 0, 0, true);
    renamed.name = "新名称".into();
    let mut next = network_snapshot(vec![renamed, nic(2, 4096, 0, false)]);
    Arc::get_mut(&mut next).unwrap().timestamp_ms = 2000;
    state.apply_snapshot(next);
    assert_eq!(state.net_histories[&1].rx.to_vec(), vec![1.0 / 1024.0, 0.0]);
    assert_eq!(state.net_histories[&2].rx.len(), 1);
    state.select_net_adapter(Some(1));
    state.apply_snapshot(network_snapshot(vec![nic(2, 0, 0, false)]));
    assert_eq!(state.net_histories.len(), 1);
    assert!(state.active_net_history().is_none());
    assert!(state.active_net_adapter().is_none());
    state.apply_snapshot(network_snapshot(vec![nic(1, 0, 1024, true)]));
    assert_eq!(state.active_net_history().unwrap().rx.to_vec(), vec![0.0]);
    assert_eq!(
        state.active_net_history().unwrap().tx.to_vec(),
        vec![1.0 / 1024.0]
    );
    state.apply_snapshot(network_snapshot(vec![]));
    assert!(state.net_histories.is_empty());
}

#[test]
fn nic_histories_pause_and_skip_pending_telemetry() {
    let mut state = AppState::new();
    let sample = network_snapshot(vec![nic(1, 1024, 2048, true)]);
    let mut pending = (*sample).clone();
    pending.summary.telemetry_pending = true;
    state.apply_snapshot(Arc::new(pending.clone()));
    assert!(state.net_histories.is_empty());
    state.apply_snapshot(sample.clone());
    state.paused = true;
    state.select_net_adapter(Some(1));
    state.apply_snapshot(network_snapshot(vec![]));
    assert_eq!(state.active_net_history().unwrap().rx.len(), 1);
    state.paused = false;
    pending.summary.net_adapters.clear();
    state.apply_snapshot(Arc::new(pending));
    assert_eq!(state.net_histories[&1].rx.len(), 1);
    let mut resumed = (*sample).clone();
    resumed.timestamp_ms = 2000;
    state.apply_snapshot(Arc::new(resumed));
    assert_eq!(state.net_histories[&1].rx.len(), 2);
}

#[test]
fn nic_histories_keep_sixty_seconds_at_half_one_and_two_second_cadences() {
    for interval in [500, 1000, 2000] {
        let mut history = NetworkHistory::default();
        for timestamp in (0..=120_000).step_by(interval) {
            history.push(timestamp, timestamp * 1024, timestamp * 2048);
        }
        let expected: Vec<f32> = (61..=120)
            .map(|second| {
                let sample_ms = if interval == 2000 {
                    (second + 1) / 2 * 2000
                } else {
                    second * 1000
                        + if interval == 500 && second < 120 {
                            500
                        } else {
                            0
                        }
                };
                sample_ms as f32 / 1024.0
            })
            .collect();
        assert_eq!(history.rx.to_vec(), expected);
        assert_eq!(
            history.tx.to_vec(),
            expected.iter().map(|x| x * 2.0).collect::<Vec<_>>()
        );
    }
}

#[test]
fn nic_history_updates_current_second_and_bounds_long_gaps() {
    let mut history = NetworkHistory::default();
    history.push(1000, 0, 0);
    history.push(1500, 1024, 2048);
    assert_eq!(history.rx.to_vec(), vec![1.0 / 1024.0]);
    assert_eq!(history.tx.to_vec(), vec![2.0 / 1024.0]);
    history.push(3_600_000, 4096, 8192);
    for (ring, last) in [(&history.rx, 4.0 / 1024.0), (&history.tx, 8.0 / 1024.0)] {
        let values = ring.to_vec();
        assert_eq!(values.len(), 60);
        assert!(values[..59].iter().all(|v| v.is_nan()));
        assert_eq!(values[59], last);
    }
}

#[test]
fn all_nic_history_avoids_virtual_double_counting_and_saturates_each_direction() {
    let mut state = AppState::new();
    state.apply_snapshot(network_snapshot(vec![
        nic(1, u64::MAX, 2, true),
        nic(2, 2, u64::MAX, true),
        nic(3, 1024, 2048, false),
    ]));
    let max = u64::MAX as f32 / (1024.0 * 1024.0);
    assert_eq!(state.net_all_history.rx.latest(), max);
    assert_eq!(state.net_all_history.tx.latest(), max);
    assert_eq!(state.net_histories[&3].rx.latest(), 1.0 / 1024.0);
    state.apply_snapshot(network_snapshot(vec![
        nic(3, 1024, 2048, false),
        nic(4, 1024, 0, false),
    ]));
    assert_eq!(state.net_all_history.rx.latest(), 2.0 / 1024.0);
    assert_eq!(state.net_all_history.tx.latest(), 2.0 / 1024.0);
    state.apply_snapshot(network_snapshot(vec![]));
    assert_eq!(state.net_all_history.rx.latest(), 0.0);
    assert_eq!(state.net_all_history.tx.latest(), 0.0);
}

#[test]
fn ring_copy_reuses_caller_storage_and_preserves_wrapped_order() {
    let mut ring = RingBuffer::<3>::new();
    let mut values = [0.0; 3];
    assert!(ring.copy_values(&mut values).is_empty());
    for value in [1.0, 2.0, 3.0, 4.0] {
        ring.push(value);
    }
    assert_eq!(ring.copy_values(&mut values), &[2.0, 3.0, 4.0]);
    assert!(RingBuffer::<0>::new().copy_values(&mut []).is_empty());
}

#[test]
fn taking_publication_transfers_ownership_and_releases_previous_snapshot() {
    let shared = SharedSnapshot::new();
    shared.publish(snapshot(vec![process(1, "first", 1, 1.0)]));
    let first = shared.take().unwrap();
    let previous = Arc::downgrade(&first);
    assert_eq!(Arc::strong_count(&first), 1);
    assert!(shared.load().is_none());
    let mut app = AppState::new();
    app.apply_snapshot(first);
    shared.publish(snapshot(vec![process(1, "second", 2, 2.0)]));
    app.apply_snapshot(shared.take().unwrap());
    assert!(previous.upgrade().is_none());
    assert_eq!(Arc::strong_count(app.latest.as_ref().unwrap()), 1);
}

#[test]
fn collector_demand_changes_wake_worker_and_drop_ports() -> Result<(), Box<dyn std::error::Error>> {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let shared = SharedSnapshot::new();
    let (tx, rx) = mpsc::channel();
    let mut collector = CollectorLoop::start_with_ports(
        shared.clone(),
        60_000,
        false,
        Box::new(move || {
            let _ = tx.send(());
        }),
    )?;
    rx.recv_timeout(Duration::from_secs(10))?;
    assert!(shared.take().unwrap().ports.is_empty());
    collector.set_collect_ports(true);
    rx.recv_timeout(Duration::from_secs(10))?;
    assert!(
        shared
            .take()
            .unwrap()
            .ports
            .iter()
            .any(|p| p.local_port == port && p.pid == std::process::id())
    );
    collector.set_collect_ports(false);
    rx.recv_timeout(Duration::from_secs(10))?;
    assert!(shared.take().unwrap().ports.is_empty());
    collector.refresh();
    rx.recv_timeout(Duration::from_secs(10))?;
    assert!(shared.take().unwrap().ports.is_empty());
    collector.stop();
    Ok(())
}

#[test]
fn process_rows_preserve_sorting_filtering_and_shared_row_strings() {
    let mut app = state(vec![
        process(1, "zebra", 30, 1.0),
        process(2, "Beta", 20, 3.0),
        process(3, "alpha", 10, 2.0),
    ]);
    for (sort, expected_pids) in [
        (SortColumn::Memory, vec![1, 2, 3]),
        (SortColumn::Cpu, vec![2, 3, 1]),
        (SortColumn::Name, vec![3, 2, 1]),
    ] {
        app.sort = sort;
        app.sort_asc = sort.default_asc();
        let rows = app.visible_rows();
        let snap = app.latest.as_ref().unwrap();
        let got_pids: Vec<u32> = rows.iter().map(|r| r.pid).collect();
        assert_eq!(got_pids, expected_pids);
        for row in &rows {
            let sample = snap.processes.iter().find(|p| p.pid == row.pid).unwrap();
            assert!(Arc::ptr_eq(&row.exe_path, &sample.exe_path));
            assert!(Arc::ptr_eq(&row.desc, &sample.file_description));
            assert!(Arc::ptr_eq(&row.user, &sample.user));
        }
    }
    app.search_query = "beta".to_owned();
    assert_eq!(pids(&app), vec![2]);
}

pub(crate) fn process(pid: u32, name: &str, memory: u64, cpu: f32) -> ProcessSample {
    ProcessSample {
        pid,
        ppid: pid / 2,
        name: name.to_owned(),
        group: ProcessGroup::App,
        cpu_percent: cpu,
        private_working_set: memory,
        working_set_size: 0,
        disk_bytes_per_sec: 10,
        net_bps: 0,
        threads: 2,
        handles: 3,
        priority_base: 8,
        is_suspended: false,
        session_id: 1,
        commit_bytes: memory,
        kernel_percent: cpu * 0.25,
        user_percent: cpu * 0.75,
        read_total_bytes: 100,
        write_total_bytes: 50,
        create_time: 1000,
        exe_path: format!("C:\\App\\{name}").into(),
        file_description: format!("{name} Desc").into(),
        window_title: String::new(),
        subprocess_role: String::new(),
        semantic_tag: String::new(),
        user: "Tester".into(),
        arch: "x64".to_owned(),
        integrity: "中".to_owned(),
        is_efficiency_mode: false,
        is_hung: false,
        has_visible_window: false,
        category: ProcessCategory::Background,
        gpu_percent: 0.0,
        context_switches: 0,
        hard_faults: 0,
        paged_pool_bytes: 0,
        non_paged_pool_bytes: 0,
        gpu_dedicated_bytes: 0,
        gpu_shared_bytes: 0,
        command_line: std::sync::Arc::from(""),
        file_version: std::sync::Arc::from(""),
    }
}

fn snapshot(processes: Vec<ProcessSample>) -> SystemSnapshot {
    SystemSnapshot {
        timestamp_ms: 1000,
        summary: SystemSummary {
            total_cpu_percent: 25.0,
            memory_used_bytes: 256,
            memory_total_bytes: 1024,
            disk_total_bytes_per_sec: 1_572_864,
            disk_active_available: true,
            disk_throughput_available: true,
            net_rx_bytes_per_sec: 262_144,
            network_status: velt_core::SampleStatus::Ready,
            net_tx_bytes_per_sec: 524_288,
            ..Default::default()
        },
        processes,
        ports: Vec::new(),
    }
}

fn state(processes: Vec<ProcessSample>) -> AppState {
    let mut state = AppState::new();
    state.apply_snapshot(Arc::new(snapshot(processes)));
    state
}

fn pids(state: &AppState) -> Vec<u32> {
    state.visible_rows().iter().map(|row| row.pid).collect()
}

fn port(pid: u32, name: &str, local_port: u16) -> ListeningPort {
    ListeningPort {
        protocol: velt_core::PortProtocol::Tcp,
        local_addr: "127.0.0.1".to_owned(),
        local_port,
        pid,
        process_name: name.to_owned(),
        state: "LISTENING",
    }
}

fn tree_process(pid: u32, ppid: u32, name: &str, memory: u64, cpu: f32) -> ProcessSample {
    let mut process = process(pid, name, memory, cpu);
    process.ppid = ppid;
    process
}

fn tree_positions(state: &AppState) -> Vec<(u32, u16)> {
    state
        .visible_rows()
        .into_iter()
        .map(|row| (row.pid, row.depth))
        .collect()
}

#[test]
fn process_rows_share_metadata_with_snapshots_and_clones() {
    let sample = process(10, "browser.exe", 1024, 1.0);
    let row = ProcessRow::from(&sample);
    let cloned = row.clone();
    assert!(Arc::ptr_eq(&sample.exe_path, &row.exe_path));
    assert!(Arc::ptr_eq(&sample.file_description, &row.desc));
    assert!(Arc::ptr_eq(&sample.user, &row.user));
    assert!(Arc::ptr_eq(&cloned.exe_path, &row.exe_path));
    assert!(Arc::ptr_eq(&cloned.desc, &row.desc));
    assert!(Arc::ptr_eq(&cloned.user, &row.user));
}

#[test]
fn primary_port_uses_each_pids_minimum_and_survives_aggregation() {
    let mut snapshot = snapshot(vec![
        process(10, "Editor", 10, 1.0),
        process(20, "EDITOR", 30, 1.0),
        process(30, "editor", 20, 1.0),
        process(40, "Other", 40, 1.0),
    ]);
    snapshot.ports = vec![
        port(10, "Editor", 8080),
        port(10, "Editor", 443),
        port(30, "editor", 80),
        port(999, "missing", 1),
    ];
    let mut state = AppState::new();
    state.apply_snapshot(Arc::new(snapshot));
    let rows = state.visible_rows();
    assert_eq!((rows[0].pid, rows[0].primary_port), (20, Some(80)));
    assert_eq!((rows[1].pid, rows[1].primary_port), (40, None));
    state.mode = ViewMode::Pro;
    let mut values: Vec<_> = state
        .visible_rows()
        .iter()
        .map(|row| (row.pid, row.primary_port))
        .collect();
    values.sort_unstable();
    assert_eq!(
        values,
        vec![(10, Some(443)), (20, None), (30, Some(80)), (40, None)]
    );
    let mut next = state.latest.as_ref().unwrap().as_ref().clone();
    next.ports.clear();
    state.apply_snapshot(Arc::new(next));
    assert!(
        state
            .visible_rows()
            .iter()
            .all(|row| row.primary_port.is_none())
    );
}

#[test]
fn visible_ports_searches_port_name_and_pid_without_changing_order() {
    let mut snapshot = snapshot(vec![]);
    snapshot.ports = vec![
        port(123, "ÉDITOR.exe", 443),
        port(456, "Worker.exe", 8080),
        port(789, "server", 8081),
    ];
    let mut state = AppState::new();
    assert!(state.visible_ports().is_empty());
    state.apply_snapshot(Arc::new(snapshot));
    assert_eq!(state.visible_ports().len(), 3);
    for (query, expected) in [
        ("éditor", vec![123]),
        ("WORK", vec![456]),
        ("23", vec![123]),
        ("808", vec![456, 789]),
        ("443", vec![123]),
        ("absent", vec![]),
    ] {
        state.search_query = query.to_owned();
        assert_eq!(
            state
                .visible_ports()
                .iter()
                .map(|port| port.pid)
                .collect::<Vec<_>>(),
            expected
        );
    }
    state.search_query.clear();
    state.filter = ProcessFilter::HighUsage;
    state.mode = ViewMode::Pro;
    state.tree_view = true;
    assert_eq!(state.visible_ports().len(), 3);
    assert!(std::ptr::eq(
        state.visible_ports()[0],
        &state.latest.as_ref().unwrap().ports[0]
    ));
}

#[test]
fn pro_tree_sorts_roots_and_siblings_for_every_sort_column() {
    let mut state = state(vec![
        tree_process(10, 0, "B root", 80, 1.0),
        tree_process(11, 10, "Z child", 40, 5.0),
        tree_process(12, 10, "A child", 50, 4.0),
        tree_process(13, 12, "grandchild", 100, 10.0),
        tree_process(20, 999, "A root", 60, 2.0),
        tree_process(21, 20, "Z child", 5, 2.0),
        tree_process(22, 20, "A child", 6, 1.0),
    ]);
    state.mode = ViewMode::Pro;
    assert!(!state.tree_view);
    assert!(state.visible_rows().iter().all(|row| row.depth == 0));
    state.tree_view = true;
    assert_eq!(
        tree_positions(&state),
        vec![
            (10, 0),
            (12, 1),
            (13, 2),
            (11, 1),
            (20, 0),
            (22, 1),
            (21, 1)
        ]
    );
    state.sort = SortColumn::Cpu;
    assert_eq!(
        tree_positions(&state),
        vec![
            (20, 0),
            (21, 1),
            (22, 1),
            (10, 0),
            (11, 1),
            (12, 1),
            (13, 2)
        ]
    );
    state.sort = SortColumn::Name;
    state.sort_asc = SortColumn::Name.default_asc();
    assert_eq!(
        tree_positions(&state),
        vec![
            (20, 0),
            (22, 1),
            (21, 1),
            (10, 0),
            (12, 1),
            (13, 2),
            (11, 1)
        ]
    );
    state.mode = ViewMode::Normal;
    assert!(state.visible_rows().iter().all(|row| row.depth == 0));
}

#[test]
fn tree_handles_cycles_self_parents_and_idle_without_duplicates() {
    let mut state = state(vec![
        tree_process(0, 0, "idle", 0, 0.0),
        tree_process(10, 11, "cycle", 10, 0.0),
        tree_process(11, 10, "cycle", 9, 0.0),
        tree_process(12, 11, "leaf", 8, 0.0),
        tree_process(20, 20, "self", 20, 0.0),
        tree_process(30, 0, "root", 30, 0.0),
    ]);
    state.mode = ViewMode::Pro;
    state.tree_view = true;
    assert_eq!(
        tree_positions(&state),
        vec![(30, 0), (20, 0), (0, 0), (10, 0), (11, 1), (12, 2)]
    );
}

#[test]
fn tree_filters_before_linking_and_uses_pid_to_break_sort_ties() {
    let mut parent = tree_process(10, 0, "parent", 10, 1.0);
    parent.group = ProcessGroup::Background;
    let mut state = state(vec![
        parent,
        tree_process(12, 10, "MATCH", 10, 1.0),
        tree_process(11, 10, "match", 10, 1.0),
        tree_process(13, 11, "Match", 10, 1.0),
    ]);
    state.mode = ViewMode::Pro;
    state.tree_view = true;
    state.search_query = "match".to_owned();
    for sort in [SortColumn::Memory, SortColumn::Cpu, SortColumn::Name] {
        state.sort = sort;
        assert_eq!(tree_positions(&state), vec![(11, 0), (13, 1), (12, 0)]);
    }
    state.search_query.clear();
    state.filter = ProcessFilter::App;
    assert_eq!(tree_positions(&state), vec![(11, 0), (13, 1), (12, 0)]);
    state.filter = ProcessFilter::Background;
    assert_eq!(tree_positions(&state), vec![(10, 0)]);
    state.filter = ProcessFilter::HighUsage;
    assert!(state.visible_rows().is_empty());
}

#[test]
fn deep_tree_uses_iterative_traversal_and_saturates_display_depth() {
    let count = u32::from(u16::MAX) + 3;
    let mut state = state(
        (1..=count)
            .map(|pid| tree_process(pid, pid - 1, "node", 0, 0.0))
            .collect(),
    );
    state.mode = ViewMode::Pro;
    state.tree_view = true;
    let rows = state.visible_rows();
    assert_eq!(rows.len(), count as usize);
    assert!(
        rows.iter()
            .enumerate()
            .all(|(index, row)| row.pid as usize == index + 1
                && row.depth == index.min(u16::MAX as usize) as u16)
    );
}

#[test]
fn ring_retains_the_latest_values_in_chronological_order() {
    let mut ring = RingBuffer::<3>::new();
    assert!(ring.is_empty());
    assert_eq!(ring.latest(), 0.0);
    assert!(ring.to_vec().is_empty());
    ring.push(1.0);
    ring.push(2.0);
    assert_eq!(ring.to_vec(), vec![1.0, 2.0]);
    assert_eq!(ring.latest(), 2.0);
    for value in 3..=8 {
        ring.push(value as f32);
    }
    assert_eq!(ring.len(), 3);
    assert_eq!(ring.to_vec(), vec![6.0, 7.0, 8.0]);
    assert_eq!(ring.latest(), 8.0);
}

#[test]
fn zero_and_single_capacity_rings_are_usable() {
    let mut zero = RingBuffer::<0>::new();
    zero.push(1.0);
    assert!(zero.is_empty());
    assert_eq!(zero.latest(), 0.0);
    assert!(zero.to_vec().is_empty());
    let mut one = RingBuffer::<1>::new();
    one.push(1.0);
    one.push(2.0);
    assert_eq!(one.to_vec(), vec![2.0]);
    assert_eq!(one.latest(), 2.0);
}

#[test]
fn publication_keeps_previously_loaded_snapshots_alive() {
    let shared = SharedSnapshot::new();
    assert!(shared.load().is_none());
    let publisher = shared.clone();
    publisher.publish(snapshot(vec![process(1, "first", 1, 1.0)]));
    let first = shared.load().unwrap();
    assert!(Arc::ptr_eq(&first, &shared.load().unwrap()));
    publisher.publish(snapshot(vec![process(2, "second", 2, 2.0)]));
    assert_eq!(shared.load().unwrap().processes[0].pid, 2);
    assert_eq!(first.processes[0].pid, 1);
}

#[test]
fn concurrent_readers_observe_complete_snapshots() {
    let shared = SharedSnapshot::new();
    shared.publish(snapshot(vec![]));
    let writer = shared.clone();
    let handle = thread::spawn(move || {
        for value in 0..1000 {
            let mut next = snapshot(vec![]);
            next.timestamp_ms = value;
            next.summary.uptime_secs = value;
            writer.publish(next);
        }
    });
    for _ in 0..1000 {
        let loaded = shared.load().unwrap();
        if loaded.timestamp_ms != 1000 {
            assert_eq!(loaded.timestamp_ms, loaded.summary.uptime_secs);
        }
    }
    handle.join().unwrap();
    assert_eq!(shared.load().unwrap().timestamp_ms, 999);
}

#[test]
fn paused_state_preserves_snapshot_and_histories_then_resumes() {
    let mut state = state(vec![]);
    let first = state.latest.clone().unwrap();
    assert_eq!(state.cpu_history.latest(), 25.0);
    assert_eq!(state.mem_history.latest(), 25.0);
    assert_eq!(state.disk_history.latest(), 1.5);
    assert_eq!(state.net_history.latest(), 0.75);
    let mut next = snapshot(vec![]);
    next.timestamp_ms = 2_000;
    next.summary.total_cpu_percent = 50.0;
    next.summary.memory_used_bytes = 512;
    next.summary.disk_total_bytes_per_sec = 2 * 1024 * 1024;
    next.summary.net_rx_bytes_per_sec = 1024 * 1024;
    next.summary.net_tx_bytes_per_sec = 2 * 1024 * 1024;
    let next = Arc::new(next);
    state.paused = true;
    state.apply_snapshot(next.clone());
    assert!(Arc::ptr_eq(state.latest.as_ref().unwrap(), &first));
    assert_eq!(state.cpu_history.to_vec(), vec![25.0]);
    assert_eq!(state.mem_history.to_vec(), vec![25.0]);
    assert_eq!(state.disk_history.to_vec(), vec![1.5]);
    assert_eq!(state.net_history.to_vec(), vec![0.75]);
    state.paused = false;
    state.apply_snapshot(next.clone());
    assert!(Arc::ptr_eq(state.latest.as_ref().unwrap(), &next));
    assert_eq!(state.cpu_history.to_vec(), vec![25.0, 50.0]);
    assert_eq!(state.mem_history.to_vec(), vec![25.0, 50.0]);
    assert_eq!(state.disk_history.to_vec(), vec![1.5, 2.0]);
    assert_eq!(state.net_history.to_vec(), vec![0.75, 3.0]);
}

#[test]
fn history_is_capped_at_sixty_and_handles_zero_total_memory() {
    let mut state = AppState::new();
    for value in 0..65 {
        let mut next = snapshot(vec![]);
        next.timestamp_ms = value * 1_000;
        next.summary.total_cpu_percent = value as f32;
        next.summary.memory_total_bytes = 0;
        next.summary.disk_total_bytes_per_sec = value * 1024 * 1024;
        next.summary.net_rx_bytes_per_sec = value * 1024 * 1024;
        next.summary.net_tx_bytes_per_sec = value * 1024 * 1024;
        state.apply_snapshot(Arc::new(next));
    }
    assert_eq!(state.cpu_history.len(), 60);
    assert_eq!(
        state.cpu_history.to_vec(),
        (5..65).map(|n| n as f32).collect::<Vec<_>>()
    );
    assert_eq!(state.mem_history.to_vec(), vec![0.0; 60]);
    assert_eq!(state.disk_history.len(), 60);
    assert_eq!(state.disk_history.to_vec(), state.cpu_history.to_vec());
    assert_eq!(state.net_history.len(), 60);
    assert_eq!(
        state.net_history.to_vec(),
        (5..65).map(|n| (n * 2) as f32).collect::<Vec<_>>()
    );
}

#[test]
fn disk_and_network_histories_start_empty_and_record_zero_rates() {
    let mut state = AppState::new();
    assert!(state.disk_history.is_empty());
    assert!(state.net_history.is_empty());
    let mut next = snapshot(vec![]);
    next.summary = SystemSummary {
        disk_throughput_available: true,
        network_status: velt_core::SampleStatus::Ready,
        ..Default::default()
    };
    state.apply_snapshot(Arc::new(next));
    assert_eq!(state.disk_history.to_vec(), vec![0.0]);
    assert_eq!(state.net_history.to_vec(), vec![0.0]);
}

#[test]
fn network_history_saturates_before_converting_to_megabytes() {
    let mut state = AppState::new();
    let mut next = snapshot(vec![]);
    next.summary.disk_total_bytes_per_sec = u64::MAX;
    next.summary.net_rx_bytes_per_sec = u64::MAX;
    next.summary.net_tx_bytes_per_sec = u64::MAX;
    state.apply_snapshot(Arc::new(next));
    let expected = u64::MAX as f32 / (1024.0 * 1024.0);
    assert_eq!(state.disk_history.latest(), expected);
    assert_eq!(state.net_history.latest(), expected);
}

#[test]
fn normal_mode_aggregates_and_selects_the_largest_individual_process() {
    let mut largest = process(30, "EDITOR.exe", 150, 1.0);
    largest.group = ProcessGroup::Background;
    let mut processes = vec![
        process(10, "Editor.exe", 100, 2.0),
        process(20, "editor.exe", 90, 3.0),
        largest,
    ];
    for process in &mut processes {
        process.is_suspended = true;
    }
    let mut state = state(processes);
    let rows = state.visible_rows();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.pid, 30);
    assert_eq!(row.ppid, 15);
    assert_eq!(row.name, "EDITOR.exe");
    assert_eq!(row.group, ProcessGroup::Background);
    assert_eq!(row.child_count, 3);
    assert_eq!(row.depth, 0);
    assert_eq!(row.cpu_percent, 6.0);
    assert_eq!(row.memory_bytes, 340);
    assert_eq!(row.disk_bytes_per_sec, 30);
    assert_eq!(row.threads, 6);
    assert_eq!(row.handles, 9);
    assert!(row.is_suspended);
    let mut next = state.latest.as_ref().unwrap().as_ref().clone();
    next.processes[1].is_suspended = false;
    state.apply_snapshot(Arc::new(next));
    assert!(!state.visible_rows()[0].is_suspended);
}

#[test]
fn grouped_process_row_marks_efficiency_mode_when_any_child_is_efficient() {
    let mut efficient = process(10, "chrome.exe", 100, 1.0);
    efficient.is_efficiency_mode = true;
    let normal = process(20, "chrome.exe", 200, 2.0);
    let state = state(vec![normal, efficient]);
    let rows = state.visible_rows();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].is_efficiency_mode);
}

#[test]
fn equal_memory_representatives_are_deterministic() {
    let state = state(vec![process(20, "A", 100, 1.0), process(10, "a", 100, 2.0)]);
    assert_eq!(pids(&state), vec![10]);
}

#[test]
fn pro_mode_keeps_individual_process_values() {
    let mut state = state(vec![
        process(10, "same", 100, 1.0),
        process(20, "same", 200, 2.0),
    ]);
    state.mode = ViewMode::Pro;
    let rows = state.visible_rows();
    assert_eq!(pids(&state), vec![20, 10]);
    assert_eq!(rows[0].memory_bytes, 200);
    assert_eq!(rows[1].cpu_percent, 1.0);
    assert!(
        rows.iter()
            .all(|row| row.child_count == 1 && row.depth == 0)
    );
}

#[test]
fn high_usage_thresholds_are_inclusive_and_applied_after_aggregation() {
    let limit = 512 * 1024 * 1024;
    let mut state = state(vec![
        process(1, "cpu", 1, 3.0),
        process(2, "memory", limit, 0.0),
        process(3, "below", limit - 1, 2.99),
        process(4, "combined", 1, 1.5),
        process(5, "COMBINED", 1, 1.5),
    ]);
    state.filter = ProcessFilter::HighUsage;
    assert_eq!(pids(&state), vec![2, 4, 1]);
    state.mode = ViewMode::Pro;
    assert_eq!(pids(&state), vec![2, 1]);
}

#[test]
fn group_filters_and_case_insensitive_name_or_pid_search_compose() {
    let mut background = process(456, "Worker.exe", 20, 1.0);
    background.group = ProcessGroup::Background;
    let mut system = process(4, "System", 30, 1.0);
    system.group = ProcessGroup::System;
    let mut state = state(vec![
        process(123, "ÉDITOR.exe", 10, 1.0),
        background,
        system,
    ]);
    state.filter = ProcessFilter::App;
    assert_eq!(pids(&state), vec![123]);
    state.search_query = "éditor".to_owned();
    assert_eq!(pids(&state), vec![123]);
    state.search_query = "23".to_owned();
    assert_eq!(pids(&state), vec![123]);
    state.filter = ProcessFilter::Background;
    assert!(pids(&state).is_empty());
    state.search_query = "WORK".to_owned();
    assert_eq!(pids(&state), vec![456]);
    state.search_query.clear();
    state.filter = ProcessFilter::System;
    assert_eq!(pids(&state), vec![4]);
    state.filter = ProcessFilter::All;
    state.search_query = "4".to_owned();
    assert_eq!(pids(&state), vec![4, 456]);
}

#[test]
fn sorts_by_memory_cpu_and_case_insensitive_name() {
    let mut state = state(vec![
        process(1, "zebra", 30, 1.0),
        process(2, "Beta", 20, 3.0),
        process(3, "alpha", 10, 2.0),
    ]);
    assert_eq!(pids(&state), vec![1, 2, 3]);
    state.sort = SortColumn::Cpu;
    assert_eq!(pids(&state), vec![2, 3, 1]);
    state.sort = SortColumn::Name;
    state.sort_asc = SortColumn::Name.default_asc();
    assert_eq!(pids(&state), vec![3, 2, 1]);
    assert!(AppState::new().visible_rows().is_empty());
}

#[test]
fn collector_publishes_before_notification_and_stops_without_waiting_for_interval() {
    let shared = SharedSnapshot::new();
    let observer = shared.clone();
    let (sender, receiver) = mpsc::channel();
    let mut collector = CollectorLoop::start(
        shared,
        60_000,
        Box::new(move || {
            let _ = sender.send(observer.load().map(|s| s.summary.telemetry_pending));
        }),
    )
    .unwrap();
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(10)).unwrap(),
        Some(true)
    );
    // Measure wakeup from the sampling wait, after telemetry initialization finishes.
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(10)).unwrap(),
        Some(false)
    );
    let start = Instant::now();
    collector.stop();
    collector.stop();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn dropping_collector_joins_the_worker_and_stops_callbacks() {
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    let (sender, receiver) = mpsc::channel();
    let mut collector = CollectorLoop::start(
        SharedSnapshot::new(),
        1,
        Box::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            let _ = sender.send(());
        }),
    )
    .unwrap();
    receiver.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(collector.stop_with_timeout(Duration::from_secs(10)));
    drop(collector);
    let final_count = count.load(Ordering::SeqCst);
    assert!(final_count > 0);
    assert_eq!(Arc::strong_count(&count), 1);
    assert_eq!(receiver.try_iter().count(), final_count - 1);
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn normal_mode_group_expansion_inserts_sorted_children_and_collapses() {
    let mut app = state(vec![
        process(10, "chrome.exe", 100, 1.0),
        process(20, "chrome.exe", 300, 3.0),
        process(30, "notepad.exe", 50, 0.5),
    ]);
    assert!(matches!(app.drawer_tab, DrawerTab::Overview));
    let collapsed = app.visible_process_items();
    assert_eq!(collapsed.len(), 3);
    assert!(collapsed[0].category_header.is_some());
    assert!(collapsed[1].has_children && !collapsed[1].is_expanded);

    app.toggle_group_expanded("Chrome.exe");
    let expanded = app.visible_process_items();
    assert_eq!(expanded.len(), 5);
    assert!(expanded[1].is_expanded && !expanded[1].is_group_child);
    assert!(expanded[2].is_group_child && expanded[2].row.pid == 20);
    assert!(expanded[3].is_group_child && expanded[3].row.pid == 10);
    assert!(!expanded[4].is_group_child && expanded[4].row.pid == 30);

    app.toggle_group_expanded("chrome.exe");
    assert_eq!(app.visible_process_items().len(), 3);
}

#[test]
fn pro_tree_collapse_hides_descendants() {
    let mut app = state(vec![
        tree_process(10, 0, "root.exe", 500, 5.0),
        tree_process(20, 10, "child.exe", 200, 2.0),
        tree_process(30, 20, "leaf.exe", 100, 1.0),
    ]);
    app.mode = ViewMode::Pro;
    app.tree_view = true;
    assert_eq!(app.visible_process_items().len(), 3);
    app.toggle_tree_node(10);
    let items = app.visible_process_items();
    assert_eq!(items.len(), 1);
    assert!(items[0].has_children && !items[0].is_expanded);
}

#[test]
fn service_search_filters_by_name_pid_and_description() {
    let services = vec![
        ServiceInfo {
            name: "sshd".to_owned(),
            display_name: "OpenSSH".to_owned(),
            pid: Some(20),
            status: velt_core::ServiceStatus::Running,
            start_type: velt_core::ServiceStartType::Auto,
            description: "SSH Server".to_owned(),
        },
        ServiceInfo {
            name: "Spooler".to_owned(),
            display_name: "Print Spooler".to_owned(),
            pid: None,
            status: velt_core::ServiceStatus::Stopped,
            start_type: velt_core::ServiceStartType::Manual,
            description: "Printing".to_owned(),
        },
    ];
    let mut app = state(vec![]);
    app.search_query = "ssh".to_owned();
    assert_eq!(app.visible_services(&services).len(), 1);
    app.search_query = "20".to_owned();
    assert_eq!(app.visible_services(&services).len(), 1);
}

#[test]
fn colon_port_search_matches_all_ports_exactly_and_not_the_group_representative() {
    let mut snap = snapshot(vec![
        process(10, "web.exe", 500, 1.0),
        process(20, "web.exe", 600, 1.0),
    ]);
    snap.ports = vec![
        port(10, "web.exe", 8080),
        port(10, "web.exe", 3000),
        port(20, "web.exe", 80),
    ];
    let mut app = AppState::new();
    app.apply_snapshot(Arc::new(snap));
    for (query, pid) in [(":8080", 10), (":3000", 10), (":80", 20), ("20", 20)] {
        app.search_query = query.to_owned();
        assert_eq!(pids(&app), [pid]);
    }
    app.search_query = ":808".to_owned();
    assert!(app.visible_rows().is_empty());
}

#[test]
fn isolated_projection_unicode_group_tracks_one_identity_and_reveals_hidden_member() {
    let mut a = process(22, "Éditeur.exe", 1, 0.0);
    a.category = ProcessCategory::App;
    a.command_line = Arc::from("first");
    a.integrity = "low".into();
    a.window_title = "first title".into();
    let mut b = process(23, "ÉDITEUR.EXE", 100, 0.0);
    b.category = ProcessCategory::Background;
    b.command_line = Arc::from("second");
    b.integrity = "high".into();
    b.file_version = Arc::from("two");
    for processes in [vec![a.clone(), b.clone()], vec![b.clone(), a.clone()]] {
        let mut app = state(processes);
        app.mode = ViewMode::Normal;
        let row = app.visible_rows().pop().unwrap();
        assert_eq!(row.pid, 23);
        assert_eq!(row.command_line, b.command_line);
        assert_eq!(row.integrity, b.integrity);
        assert_eq!(row.file_version, b.file_version);
        assert!(row.window_title.is_empty());
        app.collapsed_categories[ProcessCategory::App.index()] = true;
        app.leak_filter_only = true;
        assert!(app.reveal_process(23));
        assert!(!app.leak_filter_only);
        let items = app.visible_process_items();
        assert_eq!(items.iter().filter(|i| i.is_group_child).count(), 2);
        assert!(
            items
                .iter()
                .any(|i| i.focus_key(app.mode) == Some((23, b.create_time)))
        );
        app.search_query = "22".into();
        assert_eq!(pids(&app), [22]);
    }
}

#[test]
fn lifecycle_flash_tracks_new_and_exited_processes_for_two_seconds() {
    let mut app = AppState::new();
    let mut s1 = snapshot(vec![process(10, "a.exe", 100, 1.0)]);
    s1.timestamp_ms = 1000;
    app.apply_snapshot(Arc::new(s1));
    assert!(app.new_pids.is_empty());

    let mut s2 = snapshot(vec![process(20, "b.exe", 200, 2.0)]);
    s2.timestamp_ms = 2000;
    app.apply_snapshot(Arc::new(s2));
    let items = app.visible_process_items();
    assert!(
        items
            .iter()
            .any(|i| i.row.pid == 20 && i.lifecycle == LifecycleState::New)
    );
    assert!(
        items
            .iter()
            .any(|i| i.row.pid == 10 && i.lifecycle == LifecycleState::Exited)
    );

    let mut s3 = snapshot(vec![process(20, "b.exe", 200, 2.0)]);
    s3.timestamp_ms = 5000;
    app.apply_snapshot(Arc::new(s3));
    let later = app.visible_process_items();
    assert_eq!(later.len(), 2);
    assert!(later[0].category_header.is_some());
    assert_eq!(later[1].lifecycle, LifecycleState::Normal);
}

#[test]
fn process_row_display_name_and_status_label_prioritize_friendly_names_and_states() {
    let mut sample = process(100, "chrome.exe", 1024, 2.0);
    sample.file_description = "Google Chrome".into();
    sample.window_title = "Velt - GitHub".to_owned();
    sample.is_efficiency_mode = true;

    let row = ProcessRow::from(&sample);
    assert_eq!(row.display_name(), ("Velt - GitHub", Some("chrome.exe")));
    assert_eq!(row.status_label(), Some("效率模式"));

    let mut hung_row = row.clone();
    hung_row.is_hung = true;
    assert_eq!(hung_row.status_label(), Some("无响应"));

    let mut desc_only = process(101, "svchost.exe", 512, 0.5);
    desc_only.file_description = "Windows 服务主进程".into();
    let row2 = ProcessRow::from(&desc_only);
    assert_eq!(
        row2.display_name(),
        ("Windows 服务主进程", Some("svchost.exe"))
    );
    assert_eq!(row2.status_label(), None);

    let mut gpu_child = process(102, "msedge.exe", 512, 0.5);
    gpu_child.file_description = "Microsoft Edge".into();
    gpu_child.subprocess_role = "GPU 进程".to_owned();
    let row3 = ProcessRow::from(&gpu_child);
    assert_eq!(row3.display_name(), ("GPU 进程", Some("msedge.exe")));
}

#[test]
fn view_rev_increments_on_snapshot_and_expand_toggle() {
    let mut state = AppState::new();
    let initial = state.view_rev;
    state.apply_snapshot(Arc::new(snapshot(vec![process(10, "a.exe", 100, 1.0)])));
    assert_ne!(state.view_rev, initial);
    let after_snap = state.view_rev;
    state.toggle_group_expanded("a.exe");
    assert_ne!(state.view_rev, after_snap);
}

#[test]
fn toggle_sort_uses_task_manager_default_directions_and_flips_on_second_click() {
    let mut state = AppState::new();
    assert_eq!(state.sort, SortColumn::Memory);
    assert!(!state.sort_asc);

    for numeric in [
        SortColumn::Disk,
        SortColumn::Cpu,
        SortColumn::Net,
        SortColumn::Pid,
        SortColumn::Port,
        SortColumn::Gpu,
        SortColumn::Threads,
        SortColumn::Memory,
    ] {
        // Ensure we switch from a different column first so first click sets default.
        state.sort = SortColumn::Name;
        state.sort_asc = true;
        state.toggle_sort(numeric);
        assert_eq!(state.sort, numeric);
        assert!(!state.sort_asc, "{numeric:?} should default to descending");
        state.toggle_sort(numeric);
        assert!(state.sort_asc, "{numeric:?} should flip to ascending");
    }

    for text_col in [
        SortColumn::Name,
        SortColumn::Status,
        SortColumn::User,
        SortColumn::Arch,
        SortColumn::Description,
    ] {
        state.sort = SortColumn::Memory;
        state.sort_asc = false;
        state.toggle_sort(text_col);
        assert_eq!(state.sort, text_col);
        assert!(state.sort_asc, "{text_col:?} should default to ascending");
        state.toggle_sort(text_col);
        assert!(!state.sort_asc, "{text_col:?} should flip to descending");
    }
}

#[test]
fn all_process_and_detail_columns_sort_accurately_in_both_directions() {
    let mut p1 = process(100, "beta.exe", 300, 10.0);
    p1.disk_bytes_per_sec = 500;
    p1.net_bps = 100;
    p1.gpu_percent = 2.0;
    p1.threads = 8;
    p1.handles = 100;
    p1.user = "SYSTEM".into();
    p1.arch = "x64".to_owned();
    p1.file_description = "Zeta Service".into();

    let mut p2 = process(300, "alpha.exe", 100, 30.0);
    p2.disk_bytes_per_sec = 1500;
    p2.net_bps = 900;
    p2.gpu_percent = 12.0;
    p2.threads = 24;
    p2.handles = 300;
    p2.is_suspended = true;
    p2.user = "Alice".into();
    p2.arch = "ARM64".to_owned();
    p2.file_description = "Alpha App".into();

    let mut p3 = process(200, "gamma.exe", 200, 20.0);
    p3.disk_bytes_per_sec = 1000;
    p3.net_bps = 400;
    p3.gpu_percent = 5.0;
    p3.threads = 16;
    p3.handles = 200;
    p3.is_hung = true;
    p3.user = "Bob".into();
    p3.arch = "x86".to_owned();
    p3.file_description = "Mid Tool".into();

    let mut app = AppState::new();
    app.mode = ViewMode::Pro;
    app.apply_snapshot(Arc::new(SystemSnapshot {
        timestamp_ms: 1000,
        summary: SystemSummary::default(),
        processes: vec![p1, p2, p3],
        ports: vec![port(100, "beta.exe", 443), port(200, "gamma.exe", 8080)],
    }));

    let pids = |s: &AppState| -> Vec<u32> { s.visible_rows().iter().map(|r| r.pid).collect() };

    app.toggle_sort(SortColumn::Disk);
    assert_eq!(pids(&app), vec![300, 200, 100]);
    app.toggle_sort(SortColumn::Disk);
    assert_eq!(pids(&app), vec![100, 200, 300]);

    app.toggle_sort(SortColumn::Cpu);
    assert_eq!(pids(&app), vec![300, 200, 100]);
    app.toggle_sort(SortColumn::Cpu);
    assert_eq!(pids(&app), vec![100, 200, 300]);

    app.toggle_sort(SortColumn::Net);
    assert_eq!(pids(&app), vec![300, 200, 100]);
    app.toggle_sort(SortColumn::Net);
    assert_eq!(pids(&app), vec![100, 200, 300]);

    app.toggle_sort(SortColumn::Memory);
    assert_eq!(pids(&app), vec![100, 200, 300]);
    app.toggle_sort(SortColumn::Memory);
    assert_eq!(pids(&app), vec![300, 200, 100]);

    app.toggle_sort(SortColumn::Pid);
    assert_eq!(pids(&app), vec![300, 200, 100]);
    app.toggle_sort(SortColumn::Pid);
    assert_eq!(pids(&app), vec![100, 200, 300]);

    app.toggle_sort(SortColumn::Name);
    assert_eq!(pids(&app), vec![300, 100, 200]);
    app.toggle_sort(SortColumn::Name);
    assert_eq!(pids(&app), vec![200, 100, 300]);

    // Port keeps bound processes first in both directions, with None (300) at the end.
    app.toggle_sort(SortColumn::Port);
    assert_eq!(pids(&app), vec![200, 100, 300]);
    app.toggle_sort(SortColumn::Port);
    assert_eq!(pids(&app), vec![100, 200, 300]);

    app.toggle_sort(SortColumn::User);
    assert_eq!(pids(&app), vec![300, 200, 100]); // Alice, Bob, SYSTEM
    app.toggle_sort(SortColumn::User);
    assert_eq!(pids(&app), vec![100, 200, 300]);

    app.toggle_sort(SortColumn::Arch);
    assert_eq!(pids(&app), vec![300, 100, 200]); // ARM64, x64, x86
    app.toggle_sort(SortColumn::Description);
    assert_eq!(pids(&app), vec![300, 200, 100]); // Alpha, Mid, Zeta
}

#[test]
fn pro_tree_sorts_roots_and_siblings_in_both_directions() {
    let mut r1 = tree_process(10, 0, "B root", 80, 1.0);
    r1.disk_bytes_per_sec = 200;
    let mut c1 = tree_process(11, 10, "Z child", 40, 5.0);
    c1.disk_bytes_per_sec = 900;
    let mut c2 = tree_process(12, 10, "A child", 50, 4.0);
    c2.disk_bytes_per_sec = 300;
    let mut r2 = tree_process(20, 0, "A root", 60, 2.0);
    r2.disk_bytes_per_sec = 800;

    let mut app = state(vec![r1, c1, c2, r2]);
    app.mode = ViewMode::Pro;
    app.tree_view = true;

    app.toggle_sort(SortColumn::Disk);
    assert_eq!(
        tree_positions(&app),
        vec![(20, 0), (10, 0), (11, 1), (12, 1)]
    );
    app.toggle_sort(SortColumn::Disk);
    assert_eq!(
        tree_positions(&app),
        vec![(10, 0), (12, 1), (11, 1), (20, 0)]
    );
}

#[test]
fn unplugged_disk_clears_selection_and_does_not_reuse_old_history() {
    let mut app = AppState::new();
    let mut snap = snapshot(vec![]);
    snap.summary.disks = vec![velt_core::DiskSample {
        instance: "1 D:".into(),
        active_available: true,
        throughput_available: true,
        read_bytes_per_sec: 10 * 1024 * 1024,
        ..Default::default()
    }];
    app.apply_snapshot(Arc::new(snap.clone()));
    app.select_disk(Some("1 D:".into()));
    assert_eq!(app.active_disk_history().latest(), 10.0);
    snap.summary.disks.clear();
    snap.summary.disk_total_bytes_per_sec = 2 * 1024 * 1024;
    app.apply_snapshot(Arc::new(snap.clone()));
    assert!(app.selected_disk_instance.is_none());
    assert!(!app.disk_histories.contains_key("1 D:"));
    assert_eq!(app.active_disk_history().latest(), 2.0);
    snap.summary.disks.push(velt_core::DiskSample {
        instance: "1 D:".into(),
        throughput_available: true,
        ..Default::default()
    });
    app.apply_snapshot(Arc::new(snap));
    app.select_disk(Some("1 D:".into()));
    assert_eq!(app.active_disk_history().to_vec(), vec![0.0]);
}

#[test]
fn unavailable_disk_sample_does_not_add_zero_history() {
    let mut app = AppState::new();
    let mut snap = snapshot(vec![]);
    snap.summary.disk_throughput_available = false;
    app.apply_snapshot(Arc::new(snap.clone()));
    assert!(app.disk_history.is_empty());
    snap.summary.disk_throughput_available = true;
    snap.summary.disk_total_bytes_per_sec = 0;
    app.apply_snapshot(Arc::new(snap));
    assert_eq!(app.disk_history.to_vec(), vec![0.0]);
}

#[test]
fn grouped_gpu_uses_busiest_summed_device_engine_not_sum_of_pid_maxima() {
    use velt_core::GpuProcessEngine;
    let mut a = process(10, "app.exe", 100, 0.0);
    let mut b = process(20, "APP.exe", 100, 0.0);
    a.gpu_percent = 40.0;
    b.gpu_percent = 50.0;
    let processes = [a, b];
    let sample = |pid, luid, physical, engine, pct| GpuProcessEngine {
        pid,
        luid,
        physical,
        engine,
        utilization_percent: pct,
    };
    let mut engines = vec![
        sample(10, 1, 0, 0, 40.0),
        sample(10, 1, 0, 1, 10.0),
        sample(20, 1, 0, 0, 30.0),
        sample(20, 1, 0, 1, 50.0),
        sample(20, 2, 0, 0, 60.0),
        sample(10, 1, 1, 0, 65.0),
        sample(999, 1, 0, 0, 100.0),
    ];
    assert_eq!(
        aggregate(&processes, &HashMap::new(), &engines)[0].gpu_percent,
        70.0
    );
    engines.push(sample(20, 1, 0, 0, 50.0));
    assert_eq!(
        aggregate(&processes, &HashMap::new(), &engines)[0].gpu_percent,
        100.0
    );
}

#[test]
fn multi_gpu_and_multi_disk_selection_keep_independent_histories() {
    let mut app = AppState::new();
    let mut snap = snapshot(vec![process(10, "a.exe", 100, 1.0)]);
    snap.summary.gpus = vec![
        velt_core::GpuAdapterSample {
            luid: 1001,
            name: "NVIDIA RTX".to_owned(),
            utilization_percent: 42.0,
            ..Default::default()
        },
        velt_core::GpuAdapterSample {
            luid: 2002,
            name: "Intel UHD".to_owned(),
            utilization_percent: 12.0,
            ..Default::default()
        },
    ];
    snap.summary.disks = vec![
        velt_core::DiskSample {
            instance: "0 C:".to_owned(),
            active_available: true,
            throughput_available: true,
            active_percent: 15.0,
            read_bytes_per_sec: 10 * 1024 * 1024,
            write_bytes_per_sec: 5 * 1024 * 1024,
        },
        velt_core::DiskSample {
            instance: "1 D:".to_owned(),
            active_available: true,
            throughput_available: true,
            active_percent: 65.0,
            read_bytes_per_sec: 40 * 1024 * 1024,
            write_bytes_per_sec: 20 * 1024 * 1024,
        },
    ];
    snap.summary.disk_throughput_available = true;
    snap.summary.disk_total_bytes_per_sec = 75 * 1024 * 1024;
    app.apply_snapshot(Arc::new(snap));

    assert_eq!(app.active_gpu_history().latest(), 42.0);
    app.select_gpu(Some(2002));
    assert_eq!(app.active_gpu_history().latest(), 12.0);
    assert_eq!(
        app.active_gpu(&app.latest.as_ref().unwrap().summary)
            .unwrap()
            .name,
        "Intel UHD"
    );

    assert_eq!(app.active_disk_history().latest(), 75.0);
    app.select_disk(Some("1 D:".to_owned()));
    assert_eq!(app.active_disk_history().latest(), 60.0);
    assert_eq!(
        app.active_disk(&app.latest.as_ref().unwrap().summary)
            .unwrap()
            .instance,
        "1 D:"
    );
}

#[test]
fn category_grouping_orders_sorts_collapses_and_hides_empty_groups() {
    let mut app = AppState::new();

    let mut chrome = process(100, "chrome.exe", 500, 10.0);
    chrome.category = ProcessCategory::App;
    chrome.has_visible_window = true;

    let mut code = process(101, "Code.exe", 900, 5.0);
    code.category = ProcessCategory::App;
    code.has_visible_window = true;

    let mut node = process(200, "node.exe", 300, 2.0);
    node.category = ProcessCategory::Background;

    let mut claude = process(201, "claude.exe", 700, 4.0);
    claude.category = ProcessCategory::Background;

    let mut svchost = process(300, "svchost.exe", 150, 1.0);
    svchost.category = ProcessCategory::Windows;

    app.apply_snapshot(Arc::new(snapshot(vec![
        svchost, node, chrome, claude, code,
    ])));

    let items = app.visible_process_items();
    assert_eq!(items.len(), 8);
    assert_eq!(
        items[0].category_header,
        Some(CategoryHeader {
            category: ProcessCategory::App,
            count: 2,
            collapsed: false,
        })
    );
    assert_eq!(items[1].row.pid, 101);
    assert_eq!(items[2].row.pid, 100);
    assert_eq!(
        items[3].category_header,
        Some(CategoryHeader {
            category: ProcessCategory::Background,
            count: 2,
            collapsed: false,
        })
    );
    assert_eq!(items[4].row.pid, 201);
    assert_eq!(items[5].row.pid, 200);
    assert_eq!(
        items[6].category_header,
        Some(CategoryHeader {
            category: ProcessCategory::Windows,
            count: 1,
            collapsed: false,
        })
    );
    assert_eq!(items[7].row.pid, 300);

    // Flipping sort direction reverses within each group without changing category order.
    app.toggle_sort(SortColumn::Memory);
    let asc_items = app.visible_process_items();
    assert_eq!(asc_items[1].row.pid, 100);
    assert_eq!(asc_items[2].row.pid, 101);
    assert_eq!(asc_items[4].row.pid, 200);
    assert_eq!(asc_items[5].row.pid, 201);

    // Collapsing Background hides only its rows while keeping its header.
    app.toggle_category_collapsed(ProcessCategory::Background);
    let collapsed_items = app.visible_process_items();
    assert_eq!(collapsed_items.len(), 6);
    assert!(collapsed_items[3].category_header.unwrap().collapsed);
    assert_eq!(
        collapsed_items[4].category_header.unwrap().category,
        ProcessCategory::Windows
    );

    // Search filtering hides empty groups automatically.
    app.search_query = "claude".to_owned();
    let filtered_items = app.visible_process_items();
    assert_eq!(filtered_items.len(), 1);
    assert_eq!(
        filtered_items[0].category_header,
        Some(CategoryHeader {
            category: ProcessCategory::Background,
            count: 1,
            collapsed: true,
        })
    );
    app.toggle_category_collapsed(ProcessCategory::Background);
    let expanded_filtered = app.visible_process_items();
    assert_eq!(expanded_filtered.len(), 2);
    assert_eq!(expanded_filtered[1].row.pid, 201);

    // System filter keeps only Windows/System category and hides empty App/Background groups.
    app.search_query.clear();
    app.filter = ProcessFilter::System;
    let sys_items = app.visible_process_items();
    assert_eq!(sys_items.len(), 2);
    assert_eq!(
        sys_items[0].category_header,
        Some(CategoryHeader {
            category: ProcessCategory::Windows,
            count: 1,
            collapsed: false,
        })
    );
    assert_eq!(sys_items[1].row.pid, 300);

    // Switching to Pro+tree_view returns a flat/tree list without category headers.
    app.filter = ProcessFilter::All;
    app.mode = ViewMode::Pro;
    app.tree_view = true;
    assert!(
        app.visible_process_items()
            .iter()
            .all(|i| i.category_header.is_none())
    );
}

#[test]
fn telemetry_pending_snapshot_does_not_push_fake_history_samples() {
    let mut app = AppState::new();
    let mut pending_summary = velt_core::SystemSummary {
        telemetry_pending: true,
        memory_total_bytes: 16 * 1024 * 1024 * 1024,
        memory_used_bytes: 8 * 1024 * 1024 * 1024,
        ..Default::default()
    };
    app.apply_snapshot(Arc::new(SystemSnapshot {
        timestamp_ms: 1000,
        summary: pending_summary.clone(),
        processes: vec![process(10, "app.exe", 1024, 0.0)],
        ports: Vec::new(),
    }));
    assert!(app.latest.is_some());
    assert_eq!(app.cpu_history.len(), 0);
    assert_eq!(app.disk_history.len(), 0);
    assert_eq!(app.gpu_history.len(), 0);

    pending_summary.telemetry_pending = false;
    pending_summary.disk_throughput_available = true;
    pending_summary.total_cpu_percent = 12.5;
    app.apply_snapshot(Arc::new(SystemSnapshot {
        timestamp_ms: 2000,
        summary: pending_summary,
        processes: vec![process(10, "app.exe", 1024, 5.0)],
        ports: Vec::new(),
    }));
    assert_eq!(app.cpu_history.len(), 1);
    assert_eq!(app.disk_history.len(), 1);
    assert_eq!(app.gpu_history.len(), 1);
}

#[test]
fn ctrl_frozen_defers_snapshots_until_unfrozen_without_dropping_latest() {
    let mut app = AppState::new();
    app.apply_snapshot(Arc::new(SystemSnapshot {
        timestamp_ms: 1000,
        summary: velt_core::SystemSummary::default(),
        processes: vec![process(10, "first.exe", 1024, 1.0)],
        ports: Vec::new(),
    }));
    let rev_before = app.view_rev;

    assert!(app.set_ctrl_frozen(true));
    assert!(!app.set_ctrl_frozen(true));

    app.apply_snapshot(Arc::new(SystemSnapshot {
        timestamp_ms: 2000,
        summary: velt_core::SystemSummary::default(),
        processes: vec![process(20, "skipped.exe", 2048, 2.0)],
        ports: Vec::new(),
    }));
    app.apply_snapshot(Arc::new(SystemSnapshot {
        timestamp_ms: 3000,
        summary: velt_core::SystemSummary::default(),
        processes: vec![process(30, "latest.exe", 4096, 3.0)],
        ports: Vec::new(),
    }));
    assert_eq!(app.view_rev, rev_before);
    assert_eq!(app.latest.as_ref().unwrap().processes[0].pid, 10);

    assert!(app.set_ctrl_frozen(false));
    assert_eq!(app.view_rev, rev_before + 1);
    assert_eq!(app.latest.as_ref().unwrap().processes[0].pid, 30);

    app.paused = true;
    assert!(app.set_ctrl_frozen(true));
    assert!(app.set_ctrl_frozen(false));
    assert_eq!(app.view_rev, rev_before + 1);
}

#[test]
fn reveal_process_clears_occluding_filters_and_expands_collapsed_groups_and_tree() {
    let mut app = AppState::new();
    let mut parent = process(100, "parent.exe", 2048, 1.0);
    parent.category = ProcessCategory::Background;
    let mut child_a = process(200, "worker.exe", 4096, 2.0);
    child_a.ppid = 100;
    child_a.category = ProcessCategory::Background;
    let mut child_b = process(201, "worker.exe", 1024, 0.5);
    child_b.ppid = 100;
    child_b.category = ProcessCategory::Background;

    app.apply_snapshot(Arc::new(SystemSnapshot {
        timestamp_ms: 1000,
        summary: velt_core::SystemSummary::default(),
        processes: vec![parent, child_a, child_b],
        ports: Vec::new(),
    }));

    // Normal mode: collapsed category + collapsed group + occluding search/filter
    app.mode = ViewMode::Normal;
    app.collapsed_categories[ProcessCategory::Background.index()] = true;
    app.filter = ProcessFilter::App;
    app.search_query = "unrelated".to_owned();
    assert!(app.reveal_process(201));
    assert_eq!(app.selected_pid(), Some(201));
    assert_eq!(app.filter, ProcessFilter::All);
    assert!(app.search_query.is_empty());
    assert!(!app.collapsed_categories[ProcessCategory::Background.index()]);
    assert!(
        app.visible_process_items()
            .iter()
            .any(|item| item.row.pid == 201)
    );

    // Pro tree mode: collapsed parent + occluding filter
    app.mode = ViewMode::Pro;
    app.tree_view = true;
    app.toggle_tree_node(100);
    app.filter = ProcessFilter::HighUsage;
    assert!(app.reveal_process(200));
    assert_eq!(app.filter, ProcessFilter::All);
    assert!(!app.collapsed_tree_pids.iter().any(|&(pid, _)| pid == 100));
    assert!(
        app.visible_process_items()
            .iter()
            .any(|item| item.row.pid == 200)
    );

    assert!(!app.reveal_process(999_999));
}

#[path = "anomaly_tests.rs"]
mod anomaly_tests;

#[test]
fn csv_escaping_and_export_formatting_follow_rfc4180_with_utf8_bom() {
    let mut out = String::new();
    write_csv_field(&mut out, "plain");
    out.push(',');
    write_csv_field(&mut out, "a,b");
    out.push(',');
    write_csv_field(&mut out, "say \"hi\"");
    out.push(',');
    write_csv_field(&mut out, "line1\nline2");
    assert_eq!(out, "plain,\"a,b\",\"say \"\"hi\"\"\",\"line1\nline2\"");

    let mut snap = snapshot(vec![process(
        42,
        "app, \"test\".exe",
        64 * 1024 * 1024,
        12.5,
    )]);
    snap.processes[0].threads = 8;
    let mut app = AppState::new();
    app.mode = ViewMode::Pro;
    app.apply_snapshot(Arc::new(snap));
    let items = app.visible_process_items();
    let csv = export_processes_csv(
        &items,
        ProcessCsvColumns {
            show_pid: true,
            show_status: true,
            show_gpu: false,
            show_disk: false,
            show_net: false,
            show_threads: true,
        },
    );
    assert!(csv.starts_with(UTF8_BOM));
    let body = csv.trim_start_matches(UTF8_BOM);
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines[0], "名称,PID,状态,CPU,内存,线程");
    assert!(lines[1].starts_with("\"app, \"\"test\"\".exe\",42,运行中,12.5%,64.0 MB,8"));

    let svc = velt_core::ServiceInfo {
        name: "Spooler".to_owned(),
        display_name: "Print, Spooler".to_owned(),
        pid: Some(1234),
        status: velt_core::ServiceStatus::Running,
        start_type: velt_core::ServiceStartType::Auto,
        description: "Manages \"print\" jobs".to_owned(),
    };
    let svc_csv = export_services_csv(&[&svc]);
    assert!(svc_csv.starts_with(UTF8_BOM));
    assert!(svc_csv.contains("\"Print, Spooler\",1234,运行中,自动,\"Manages \"\"print\"\" jobs\""));

    let startup = velt_core::StartupItem {
        id: "hkcu:demo".to_owned(),
        name: "Demo".to_owned(),
        command: "\"C:\\Program Files\\Demo\\demo.exe\" --min".to_owned(),
        source: velt_core::StartupSource::RegistryCurrentUser,
        enabled: true,
    };
    let st_csv = export_startup_csv(&[startup]);
    assert!(st_csv.starts_with(UTF8_BOM));
    assert!(st_csv.contains("Demo,HKCU Run,已启用"));

    let p = port(42, "web.exe", 8080);
    let p_csv = export_ports_csv(&[&p]);
    assert!(p_csv.starts_with(UTF8_BOM));
    assert!(p_csv.contains("TCP,127.0.0.1,8080"));
}

#[test]
fn hover_pause_sort_stabilizes_row_order_while_updating_metrics() {
    let mut app = AppState::new();
    app.mode = ViewMode::Pro;
    app.sort = SortColumn::Cpu;
    let mut s1 = snapshot(vec![
        process(10, "alpha.exe", 100, 35.0),
        process(20, "beta.exe", 200, 10.0),
    ]);
    s1.timestamp_ms = 1000;
    app.apply_snapshot(Arc::new(s1));
    let prev = app.visible_process_items();
    let prev_pids: Vec<u32> = prev
        .iter()
        .filter(|i| i.category_header.is_none())
        .map(|i| i.row.pid)
        .collect();
    assert_eq!(prev_pids, vec![10, 20]);

    // Next snapshot reverses CPU usage: pid 20 is now higher, plus a new pid 30 arrives.
    let mut s2 = snapshot(vec![
        process(10, "alpha.exe", 100, 5.0),
        process(20, "beta.exe", 200, 80.0),
        process(30, "gamma.exe", 300, 90.0),
    ]);
    s2.timestamp_ms = 2000;
    app.apply_snapshot(Arc::new(s2));
    let mut next = app.visible_process_items();
    let next_first_pid = next
        .iter()
        .find(|i| i.category_header.is_none())
        .map(|i| i.row.pid);
    assert_eq!(next_first_pid, Some(30));

    stabilize_process_list_order(&prev, &mut next);
    let rows: Vec<_> = next
        .iter()
        .filter(|i| i.category_header.is_none())
        .collect();
    let pids: Vec<u32> = rows.iter().map(|i| i.row.pid).collect();
    assert_eq!(pids, vec![10, 20, 30]);
    assert!((rows[0].row.cpu_percent - 5.0).abs() < f32::EPSILON);
    assert!((rows[1].row.cpu_percent - 80.0).abs() < f32::EPSILON);
}

#[test]
fn port_protocol_state_filters_and_group_by_app_with_search_auto_expand() {
    let ports = vec![
        ListeningPort {
            protocol: PortProtocol::Tcp,
            local_addr: "127.0.0.1".to_owned(),
            local_port: 8080,
            pid: 100,
            process_name: "node.exe".to_owned(),
            state: "LISTENING",
        },
        ListeningPort {
            protocol: PortProtocol::Tcp,
            local_addr: "::1".to_owned(),
            local_port: 8080,
            pid: 100,
            process_name: "node.exe".to_owned(),
            state: "LISTENING",
        },
        ListeningPort {
            protocol: PortProtocol::Udp,
            local_addr: "0.0.0.0".to_owned(),
            local_port: 5353,
            pid: 200,
            process_name: "dns.exe".to_owned(),
            state: "BOUND",
        },
        ListeningPort {
            protocol: PortProtocol::Udp,
            local_addr: "::".to_owned(),
            local_port: 5353,
            pid: 200,
            process_name: "dns.exe".to_owned(),
            state: "BOUND",
        },
    ];

    let empty_expanded = HashSet::new();
    let (tcp6_items, tcp6_cnt) = build_port_display_items(
        &ports,
        "",
        PortProtoFilter::TcpV6,
        PortStateFilter::Listening,
        false,
        &empty_expanded,
    );
    assert_eq!(tcp6_cnt, 1);
    assert_eq!(tcp6_items, vec![PortDisplayItem::Port(1)]);

    let (udp6_items, udp6_cnt) = build_port_display_items(
        &ports,
        "",
        PortProtoFilter::UdpV6,
        PortStateFilter::Bound,
        false,
        &empty_expanded,
    );
    assert_eq!(udp6_cnt, 1);
    assert_eq!(udp6_items, vec![PortDisplayItem::Port(3)]);

    // Combo mismatch yields 0
    let (mismatch_items, mismatch_cnt) = build_port_display_items(
        &ports,
        "",
        PortProtoFilter::Tcp,
        PortStateFilter::Bound,
        false,
        &empty_expanded,
    );
    assert_eq!(mismatch_cnt, 0);
    assert!(mismatch_items.is_empty());

    // Grouped without search: collapsed by default
    let (grouped_collapsed, total) = build_port_display_items(
        &ports,
        "",
        PortProtoFilter::All,
        PortStateFilter::All,
        true,
        &empty_expanded,
    );
    assert_eq!(total, 4);
    assert_eq!(grouped_collapsed.len(), 2);
    assert!(matches!(
        grouped_collapsed[0],
        PortDisplayItem::GroupHeader {
            count: 2,
            expanded: false,
            ..
        }
    ));

    // Grouped with search query: matching group auto-expands
    let (grouped_search, search_cnt) = build_port_display_items(
        &ports,
        ":8080",
        PortProtoFilter::All,
        PortStateFilter::All,
        true,
        &empty_expanded,
    );
    assert_eq!(search_cnt, 2);
    assert_eq!(grouped_search.len(), 3);
    assert!(matches!(
        grouped_search[0],
        PortDisplayItem::GroupHeader {
            count: 2,
            expanded: true,
            ..
        }
    ));
}

#[test]
fn meter_fix_cold_cpu_and_nic() {
    use velt_core::NetworkAvailability::*;
    let mut state = AppState::new();
    state.select_net_adapter(Some(2));
    let frame = |t, active: bool, cold: bool| {
        let mut rows = vec![nic(1, 1024, 2048, true)];
        if active {
            rows.push(nic(2, 0, 0, true));
        }
        let mut packet = network_snapshot(rows);
        let snap = Arc::get_mut(&mut packet).unwrap();
        snap.timestamp_ms = t;
        snap.summary.active_net_adapter_luid = Some(2);
        snap.summary.cpu_pending = cold;
        snap.summary.memory_total_bytes = 100;
        snap.summary.memory_used_bytes = 35;
        if cold {
            snap.summary.net_pending_luids.push(2);
        }
        packet
    };
    state.apply_snapshot(frame(1000, true, true));
    assert!(state.cpu_history.is_empty());
    assert!(state.kernel_cpu_history.is_empty());
    assert_eq!(state.mem_history.to_vec(), [35.0]);
    assert!(state.net_history.is_empty());
    assert!(state.active_net_history().is_none());
    state.apply_snapshot(frame(2000, true, false));
    assert_eq!(state.cpu_history.to_vec(), [0.0]);
    assert_eq!(state.net_history.to_vec(), [0.0]);
    assert_eq!(state.active_net_history().unwrap().rx.to_vec(), [0.0]);
    state.apply_snapshot(frame(3000, false, false));
    assert_eq!(
        state
            .latest
            .as_ref()
            .unwrap()
            .summary
            .network_availability(),
        Disconnected
    );
    assert!(state.net_history.is_empty());
    assert!(state.active_net_history().is_none());
    state.apply_snapshot(frame(4000, true, true));
    assert!(state.active_net_history().is_none());
    assert!(state.cpu_history.is_empty());
    assert_eq!(state.net_histories[&1].rx.len(), 4);
    state.apply_snapshot(frame(5000, true, false));
    assert_eq!(state.cpu_history.to_vec(), [0.0]);
    assert_eq!(state.active_net_history().unwrap().rx.to_vec(), [0.0]);
    assert_eq!(state.net_histories[&1].rx.len(), 5);
}

#[test]
#[ignore = "table projection benchmark; run with --ignored --nocapture"]
fn table_projection_benchmark() {
    use std::hint::black_box;
    use std::time::Instant;
    let mut app = AppState::new();
    let mut procs = Vec::with_capacity(2000);
    for i in 0..2000u32 {
        let name = format!("proc-{:03}.exe", i % 200);
        procs.push(process(
            10_000 + i,
            &name,
            u64::from(i % 700) * 1024 * 1024,
            1.0,
        ));
    }
    app.mode = ViewMode::Normal;
    app.sort = SortColumn::Memory;
    app.sort_asc = false;
    app.apply_snapshot(Arc::new(velt_core::SystemSnapshot {
        timestamp_ms: 1,
        summary: Default::default(),
        processes: procs,
        ports: Vec::new(),
    }));

    let mut run = |label: &str, query: &str| {
        app.search_query = query.to_owned();
        black_box(app.visible_process_items());
        let start = Instant::now();
        let mut total = 0usize;
        for _ in 0..50 {
            total += black_box(app.visible_process_items()).len();
        }
        let per = start.elapsed().as_secs_f64() * 1000.0 / 50.0;
        eprintln!("{label}: {per:.3} ms/build ({total} rows total)");
    };
    run("empty query", "");
    run("text query", "proc-12");
    app.search_query.clear();
    let start = Instant::now();
    for _ in 0..50 {
        black_box(app.visible_rows());
    }
    eprintln!(
        "visible_rows only: {:.3} ms",
        start.elapsed().as_secs_f64() * 1000.0 / 50.0
    );
}
