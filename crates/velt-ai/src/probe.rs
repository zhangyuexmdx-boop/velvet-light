//! Bounded probes for the local inference runtimes Velt can identify.

use std::collections::HashMap;
use std::time::Instant;

use velt_core::SystemSnapshot;

use crate::discover::DetectedRuntime;
use crate::http;
use crate::json::Json;
use crate::metrics::{TokenCounters, TokenRate, parse_counters};
use crate::{ModelView, RuntimeKind, RuntimeStatus, RuntimeView};

const QUICK_MS: u32 = 700;
const MODEL_MS: u32 = 900;
const METRICS_MS: u32 = 900;

pub fn probe_runtimes(
    runtimes: &[DetectedRuntime],
    snapshot: &SystemSnapshot,
    rates: &mut HashMap<String, TokenRate>,
) -> Vec<RuntimeView> {
    let mut prepared = Vec::with_capacity(runtimes.len());
    for runtime in runtimes {
        let key = runtime.key();
        let rate = rates.remove(&key).unwrap_or_default();
        prepared.push((runtime.clone(), key, rate));
    }

    let mut results = Vec::with_capacity(prepared.len());
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(prepared.len());
        for (runtime, key, rate) in prepared {
            handles.push(scope.spawn(move || {
                let view = probe_one(&runtime, snapshot, rate);
                (key, view)
            }));
        }
        for handle in handles {
            if let Ok(result) = handle.join() {
                results.push(result);
            }
        }
    });

    let mut views = Vec::with_capacity(results.len());
    for (key, (rate, view)) in results {
        rates.insert(key, rate);
        views.push(view);
    }
    views.sort_by_key(|view| (view.kind as u8, view.port));
    views
}

fn probe_one(
    runtime: &DetectedRuntime,
    snapshot: &SystemSnapshot,
    mut rate: TokenRate,
) -> (TokenRate, RuntimeView) {
    let base = runtime.base();
    let mut view = RuntimeView {
        key: runtime.key(),
        kind: runtime.kind,
        label: runtime.label.clone(),
        base: base.clone(),
        port: runtime.port,
        host_pid: runtime.host_pid,
        host_create_time: runtime.host_create_time,
        pids: runtime.pids.clone(),
        supports_unload: runtime.kind.supports_unload(),
        supports_free: runtime.kind.supports_free(),
        paused: snapshot.processes.iter().any(|process| {
            process.pid == runtime.host_pid
                && process.create_time == runtime.host_create_time
                && process.is_suspended
        }),
        ..RuntimeView::default()
    };
    let mut ok = 0u32;
    let mut errors: Vec<String> = Vec::new();
    let mut counters = TokenCounters::default();

    match runtime.kind {
        RuntimeKind::Ollama => {
            if let Ok((_, json)) = get_json(&base, "/api/version", QUICK_MS) {
                view.version = json.str_at("version").map(str::to_owned);
                ok += 1;
            }
            match get_json(&base, "/api/ps", MODEL_MS) {
                Ok((_, json)) => {
                    ok += 1;
                    for model in json.get("models").and_then(Json::as_array).unwrap_or(&[]) {
                        let name = model
                            .str_at("name")
                            .or_else(|| model.str_at("model"))
                            .unwrap_or("");
                        if name.is_empty() {
                            continue;
                        }
                        view.models.push(ModelView {
                            name: name.to_owned(),
                            size_bytes: model.u64_at("size").unwrap_or(0),
                            vram_bytes: model.u64_at("size_vram").unwrap_or(0),
                            expires_at: model.str_at("expires_at").map(str::to_owned),
                            loaded: true,
                        });
                    }
                }
                Err(error) => errors.push(error),
            }
            if let Ok(response) = http::get(&base, "/metrics", QUICK_MS)
                && response.ok()
            {
                counters = parse_counters(&response.body);
            }
        }
        RuntimeKind::LlamaCpp => {
            match http::get(&base, "/health", QUICK_MS) {
                Ok(_) => ok += 1,
                Err(error) => errors.push(error),
            }
            let mut model_name = String::new();
            if let Ok((_, json)) = get_json(&base, "/props", MODEL_MS) {
                ok += 1;
                model_name = json
                    .str_at("model_alias")
                    .or_else(|| json.str_at("model_path"))
                    .map(base_name)
                    .unwrap_or_default();
                view.version = json.str_at("build_info").map(str::to_owned);
            }
            if model_name.is_empty() {
                model_name = runtime
                    .pids
                    .first()
                    .and_then(|(pid, created)| {
                        snapshot
                            .processes
                            .iter()
                            .find(|process| process.pid == *pid && process.create_time == *created)
                    })
                    .and_then(|process| model_from_command(&process.command_line))
                    .unwrap_or_else(|| "llama.cpp".to_owned());
            }
            view.models.push(ModelView {
                name: model_name,
                loaded: true,
                ..ModelView::default()
            });
            counters = fetch_metrics(&base, &mut ok);
        }
        RuntimeKind::Strata => {
            match get_json(&base, "/api/health", QUICK_MS) {
                Ok((_, json)) => {
                    ok += 1;
                    if let Some(model) = json.str_at("model") {
                        view.models.push(ModelView {
                            name: model.to_owned(),
                            loaded: json.bool_at("loaded").unwrap_or(true),
                            ..ModelView::default()
                        });
                    }
                }
                Err(error) => errors.push(error),
            }
            match get_json(&base, "/metrics", MODEL_MS) {
                Ok((_, json)) => {
                    ok += 1;
                    apply_strata_metrics(&mut view, &mut rate, &mut counters, &json);
                }
                Err(error) => errors.push(error),
            }
        }
        RuntimeKind::OpenAi => {
            match get_json(&base, "/v1/models", MODEL_MS) {
                Ok((_, json)) => {
                    ok += 1;
                    for model in json.get("data").and_then(Json::as_array).unwrap_or(&[]) {
                        if let Some(name) = model.str_at("id") {
                            view.models.push(ModelView {
                                name: name.to_owned(),
                                loaded: true,
                                ..ModelView::default()
                            });
                        }
                    }
                }
                Err(error) => errors.push(error),
            }
            counters = fetch_metrics(&base, &mut ok);
        }
    }

    view.vram_bytes = view.models.iter().map(|model| model.vram_bytes).sum();
    if view.vram_bytes == 0 {
        view.vram_bytes = runtime
            .pids
            .iter()
            .filter_map(|(pid, created)| {
                snapshot
                    .processes
                    .iter()
                    .find(|process| process.pid == *pid && process.create_time == *created)
                    .map(|process| process.gpu_dedicated_bytes)
            })
            .sum();
    }
    view.tokens_per_sec = rate.update(&counters, Instant::now());
    view.token_history = rate.history().to_vec();
    if view.running == 0 {
        view.running = counters.running.map_or(0, |value| value as u32);
    }
    if view.waiting == 0 {
        view.waiting = counters.waiting.map_or(0, |value| value as u32);
    }
    view.kv_cache = counters.kv_cache;
    view.status = if ok == 0 {
        RuntimeStatus::Offline
    } else if errors.is_empty() {
        RuntimeStatus::Online
    } else {
        RuntimeStatus::Degraded
    };
    if !errors.is_empty() && (view.status == RuntimeStatus::Offline || view.note.is_empty()) {
        view.note = errors.join(" · ");
    }
    if view.models.iter().all(|model| !model.loaded) {
        view.models.clear();
    }
    view.token_history.truncate(60);
    (rate, view)
}

