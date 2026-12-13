use std::net::{TcpListener, UdpSocket};

use crate::SystemCollector;

use super::*;

fn words(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_ne_bytes())
        .collect()
}

fn table(rows: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = words(&[rows.len() as u32]);
    bytes.extend(rows.iter().flatten());
    bytes
}

fn tcp4(address: [u8; 4], port: u16, pid: u32, state: u32) -> Vec<u8> {
    words(&[
        state,
        u32::from_ne_bytes(address),
        u32::from(port.to_be()),
        0,
        0,
        pid,
    ])
}

fn ipv6_row(protocol: PortProtocol, address: Ipv6Addr, scope: u32, port: u16, pid: u32) -> Vec<u8> {
    let mut bytes = address.octets().to_vec();
    bytes.extend(words(&[scope, u32::from(port.to_be())]));
    if protocol == PortProtocol::Tcp {
        bytes.extend([0; 16]);
        bytes.extend(words(&[0, 0, MIB_TCP_STATE_LISTEN.0 as u32]));
    }
    bytes.extend(words(&[pid]));
    bytes
}

#[test]
fn parses_both_protocols_and_address_families_in_network_byte_order() {
    let mut ports = Vec::new();
    parse_table(
        &table(&[
            tcp4([127, 0, 0, 1], 8080, 42, 2),
            tcp4([0, 0, 0, 0], 443, 43, 5),
        ]),
        AF_INET,
        PortProtocol::Tcp,
        &mut ports,
    )
    .unwrap();
    parse_table(
        &table(&[words(&[
            u32::from_ne_bytes([192, 168, 1, 2]),
            u32::from(53u16.to_be()) | 0xffff0000,
            44,
        ])]),
        AF_INET,
        PortProtocol::Udp,
        &mut ports,
    )
    .unwrap();
    parse_table(
        &table(&[ipv6_row(
            PortProtocol::Tcp,
            Ipv6Addr::LOCALHOST,
            0,
            65535,
            45,
        )]),
        AF_INET6,
        PortProtocol::Tcp,
        &mut ports,
    )
    .unwrap();
    let address: Ipv6Addr = "fe80::1".parse().unwrap();
    parse_table(
        &table(&[ipv6_row(PortProtocol::Udp, address, 12, 5353, 46)]),
        AF_INET6,
        PortProtocol::Udp,
        &mut ports,
    )
    .unwrap();
    let values: Vec<_> = ports
        .iter()
        .map(|p| {
            (
                p.protocol,
                p.local_addr.as_str(),
                p.local_port,
                p.pid,
                p.state,
            )
        })
        .collect();
    assert_eq!(
        values,
        vec![
            (PortProtocol::Tcp, "127.0.0.1", 8080, 42, "LISTENING"),
            (PortProtocol::Udp, "192.168.1.2", 53, 44, "BOUND"),
            (PortProtocol::Tcp, "::1", 65535, 45, "LISTENING"),
            (PortProtocol::Udp, "fe80::1%12", 5353, 46, "BOUND"),
        ]
    );
}

#[test]
fn rejects_truncated_headers_rows_and_invalid_counts() {
    for (protocol, family, row) in [
        (PortProtocol::Tcp, AF_INET, tcp4([0; 4], 80, 42, 2)),
        (PortProtocol::Udp, AF_INET, words(&[0, 53, 42])),
        (
            PortProtocol::Tcp,
            AF_INET6,
            ipv6_row(PortProtocol::Tcp, Ipv6Addr::UNSPECIFIED, 0, 80, 42),
        ),
        (
            PortProtocol::Udp,
            AF_INET6,
            ipv6_row(PortProtocol::Udp, Ipv6Addr::UNSPECIFIED, 0, 53, 42),
        ),
    ] {
        let mut bytes = table(&[row]);
        for length in 0..bytes.len() {
            assert!(matches!(
                parse_table(&bytes[..length], family, protocol, &mut Vec::new()),
                Err(CoreError::Win32(13))
            ));
        }
        bytes[..4].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert!(parse_table(&bytes, family, protocol, &mut Vec::new()).is_err());
        let mut ports = Vec::new();
        parse_table(&[0; 4], family, protocol, &mut ports).unwrap();
        assert!(ports.is_empty());
    }
}

#[test]
fn sorts_and_removes_only_exact_endpoint_duplicates() {
    let port = |protocol, address: &str, local_port, pid| ListeningPort {
        protocol,
        local_addr: address.to_owned(),
        local_port,
        pid,
        process_name: String::new(),
        state: "BOUND",
    };
    let mut ports = vec![
        port(PortProtocol::Udp, "::", 80, 10),
        port(PortProtocol::Tcp, "::", 80, 10),
        port(PortProtocol::Tcp, "0.0.0.0", 80, 10),
        port(PortProtocol::Tcp, "::", 80, 10),
        port(PortProtocol::Tcp, "::", 80, 20),
        port(PortProtocol::Udp, "::", 53, 20),
    ];
    sort_and_dedup(&mut ports);
    let values: Vec<_> = ports
        .iter()
        .map(|p| (p.local_port, p.protocol, p.pid, p.local_addr.as_str()))
        .collect();
    assert_eq!(
        values,
        vec![
            (53, PortProtocol::Udp, 20, "::"),
            (80, PortProtocol::Tcp, 10, "0.0.0.0"),
            (80, PortProtocol::Tcp, 10, "::"),
            (80, PortProtocol::Tcp, 20, "::"),
            (80, PortProtocol::Udp, 10, "::"),
        ]
    );
}

#[test]
fn collects_live_ipv4_ipv6_sockets_with_names_and_reuses_scratch()
-> Result<(), Box<dyn std::error::Error>> {
    let tcp4 = TcpListener::bind("127.0.0.1:0")?;
    let tcp6 = TcpListener::bind("[::1]:0")?;
    let udp4 = UdpSocket::bind("127.0.0.1:0")?;
    let udp6 = UdpSocket::bind("[::1]:0")?;
    let mut collector = SystemCollector::new()?;
    collector.port_buffer.resize(1, 0);
    let snapshot = collector.collect()?;
    let own_name = &snapshot
        .processes
        .iter()
        .find(|p| p.pid == std::process::id())
        .unwrap()
        .name;
    for (protocol, address) in [
        (PortProtocol::Tcp, tcp4.local_addr()?),
        (PortProtocol::Tcp, tcp6.local_addr()?),
        (PortProtocol::Udp, udp4.local_addr()?),
        (PortProtocol::Udp, udp6.local_addr()?),
    ] {
        let port = snapshot
            .ports
            .iter()
            .find(|p| {
                p.protocol == protocol
                    && p.local_port == address.port()
                    && p.pid == std::process::id()
            })
            .unwrap();
        assert_eq!(port.local_addr, address.ip().to_string());
        assert_eq!(&port.process_name, own_name);
    }
    assert!(collector.port_buffer.len() > 1);
    collector.port_buffer.resize(1024 * 1024, 0);
    let pointer = collector.port_buffer.as_ptr();
    let ports = collect(&mut collector.port_buffer, &[])?;
    assert_eq!(pointer, collector.port_buffer.as_ptr());
    assert!(
        ports
            .iter()
            .all(|p| p.process_name == format!("PID {}", p.pid))
    );
    assert!(
        ports
            .windows(2)
            .all(|p| (p[0].local_port, p[0].protocol, p[0].pid)
                <= (p[1].local_port, p[1].protocol, p[1].pid))
    );
    Ok(())
}
