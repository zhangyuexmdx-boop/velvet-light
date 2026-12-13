use std::mem::offset_of;

use super::*;

#[test]
fn per_core_cpu_keeps_processor_group_order_above_sixty_four() {
    let previous = vec![CorePerfCounters::default(); 128];
    let current: Vec<_> = (0..128)
        .map(|index| CorePerfCounters {
            idle_time: 100 - index % 101,
            kernel_time: 100,
            user_time: 0,
            ..Default::default()
        })
        .collect();
    let values = compute_per_core_cpu(&previous, &current);
    for (index, value) in values.into_iter().enumerate() {
        assert!((value - (index % 101) as f32).abs() < 0.001);
    }
}

#[test]
fn per_core_cpu_handles_initial_samples_and_counter_resets() {
    let counter = CorePerfCounters {
        idle_time: 80,
        kernel_time: 100,
        user_time: 100,
        ..Default::default()
    };
    assert_eq!(compute_per_core_cpu(&[], &[counter]), [0.0]);
    assert!(compute_per_core_cpu(&[counter], &[]).is_empty());
    assert_eq!(compute_per_core_cpu(&[counter], &[counter]), [0.0]);
    assert_eq!(
        compute_per_core_cpu(&[counter], &[CorePerfCounters::default()]),
        [0.0]
    );
    assert_eq!(
        compute_per_core_cpu(&[CorePerfCounters::default()], &[counter]),
        [60.0]
    );
}

#[test]
fn file_probe_slots_stay_reserved_after_caller_timeout() {
    let active = std::sync::Arc::new(AtomicUsize::new(0));
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let worker_active = active.clone();
    let worker = thread::spawn(move || {
        let permits: Vec<_> = (0..MAX_FILE_PROBE_WORKERS)
            .map(|_| FileProbePermit::acquire(&worker_active).unwrap())
            .collect();
        ready_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        drop(permits);
    });
    ready_rx.recv().unwrap();
    for _ in 0..100 {
        assert!(FileProbePermit::acquire(&active).is_none());
    }
    assert_eq!(active.load(Ordering::Acquire), MAX_FILE_PROBE_WORKERS);
    release_tx.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(active.load(Ordering::Acquire), 0);
    assert!(FileProbePermit::acquire(&active).is_some());
}

#[test]
fn dropping_unstarted_file_probe_releases_slot() {
    let active = AtomicUsize::new(0);
    let permit = FileProbePermit::acquire(&active).unwrap();
    let unstarted = move || drop(permit);
    drop(unstarted);
    assert_eq!(active.load(Ordering::Acquire), 0);
}

#[test]
fn command_line_checks_pointer_and_utf16_bounds() {
    let mut bytes = vec![0; 24];
    bytes[..2].copy_from_slice(&6u16.to_ne_bytes());
    bytes[2..4].copy_from_slice(&8u16.to_ne_bytes());
    let address = bytes.as_ptr() as usize + 16;
    put_u64(&mut bytes, 8, address as u64);
    bytes[16..22].copy_from_slice(&[b'A', 0, 0, 0xd8, b'B', 0]);
    assert_eq!(parse_command_line(&bytes).unwrap(), "A\u{fffd}B");
    bytes[..2].copy_from_slice(&5u16.to_ne_bytes());
    assert!(parse_command_line(&bytes).is_err());
    bytes[..2].copy_from_slice(&10u16.to_ne_bytes());
    assert!(parse_command_line(&bytes).is_err());
    bytes[..2].copy_from_slice(&6u16.to_ne_bytes());
    for pointer in [0, address - 1, address + 4, usize::MAX] {
        put_u64(&mut bytes, 8, pointer as u64);
        assert!(parse_command_line(&bytes).is_err());
    }
    assert!(parse_command_line(&bytes[..15]).is_err());
    assert_eq!(parse_command_line(&[0; 16]).unwrap(), "");
}

#[test]
fn process_status_preserves_nt_errors_and_maps_access_and_exit() {
    assert!(process_status(0).is_ok());
    assert!(process_status(1).is_ok());
    assert!(matches!(
        process_status(0xc0000022u32 as i32),
        Err(CoreError::AccessDenied)
    ));
    for status in [0xc000000bu32, 0xc000010a] {
        assert!(matches!(
            process_status(status as i32),
            Err(CoreError::NotFound)
        ));
    }
    assert!(matches!(
        process_status(0xc0000008u32 as i32),
        Err(CoreError::NtStatus(_))
    ));
    assert!(command_line(HANDLE::default()).is_err());
}