fn apply_strata_metrics(
    view: &mut RuntimeView,
    rate: &mut TokenRate,
    counters: &mut TokenCounters,
    json: &Json,
) {
    let engine = json.get("engine");
    let hardware = json.get("hardware");
    let live = json.get("live");
    if let Some(version) =
        engine.and_then(|engine| engine.str_at("version").or_else(|| engine.str_at("engine")))
    {
        view.version = Some(version.to_owned());
    }
    let vram = hardware
        .and_then(|hardware| hardware.u64_at("gpu_mem_used"))
        .unwrap_or(0);
    if let Some(hardware) = hardware {
        view.power_watts = hardware.f64_at("gpu_power").map(|watts| watts as f32);
        let util = hardware.f64_at("gpu_util").unwrap_or(0.0).round() as u32;
        let temp = hardware.u64_at("gpu_temp").unwrap_or(0);
        if temp > 0 {
            view.note = format!("GPU {util}% · {temp}°C");
        }
    }
    if let Some(rate_value) = live
        .and_then(|live| live.f64_at("tok_s"))
        .or_else(|| hardware.and_then(|hardware| hardware.f64_at("tok_s")))
    {
        counters.gauge_rate = Some(rate_value as f32);
    }
    if let Some(history) = json
        .get("history")
        .and_then(|history| history.get("tok_s"))
        .and_then(Json::as_array)
    {
        let values: Vec<f32> = history
            .iter()
            .filter_map(Json::as_f64)
            .map(|value| value as f32)
            .collect();
        rate.seed_history(&values);
    }
    if let Some(live) = live {
        if live.str_at("state") == Some("generating") {
            view.running = 1;
        }
        view.waiting = live.u64_at("queued").unwrap_or(0) as u32;
    }
    if let Some(model) = view.models.first_mut() {
        model.vram_bytes = vram;
    } else if let Some(name) = engine.and_then(|engine| engine.str_at("model")) {
        view.models.push(ModelView {
            name: name.to_owned(),
            vram_bytes: vram,
            loaded: true,
            ..ModelView::default()
        });
    }
}

