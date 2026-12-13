use std::io;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use super::*;

#[test]
fn optional_port_collection_releases_scratch_and_preserves_default_api()
-> Result<(), Box<dyn std::error::Error>> {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let mut collector = SystemCollector::new()?;
    let first = collector.collect_with_ports(false)?;
    assert!(first.ports.is_empty());
    assert_eq!(collector.port_buffer.capacity(), 0);
    assert!(!first.processes.is_empty());
    let full = collector.collect()?;
    assert!(
        full.ports
            .iter()
            .any(|p| p.local_port == port && p.pid == std::process::id())
    );
    assert!(collector.port_buffer.capacity() > 0);
    let without_ports = collector.collect_with_ports(false)?;
    assert!(without_ports.ports.is_empty());
    assert_eq!(collector.port_buffer.capacity(), 0);
    let queried = list_listening_ports(&without_ports.processes)?;
    assert!(
        queried
            .iter()
            .any(|p| p.local_port == port && p.pid == std::process::id())
    );
    assert!(
        without_ports
            .processes
            .iter()
            .all(|p| p.name.capacity() == p.name.len()
                && p.window_title.capacity() == p.window_title.len())
    );
    Ok(())
}

#[test]
fn rates_use_elapsed_time_and_all_logical_cpus() {
    let previous = ProcessCounters {
        create_time: 1,
        kernel_time: 4_000_000,
        user_time: 6_000_000,
        read_bytes: 100,
        write_bytes: 200,
    };
    let current = ProcessCounters {
        kernel_time: 8_000_000,
        user_time: 22_000_000,
        read_bytes: 500,
        write_bytes: 800,
        ..previous
    };
    assert_eq!(
        current.rates(Some(&previous), 2.0, 4),
        (25.0, 5.0, 20.0, 500)
    );
    assert_eq!(current.rates(Some(&previous), 0.1, 1).0, 100.0);
}

#[test]
fn first_sample_reused_pids_and_zero_intervals_have_no_rates() {
    let previous = ProcessCounters {
        create_time: 1,
        kernel_time: 50,
        user_time: 50,
        read_bytes: 100,
        write_bytes: 100,
    };
    let reused = ProcessCounters {
        create_time: 2,
        kernel_time: 500_000,
        user_time: 500_000,
        read_bytes: 10_000,
        write_bytes: 10_000,
    };
    assert_eq!(reused.rates(None, 1.0, 1), (0.0, 0.0, 0.0, 0));
    assert_eq!(reused.rates(Some(&previous), 1.0, 1), (0.0, 0.0, 0.0, 0));
    assert_eq!(previous.rates(Some(&previous), 0.0, 1), (0.0, 0.0, 0.0, 0));
}

#[test]
fn counter_regressions_do_not_underflow() {
    let previous = ProcessCounters {
        create_time: 1,
        kernel_time: 50,
        user_time: 50,
        read_bytes: 100,
        write_bytes: 100,
    };
    let current = ProcessCounters {
        kernel_time: 5,
        user_time: 5,
        read_bytes: 10,
        write_bytes: 150,
        ..previous
    };
    assert_eq!(current.rates(Some(&previous), 1.0, 1), (0.0, 0.0, 0.0, 50));
}

#[test]
fn errors_preserve_windows_codes() {
    use windows::core::{Error, HRESULT};
    assert!(matches!(
        win32_error(Error::from_hresult(HRESULT::from_win32(5))),
        CoreError::AccessDenied
    ));
    assert!(matches!(
        win32_error(Error::from_hresult(HRESULT::from_win32(87))),
        CoreError::NotFound
    ));
    assert!(matches!(
        win32_error(Error::from_hresult(HRESULT::from_win32(1168))),
        CoreError::NotFound
    ));
    assert!(matches!(
        win32_error(Error::from_hresult(HRESULT::from_win32(8))),
        CoreError::Win32(8)
    ));
    assert_eq!(
        CoreError::NtStatus(0xc0000004_u32 as i32).to_string(),
        "NTSTATUS 0xC0000004"
    );
    let error: &dyn std::error::Error = &CoreError::AccessDenied;
    assert_eq!(error.to_string(), "Access denied");
}

