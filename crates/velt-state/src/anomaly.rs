//! Instance-scoped anomaly hysteresis, time buckets, and bounded transition events.

use std::collections::{HashMap, HashSet, VecDeque};
use velt_core::{ProcessKey, ProcessSample, RuleAction, WatchdogRule};

const BUCKET_MS: u64 = 5_000;
const BUCKETS: usize = 13;
const MAX_GAP_MS: u64 = 10_000;
const EVENT_CAPACITY: usize = 256;
const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AnomalyKind {
    Memory,
    Handles,
    ChildProcesses,
    Cpu,
    Hung,
    RuleMemory,
}

impl AnomalyKind {
    const ALL: [Self; 6] = [
        Self::Memory,
        Self::Handles,
        Self::ChildProcesses,
        Self::Cpu,
        Self::Hung,
        Self::RuleMemory,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Memory => "内存持续增长",
            Self::Handles => "句柄持续增长",
            Self::ChildProcesses => "子进程持续增长",
            Self::Cpu => "持续高 CPU",
            Self::Hung => "持续无响应",
            Self::RuleMemory => "内存超过设定值",
        }
    }

    pub const fn severity(self) -> u8 {
        match self {
            Self::Hung => 3,
            Self::Cpu => 2,
            _ => 1,
        }
    }

    pub const fn is_memory(self) -> bool {
        matches!(self, Self::Memory | Self::RuleMemory)
    }

    pub const fn threshold_label(self) -> &'static str {
        match self {
            Self::Memory => "60 秒增长 ≥ 32 MB 且 ≥ 15%",
            Self::Handles => "60 秒增长 ≥ 200 且 ≥ 15%",
            Self::ChildProcesses => "60 秒增长 ≥ 6 且 ≥ 50%",
            Self::Cpu => "≥ 80% 持续 30 秒",
            Self::Hung => "无响应持续 10 秒",
            Self::RuleMemory => "超过设定值持续 2 秒",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum AnomalyPhase {
    #[default]
    WarmingUp,
    Normal,
    Pending,
    Active,
    Recovering,
}

impl AnomalyPhase {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active | Self::Recovering)
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::WarmingUp => "观察中",
            Self::Normal => "正常",
            Self::Pending => "确认中",
            Self::Active => "持续异常",
            Self::Recovering => "恢复观察",
        }
    }
}