fn get_json(base: &str, path: &str, timeout: u32) -> Result<(u32, Json), String> {
    let response = http::get(base, path, timeout)?;
    let json = Json::parse(&response.body).ok_or_else(|| format!("{path} 返回非 JSON"))?;
    Ok((response.status, json))
}

fn fetch_metrics(base: &str, ok: &mut u32) -> TokenCounters {
    match http::get(base, "/metrics", METRICS_MS) {
        Ok(response) if response.ok() => {
            *ok += 1;
            parse_counters(&response.body)
        }
        Ok(_) | Err(_) => TokenCounters::default(),
    }
}

fn base_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_owned()
}

fn model_from_command(command_line: &str) -> Option<String> {
    let mut args = command_line
        .split_whitespace()
        .map(|arg| arg.trim_matches('"'));
    while let Some(arg) = args.next() {
        if arg == "-m" || arg == "--model" || arg.starts_with("--model=") {
            let value = arg.strip_prefix("--model=").or_else(|| args.next())?;
            return Some(base_name(value));
        }
    }
    command_line
        .split_whitespace()
        .map(|arg| arg.trim_matches('"'))
        .find(|arg| arg.to_ascii_lowercase().ends_with(".gguf"))
        .map(base_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_model_argument_variants() {
        assert_eq!(
            model_from_command(r#"llama-server.exe -m "D:\models\qwen.gguf" -c 4096"#),
            Some("qwen.gguf".to_owned())
        );
        assert_eq!(
            model_from_command(r#"llama-server --model=D:\models\llama.gguf"#),
            Some("llama.gguf".to_owned())
        );
    }

    #[test]
    fn applies_strata_metrics_to_power_and_throughput() {
        let mut view = RuntimeView::default();
        let mut rate = TokenRate::default();
        let mut counters = TokenCounters::default();
        let json = Json::parse(
            r#"{"engine":{"model":"qwen4","version":"0.1.78"},"live":{"state":"generating","queued":1,"tok_s":217.5},"hardware":{"gpu_mem_used":16987815936,"gpu_power":248.6,"gpu_util":99,"gpu_temp":58},"history":{"tok_s":[180.0,200.0,217.5]}}"#,
        )
        .unwrap();
        apply_strata_metrics(&mut view, &mut rate, &mut counters, &json);
        assert_eq!(view.version.as_deref(), Some("0.1.78"));
        assert_eq!(view.power_watts, Some(248.6));
        assert_eq!(counters.gauge_rate, Some(217.5));
        assert_eq!(view.running, 1);
        assert_eq!(view.waiting, 1);
        assert!(rate.history().len() >= 3);
        assert_eq!(view.models[0].vram_bytes, 16_987_815_936);
    }

    #[test]
    fn timestamp_helper_is_stable() {
        let first = crate::now_ms();
        assert!(first > 1_700_000_000_000);
    }
}

#[cfg(test)]
mod live_tests {
    use std::collections::HashMap;

    #[test]
    #[ignore = "requires locally running model servers on loopback"]
    fn live_multi_runtime_probe_sees_every_loaded_model() {
        let mut collector = velt_core::SystemCollector::new().expect("collector");
        let _warmup = collector
            .collect_with_ports(true)
            .expect("snapshot with ports");
        std::thread::sleep(std::time::Duration::from_millis(900));
        let snapshot = collector.collect_with_ports(true).expect("second snapshot");

        let detected = crate::discover::detect(&snapshot, &[]);
        let mut rates = HashMap::new();
        let views = crate::probe::probe_runtimes(&detected, &snapshot, &mut rates);
        let online: Vec<_> = views
            .iter()
            .filter(|view| view.status != crate::RuntimeStatus::Offline)
            .collect();
        assert!(
            online.len() >= 2,
            "expected at least two live runtimes, got {:?}",
            views
                .iter()
                .map(|view| (view.kind, view.port, view.status))
                .collect::<Vec<_>>()
        );
        let models: usize = online
            .iter()
            .map(|view| view.models.iter().filter(|model| model.loaded).count())
            .sum();
        assert!(models >= 2, "expected multiple loaded models, got {models}");
        for view in &online {
            eprintln!(
                "{} :{} {:?} models={:?}",
                view.label,
                view.port,
                view.status,
                view.models
                    .iter()
                    .map(|m| m.name.as_str())
                    .collect::<Vec<_>>()
            );
        }
    }
}
