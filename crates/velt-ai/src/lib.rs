//! Local AI runtime discovery, model telemetry and guarded control.
//!
//! The crate is deliberately headless: it never creates windows or threads on
//! its own except the monitor thread the application explicitly starts. All
//! endpoints are loopback addresses; probes are bounded in time and size.

pub mod config;
mod control;
mod discover;
mod http;
mod json;
mod metrics;
mod monitor;
mod power;
mod probe;
mod projects;

pub use config::{AiConfig, Endpoint, config_path, load_config, save_config};
pub use control::{
    ControlError, free_gpu_memory, pause_runtime, resume_runtime, stop_runtime, unload_model,
};
pub use discover::{DetectedRuntime, detect};
pub use json::Json;
pub use metrics::{TokenCounters, TokenRate, parse_counters};
pub use monitor::{AiMonitor, AiShared};
pub use power::estimate_power;
pub use probe::probe_runtimes;
pub use projects::{ProjectGroup, Workspace, aggregate, describe_process};

use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RuntimeKind {
    #[default]
    Ollama,
    LlamaCpp,
    Strata,
    OpenAi,
}

impl RuntimeKind {
    pub const ALL: [Self; 4] = [Self::Ollama, Self::LlamaCpp, Self::Strata, Self::OpenAi];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::LlamaCpp => "llamacpp",
            Self::Strata => "strata",
            Self::OpenAi => "openai",
        }
    }

    pub fn from_key(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == value)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama",
            Self::LlamaCpp => "llama.cpp",
            Self::Strata => "Strata",
            Self::OpenAi => "OpenAI 兼容",
        }
    }

    pub const fn default_port(self) -> u16 {
        match self {
            Self::Ollama => 11434,
            Self::LlamaCpp => 8081,
            Self::Strata => 8080,
            Self::OpenAi => 8080,
        }
    }

    pub const fn supports_unload(self) -> bool {
        matches!(self, Self::Ollama)
    }

    pub const fn supports_free(self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RuntimeStatus {
    #[default]
    Offline,
    Online,
    Degraded,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelView {
    pub name: String,
    pub size_bytes: u64,
    pub vram_bytes: u64,
    pub expires_at: Option<String>,
    pub loaded: bool,
}

#[derive(Clone, Debug, Default)]
pub struct RuntimeView {
    pub key: String,
    pub kind: RuntimeKind,
    pub label: String,
    pub base: String,
    pub port: u16,
    pub host_pid: u32,
    pub host_create_time: i64,
    pub pids: Vec<(u32, i64)>,
    pub status: RuntimeStatus,
    pub version: Option<String>,
    pub models: Vec<ModelView>,
    pub tokens_per_sec: Option<f32>,
    pub token_history: Vec<f32>,
    pub power_watts: Option<f32>,
    pub vram_bytes: u64,
    pub running: u32,
    pub waiting: u32,
    pub kv_cache: Option<f32>,
    pub supports_unload: bool,
    pub supports_free: bool,
    pub paused: bool,
    pub note: String,
}

#[derive(Clone, Debug, Default)]
pub struct GpuSummary {
    pub name: String,
    pub vram_total_bytes: u64,
    pub vram_used_bytes: u64,
    pub power_watts: Option<f32>,
    pub temp_celsius: Option<u32>,
    pub utilization_percent: f32,
}

pub const HISTORY_LEN: usize = 60;

/// One minute-scale sparkline stored inline; no heap and no timestamps.
#[derive(Clone, Copy, Debug)]
pub struct SparkLine {
    values: [f32; HISTORY_LEN],
    len: u8,
}

impl Default for SparkLine {
    fn default() -> Self {
        Self {
            values: [0.0; HISTORY_LEN],
            len: 0,
        }
    }
}

impl SparkLine {
    pub fn push(&mut self, value: f32) {
        let value = if value.is_finite() { value } else { 0.0 };
        if (self.len as usize) < HISTORY_LEN {
            self.values[self.len as usize] = value;
            self.len += 1;
        } else {
            self.values.copy_within(1.., 0);
            self.values[HISTORY_LEN - 1] = value;
        }
    }

    pub fn as_slice(&self) -> &[f32] {
        &self.values[..self.len as usize]
    }

    pub fn latest(&self) -> f32 {
        self.len
            .checked_sub(1)
            .map_or(0.0, |index| self.values[index as usize])
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AiPhase {
    #[default]
    Scanning,
    Ready,
    Error,
}

#[derive(Clone, Debug, Default)]
pub struct AiSnapshot {
    pub phase: AiPhase,
    pub updated_ms: u64,
    pub gpu: Option<GpuSummary>,
    pub reserve_mib: u32,
    pub suggested_reserve_mib: u32,
    pub headroom_mib: u64,
    pub runtimes: Vec<RuntimeView>,
    pub projects: Vec<ProjectGroup>,
    pub total_tokens_per_sec: f32,
    pub total_ai_vram_bytes: u64,
    pub power_history: SparkLine,
    pub vram_history: SparkLine,
    pub token_history: SparkLine,
    pub process_count: u32,
    pub group_count: usize,
    pub note: String,
    pub error: Option<String>,
}

impl AiSnapshot {
    pub fn active_models(&self) -> usize {
        self.runtimes
            .iter()
            .map(|runtime| runtime.models.iter().filter(|model| model.loaded).count())
            .sum()
    }

    pub fn pressure(&self) -> &'static str {
        let Some(gpu) = &self.gpu else {
            return "idle";
        };
        if gpu.vram_total_bytes == 0 {
            return "idle";
        }
        let free = gpu.vram_total_bytes.saturating_sub(gpu.vram_used_bytes);
        if free == 0 {
            return "crit";
        }
        let used = gpu.vram_used_bytes as f64 / gpu.vram_total_bytes as f64;
        if used >= 0.92 {
            "crit"
        } else if used >= 0.80 {
            "warn"
        } else {
            "ok"
        }
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod sparkline_tests {
    use super::*;

    #[test]
    fn sparkline_keeps_the_newest_sixty_values_in_order() {
        let mut line = SparkLine::default();
        for value in 0..75 {
            line.push(value as f32);
        }
        let values = line.as_slice();
        assert_eq!(values.len(), HISTORY_LEN);
        assert_eq!(values[0], 15.0);
        assert_eq!(values[HISTORY_LEN - 1], 74.0);
        assert_eq!(line.latest(), 74.0);
    }

    #[test]
    fn sparkline_replaces_non_finite_samples() {
        let mut line = SparkLine::default();
        line.push(f32::NAN);
        line.push(f32::INFINITY);
        assert_eq!(line.as_slice(), &[0.0, 0.0]);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use velt_core::{ProcessCategory, ProcessGroup, ProcessSample};

    pub fn sample(
        pid: u32,
        name: &str,
        exe_path: &str,
        command_line: &str,
        vram: u64,
        cpu: f32,
        ram: u64,
    ) -> ProcessSample {
        ProcessSample {
            pid,
            ppid: 0,
            name: name.to_owned(),
            group: ProcessGroup::App,
            cpu_percent: cpu,
            private_working_set: ram,
            working_set_size: ram,
            disk_bytes_per_sec: 0,
            net_bps: 0,
            threads: 1,
            handles: 1,
            priority_base: 8,
            is_suspended: false,
            session_id: 1,
            commit_bytes: ram,
            kernel_percent: 0.0,
            user_percent: 0.0,
            read_total_bytes: 0,
            write_total_bytes: 0,
            create_time: 100,
            exe_path: exe_path.into(),
            file_description: "".into(),
            window_title: String::new(),
            subprocess_role: String::new(),
            semantic_tag: String::new(),
            user: "USER".into(),
            arch: "x64".to_owned(),
            integrity: "中".to_owned(),
            is_efficiency_mode: false,
            is_hung: false,
            has_visible_window: false,
            category: ProcessCategory::App,
            gpu_percent: 0.0,
            context_switches: 0,
            hard_faults: 0,
            paged_pool_bytes: 0,
            non_paged_pool_bytes: 0,
            gpu_dedicated_bytes: vram,
            gpu_shared_bytes: 0,
            command_line: command_line.into(),
            file_version: "".into(),
        }
    }
}
