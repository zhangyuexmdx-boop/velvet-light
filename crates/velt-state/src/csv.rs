//! RFC 4180 CSV formatting with UTF-8 BOM and row-detail helpers.

use std::fmt::Write;
use velt_core::Fixed;
use velt_core::{
    ListeningPort, PortProtocol, ServiceInfo, ServiceStartType, ServiceStatus, StartupItem,
    StartupSource,
};

use crate::{ProcessListItem, ProcessRow};

pub const UTF8_BOM: &str = "\u{FEFF}";

#[derive(Debug, Clone, Copy)]
pub struct ProcessCsvColumns {
    pub show_pid: bool,
    pub show_status: bool,
    pub show_gpu: bool,
    pub show_disk: bool,
    pub show_net: bool,
    pub show_threads: bool,
}

/// Escapes a CSV field and neutralizes spreadsheet formulas.
pub fn write_csv_field(out: &mut String, field: &str) {
    let formula = field
        .trim_start_matches(|c: char| c.is_whitespace() || c.is_control() || c == '\u{feff}')
        .starts_with(['=', '+', '-', '@'])
        || field.starts_with(['\t', '\r', '\n']);
    if formula || field.contains([',', '"', '\n', '\r']) {
        out.push('"');
        if formula {
            out.push('\'');
        }
        for ch in field.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

fn push_csv_row(out: &mut String, fields: &[&str]) {
    for (idx, field) in fields.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_csv_field(out, field);
    }
    out.push_str("\r\n");
}

fn format_bytes_mb(bytes: u64) -> String {
    let mut s = String::with_capacity(16);
    velt_core::write_bytes_mb(&mut s, bytes);
    s
}

fn format_rate_mb_s(bps: u64) -> String {
    let mut s = String::with_capacity(16);
    velt_core::write_rate_mb_s(&mut s, bps);
    s
}

pub fn format_process_row_detail(row: &ProcessRow) -> String {
    let status = row.status_label().unwrap_or("运行中");
    let mem_mb = row.memory_bytes as f64 / (1024.0 * 1024.0);
    let disk_mb = row.disk_bytes_per_sec as f64 / (1024.0 * 1024.0);
    let net_mb = row.net_bps as f64 / (1024.0 * 1024.0);
    format!(
        "{}\tPID: {}\t状态: {}\tCPU: {:.1}%\tGPU: {:.1}%\t内存: {:.1} MB\t磁盘: {:.2} MB/s\t网络: {:.2} MB/s\t线程: {}\t句柄: {}",
        row.name,
        row.pid,
        status,
        Fixed::new(row.cpu_percent),
        Fixed::new(row.gpu_percent),
        Fixed::new(mem_mb),
        Fixed::new(disk_mb),
        Fixed::new(net_mb),
        row.threads,
        row.handles
    )
}

pub fn format_service_row_detail(svc: &ServiceInfo) -> String {
    let pid = svc.pid.map_or_else(|| "—".to_owned(), |p| p.to_string());
    format!(
        "{}\t{}\tPID: {}\t状态: {}\t启动类型: {}",
        svc.name,
        svc.display_name,
        pid,
        service_status_label(svc.status),
        service_start_type_label(svc.start_type)
    )
}

pub fn format_startup_row_detail(item: &StartupItem) -> String {
    let state = if item.enabled {
        "已启用"
    } else {
        "已禁用"
    };
    format!(
        "{}\t来源: {}\t状态: {}\t命令: {}",
        item.name,
        startup_source_label(item.source),
        state,
        item.command
    )
}

pub fn format_port_row_detail(port: &ListeningPort) -> String {
    let proto = port_protocol_label(port);
    format!(
        "{}\t{}:{}\t状态: {}\tPID: {}\t进程: {}",
        proto, port.local_addr, port.local_port, port.state, port.pid, port.process_name
    )
}

fn service_status_label(status: ServiceStatus) -> &'static str {
    match status {
        ServiceStatus::Running => "运行中",
        ServiceStatus::Stopped => "已停止",
        ServiceStatus::Paused => "已暂停",
        ServiceStatus::StartPending => "正在启动",
        ServiceStatus::StopPending => "正在停止",
        ServiceStatus::Other(_) => "其他",
    }
}

fn service_start_type_label(start_type: ServiceStartType) -> &'static str {
    match start_type {
        ServiceStartType::Auto => "自动",
        ServiceStartType::AutoDelayed => "自动 (延迟)",
        ServiceStartType::Manual => "手动",
        ServiceStartType::Disabled => "已禁用",
        ServiceStartType::Boot => "引导",
        ServiceStartType::System => "系统",
        ServiceStartType::Unknown => "未知",
    }
}

fn startup_source_label(source: StartupSource) -> &'static str {
    match source {
        StartupSource::RegistryCurrentUser => "HKCU Run",
        StartupSource::RegistryLocalMachine => "HKLM Run",
        StartupSource::StartupFolder => "启动文件夹",
    }
}

fn port_protocol_label(port: &ListeningPort) -> &'static str {
    let is_v6 = port.local_addr.contains(':');
    match (port.protocol, is_v6) {
        (PortProtocol::Tcp, false) => "TCP",
        (PortProtocol::Tcp, true) => "TCPv6",
        (PortProtocol::Udp, false) => "UDP",
        (PortProtocol::Udp, true) => "UDPv6",
    }
}

