//! Bounded 30-day history storage and local-time formatting.

use std::collections::VecDeque;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, FileTimeToSystemTime, SystemTimeToFileTime,
    SystemTimeToTzSpecificLocalTimeEx,
};

use crate::ProcessSample;

const MAGIC: &[u8; 4] = b"PLSH";
const VERSION_V1: u32 = 1;
const VERSION_V2: u32 = 2;
// V3 appends one validity byte after each otherwise identical V2 record.
// Use V2 when all values are present, preserving legacy data byte for byte.
const VERSION_V3: u32 = 3;
const RECORD_BYTES_V1: usize = 110;
const RECORD_BYTES_V2: usize = 170;
const RECORD_BYTES_V3: usize = RECORD_BYTES_V2 + 1;
pub const HISTORY_SAMPLE_SECS: u64 = 60;
pub const HISTORY_RETENTION_SECS: u64 = 30 * 24 * 3600;
pub const MAX_HISTORY_ENTRIES: usize = (HISTORY_RETENTION_SECS / HISTORY_SAMPLE_SECS) as usize;
const MAX_HISTORY_FILE_BYTES: u64 = 8 + MAX_HISTORY_ENTRIES as u64 * RECORD_BYTES_V3 as u64;

/// Matches the one-decimal precision stored in history.bin.
pub fn round_history_percent(value: f32) -> f32 {
    (value.clamp(0.0, 100.0) * 10.0).round() / 10.0
}
pub const SEVEN_DAYS_SECS: u64 = 7 * 24 * 3600;
pub const ONE_DAY_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TopProcessStat {
    pub name: String,
    pub cpu_percent: f32,
    pub memory_mb: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryPoint {
    pub timestamp_secs: u64,
    pub cpu_percent: f32,
    pub memory_percent: f32,
    pub disk_kbps: u32,
    /// None marks a missing reading. Measured zero and the full u32 range remain valid.
    pub net_kbps: Option<u32>,
    pub top_processes: [TopProcessStat; 5],
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HistorySummary {
    pub peak_cpu: f32,
    pub avg_cpu: f32,
    pub peak_mem: f32,
    pub avg_mem: f32,
    pub count: usize,
    pub span_secs: u64,
}

pub fn summarize_history(pts: &[&HistoryPoint]) -> HistorySummary {
    if pts.is_empty() {
        return HistorySummary::default();
    }
    let mut peak_cpu = 0.0_f32;
    let mut sum_cpu = 0.0_f64;
    let mut peak_mem = 0.0_f32;
    let mut sum_mem = 0.0_f64;
    let mut min_ts = u64::MAX;
    let mut max_ts = 0_u64;
    for p in pts {
        peak_cpu = peak_cpu.max(p.cpu_percent);
        peak_mem = peak_mem.max(p.memory_percent);
        sum_cpu += f64::from(p.cpu_percent);
        sum_mem += f64::from(p.memory_percent);
        min_ts = min_ts.min(p.timestamp_secs);
        max_ts = max_ts.max(p.timestamp_secs);
    }
    let n = pts.len() as f64;
    HistorySummary {
        peak_cpu,
        avg_cpu: (sum_cpu / n) as f32,
        peak_mem,
        avg_mem: (sum_mem / n) as f32,
        count: pts.len(),
        span_secs: max_ts.saturating_sub(min_ts),
    }
}

#[derive(Debug, Default)]
pub struct HistoryStore {
    entries: VecDeque<HistoryPoint>,
    load_issue: Option<&'static str>,
}

pub fn history_file_path() -> Option<PathBuf> {
    crate::settings::app_data_dir().map(|dir| dir.join("history.bin"))
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Uses the same Windows local-time conversion as history labels.
pub fn local_utc_offset_secs(unix_secs: u64) -> i64 {
    local_unix_secs(unix_secs).saturating_sub(unix_secs.min(i64::MAX as u64) as i64)
}

fn local_unix_secs(unix_secs: u64) -> i64 {
    local_unix_secs_in_zone(unix_secs, None)
}

fn local_unix_secs_in_zone(unix_secs: u64, zone: Option<&DYNAMIC_TIME_ZONE_INFORMATION>) -> i64 {
    const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
    let ft_ticks = unix_secs
        .saturating_add(EPOCH_DIFF_SECS)
        .saturating_mul(10_000_000);
    let utc_ft = FILETIME {
        dwLowDateTime: ft_ticks as u32,
        dwHighDateTime: (ft_ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    let mut local_ft = FILETIME::default();
    // SAFETY: All buffers and the optional zone are live; None selects the current dynamic zone.
    let local_ticks = unsafe {
        if FileTimeToSystemTime(&utc_ft, &mut utc).is_ok()
            && SystemTimeToTzSpecificLocalTimeEx(zone.map(std::ptr::from_ref), &utc, &mut local)
                .is_ok()
            && SystemTimeToFileTime(&local, &mut local_ft).is_ok()
        {
            ((local_ft.dwHighDateTime as u64) << 32) | (local_ft.dwLowDateTime as u64)
        } else {
            ft_ticks
        }
    };
    (local_ticks / 10_000_000).saturating_sub(EPOCH_DIFF_SECS) as i64
}

pub fn format_unix_local(unix_secs: u64) -> String {
    let mut out = String::new();
    format_unix_local_into(&mut out, unix_secs);
    out
}

/// Formats local time using caller-owned storage.
pub fn format_unix_local_into(out: &mut String, unix_secs: u64) -> &str {
    use std::fmt::Write;
    let local_unix = local_unix_secs(unix_secs);
    let days = local_unix.div_euclid(86_400);
    let rem = local_unix.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    out.clear();
    let _ = write!(out, "{month:02}-{day:02} {hour:02}:{min:02}");
    out
}

/// Formats local `HH:MM:SS` time using caller-owned storage without heap allocation.
pub fn format_unix_local_hms_into(out: &mut String, unix_secs: u64) -> &str {
    use std::fmt::Write;
    let local_unix = local_unix_secs(unix_secs);
    let rem = local_unix.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    out.clear();
    let _ = write!(out, "{hour:02}:{min:02}:{sec:02}");
    out
}

pub fn format_filetime_local(filetime_100ns: i64) -> String {
    if filetime_100ns <= 0 {
        return "—".to_owned();
    }
    const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
    let unix = (filetime_100ns as u64 / 10_000_000).saturating_sub(EPOCH_DIFF_SECS);
    format_unix_local(unix)
}

pub fn format_process_uptime(filetime_100ns: i64) -> String {
    if filetime_100ns <= 0 {
        return "—".to_owned();
    }
    const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
    let start_unix = (filetime_100ns as u64 / 10_000_000).saturating_sub(EPOCH_DIFF_SECS);
    let secs = now_unix_secs().saturating_sub(start_unix);
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if d > 0 {
        format!("{d}d {h}h {m}m")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

pub fn top5_from_processes(processes: &[ProcessSample]) -> [TopProcessStat; 5] {
    let mut candidates: Vec<&ProcessSample> = processes.iter().filter(|p| p.pid > 0).collect();
    candidates.sort_unstable_by(|a, b| {
        b.cpu_percent
            .partial_cmp(&a.cpu_percent)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.private_working_set.cmp(&a.private_working_set))
    });
    let mut out = [
        TopProcessStat::default(),
        TopProcessStat::default(),
        TopProcessStat::default(),
        TopProcessStat::default(),
        TopProcessStat::default(),
    ];
    for (idx, proc_item) in candidates.into_iter().take(5).enumerate() {
        out[idx] = TopProcessStat {
            name: proc_item.name.clone(),
            cpu_percent: proc_item.cpu_percent.clamp(0.0, 100.0),
            memory_mb: (proc_item.private_working_set / (1024 * 1024)).min(u32::MAX as u64) as u32,
        };
    }
    out
}

fn truncate_utf8_23(s: &str) -> (u8, [u8; 23]) {
    let mut buf = [0u8; 23];
    let mut len = 0usize;
    for ch in s.chars() {
        let ch_len = ch.len_utf8();
        if len + ch_len > 23 {
            break;
        }
        ch.encode_utf8(&mut buf[len..]);
        len += ch_len;
    }
    (len as u8, buf)
}

impl HistoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_issue(&self) -> Option<&'static str> {
        self.load_issue
    }

    fn read_only(message: &'static str) -> Self {
        Self {
            load_issue: Some(message),
            ..Self::default()
        }
    }

    fn prune_before(&mut self, now: u64) {
        let first = now.saturating_sub(HISTORY_RETENTION_SECS);
        while self
            .entries
            .front()
            .is_some_and(|point| point.timestamp_secs < first)
        {
            self.entries.pop_front();
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &VecDeque<HistoryPoint> {
        &self.entries
    }

    pub fn push(&mut self, mut point: HistoryPoint) {
        point.cpu_percent = round_history_percent(point.cpu_percent);
        point.memory_percent = round_history_percent(point.memory_percent);
        for top in &mut point.top_processes {
            top.cpu_percent = round_history_percent(top.cpu_percent);
        }
        let cutoff = point.timestamp_secs.saturating_sub(HISTORY_RETENTION_SECS);
        let cutoff = self.entries.back().map_or(cutoff, |last| {
            cutoff.max(last.timestamp_secs.saturating_sub(HISTORY_RETENTION_SECS))
        });
        if point.timestamp_secs < cutoff {
            return;
        }
        while self
            .entries
            .front()
            .is_some_and(|p| p.timestamp_secs < cutoff)
        {
            self.entries.pop_front();
        }
        let mut index = self
            .entries
            .partition_point(|p| p.timestamp_secs <= point.timestamp_secs);
        if self.entries.len() >= MAX_HISTORY_ENTRIES {
            if index == 0 {
                return;
            }
            self.entries.pop_front();
            index -= 1;
        }
        self.entries.insert(index, point);
    }

    pub fn query_window(&self, now_secs: u64, window_secs: u64) -> Vec<&HistoryPoint> {
        let cutoff = now_secs.saturating_sub(window_secs);
        self.entries
            .iter()
            .filter(|e| (cutoff..=now_secs).contains(&e.timestamp_secs))
            .collect()
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let (version, size) = if self.entries.iter().any(|e| e.net_kbps.is_none()) {
            (VERSION_V3, RECORD_BYTES_V3)
        } else {
            (VERSION_V2, RECORD_BYTES_V2)
        };
        let mut out = Vec::with_capacity(8 + self.entries.len() * size);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&version.to_le_bytes());
        for e in &self.entries {
            out.extend_from_slice(&e.timestamp_secs.to_le_bytes());
            let cpu_x10 = (e.cpu_percent.clamp(0.0, 100.0) * 10.0).round() as u16;
            let mem_x10 = (e.memory_percent.clamp(0.0, 100.0) * 10.0).round() as u16;
            out.extend_from_slice(&cpu_x10.to_le_bytes());
            out.extend_from_slice(&mem_x10.to_le_bytes());
            out.extend_from_slice(&e.disk_kbps.to_le_bytes());
            out.extend_from_slice(&e.net_kbps.unwrap_or_default().to_le_bytes());
            for tp in &e.top_processes {
                let (nlen, nbuf) = truncate_utf8_23(&tp.name);
                out.push(nlen);
                out.extend_from_slice(&nbuf);
                let p_cpu = (tp.cpu_percent.clamp(0.0, 100.0) * 10.0).round() as u16;
                out.extend_from_slice(&p_cpu.to_le_bytes());
                out.extend_from_slice(&tp.memory_mb.to_le_bytes());
            }
            if version == VERSION_V3 {
                out.push(u8::from(e.net_kbps.is_some()));
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn decode(bytes: &[u8]) -> Self {
        Self::decode_reader(bytes, Some(bytes.len() as u64))
    }

    pub(crate) fn decode_reader(mut reader: impl Read, file_len: Option<u64>) -> Self {
        let mut header = [0u8; 8];
        if reader.read_exact(&mut header).is_err() || &header[0..4] != MAGIC {
            return Self::read_only("历史文件头无效或无法读取");
        }
        let ver = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let (record_bytes, top_count) = match ver {
            VERSION_V1 => (RECORD_BYTES_V1, 3usize),
            VERSION_V2 => (RECORD_BYTES_V2, 5usize),
            VERSION_V3 => (RECORD_BYTES_V3, 5usize),
            _ => return Self::read_only("不支持的历史文件版本"),
        };
        let max_bytes = 8 + MAX_HISTORY_ENTRIES as u64 * record_bytes as u64;
        if file_len.is_some_and(|len| len > max_bytes) {
            return Self::read_only("历史记录超过当前版本容量");
        }
        let expected = file_len
            .and_then(|len| len.checked_sub(8))
            .map_or(0, |body| {
                ((body as usize) / record_bytes).min(MAX_HISTORY_ENTRIES)
            });
        let mut store = Self {
            entries: VecDeque::with_capacity(expected),
            load_issue: None,
        };
        let mut chunk = [0u8; RECORD_BYTES_V3];
        let mut consumed = 8u64;
        'records: loop {
            match reader.read(&mut chunk[..1]) {
                Ok(0) if file_len.is_none_or(|len| len == consumed) => break,
                Ok(1) => (),
                _ => {
                    store.load_issue = Some("历史文件未能完整读取");
                    break;
                }
            }
            if reader.read_exact(&mut chunk[1..record_bytes]).is_err() {
                store.load_issue = Some("历史记录被截断，仅显示完整部分");
                break;
            }
            consumed += record_bytes as u64;
            let timestamp_secs = u64::from_le_bytes(chunk[0..8].try_into().unwrap_or([0; 8]));
            let cpu_x10 = u16::from_le_bytes([chunk[8], chunk[9]]);
            let mem_x10 = u16::from_le_bytes([chunk[10], chunk[11]]);
            let disk_kbps = u32::from_le_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]);
            let net_kbps = u32::from_le_bytes([chunk[16], chunk[17], chunk[18], chunk[19]]);
            let net_kbps = if ver == VERSION_V3 {
                match chunk[RECORD_BYTES_V2] {
                    0 if net_kbps == 0 => None,
                    1 => Some(net_kbps),
                    _ => {
                        store.load_issue = Some("历史记录网络采样标记无效");
                        break;
                    }
                }
            } else {
                Some(net_kbps)
            };
            let mut top_processes = [
                TopProcessStat::default(),
                TopProcessStat::default(),
                TopProcessStat::default(),
                TopProcessStat::default(),
                TopProcessStat::default(),
            ];
            let mut off = 20;
            for tp in top_processes.iter_mut().take(top_count) {
                let nlen = chunk[off] as usize;
                if nlen > 23 {
                    store.load_issue = Some("历史记录名称长度无效");
                    break 'records;
                }
                let Ok(name) = std::str::from_utf8(&chunk[off + 1..off + 1 + nlen]) else {
                    store.load_issue = Some("历史记录名称编码无效");
                    break 'records;
                };
                let name = name.to_owned();
                let p_cpu = u16::from_le_bytes([chunk[off + 24], chunk[off + 25]]) as f32 / 10.0;
                let mem_mb = u32::from_le_bytes([
                    chunk[off + 26],
                    chunk[off + 27],
                    chunk[off + 28],
                    chunk[off + 29],
                ]);
                *tp = TopProcessStat {
                    name,
                    cpu_percent: p_cpu,
                    memory_mb: mem_mb,
                };
                off += 30;
            }
            store.push(HistoryPoint {
                timestamp_secs,
                cpu_percent: cpu_x10 as f32 / 10.0,
                memory_percent: mem_x10 as f32 / 10.0,
                disk_kbps,
                net_kbps,
                top_processes,
            });
        }
        if store.entries.capacity() > store.entries.len().saturating_add(256) {
            store.entries.shrink_to_fit();
        }
        store
    }

    pub fn load() -> Self {
        let Some(path) = history_file_path() else {
            return Self::read_only("无法确定历史文件位置");
        };
        Self::load_from_path(&path)
    }

    pub fn load_from_path(path: &Path) -> Self {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::new(),
            Err(_) => return Self::read_only("历史文件无法打开"),
        };
        let Ok(meta) = file.metadata() else {
            return Self::read_only("无法读取历史文件信息");
        };
        let file_len = meta.len();
        if file_len > MAX_HISTORY_FILE_BYTES || !meta.is_file() {
            return Self::read_only("历史文件类型或大小异常");
        }
        let mut store = Self::decode_reader(BufReader::new(file.take(file_len)), Some(file_len));
        store.prune_before(now_unix_secs());
        store
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(issue) = self.load_issue {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, issue));
        }
        crate::atomic_write_file(path, &self.encode())
    }

    /// Never replace an original, even when recovery is requested.
    pub fn save_recovered_copy(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let mut out = std::fs::File::create_new(path)?;
        out.write_all(&self.encode())?;
        out.sync_all()
    }

    pub fn save_async(&self) {
        if self.load_issue.is_some() {
            return;
        }
        let Some(path) = history_file_path() else {
            return;
        };
        let bytes = self.encode();
        std::thread::spawn(Box::new(move || {
            let _ = crate::atomic_write_file(&path, &bytes);
        }) as Box<dyn FnOnce() + Send>);
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path =
            history_file_path().ok_or_else(|| std::io::Error::other("无法确定历史文件位置"))?;
        self.save_to_path(&path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_point(ts: u64, cpu: f32, mem: f32) -> HistoryPoint {
        HistoryPoint {
            timestamp_secs: ts,
            cpu_percent: cpu,
            memory_percent: mem,
            disk_kbps: 1024,
            net_kbps: Some(512),
            top_processes: [
                TopProcessStat {
                    name: "chrome.exe".to_owned(),
                    cpu_percent: 12.3,
                    memory_mb: 840,
                },
                TopProcessStat {
                    name: "进程测试.exe".to_owned(),
                    cpu_percent: 4.5,
                    memory_mb: 210,
                },
                TopProcessStat::default(),
                TopProcessStat::default(),
                TopProcessStat::default(),
            ],
        }
    }

    #[test]
    fn rollback_and_old_unsorted_files_keep_history_ordered() {
        let mut store = HistoryStore::new();
        for ts in [300, 100, 200, 200, 60] {
            store.push(sample_point(ts, 20.0, 30.0));
        }
        let times: Vec<_> = store.entries().iter().map(|p| p.timestamp_secs).collect();
        assert_eq!(times, [60, 100, 200, 200, 300]);
        let mut old = store.encode();
        old[8..]
            .as_chunks_mut::<RECORD_BYTES_V2>()
            .0
            .iter_mut()
            .zip([300_u64, 100, 200, 200, 60])
            .for_each(|(record, ts)| record[..8].copy_from_slice(&ts.to_le_bytes()));
        assert_eq!(HistoryStore::decode(&old).entries(), store.entries());
        store.push(sample_point(HISTORY_RETENTION_SECS + 500, 20.0, 30.0));
        store.push(sample_point(100, 20.0, 30.0));
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn timestamp_conversion_observes_daylight_saving_rules() {
        let mut zone = DYNAMIC_TIME_ZONE_INFORMATION {
            Bias: 300,
            StandardBias: 0,
            DaylightBias: -60,
            StandardDate: SYSTEMTIME {
                wMonth: 11,
                wDay: 1,
                wDayOfWeek: 0,
                wHour: 2,
                ..Default::default()
            },
            DaylightDate: SYSTEMTIME {
                wMonth: 3,
                wDay: 2,
                wDayOfWeek: 0,
                wHour: 2,
                ..Default::default()
            },
            ..Default::default()
        };
        for (target, unit) in zone
            .TimeZoneKeyName
            .iter_mut()
            .zip("Eastern Standard Time".encode_utf16())
        {
            *target = unit;
        }
        for (month, expected_offset) in [(1, -5 * 3600), (7, -4 * 3600)] {
            let utc = SYSTEMTIME {
                wYear: 2026,
                wMonth: month,
                wDay: 15,
                wHour: 12,
                ..Default::default()
            };
            let mut ft = FILETIME::default();
            // SAFETY: utc is a valid date and ft is a writable FILETIME.
            unsafe { SystemTimeToFileTime(&utc, &mut ft) }.unwrap();
            let timestamp = ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime))
                / 10_000_000
                - 11_644_473_600;
            assert_eq!(
                local_unix_secs_in_zone(timestamp, Some(&zone)) - timestamp as i64,
                expected_offset
            );
        }
    }

    #[test]
    fn thirty_days_survive_capacity_and_binary_round_trip() {
        let mut store = HistoryStore::new();
        let base = 1_700_000_000;
        for minute in 0..MAX_HISTORY_ENTRIES {
            store.push(sample_point(
                base + minute as u64 * HISTORY_SAMPLE_SECS,
                84.96,
                87.96,
            ));
        }
        assert_eq!(store.len(), 30 * 24 * 60);
        assert_eq!(store.entries().front().unwrap().timestamp_secs, base);
        let decoded = HistoryStore::decode(&store.encode());
        assert_eq!(decoded.entries(), store.entries());
        assert_eq!(decoded.entries()[0].cpu_percent, 85.0);
        assert_eq!(decoded.entries()[0].memory_percent, 88.0);
    }

    #[test]
    fn isolated_history_guard_preserves_unreadable_and_partial_sources() -> std::io::Result<()> {
        let path = std::env::temp_dir().join(format!("velt-hist-guard-{}.bin", std::process::id()));
        let copy = path.with_extension("recovered");
        let mut source = HistoryStore::new();
        let now = now_unix_secs();
        source.push(sample_point(now, 10., 20.));
        source.push(sample_point(now + 60, 30., 40.));
        let original = source.encode();
        let mut unsupported = original.clone();
        unsupported[4..8].copy_from_slice(&99u32.to_le_bytes());
        for (bytes, expected) in [
            (unsupported, 0),
            (original[..original.len() - 1].to_vec(), 1),
            (vec![], 0),
        ] {
            std::fs::write(&path, &bytes)?;
            let mut store = HistoryStore::load_from_path(&path);
            assert!(store.load_issue().is_some());
            assert_eq!(store.len(), expected);
            store.push(sample_point(now + 90, 10., 20.));
            assert!(store.save_to_path(&path).is_err());
            assert!(store.save_recovered_copy(&path).is_err());
            assert_eq!(std::fs::read(&path)?, bytes);
            store.save_recovered_copy(&copy)?;
            assert!(HistoryStore::load_from_path(&copy).load_issue().is_none());
            std::fs::remove_file(&copy)?;
        }
        std::fs::remove_file(&path)?;
        assert!(HistoryStore::load_from_path(&path).load_issue().is_none());
        Ok(())
    }

    #[test]
    fn isolated_history_window_bounds_and_five_process_limit() {
        let mut history = HistoryStore::new();
        let now = 100 * ONE_DAY_SECS;
        for age in [31, 30, 8, 7, 1] {
            let mut point = sample_point(now - age * ONE_DAY_SECS, 1., 2.);
            for (i, top) in point.top_processes.iter_mut().enumerate() {
                top.name = format!("app-{i}.exe");
            }
            history.push(point);
        }
        let mut history = HistoryStore::decode(&history.encode());
        history.prune_before(now);
        assert_eq!(history.len(), 4);
        assert_eq!(
            history.entries()[0]
                .top_processes
                .iter()
                .filter(|p| !p.name.is_empty())
                .count(),
            5
        );
        assert_eq!(history.query_window(now, SEVEN_DAYS_SECS).len(), 2);
        assert_eq!(
            history
                .query_window(now - 2 * ONE_DAY_SECS, HISTORY_RETENTION_SECS)
                .len(),
            3
        );
        history.prune_before(now + 31 * ONE_DAY_SECS);
        assert!(history.is_empty());
    }

    #[test]
    fn oversized_history_file_is_rejected() -> std::io::Result<()> {
        let path =
            std::env::temp_dir().join(format!("velt-history-limit-{}.bin", std::process::id()));
        let file = std::fs::File::create(&path)?;
        file.set_len(MAX_HISTORY_FILE_BYTES + 1)?;
        drop(file);
        assert!(HistoryStore::load_from_path(&path).is_empty());
        std::fs::remove_file(path)
    }

    #[test]
    fn local_offset_and_labels_use_the_same_clock() {
        for timestamp in [1_700_000_000, 1_720_000_000] {
            let offset = local_utc_offset_secs(timestamp);
            let local = timestamp as i64 + offset;
            let time = format!(
                "{:02}:{:02}",
                local.rem_euclid(86400) / 3600,
                local.rem_euclid(3600) / 60
            );
            assert!(format_unix_local(timestamp).ends_with(&time));
        }
    }

    #[test]
    fn isolated_network_history_file_preserves_missing_and_legacy_limit() -> std::io::Result<()> {
        let path = std::env::temp_dir().join(format!("velt-net-{}.bin", std::process::id()));
        let mut source = HistoryStore::new();
        let mut point = sample_point(now_unix_secs(), 13.4, 45.6);
        point.net_kbps = None;
        source.push(point);
        source.save_to_path(&path)?;
        let loaded = HistoryStore::load_from_path(&path);
        assert_eq!(loaded.entries(), source.entries());
        assert_eq!(loaded.load_issue(), None);
        std::fs::remove_file(&path)?;
        let mut header = *b"PLSH0000";
        header[4..].copy_from_slice(&VERSION_V2.to_le_bytes());
        let too_big = 8 + (MAX_HISTORY_ENTRIES as u64 + 1) * RECORD_BYTES_V2 as u64;
        let old = HistoryStore::decode_reader(header.as_slice(), Some(too_big));
        assert_eq!(old.load_issue(), Some("历史记录超过当前版本容量"));
        Ok(())
    }

    #[test]
    fn isolated_network_history_separates_gaps_from_zero_and_full_range() {
        let mut source = HistoryStore::new();
        for (i, value) in [Some(0), Some(u32::MAX), None, Some(1024)]
            .into_iter()
            .enumerate()
        {
            let mut point = sample_point(100 + i as u64, 34.5, 67.8);
            point.net_kbps = value;
            source.push(point);
            if i == 1 {
                let v2 = source.encode();
                assert_eq!(v2[4..8], VERSION_V2.to_le_bytes());
                assert_eq!(HistoryStore::decode(&v2).entries(), source.entries());
            }
        }
        let mut bytes = source.encode();
        assert_eq!(bytes[4..8], VERSION_V3.to_le_bytes());
        let decoded = HistoryStore::decode(&bytes);
        assert_eq!(decoded.load_issue(), None);
        assert_eq!(decoded.entries(), source.entries());
        assert_eq!(decoded.encode(), bytes);
        let short = HistoryStore::decode(&bytes[..bytes.len() - 1]);
        assert_eq!(short.len(), 3);
        assert!(short.load_issue().is_some());
        bytes[8 + 2 * RECORD_BYTES_V3 + RECORD_BYTES_V2] = 2;
        let invalid = HistoryStore::decode(&bytes);
        assert_eq!(invalid.len(), 2);
        assert!(invalid.load_issue().is_some());
    }

    #[test]
    fn isolated_network_history_requires_ready_samples() {
        use crate::{SampleStatus, SystemSummary};
        let mut summary = SystemSummary::default();
        assert_eq!(summary.history_network_kbps(), None);
        summary.network_status = SampleStatus::Ready;
        assert_eq!(summary.history_network_kbps(), Some(0));
        summary.net_rx_bytes_per_sec = 1536;
        summary.net_tx_bytes_per_sec = 512;
        assert_eq!(summary.history_network_kbps(), Some(2));
        summary.net_tx_bytes_per_sec = u64::MAX;
        assert_eq!(summary.history_network_kbps(), Some(u32::MAX));
        summary.telemetry_pending = true;
        assert_eq!(summary.network_rates(), None);
        summary.telemetry_pending = false;
        summary.network_status = SampleStatus::Unavailable;
        assert_eq!(summary.history_network_kbps(), None);
    }

    #[test]
    fn binary_history_round_trips_accurately() {
        let mut store = HistoryStore::new();
        store.push(sample_point(1_700_000_000, 23.4, 61.8));
        store.push(sample_point(1_700_000_060, 45.0, 62.1));

        let encoded = store.encode();
        assert_eq!(encoded.len(), 8 + 2 * RECORD_BYTES_V2);
        let decoded = HistoryStore::decode(&encoded);
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded.entries()[0].timestamp_secs, 1_700_000_000);
        assert!((decoded.entries()[0].cpu_percent - 23.4).abs() < 0.05);
        assert_eq!(decoded.entries()[0].top_processes[1].name, "进程测试.exe");
    }

    #[test]
    fn decodes_legacy_v1_history_records() {
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.extend_from_slice(&VERSION_V1.to_le_bytes());
        raw.extend_from_slice(&1_700_000_000_u64.to_le_bytes());
        raw.extend_from_slice(&250_u16.to_le_bytes());
        raw.extend_from_slice(&600_u16.to_le_bytes());
        raw.extend_from_slice(&50_u32.to_le_bytes());
        raw.extend_from_slice(&80_u32.to_le_bytes());
        raw.extend_from_slice(&[0u8; 90]);
        let decoded = HistoryStore::decode(&raw);
        assert_eq!(decoded.len(), 1);
        assert!((decoded.entries()[0].cpu_percent - 25.0).abs() < 0.05);
    }

    #[test]
    fn summarize_history_computes_peaks_averages_and_span() {
        let p1 = sample_point(1000, 10.0, 40.0);
        let p2 = sample_point(1120, 30.0, 60.0);
        let s = summarize_history(&[&p1, &p2]);
        assert_eq!(s.count, 2);
        assert_eq!(s.span_secs, 120);
        assert!((s.peak_cpu - 30.0).abs() < 0.01);
        assert!((s.avg_cpu - 20.0).abs() < 0.01);
        assert!((s.peak_mem - 60.0).abs() < 0.01);
        assert!((s.avg_mem - 50.0).abs() < 0.01);
    }

    #[test]
    fn ring_caps_entries_and_prunes_older_than_thirty_days() {
        let mut store = HistoryStore::new();
        store.push(sample_point(100, 10.0, 20.0));
        store.push(sample_point(100 + HISTORY_RETENTION_SECS + 10, 30.0, 40.0));
        assert_eq!(store.len(), 1);
        assert_eq!(
            store.entries()[0].timestamp_secs,
            100 + HISTORY_RETENTION_SECS + 10
        );

        let base = 2_000_000_000_u64;
        let mut big = HistoryStore::new();
        for i in 0..(MAX_HISTORY_ENTRIES as u64 + 25) {
            big.push(sample_point(base + i * 10, 15.0, 50.0));
        }
        assert_eq!(big.len(), MAX_HISTORY_ENTRIES);
        assert_eq!(big.entries()[0].timestamp_secs, base + 25 * 10);
    }

    #[test]
    fn query_window_filters_24h_and_7d() {
        let now = 1_700_000_000;
        let mut store = HistoryStore::new();
        store.push(sample_point(now - 3 * ONE_DAY_SECS, 10.0, 40.0));
        store.push(sample_point(now - 3600, 20.0, 50.0));
        store.push(sample_point(now, 30.0, 60.0));
        assert_eq!(store.query_window(now, ONE_DAY_SECS).len(), 2);
        assert_eq!(store.query_window(now, SEVEN_DAYS_SECS).len(), 3);
    }

    #[test]
    fn streaming_decode_uses_exact_capacity_and_evicts_before_insert() {
        let base = 2_000_000_000_u64;
        let mut full = HistoryStore {
            entries: VecDeque::with_capacity(MAX_HISTORY_ENTRIES),
            load_issue: None,
        };
        for i in 0..MAX_HISTORY_ENTRIES as u64 {
            full.push(sample_point(base + i * 10, 20.0, 40.0));
        }
        let cap_at_full = full.entries().capacity();
        // Pushing beyond MAX_HISTORY_ENTRIES must evict first without doubling capacity.
        for i in 0..16u64 {
            full.push(sample_point(
                base + (MAX_HISTORY_ENTRIES as u64 + i) * 10,
                25.0,
                45.0,
            ));
        }
        assert_eq!(full.len(), MAX_HISTORY_ENTRIES);
        assert_eq!(full.entries().capacity(), cap_at_full);

        let encoded = full.encode();
        let decoded = HistoryStore::decode_reader(encoded.as_slice(), Some(encoded.len() as u64));
        assert_eq!(decoded.len(), MAX_HISTORY_ENTRIES);
        assert!(decoded.entries().capacity() <= MAX_HISTORY_ENTRIES + 64);
    }
}