/// A live anomaly. Values are commit bytes, counts, or whole-machine CPU percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anomaly {
    pub key: ProcessKey,
    pub kind: AnomalyKind,
    pub phase: AnomalyPhase,
    pub baseline_value: u64,
    pub current_value: u64,
    pub threshold: u64,
    pub recovery_threshold: u64,
    pub since_ms: u64,
    pub updated_ms: u64,
    pub muted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnomalyTransition {
    Activated,
    Recovered,
    Exited,
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnomalyEvent {
    pub anomaly: Anomaly,
    pub transition: AnomalyTransition,
    pub timestamp_ms: u64,
}

#[derive(Debug, Default, Clone, Copy)]
struct Signal {
    phase: AnomalyPhase,
    since: u64,
    active_since: u64,
    baseline: u64,
    threshold: u64,
    recovery: u64,
    current: u64,
}

impl Signal {
    fn step(
        &mut self,
        now: u64,
        value: u64,
        high: bool,
        low: bool,
        enter_ms: u64,
        recover_ms: u64,
    ) -> Option<AnomalyTransition> {
        self.current = value;
        if self.phase == AnomalyPhase::WarmingUp {
            self.phase = AnomalyPhase::Normal;
        }
        match self.phase {
            AnomalyPhase::Normal if high => {
                self.phase = AnomalyPhase::Pending;
                self.since = now;
            }
            AnomalyPhase::Pending if !high => self.phase = AnomalyPhase::Normal,
            AnomalyPhase::Pending if now.saturating_sub(self.since) >= enter_ms => {
                self.phase = AnomalyPhase::Active;
                self.active_since = self.since;
                return Some(AnomalyTransition::Activated);
            }
            AnomalyPhase::Active if low => {
                self.phase = AnomalyPhase::Recovering;
                self.since = now;
            }
            AnomalyPhase::Recovering if !low => self.phase = AnomalyPhase::Active,
            AnomalyPhase::Recovering if now.saturating_sub(self.since) >= recover_ms => {
                self.phase = AnomalyPhase::Normal;
                return Some(AnomalyTransition::Recovered);
            }
            _ => {}
        }
        None
    }

    fn anomaly(self, key: ProcessKey, kind: AnomalyKind, now: u64, muted: bool) -> Anomaly {
        Anomaly {
            key,
            kind,
            phase: self.phase,
            baseline_value: self.baseline,
            current_value: self.current,
            threshold: self.threshold,
            recovery_threshold: self.recovery,
            since_ms: self.active_since,
            updated_ms: now,
            muted,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct Bucket {
    at: u64,
    values: [u64; 3],
}

struct Tracker {
    name: String,
    seen: u64,
    epoch: u64,
    buckets: [Bucket; BUCKETS],
    len: usize,
    next: usize,
    previous: [u64; 3],
    signals: [Signal; 6],
}

impl Tracker {
    fn new(name: &str, now: u64) -> Self {
        Self {
            name: name.to_owned(),
            seen: now,
            epoch: now,
            buckets: [Bucket::default(); BUCKETS],
            len: 0,
            next: 0,
            previous: [0; 3],
            signals: [Signal::default(); 6],
        }
    }

    fn push(&mut self, now: u64, values: [u64; 3]) {
        let last = (self.next + BUCKETS - 1) % BUCKETS;
        // Quantize against a stable boundary, not against the previous
        // actual observation (which would round every 5 s bucket to 6 s).
        let bucket = |at: u64| at.saturating_sub(self.epoch) / BUCKET_MS;
        let elapsed = bucket(now).saturating_sub(bucket(self.buckets[last].at));
        if self.len != 0 && elapsed > 1 {
            self.next = 0;
            self.len = 0;
            self.epoch = now;
            for signal in &mut self.signals[..3] {
                if signal.phase == AnomalyPhase::Pending {
                    *signal = Signal::default();
                }
            }
        }
        if self.len == 0 || elapsed > 0 {
            self.buckets[self.next] = Bucket { at: now, values };
            self.next = (self.next + 1) % BUCKETS;
            self.len = (self.len + 1).min(BUCKETS);
        }
        self.seen = now;
    }

    fn growth(&self, index: usize, now: u64, value: u64) -> (bool, u64, u64) {
        let oldest = if self.len == BUCKETS { self.next } else { 0 };
        let first = self.buckets[oldest];
        let (floor, delta, percent, jitter): (u64, u64, u64, u64) = match index {
            0 => (80 * MIB, 32 * MIB, 15, MIB / 2),
            1 => (1000, 200, 15, 2),
            _ => (12, 6, 50, 0),
        };
        let baseline = first.values[index];
        let per_minute = delta.max((u128::from(baseline) * u128::from(percent) / 100) as u64);
        let span_ms = now.saturating_sub(first.at);
        let required = (u128::from(per_minute) * u128::from(span_ms))
            .div_ceil(60_000)
            .min(u128::from(u64::MAX)) as u64;
        let threshold = floor.max(baseline.saturating_add(required));
        let mut growing = self.len == BUCKETS
            && span_ms >= 60_000 - BUCKET_MS
            && value >= threshold
            && value > baseline;
        let mut increases = 0;
        let mut prev = baseline;
        for offset in 1..self.len {
            let curr = self.buckets[(oldest + offset) % BUCKETS].values[index];
            growing &= curr.saturating_add(jitter) >= prev;
            increases += usize::from(curr > prev);
            prev = curr;
        }
        growing &= increases >= 6 && value.saturating_add(jitter) >= self.previous[index];
        if index == 0 {
            growing &= value >= self.previous[index];
        }
        (growing, baseline, threshold)
    }
}

/// Storage grows only with new process instances; sampling and transitions reuse capacity.
pub struct AnomalyDetector {
    pub enabled: bool,
    pub ignored_names: Vec<String>,
    trackers: HashMap<ProcessKey, Tracker>,
    identities: HashMap<u32, (ProcessKey, u64)>,
    muted: HashSet<ProcessKey>,
    alerts: Vec<Anomaly>,
    events: VecDeque<AnomalyEvent>,
    rules: Vec<WatchdogRule>,
    memory_rules: Vec<(String, u64, u64)>,
    last_timestamp: Option<u64>,
}

impl Default for AnomalyDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl AnomalyDetector {
    pub fn new() -> Self {
        Self {
            enabled: true,
            ignored_names: Vec::new(),
            trackers: HashMap::new(),
            identities: HashMap::new(),
            muted: HashSet::new(),
            alerts: Vec::with_capacity(16),
            events: VecDeque::with_capacity(16),
            rules: Vec::new(),
            memory_rules: Vec::new(),
            last_timestamp: None,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.trackers.clear();
            self.trackers.shrink_to_fit();
            self.identities.clear();
            self.identities.shrink_to_fit();
            self.muted.clear();
            self.muted.shrink_to_fit();
            self.alerts.clear();
            self.alerts.shrink_to_fit();
            self.events.clear();
            self.events.shrink_to_fit();
            self.last_timestamp = None;
        }
    }

    pub fn set_rules(&mut self, rules: &[WatchdogRule]) {
        if self.rules == rules {
            return;
        }
        self.rules.clear();
        self.rules.extend_from_slice(rules);
        let previous = std::mem::take(&mut self.memory_rules);
        for rule in rules {
            if rule.enabled
                && let RuleAction::MemoryAlertMb(mb) = rule.action
                && mb > 0
            {
                self.memory_rules.push((
                    velt_core::to_lowercase_unicode(rule.process_pattern.trim()),
                    mb.saturating_mul(MIB),
                    rule.id,
                ));
            }
        }
        self.memory_rules
            .sort_by_key(|(_, bytes, id)| (*bytes, *id));
        for t in self.trackers.values_mut() {
            let threshold = memory_threshold(&self.memory_rules, &t.name);
            let signal = &mut t.signals[5];
            if signal.threshold == threshold {
                continue;
            }
            let surviving = threshold > 0
                && signal.phase.is_active()
                && signal.current >= threshold
                && self.memory_rules.iter().any(|r| {
                    r.1 == threshold
                        && previous.contains(r)
                        && velt_core::process_name_matches(&t.name, &r.0)
                });
            if surviving {
                // An existing, exceeded limit now heads the same aggregate.
                signal.threshold = threshold;
                signal.recovery = (u128::from(threshold) * 4 / 5) as u64;
            } else {
                *signal = Signal::default();
            }
        }
        for a in self
            .alerts
            .iter_mut()
            .filter(|a| a.kind == AnomalyKind::RuleMemory)
        {
            if let Some(t) = self.trackers.get(&a.key)
                && t.signals[5].phase.is_active()
            {
                a.threshold = t.signals[5].threshold;
                a.recovery_threshold = t.signals[5].recovery;
            }
        }
        let unchanged = |a: &Anomaly| {
            a.kind != AnomalyKind::RuleMemory
                || self
                    .trackers
                    .get(&a.key)
                    .is_some_and(|t| t.signals[5].threshold == a.threshold)
        };
        self.alerts.retain(unchanged);
        self.events.retain(|e| unchanged(&e.anomaly));
    }

    pub fn set_ignored_names(&mut self, names: Vec<String>) {
        self.ignored_names = names;
        self.trackers
            .retain(|_, t| !self.ignored_names.iter().any(|n| same_program(n, &t.name)));
        self.alerts.retain(|a| self.trackers.contains_key(&a.key));
        self.events
            .retain(|e| self.trackers.contains_key(&e.anomaly.key));
    }

    pub fn is_ignored_name(&self, name: &str) -> bool {
        self.ignored_names.iter().any(|n| same_program(n, name))
    }

    pub fn ignore_process(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || self.is_ignored_name(name) {
            return false;
        }
        self.ignored_names.push(name.to_owned());
        self.trackers.retain(|_, t| !same_program(&t.name, name));
        self.alerts.retain(|a| self.trackers.contains_key(&a.key));
        self.events
            .retain(|e| self.trackers.contains_key(&e.anomaly.key));
        true
    }

    pub fn unignore_process(&mut self, name: &str) -> bool {
        let before = self.ignored_names.len();
        self.ignored_names.retain(|n| !same_program(n, name.trim()));
        self.ignored_names.len() != before
    }

    pub fn mute_instance(&mut self, key: ProcessKey) {
        if self.trackers.contains_key(&key) {
            self.muted.insert(key);
            for alert in &mut self.alerts {
                if alert.key == key {
                    alert.muted = true;
                }
            }
            self.events.retain(|e| e.anomaly.key != key);
        }
    }

    /// Late worker results cannot revive an exited instance or an edited rule.
    pub fn observe_rule_alert(&mut self, alert: velt_core::RuleAlert, timestamp: u64) {
        if !alert.active || self.last_timestamp != Some(timestamp)
            || !self.rules.iter().any(|r| r.id == alert.rule_id && r.enabled
                && matches!(r.action, RuleAction::MemoryAlertMb(mb) if mb.saturating_mul(MIB) == alert.threshold_bytes)) {
            return;
        }
        if let Some(tracker) = self.trackers.get_mut(&alert.key) {
            let signal = &mut tracker.signals[5];
            if signal.phase == AnomalyPhase::Normal
                && signal.threshold == alert.threshold_bytes
                && signal.current == alert.current_bytes
            {
                signal.phase = AnomalyPhase::Pending;
                signal.since = timestamp;
            }
        }
    }

    /// One signal per instance, entered at the lowest configured limit.
    /// Retain the identities of *all* currently exceeded rules in stable
    /// (threshold, id) order, independent of their editor order.
    pub fn memory_rule_matches(&self, key: ProcessKey) -> impl Iterator<Item = (u64, u64)> + '_ {
        let tracker = self.trackers.get(&key);
        self.memory_rules
            .iter()
            .filter_map(move |(pattern, threshold, id)| {
                let tracker = tracker?;
                (tracker.signals[5].current >= *threshold
                    && velt_core::process_name_matches(&tracker.name, pattern))
                .then_some((*id, *threshold))
            })
    }

    pub fn alerts(&self) -> &[Anomaly] {
        &self.alerts
    }
    pub fn alerts_for(&self, key: ProcessKey) -> impl Iterator<Item = &Anomaly> {
        self.alerts.iter().filter(move |a| a.key == key)
    }
    pub fn alert_for(&self, key: ProcessKey) -> Option<&Anomaly> {
        if !self
            .trackers
            .get(&key)?
            .signals
            .iter()
            .any(|s| s.phase.is_active())
        {
            return None;
        }
        self.alerts_for(key).max_by_key(|a| a.kind.severity())
    }
    pub fn active_process_count(&self) -> usize {
        self.trackers
            .values()
            .filter(|t| t.signals.iter().any(|s| s.phase.is_active()))
            .count()
    }
    pub fn pop_event(&mut self) -> Option<AnomalyEvent> {
        self.events.pop_front()
    }
    pub fn timestamp_ms(&self) -> u64 {
        self.last_timestamp.unwrap_or(0)
    }

    /// Duplicate timestamps are ignored; gaps and clock rollback break continuity.
    pub fn update(&mut self, processes: &[ProcessSample], now: u64) {
        if !self.enabled || self.last_timestamp == Some(now) {
            return;
        }
        if self
            .last_timestamp
            .is_some_and(|prev| now < prev || now - prev > MAX_GAP_MS)
        {
            for a in &self.alerts {
                push_event(
                    &mut self.events,
                    AnomalyEvent {
                        anomaly: *a,
                        transition: AnomalyTransition::Reset,
                        timestamp_ms: now,
                    },
                );
            }
            self.trackers.clear();
        }
        self.last_timestamp = Some(now);
        self.identities.clear();
        for p in processes {
            self.identities.insert(p.pid, (ProcessKey::from(p), 0));
        }
        for p in processes {
            if p.ppid != 0
                && p.ppid != p.pid
                && let Some((parent, count)) = self.identities.get_mut(&p.ppid)
                && parent.create_time <= p.create_time as u64
            {
                *count = count.saturating_add(1);
            }
        }
        self.muted.retain(|key| {
            self.identities
                .get(&key.pid)
                .is_some_and(|(live, _)| live == key)
        });
        self.alerts.clear();
        for p in processes {
            if p.pid <= 4 || self.is_ignored_name(&p.name) {
                continue;
            }
            let key = ProcessKey::from(p);
            let children = self.identities.get(&p.pid).map_or(0, |(_, count)| *count);
            let rule_threshold = memory_threshold(&self.memory_rules, &p.name);
            let tracker = self
                .trackers
                .entry(key)
                .or_insert_with(|| Tracker::new(&p.name, now));
            let values = [p.commit_bytes, u64::from(p.handles), children];
            tracker.push(now, values);
            let muted = self.muted.contains(&key);
            for (index, kind) in AnomalyKind::ALL.into_iter().enumerate() {
                let (value, high, baseline, threshold, enter_ms, recover_ms) = match kind {
                    AnomalyKind::Memory | AnomalyKind::Handles | AnomalyKind::ChildProcesses => {
                        let value = values[index];
                        let (high, base, threshold) = tracker.growth(index, now, value);
                        (value, high, base, threshold, 15_000, 15_000)
                    }
                    AnomalyKind::Cpu => (
                        p.cpu_percent.max(0.0) as u64,
                        p.cpu_percent >= 80.0,
                        0,
                        80,
                        30_000,
                        15_000,
                    ),
                    AnomalyKind::Hung => (
                        u64::from(p.is_hung && !p.is_suspended),
                        p.is_hung && !p.is_suspended,
                        0,
                        1,
                        10_000,
                        5_000,
                    ),
                    AnomalyKind::RuleMemory => (
                        p.commit_bytes,
                        rule_threshold > 0 && p.commit_bytes >= rule_threshold,
                        0,
                        rule_threshold,
                        2_000,
                        15_000,
                    ),
                };
                let signal = &mut tracker.signals[index];
                if !signal.phase.is_active() && signal.phase != AnomalyPhase::Pending {
                    signal.baseline = if index < 3 {
                        baseline
                    } else if signal.phase == AnomalyPhase::WarmingUp {
                        value
                    } else {
                        signal.current
                    };
                    signal.threshold = threshold;
                    signal.recovery = match kind {
                        AnomalyKind::Cpu => 60,
                        AnomalyKind::Hung => 0,
                        AnomalyKind::RuleMemory => (u128::from(threshold) * 4 / 5) as u64,
                        _ => baseline + threshold.saturating_sub(baseline) / 2,
                    };
                }
                let low = match kind {
                    AnomalyKind::Cpu => p.cpu_percent <= 60.0,
                    AnomalyKind::Hung => !p.is_hung || p.is_suspended,
                    AnomalyKind::RuleMemory => rule_threshold == 0 || value <= signal.recovery,
                    _ => value <= signal.recovery,
                };
                let transition = signal.step(now, value, high, low, enter_ms, recover_ms);
                let anomaly = signal.anomaly(key, kind, now, muted);
                if let Some(transition) = transition {
                    push_event(
                        &mut self.events,
                        AnomalyEvent {
                            anomaly,
                            transition,
                            timestamp_ms: now,
                        },
                    );
                }
                if signal.phase.is_active() {
                    self.alerts.push(anomaly);
                }
            }
            tracker.previous = values;
        }
        self.trackers.retain(|key, tracker| {
            if tracker.seen == now {
                return true;
            }
            for (index, signal) in tracker.signals.iter().enumerate() {
                if signal.phase.is_active() {
                    push_event(
                        &mut self.events,
                        AnomalyEvent {
                            anomaly: signal.anomaly(*key, AnomalyKind::ALL[index], now, false),
                            transition: AnomalyTransition::Exited,
                            timestamp_ms: now,
                        },
                    );
                }
            }
            false
        });
    }
}

fn same_program(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
        || ((!a.is_ascii() || !b.is_ascii())
            && velt_core::to_lowercase_unicode(a) == velt_core::to_lowercase_unicode(b))
}

fn memory_threshold(rules: &[(String, u64, u64)], name: &str) -> u64 {
    rules
        .iter()
        .filter(|(pattern, _, _)| velt_core::process_name_matches(name, pattern))
        .map(|(_, threshold, _)| *threshold)
        .min()
        .unwrap_or(0)
}

fn push_event(events: &mut VecDeque<AnomalyEvent>, event: AnomalyEvent) {
    if events.len() == EVENT_CAPACITY {
        events.pop_front();
    }
    events.push_back(event);
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[test]
    fn new_detector_avoids_over_preallocation_and_disable_releases_tables() {
        let mut detector = AnomalyDetector::new();
        assert_eq!(detector.trackers.capacity(), 0);
        assert_eq!(detector.identities.capacity(), 0);
        assert_eq!(detector.muted.capacity(), 0);
        assert!(detector.alerts.capacity() <= 32);

        let proc_sample = crate::tests::process(42, "demo.exe", 1024, 95.0);
        detector.update(std::slice::from_ref(&proc_sample), 1_000);
        assert_eq!(detector.trackers.len(), 1);
        assert_eq!(detector.identities.len(), 1);

        detector.set_enabled(false);
        assert!(detector.trackers.is_empty());
        assert_eq!(detector.trackers.capacity(), 0);
        assert!(detector.identities.is_empty());
        assert_eq!(detector.identities.capacity(), 0);
        assert!(detector.alerts.is_empty());
        assert_eq!(detector.alerts.capacity(), 0);
        assert!(detector.events.is_empty());
        assert_eq!(detector.events.capacity(), 0);
    }
}
