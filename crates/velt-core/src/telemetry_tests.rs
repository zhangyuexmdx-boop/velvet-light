//! Regression coverage for telemetry source selection and sample boundaries.

use super::*;

#[test]
fn telemetry_review_optional_source_preserves_missing_empty_and_failed() {
    let (skipped, status) =
        collect_optional::<u32, ()>(false, || panic!("disabled collector invoked"));
    assert!(skipped.is_empty());
    assert_eq!(status, SampleStatus::NotRequested);
    assert_eq!(
        collect_optional(true, || Ok::<Vec<u32>, ()>(vec![])),
        (vec![], SampleStatus::Ready)
    );
    assert_eq!(
        collect_optional(true, || Err::<Vec<u32>, _>(CoreError::AccessDenied)),
        (vec![], SampleStatus::Unavailable)
    );
    assert_eq!(
        collect_optional(true, || Ok::<Vec<u32>, ()>(vec![7])),
        (vec![7], SampleStatus::Ready)
    );
}

#[test]
fn telemetry_review_pid_rate_boundary_and_retry_deadline() {
    let old = ProcessCounters {
        create_time: 10,
        kernel_time: 500,
        user_time: 30,
        read_bytes: 12,
        write_bytes: 4,
    };
    let new = ProcessCounters {
        create_time: 12,
        ..old
    };
    assert!(!new.continuous_with(None));
    assert!(!new.continuous_with(Some(&old)));
    assert!(new.continuous_with(Some(&new)));
    assert_eq!(new.rates(Some(&old), 1.0, 1), (0.0, 0.0, 0.0, 0));
    assert!(!retry_due(Some(&5000), 4999));
    assert!(retry_due(Some(&5000), 5000));
    assert!(retry_due(None, 0));
}

#[test]
fn process_cpu_normalizes_across_more_than_one_processor_group() {
    let prev = ProcessCounters {
        create_time: 1,
        kernel_time: 0,
        user_time: 0,
        read_bytes: 0,
        write_bytes: 0,
    };
    let curr = ProcessCounters {
        user_time: 10_000_000,
        ..prev
    };
    assert_eq!(curr.rates(Some(&prev), 1.0, 128).0, 100.0 / 128.0);
    let curr = ProcessCounters {
        user_time: 1_280_000_000,
        ..prev
    };
    assert_eq!(curr.rates(Some(&prev), 1.0, 128).0, 100.0);
}

#[test]
fn all_core_fallback_matches_per_core_coverage() {
    let prev = vec![nt::CorePerfCounters::default(); 128];
    let mut curr = prev.clone();
    for (i, c) in curr.iter_mut().enumerate() {
        c.kernel_time = 100;
        c.idle_time = if i < 64 { 100 } else { 0 };
    }
    assert_eq!(nt::compute_total_cpu(&prev, &curr), Some(50.0));
    let cores = nt::compute_per_core_cpu(&prev, &curr);
    assert_eq!(cores.len(), 128);
    assert!(cores[..64].iter().all(|v| *v == 0.0));
    assert!(cores[64..].iter().all(|v| *v == 100.0));
    assert_eq!(nt::compute_total_cpu(&prev[..64], &curr), None);
}

#[test]
fn native_per_core_query_covers_every_active_group() -> Result<(), CoreError> {
    let collector = SystemCollector::new_fast()?;
    let cores = nt::query_core_counters(collector.logical_cpus);
    assert_eq!(cores.len(), collector.logical_cpus as usize);
    Ok(())
}

#[test]
fn disk_missing_counters_are_not_idle_zero_samples() {
    let idle = vec![("0 C:".to_owned(), 100.0)];
    let zero = vec![("0 C:".to_owned(), 0.0)];
    let (_, disks) = disk::merge_disk_samples(&idle, &zero, &zero);
    assert!(disks[0].active_available && disks[0].throughput_available);
    assert_eq!(disks[0].active_percent, 0.0);
    assert_eq!(disks[0].read_bytes_per_sec, 0);
    let (_, disks) = disk::merge_disk_samples(&[], &zero, &zero);
    assert!(!disks[0].active_available);
    assert!(disks[0].throughput_available);
    let (_, disks) = disk::merge_disk_samples(&idle, &zero, &[]);
    assert!(disks[0].active_available);
    assert!(!disks[0].throughput_available);
    let invalid = vec![("0 C:".to_owned(), f64::NAN)];
    let (_, disks) = disk::merge_disk_samples(&invalid, &zero, &invalid);
    assert!(!disks[0].active_available && !disks[0].throughput_available);
    assert!(disk::merge_disk_samples(&[], &[], &[]).1.is_empty());
}

#[test]
fn optional_ports_failure_keeps_snapshot_and_rate_baselines() -> Result<(), CoreError> {
    let mut collector = SystemCollector::new_fast()?;
    collector.collect_fast_initial()?;
    let first = collector.last_sample;
    let snap =
        collector.collect_with_options(true, Some(0), |_, _| Err(CoreError::AccessDenied))?;
    assert!(!snap.processes.is_empty());
    assert!(snap.ports.is_empty());
    assert_ne!(collector.last_sample, first);
    assert_eq!(collector.previous.len(), snap.processes.len());
    assert!(
        snap.processes
            .iter()
            .all(|p| collector.previous.contains_key(&p.pid))
    );
    let next = collector.collect_with_options(false, Some(0), |_, _| panic!("ports disabled"))?;
    assert!(next.timestamp_ms >= snap.timestamp_ms);
    Ok(())
}
