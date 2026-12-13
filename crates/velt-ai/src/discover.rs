//! Runtime discovery from process identity and listening sockets.
//!
//! Ports alone are ambiguous (`8080` hosts FlowEdge, llama.cpp and a local
//! relay on different machines), so a candidate needs either a recognisable
//! process or an explicit user-configured endpoint. No port scanning happens:
//! only sockets that Windows already reports as listening are considered.

use std::collections::BTreeMap;

use velt_core::{PortProtocol, ProcessSample, SystemSnapshot};

use crate::RuntimeKind;
use crate::config::{Endpoint, parse_loopback_port};

#[derive(Clone, Debug)]
pub struct DetectedRuntime {
    pub kind: RuntimeKind,
    pub port: u16,
    pub host_pid: u32,
    pub host_create_time: i64,
    pub pids: Vec<(u32, i64)>,
    pub label: String,
}

impl DetectedRuntime {
    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn key(&self) -> String {
        format!("{}:{}", self.kind.key(), self.port)
    }
}

fn classify(process: &ProcessSample) -> Option<RuntimeKind> {
    let name = process.name.to_ascii_lowercase();
    let command = process.command_line.to_ascii_lowercase();
    if name.contains("ollama") {
        Some(RuntimeKind::Ollama)
    } else if name.contains("llama-server") || name.contains("llamacpp") {
        Some(RuntimeKind::LlamaCpp)
    } else if name.contains("strata")
        || (command.contains("strata") && command.contains("server.py"))
    {
        Some(RuntimeKind::Strata)
    } else if OPENAI_COMPATIBLE_NAMES
        .iter()
        .any(|needle| name.contains(needle) || command.contains(needle))
    {
        // Servers that expose an OpenAI API: LM Studio, vLLM, KoboldCpp,
        // text-generation-webui, SGLang, Jan and LocalAI.
        Some(RuntimeKind::OpenAi)
    } else {
        None
    }
}

const OPENAI_COMPATIBLE_NAMES: &[&str] = &[
    "lm studio",
    "lmstudio",
    "vllm",
    "koboldcpp",
    "text-generation-webui",
    "oobabooga",
    "sglang",
    "jan.exe",
    "localai",
];

pub fn detect(snapshot: &SystemSnapshot, extra: &[Endpoint]) -> Vec<DetectedRuntime> {
    let mut by_pid: BTreeMap<u32, &ProcessSample> = BTreeMap::new();
    for process in &snapshot.processes {
        by_pid.insert(process.pid, process);
    }

    let mut ports_by_pid: BTreeMap<u32, u16> = BTreeMap::new();
    let mut owner_by_port: BTreeMap<u16, u32> = BTreeMap::new();
    for port in &snapshot.ports {
        if port.protocol != PortProtocol::Tcp {
            continue;
        }
        if port.pid == 0 || !by_pid.contains_key(&port.pid) {
            continue;
        }
        ports_by_pid.entry(port.pid).or_insert(port.local_port);
        owner_by_port.entry(port.local_port).or_insert(port.pid);
    }

    let mut found: BTreeMap<(u8, u16), DetectedRuntime> = BTreeMap::new();
    for (&pid, process) in &by_pid {
        let Some(kind) = classify(process) else {
            continue;
        };
        let port = ports_by_pid
            .get(&pid)
            .copied()
            .unwrap_or_else(|| kind.default_port());
        if port == 0 {
            continue;
        }
        // A default port may already be served by another classified runtime
        // (for example Strata on 8080); do not probe the same endpoint twice.
        if !ports_by_pid.contains_key(&pid) && found.values().any(|runtime| runtime.port == port) {
            continue;
        }
        push(
            &mut found,
            DetectedRuntime {
                kind,
                port,
                host_pid: pid,
                host_create_time: process.create_time,
                pids: vec![(pid, process.create_time)],
                label: kind.label().to_owned(),
            },
        );
    }

    // Port-only fallback stays limited to distinctive defaults; every other
    // candidate must come from a recognisable process or a configured endpoint.
    for (port, kind) in [(11434u16, RuntimeKind::Ollama), (1234, RuntimeKind::OpenAi)] {
        if found.keys().any(|(_, found_port)| *found_port == port) {
            continue;
        }
        let Some(&pid) = owner_by_port.get(&port) else {
            continue;
        };
        let Some(process) = by_pid.get(&pid) else {
            continue;
        };
        push(
            &mut found,
            DetectedRuntime {
                kind,
                port,
                host_pid: pid,
                host_create_time: process.create_time,
                pids: vec![(pid, process.create_time)],
                label: kind.label().to_owned(),
            },
        );
    }

    for endpoint in extra {
        let Some(port) = parse_loopback_port(&endpoint.base) else {
            continue;
        };
        push(
            &mut found,
            DetectedRuntime {
                kind: endpoint.kind,
                port,
                host_pid: 0,
                host_create_time: 0,
                pids: Vec::new(),
                label: endpoint.kind.label().to_owned(),
            },
        );
    }

    let mut values: Vec<DetectedRuntime> = found.into_values().collect();
    for runtime in &mut values {
        if runtime.host_pid == 0 {
            continue;
        }
        let mut frontier = vec![runtime.host_pid];
        while let Some(parent) = frontier.pop() {
            for process in &snapshot.processes {
                if process.ppid != parent {
                    continue;
                }
                let key = (process.pid, process.create_time);
                if runtime.pids.contains(&key) {
                    continue;
                }
                runtime.pids.push(key);
                frontier.push(process.pid);
            }
        }
    }
    values
}