#[test]
fn memory_compression_store_result_validates_status_length_and_version() {
    let valid = SmStoreCompressionInformation {
        version: SM_MEM_COMPRESSION_INFO_VERSION,
        compression_pid: 4,
        working_set_size: 640 << 20,
        ..Default::default()
    };
    let info_len = size_of::<SmStoreCompressionInformation>() as u32;
    let store_len = size_of::<SystemStoreInformation>() as u32;
    assert_eq!(
        parse_memory_compression_store_result(0, &valid, info_len, SM_MEM_COMPRESSION_INFO_VERSION)
            .unwrap(),
        640 << 20
    );
    assert_eq!(
        parse_memory_compression_store_result(
            0,
            &valid,
            store_len,
            SM_MEM_COMPRESSION_INFO_VERSION
        )
        .unwrap(),
        640 << 20
    );
    assert_eq!(
        parse_memory_compression_store_result(0, &valid, 0, SM_MEM_COMPRESSION_INFO_VERSION)
            .unwrap(),
        640 << 20
    );
    assert!(
        parse_memory_compression_store_result(0, &valid, 4, SM_MEM_COMPRESSION_INFO_VERSION)
            .is_err()
    );
    let wrong_version = SmStoreCompressionInformation {
        version: 99,
        ..valid
    };
    assert!(
        parse_memory_compression_store_result(
            0,
            &wrong_version,
            info_len,
            SM_MEM_COMPRESSION_INFO_VERSION
        )
        .is_err()
    );
    assert!(matches!(
        parse_memory_compression_store_result(
            0xc0000022u32 as i32,
            &valid,
            info_len,
            SM_MEM_COMPRESSION_INFO_VERSION
        ),
        Err(CoreError::AccessDenied)
    ));
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn fixture(names: &[&[u16]]) -> Vec<u8> {
    let sizes: Vec<usize> = names
        .iter()
        .map(|name| (256 + 80 + name.len() * 2 + 2).next_multiple_of(8))
        .collect();
    let mut bytes = vec![0; sizes.iter().sum()];
    let mut offset = 0;
    for (index, (name, size)) in names.iter().zip(&sizes).enumerate() {
        if index + 1 < names.len() {
            put_u32(&mut bytes, offset, *size as u32);
        }
        put_u32(&mut bytes, offset + 4, 1);
        put_u64(&mut bytes, offset + 8, 4096);
        put_u64(
            &mut bytes,
            offset + offset_of!(SystemProcessInformation, working_set_size),
            65536,
        );
        put_u64(&mut bytes, offset + 32, 1234);
        put_u64(&mut bytes, offset + 40, 200);
        put_u64(&mut bytes, offset + 48, 300);
        let name_length = (name.len() * 2) as u16;
        bytes[offset + 56..offset + 58].copy_from_slice(&name_length.to_le_bytes());
        bytes[offset + 58..offset + 60].copy_from_slice(&(name_length + 2).to_le_bytes());
        let name_start = offset + 336;
        let name_address = bytes.as_ptr() as usize + name_start;
        put_u64(&mut bytes, offset + 64, name_address as u64);
        put_u32(&mut bytes, offset + 72, 8);
        put_u64(&mut bytes, offset + 80, 100 + index as u64);
        put_u64(&mut bytes, offset + 88, 50);
        put_u32(&mut bytes, offset + 96, 12);
        put_u32(&mut bytes, offset + 100, index as u32);
        put_u64(&mut bytes, offset + 232, 1000);
        put_u64(&mut bytes, offset + 240, 2000);
        put_u32(&mut bytes, offset + 256 + 68, 5);
        put_u32(&mut bytes, offset + 256 + 72, 5);
        for (i, unit) in name.iter().enumerate() {
            bytes[name_start + i * 2..name_start + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
        offset += size;
    }
    bytes
}

#[test]
fn layouts_match_the_x64_nt_abi() {
    assert_eq!(size_of::<UnicodeString>(), 16);
    assert_eq!(size_of::<SystemProcessInformation>(), 256);
    assert_eq!(
        offset_of!(SystemProcessInformation, working_set_private_size),
        8
    );
    assert_eq!(offset_of!(SystemProcessInformation, create_time), 32);
    assert_eq!(offset_of!(SystemProcessInformation, user_time), 40);
    assert_eq!(offset_of!(SystemProcessInformation, kernel_time), 48);
    assert_eq!(offset_of!(SystemProcessInformation, image_name), 56);
    assert_eq!(offset_of!(SystemProcessInformation, base_priority), 72);
    assert_eq!(offset_of!(SystemProcessInformation, unique_process_id), 80);
    assert_eq!(
        offset_of!(SystemProcessInformation, inherited_from_unique_process_id),
        88
    );
    assert_eq!(offset_of!(SystemProcessInformation, handle_count), 96);
    assert_eq!(
        offset_of!(SystemProcessInformation, read_transfer_count),
        232
    );
    assert_eq!(
        offset_of!(SystemProcessInformation, write_transfer_count),
        240
    );
    assert_eq!(size_of::<SystemThreadInformation>(), 80);
    assert_eq!(offset_of!(SystemThreadInformation, thread_state), 68);
    assert_eq!(offset_of!(SystemThreadInformation, wait_reason), 72);
}

#[test]
fn parses_linked_records_and_replaces_invalid_utf16() {
    let first: Vec<u16> = "测试.exe".encode_utf16().collect();
    let bytes = fixture(&[&first, &[0xd800, b'A' as u16]]);
    let records = parse_processes(&bytes).unwrap();
    assert_eq!(records.len(), 2);
    let (process, counters) = &records[0];
    assert_eq!(process.pid, 100);
    assert_eq!(process.ppid, 50);
    assert_eq!(process.name, "测试.exe");
    assert_eq!(process.group, ProcessGroup::Background);
    assert_eq!(process.private_working_set, 4096);
    assert_eq!(process.threads, 1);
    assert_eq!(process.handles, 12);
    assert_eq!(process.priority_base, 8);
    assert!(process.is_suspended);
    assert_eq!(counters.create_time, 1234);
    assert_eq!(counters.kernel_time + counters.user_time, 500);
    assert_eq!(counters.read_bytes, 1000);
    assert_eq!(counters.write_bytes, 2000);
    assert_eq!(records[1].0.name, "\u{fffd}A");
    assert_eq!(records[1].0.group, ProcessGroup::App);
}

#[test]
fn unnamed_system_processes_are_identified() {
    for (pid, name) in [(0, "System Idle Process"), (4, "System"), (100, "PID 100")] {
        let mut bytes = fixture(&[&[]]);
        put_u64(&mut bytes, 80, pid);
        let records = parse_processes(&bytes).unwrap();
        assert_eq!(records[0].0.name, name);
        if pid <= 4 {
            assert_eq!(records[0].0.group, ProcessGroup::System);
        }
    }
}

#[test]
fn suspension_requires_all_threads_to_wait_for_suspension() {
    let mut bytes = vec![0; 256 + 2 * 80];
    put_u32(&mut bytes, 4, 2);
    for offset in [256, 336] {
        put_u32(&mut bytes, offset + 68, 5);
        put_u32(&mut bytes, offset + 72, 12);
    }
    assert!(parse_processes(&bytes).unwrap()[0].0.is_suspended);
    put_u32(&mut bytes, 336 + 68, 2);
    assert!(!parse_processes(&bytes).unwrap()[0].0.is_suspended);
    put_u32(&mut bytes, 4, 0);
    assert!(!parse_processes(&bytes).unwrap()[0].0.is_suspended);
}

#[test]
fn optional_context_switches_still_sum_threads_after_a_running_thread() {
    let mut bytes = vec![0; 256 + 3 * 80];
    put_u32(&mut bytes, 4, 3);
    for (index, switches) in [7, 11, 13].into_iter().enumerate() {
        let offset = 256 + index * 80;
        put_u32(
            &mut bytes,
            offset + offset_of!(SystemThreadInformation, context_switches),
            switches,
        );
        put_u32(&mut bytes, offset + 68, if index == 0 { 2 } else { 5 });
        put_u32(&mut bytes, offset + 72, 12);
    }
    for collect in [false, true] {
        let records = parse_processes_with_options(&bytes, collect).unwrap();
        assert!(!records[0].0.is_suspended);
        assert_eq!(records[0].0.context_switches, if collect { 31 } else { 0 });
    }
    bytes.pop();
    assert!(parse_processes_with_options(&bytes, false).is_err());
}

#[test]
fn rejects_truncated_headers_threads_and_invalid_entry_offsets() {
    assert!(parse_processes(&[]).is_err());
    assert!(parse_processes(&vec![0; 255]).is_err());
    for next_offset in [1, 255, 256, u32::MAX] {
        let mut bytes = fixture(&[&[]]);
        put_u32(&mut bytes, 0, next_offset);
        assert!(parse_processes(&bytes).is_err());
    }
    let mut bytes = fixture(&[&[]]);
    put_u32(&mut bytes, 4, u32::MAX);
    assert!(parse_processes(&bytes).is_err());
    put_u32(&mut bytes, 4, 1);
    bytes.truncate(256 + 79);
    assert!(parse_processes(&bytes).is_err());
}

#[test]
fn rejects_names_outside_the_record_and_invalid_lengths() {
    for address in [0, 1, u64::MAX] {
        let mut bytes = fixture(&[&[65]]);
        put_u64(&mut bytes, 64, address);
        assert!(parse_processes(&bytes).is_err());
    }
    let mut bytes = fixture(&[&[65], &[66]]);
    let header_address = bytes.as_ptr() as u64;
    put_u64(&mut bytes, 64, header_address);
    assert!(parse_processes(&bytes).is_err());
    let other_name = header_address + 344 + 336;
    put_u64(&mut bytes, 64, other_name);
    assert!(parse_processes(&bytes).is_err());
    let mut bytes = fixture(&[&[65]]);
    bytes[56..58].copy_from_slice(&1_u16.to_le_bytes());
    assert!(parse_processes(&bytes).is_err());
    bytes[56..58].copy_from_slice(&6_u16.to_le_bytes());
    assert!(parse_processes(&bytes).is_err());
}

#[test]
fn query_grows_and_reuses_its_scratch_buffer() {
    let mut bytes = vec![0; 1];
    let length = query_processes(&mut bytes).unwrap();
    assert!(length > 256);
    assert!(!parse_processes(&bytes[..length]).unwrap().is_empty());
    bytes.resize(bytes.len() * 2, 0);
    let pointer = bytes.as_ptr();
    let capacity = bytes.capacity();
    let second_length = query_processes(&mut bytes).unwrap();
    assert_eq!(bytes.as_ptr(), pointer);
    assert_eq!(bytes.capacity(), capacity);
    assert!(second_length <= bytes.len());
}

#[test]
fn process_buffer_releases_peaks_after_names_have_been_parsed() -> Result<(), CoreError> {
    let mut bytes = vec![0; 16 * 1024 * 1024];
    let returned = query_processes(&mut bytes)?;
    let records = parse_processes(&bytes[..returned])?;
    let names: Vec<_> = records.iter().map(|(p, _)| p.name.clone()).collect();
    let old_capacity = bytes.capacity();
    shrink_process_buffer(&mut bytes, returned);
    assert!(bytes.capacity() < old_capacity);
    assert_eq!(bytes.len(), (returned + returned / 4).max(64 * 1024));
    assert_eq!(
        names,
        records
            .iter()
            .map(|(p, _)| p.name.clone())
            .collect::<Vec<_>>()
    );
    let returned = query_processes(&mut bytes)?;
    assert!(!parse_processes(&bytes[..returned])?.is_empty());
    Ok(())
}

#[test]
fn process_buffer_keeps_small_allocations_and_growth_headroom() {
    for (capacity, returned) in [(512 * 1024, 1024), (1024 * 1024, 600 * 1024)] {
        let mut bytes = vec![0; capacity];
        let pointer = bytes.as_ptr();
        shrink_process_buffer(&mut bytes, returned);
        assert_eq!(bytes.capacity(), capacity);
        assert_eq!(bytes.as_ptr(), pointer);
    }
    let mut bytes = vec![0; 1024 * 1024];
    shrink_process_buffer(&mut bytes, 128 * 1024);
    assert_eq!(bytes.len(), 160 * 1024);
    assert_eq!(bytes.capacity(), 160 * 1024);
    let pointer = bytes.as_ptr();
    shrink_process_buffer(&mut bytes, 128 * 1024);
    assert_eq!(bytes.as_ptr(), pointer);
}

#[test]
fn strip_win32_device_prefix_normalizes_paths() {
    assert_eq!(
        strip_win32_device_prefix(r"\\?\D:\Project\velt-next\Cargo.toml"),
        r"D:\Project\velt-next\Cargo.toml"
    );
    assert_eq!(
        strip_win32_device_prefix(r"\\?\UNC\server\share\file.txt"),
        r"server\share\file.txt"
    );
    assert_eq!(
        strip_win32_device_prefix(r"C:\Windows\System32\ntdll.dll"),
        r"C:\Windows\System32\ntdll.dll"
    );
}

#[test]
fn file_probe_budget_counts_timeouts_and_enforces_hard_caps() {
    let mut budget = FileProbeBudget::default();
    assert!(budget.can_probe(Duration::from_millis(0)));

    budget.record(&FileProbeResult::NotDisk);
    assert_eq!(budget.probes, 0);
    assert_eq!(budget.timeouts, 0);

    budget.record(&FileProbeResult::TimedOut);
    assert_eq!(budget.probes, 1);
    assert_eq!(budget.timeouts, 1);
    assert!(budget.can_probe(Duration::from_millis(35)));

    budget.record(&FileProbeResult::TimedOut);
    assert_eq!(budget.probes, 2);
    assert_eq!(budget.timeouts, 2);
    assert!(!budget.can_probe(Duration::from_millis(70)));

    let mut count_budget = FileProbeBudget::default();
    for _ in 0..MAX_FILE_PROBES {
        assert!(count_budget.can_probe(Duration::from_millis(10)));
        count_budget.record(&FileProbeResult::Failed);
    }
    assert!(!count_budget.can_probe(Duration::from_millis(10)));
    assert!(!FileProbeBudget::default().can_probe(MAX_FILE_PROBE_BUDGET));
}
