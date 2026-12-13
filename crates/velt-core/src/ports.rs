use std::collections::HashMap;
use std::mem::offset_of;
use std::net::{Ipv4Addr, Ipv6Addr};

use windows::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATA, ERROR_NOT_ENOUGH_MEMORY,
};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP_STATE_DELETE_TCB, MIB_TCP_STATE_LISTEN,
    MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_LH, MIB_TCPROW_OWNER_PID,
    MIB_TCPTABLE_OWNER_PID, MIB_UDP6ROW_OWNER_PID, MIB_UDP6TABLE_OWNER_PID, MIB_UDPROW_OWNER_PID,
    MIB_UDPTABLE_OWNER_PID, SetTcpEntry, TCP_TABLE_OWNER_PID_ALL, TCP_TABLE_OWNER_PID_LISTENER,
    UDP_TABLE_OWNER_PID,
};
use windows::Win32::Networking::WinSock::{ADDRESS_FAMILY, AF_INET, AF_INET6};

use crate::{CoreError, ProcessSample};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PortProtocol {
    Tcp,
    Udp,
}

#[derive(Debug, Clone)]
pub struct ListeningPort {
    pub protocol: PortProtocol,
    pub local_addr: String,
    pub local_port: u16,
    pub pid: u32,
    pub process_name: String,
    pub state: &'static str,
}

pub(super) fn collect(
    buffer: &mut Vec<u8>,
    processes: &[ProcessSample],
) -> Result<Vec<ListeningPort>, CoreError> {
    let mut ports = Vec::new();
    for family in [AF_INET, AF_INET6] {
        for protocol in [PortProtocol::Tcp, PortProtocol::Udp] {
            let length = query_table(buffer, family, protocol)?;
            parse_table(&buffer[..length], family, protocol, &mut ports)?;
        }
    }
    sort_and_dedup(&mut ports);
    let names: HashMap<_, _> = processes.iter().map(|p| (p.pid, p.name.as_str())).collect();
    for port in &mut ports {
        port.process_name = names
            .get(&port.pid)
            .map_or_else(|| format!("PID {}", port.pid), |name| (*name).to_owned());
    }
    Ok(ports)
}

fn query_table(
    buffer: &mut Vec<u8>,
    family: ADDRESS_FAMILY,
    protocol: PortProtocol,
) -> Result<usize, CoreError> {
    loop {
        let mut length =
            u32::try_from(buffer.len()).map_err(|_| CoreError::Win32(ERROR_NOT_ENOUGH_MEMORY.0))?;
        let pointer = if buffer.is_empty() {
            None
        } else {
            Some(buffer.as_mut_ptr().cast())
        };
        // SAFETY: buffer and length are writable; table class matches the address family.
        let status = unsafe {
            match protocol {
                PortProtocol::Tcp => GetExtendedTcpTable(
                    pointer,
                    &mut length,
                    false,
                    family.0 as u32,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                ),
                PortProtocol::Udp => GetExtendedUdpTable(
                    pointer,
                    &mut length,
                    false,
                    family.0 as u32,
                    UDP_TABLE_OWNER_PID,
                    0,
                ),
            }
        };
        if status == ERROR_INSUFFICIENT_BUFFER.0 && length as usize > buffer.len() {
            buffer.resize(length as usize, 0);
            continue;
        }
        if status != 0 {
            return Err(CoreError::Win32(status));
        }
        if length as usize > buffer.len() {
            return Err(CoreError::Win32(ERROR_INVALID_DATA.0));
        }
        return Ok(length as usize);
    }
}

