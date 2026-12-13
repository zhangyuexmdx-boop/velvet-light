use windows::Win32::NetworkManagement::Ndis::{
    IfOperStatusDormant, IfOperStatusDown, IfOperStatusLowerLayerDown, IfOperStatusNotPresent,
    IfOperStatusTesting, IfOperStatusUnknown,
};

use super::*;

#[test]
fn estats_denial_is_retained_after_success_or_connection_exit() {
    let mut denied = false;
    note_estats_status(&mut denied, 0);
    note_estats_status(&mut denied, 87);
    assert!(!denied);
    note_estats_status(&mut denied, ERROR_ACCESS_DENIED.0);
    assert!(denied);
    note_estats_status(&mut denied, 0);
    note_estats_status(&mut denied, 1168);
    assert!(denied);
}

#[test]
fn default_egress_queries_ipv4_first_without_network_traffic() {
    let mut calls = 0;
    let index = default_egress_index_with(|destination, index| {
        calls += 1;
        // SAFETY: the first query initializes the Ipv4 member of SOCKADDR_INET.
        let v4 = unsafe { destination.Ipv4 };
        assert_eq!(v4.sin_family, AF_INET);
        assert_eq!(v4.sin_port, 0);
        // SAFETY: all IN_ADDR union representations cover the same initialized four bytes.
        assert_eq!(unsafe { v4.sin_addr.S_un.S_addr }, 0);
        *index = 42;
        0
    });
    assert_eq!(index, Some(42));
    assert_eq!(calls, 1);
}

#[test]
fn default_egress_uses_ipv6_when_ipv4_has_no_route_or_index() {
    for status in [0, 1168, 50] {
        let mut calls = 0;
        let index = default_egress_index_with(|destination, index| {
            calls += 1;
            if calls == 1 {
                *index = if status == 0 { 0 } else { 123 };
                return status;
            }
            assert_eq!(*index, 0);
            // SAFETY: the second query initializes the Ipv6 member of SOCKADDR_INET.
            let v6 = unsafe { destination.Ipv6 };
            assert_eq!(v6.sin6_family, AF_INET6);
            assert_eq!(v6.sin6_port, 0);
            // SAFETY: Byte covers the fully initialized IN6_ADDR union storage.
            assert_eq!(unsafe { v6.sin6_addr.u.Byte }, [0; 16]);
            *index = 17;
            0
        });
        assert_eq!(index, Some(17));
        assert_eq!(calls, 2);
    }
}

#[test]
fn default_egress_failures_do_not_reuse_output_indices() {
    for status in [0, 1168, 50, 5] {
        assert_eq!(
            default_egress_index_with(|_, index| {
                *index = if status == 0 { 0 } else { 99 };
                status
            }),
            None
        );
    }
}

#[test]
fn default_egress_maps_interface_index_not_luid_name_or_sort_order() {
    let mut physical = interface(42, "same", "Ethernet", true, 1, 2);
    physical.InterfaceIndex = 7;
    let mut virtual_nic = interface(700, "same", "Virtual NIC", false, 3, 4);
    virtual_nic.InterfaceIndex = 42;
    for (index, expected) in [
        (Some(42), Some(700)),
        (Some(7), Some(42)),
        (Some(99), None),
        (None, None),
    ] {
        let adapters = summarize_adapters(&[virtual_nic, physical], index);
        let marked: Vec<_> = adapters
            .iter()
            .filter(|a| a.is_default_egress)
            .map(|a| a.luid)
            .collect();
        assert_eq!(marked, expected.into_iter().collect::<Vec<_>>());
    }
}

#[test]
fn default_tunnel_is_visible_but_down_loopback_and_filter_routes_are_not_marked() {
    let mut tunnel = interface(500, "VPN", "Tunnel", false, 0, 0);
    tunnel.InterfaceIndex = 15;
    tunnel.Type = IF_TYPE_TUNNEL;
    let adapters = summarize_adapters(&[tunnel], Some(15));
    assert_eq!(adapters.len(), 1);
    assert!(adapters[0].is_default_egress);
    assert!(summarize_adapters(&[tunnel], None).is_empty());
    tunnel.OperStatus = IfOperStatusDown;
    assert!(summarize_adapters(&[tunnel], Some(15)).is_empty());
    tunnel.OperStatus = IfOperStatusUp;
    tunnel.Type = IF_TYPE_SOFTWARE_LOOPBACK;
    assert!(summarize_adapters(&[tunnel], Some(15)).is_empty());
    tunnel.Type = 6;
    tunnel.InterfaceAndOperStatusFlags._bitfield = FILTER_INTERFACE;
    assert!(summarize_adapters(&[tunnel], Some(15)).is_empty());
}

