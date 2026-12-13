//! Prometheus text parsing and token-rate estimation.
//!
//! llama.cpp, vLLM and SGLang expose cumulative token counters (and sometimes a
//! direct throughput gauge). A passive monitor cannot see individual requests,
//! so the rate is the derivative of the counters between two samples. A missing
//! counter yields `None` instead of an invented number.

use std::time::Instant;

const HISTORY_LEN: usize = 60;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TokenCounters {
    pub generated: Option<f64>,
    pub prompt: Option<f64>,
    pub gauge_rate: Option<f32>,
    pub running: Option<f64>,
    pub waiting: Option<f64>,
    pub kv_cache: Option<f32>,
}

impl TokenCounters {
    fn add_generated(&mut self, value: f64) {
        self.generated = Some(self.generated.unwrap_or(0.0) + value);
    }

    fn add_prompt(&mut self, value: f64) {
        self.prompt = Some(self.prompt.unwrap_or(0.0) + value);
    }

    fn add_running(&mut self, value: f64) {
        self.running = Some(self.running.unwrap_or(0.0) + value);
    }

    fn add_waiting(&mut self, value: f64) {
        self.waiting = Some(self.waiting.unwrap_or(0.0) + value);
    }
}

fn metric_value(raw: &str) -> Option<f64> {
    raw.split_whitespace()
        .next()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite())
}

/// Reads the token-related series out of a Prometheus exposition body.
pub fn parse_counters(text: &str) -> TokenCounters {
    let mut counters = TokenCounters::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let name = line
            .split_once('{')
            .map_or_else(
                || line.split_whitespace().next().unwrap_or(""),
                |(name, _)| name,
            )
            .trim();
        let rest = line
            .find('}')
            .map_or_else(|| &line[name.len()..], |end| &line[end + 1..]);
        let Some(value) = metric_value(rest) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower.contains("_seconds_total") || lower.ends_with("_count") {
            continue;
        }
        if lower.contains("generation_tokens_total")
            || lower.contains("tokens_predicted_total")
            || lower.contains("tokens_generated_total")
            || lower.ends_with("tokens_predicted")
            || lower.ends_with("tokens_generated")
        {
            counters.add_generated(value);
        } else if lower.contains("prompt_tokens_total") {
            counters.add_prompt(value);
        } else if lower.contains("gen_throughput")
            || lower.contains("generation_throughput")
            || lower.contains("tokens_per_second")
        {
            let rate = value as f32;
            counters.gauge_rate = Some(counters.gauge_rate.map_or(rate, |old| old.max(rate)));
        } else if lower.contains("num_requests_running")
            || lower.contains("requests_processing")
            || lower.contains("num_running_reqs")
        {
            counters.add_running(value);
        } else if lower.contains("num_requests_waiting")
            || lower.contains("requests_deferred")
            || lower.contains("num_queue_reqs")
        {
            counters.add_waiting(value);
        } else if lower.contains("kv_cache_usage_ratio") || lower.contains("gpu_cache_usage_perc") {
            counters.kv_cache = Some(
                counters
                    .kv_cache
                    .map_or(value as f32, |old| old.max(value as f32)),
            );
        }
    }
    counters
}

/// Keeps the previous counter sample and a 60-second rate history.
#[derive(Clone, Debug, Default)]
pub struct TokenRate {
    last: Option<(Instant, f64)>,
    last_sample: Option<Instant>,
    history: Vec<f32>,
}

impl TokenRate {
    /// Returns the current rate and appends one bucket to the sparkline history.
    pub fn update(&mut self, counters: &TokenCounters, now: Instant) -> Option<f32> {
        let mut rate = counters.gauge_rate;
        if let Some(generated) = counters.generated {
            if let Some((last_at, last_generated)) = self.last {
                let elapsed = now.saturating_duration_since(last_at).as_secs_f64();
                if elapsed >= 0.2 {
                    let delta = generated - last_generated;
                    if delta >= 0.0 && rate.is_none() {
                        rate = Some((delta / elapsed) as f32);
                    }
                    self.last = Some((now, generated));
                }
            } else {
                self.last = Some((now, generated));
            }
        }
        self.push(rate.unwrap_or(0.0), now);
        rate.filter(|value| value.is_finite() && *value >= 0.0)
    }

    fn push(&mut self, value: f32, now: Instant) {
        if let Some(previous) = self.last_sample {
            let gap = now.saturating_duration_since(previous).as_secs_f32();
            if gap > 2.5 && !self.history.is_empty() {
                self.history.push(0.0);
            }
        }
        self.last_sample = Some(now);
        self.history.push(value);
        if self.history.len() > HISTORY_LEN {
            let excess = self.history.len() - HISTORY_LEN;
            self.history.drain(..excess);
        }
    }

    pub fn history(&self) -> &[f32] {
        &self.history
    }

    /// Seeds the sparkline from a runtime's own history when Velt starts.
    pub fn seed_history(&mut self, values: &[f32]) {
        if !self.history.is_empty() || values.is_empty() {
            return;
        }
        let start = values.len().saturating_sub(HISTORY_LEN);
        self.history.extend(
            values[start..]
                .iter()
                .copied()
                .filter(|value| value.is_finite()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const VLLM: &str = r#"
# HELP vllm:generation_tokens_total Generation tokens processed.
# TYPE vllm:generation_tokens_total counter
vllm:generation_tokens_total{model_name="qwen"} 1200.0
vllm:prompt_tokens_total{model_name="qwen"} 300.0
vllm:num_requests_running{model_name="qwen"} 2.0
vllm:num_requests_waiting{model_name="qwen"} 1.0
vllm:gpu_cache_usage_perc{model_name="qwen"} 0.42
"#;

    const LLAMACPP: &str = r#"
llamacpp:tokens_predicted_total 500
llamacpp:tokens_predicted_seconds_total 20
llamacpp:requests_processing 1
llamacpp:kv_cache_usage_ratio 0.31
"#;

    #[test]
    fn parses_vllm_series() {
        let counters = parse_counters(VLLM);
        assert_eq!(counters.generated, Some(1200.0));
        assert_eq!(counters.prompt, Some(300.0));
        assert_eq!(counters.running, Some(2.0));
        assert_eq!(counters.waiting, Some(1.0));
        assert_eq!(counters.kv_cache, Some(0.42));
        assert!(counters.gauge_rate.is_none());
    }

    #[test]
    fn parses_llamacpp_series_without_mixing_seconds() {
        let counters = parse_counters(LLAMACPP);
        assert_eq!(counters.generated, Some(500.0));
        assert_eq!(counters.running, Some(1.0));
        assert_eq!(counters.kv_cache, Some(0.31));
    }

    #[test]
    fn computes_derivative_between_samples() {
        let mut rate = TokenRate::default();
        let first = parse_counters(VLLM);
        let start = Instant::now();
        assert_eq!(rate.update(&first, start), None);
        let second = parse_counters(&VLLM.replace("1200.0", "1260.0"));
        let value = rate
            .update(&second, start + Duration::from_secs(2))
            .expect("rate after second sample");
        assert!((value - 30.0).abs() < 0.5, "unexpected rate {value}");
        assert_eq!(rate.history().len(), 2);
    }

    #[test]
    fn gauge_wins_over_counter_derivative() {
        let mut rate = TokenRate::default();
        let mut counters = parse_counters(VLLM);
        counters.gauge_rate = Some(12.5);
        let now = Instant::now();
        rate.update(&counters, now);
        assert_eq!(
            rate.update(&counters, now + Duration::from_secs(2)),
            Some(12.5)
        );
    }
}