fn push(found: &mut BTreeMap<(u8, u16), DetectedRuntime>, runtime: DetectedRuntime) {
    let key = (runtime.kind as u8, runtime.port);
    match found.get_mut(&key) {
        Some(existing) => {
            for pid in runtime.pids {
                if !existing.pids.contains(&pid) {
                    existing.pids.push(pid);
                }
            }
            if existing.host_pid == 0 && runtime.host_pid != 0 {
                existing.host_pid = runtime.host_pid;
                existing.host_create_time = runtime.host_create_time;
                existing.label = runtime.label;
            }
        }
        None => {
            found.insert(key, runtime);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sample;
    use velt_core::{ListeningPort, SystemSnapshot, SystemSummary};

    fn port(pid: u32, port: u16) -> ListeningPort {
        ListeningPort {
            protocol: PortProtocol::Tcp,
            local_addr: "127.0.0.1".to_owned(),
            local_port: port,
            pid,
            process_name: "x".to_owned(),
            state: "LISTENING",
        }
    }

    fn snapshot(processes: Vec<ProcessSample>, ports: Vec<ListeningPort>) -> SystemSnapshot {
        SystemSnapshot {
            timestamp_ms: 1,
            summary: SystemSummary::default(),
            processes,
            ports,
        }
    }

    #[test]
    fn detects_ollama_from_process_and_port() {
        let snapshot = snapshot(
            vec![sample(
                80,
                "ollama.exe",
                r"C:\Program Files\Ollama\ollama.exe",
                "ollama serve",
                0,
                0.0,
                0,
            )],
            vec![port(80, 11434)],
        );
        let found = detect(&snapshot, &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, RuntimeKind::Ollama);
        assert_eq!(found[0].port, 11434);
    }

    #[test]
    fn openai_compatible_servers_are_recognised_from_their_process() {
        let snapshot = snapshot(
            vec![
                sample(
                    90,
                    "LM Studio.exe",
                    r"C:\Program Files\LM Studio\LM Studio.exe",
                    "LM Studio.exe",
                    0,
                    0.0,
                    0,
                ),
                sample(
                    91,
                    "python.exe",
                    r"C:\Python312\python.exe",
                    r#""python.exe" -m vllm.entrypoints.openai.api_server --port 8000"#,
                    0,
                    0.0,
                    0,
                ),
            ],
            vec![port(90, 1234), port(91, 8000)],
        );
        let found = detect(&snapshot, &[]);
        assert_eq!(found.len(), 2);
        assert!(
            found
                .iter()
                .any(|runtime| runtime.kind == RuntimeKind::OpenAi && runtime.port == 1234)
        );
        assert!(
            found
                .iter()
                .any(|runtime| runtime.kind == RuntimeKind::OpenAi && runtime.port == 8000)
        );
    }

    #[test]
    fn configured_endpoint_survives_without_a_process() {
        let found = detect(
            &snapshot(vec![], vec![]),
            &[Endpoint {
                kind: RuntimeKind::OpenAi,
                base: "http://127.0.0.1:8080".to_owned(),
            }],
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].host_pid, 0);
        assert_eq!(found[0].port, 8080);
    }
}