fn interface(luid: u64, alias: &str, desc: &str, hardware: bool, rx: u64, tx: u64) -> MIB_IF_ROW2 {
    let mut row = MIB_IF_ROW2 {
        Type: 6,
        OperStatus: IfOperStatusUp,
        InOctets: rx,
        OutOctets: tx,
        ReceiveLinkSpeed: 1_000_000_000,
        TransmitLinkSpeed: 1_000_000_000,
        ..Default::default()
    };
    row.InterfaceLuid.Value = luid;
    row.InterfaceAndOperStatusFlags._bitfield = if hardware { HARDWARE_INTERFACE } else { 0 };
    for (slot, unit) in row.Alias.iter_mut().zip(alias.encode_utf16()) {
        *slot = unit;
    }
    for (slot, unit) in row.Description.iter_mut().zip(desc.encode_utf16()) {
        *slot = unit;
    }
    row
}

#[test]
fn physical_and_virtual_adapters_sort_hardware_first_and_exclude_filters() {
    let mut filter = interface(99, "filter", "Filter", false, 1000, 2000);
    filter.InterfaceAndOperStatusFlags._bitfield = FILTER_INTERFACE;
    let rows = [
        interface(
            10,
            "vEthernet (Hyper-V)",
            "Hyper-V Virtual Adapter",
            false,
            500,
            700,
        ),
        filter,
        interface(20, "WLAN", "Wi-Fi", true, 300, 400),
        interface(15, "", "以太网 🖧\0ignored", true, 100, 200),
    ];
    let adapters = summarize_adapters(&rows, None);
    assert_eq!(adapters.len(), 3);
    assert_eq!(adapters[0].luid, 20);
    assert_eq!(adapters[0].name, "WLAN");
    assert!(adapters[0].is_hardware);
    assert_eq!(adapters[1].luid, 15);
    assert_eq!(adapters[1].name, "以太网 🖧");
    assert!(adapters[1].is_hardware);
    assert_eq!(adapters[2].luid, 10);
    assert!(!adapters[2].is_hardware);
    assert_eq!(
        (adapters[2].counters.rx_bytes, adapters[2].counters.tx_bytes),
        (500, 700)
    );
}

#[test]
fn loopback_tunnels_and_non_up_interfaces_are_excluded() {
    let mut rows = Vec::new();
    for kind in [IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL] {
        let mut row = interface(1, "excluded", "excluded", true, 1000, 2000);
        row.Type = kind;
        rows.push(row);
    }
    for status in [
        IfOperStatusDormant,
        IfOperStatusDown,
        IfOperStatusLowerLayerDown,
        IfOperStatusNotPresent,
        IfOperStatusTesting,
        IfOperStatusUnknown,
    ] {
        let mut row = interface(2, "excluded", "excluded", true, 1000, 2000);
        row.OperStatus = status;
        rows.push(row);
    }
    assert!(summarize_adapters(&rows, None).is_empty());
    rows.push(interface(3, "virtual", "Virtual Adapter", false, 10, 20));
    rows.push(interface(
        4,
        "virtual 2",
        "Virtual Adapter 2",
        false,
        30,
        40,
    ));
    let adapters = summarize_adapters(&rows, None);
    assert_eq!(adapters.len(), 2);
    assert_eq!(adapters[0].name, "virtual");
    assert_eq!(adapters[1].name, "virtual 2");
}

#[test]
fn empty_and_idle_tables_have_zero_counters() {
    assert!(summarize_adapters(&[], None).is_empty());
    let adapters = summarize_adapters(&[interface(5, "idle", "Idle NIC", true, 0, 0)], None);
    assert_eq!(adapters.len(), 1);
    assert_eq!(
        (adapters[0].counters.rx_bytes, adapters[0].counters.tx_bytes),
        (0, 0)
    );
    assert_eq!(adapters[0].name, "idle");
}

#[test]
fn network_rates_use_elapsed_time_and_counter_differences() {
    let previous = NetworkCounters {
        rx_bytes: 100,
        tx_bytes: 200,
    };
    let current = NetworkCounters {
        rx_bytes: 500,
        tx_bytes: 1000,
    };
    assert_eq!(current.rates(Some(&previous), 2.0), (200, 400));
    assert_eq!(current.rates(Some(&previous), 0.5), (800, 1600));
    assert_eq!(current.rates(Some(&current), 1.0), (0, 0));
}

#[test]
fn first_sample_and_nonpositive_intervals_have_zero_network_rates() {
    let counters = NetworkCounters {
        rx_bytes: 100,
        tx_bytes: 200,
    };
    assert_eq!(counters.rates(None, 1.0), (0, 0));
    for elapsed in [0.0, -1.0] {
        assert_eq!(
            counters.rates(Some(&NetworkCounters::default()), elapsed),
            (0, 0)
        );
    }
}

#[test]
fn counter_resets_saturate_each_direction_independently() {
    let previous = NetworkCounters {
        rx_bytes: 100,
        tx_bytes: 200,
    };
    let current = NetworkCounters {
        rx_bytes: 10,
        tx_bytes: 300,
    };
    assert_eq!(current.rates(Some(&previous), 1.0), (0, 100));
    assert_eq!(previous.rates(Some(&current), 1.0), (90, 0));
}