fn parse_table(
    buffer: &[u8],
    family: ADDRESS_FAMILY,
    protocol: PortProtocol,
    ports: &mut Vec<ListeningPort>,
) -> Result<(), CoreError> {
    let invalid_data = || CoreError::Win32(ERROR_INVALID_DATA.0);
    let count = buffer.get(..4).ok_or_else(invalid_data)?;
    let count = u32::from_ne_bytes(count.try_into().map_err(|_| invalid_data())?) as usize;
    let (offset, row_size) = match (protocol, family) {
        (PortProtocol::Tcp, AF_INET) => (
            offset_of!(MIB_TCPTABLE_OWNER_PID, table),
            size_of::<MIB_TCPROW_OWNER_PID>(),
        ),
        (PortProtocol::Tcp, AF_INET6) => (
            offset_of!(MIB_TCP6TABLE_OWNER_PID, table),
            size_of::<MIB_TCP6ROW_OWNER_PID>(),
        ),
        (PortProtocol::Udp, AF_INET) => (
            offset_of!(MIB_UDPTABLE_OWNER_PID, table),
            size_of::<MIB_UDPROW_OWNER_PID>(),
        ),
        (PortProtocol::Udp, AF_INET6) => (
            offset_of!(MIB_UDP6TABLE_OWNER_PID, table),
            size_of::<MIB_UDP6ROW_OWNER_PID>(),
        ),
        _ => return Err(invalid_data()),
    };
    let end = count
        .checked_mul(row_size)
        .and_then(|n| offset.checked_add(n))
        .ok_or_else(invalid_data)?;
    let rows = buffer.get(offset..end).ok_or_else(invalid_data)?;
    for bytes in rows.chunks_exact(row_size) {
        let (local_addr, local_port, pid) = match (protocol, family) {
            (PortProtocol::Tcp, AF_INET) => {
                // SAFETY: chunk covers the integer-only row; alignment is not assumed.
                let row = unsafe {
                    bytes
                        .as_ptr()
                        .cast::<MIB_TCPROW_OWNER_PID>()
                        .read_unaligned()
                };
                if row.dwState != MIB_TCP_STATE_LISTEN.0 as u32 {
                    continue;
                }
                (
                    Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()).to_string(),
                    row.dwLocalPort,
                    row.dwOwningPid,
                )
            }
            (PortProtocol::Tcp, AF_INET6) => {
                // SAFETY: chunk covers the integer-only row; alignment is not assumed.
                let row = unsafe {
                    bytes
                        .as_ptr()
                        .cast::<MIB_TCP6ROW_OWNER_PID>()
                        .read_unaligned()
                };
                if row.dwState != MIB_TCP_STATE_LISTEN.0 as u32 {
                    continue;
                }
                (
                    ipv6_address(row.ucLocalAddr, row.dwLocalScopeId),
                    row.dwLocalPort,
                    row.dwOwningPid,
                )
            }
            (PortProtocol::Udp, AF_INET) => {
                // SAFETY: chunk covers the integer-only row; alignment is not assumed.
                let row = unsafe {
                    bytes
                        .as_ptr()
                        .cast::<MIB_UDPROW_OWNER_PID>()
                        .read_unaligned()
                };
                (
                    Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()).to_string(),
                    row.dwLocalPort,
                    row.dwOwningPid,
                )
            }
            (PortProtocol::Udp, AF_INET6) => {
                // SAFETY: chunk covers the integer-only row; alignment is not assumed.
                let row = unsafe {
                    bytes
                        .as_ptr()
                        .cast::<MIB_UDP6ROW_OWNER_PID>()
                        .read_unaligned()
                };
                (
                    ipv6_address(row.ucLocalAddr, row.dwLocalScopeId),
                    row.dwLocalPort,
                    row.dwOwningPid,
                )
            }
            _ => return Err(invalid_data()),
        };
        ports.push(ListeningPort {
            protocol,
            local_addr,
            local_port: u16::from_be(local_port as u16),
            pid,
            process_name: String::new(),
            state: match protocol {
                PortProtocol::Tcp => "LISTENING",
                PortProtocol::Udp => "BOUND",
            },
        });
    }
    Ok(())
}

fn ipv6_address(address: [u8; 16], scope: u32) -> String {
    let address = Ipv6Addr::from(address);
    if scope == 0 {
        address.to_string()
    } else {
        format!("{address}%{scope}")
    }
}

