//! Performance tab: CPU, memory, disk, network, and GPU telemetry views.

use crate::painter::{ChartColors, FontStyle, Rect, TextAlign};
use crate::theme::MetricKind;
use crate::*;
use velt_state::AppState;

const GPU_HISTORY_LABEL: &str = "60 秒内 GPU 最忙引擎利用率";

fn port_metric(status: velt_core::SampleStatus, count: usize) -> String {
    match status {
        velt_core::SampleStatus::Ready => fmt_count(count, " 个"),
        velt_core::SampleStatus::NotRequested => "未采集".to_owned(),
        velt_core::SampleStatus::Unavailable => "采集失败".to_owned(),
    }
}

fn missing_network(state: &AppState) -> Option<&'static str> {
    use velt_core::NetworkAvailability::*;
    let Some(snapshot) = &state.latest else {
        return Some("待采样");
    };
    match snapshot
        .summary
        .network_availability_for(state.selected_net_adapter)
    {
        Unavailable => Some("采集失败"),
        WarmingUp => Some("待采样"),
        Disconnected => Some("已断开"),
        Ready => None,
    }
}

#[test]
fn telemetry_review_distinguishes_port_zero_and_missing() {
    use velt_core::SampleStatus::*;
    assert_eq!(port_metric(Ready, 0), "0 个");
    assert_eq!(port_metric(NotRequested, 0), "未采集");
    assert_eq!(port_metric(Unavailable, 0), "采集失败");
    assert!(GPU_HISTORY_LABEL.contains("最忙引擎"));
}

fn write_compressed_memory_value(
    out: &mut String,
    telemetry_pending: bool,
    compressed_bytes: Option<u64>,
    byte_unit: velt_core::ByteUnit,
) {
    if telemetry_pending {
        out.push('—');
    } else if let Some(bytes) = compressed_bytes {
        write_mem_unit(out, bytes, byte_unit);
    } else {
        out.push_str("未启用");
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MemoryCompositionLayout {
    pub(crate) active_used_bytes: u64,
    pub(crate) compressed_bytes: u64,
    pub(crate) cache_bytes: u64,
    pub(crate) avail_bytes: u64,
    pub(crate) active_used_ratio: f32,
    pub(crate) compressed_ratio: f32,
    pub(crate) cache_ratio: f32,
}

pub(crate) fn compute_memory_composition(
    total_bytes: u64,
    used_bytes: u64,
    compressed_bytes: u64,
    cache_bytes: u64,
) -> MemoryCompositionLayout {
    if total_bytes == 0 {
        return MemoryCompositionLayout {
            active_used_bytes: 0,
            compressed_bytes: 0,
            cache_bytes: 0,
            avail_bytes: 0,
            active_used_ratio: 0.0,
            compressed_ratio: 0.0,
            cache_ratio: 0.0,
        };
    }
    let used = used_bytes.min(total_bytes);
    let compressed = compressed_bytes.min(used);
    let active_used = used.saturating_sub(compressed);
    let avail = total_bytes.saturating_sub(used);
    // Clamp standby/system cache to available bytes so segments never exceed total memory.
    let cache = cache_bytes.min(total_bytes);
    let cache_in_avail = cache.min(avail);
    let total_f = total_bytes as f32;
    let active_used_ratio = (active_used as f32 / total_f).clamp(0.0, 1.0);
    let compressed_ratio = (compressed as f32 / total_f).clamp(0.0, 1.0 - active_used_ratio);
    let cache_ratio = (cache_in_avail as f32 / total_f)
        .clamp(0.0, (1.0 - active_used_ratio - compressed_ratio).max(0.0));
    MemoryCompositionLayout {
        active_used_bytes: active_used,
        compressed_bytes: compressed,
        cache_bytes: cache,
        avail_bytes: avail,
        active_used_ratio,
        compressed_ratio,
        cache_ratio,
    }
}

fn memory_bar_segments(bar: Rect, ratios: [f32; 3]) -> [Rect; 3] {
    let mut ratio = 0.0_f32;
    let mut end = 0.0_f32;
    let mut has_prev = false;
    ratios.map(|part| {
        let start = end;
        ratio = (ratio + part.max(0.0)).min(1.0);
        end = (bar.w * ratio).round().min(bar.w);
        let raw_w = (end - start).max(0.0);
        let gap = if has_prev && raw_w > 0.0 {
            raw_w.min(2.0)
        } else {
            0.0
        };
        let w = (raw_w - gap).max(0.0);
        if raw_w > 0.0 {
            has_prev = true;
        }
        Rect::new(bar.x + start + gap, bar.y, w, bar.h)
    })
}

/// Shared geometry for painting and hover hits; gaps are not interactive.
#[derive(Default)]
pub(crate) struct CpuGrid {
    rect: Rect,
    cols: usize,
    rows: usize,
    count: usize,
}

impl CpuGrid {
    fn new(rect: Rect, count: usize) -> Self {
        let mut cols = 1;
        let mut best = f32::MAX;
        let max_cols = if rect.w >= rect.h && count <= 16 {
            count.min(4)
        } else {
            count
        };
        for candidate in 1..=max_cols {
            let rows = count.div_ceil(candidate);
            let aspect = rect.w.max(1.0) * rows as f32 / (rect.h.max(1.0) * candidate as f32 * 1.6);
            let score = aspect + aspect.recip() - 2.0
                + (candidate * rows - count) as f32 / count as f32 * 3.0;
            if score < best {
                best = score;
                cols = candidate;
            }
        }
        Self {
            rect,
            cols,
            rows: count.div_ceil(cols).max(1),
            count,
        }
    }

    #[inline(never)]
    fn cell(&self, index: usize) -> Rect {
        let w = self.rect.w / self.cols as f32;
        let h = self.rect.h / self.rows as f32;
        let gap = 6.0_f32.min(w.min(h) * 0.15);
        Rect::new(
            self.rect.x + (index % self.cols) as f32 * w,
            self.rect.y + (index / self.cols) as f32 * h,
            (w - gap).max(0.0),
            (h - gap).max(0.0),
        )
    }

    #[inline(never)]
    pub(crate) fn hit(&self, x: f32, y: f32) -> Option<usize> {
        if self.count == 0 || !self.rect.contains(x, y) {
            return None;
        }
        let col = ((x - self.rect.x) / self.rect.w * self.cols as f32) as usize;
        let row = ((y - self.rect.y) / self.rect.h * self.rows as f32) as usize;
        let index = row * self.cols + col;
        (col < self.cols && index < self.count && self.cell(index).contains(x, y)).then_some(index)
    }
}

fn cpu_isa_label() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx512f") {
            "x86_64 · AVX-512 · AVX2"
        } else if std::arch::is_x86_feature_detected!("avx2") {
            "x86_64 · AVX2 · SSE4.2"
        } else {
            "x86_64 · SSE4.2"
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        "ARM64 · NEON"
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        "x86"
    }
}

#[inline(never)]
fn fmt_pct0(v: f64) -> String {
    format!("{:.0}%", Fixed::new(v))
}

#[inline(never)]
fn fmt_pct1(v: f64) -> String {
    format!("{:.1}%", Fixed::new(v))
}

#[inline(never)]
fn fmt_mem_pair(a: u64, b: u64, unit: ByteUnit) -> String {
    let mut s = format_mem_unit(a, unit);
    s.push_str(" / ");
    write_mem_unit(&mut s, b, unit);
    s
}

#[inline(never)]
fn fmt_prefixed(prefix: &str, name: &str) -> String {
    let mut s = String::with_capacity(prefix.len() + name.len());
    s.push_str(prefix);
    s.push_str(name);
    s
}

#[inline(never)]
fn fmt_count(n: usize, suffix: &str) -> String {
    let mut s = String::new();
    let _ = write!(s, "{n}{suffix}");
    s
}

#[inline(never)]
fn empty_stats(labels: [&'static str; 4]) -> [(&'static str, String); 4] {
    [
        (labels[0], "—".to_owned()),
        (labels[1], "—".to_owned()),
        (labels[2], "—".to_owned()),
        (labels[3], "—".to_owned()),
    ]
}

