//! Persistent watchdog rules and per-instance application tracking.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{
    CoreError, PriorityClass, ProcessKey, ProcessSample, set_efficiency_mode_for_instance,
    set_process_priority_for_instance,
};

static LAST_RULE_ID: AtomicU64 = AtomicU64::new(0);

/// Allocates above the persisted high-water mark, including deleted rules.
pub fn allocate_rule_id(rules: &[WatchdogRule]) -> Option<u64> {
    LAST_RULE_ID.fetch_max(
        rules.iter().map(|r| r.id).max().unwrap_or(0),
        Ordering::Relaxed,
    );
    loop {
        let current = LAST_RULE_ID.load(Ordering::Relaxed);
        let next = current.checked_add(1)?;
        if LAST_RULE_ID
            .compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return Some(next);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleAction {
    Priority(PriorityClass),
    EcoQoS(bool),
    MemoryAlertMb(u64),
}

impl RuleAction {
    pub fn label(self) -> String {
        let mut out = String::new();
        self.write_label(&mut out);
        out
    }

    pub fn write_label(self, out: &mut String) {
        out.clear();
        match self {
            Self::Priority(PriorityClass::Idle) => out.push_str("优先级: 低"),
            Self::Priority(PriorityClass::BelowNormal) => out.push_str("优先级: 低于正常"),
            Self::Priority(PriorityClass::Normal) => out.push_str("优先级: 正常"),
            Self::Priority(PriorityClass::AboveNormal) => out.push_str("优先级: 高于正常"),
            Self::Priority(PriorityClass::High) => out.push_str("优先级: 高"),
            Self::Priority(PriorityClass::Realtime) => out.push_str("优先级: 实时"),
            Self::EcoQoS(true) => out.push_str("开启 EcoQoS"),
            Self::EcoQoS(false) => out.push_str("关闭 EcoQoS"),
            Self::MemoryAlertMb(mb) => {
                let _ = write!(out, "内存告警 ≥ {mb} MB");
            }
        }
    }

    fn serialize(self) -> String {
        match self {
            Self::Priority(PriorityClass::Idle) => "prio:idle".to_owned(),
            Self::Priority(PriorityClass::BelowNormal) => "prio:below".to_owned(),
            Self::Priority(PriorityClass::Normal) => "prio:normal".to_owned(),
            Self::Priority(PriorityClass::AboveNormal) => "prio:above".to_owned(),
            Self::Priority(PriorityClass::High) => "prio:high".to_owned(),
            Self::Priority(PriorityClass::Realtime) => "prio:realtime".to_owned(),
            Self::EcoQoS(v) => format!("eco:{v}"),
            Self::MemoryAlertMb(mb) => format!("mem_mb:{mb}"),
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "prio:idle" => Some(Self::Priority(PriorityClass::Idle)),
            "prio:below" => Some(Self::Priority(PriorityClass::BelowNormal)),
            "prio:normal" => Some(Self::Priority(PriorityClass::Normal)),
            "prio:above" => Some(Self::Priority(PriorityClass::AboveNormal)),
            "prio:high" => Some(Self::Priority(PriorityClass::High)),
            "prio:realtime" => Some(Self::Priority(PriorityClass::Realtime)),
            "eco:true" => Some(Self::EcoQoS(true)),
            "eco:false" => Some(Self::EcoQoS(false)),
            other => other
                .strip_prefix("mem_mb:")
                .and_then(|v| v.parse::<u64>().ok())
                .map(Self::MemoryAlertMb),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchdogRule {
    pub id: u64,
    pub process_pattern: String,
    pub action: RuleAction,
    pub enabled: bool,
}

/// A memory rule transition, without presentation text or a reusable PID alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleAlert {
    pub key: ProcessKey,
    pub rule_id: u64,
    pub threshold_bytes: u64,
    pub current_bytes: u64,
    pub active: bool,
}

/// ASCII matching stays allocation-free; localized names and patterns must
/// use exactly the same folding as grouping and search.
pub fn process_name_matches(name: &str, normalized_pattern: &str) -> bool {
    if normalized_pattern.is_empty() {
        return false;
    }
    if name.is_ascii() && normalized_pattern.is_ascii() {
        return name
            .as_bytes()
            .windows(normalized_pattern.len())
            .any(|w| w.eq_ignore_ascii_case(normalized_pattern.as_bytes()));
    }
    crate::to_lowercase_unicode(name).contains(&crate::to_lowercase_unicode(normalized_pattern))
}

pub fn rules_file_path() -> Option<PathBuf> {
    crate::settings::app_data_dir().map(|dir| dir.join("rules.json"))
}

pub(crate) fn serialize_rules(rules: &[WatchdogRule]) -> String {
    LAST_RULE_ID.fetch_max(
        rules.iter().map(|r| r.id).max().unwrap_or(0),
        Ordering::Relaxed,
    );
    let last_id = LAST_RULE_ID.load(Ordering::Relaxed);
    let mut out = format!("{{\"last_id\":{last_id},\n\"rules\":[\n");
    for (idx, r) in rules.iter().enumerate() {
        let pat = r.process_pattern.replace('\\', "\\\\").replace('"', "\\\"");
        let act = r.action.serialize();
        let comma = if idx + 1 < rules.len() { "," } else { "" };
        out.push_str(&format!(
            "  {{\"id\":{},\"pattern\":\"{}\",\"action\":\"{}\",\"enabled\":{}}}{}\n",
            r.id, pat, act, r.enabled, comma
        ));
    }
    out.push_str("]\n}");
    out
}

fn extract_json_str(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let mut out = String::new();
    let mut escape = false;
    for ch in rest.chars() {
        if escape {
            out.push(ch);
            escape = false;
        } else if ch == '\\' {
            escape = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn extract_json_token<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\":");
    let start = line.find(&needle)? + needle.len();
    let rest = line[start..].trim_start();
    let end = rest.find([',', '}']).unwrap_or(rest.len());
    Some(rest[..end].trim())
}

pub(crate) fn parse_rules(content: &str) -> Vec<WatchdogRule> {
    let mut rules = Vec::new();
    let mut ids = HashSet::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(id) = extract_json_token(trimmed, "last_id").and_then(|s| s.parse::<u64>().ok())
        {
            LAST_RULE_ID.fetch_max(id, Ordering::Relaxed);
        }
        if !trimmed.starts_with('{') {
            continue;
        }
        let Some(id) = extract_json_token(trimmed, "id").and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        LAST_RULE_ID.fetch_max(id, Ordering::Relaxed);
        let Some(pattern) = extract_json_str(trimmed, "pattern") else {
            continue;
        };
        let Some(action) = extract_json_str(trimmed, "action").and_then(|a| RuleAction::parse(&a))
        else {
            continue;
        };
        if !ids.insert(id) {
            continue;
        }
        let enabled = extract_json_token(trimmed, "enabled").is_none_or(|s| s == "true");
        rules.push(WatchdogRule {
            id,
            process_pattern: pattern,
            action,
            enabled,
        });
    }
    rules
}

pub fn load_rules() -> Vec<WatchdogRule> {
    let Some(path) = rules_file_path() else {
        return Vec::new();
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_rules(&content)
}

pub fn save_rules(rules: &[WatchdogRule]) -> Result<(), CoreError> {
    let Some(path) = rules_file_path() else {
        return Ok(());
    };
    save_rules_to(&path, rules).map_err(|e| CoreError::Win32(e.raw_os_error().unwrap_or(5) as u32))
}

fn save_rules_to(path: &Path, rules: &[WatchdogRule]) -> std::io::Result<()> {
    crate::atomic_write_file(path, serialize_rules(rules).as_bytes())
}

#[derive(Default)]
pub struct RuleEvaluator {
    applied: HashSet<(ProcessKey, u64)>,
    rules: HashMap<u64, WatchdogRule>,
    patterns: HashMap<u64, String>,
    live: HashSet<ProcessKey>,
}

impl RuleEvaluator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Discards application records for removed, disabled, or edited rules.
    pub fn update_rules(&mut self, rules: &[WatchdogRule]) {
        if self.rules.len() == rules.len() && rules.iter().all(|r| self.rules.get(&r.id) == Some(r))
        {
            return;
        }
        self.applied.retain(|(_, id)| {
            rules
                .iter()
                .any(|r| r.id == *id && r.enabled && self.rules.get(id) == Some(r))
        });
        self.rules.clear();
        self.patterns.clear();
        for rule in rules {
            self.rules.insert(rule.id, rule.clone());
            self.patterns.insert(
                rule.id,
                crate::to_lowercase_unicode(rule.process_pattern.trim()),
            );
        }
    }

    pub fn evaluate(
        &mut self,
        rules: &[WatchdogRule],
        processes: &[ProcessSample],
    ) -> Vec<RuleAlert> {
        let mut alerts = Vec::new();
        self.evaluate_into(rules, processes, &mut alerts);
        alerts
    }

    /// Reuses both the live-instance index and the caller's event storage.
    pub fn evaluate_into(
        &mut self,
        rules: &[WatchdogRule],
        processes: &[ProcessSample],
        alerts: &mut Vec<RuleAlert>,
    ) {
        self.update_rules(rules);
        alerts.clear();
        self.live.clear();
        self.live.extend(processes.iter().map(ProcessKey::from));
        self.applied.retain(|(key, _)| self.live.contains(key));
        for p in processes {
            if p.pid <= 4 {
                continue;
            }
            for rule in rules {
                if !rule.enabled
                    || !self
                        .patterns
                        .get(&rule.id)
                        .is_some_and(|pat| process_name_matches(&p.name, pat))
                {
                    continue;
                }
                let key = (ProcessKey::from(p), rule.id);
                if let RuleAction::MemoryAlertMb(mb) = rule.action {
                    let threshold = mb.saturating_mul(1024 * 1024);
                    let active = self.applied.contains(&key);
                    let high = threshold > 0 && p.commit_bytes >= threshold;
                    let recovered = p.commit_bytes <= (u128::from(threshold) * 4 / 5) as u64;
                    if (!active && high) || (active && recovered) {
                        if high {
                            self.applied.insert(key);
                        } else {
                            self.applied.remove(&key);
                        }
                        alerts.push(RuleAlert {
                            key: key.0,
                            rule_id: rule.id,
                            threshold_bytes: threshold,
                            current_bytes: p.commit_bytes,
                            active: high,
                        });
                    }
                    continue;
                }
                if self.applied.contains(&key) {
                    continue;
                }
                let result = match rule.action {
                    RuleAction::Priority(class) => {
                        set_process_priority_for_instance(p.pid, Some(p.create_time), class)
                    }
                    RuleAction::EcoQoS(enabled) => {
                        set_efficiency_mode_for_instance(p.pid, Some(p.create_time), enabled)
                    }
                    RuleAction::MemoryAlertMb(_) => continue,
                };
                if result.is_ok() {
                    self.applied.insert(key);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceOp {
    Start,
    Stop,
    Restart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteCommand {
    Empty,
    KillPort(u16),
    FindLock(String),
    ServiceControl { op: ServiceOp, name: String },
    EcoMode(String),
    TrimMemory(String),
    CleanMemory { deep: bool },
    FlushDns,
    Elevate,
    RunTask,
    FuzzyJump(String),
}

pub fn parse_palette_command(input: &str) -> PaletteCommand {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return PaletteCommand::Empty;
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or("").to_ascii_lowercase();
    let rest = parts.next().unwrap_or("").trim();

    match head.as_str() {
        "kill" => {
            if let Some(port) = rest.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()) {
                return PaletteCommand::KillPort(port);
            }
            PaletteCommand::FuzzyJump(trimmed.to_owned())
        }
        "lock" if !rest.is_empty() => PaletteCommand::FindLock(rest.trim_matches('"').to_owned()),
        "svc" => {
            let mut sub = rest.splitn(2, char::is_whitespace);
            let op_str = sub.next().unwrap_or("").to_ascii_lowercase();
            let name = sub.next().unwrap_or("").trim();
            if !name.is_empty() {
                match op_str.as_str() {
                    "start" => {
                        return PaletteCommand::ServiceControl {
                            op: ServiceOp::Start,
                            name: name.to_owned(),
                        };
                    }
                    "stop" => {
                        return PaletteCommand::ServiceControl {
                            op: ServiceOp::Stop,
                            name: name.to_owned(),
                        };
                    }
                    "restart" => {
                        return PaletteCommand::ServiceControl {
                            op: ServiceOp::Restart,
                            name: name.to_owned(),
                        };
                    }
                    _ => {}
                }
            }
            PaletteCommand::FuzzyJump(trimmed.to_owned())
        }
        "eco" if !rest.is_empty() => PaletteCommand::EcoMode(rest.to_owned()),
        "trim" if !rest.is_empty() => PaletteCommand::TrimMemory(rest.to_owned()),
        "clean" => match rest.to_ascii_lowercase().as_str() {
            "mem" => PaletteCommand::CleanMemory { deep: false },
            "mem deep" => PaletteCommand::CleanMemory { deep: true },
            _ => PaletteCommand::FuzzyJump(trimmed.to_owned()),
        },
        "flush" if rest.eq_ignore_ascii_case("dns") => PaletteCommand::FlushDns,
        "theme" => PaletteCommand::FuzzyJump(trimmed.to_owned()),
        "elevate" => PaletteCommand::Elevate,
        "run" => PaletteCommand::RunTask,
        _ => PaletteCommand::FuzzyJump(trimmed.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_rule_ids_keep_only_the_first_valid_rule() {
        let rules = [
            WatchdogRule {
                id: 77,
                process_pattern: "one.exe".into(),
                action: RuleAction::MemoryAlertMb(100),
                enabled: true,
            },
            WatchdogRule {
                id: 77,
                process_pattern: "two.exe".into(),
                action: RuleAction::MemoryAlertMb(200),
                enabled: false,
            },
        ];
        let decoded = parse_rules(&serialize_rules(&rules));
        assert_eq!(decoded, rules[..1]);
    }
    use crate::ProcessGroup;

    #[test]
    fn rules_replace_atomically_and_remove_failed_temporary_files() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("velt-rules-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("rules.json");
        std::fs::write(&path, b"old rules")?;
        let rules = vec![WatchdogRule {
            id: 1,
            process_pattern: "test.exe".into(),
            action: RuleAction::EcoQoS(true),
            enabled: true,
        }];
        save_rules_to(&path, &rules)?;
        assert_eq!(parse_rules(&std::fs::read_to_string(&path)?), rules);
        save_rules_to(&path, &[])?;
        assert!(parse_rules(&std::fs::read_to_string(&path)?).is_empty());
        let blocked = dir.join("directory.json");
        std::fs::create_dir_all(&blocked)?;
        assert!(save_rules_to(&blocked, &rules).is_err());
        assert!(blocked.is_dir());
        assert_eq!(std::fs::read_dir(&dir)?.count(), 2);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn rule_ids_are_not_reused_after_deletion_or_reload() {
        let first = allocate_rule_id(&[]).unwrap();
        let second = allocate_rule_id(&[]).unwrap();
        assert!(second > first);
        let saved = serialize_rules(&[]);
        assert!(parse_rules(&saved).is_empty());
        assert!(allocate_rule_id(&[]).unwrap() > second);
        let legacy =
            "[\n{\"id\":1000,\"pattern\":\"a.exe\",\"action\":\"mem_mb:1\",\"enabled\":true}\n]";
        let loaded = parse_rules(legacy);
        assert_eq!(loaded.len(), 1);
        assert!(allocate_rule_id(&loaded).unwrap() > 1000);
    }

    #[test]
    fn rules_round_trip_serialization_and_parsing() {
        let rules = vec![
            WatchdogRule {
                id: 1,
                process_pattern: "chrome.exe".to_owned(),
                action: RuleAction::EcoQoS(true),
                enabled: true,
            },
            WatchdogRule {
                id: 2,
                process_pattern: "node.exe".to_owned(),
                action: RuleAction::MemoryAlertMb(1024),
                enabled: false,
            },
            WatchdogRule {
                id: 3,
                process_pattern: "rust-analyzer.exe".to_owned(),
                action: RuleAction::Priority(PriorityClass::BelowNormal),
                enabled: true,
            },
        ];
        let json = serialize_rules(&rules);
        let parsed = parse_rules(&json);
        assert_eq!(parsed, rules);
    }

    #[test]
    fn rule_evaluator_fires_memory_alert_once_per_process_instance() {
        let mut eval = RuleEvaluator::new();
        let rules = vec![WatchdogRule {
            id: 7,
            process_pattern: "heavy.exe".to_owned(),
            action: RuleAction::MemoryAlertMb(500),
            enabled: true,
        }];
        let sample = ProcessSample {
            pid: 9999,
            ppid: 4,
            name: "heavy.exe".to_owned(),
            group: ProcessGroup::App,
            cpu_percent: 1.0,
            private_working_set: 600 * 1024 * 1024,
            working_set_size: 0,
            disk_bytes_per_sec: 0,
            net_bps: 0,
            threads: 1,
            handles: 1,
            priority_base: 8,
            is_suspended: false,
            session_id: 1,
            commit_bytes: 600 * 1024 * 1024,
            kernel_percent: 0.0,
            user_percent: 0.0,
            read_total_bytes: 0,
            write_total_bytes: 0,
            create_time: 12345,
            exe_path: Default::default(),
            file_description: Default::default(),
            window_title: String::new(),
            subprocess_role: String::new(),
            semantic_tag: String::new(),
            user: Default::default(),
            arch: String::new(),
            integrity: String::new(),
            is_efficiency_mode: false,
            is_hung: false,
            has_visible_window: false,
            category: crate::ProcessCategory::Background,
            gpu_percent: 0.0,
            context_switches: 0,
            hard_faults: 0,
            paged_pool_bytes: 0,
            non_paged_pool_bytes: 0,
            gpu_dedicated_bytes: 0,
            gpu_shared_bytes: 0,
            command_line: std::sync::Arc::from(""),
            file_version: std::sync::Arc::from(""),
        };
        let first = eval.evaluate(&rules, std::slice::from_ref(&sample));
        assert_eq!(first.len(), 1);
        let second = eval.evaluate(&rules, std::slice::from_ref(&sample));
        assert!(second.is_empty());
        assert_eq!(first[0].key, ProcessKey::from(&sample));
        assert!(first[0].active);
        let mut low = sample.clone();
        low.commit_bytes = 450 * 1024 * 1024;
        assert!(eval.evaluate(&rules, std::slice::from_ref(&low)).is_empty());
        low.commit_bytes = 400 * 1024 * 1024;
        let recovered = eval.evaluate(&rules, std::slice::from_ref(&low));
        assert_eq!(recovered.len(), 1);
        assert!(!recovered[0].active);
        assert_eq!(
            eval.evaluate(&rules, std::slice::from_ref(&sample)).len(),
            1
        );
        low = sample.clone();
        low.create_time += 1;
        assert_eq!(
            eval.evaluate(&rules, std::slice::from_ref(&low))[0].key,
            ProcessKey::from(&low)
        );
        let mut edited = rules.clone();
        edited[0].action = RuleAction::MemoryAlertMb(550);
        assert_eq!(
            eval.evaluate(&edited, std::slice::from_ref(&sample)).len(),
            1
        );
        edited[0].enabled = false;
        eval.update_rules(&edited);
        assert!(eval.applied.is_empty());
        edited[0].enabled = true;
        assert_eq!(
            eval.evaluate(&edited, std::slice::from_ref(&sample)).len(),
            1
        );
        eval.update_rules(&[]);
        assert!(eval.applied.is_empty());
        edited.push(WatchdogRule {
            id: 8,
            ..edited[0].clone()
        });
        assert_eq!(
            eval.evaluate(&edited, std::slice::from_ref(&sample)).len(),
            2
        );
        assert!(eval.evaluate(&edited, &[sample]).is_empty());
    }

    #[test]
    fn normalized_rule_matching_handles_case_and_unicode_without_false_substrings() {
        assert!(process_name_matches("Worker.EXE", "worker"));
        assert!(process_name_matches("程序Ä.EXE", "ä.exe"));
        assert!(!process_name_matches("worker.exe", ""));
        assert!(!process_name_matches("worker.exe", "worker.exe.bak"));
    }

    #[test]
    fn palette_command_parser_recognizes_all_verbs() {
        assert_eq!(
            parse_palette_command("kill :8080"),
            PaletteCommand::KillPort(8080)
        );
        assert_eq!(
            parse_palette_command("lock \"C:\\Temp\\a.log\""),
            PaletteCommand::FindLock("C:\\Temp\\a.log".to_owned())
        );
        assert_eq!(
            parse_palette_command("svc restart Spooler"),
            PaletteCommand::ServiceControl {
                op: ServiceOp::Restart,
                name: "Spooler".to_owned()
            }
        );
        assert_eq!(
            parse_palette_command("eco chrome.exe"),
            PaletteCommand::EcoMode("chrome.exe".to_owned())
        );
        assert_eq!(
            parse_palette_command("trim 1234"),
            PaletteCommand::TrimMemory("1234".to_owned())
        );
        assert_eq!(
            parse_palette_command("theme dark"),
            PaletteCommand::FuzzyJump("theme dark".to_owned())
        );
        assert_eq!(parse_palette_command("elevate"), PaletteCommand::Elevate);
        assert_eq!(
            parse_palette_command("clean mem"),
            PaletteCommand::CleanMemory { deep: false }
        );
        assert_eq!(
            parse_palette_command("clean mem deep"),
            PaletteCommand::CleanMemory { deep: true }
        );
        assert_eq!(parse_palette_command("flush dns"), PaletteCommand::FlushDns);
        assert_eq!(parse_palette_command("run"), PaletteCommand::RunTask);
        assert_eq!(
            parse_palette_command("restart explorer"),
            PaletteCommand::FuzzyJump("restart explorer".to_owned())
        );
    }
}