fn sort_and_dedup(ports: &mut Vec<ListeningPort>) {
    ports.sort_unstable_by(|a, b| {
        (a.local_port, a.protocol, a.pid, &a.local_addr).cmp(&(
            b.local_port,
            b.protocol,
            b.pid,
            &b.local_addr,
        ))
    });
    ports.dedup_by(|a, b| {
        a.protocol == b.protocol
            && a.local_addr == b.local_addr
            && a.local_port == b.local_port
            && a.pid == b.pid
    });
}

pub fn disconnect_tcp_port_connections(
    local_addr: &str,
    local_port: u16,
    pid: u32,
) -> Result<usize, CoreError> {
    let mut buffer = vec![0u8; 8192];
    let length = loop {
        let mut len =
            u32::try_from(buffer.len()).map_err(|_| CoreError::Win32(ERROR_NOT_ENOUGH_MEMORY.0))?;
        // SAFETY: buffer and len are valid for GetExtendedTcpTable with TCP_TABLE_OWNER_PID_ALL.
        let status = unsafe {
            GetExtendedTcpTable(
                Some(buffer.as_mut_ptr().cast()),
                &mut len,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER.0 && len as usize > buffer.len() {
            buffer.resize(len as usize, 0);
            continue;
        }
        if status != 0 {
            return Err(CoreError::Win32(status));
        }
        break len as usize;
    };

    let slice = &buffer[..length];
    let count_bytes = slice
        .get(..4)
        .ok_or(CoreError::Win32(ERROR_INVALID_DATA.0))?;
    let count = u32::from_ne_bytes(
        count_bytes
            .try_into()
            .map_err(|_| CoreError::Win32(ERROR_INVALID_DATA.0))?,
    ) as usize;
    let offset = offset_of!(MIB_TCPTABLE_OWNER_PID, table);
    let row_size = size_of::<MIB_TCPROW_OWNER_PID>();
    let end = count
        .checked_mul(row_size)
        .and_then(|n| offset.checked_add(n))
        .ok_or(CoreError::Win32(ERROR_INVALID_DATA.0))?;
    let rows = slice
        .get(offset..end)
        .ok_or(CoreError::Win32(ERROR_INVALID_DATA.0))?;

    let mut closed = 0usize;
    let mut last_err = None;
    for bytes in rows.chunks_exact(row_size) {
        // SAFETY: chunks_exact(row_size) guarantees bytes has exact MIB_TCPROW_OWNER_PID length.
        let row = unsafe {
            bytes
                .as_ptr()
                .cast::<MIB_TCPROW_OWNER_PID>()
                .read_unaligned()
        };
        if row.dwState == MIB_TCP_STATE_LISTEN.0 as u32 || row.dwOwningPid != pid {
            continue;
        }
        let port = u16::from_be(row.dwLocalPort as u16);
        if port != local_port {
            continue;
        }
        let addr = Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()).to_string();
        if local_addr != "0.0.0.0" && addr != local_addr {
            continue;
        }
        let mut kill_row = MIB_TCPROW_LH::default();
        kill_row.Anonymous.dwState = MIB_TCP_STATE_DELETE_TCB.0 as u32;
        kill_row.dwLocalAddr = row.dwLocalAddr;
        kill_row.dwLocalPort = row.dwLocalPort;
        kill_row.dwRemoteAddr = row.dwRemoteAddr;
        kill_row.dwRemotePort = row.dwRemotePort;
        // SAFETY: kill_row is a valid MIB_TCPROW with MIB_TCP_STATE_DELETE_TCB.
        let status = unsafe { SetTcpEntry(&kill_row) };
        if status == 0 {
            closed += 1;
        } else {
            last_err = Some(status);
        }
    }
    if closed > 0 {
        Ok(closed)
    } else if let Some(err) = last_err {
        Err(CoreError::Win32(err))
    } else {
        Ok(0)
    }
}

#[cfg(test)]
mod tests;
