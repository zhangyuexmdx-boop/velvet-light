//! Background probe loop and the snapshot the model page renders.

use std::collections::HashMap;
use std::io;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use velt_state::SharedSnapshot;

use crate::config::AiConfig;
use crate::discover::detect;
use crate::metrics::TokenRate;
use crate::power::{estimate_power, primary_power_adapter};
use crate::probe::probe_runtimes;
use crate::projects::aggregate;
use crate::{
    AiPhase, AiSnapshot, GpuSummary, RuntimeStatus, SparkLine, config::suggested_reserve_mib,
    now_ms,
};

#[derive(Clone, Default)]
pub struct AiShared {
    inner: Arc<RwLock<Option<Arc<AiSnapshot>>>>,
}

impl AiShared {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn publish(&self, snapshot: AiSnapshot) {
        let snapshot = Arc::new(snapshot);
        let mut slot = self
            .inner
            .write()
            .unwrap_or_else(|error| error.into_inner());
        slot.replace(snapshot);
    }

    pub fn load(&self) -> Option<Arc<AiSnapshot>> {
        self.inner
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn clear(&self) {
        let mut slot = self
            .inner
            .write()
            .unwrap_or_else(|error| error.into_inner());
        slot.take();
    }
}

enum AiCommand {
    Stop,
    Refresh,
    SetConfig(AiConfig),
}

pub struct AiMonitor {
    sender: mpsc::Sender<AiCommand>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AiMonitor {
    pub fn start(
        snapshots: SharedSnapshot,
        config: AiConfig,
        shared: AiShared,
        notify: Box<dyn Fn() + Send + 'static>,
    ) -> io::Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stopping);
        let thread = thread::Builder::new()
            .name("velt-ai-probe".to_owned())
            .spawn(Box::new(move || {
                let mut config = config;
                let mut rates: HashMap<String, TokenRate> = HashMap::new();
                let mut histories = Histories::default();
                publish_scanning(&shared, &notify);
                loop {
                    if stop_flag.load(Ordering::Acquire) {
                        return;
                    }
                    if let Some(snapshot) = snapshots.load() {
                        let attempt = rates.clone();
                        let built = std::panic::catch_unwind(AssertUnwindSafe(|| {
                            build_snapshot(&snapshot, &config, attempt, histories)
                        }));
                        match built {
                            Ok((next, next_rates, next_histories)) => {
                                rates = next_rates;
                                histories = next_histories;
                                shared.publish(next);
                            }
                            Err(panic) => {
                                let message = panic
                                    .downcast_ref::<String>()
                                    .cloned()
                                    .or_else(|| {
                                        panic.downcast_ref::<&str>().map(|text| (*text).to_owned())
                                    })
                                    .unwrap_or_else(|| "未知错误".to_owned());
                                shared.publish(AiSnapshot {
                                    phase: AiPhase::Error,
                                    updated_ms: now_ms(),
                                    note: "模型探测发生错误".to_owned(),
                                    error: Some(message),
                                    ..AiSnapshot::default()
                                });
                            }
                        }
                        notify();
                    } else {
                        publish_scanning(&shared, &notify);
                    }
                    match receiver
                        .recv_timeout(Duration::from_millis(config.interval_ms.max(1_000)))
                    {
                        Ok(AiCommand::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        Ok(AiCommand::Refresh) => {}
                        Ok(AiCommand::SetConfig(next)) => config = next,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            }))?;
        Ok(Self {
            sender,
            stopping,
            thread: Some(thread),
        })
    }

    pub fn refresh(&self) {
        let _ = self.sender.send(AiCommand::Refresh);
    }

    pub fn set_config(&self, config: AiConfig) {
        let _ = self.sender.send(AiCommand::SetConfig(config));
    }

    pub fn request_stop(&self) {
        if !self.stopping.swap(true, Ordering::AcqRel) {
            let _ = self.sender.send(AiCommand::Stop);
        }
    }

    pub fn stop_with_timeout(&mut self, timeout: Duration) -> bool {
        self.request_stop();
        let Some(handle) = self.thread.as_ref() else {
            return true;
        };
        let start = std::time::Instant::now();
        while !handle.is_finished() {
            if start.elapsed() >= timeout {
                return false;
            }
            thread::sleep(Duration::from_millis(2));
        }
        self.thread
            .take()
            .is_none_or(|handle| handle.join().is_ok())
    }

    pub fn stop(&mut self) {
        if !self.stop_with_timeout(Duration::from_millis(400)) {
            eprintln!("Velt: AI probe shutdown still pending");
        }
    }
}

impl Drop for AiMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn publish_scanning(shared: &AiShared, notify: &dyn Fn()) {
    shared.publish(AiSnapshot {
        phase: AiPhase::Scanning,
        updated_ms: now_ms(),
        note: "正在扫描本地模型服务".to_owned(),
        ..AiSnapshot::default()
    });
    notify();
}

#[derive(Clone, Copy, Debug, Default)]
struct Histories {
    power: SparkLine,
    vram: SparkLine,
    tokens: SparkLine,
}

fn build_snapshot(
    system: &velt_core::SystemSnapshot,
    config: &AiConfig,
    mut rates: HashMap<String, TokenRate>,
    mut histories: Histories,
) -> (AiSnapshot, HashMap<String, TokenRate>, Histories) {
    let adapter = primary_power_adapter(system);
    let total_vram = adapter.map_or(system.summary.gpu_vram_total_bytes, |gpu| {
        if gpu.vram_total_bytes > 0 {
            gpu.vram_total_bytes
        } else {
            system.summary.gpu_vram_total_bytes
        }
    });
    let used_vram = adapter.map_or(system.summary.gpu_vram_used_bytes, |gpu| {
        if gpu.vram_used_bytes > 0 {
            gpu.vram_used_bytes
        } else {
            system.summary.gpu_vram_used_bytes
        }
    });

    let mut projects = aggregate(&system.processes, &[]);
    crate::projects::estimate_vram_by_gpu_share(&mut projects, used_vram);
    // The project table only claims GPU ownership; idle CPU-only groups stay out.
    projects.retain(|project| project.vram_bytes > 0 || project.gpu_percent > 0.0);
    for project in &mut projects {
        project.power_watts = estimate_power(
            adapter,
            &project.pids,
            &system.processes,
            project.vram_bytes,
        );
    }

    let runtimes = if config.enabled {
        let detected = detect(system, &config.extra_endpoints);
        let mut views = probe_runtimes(&detected, system, &mut rates);
        for view in &mut views {
            view.power_watts =
                estimate_power(adapter, &view.pids, &system.processes, view.vram_bytes);
        }
        views
    } else {
        Vec::new()
    };

    let reserve = config.effective_reserve_mib(total_vram);
    let free_mib = total_vram.saturating_sub(used_vram) / (1024 * 1024);
    let headroom = free_mib.saturating_sub(u64::from(reserve));
    let total_tokens = runtimes
        .iter()
        .filter_map(|runtime| runtime.tokens_per_sec)
        .sum();
    let total_ai_vram = runtimes.iter().map(|runtime| runtime.vram_bytes).sum();
    let offline = runtimes
        .iter()
        .filter(|runtime| runtime.status == RuntimeStatus::Offline)
        .count();
    histories
        .power
        .push(adapter.and_then(|gpu| gpu.power_watts).unwrap_or(0.0));
    histories
        .vram
        .push(used_vram as f32 / (1024.0 * 1024.0 * 1024.0));
    histories.tokens.push(total_tokens);
    let note = if !config.enabled {
        "模型监视已关闭".to_owned()
    } else if runtimes.is_empty() {
        "未发现正在运行的本地模型服务".to_owned()
    } else if offline > 0 {
        format!("{offline} 个服务未响应")
    } else {
        String::new()
    };

    let snapshot = AiSnapshot {
        phase: AiPhase::Ready,
        updated_ms: now_ms(),
        gpu: adapter.map(|gpu| GpuSummary {
            name: gpu.name.clone(),
            vram_total_bytes: total_vram,
            vram_used_bytes: used_vram,
            power_watts: gpu.power_watts,
            temp_celsius: gpu.temp_celsius,
            utilization_percent: gpu.utilization_percent,
        }),
        reserve_mib: reserve,
        suggested_reserve_mib: suggested_reserve_mib(total_vram),
        headroom_mib: headroom,
        total_tokens_per_sec: total_tokens,
        total_ai_vram_bytes: total_ai_vram,
        power_history: histories.power,
        vram_history: histories.vram,
        token_history: histories.tokens,
        process_count: system.summary.process_count,
        group_count: projects.len(),
        runtimes,
        projects,
        note,
        error: None,
    };
    (snapshot, rates, histories)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sample;
    use velt_core::{GpuAdapterSample, SystemSnapshot, SystemSummary};

    #[test]
    fn published_snapshot_reaches_ready_and_keeps_history() {
        let system = SharedSnapshot::new();
        system.publish(SystemSnapshot {
            timestamp_ms: 1,
            summary: SystemSummary::default(),
            processes: vec![sample(100, "idle", "", "", 0, 0.0, 0)],
            ports: Vec::new(),
        });
        let output = AiShared::new();
        let mut monitor = AiMonitor::start(
            system,
            AiConfig {
                enabled: false,
                ..AiConfig::default()
            },
            output.clone(),
            Box::new(|| {}),
        )
        .expect("monitor starts");
        let start = std::time::Instant::now();
        let mut ready = false;
        while start.elapsed() < std::time::Duration::from_secs(3) {
            if output
                .load()
                .is_some_and(|snapshot| snapshot.phase == AiPhase::Ready)
            {
                ready = true;
                break;
            }
            thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(ready, "monitor never published a ready snapshot");
        let snapshot = output.load().unwrap();
        assert!(!snapshot.vram_history.as_slice().is_empty());
        assert!(!snapshot.power_history.as_slice().is_empty());
        monitor.stop();
    }

    #[test]
    fn snapshot_reports_pressure_and_headroom() {
        let mut summary = SystemSummary {
            gpu_vram_total_bytes: 24 << 30,
            gpu_vram_used_bytes: 20 << 30,
            ..SystemSummary::default()
        };
        summary.gpus = vec![GpuAdapterSample {
            name: "RTX 3090".to_owned(),
            vram_total_bytes: 24 << 30,
            vram_used_bytes: 20 << 30,
            power_watts: Some(280.0),
            utilization_percent: 90.0,
            ..GpuAdapterSample::default()
        }];
        let system = SystemSnapshot {
            timestamp_ms: 1,
            summary,
            processes: vec![sample(
                100,
                "python.exe",
                r"D:\AI\ComfyUI\python.exe",
                r#""D:\AI\ComfyUI\python.exe" "D:\AI\ComfyUI\main.py""#,
                18 << 30,
                50.0,
                1 << 20,
            )],
            ports: Vec::new(),
        };
        let (snapshot, _, _) = build_snapshot(
            &system,
            &AiConfig::default(),
            HashMap::new(),
            Histories::default(),
        );
        assert_eq!(snapshot.pressure(), "warn");
        assert_eq!(snapshot.gpu.as_ref().unwrap().power_watts, Some(280.0));
        assert!(snapshot.headroom_mib < 5 * 1024);
        assert_eq!(snapshot.projects.len(), 1);
        assert!(snapshot.projects[0].power_watts.is_some());
    }
}
