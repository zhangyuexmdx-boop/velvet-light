//! Persisted model-page preferences: probe cadence, VRAM reserve and budgets.

use std::io;
use std::path::{Path, PathBuf};

use velt_core::atomic_write_file;

use crate::RuntimeKind;
use crate::json::{Json, write_json_string};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub kind: RuntimeKind,
    pub base: String,
}

pub const DEFAULT_INTERVAL_MS: u64 = 3_000;
const MIN_INTERVAL_MS: u64 = 1_000;
const MAX_INTERVAL_MS: u64 = 30_000;

#[derive(Clone, Debug, PartialEq)]
pub struct AiConfig {
    pub enabled: bool,
    pub interval_ms: u64,
    pub extra_endpoints: Vec<Endpoint>,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_ms: DEFAULT_INTERVAL_MS,
            extra_endpoints: Vec::new(),
        }
    }
}

impl AiConfig {
    pub fn effective_reserve_mib(&self, total_vram_bytes: u64) -> u32 {
        suggested_reserve_mib(total_vram_bytes)
    }
}

pub fn suggested_reserve_mib(total_vram_bytes: u64) -> u32 {
    let total_mib = (total_vram_bytes / (1024 * 1024)) as f64;
    (total_mib * 0.06).round().clamp(512.0, 4096.0) as u32
}

pub fn config_path() -> Option<PathBuf> {
    velt_core::app_data_dir().map(|dir| dir.join("ai.json"))
}

pub fn load_config(path: &Path) -> AiConfig {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| Json::parse(&text))
        .map_or_else(AiConfig::default, |json| parse_config(&json))
}

fn parse_config(root: &Json) -> AiConfig {
    let mut config = AiConfig {
        enabled: root.bool_at("enabled").unwrap_or(true),
        interval_ms: root
            .u64_at("interval_ms")
            .unwrap_or(DEFAULT_INTERVAL_MS)
            .clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS),
        ..AiConfig::default()
    };
    if let Some(endpoints) = root.get("extra_endpoints").and_then(Json::as_array) {
        for row in endpoints {
            let Some(kind) = row.str_at("kind").and_then(RuntimeKind::from_key) else {
                continue;
            };
            let Some(base) = row.str_at("base") else {
                continue;
            };
            if let Some(port) = parse_loopback_port(base) {
                config.extra_endpoints.push(Endpoint {
                    kind,
                    base: format!("http://127.0.0.1:{port}"),
                });
            }
        }
    }
    config
}

pub fn parse_loopback_port(base: &str) -> Option<u16> {
    let rest = base
        .strip_prefix("http://")
        .or_else(|| base.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    let host_ok = host.eq_ignore_ascii_case("127.0.0.1")
        || host.eq_ignore_ascii_case("localhost")
        || host == "[::1]";
    if !host_ok {
        return None;
    }
    port.parse::<u16>().ok().filter(|port| *port > 0)
}

pub fn save_config(path: &Path, config: &AiConfig) -> io::Result<()> {
    let mut out = String::with_capacity(256);
    out.push_str("{\n  \"enabled\": ");
    out.push_str(if config.enabled { "true" } else { "false" });
    out.push_str(",\n  \"interval_ms\": ");
    out.push_str(
        &config
            .interval_ms
            .clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS)
            .to_string(),
    );
    out.push_str(",\n  \"extra_endpoints\": [");
    for (index, endpoint) in config.extra_endpoints.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("\n    {\"kind\": ");
        write_json_string(&mut out, endpoint.kind.key());
        out.push_str(", \"base\": ");
        write_json_string(&mut out, &endpoint.base);
        out.push('}');
    }
    if !config.extra_endpoints.is_empty() {
        out.push_str("\n  ");
    }
    out.push_str("]\n}\n");
    atomic_write_file(path, out.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_json() {
        let config = AiConfig {
            interval_ms: 5_000,
            extra_endpoints: vec![Endpoint {
                kind: RuntimeKind::OpenAi,
                base: "http://127.0.0.1:8080".to_owned(),
            }],
            ..AiConfig::default()
        };
        let text = "{\"enabled\":true,\"interval_ms\":5000,\"extra_endpoints\":[{\"kind\":\"openai\",\"base\":\"http://127.0.0.1:8080\"}]}";
        assert_eq!(
            parse_config(&Json::parse(text).expect("valid json")),
            config
        );
    }

    #[test]
    fn rejects_non_loopback_endpoints() {
        assert_eq!(parse_loopback_port("http://127.0.0.1:8080"), Some(8080));
        assert_eq!(parse_loopback_port("http://localhost:11434"), Some(11434));
        assert_eq!(parse_loopback_port("http://192.168.1.2:8080"), None);
        assert_eq!(parse_loopback_port("https://example.com:443"), None);
    }

    #[test]
    fn reserve_suggestion_is_board_sized_and_clamped() {
        assert_eq!(suggested_reserve_mib(24 * 1024 * 1024 * 1024), 1475);
        assert_eq!(suggested_reserve_mib(4 * 1024 * 1024 * 1024), 512);
        assert_eq!(suggested_reserve_mib(0), 512);
    }
}