impl VeltUi {
    #[inline(never)]
    fn draw_perf_heading(&self, r: Rect, title: &str, subtitle: &str, value: &str, value_w: f32) {
        let t = self.theme;
        let title_w = (r.w - value_w - 16.0).max(0.0);
        self.painter.draw_text(
            title,
            Rect::new(r.x, r.y + 20.0, title_w, 24.0),
            FontStyle::Brand,
            TextAlign::Left,
            &t.text_1,
        );
        self.painter.draw_text(
            subtitle,
            Rect::new(r.x, r.y + 44.0, title_w, 16.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );
        self.painter.draw_text(
            value,
            Rect::new(r.x + r.w - value_w, r.y + 18.0, value_w, 28.0),
            FontStyle::KpiValue,
            TextAlign::Right,
            &t.text_1,
        );
    }

    #[inline(never)]
    fn draw_selector_pill(&mut self, rect: Rect, label: &str, active: bool, action: UiAction) {
        let t = self.theme;
        let hovered = !self.any_overlay_open() && rect.contains(self.hover_pos.0, self.hover_pos.1);
        if active {
            self.painter
                .fill_rounded_rect_gradient(rect, 6.0, &t.accent_fill_a, &t.accent_fill_b);
        } else {
            widgets::draw_card_frame(
                &self.painter,
                rect,
                6.0,
                if hovered { t.hover } else { t.surface },
                if hovered { t.border_strong } else { t.border },
            );
        }
        self.painter.draw_text(
            label,
            Rect::new(rect.x + 8.0, rect.y, (rect.w - 16.0).max(12.0), rect.h),
            FontStyle::Small,
            TextAlign::Center,
            &if active { t.accent_ink } else { t.text_2 },
        );
        self.push_hit(rect, action);
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn draw_selector_pill_auto(
        &mut self,
        pill_x: &mut f32,
        y: f32,
        limit: f32,
        label: &str,
        min_w: f32,
        max_w: f32,
        active: bool,
        action: UiAction,
    ) -> bool {
        let w =
            (self.painter.measure_text_width(label, FontStyle::Small) + 20.0).clamp(min_w, max_w);
        if *pill_x + w > limit {
            return false;
        }
        self.draw_selector_pill(Rect::new(*pill_x, y, w, 28.0), label, active, action);
        *pill_x += w + 6.0;
        true
    }

    #[inline(never)]
    fn draw_cpu_graphs(&mut self, chart: Rect, state: &AppState) {
        let t = self.theme;
        let cores = &state.per_core_cpu_history;
        let sel = if cores.is_empty() {
            0
        } else {
            self.selected_cpu_core.min(cores.len() - 1)
        };
        let hdr_left = if cores.is_empty() {
            "逻辑处理器 · 待采样"
        } else {
            format_text(
                &mut self.fmt_buf,
                format_args!(
                    "{} 逻辑处理器实时负载矩阵（点击任意核心查看详情）",
                    cores.len()
                ),
            )
        };
        self.painter.draw_text(
            hdr_left,
            Rect::new(
                chart.x + 14.0,
                chart.y + 10.0,
                (chart.w - 160.0).max(60.0),
                18.0,
            ),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_2,
        );
        if !cores.is_empty() {
            let sel_txt = format_text(
                &mut self.fmt_buf,
                format_args!("已选中 CPU {sel} · {:.0}%", Fixed::new(cores[sel].latest())),
            );
            self.painter.draw_text(
                sel_txt,
                Rect::new(chart.x + chart.w - 150.0, chart.y + 10.0, 136.0, 18.0),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_1,
            );
        }
        self.cpu_grid = CpuGrid::new(
            Rect::new(
                chart.x + 14.0,
                chart.y + 30.0,
                (chart.w - 22.0).max(0.0),
                (chart.h - 40.0).max(0.0),
            ),
            cores.len(),
        );
        let stroke = t.metric_color(MetricKind::Cpu);
        let fill = fade_color(stroke, 0.10);
        let transparent = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let mut values = [0.0; 60];
        let overlay = self.any_overlay_open();
        for (index, history) in cores.iter().enumerate() {
            let cell = self.cpu_grid.cell(index);
            let is_sel = index == sel;
            let hovered = !overlay && cell.contains(self.hover_pos.0, self.hover_pos.1);
            let bg = if is_sel {
                t.selected
            } else if hovered {
                t.hover
            } else {
                t.surface
            };
            let border = if is_sel {
                t.ink
            } else if hovered {
                t.border_strong
            } else {
                t.border
            };
            if is_sel {
                self.painter.fill_rounded_rect(cell, 7.0, &bg);
                self.painter.stroke_rounded_rect(cell, 7.0, 1.5, &border);
            } else {
                widgets::draw_card_frame(&self.painter, cell, 7.0, bg, border);
            }
            let lbl = format_text(&mut self.fmt_buf, format_args!("CPU {index}"));
            self.painter.draw_text(
                lbl,
                Rect::new(cell.x + 8.0, cell.y + 5.0, (cell.w * 0.55).max(32.0), 15.0),
                FontStyle::SmallMono,
                TextAlign::Left,
                &t.text_3,
            );
            let pct_lbl = format_text(
                &mut self.fmt_buf,
                format_args!("{:.0}%", Fixed::new(history.latest())),
            );
            self.painter.draw_text(
                pct_lbl,
                Rect::new(
                    cell.x + cell.w * 0.5,
                    cell.y + 5.0,
                    (cell.w * 0.5 - 8.0).max(24.0),
                    15.0,
                ),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_1,
            );
            let spark_r = Rect::new(
                cell.x + 6.0,
                cell.y + 22.0,
                (cell.w - 12.0).max(8.0),
                (cell.h - 27.0).max(8.0),
            );
            self.painter.draw_area_chart(
                index + 3,
                state.view_rev,
                spark_r,
                history.copy_values(&mut values),
                100.0,
                ChartColors {
                    stroke,
                    fill,
                    grid: transparent,
                },
            );
            self.push_hit(cell, UiAction::SelectCpuCore(index));
        }
        if cores.is_empty() {
            self.painter.draw_text(
                "等待处理器采样…",
                chart,
                FontStyle::Small,
                TextAlign::Center,
                &t.text_3,
            );
        }
    }

    #[inline(never)]
    pub(crate) fn draw_performance_tab(&mut self, r: Rect, state: &AppState) {
        let t = self.theme;
        let left_w = if self.perf_compact { 0.0 } else { 204.0 };
        let left_r = Rect::new(r.x, r.y, left_w, r.h);
        let right_r = Rect::new(r.x + left_w, r.y, (r.w - left_w).max(200.0), r.h);

        if !self.perf_compact {
            let div_x = (left_r.x + left_r.w).round() - 0.5;
            self.painter
                .draw_line(div_x, left_r.y, div_x, left_r.y + left_r.h, 1.0, &t.border);
        }

        let text_key = (
            state.view_rev,
            self.active_metric,
            self.history_window_7d,
            self.history_points.len(),
            self.sample_interval_ms,
            self.byte_unit,
        );
        let text_changed = self.perf_text_key != Some(text_key);
        if text_changed {
            let (cpu_v, cpu_sub, mem_v, mem_sub, dsk_v, net_v, net_sub, gpu_v, gpu_sub) =
                if let Some(snap) = &state.latest {
                    let s = &snap.summary;
                    let mem_pct = if s.memory_total_bytes == 0 {
                        0.0
                    } else {
                        s.memory_used_bytes as f64 / s.memory_total_bytes as f64 * 100.0
                    };
                    let gpu_v = if s.telemetry_pending {
                        "待采样".to_owned()
                    } else if s.gpu_name.is_empty() {
                        "—".to_owned()
                    } else {
                        fmt_pct0(s.gpu_utilization_percent as f64)
                    };
                    let gpu_sub = if s.telemetry_pending {
                        "初始化中".to_owned()
                    } else if s.gpu_name.is_empty() {
                        "无独立 GPU".to_owned()
                    } else {
                        s.gpu_name.clone()
                    };
                    (
                        s.cpu_rate()
                            .map_or_else(|| "待采样".to_owned(), |cpu| fmt_pct0(cpu as f64)),
                        format!(
                            "{:.2} GHz · {} 核",
                            Fixed::new(s.cpu_mhz as f64 / 1000.0),
                            s.logical_cpus
                        ),
                        fmt_pct0(mem_pct),
                        fmt_mem_pair(s.memory_used_bytes, s.memory_total_bytes, self.byte_unit),
                        if s.disk_throughput_available {
                            format_rate_unit(s.disk_total_bytes_per_sec, self.byte_unit)
                        } else {
                            "—".to_owned()
                        },
                        missing_network(state).map_or_else(
                            || {
                                format_rate_mbps(
                                    state
                                        .active_net_history()
                                        .map_or(0.0, |h| (h.rx.latest() + h.tx.latest()) as f64),
                                    self.byte_unit,
                                    1,
                                )
                            },
                            str::to_owned,
                        ),
                        if let Some(adapter) = state.active_net_adapter() {
                            adapter.name.clone()
                        } else if state.selected_net_adapter.is_some() {
                            "所选网卡已断开".to_owned()
                        } else {
                            "全部活动网卡".to_owned()
                        },
                        gpu_v,
                        gpu_sub,
                    )
                } else {
                    (
                        "—".to_owned(),
                        "—".to_owned(),
                        "—".to_owned(),
                        "—".to_owned(),
                        "—".to_owned(),
                        "—".to_owned(),
                        "—".to_owned(),
                        "—".to_owned(),
                        "—".to_owned(),
                    )
                };

            let card_count = 5;
            self.perf_cards = Some((
                [
                    (PerfMetric::Cpu, "CPU", cpu_v, cpu_sub),
                    (PerfMetric::Memory, "内存", mem_v, mem_sub),
                    (PerfMetric::Disk, "磁盘", dsk_v, "物理磁盘总吞吐".to_owned()),
                    (PerfMetric::Network, "网络", net_v, net_sub),
                    (PerfMetric::Gpu, "GPU", gpu_v, gpu_sub),
                ],
                card_count,
            ));
        }
        let Some((cards, card_count)) = self.perf_cards.take() else {
            return;
        };
        if !self.perf_compact {
            let mut spark_buf = [0.0f32; 60];
            self.painter.draw_text(
                "硬件资源",
                Rect::new(left_r.x + 16.0, left_r.y + 10.0, left_w - 32.0, 14.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            let nav_r = Rect::new(
                left_r.x,
                left_r.y + 28.0,
                left_r.w,
                (left_r.h - 36.0).max(0.0),
            );
            self.perf_nav_scroll.viewport = nav_r;
            self.perf_nav_scroll.content_h = (card_count - 1) as f32 * 70.0 + 26.0 + 50.0;
            self.perf_nav_scroll
                .clamp(nav_r.h, self.perf_nav_scroll.content_h);
            let nav_hit_start = self.hit_regions.len();
            let nav_clip = self.painter.push_clip(nav_r);
            let mut cy = nav_r.y - self.perf_nav_scroll.offset;
            for (metric, title, val, sub) in &cards[..card_count] {
                if *metric == PerfMetric::History {
                    let sep_y = (cy + 2.0).round() + 0.5;
                    self.painter.draw_line(
                        left_r.x + 16.0,
                        sep_y,
                        left_r.x + left_w - 16.0,
                        sep_y,
                        1.0,
                        &t.border,
                    );
                    self.painter.draw_text(
                        "历史记录",
                        Rect::new(left_r.x + 16.0, cy + 8.0, left_w - 32.0, 14.0),
                        FontStyle::Small,
                        TextAlign::Left,
                        &t.text_3,
                    );
                    cy += 26.0;
                }
                let card_h = if *metric == PerfMetric::History {
                    50.0
                } else {
                    64.0
                };
                let cr = Rect::new(left_r.x + 12.0, cy, left_w - 24.0, card_h);
                let active = self.active_metric == *metric;
                let hovered = !self.any_overlay_open()
                    && !self.col_menu_open
                    && nav_r.contains(self.hover_pos.0, self.hover_pos.1)
                    && cr.contains(self.hover_pos.0, self.hover_pos.1);
                let mkind = match metric {
                    PerfMetric::Cpu => MetricKind::Cpu,
                    PerfMetric::Memory => MetricKind::Memory,
                    PerfMetric::Disk => MetricKind::Disk,
                    PerfMetric::Network => MetricKind::Network,
                    PerfMetric::Gpu => MetricKind::Gpu,
                    PerfMetric::Npu => MetricKind::Npu,
                    PerfMetric::History => MetricKind::History,
                };
                let metric_col = t.metric_color(mkind);
                if active {
                    let soft_a = 0.13;
                    self.painter
                        .fill_rounded_rect(cr, 9.0, &fade_color(metric_col, soft_a));
                    self.painter
                        .stroke_rounded_rect(cr, 9.0, 1.5, &fade_color(metric_col, 0.55));
                    self.painter.fill_circle(
                        cr.x + 12.0,
                        cr.y + 16.0,
                        6.0,
                        &fade_color(metric_col, 0.22),
                    );
                    self.painter
                        .fill_circle(cr.x + 12.0, cr.y + 16.0, 3.5, &metric_col);
                } else {
                    self.painter.fill_rounded_rect(
                        cr,
                        9.0,
                        &if hovered { t.hover } else { t.panel },
                    );
                    self.painter.stroke_rounded_rect(cr, 9.0, 1.0, &t.border);
                    self.painter
                        .fill_circle(cr.x + 12.0, cr.y + 16.0, 2.8, &t.text_3);
                }
                self.painter.draw_text(
                    title,
                    Rect::new(cr.x + 21.0, cr.y + 6.0, 62.0, 20.0),
                    if active {
                        FontStyle::BodyMedium
                    } else {
                        FontStyle::Body
                    },
                    TextAlign::Left,
                    &if active { metric_col } else { t.text_2 },
                );
                self.painter.draw_text(
                    val,
                    Rect::new(cr.x + 76.0, cr.y + 6.0, cr.w - 88.0, 20.0),
                    FontStyle::SmallMono,
                    TextAlign::Right,
                    &if active { metric_col } else { t.text_2 },
                );
                self.painter.draw_text(
                    sub,
                    Rect::new(cr.x + 12.0, cr.y + 26.0, cr.w - 24.0, 15.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
                if *metric != PerfMetric::History {
                    let (vals, max_v) = match metric {
                        PerfMetric::Cpu => (state.cpu_history.copy_values(&mut spark_buf), 100.0),
                        PerfMetric::Memory => {
                            (state.mem_history.copy_values(&mut spark_buf), 100.0)
                        }
                        PerfMetric::Disk => (state.disk_history.copy_values(&mut spark_buf), 50.0),
                        PerfMetric::Network => {
                            let values = if let Some(history) = state.active_net_history() {
                                let mut tx = [0.0; 60];
                                let len = history.rx.copy_values(&mut spark_buf).len();
                                for (rx, tx) in
                                    spark_buf.iter_mut().zip(history.tx.copy_values(&mut tx))
                                {
                                    *rx += tx;
                                }
                                &spark_buf[..len]
                            } else {
                                &[][..]
                            };
                            let peak = values.iter().copied().fold(0.0_f32, f32::max);
                            (values, network_chart_max(peak))
                        }
                        PerfMetric::Gpu => (state.gpu_history.copy_values(&mut spark_buf), 100.0),
                        PerfMetric::Npu => (state.cpu_history.copy_values(&mut spark_buf), 100.0),
                        PerfMetric::History => (&[][..], 100.0),
                    };
                    let tail = if vals.len() > 20 {
                        &vals[vals.len() - 20..]
                    } else {
                        vals
                    };
                    self.painter.draw_sparkline(
                        Rect::new(cr.x + 12.0, cr.y + 45.0, cr.w - 24.0, 13.0),
                        tail,
                        max_v,
                        1.4,
                        t.metric_color(mkind),
                    );
                }
                self.push_hit(cr, UiAction::SelectMetric(*metric));
                cy += card_h + 6.0;
            }

            drop(nav_clip);
            self.clip_regions_since(
                nav_hit_start,
                self.dbl_regions.len(),
                self.rclick_regions.len(),
                nav_r,
            );
            self.perf_nav_scroll.thumb = Rect::default();
            self.perf_nav_scroll
                .draw_scrollbar(&self.painter, t, self.hover_pos);
        }
        self.perf_cards = Some((cards, card_count));
        let px = right_r.x + 26.0;
        let pw = (right_r.w - 52.0).max(120.0);
        let cpu_controls_wrap = self.active_metric == PerfMetric::Cpu && pw < 360.0;
        if self.active_metric == PerfMetric::History {
            self.perf_text_key = Some(text_key);
            self.draw_history_panel(right_r, px, pw, state);
            return;
        }
        if text_changed {
            let mut series_buf = [0.0; 60];
            let (title, big_val, _, max_val, stats) = match self.active_metric {
                PerfMetric::Cpu => {
                    let vals = state.cpu_history.copy_values(&mut series_buf);
                    let s = state.latest.as_ref().map(|x| &x.summary);
                    let title = s
                        .map(|x| {
                            let count = (x.logical_cpus as usize).max(x.per_core_cpu.len());
                            if count > 0 {
                                format!("{} · {count} 逻辑核心", x.cpu_name)
                            } else {
                                x.cpu_name.clone()
                            }
                        })
                        .unwrap_or_else(|| "正在采集处理器信息...".to_owned());
                    let big = s
                        .and_then(|x| x.cpu_rate())
                        .map(|cpu| fmt_pct1(cpu as f64))
                        .unwrap_or_else(|| "待采样".to_owned());
                    let stats = if let Some(x) = s {
                        [
                            (
                                "当前估算频率",
                                format!("{:.2} GHz", Fixed::new(x.cpu_mhz as f64 / 1000.0)),
                            ),
                            (
                                "进程 / 线程",
                                format!("{} / {}", x.process_count, x.thread_count),
                            ),
                            ("句柄总数", fmt_count(x.handle_count as usize, "")),
                            ("正常运行时间", format_uptime(x.uptime_secs)),
                        ]
                    } else {
                        empty_stats(["当前估算频率", "进程 / 线程", "句柄总数", "正常运行时间"])
                    };
                    (title, big, vals, 100.0, stats)
                }
                PerfMetric::Memory => {
                    let vals = state.mem_history.copy_values(&mut series_buf);
                    let s = state.latest.as_ref().map(|x| &x.summary);
                    let title = s
                        .map(|x| {
                            format!(
                                "内存 · {:.2} GB",
                                Fixed::new(
                                    x.memory_total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
                                )
                            )
                        })
                        .unwrap_or_else(|| "内存".to_owned());
                    let big = fmt_pct1(state.mem_history.latest() as f64);
                    let pool_str = if self.memory_overview.kernel_paged_bytes > 0
                        || self.memory_overview.kernel_nonpaged_bytes > 0
                    {
                        fmt_mem_pair(
                            self.memory_overview.kernel_paged_bytes,
                            self.memory_overview.kernel_nonpaged_bytes,
                            self.byte_unit,
                        )
                    } else {
                        "—".to_owned()
                    };
                    let stats = if let Some(x) = s {
                        [
                            (
                                "使用中",
                                format_mem_unit(x.memory_used_bytes, self.byte_unit),
                            ),
                            (
                                "可用内存",
                                format_mem_unit(
                                    x.memory_total_bytes.saturating_sub(x.memory_used_bytes),
                                    self.byte_unit,
                                ),
                            ),
                            (
                                "已提交",
                                fmt_mem_pair(
                                    x.memory_committed_bytes,
                                    x.memory_commit_limit_bytes,
                                    self.byte_unit,
                                ),
                            ),
                            ("分页 / 非分页池", pool_str),
                        ]
                    } else {
                        empty_stats(["使用中", "可用内存", "已提交", "分页 / 非分页池"])
                    };
                    (title, big, vals, 100.0, stats)
                }
                PerfMetric::Disk => {
                    let vals = state.active_disk_history().copy_values(&mut series_buf);
                    let peak = vals.iter().copied().fold(1.0_f32, f32::max);
                    let s = state.latest.as_ref().map(|x| &x.summary);
                    let active_disk = s.and_then(|x| state.active_disk(x));
                    let big = if let Some(d) = active_disk {
                        if d.throughput_available {
                            format_rate_unit(
                                d.read_bytes_per_sec.saturating_add(d.write_bytes_per_sec),
                                self.byte_unit,
                            )
                        } else {
                            "—".to_owned()
                        }
                    } else if let Some(s) = s.filter(|s| s.disk_throughput_available) {
                        format_rate_unit(s.disk_total_bytes_per_sec, self.byte_unit)
                    } else {
                        "—".to_owned()
                    };
                    let title = if let Some(d) = active_disk {
                        fmt_prefixed("物理磁盘 · ", &d.instance)
                    } else {
                        "物理磁盘 · 全部磁盘总吞吐".to_owned()
                    };
                    let stats = if let Some(d) = active_disk {
                        [
                            (
                                "活动时间",
                                if d.active_available {
                                    fmt_pct1(d.active_percent as f64)
                                } else {
                                    "—".to_owned()
                                },
                            ),
                            (
                                "读取速率",
                                if d.throughput_available {
                                    format_rate_unit(d.read_bytes_per_sec, self.byte_unit)
                                } else {
                                    "—".to_owned()
                                },
                            ),
                            (
                                "写入速率",
                                if d.throughput_available {
                                    format_rate_unit(d.write_bytes_per_sec, self.byte_unit)
                                } else {
                                    "—".to_owned()
                                },
                            ),
                            ("总吞吐", big.clone()),
                        ]
                    } else if let Some(x) = s {
                        let (read_sum, write_sum) = x.disks.iter().fold((0u64, 0u64), |acc, d| {
                            (
                                acc.0.saturating_add(d.read_bytes_per_sec),
                                acc.1.saturating_add(d.write_bytes_per_sec),
                            )
                        });
                        let read_str = if !x.disk_throughput_available {
                            "—".to_owned()
                        } else {
                            format_rate_unit(read_sum, self.byte_unit)
                        };
                        let write_str = if !x.disk_throughput_available {
                            "—".to_owned()
                        } else {
                            format_rate_unit(write_sum, self.byte_unit)
                        };
                        [
                            (
                                "活动时间",
                                if !x.disk_active_available {
                                    "—".to_owned()
                                } else {
                                    fmt_pct1(x.disk_active_percent as f64)
                                },
                            ),
                            ("读取速率", read_str),
                            ("写入速率", write_str),
                            ("总吞吐", big.clone()),
                        ]
                    } else {
                        empty_stats(["活动时间", "读取速率", "写入速率", "总吞吐"])
                    };
                    (title, big, vals, (peak * 1.2).max(4.0), stats)
                }
                PerfMetric::Network => {
                    let history = state.active_net_history();
                    let vals = history.map_or(&[][..], |h| h.rx.copy_values(&mut series_buf));
                    let mut tx_buf = [0.0; 60];
                    let tx = history.map_or(&[][..], |h| h.tx.copy_values(&mut tx_buf));
                    let peak = vals.iter().chain(tx).copied().fold(0.0_f32, f32::max);
                    let s = state.latest.as_ref().map(|x| &x.summary);
                    let adapter = state.active_net_adapter();
                    let title = if let Some(a) = adapter {
                        fmt_prefixed("网络 · ", &a.name)
                    } else if state.selected_net_adapter.is_some() {
                        "网络 · 所选网卡已断开".to_owned()
                    } else {
                        "网络 · 全部活动适配器".to_owned()
                    };
                    let rx_latest = history.map_or(0.0, |h| h.rx.latest());
                    let tx_latest = history.map_or(0.0, |h| h.tx.latest());
                    let missing = missing_network(state);
                    let big = missing.map_or_else(
                        || format_rate_mbps((rx_latest + tx_latest) as f64, self.byte_unit, 1),
                        str::to_owned,
                    );
                    let port_cnt = state.latest.as_ref().map_or(0, |snap| snap.ports.len());
                    let stats = if let Some(x) = s {
                        let link_bps = adapter
                            .map(|a| a.link_speed_bps)
                            .unwrap_or(x.net_link_speed_bps);
                        [
                            (
                                "下载速率 (↓)",
                                missing.map_or_else(
                                    || format_rate_mbps(rx_latest as f64, self.byte_unit, 2),
                                    str::to_owned,
                                ),
                            ),
                            (
                                "上传速率 (↑)",
                                missing.map_or_else(
                                    || format_rate_mbps(tx_latest as f64, self.byte_unit, 2),
                                    str::to_owned,
                                ),
                            ),
                            (
                                "链接速度",
                                missing.map_or_else(|| format_link_speed(link_bps), str::to_owned),
                            ),
                            ("本机监听端点", port_metric(x.port_status, port_cnt)),
                        ]
                    } else {
                        empty_stats(["下载速率 (↓)", "上传速率 (↑)", "链接速度", "本机监听端点"])
                    };
                    (title, big, vals, network_chart_max(peak), stats)
                }
                PerfMetric::Gpu => {
                    let vals = state.active_gpu_history().copy_values(&mut series_buf);
                    let s = state.latest.as_ref().map(|x| &x.summary);
                    let active_gpu = s.and_then(|x| state.active_gpu(x));
                    let gpu_idx = active_gpu
                        .and_then(|g| {
                            s.and_then(|x| x.gpus.iter().position(|item| item.luid == g.luid))
                        })
                        .unwrap_or(0);
                    let title = if let Some(g) = active_gpu {
                        format!("GPU {gpu_idx} · {}", g.name)
                    } else if let Some(x) = s
                        && !x.gpu_name.is_empty()
                    {
                        fmt_prefixed("GPU 0 · ", &x.gpu_name)
                    } else {
                        "GPU · 未检测到独立适配器".to_owned()
                    };
                    let big = if s.is_some_and(|x| x.telemetry_pending) {
                        "待采样".to_owned()
                    } else if let Some(g) = active_gpu {
                        fmt_pct1(g.utilization_percent as f64)
                    } else if let Some(x) = s
                        && !x.gpu_name.is_empty()
                    {
                        fmt_pct1(x.gpu_utilization_percent as f64)
                    } else {
                        "—".to_owned()
                    };
                    let stats = if let Some(g) = active_gpu {
                        let vram_str = if g.vram_total_bytes > 0 {
                            fmt_mem_pair(g.vram_used_bytes, g.vram_total_bytes, self.byte_unit)
                        } else {
                            format_mem_unit(g.vram_used_bytes, self.byte_unit)
                        };
                        let shared_str = format_mem_unit(g.shared_vram_used_bytes, self.byte_unit);
                        let temp_str = match (g.temp_celsius, g.power_watts) {
                            (Some(temp), Some(w)) => {
                                format!("{temp}°C · {w:.0}W", w = Fixed::new(w))
                            }
                            (Some(temp), None) => format!("{temp}°C"),
                            (None, Some(w)) => format!("{w:.0}W", w = Fixed::new(w)),
                            (None, None) => "—".to_owned(),
                        };
                        let engine_peak = g
                            .engine_3d
                            .max(g.engine_copy)
                            .max(g.engine_video_encode)
                            .max(g.engine_video_decode);
                        [
                            ("专用显存", vram_str),
                            ("共享显存", shared_str),
                            ("核心温度", temp_str),
                            ("引擎峰值", fmt_pct1(engine_peak as f64)),
                        ]
                    } else if let Some(x) = s {
                        let vram_str = if x.gpu_vram_total_bytes > 0 {
                            fmt_mem_pair(
                                x.gpu_vram_used_bytes,
                                x.gpu_vram_total_bytes,
                                self.byte_unit,
                            )
                        } else {
                            "—".to_owned()
                        };
                        [
                            ("专用显存", vram_str),
                            (
                                "共享显存",
                                format_mem_unit(x.gpu_shared_vram_used_bytes, self.byte_unit),
                            ),
                            ("核心温度", "—".to_owned()),
                            ("引擎峰值", big.clone()),
                        ]
                    } else {
                        empty_stats(["专用显存", "共享显存", "核心温度", "引擎峰值"])
                    };
                    (title, big, vals, 100.0, stats)
                }
                PerfMetric::Npu => {
                    let vals = state.cpu_history.copy_values(&mut series_buf);
                    (
                        "NPU".to_owned(),
                        "—".to_owned(),
                        vals,
                        100.0,
                        empty_stats(["当前利用率", "60s 峰值", "60s 均值", "设备数量"]),
                    )
                }
                PerfMetric::History => unreachable!(),
            };

            self.perf_text = Some((title, big_val, max_val, stats));
            self.perf_text_key = Some(text_key);
        }
        let Some((title, big_val, max_val, stats)) = self.perf_text.take() else {
            return;
        };
        let mut series_buf = [0.0; 60];
        let series = match self.active_metric {
            PerfMetric::Cpu => state.cpu_history.copy_values(&mut series_buf),
            PerfMetric::Memory => state.mem_history.copy_values(&mut series_buf),
            PerfMetric::Disk => state.active_disk_history().copy_values(&mut series_buf),
            PerfMetric::Network => state
                .active_net_history()
                .map_or(&[][..], |h| h.rx.copy_values(&mut series_buf)),
            PerfMetric::Npu => state.cpu_history.copy_values(&mut series_buf),
            _ => state.active_gpu_history().copy_values(&mut series_buf),
        };
        let _ = cpu_controls_wrap;
        let chart_y = if self.perf_compact {
            self.draw_perf_heading(
                Rect::new(px, right_r.y, pw, 64.0),
                &title,
                "最近 60 秒",
                &big_val,
                144.0,
            );
            right_r.y + 78.0
        } else {
            match self.active_metric {
                PerfMetric::Cpu => {
                    let s = state.latest.as_ref().map(|x| &x.summary);
                    let logical =
                        s.map_or(0, |x| (x.logical_cpus as usize).max(x.per_core_cpu.len()));
                    let cpu_title = s
                        .map(|x| x.cpu_name.as_str())
                        .filter(|n| !n.is_empty())
                        .unwrap_or(title.as_str());
                    let mut sub_buf = std::mem::take(&mut self.label_buf);
                    let cpu_sub = if crate::i18n::language() == crate::i18n::Language::En {
                        format_text(
                            &mut sub_buf,
                            format_args!(
                                "{logical} logical processors · 60 s live · includes turbo scaling"
                            ),
                        )
                    } else {
                        format_text(
                            &mut sub_buf,
                            format_args!("{logical} 逻辑处理器 · 60 秒实时采样 · 计入睿频频率缩放"),
                        )
                    };
                    self.draw_perf_heading(
                        Rect::new(px, right_r.y, pw, 64.0),
                        cpu_title,
                        cpu_sub,
                        &big_val,
                        120.0,
                    );
                    self.label_buf = sub_buf;
                    let seg1_w = 82.0;
                    let seg2_w = 112.0;
                    let track_w = seg1_w + seg2_w + 8.0;
                    let track_r = Rect::new(px, right_r.y + 74.0, track_w, 28.0);
                    let mut seg_buf = std::mem::take(&mut self.fmt_buf);
                    let seg2_lbl = if crate::i18n::language() == crate::i18n::Language::En {
                        format_text(&mut seg_buf, format_args!("Logical processors ({logical})"))
                    } else {
                        format_text(&mut seg_buf, format_args!("逻辑处理器 ({logical})"))
                    };
                    self.draw_segmented_two(
                        track_r,
                        seg1_w,
                        "总体利用率",
                        seg2_lbl,
                        !self.cpu_grid_mode,
                        self.cpu_seg_x,
                        UiAction::SetCpuGrid(false),
                        UiAction::SetCpuGrid(true),
                    );
                    self.fmt_buf = seg_buf;
                    let meta_x = track_r.x + track_r.w + 12.0;
                    let meta_w = (px + pw - meta_x).max(0.0);
                    if meta_w >= 140.0 {
                        let ghz = s.map_or(0.0, |x| x.cpu_mhz as f64 / 1000.0);
                        let meta_txt = format_text(
                            &mut self.fmt_buf,
                            format_args!("估算 {:.2} GHz · {}", Fixed::new(ghz), cpu_isa_label()),
                        );
                        self.painter.draw_text(
                            meta_txt,
                            Rect::new(meta_x, track_r.y, meta_w, track_r.h),
                            FontStyle::SmallMono,
                            TextAlign::Right,
                            &t.text_3,
                        );
                    }
                    right_r.y + 112.0
                }
                PerfMetric::Memory => {
                    let s = state.latest.as_ref().map(|x| &x.summary);
                    let commit_lim = s.map_or(0, |x| x.memory_commit_limit_bytes);
                    self.label_buf.clear();
                    self.label_buf.push_str("60 秒物理内存实时采样");
                    if commit_lim > 0 {
                        self.label_buf.push_str(" · 提交上限 ");
                        write_mem_unit(&mut self.label_buf, commit_lim, self.byte_unit);
                    }
                    self.draw_perf_heading(
                        Rect::new(px, right_r.y, pw, 64.0),
                        &title,
                        &self.label_buf,
                        &big_val,
                        120.0,
                    );
                    right_r.y + 72.0
                }
                PerfMetric::Disk => {
                    self.draw_perf_heading(
                        Rect::new(px, right_r.y, pw, 64.0),
                        &title,
                        "支持多盘独立吞吐统计",
                        &big_val,
                        136.0,
                    );
                    let bar_y = right_r.y + 74.0;
                    let seg_w = 78.0;
                    let track_w = seg_w * 2.0 + 4.0;
                    let track_r = Rect::new((px + pw - track_w).round(), bar_y, track_w, 28.0);

                    // Left: disk selector pills
                    let mut pill_x = px;
                    let pill_limit = track_r.x - 10.0;
                    let all_r = Rect::new(pill_x, bar_y, 76.0, 28.0);
                    self.draw_selector_pill(
                        all_r,
                        "全部磁盘",
                        state.selected_disk_instance.is_none(),
                        UiAction::SelectDisk(None),
                    );
                    pill_x += 82.0;
                    if let Some(snap) = state.latest.as_ref() {
                        let mut pbuf = std::mem::take(&mut self.fmt_buf);
                        for (idx, disk) in snap.summary.disks.iter().take(4).enumerate() {
                            let lbl = format_text(
                                &mut pbuf,
                                format_args!("磁盘 {idx} ({})", disk.instance),
                            );
                            let active = state.selected_disk_instance.as_deref()
                                == Some(disk.instance.as_str());
                            if !self.draw_selector_pill_auto(
                                &mut pill_x,
                                bar_y,
                                pill_limit,
                                lbl,
                                74.0,
                                150.0,
                                active,
                                UiAction::SelectDisk(Some(idx)),
                            ) {
                                break;
                            }
                        }
                        self.fmt_buf = pbuf;
                    }

                    right_r.y + 112.0
                }
                PerfMetric::Network => {
                    let s = state.latest.as_ref().map(|x| &x.summary);
                    let adapter = state.active_net_adapter();
                    let link_bps = adapter
                        .map(|a| a.link_speed_bps)
                        .or_else(|| s.map(|x| x.net_link_speed_bps))
                        .unwrap_or(0);
                    let cnt = s.map_or(0, |x| x.net_adapters.len());
                    self.label_buf.clear();
                    if let Some(reason) = missing_network(state) {
                        self.label_buf.push_str(reason);
                    } else {
                        self.label_buf.push_str("链接速度 ");
                        let ltxt = format_link_speed_into(&mut self.fmt_buf, link_bps);
                        self.label_buf.push_str(ltxt);
                        let _ = write!(self.label_buf, " · {cnt} 个活动适配器");
                    }
                    self.draw_perf_heading(
                        Rect::new(px, right_r.y, pw, 64.0),
                        &title,
                        &self.label_buf,
                        &big_val,
                        136.0,
                    );
                    let bar_y = right_r.y + 74.0;
                    let dns_w = 80.0;
                    let dns_r = Rect::new((px + pw - dns_w).round(), bar_y, dns_w, 28.0);
                    self.draw_outline_btn(dns_r, "刷新 DNS", false, false, UiAction::FlushDnsCache);

                    let mut pill_x = px;
                    let pill_limit = dns_r.x - 10.0;
                    self.list_scroll.viewport =
                        Rect::new(px, bar_y, (pill_limit - px).max(0.0), 28.0);
                    let all_r = Rect::new(pill_x, bar_y, 76.0, 28.0);
                    self.draw_selector_pill(
                        all_r,
                        "全部网卡",
                        state.selected_net_adapter.is_none(),
                        UiAction::SelectNetAdapter(None),
                    );
                    pill_x += 82.0;
                    if let Some(x) = s {
                        for a in x.net_adapters.iter().take(4) {
                            let active = state.selected_net_adapter == Some(a.luid);
                            if !self.draw_selector_pill_auto(
                                &mut pill_x,
                                bar_y,
                                pill_limit,
                                &a.name,
                                76.0,
                                180.0,
                                active,
                                UiAction::SelectNetAdapter(Some(a.luid)),
                            ) {
                                break;
                            }
                        }
                    }
                    right_r.y + 112.0
                }
                PerfMetric::Gpu => {
                    self.draw_perf_heading(
                        Rect::new(px, right_r.y, pw, 64.0),
                        &title,
                        "DXGI 1.6 + PDH 引擎采样 · 3D / Copy / Video Decode / DirectX 12",
                        &big_val,
                        120.0,
                    );
                    let bar_y = right_r.y + 74.0;
                    if let Some(snap) = state.latest.as_ref()
                        && !snap.summary.gpus.is_empty()
                    {
                        let active_luid = state
                            .selected_gpu_luid
                            .or_else(|| snap.summary.gpus.first().map(|g| g.luid));
                        let mut pill_x = px;
                        let pill_limit = px + pw;
                        let mut pbuf = std::mem::take(&mut self.fmt_buf);
                        for (idx, gpu) in snap.summary.gpus.iter().take(4).enumerate() {
                            let lbl =
                                format_text(&mut pbuf, format_args!("GPU {idx} · {}", gpu.name));
                            if !self.draw_selector_pill_auto(
                                &mut pill_x,
                                bar_y,
                                pill_limit,
                                lbl,
                                92.0,
                                220.0,
                                Some(gpu.luid) == active_luid,
                                UiAction::SelectGpu(Some(gpu.luid)),
                            ) {
                                break;
                            }
                        }
                        self.fmt_buf = pbuf;
                        right_r.y + 112.0
                    } else {
                        right_r.y + 78.0
                    }
                }
                PerfMetric::Npu | PerfMetric::History => {
                    self.draw_perf_heading(
                        Rect::new(px, right_r.y, pw, 64.0),
                        &title,
                        "最近 60 秒 · 每秒刷新",
                        &big_val,
                        134.0,
                    );
                    right_r.y + 78.0
                }
            }
        };

        let mut memory_tooltip = None;
        let gpu_layout = (!self.perf_compact && self.active_metric == PerfMetric::Gpu)
            .then(|| layout_gpu_perf_regions(right_r, px, pw));
        let chart_h = if self.perf_compact {
            (right_r.y + right_r.h - chart_y - 20.0).max(0.0)
        } else if self.active_metric == PerfMetric::Cpu {
            (right_r.h - (chart_y - right_r.y) - 148.0).clamp(160.0, 300.0)
        } else if self.active_metric == PerfMetric::Memory {
            (right_r.h - (chart_y - right_r.y) - 178.0).clamp(150.0, 260.0)
        } else if matches!(
            self.active_metric,
            PerfMetric::Disk | PerfMetric::Network | PerfMetric::Gpu
        ) {
            (right_r.h - (chart_y - right_r.y) - 90.0).clamp(160.0, 320.0)
        } else {
            (right_r.h - (chart_y - right_r.y) - 96.0).clamp(180.0, 340.0)
        };
        let chart_r = Rect::new(px, chart_y, pw, chart_h);
        self.perf_chart_rect = chart_r;
        self.dbl_regions.push(DoubleClickRegion {
            rect: chart_r,
            action: DoubleClickAction::TogglePerfCompact,
        });
        self.painter.draw_mist_shadow(chart_r, 12.0, 1.0);
        widgets::draw_card_frame(&self.painter, chart_r, 12.0, t.panel, t.border);

        if self.active_metric == PerfMetric::Cpu && self.cpu_grid_mode {
            self.draw_cpu_graphs(chart_r, state);
        } else {
            let mkind = match self.active_metric {
                PerfMetric::Cpu => MetricKind::Cpu,
                PerfMetric::Memory => MetricKind::Memory,
                PerfMetric::Disk => MetricKind::Disk,
                PerfMetric::Network => MetricKind::Network,
                PerfMetric::Gpu => MetricKind::Gpu,
                PerfMetric::Npu => MetricKind::Npu,
                PerfMetric::History => MetricKind::History,
            };
            let stroke_col = t.metric_color(mkind);
            let mut area_fill = stroke_col;
            area_fill.a = 0.11;
            let hdr_bar_h = if self.perf_compact { 0.0 } else { 28.0 };
            let plot_r = Rect::new(
                chart_r.x + 14.0,
                chart_r.y + 8.0 + hdr_bar_h,
                (chart_r.w - 28.0).max(20.0),
                (chart_r.h - 18.0 - hdr_bar_h).max(20.0),
            );
            if !self.perf_compact {
                let overlay_open = self.any_overlay_open();
                let mut rbuf = std::mem::take(&mut self.fmt_buf);
                let (left_lbl, right_lbl) = match self.active_metric {
                    PerfMetric::Cpu => ("60 秒内总体利用率（虚线为内核态时间）", "最大 100%"),
                    PerfMetric::Memory => ("60 秒内物理内存使用率", "最大 100%"),
                    PerfMetric::Disk => {
                        let peak_str = format_text(
                            &mut rbuf,
                            format_args!(
                                "峰值 {}",
                                format_rate_mbps_into(
                                    &mut self.label_buf,
                                    max_val as f64,
                                    self.byte_unit,
                                    1
                                )
                            ),
                        );
                        ("60 秒内读写总吞吐", peak_str)
                    }
                    PerfMetric::Network => {
                        let history = state.active_net_history();
                        let rx_l = history.map_or(0.0, |h| h.rx.latest());
                        let tx_l = history.map_or(0.0, |h| h.tx.latest());
                        rbuf.clear();
                        if let Some(reason) = missing_network(state) {
                            rbuf.push_str(reason);
                        } else {
                            rbuf.push_str("↓ ");
                            rbuf.push_str(format_rate_mbps_into(
                                &mut self.label_buf,
                                rx_l as f64,
                                self.byte_unit,
                                1,
                            ));
                            rbuf.push_str(" · ↑ ");
                            rbuf.push_str(format_rate_mbps_into(
                                &mut self.label_buf,
                                tx_l as f64,
                                self.byte_unit,
                                1,
                            ));
                        }
                        ("60 秒内实时吞吐（实线下载↓ · 虚线上传↑）", rbuf.as_str())
                    }
                    PerfMetric::Gpu => (GPU_HISTORY_LABEL, "100%"),
                    _ => ("最近 60 秒利用率", "100%"),
                };
                self.painter.draw_text(
                    left_lbl,
                    Rect::new(
                        chart_r.x + 14.0,
                        chart_r.y + 10.0,
                        (chart_r.w - 180.0).max(60.0),
                        18.0,
                    ),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
                let mut right_override = false;
                if self.active_metric == PerfMetric::Memory
                    && !overlay_open
                    && series.len() >= 2
                    && plot_r.contains(self.hover_pos.0, self.hover_pos.1)
                {
                    let norm = ((self.hover_pos.0 - plot_r.x) / plot_r.w.max(1.0)).clamp(0.0, 1.0);
                    let idx =
                        ((norm * (series.len() - 1) as f32).round() as usize).min(series.len() - 1);
                    let secs_ago = series.len() - 1 - idx;
                    let val = series[idx];
                    let hover_txt = format_text(
                        &mut self.label_buf,
                        format_args!("-{secs_ago}s · {:.1}%", Fixed::new(val)),
                    );
                    self.painter.draw_text(
                        hover_txt,
                        Rect::new(chart_r.x + chart_r.w - 170.0, chart_r.y + 10.0, 156.0, 18.0),
                        FontStyle::SmallMono,
                        TextAlign::Right,
                        &t.text_1,
                    );
                    right_override = true;
                }
                if !right_override {
                    self.painter.draw_text(
                        right_lbl,
                        Rect::new(chart_r.x + chart_r.w - 170.0, chart_r.y + 10.0, 156.0, 18.0),
                        FontStyle::SmallMono,
                        TextAlign::Right,
                        &t.text_3,
                    );
                }
                self.fmt_buf = rbuf;
            }
            self.painter.draw_area_chart(
                0,
                state
                    .view_rev
                    .wrapping_mul(8)
                    .wrapping_add(self.active_metric as u64),
                plot_r,
                series,
                max_val,
                ChartColors {
                    stroke: stroke_col,
                    fill: area_fill,
                    grid: t.border,
                },
            );
            if self.active_metric == PerfMetric::Cpu {
                let mut kbuf = [0.0; 60];
                let kseries = state.kernel_cpu_history.copy_values(&mut kbuf);
                self.painter.draw_dashed_line_chart(
                    1,
                    state
                        .view_rev
                        .wrapping_mul(8)
                        .wrapping_add(PerfMetric::Cpu as u64),
                    plot_r,
                    kseries,
                    100.0,
                    t.amber,
                );
            } else if self.active_metric == PerfMetric::Network {
                let mut tx_buf = [0.0; 60];
                let tx = state
                    .active_net_history()
                    .map_or(&[][..], |h| h.tx.copy_values(&mut tx_buf));
                self.painter.draw_dashed_line_chart(
                    1,
                    state
                        .view_rev
                        .wrapping_mul(8)
                        .wrapping_add(PerfMetric::Network as u64),
                    plot_r,
                    tx,
                    max_val,
                    t.text_2,
                );
            } else if self.active_metric == PerfMetric::Memory
                && !self.perf_compact
                && !self.any_overlay_open()
                && series.len() >= 2
                && plot_r.contains(self.hover_pos.0, self.hover_pos.1)
            {
                let norm = ((self.hover_pos.0 - plot_r.x) / plot_r.w.max(1.0)).clamp(0.0, 1.0);
                let idx =
                    ((norm * (series.len() - 1) as f32).round() as usize).min(series.len() - 1);
                if series[idx].is_finite() {
                    let hx = plot_r.x + (idx as f32 / (series.len() - 1).max(1) as f32) * plot_r.w;
                    let pad_y = (plot_r.h * 0.1).min(10.0);
                    let usable_h = (plot_r.h - pad_y * 2.0).max(1.0);
                    let hy = plot_r.y + plot_r.h
                        - pad_y
                        - (series[idx] / 100.0).clamp(0.0, 1.0) * usable_h;
                    self.painter.draw_line(
                        hx,
                        plot_r.y,
                        hx,
                        plot_r.y + plot_r.h,
                        1.0,
                        &t.border_strong,
                    );
                    self.painter.fill_circle(hx, hy, 4.5, &t.surface);
                    self.painter.fill_circle(hx, hy, 2.5, &stroke_col);
                }
            }
        }

        if self.perf_compact {
            self.perf_text = Some((title, big_val, max_val, stats));
            return;
        }

        let _ = gpu_layout;
        let stats_y = if self.active_metric == PerfMetric::Memory {
            // Memory Composition card placed BELOW the main chart card (matching Image 4)
            let comp_r = Rect::new(px, chart_r.y + chart_r.h + 12.0, pw, 78.0);
            self.mem_comp_rect = comp_r;
            widgets::draw_card_frame(&self.painter, comp_r, 10.0, t.panel, t.border);
            let (total_b, used_b, cache_b) = if self.memory_overview.phys_total_bytes > 0 {
                (
                    self.memory_overview.phys_total_bytes,
                    self.memory_overview.phys_used_bytes,
                    self.memory_overview.system_cache_bytes,
                )
            } else if let Some(s) = state.latest.as_ref() {
                (s.summary.memory_total_bytes, s.summary.memory_used_bytes, 0)
            } else {
                (0, 0, 0)
            };
            let telemetry_pending = state
                .latest
                .as_ref()
                .is_none_or(|s| s.summary.telemetry_pending);
            let compressed_b = state
                .latest
                .as_ref()
                .filter(|s| !s.summary.telemetry_pending)
                .and_then(|s| s.summary.memory_compressed_bytes);
            let comp =
                compute_memory_composition(total_b, used_b, compressed_b.unwrap_or(0), cache_b);
            self.painter.draw_text(
                "内存组成 (Memory Composition)",
                Rect::new(comp_r.x + 14.0, comp_r.y + 10.0, 220.0, 18.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_1,
            );
            self.fmt_buf.clear();
            self.fmt_buf.push_str("使用中 ");
            write_mem_unit(&mut self.fmt_buf, used_b, self.byte_unit);
            self.fmt_buf.push_str(" · 可用 ");
            write_mem_unit(&mut self.fmt_buf, comp.avail_bytes, self.byte_unit);
            self.painter.draw_text(
                &self.fmt_buf,
                Rect::new(
                    comp_r.x + 236.0,
                    comp_r.y + 10.0,
                    (comp_r.w - 250.0).max(40.0),
                    18.0,
                ),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_3,
            );

            let bar_r = Rect::new(
                comp_r.x + 14.0,
                comp_r.y + 34.0,
                (comp_r.w - 28.0).max(12.0),
                9.0,
            );
            self.painter.fill_rounded_rect(bar_r, 4.5, &t.track);
            let mem_col = t.metric_color(MetricKind::Memory);
            let cache_col = fade_color(t.text_3, 0.50);
            if total_b > 0 {
                self.mem_comp_targets = [
                    comp.active_used_ratio,
                    comp.compressed_ratio,
                    comp.cache_ratio,
                ];
                if !self.mem_comp_initialized {
                    self.anim_mem_comp = self.mem_comp_targets;
                    self.mem_comp_initialized = true;
                }
                let anim_active = self.anim_mem_comp[0].clamp(0.0, 1.0);
                let anim_comp = self.anim_mem_comp[1].clamp(0.0, 1.0 - anim_active);
                let anim_cache =
                    self.anim_mem_comp[2].clamp(0.0, (1.0 - anim_active - anim_comp).max(0.0));
                let [active_seg, comp_seg, cache_seg] =
                    memory_bar_segments(bar_r, [anim_active, anim_comp, anim_cache]);
                if active_seg.w > 0.0 {
                    self.painter.fill_rounded_rect(active_seg, 4.0, &mem_col);
                }
                if comp_seg.w > 0.0 {
                    self.painter.fill_rounded_rect(comp_seg, 2.0, &t.amber);
                }
                if cache_seg.w > 0.0 {
                    self.painter.fill_rounded_rect(cache_seg, 2.0, &cache_col);
                }
            }
            // Legend row below bar
            let free_b = comp.avail_bytes.saturating_sub(comp.cache_bytes);
            let legend_items = [
                ("活跃使用", Some(comp.active_used_bytes), false, mem_col),
                (
                    "已压缩",
                    compressed_b.map(|_| comp.compressed_bytes),
                    true,
                    t.amber,
                ),
                ("备用列表缓存", Some(comp.cache_bytes), false, cache_col),
                ("完全空闲", Some(free_b), false, t.border_strong),
            ];
            let mut lx = comp_r.x + 14.0;
            let ly = comp_r.y + 52.0;
            for (lbl, bytes, is_compressed, col) in legend_items {
                self.fmt_buf.clear();
                let _ = write!(self.fmt_buf, "{lbl} (");
                if is_compressed {
                    write_compressed_memory_value(
                        &mut self.fmt_buf,
                        telemetry_pending,
                        bytes,
                        self.byte_unit,
                    );
                } else if let Some(b) = bytes {
                    write_mem_unit(&mut self.fmt_buf, b, self.byte_unit);
                }
                self.fmt_buf.push(')');
                let tw = self
                    .painter
                    .measure_text_width(&self.fmt_buf, FontStyle::Small);
                if lx + 12.0 + tw > comp_r.x + comp_r.w - 10.0 {
                    break;
                }
                self.painter.fill_circle(lx + 4.0, ly + 8.0, 3.5, &col);
                self.painter.draw_text(
                    &self.fmt_buf,
                    Rect::new(lx + 11.0, ly, tw + 4.0, 16.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_2,
                );
                lx += 11.0 + tw + 16.0;
            }
            if total_b > 0
                && !self.any_overlay_open()
                && comp_r.contains(self.hover_pos.0, self.hover_pos.1)
            {
                memory_tooltip = Some((comp_r, comp, telemetry_pending, compressed_b));
            }
            comp_r.y + comp_r.h + 12.0
        } else {
            chart_r.y + chart_r.h + 14.0
        };
        let stat_h = 58.0;
        let stat_items = [
            (stats[0].0, stats[0].1.as_str()),
            (stats[1].0, stats[1].1.as_str()),
            (stats[2].0, stats[2].1.as_str()),
            (stats[3].0, stats[3].1.as_str()),
        ];
        widgets::draw_stat_tiles(&self.painter, &t, px, stats_y, pw, stat_h, &stat_items);

        if self.active_metric == PerfMetric::Cpu {
            let row2_r = Rect::new(px, stats_y + stat_h + 10.0, pw, 56.0);
            widgets::draw_card_frame(&self.painter, row2_r, 10.0, t.panel, t.border);
            let col_w = (pw - 28.0) / 3.0;
            let s = state.latest.as_ref().map(|x| &x.summary);
            let k_pct = state.kernel_cpu_history.latest();
            let tot_pct = state.cpu_history.latest();
            let u_pct = (tot_pct - k_pct).max(0.0);
            let logical = s.map_or(0, |x| (x.logical_cpus as usize).max(x.per_core_cpu.len()));
            let ku_txt = if s.and_then(|x| x.cpu_rate()).is_some() {
                format_text(
                    &mut self.fmt_buf,
                    format_args!("{:.1}% / {:.1}%", Fixed::new(k_pct), Fixed::new(u_pct)),
                )
            } else {
                "待采样"
            };
            let core_txt = if crate::i18n::language() == crate::i18n::Language::En {
                format_text(
                    &mut self.label_buf,
                    format_args!("{logical} logical processors"),
                )
            } else {
                format_text(&mut self.label_buf, format_args!("{logical} 逻辑处理器"))
            };
            for (i, (k, v)) in [
                ("内核态 / 用户态", ku_txt),
                ("处理器拓扑", core_txt),
                ("指令集架构", cpu_isa_label()),
            ]
            .into_iter()
            .enumerate()
            {
                let cx = row2_r.x + 14.0 + i as f32 * col_w;
                self.painter.draw_text(
                    k,
                    Rect::new(cx, row2_r.y + 8.0, col_w - 8.0, 16.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
                self.painter.draw_text(
                    v,
                    Rect::new(cx, row2_r.y + 27.0, col_w - 8.0, 20.0),
                    FontStyle::Mono,
                    TextAlign::Left,
                    &t.text_1,
                );
            }
        }

        if self.active_metric == PerfMetric::Network {
            #[cfg(test)]
            {
                self.net_stats_bottom_y = stats_y + stat_h;
                self.net_adapter_panel_y = stats_y + stat_h + 14.0;
            }
        }
        if let Some((comp_r, comp, telemetry_pending, compressed_b)) = memory_tooltip {
            let tip_w = (comp_r.w).min(360.0);
            let tip_h = 84.0;
            let tip_r = Rect::new(
                (comp_r.x + comp_r.w - tip_w).max(right_r.x + 12.0),
                comp_r.y + comp_r.h + 6.0,
                tip_w,
                tip_h,
            );
            self.painter.draw_shadow_rounded_rect(tip_r, 8.0, 0.9);
            widgets::draw_card_frame(&self.painter, tip_r, 8.0, t.surface, t.border_strong);
            self.fmt_buf.clear();
            self.fmt_buf.push_str(if compressed_b.is_some() {
                "使用中(未压缩): "
            } else {
                "使用中: "
            });
            write_mem_unit(&mut self.fmt_buf, comp.active_used_bytes, self.byte_unit);
            self.painter.draw_text(
                &self.fmt_buf,
                Rect::new(tip_r.x + 12.0, tip_r.y + 8.0, tip_r.w - 24.0, 16.0),
                FontStyle::SmallMono,
                TextAlign::Left,
                &t.text_1,
            );
            self.fmt_buf.clear();
            self.fmt_buf.push_str("已压缩内存: ");
            write_compressed_memory_value(
                &mut self.fmt_buf,
                telemetry_pending,
                compressed_b.map(|_| comp.compressed_bytes),
                self.byte_unit,
            );
            self.fmt_buf.push_str(" · 系统缓存: ");
            write_mem_unit(&mut self.fmt_buf, comp.cache_bytes, self.byte_unit);
            self.fmt_buf.push_str(" · 可用: ");
            write_mem_unit(&mut self.fmt_buf, comp.avail_bytes, self.byte_unit);
            self.painter.draw_text(
                &self.fmt_buf,
                Rect::new(tip_r.x + 12.0, tip_r.y + 28.0, tip_r.w - 24.0, 16.0),
                FontStyle::SmallMono,
                TextAlign::Left,
                &t.text_2,
            );
            self.painter.draw_text(
                "物理内存 = 使用中（含已压缩）+ 可用；系统缓存与两者重叠，不单独占一段",
                Rect::new(tip_r.x + 12.0, tip_r.y + 52.0, tip_r.w - 24.0, 20.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
        }
        self.perf_text = Some((title, big_val, max_val, stats));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_grid_adapts_to_count_and_viewport() {
        for count in [0, 1, 4, 6, 8, 12, 16, 20, 24, 32, 64, 128, 256] {
            for (w, h) in [(720.0, 360.0), (360.0, 720.0), (320.5, 120.25)] {
                let r = Rect::new(20.0, 40.0, w, h);
                let grid = CpuGrid::new(r, count);
                assert!(grid.cols * grid.rows >= count);
                for i in 0..count {
                    let cell = grid.cell(i);
                    assert!(cell.w > 0.0 && cell.h > 0.0);
                    assert!(cell.x >= r.x && cell.y >= r.y);
                    assert!(cell.x + cell.w <= r.x + r.w);
                    assert!(cell.y + cell.h <= r.y + r.h);
                    assert_eq!(
                        grid.hit(cell.x + cell.w * 0.5, cell.y + cell.h * 0.5),
                        Some(i)
                    );
                    assert_eq!(
                        grid.hit(cell.x + cell.w + 0.01, cell.y + cell.h * 0.5),
                        None
                    );
                }
                assert_eq!(grid.hit(r.x - 1.0, r.y), None);
                assert_eq!(grid.hit(r.x + r.w, r.y + r.h), None);
            }
        }
        for (count, expected) in [
            (4, (2, 2)),
            (6, (3, 2)),
            (8, (4, 2)),
            (12, (4, 3)),
            (16, (4, 4)),
            (24, (6, 4)),
            (32, (8, 4)),
        ] {
            let grid = CpuGrid::new(Rect::new(0.0, 0.0, 720.0, 360.0), count);
            assert_eq!((grid.cols, grid.rows), expected, "{count} processors");
        }
        let portrait = CpuGrid::new(Rect::new(0.0, 0.0, 360.0, 720.0), 16);
        assert!(portrait.cols < portrait.rows);
    }

    #[test]
    fn cpu_grid_does_not_hit_unused_cells() {
        let grid = CpuGrid::new(Rect::new(0.0, 0.0, 600.0, 300.0), 11);
        for i in grid.count..grid.cols * grid.rows {
            let cell = grid.cell(i);
            assert_eq!(grid.hit(cell.x + 1.0, cell.y + 1.0), None);
        }
        assert_eq!(CpuGrid::default().hit(0.0, 0.0), None);
    }

    #[test]
    fn memory_segments_stay_inside_fractional_and_narrow_bars() {
        for width in [0.0, 0.5, 1.0, 2.0, 3.4, 17.5, 372.25] {
            let bar = Rect::new(20.0, 40.0, width, 6.0);
            for ratios in [
                [0.99, 0.005, 0.005],
                [0.0, 0.5, 0.5],
                [0.33, 0.33, 0.34],
                [1.0, 1.0, 1.0],
            ] {
                let mut right = bar.x;
                for segment in memory_bar_segments(bar, ratios) {
                    assert!(segment.x >= right);
                    assert!(segment.w >= 0.0);
                    assert!(segment.x + segment.w <= bar.x + bar.w + 0.0001);
                    right = segment.x + segment.w;
                }
            }
        }
        let sampled_zero = compute_memory_composition(100, 60, 0, 20);
        assert_eq!(sampled_zero.active_used_bytes, 60);
        assert_eq!(sampled_zero.compressed_ratio, 0.0);
    }

    #[test]
    fn memory_composition_does_not_draw_overlapping_system_cache() {
        let gib = 1024_u64 * 1024 * 1024;
        let layout = compute_memory_composition(16 * gib, 10 * gib, 2 * gib, 4 * gib);
        assert_eq!(layout.active_used_bytes, 8 * gib);
        assert_eq!(layout.compressed_bytes, 2 * gib);
        assert_eq!(layout.cache_bytes, 4 * gib);
        assert_eq!(layout.avail_bytes, 6 * gib);
        assert!((layout.active_used_ratio - 0.5).abs() < 1e-5);
        assert!((layout.compressed_ratio - 0.125).abs() < 1e-5);
        assert!((layout.cache_ratio - 0.25).abs() < 1e-5);
        assert!(
            layout.active_used_ratio + layout.compressed_ratio + layout.cache_ratio <= 1.0 + 1e-5
        );
        assert_eq!(
            layout.active_used_bytes + layout.compressed_bytes + layout.avail_bytes,
            16 * gib
        );

        let clamped = compute_memory_composition(8 * gib, 3 * gib, 5 * gib, 10 * gib);
        assert_eq!(clamped.active_used_bytes, 0);
        assert_eq!(clamped.compressed_bytes, 3 * gib);
        assert_eq!(clamped.avail_bytes, 5 * gib);
        assert_eq!(clamped.cache_bytes, 8 * gib);
        assert!((clamped.cache_ratio - 0.625).abs() < 1e-5);

        let zero = compute_memory_composition(0, 100, 50, 20);
        assert_eq!(zero.active_used_ratio, 0.0);
        assert_eq!(zero.compressed_ratio, 0.0);
        assert_eq!(zero.cache_ratio, 0.0);
    }

    #[test]
    fn compressed_memory_label_distinguishes_pending_disabled_and_sampled() {
        let mut buf = String::new();
        super::write_compressed_memory_value(
            &mut buf,
            true,
            Some(512 << 20),
            velt_core::ByteUnit::Legacy,
        );
        assert_eq!(buf, "—");

        buf.clear();
        super::write_compressed_memory_value(&mut buf, false, None, velt_core::ByteUnit::Legacy);
        assert_eq!(buf, "未启用");

        buf.clear();
        super::write_compressed_memory_value(&mut buf, false, Some(0), velt_core::ByteUnit::Legacy);
        assert_eq!(buf, "0.0 MB");

        buf.clear();
        super::write_compressed_memory_value(
            &mut buf,
            false,
            Some(512 << 20),
            velt_core::ByteUnit::Legacy,
        );
        assert_eq!(buf, "512 MB");
    }
}