#[test]
fn adapter_description_replaces_invalid_utf16_and_handles_full_buffers() {
    let mut row = interface(7, "", "", true, 0, 0);
    row.Description[..4].copy_from_slice(&[0xd800, b'A' as u16, 0, b'B' as u16]);
    assert_eq!(summarize_adapters(&[row], None)[0].description, "\u{fffd}A");
    row.Description.fill(b'X' as u16);
    assert_eq!(
        summarize_adapters(&[row], None)[0].description,
        "X".repeat(257)
    );
}

#[test]
fn virtual_adapter_keywords_override_hardware_flag() {
    let cases = [
        ("Mihomo", "Mihomo Tunnel"),
        ("Clash", "Clash Meta"),
        ("Tailscale", "Tailscale Tunnel"),
        ("wg0", "WireGuard Tunnel"),
        ("eth0", "Wintun Userspace Tunnel"),
        ("TAP", "TAP-Windows Adapter V9"),
        ("sing-box", "sing-box TUN"),
        ("vEthernet (WSL)", "Hyper-V Virtual Ethernet Adapter"),
        ("VMware Network Adapter VMnet8", "VMware Virtual Ethernet"),
        ("本地连接* 10", "Microsoft Wi-Fi Direct Virtual Adapter"),
        ("Hosted", "Microsoft Hosted Network Virtual Adapter"),
    ];
    let rows: Vec<MIB_IF_ROW2> = cases
        .iter()
        .enumerate()
        .map(|(i, (alias, desc))| interface(100 + i as u64, alias, desc, true, 10, 20))
        .collect();
    let adapters = summarize_adapters(&rows, None);
    assert_eq!(adapters.len(), cases.len());
    assert!(adapters.iter().all(|a| !a.is_hardware));
}

#[test]
fn meter_fix_real_network_path() {
    use crate::{NetworkAvailability::*, SampleStatus, SystemSummary};
    let adapter = |luid, rx, tx| CollectedAdapter {
        luid,
        name: "test".into(),
        description: String::new(),
        is_hardware: true,
        is_default_egress: false,
        counters: NetworkCounters {
            rx_bytes: rx,
            tx_bytes: tx,
        },
        link_speed_bps: 1_000_000,
    };
    let mut last = std::collections::HashMap::new();
    let mut sample = |rows, dt| {
        let frame = crate::sample_network(rows, &last, dt);
        last = frame.next_net_adapters;
        let (rx, tx, _, _) = crate::select_network_summary(&frame.net_adapters, Some(2));
        SystemSummary {
            network_status: SampleStatus::Ready,
            net_pending_luids: frame.net_pending_luids,
            active_net_adapter_luid: Some(2),
            net_adapters: frame.net_adapters,
            net_rx_bytes_per_sec: rx,
            net_tx_bytes_per_sec: tx,
            ..Default::default()
        }
    };
    assert_eq!(
        sample(vec![adapter(1, 0, 0), adapter(2, 7, 9)], 1.0).network_availability(),
        WarmingUp
    );
    let idle = sample(vec![adapter(1, 1024, 0), adapter(2, 7, 9)], 1.0);
    assert_eq!(idle.network_rates(), Some((0, 0)));
    assert_eq!(idle.history_network_kbps(), Some(0));
    let lost = sample(vec![adapter(1, 2048, 0)], 1.0);
    assert_eq!(lost.network_availability(), Disconnected);
    assert_eq!(lost.network_availability_for(Some(1)), Ready);
    assert_eq!(lost.network_rates(), None);
    assert_eq!(lost.history_network_kbps(), None);
    let back = sample(vec![adapter(1, 3072, 0), adapter(2, 999_000, 0)], 1.0);
    assert_eq!(back.network_availability(), WarmingUp);
    assert_eq!(back.network_availability_for(None), WarmingUp);
    assert_eq!(back.network_availability_for(Some(1)), Ready);
    assert_eq!(back.history_network_kbps(), None);
    let live = sample(vec![adapter(2, 1_000_024, 2048)], 1.0);
    assert_eq!(live.network_rates(), Some((1024, 2048)));
    assert_eq!(live.history_network_kbps(), Some(3));
    assert_eq!(sample(vec![adapter(2, 1, 4096)], 1.0).network_rates(), None);
    assert_eq!(sample(vec![adapter(2, 1, 4096)], 0.0).network_rates(), None);
    assert_eq!(
        sample(vec![adapter(2, 1, 4096)], 1.0).network_rates(),
        Some((0, 0))
    );
    let mut bad = sample(vec![], 1.0);
    bad.network_status = SampleStatus::Unavailable;
    assert_eq!(bad.network_availability(), Unavailable);
    assert_eq!(
        sample(vec![adapter(2, 3_000_000, 0)], 1.0).network_rates(),
        None
    );
}