impl crate::AppState {
    /// Export one row per matching live instance, never presentation rows.
    pub fn process_csv(&self, cols: ProcessCsvColumns) -> String {
        export_rows(self.matching_process_instances().iter(), cols)
    }
}

pub fn export_processes_csv(items: &[ProcessListItem], cols: ProcessCsvColumns) -> String {
    let mut seen = std::collections::HashSet::new();
    let rows = items
        .iter()
        .filter(|item| {
            item.category_header.is_none()
                && item.lifecycle != crate::LifecycleState::Exited
                && !(item.is_expanded && item.row.child_count > 1)
                && seen.insert((item.row.pid, item.row.create_time))
        })
        .map(|item| &item.row);
    export_rows(rows, cols)
}

fn export_rows<'a>(rows: impl Iterator<Item = &'a ProcessRow>, cols: ProcessCsvColumns) -> String {
    let mut out = String::from(UTF8_BOM);
    let mut headers = vec!["名称"];
    if cols.show_pid {
        headers.push("PID");
    }
    if cols.show_status {
        headers.push("状态");
    }
    headers.push("CPU");
    if cols.show_gpu {
        headers.push("GPU");
    }
    headers.push("内存");
    if cols.show_disk {
        headers.push("磁盘");
    }
    if cols.show_net {
        headers.push("网络");
    }
    if cols.show_threads {
        headers.push("线程");
    }
    push_csv_row(&mut out, &headers);

    let mut buf = String::with_capacity(64);
    for r in rows {
        let mut fields: Vec<String> = Vec::with_capacity(headers.len());
        fields.push(r.name.clone());
        if cols.show_pid {
            fields.push(r.pid.to_string());
        }
        if cols.show_status {
            fields.push(r.status_label().unwrap_or("运行中").to_owned());
        }
        buf.clear();
        let _ = write!(buf, "{:.1}%", Fixed::new(r.cpu_percent));
        fields.push(buf.clone());
        if cols.show_gpu {
            buf.clear();
            let _ = write!(buf, "{:.1}%", Fixed::new(r.gpu_percent));
            fields.push(buf.clone());
        }
        fields.push(format_bytes_mb(r.memory_bytes));
        if cols.show_disk {
            fields.push(format_rate_mb_s(r.disk_bytes_per_sec));
        }
        if cols.show_net {
            fields.push(format_rate_mb_s(r.net_bps));
        }
        if cols.show_threads {
            fields.push(r.threads.to_string());
        }
        let refs: Vec<&str> = fields.iter().map(String::as_str).collect();
        push_csv_row(&mut out, &refs);
    }
    out
}

pub fn export_services_csv(services: &[&ServiceInfo]) -> String {
    let mut out = String::from(UTF8_BOM);
    push_csv_row(
        &mut out,
        &["服务名", "显示名称", "PID", "状态", "启动类型", "描述"],
    );
    for svc in services {
        let pid = svc.pid.map_or_else(String::new, |p| p.to_string());
        push_csv_row(
            &mut out,
            &[
                &svc.name,
                &svc.display_name,
                &pid,
                service_status_label(svc.status),
                service_start_type_label(svc.start_type),
                &svc.description,
            ],
        );
    }
    out
}

pub fn export_startup_csv(items: &[StartupItem]) -> String {
    let mut out = String::from(UTF8_BOM);
    push_csv_row(&mut out, &["名称", "来源", "状态", "命令"]);
    for item in items {
        let state = if item.enabled {
            "已启用"
        } else {
            "已禁用"
        };
        push_csv_row(
            &mut out,
            &[
                &item.name,
                startup_source_label(item.source),
                state,
                &item.command,
            ],
        );
    }
    out
}

pub fn export_ports_csv(ports: &[&ListeningPort]) -> String {
    let mut out = String::from(UTF8_BOM);
    push_csv_row(
        &mut out,
        &["协议", "本地地址", "本地端口", "状态", "PID", "进程"],
    );
    for port in ports {
        let proto = port_protocol_label(port);
        let lport = port.local_port.to_string();
        let pid = port.pid.to_string();
        push_csv_row(
            &mut out,
            &[
                proto,
                &port.local_addr,
                &lport,
                port.state,
                &pid,
                &port.process_name,
            ],
        );
    }
    out
}

#[cfg(test)]
mod formula_tests {
    use super::*;

    #[test]
    fn formulas_and_leading_controls_are_neutralized_without_losing_csv_escaping() {
        for field in [
            "=1+1",
            "+cmd",
            "-1",
            "@SUM(A1)",
            "  =1",
            "\t=1",
            "\r=1",
            "\n=1",
            "\u{feff}=1",
        ] {
            let mut out = String::new();
            write_csv_field(&mut out, field);
            assert!(out.starts_with("\"'"));
            assert!(out.ends_with('"'));
        }
        let mut out = String::new();
        write_csv_field(&mut out, "=HYPERLINK(\"x\",\"y\")");
        assert_eq!(out, "\"'=HYPERLINK(\"\"x\"\",\"\"y\"\")\"");
    }
}