#[test]
fn refuses_system_and_current_process_termination() {
    for pid in [0, 4, std::process::id()] {
        assert!(matches!(
            terminate_process(pid),
            Err(CoreError::AccessDenied)
        ));
    }
}

#[test]
fn missing_process_returns_not_found() {
    assert!(matches!(
        terminate_process(u32::MAX),
        Err(CoreError::NotFound)
    ));
}

#[test]
fn terminates_only_the_spawned_child() -> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new("cmd.exe")
        .args(["/D", "/Q", "/C", "pause"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()?;
    let result = terminate_process(child.id());
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    assert_eq!(status.code(), Some(1));
    Ok(())
}

#[test]
fn collects_real_windows_snapshots() -> Result<(), Box<dyn std::error::Error>> {
    let mut collector = SystemCollector::new()?;
    let cpu_name = collector.cpu_name.clone();
    let cpu_mhz = collector.cpu_mhz;
    collector.buffer.resize(1, 0);
    let first = collector.collect()?;
    assert_eq!(first.summary.net_rx_bytes_per_sec, 0);
    assert_eq!(first.summary.net_tx_bytes_per_sec, 0);
    assert_eq!(first.summary.disk_total_bytes_per_sec, 0);
    assert_eq!(first.summary.cpu_name, cpu_name);
    assert_eq!(first.summary.cpu_mhz, cpu_mhz);
    assert!(!cpu_name.is_empty());
    assert_eq!(cpu_name, cpu_name.trim());
    assert!(collector.buffer.len() > 1);
    assert!(
        first
            .processes
            .iter()
            .all(|p| p.cpu_percent == 0.0 && p.disk_bytes_per_sec == 0)
    );
    thread::sleep(Duration::from_millis(30));
    collector
        .meta_cache
        .insert((u32::MAX, 1), process::ProcessMeta::default());
    collector
        .meta_cache
        .insert((std::process::id(), -1), process::ProcessMeta::default());
    collector
        .desc_cache
        .insert(Arc::from("exited.exe"), Arc::from("Exited"));
    collector.user_cache.insert(Arc::from("exited-user"));
    let second = collector.collect()?;
    assert!(!collector.meta_cache.contains_key(&(u32::MAX, 1)));
    assert!(!collector.meta_cache.contains_key(&(std::process::id(), -1)));
    assert!(!collector.desc_cache.contains_key("exited.exe"));
    assert!(!collector.user_cache.contains("exited-user"));
    assert!(second.timestamp_ms >= first.timestamp_ms);
    assert_eq!(second.summary.uptime_secs, second.timestamp_ms / 1000);
    assert!(second.summary.logical_cpus > 0);
    assert!(second.summary.memory_total_bytes > 0);
    assert!(second.summary.memory_used_bytes <= second.summary.memory_total_bytes);
    assert!(second.summary.memory_commit_limit_bytes > 0);
    assert!(second.summary.memory_committed_bytes <= second.summary.memory_commit_limit_bytes);
    assert_eq!(second.summary.cpu_name, cpu_name);
    if cpu_mhz > 0 {
        assert!(second.summary.cpu_mhz > 0);
    }
    assert_eq!(
        second.summary.process_count as usize,
        second.processes.len()
    );
    assert_eq!(
        second.summary.thread_count,
        second.processes.iter().map(|p| p.threads).sum()
    );
    assert_eq!(
        second.summary.handle_count,
        second.processes.iter().map(|p| p.handles).sum()
    );
    assert!(
        second
            .processes
            .iter()
            .all(|p| (0.0..=100.0).contains(&p.cpu_percent))
    );
    assert!((0.0..=100.0).contains(&second.summary.total_cpu_percent));
    assert!(
        second
            .processes
            .iter()
            .filter(|p| p.pid == 0)
            .all(|p| p.cpu_percent == 0.0)
    );
    let own = second
        .processes
        .iter()
        .find(|p| p.pid == std::process::id())
        .ok_or_else(|| io::Error::other("collector omitted its own process"))?;
    assert_eq!(second.summary.self_private_bytes, own.private_working_set);
    assert!(own.private_working_set > 0);
    assert!(!own.name.is_empty());
    let previous_own = first
        .processes
        .iter()
        .find(|p| p.pid == own.pid)
        .ok_or_else(|| io::Error::other("first snapshot omitted its own process"))?;
    assert!(Arc::ptr_eq(&own.exe_path, &previous_own.exe_path));
    assert!(Arc::ptr_eq(
        &own.file_description,
        &previous_own.file_description
    ));
    assert!(Arc::ptr_eq(&own.user, &previous_own.user));
    Ok(())
}

#[test]
fn collect_uses_cached_cpu_information() -> Result<(), CoreError> {
    let mut collector = SystemCollector::new()?;
    collector.cpu_name = "Cached CPU".to_owned();
    collector.cpu_mhz = 1234;
    let first = collector.collect()?;
    assert_eq!(first.summary.cpu_name, "Cached CPU");
    assert_eq!(first.summary.cpu_mhz, 1234);
    let second = collector.collect()?;
    assert_eq!(second.summary.cpu_name, "Cached CPU");
    assert!(second.summary.cpu_mhz > 0);
    Ok(())
}

#[test]
fn select_network_summary_aggregates_all_or_filters_single_adapter() {
    let adapters = vec![
        NetworkAdapterSample {
            luid: 100,
            name: "以太网".to_owned(),
            description: "Realtek PCIe".to_owned(),
            is_hardware: true,
            is_default_egress: false,
            rx_bytes_per_sec: 1_200,
            tx_bytes_per_sec: 300,
            link_speed_bps: 1_000_000_000,
        },
        NetworkAdapterSample {
            luid: 200,
            name: "WLAN".to_owned(),
            description: "Intel Wi-Fi 6".to_owned(),
            is_hardware: true,
            is_default_egress: false,
            rx_bytes_per_sec: 800,
            tx_bytes_per_sec: 500,
            link_speed_bps: 2_400_000_000,
        },
    ];

    assert_eq!(
        select_network_summary(&adapters, None),
        (2_000, 800, "全部网卡 (2)".to_owned(), 2_400_000_000)
    );
    assert_eq!(
        select_network_summary(&adapters[..1], None),
        (1_200, 300, "以太网".to_owned(), 1_000_000_000)
    );
    assert_eq!(
        select_network_summary(&adapters, Some(200)),
        (800, 500, "WLAN".to_owned(), 2_400_000_000)
    );
    assert_eq!(
        select_network_summary(&adapters, Some(999)),
        (0, 0, "所选网卡已断开".to_owned(), 0)
    );
    assert_eq!(select_network_summary(&[], None), (0, 0, String::new(), 0));
}

#[test]
fn disk_active_percent_clamps_idle_time_and_handles_non_finite() {
    assert_eq!(disk::active_percent_from_idle(0.0), 100.0);
    assert_eq!(disk::active_percent_from_idle(100.0), 0.0);
    assert_eq!(disk::active_percent_from_idle(108.5), 0.0);
    assert_eq!(disk::active_percent_from_idle(-4.0), 100.0);
    assert!((disk::active_percent_from_idle(72.5) - 27.5).abs() < 0.001);
    assert_eq!(disk::active_percent_from_idle(f64::NAN), 0.0);
    assert_eq!(disk::active_percent_from_idle(f64::INFINITY), 0.0);
}

#[test]
fn multi_disk_active_percent_excludes_total_and_accepts_valid_or_new_pdh_data() {
    assert!(disk::is_valid_pdh_status(0));
    assert!(disk::is_valid_pdh_status(1));
    assert!(!disk::is_valid_pdh_status(2));

    let single = [("0 C:", 96.2), ("_Total", 96.2)];
    assert!((disk::aggregate_physical_disk_active_percent(single) - 3.8).abs() < 0.01);

    let multi = [("0 C:", 10.0), ("1 D:", 100.0), ("_Total", 55.0)];
    assert!((disk::aggregate_physical_disk_active_percent(multi) - 90.0).abs() < 0.01);

    let only_total = [("_Total", 10.0)];
    assert_eq!(
        disk::aggregate_physical_disk_active_percent(only_total),
        0.0
    );
}

#[test]
fn cpu_utility_and_live_frequency_boundaries() {
    assert_eq!(cpu::clamp_cpu_utility(-5.0), Some(0.0));
    assert_eq!(cpu::clamp_cpu_utility(59.375), Some(59.375));
    assert_eq!(cpu::clamp_cpu_utility(142.8), Some(100.0));
    assert_eq!(cpu::clamp_cpu_utility(f64::NAN), None);
    assert_eq!(cpu::clamp_cpu_utility(f64::INFINITY), None);

    assert_eq!(cpu::compute_live_mhz(2400, 100.0), 2400);
    assert_eq!(cpu::compute_live_mhz(2400, 150.0), 3600);
    assert_eq!(cpu::compute_live_mhz(2400, 50.0), 1200);
    assert_eq!(cpu::compute_live_mhz(2394, 100.074), 2396);
    assert_eq!(cpu::compute_live_mhz(2400, 0.0), 2400);
    assert_eq!(cpu::compute_live_mhz(2400, f64::NAN), 2400);
    assert_eq!(cpu::compute_live_mhz(0, 120.0), 0);

    assert_eq!(
        cpu::cpu_percent_from_system_times((100, 200, 100), (150, 300, 200)),
        75.0
    );
    assert_eq!(
        cpu::cpu_percent_from_system_times((100, 200, 100), (100, 200, 100)),
        0.0
    );
}

#[test]
fn memory_usage_percent_rounding_boundaries() {
    assert_eq!(memory_usage_percent(0, 0), 0);
    assert_eq!(memory_usage_percent(0, 16_000), 0);
    assert_eq!(memory_usage_percent(6_349, 10_000), 63);
    assert_eq!(memory_usage_percent(6_350, 10_000), 64);
    assert_eq!(memory_usage_percent(16_000, 16_000), 100);
    assert_eq!(memory_usage_percent(20_000, 16_000), 100);
}

#[test]
fn process_disk_rate_uses_read_plus_write_delta_only() {
    let prev = ProcessCounters {
        create_time: 10,
        kernel_time: 0,
        user_time: 0,
        read_bytes: 1_000,
        write_bytes: 2_500,
    };
    let curr = ProcessCounters {
        create_time: 10,
        kernel_time: 0,
        user_time: 0,
        read_bytes: 3_000,
        write_bytes: 6_500,
    };
    let (_, _, _, disk_bps) = curr.rates(Some(&prev), 2.0, 8);
    assert_eq!(disk_bps, (2_000 + 4_000) / 2);
}

#[test]
fn merges_multi_disk_active_and_throughput_samples() {
    let idle = vec![
        ("_Total".to_owned(), 50.0),
        ("0 C:".to_owned(), 80.0),
        ("1 D:".to_owned(), 40.0),
    ];
    let read = vec![
        ("_Total".to_owned(), 300.0),
        ("0 C:".to_owned(), 100.0),
        ("1 D:".to_owned(), 200.0),
    ];
    let write = vec![
        ("_Total".to_owned(), 90.0),
        ("0 C:".to_owned(), 40.0),
        ("1 D:".to_owned(), 50.0),
    ];
    let (max_active, disks) = disk::merge_disk_samples(&idle, &read, &write);
    assert!((max_active - 60.0).abs() < 1e-4);
    assert_eq!(disks.len(), 2);
    assert_eq!(disks[0].instance, "0 C:");
    assert!((disks[0].active_percent - 20.0).abs() < 1e-4);
    assert_eq!(disks[0].read_bytes_per_sec, 100);
    assert_eq!(disks[0].write_bytes_per_sec, 40);
    assert_eq!(disks[1].instance, "1 D:");
    assert!((disks[1].active_percent - 60.0).abs() < 1e-4);
    assert_eq!(disks[1].read_bytes_per_sec, 200);
    assert_eq!(disks[1].write_bytes_per_sec, 50);
}

#[test]
fn cpu_select_switches_between_processor_time_and_utility() {
    assert_eq!(
        cpu::select_cpu_percent(false, Some(24.5), Some(38.0), Some(10.0)),
        Some(24.5)
    );
    assert_eq!(
        cpu::select_cpu_percent(true, Some(24.5), Some(38.0), Some(10.0)),
        Some(38.0)
    );
    assert_eq!(
        cpu::select_cpu_percent(false, None, Some(38.0), Some(10.0)),
        Some(10.0)
    );
    assert_eq!(
        cpu::select_cpu_percent(true, Some(24.5), None, Some(10.0)),
        Some(10.0)
    );
}

#[test]
fn select_network_summary_excludes_virtual_adapters_by_default_and_falls_back() {
    let mixed = vec![
        NetworkAdapterSample {
            luid: 100,
            name: "WLAN".to_owned(),
            description: "Intel Wi-Fi 6".to_owned(),
            is_hardware: true,
            is_default_egress: false,
            rx_bytes_per_sec: 1_500,
            tx_bytes_per_sec: 500,
            link_speed_bps: 1_200_000_000,
        },
        NetworkAdapterSample {
            luid: 200,
            name: "Mihomo".to_owned(),
            description: "Wintun Userspace Tunnel".to_owned(),
            is_hardware: false,
            is_default_egress: false,
            rx_bytes_per_sec: 1_450,
            tx_bytes_per_sec: 480,
            link_speed_bps: 10_000_000_000,
        },
    ];
    // Default sums only physical adapters, eliminating TUN double-counting.
    assert_eq!(
        select_network_summary(&mixed, None),
        (1_500, 500, "WLAN".to_owned(), 1_200_000_000)
    );
    // Manual selection of the virtual adapter still works.
    assert_eq!(
        select_network_summary(&mixed, Some(200)),
        (1_450, 480, "Mihomo".to_owned(), 10_000_000_000)
    );
    // When no physical adapters exist, falls back to all active adapters.
    let virtual_only = &mixed[1..];
    assert_eq!(
        select_network_summary(virtual_only, None),
        (1_450, 480, "Mihomo".to_owned(), 10_000_000_000)
    );
}

#[test]
fn disk_throughput_aggregation_excludes_total_and_invalid_values() {
    let instances = [
        ("0 C:", 12_345.6),
        ("1 D:", 54_321.4),
        ("_Total", 66_667.0),
        ("2 E:", -10.0),
        ("3 F:", f64::NAN),
        ("4 G:", f64::INFINITY),
    ];
    assert_eq!(
        disk::aggregate_physical_disk_bytes_per_sec(instances),
        66_667
    );
    assert_eq!(
        disk::aggregate_physical_disk_bytes_per_sec([("_Total", 9999.0)]),
        0
    );
}

#[test]
fn process_category_classifies_apps_background_and_windows() {
    assert_eq!(
        classify_process_category(0, "System Idle Process", "", false),
        ProcessCategory::Windows
    );
    assert_eq!(
        classify_process_category(4, "System", "", false),
        ProcessCategory::Windows
    );
    assert_eq!(
        classify_process_category(
            800,
            "svchost.exe",
            r"C:\Windows\System32\svchost.exe",
            false
        ),
        ProcessCategory::Windows
    );
    assert_eq!(
        classify_process_category(
            900,
            "SearchHost.exe",
            r"C:\Windows\SystemApps\SearchHost.exe",
            true
        ),
        ProcessCategory::Windows
    );
    assert_eq!(
        classify_process_category(
            1200,
            "wlanext.exe",
            r"C:\Windows\System32\wlanext.exe",
            false
        ),
        ProcessCategory::Windows
    );
    assert_eq!(
        classify_process_category(
            1300,
            "notepad.exe",
            r"C:\Windows\System32\notepad.exe",
            true
        ),
        ProcessCategory::App
    );
    assert_eq!(
        classify_process_category(
            2100,
            "chrome.exe",
            r"C:\Program Files\Google\Chrome\chrome.exe",
            true
        ),
        ProcessCategory::App
    );
    assert_eq!(
        classify_process_category(2200, "node.exe", r"C:\Program Files\nodejs\node.exe", false),
        ProcessCategory::Background
    );
    assert_eq!(
        classify_process_category(2300, "claude.exe", r"C:\Users\me\bin\claude.exe", false),
        ProcessCategory::Background
    );
}

#[test]
fn fast_initial_snapshot_skips_heavy_telemetry_and_sid_cache_dedups() -> Result<(), CoreError> {
    let mut collector = SystemCollector::new_fast()?;
    assert!(!collector.telemetry_ready);
    let fast = collector.collect_fast_initial()?;
    assert!(fast.summary.telemetry_pending);
    assert!(fast.summary.memory_total_bytes > 0);
    assert!(!fast.processes.is_empty());
    assert!(fast.ports.is_empty());
    assert!(!collector.telemetry_ready);

    // Phase 2 initializes telemetry and enriches the first batch of processes.
    let first_full = collector.collect_with_ports_batched(false, Some(32))?;
    assert!(!first_full.summary.telemetry_pending);
    assert!(collector.telemetry_ready);

    // Subsequent collect completes remaining metadata and shares SID Arc<str> instances.
    let second_full = collector.collect_with_ports(false)?;
    assert!(!collector.sid_cache.is_empty());
    let self_pid = std::process::id();
    let self_proc = second_full
        .processes
        .iter()
        .find(|p| p.pid == self_pid)
        .expect("current process must appear in snapshot");
    assert!(!self_proc.user.is_empty());
    assert!(
        collector
            .sid_cache
            .values()
            .any(|cached| Arc::ptr_eq(cached, &self_proc.user))
    );
    Ok(())
}

#[test]
fn explorer_pids_matches_case_insensitively_and_skips_system_pids() {
    let sample = |pid, name: &str| ProcessSample {
        pid,
        ppid: 0,
        name: name.to_owned(),
        group: ProcessGroup::System,
        cpu_percent: 0.0,
        private_working_set: 0,
        working_set_size: 0,
        disk_bytes_per_sec: 0,
        net_bps: 0,
        threads: 0,
        handles: 0,
        priority_base: 8,
        is_suspended: false,
        session_id: 0,
        commit_bytes: 0,
        kernel_percent: 0.0,
        user_percent: 0.0,
        read_total_bytes: 0,
        write_total_bytes: 0,
        create_time: 0,
        exe_path: Arc::from(""),
        file_description: Arc::from(""),
        window_title: String::new(),
        subprocess_role: String::new(),
        semantic_tag: String::new(),
        user: Arc::from(""),
        arch: String::new(),
        integrity: String::new(),
        is_efficiency_mode: false,
        is_hung: false,
        has_visible_window: false,
        category: ProcessCategory::Windows,
        gpu_percent: 0.0,
        context_switches: 0,
        hard_faults: 0,
        paged_pool_bytes: 0,
        non_paged_pool_bytes: 0,
        gpu_dedicated_bytes: 0,
        gpu_shared_bytes: 0,
        command_line: Arc::from(""),
        file_version: Arc::from(""),
    };

    let list = vec![
        sample(0, "explorer.exe"),
        sample(4, "Explorer.EXE"),
        sample(1024, "explorer.exe"),
        sample(2048, "Explorer.EXE"),
        sample(4096, "notepad.exe"),
    ];
    assert_eq!(explorer_pids(&list), vec![1024, 2048]);
}

#[test]
fn meter_fix_cpu_unknown_and_measured_idle() {
    use crate::nt::{CorePerfCounters, compute_total_cpu};
    let baseline = CorePerfCounters::default();
    let mut idle = baseline;
    idle.kernel_time = 100;
    idle.idle_time = 100;
    let mut load = idle;
    load.user_time = 50;
    load.kernel_time += 50;
    load.idle_time += 50;
    assert_eq!(compute_total_cpu(&[], &[baseline]), None);
    assert_eq!(compute_total_cpu(&[idle], &[idle]), None);
    assert_eq!(compute_total_cpu(&[idle], &[baseline]), None);
    assert_eq!(compute_total_cpu(&[baseline], &[idle]), Some(0.0));
    assert_eq!(compute_total_cpu(&[idle], &[load]), Some(50.0));
    assert_eq!(cpu::select_cpu_percent(true, Some(0.0), None, None), None);
    assert_eq!(
        cpu::select_cpu_percent(false, Some(0.0), None, None),
        Some(0.0)
    );
    let mut summary = SystemSummary {
        telemetry_pending: true,
        ..Default::default()
    };
    assert_eq!(summary.cpu_rate(), None);
    summary.telemetry_pending = false;
    summary.cpu_pending = true;
    assert_eq!(summary.cpu_rate(), None);
    summary.cpu_pending = false;
    assert_eq!(summary.cpu_rate(), Some(0.0));
}
