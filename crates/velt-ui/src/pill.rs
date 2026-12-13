//! Direct2D floating performance window (`Compact`, `Card`, `Micro`) and borderless dual-row taskbar view.

use std::fmt;
use velt_core::{
    Fixed, METRIC_CPU, METRIC_DISK, METRIC_GPU, METRIC_MEM, METRIC_NET, METRIC_NPU, METRIC_TEMP,
    MonitorMetrics, PillSurface,
};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::painter::{FontStyle, Painter, Rect, RenderPreference, TextAlign};
use crate::theme::{MetricKind, Theme};

pub const PILL_COMPACT_H: f32 = 42.0;
pub const PILL_CARD_H: f32 = 128.0;
pub const PILL_MICRO_H: f32 = 28.0;
pub const PILL_RING_W: f32 = 192.0;
pub const PILL_RING_H: f32 = 148.0;

#[inline(never)]
fn fmt_pill_pct<'a>(
    buf: &'a mut String,
    prefix: &str,
    val: impl Into<Option<u8>>,
    pad2: bool,
) -> &'a str {
    buf.clear();
    buf.push_str(prefix);
    let Some(val) = val.into() else {
        buf.push('—');
        return buf;
    };
    if val >= 100 {
        buf.push((b'0' + val / 100) as char);
        buf.push((b'0' + (val / 10) % 10) as char);
        buf.push((b'0' + val % 10) as char);
    } else if val >= 10 {
        buf.push((b'0' + val / 10) as char);
        buf.push((b'0' + val % 10) as char);
    } else {
        if pad2 {
            buf.push(' ');
        }
        buf.push((b'0' + val) as char);
    }
    buf.push('%');
    buf
}

fn write_gpu_vram(buf: &mut String, used: u64, total: u64) {
    use std::fmt::Write as _;
    if used == 0 || total == 0 {
        buf.push('—');
    } else {
        let _ = write!(
            buf,
            "{:.1}/{:.1}G",
            used as f64 / 1_073_741_824.0,
            total as f64 / 1_073_741_824.0
        );
    }
}

fn npu_label(buf: &mut String, sample: Option<f32>, compact: bool) -> &str {
    // Missing telemetry is not an idle device. Keep this slot stable while
    // the sampler is starting, and when a previously sampled device vanishes.
    let Some(pct) = sample.filter(|v| v.is_finite() && *v >= 0.0) else {
        return if compact { "N —" } else { "—" };
    };
    fmt_pill_pct(
        buf,
        if compact { "N " } else { "" },
        pct.round().min(100.0) as u8,
        compact,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PillStyle {
    Compact = 0,
    Card = 1,
    Micro = 2,
    Ring = 3,
}

impl PillStyle {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Card,
            2 => Self::Micro,
            3 => Self::Ring,
            _ => Self::Compact,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Compact => "灵动胶囊",
            Self::Card => "精工面板",
            Self::Micro => "极简微条",
            Self::Ring => "环形仪表",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PillDisplayConfig {
    pub style: PillStyle,
    pub surface: PillSurface,
    pub byte_unit: velt_core::ByteUnit,
    pub metrics: MonitorMetrics,
    pub show_bars: bool,
}

impl Default for PillDisplayConfig {
    fn default() -> Self {
        Self {
            style: PillStyle::Compact,
            surface: PillSurface::FollowTheme,
            byte_unit: velt_core::ByteUnit::Legacy,
            metrics: MonitorMetrics::DEFAULT_FLOATING,
            show_bars: true,
        }
    }
}

pub fn pill_dimensions(
    cfg: &PillDisplayConfig,
    has_gpu_sample: bool,
    has_disk_sample: bool,
) -> (f32, f32) {
    let show_gpu = cfg.metrics.has(METRIC_GPU) && has_gpu_sample;
    let show_disk = cfg.metrics.has(METRIC_DISK) && has_disk_sample;
    let show_npu = cfg.metrics.has(METRIC_NPU);
    let show_temp = cfg.metrics.has(METRIC_TEMP);
    match cfg.style {
        PillStyle::Compact => {
            let mut w = 68.0; // left grip + velt bars + right clean icon button
            let mut segs = 0;
            for (on, seg_w) in [
                (cfg.metrics.has(METRIC_CPU), 66.0),
                (cfg.metrics.has(METRIC_MEM), 66.0),
                (cfg.metrics.has(METRIC_NET), 78.0),
                (show_gpu, 112.0),
                (show_npu, 44.0),
                (show_disk, 52.0),
                (show_temp, 42.0),
            ] {
                if on {
                    w += seg_w;
                    segs += 1;
                }
            }
            if segs == 0 {
                w += 72.0;
            } else {
                w += (segs - 1) as f32 * 10.0;
            }
            (w.max(140.0), PILL_COMPACT_H)
        }
        PillStyle::Card => (296.0, PILL_CARD_H),
        PillStyle::Micro => {
            let mut w = 26.0;
            let mut segs = 0;
            for (on, seg_w) in [
                (cfg.metrics.has(METRIC_CPU), 46.0),
                (cfg.metrics.has(METRIC_MEM), 46.0),
                (cfg.metrics.has(METRIC_NET), 104.0),
                (show_gpu, 136.0),
                (show_npu, 46.0),
                (show_disk, 46.0),
                (show_temp, 38.0),
            ] {
                if on {
                    w += seg_w;
                    segs += 1;
                }
            }
            if segs == 0 {
                w += 64.0;
            } else {
                w += (segs - 1) as f32 * 10.0;
            }
            (w.max(108.0), PILL_MICRO_H)
        }
        PillStyle::Ring => (PILL_RING_W, PILL_RING_H),
    }
}

pub fn status_dot_color(theme: &Theme, cpu_pct: f32, mem_pct: f32) -> D2D1_COLOR_F {
    crate::components::widgets::threshold_metric_color(theme, cpu_pct.max(mem_pct), theme.accent)
}

#[derive(Clone, Copy)]
pub struct PillMetrics {
    pub cpu_pct: Option<f32>,
    pub mem_pct: f32,
    pub mem_used_bytes: u64,
    pub rx_bps: Option<u64>,
    pub tx_bps: Option<u64>,
    pub gpu_pct: Option<f32>,
    pub gpu_vram_used_bytes: u64,
    pub gpu_vram_total_bytes: u64,
    pub npu_pct: Option<f32>,
    pub disk_pct: Option<f32>,
    pub temp_celsius: Option<u32>,
    pub cpu_spark: [f32; 16],
}

fn resolve_pill_theme(base: &Theme, surface: PillSurface) -> Theme {
    match surface {
        PillSurface::FollowTheme => *base,
        PillSurface::Frosted => {
            let mut t = *base;
            t.panel = D2D1_COLOR_F {
                r: 0.985,
                g: 0.988,
                b: 0.992,
                a: 0.94,
            };
            t.subtle = D2D1_COLOR_F {
                r: 0.945,
                g: 0.953,
                b: 0.965,
                a: 0.90,
            };
            t
        }
    }
}

fn draw_velt_mark(painter: &Painter, x: f32, cy: f32, color: &D2D1_COLOR_F) {
    let left = (x + 1.4, cy - 4.4);
    let bottom = (x + 5.0, cy + 4.4);
    let right = (x + 8.6, cy - 4.4);
    for (a, b) in [(left, bottom), (bottom, right)] {
        painter.draw_line(a.0, a.1, b.0, b.1, 1.7, color);
    }
    for (px, py) in [left, bottom, right] {
        painter.fill_circle(px, py, 0.85, color);
    }
}

fn draw_grip_dots(painter: &Painter, x: f32, cy: f32, color: &D2D1_COLOR_F) {
    for row in 0..3 {
        for col in 0..2 {
            painter.fill_circle(
                x + col as f32 * 3.0,
                cy - 3.0 + row as f32 * 3.0,
                0.95,
                color,
            );
        }
    }
}

fn draw_clean_sparkle(painter: &Painter, cx: f32, cy: f32, color: &D2D1_COLOR_F) {
    // 4-point sparkle star (diamond contour + axis rays) plus a small companion glint.
    let r = 4.6;
    let m = 1.45;
    let pts = [
        (cx, cy - r),
        (cx + m, cy - m),
        (cx + r, cy),
        (cx + m, cy + m),
        (cx, cy + r),
        (cx - m, cy + m),
        (cx - r, cy),
        (cx - m, cy - m),
    ];
    for i in 0..pts.len() {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % pts.len()];
        painter.draw_line(x0, y0, x1, y1, 1.15, color);
    }
    painter.fill_circle(cx, cy, 1.25, color);
    painter.fill_circle(cx + 3.8, cy - 3.6, 0.9, color);
}

/// Renders any of the 4 floating widget styles into `rect` without heap allocation.
/// Shared by both the real floating window and the live preview stage in Settings.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub fn draw_floating_pill_widget(
    painter: &Painter,
    base_theme: &Theme,
    rect: Rect,
    cfg: &PillDisplayConfig,
    metrics: PillMetrics,
    disp_cpu: f32,
    disp_mem: f32,
    text_buf: &mut String,
    hover: Option<(f32, f32)>,
    clean_btn_out: Option<&mut Option<Rect>>,
) {
    let t = resolve_pill_theme(base_theme, cfg.surface);
    let cpu = disp_cpu.round().clamp(0.0, 100.0) as u8;
    let mem = disp_mem.round().clamp(0.0, 100.0) as u8;
    let w = rect.w;
    let h = rect.h;
    let ox = rect.x;
    let oy = rect.y;
    let radius = match cfg.style {
        PillStyle::Compact => h * 0.5,
        PillStyle::Card => 14.0,
        PillStyle::Micro => 8.0,
        PillStyle::Ring => 14.0,
    };
    let card = Rect::new(ox + 0.5, oy + 0.5, (w - 1.0).max(1.0), (h - 1.0).max(1.0));
    painter.fill_rounded_rect(card, radius, &t.panel);
    painter.stroke_rounded_rect(card, radius, 1.0, &t.border_strong);

    let cpu_col = t.metric_color(MetricKind::Cpu);
    let mem_col = t.metric_color(MetricKind::Memory);
    let gpu_col = t.metric_color(MetricKind::Gpu);
    let disk_col = t.metric_color(MetricKind::Disk);
    let npu_col = t.metric_color(MetricKind::Npu);

    match cfg.style {
        PillStyle::Compact => {
            draw_grip_dots(painter, ox + 11.0, oy + h * 0.5, &t.text_3);
            let badge_r = Rect::new(ox + 19.0, oy + (h - 18.0) * 0.5, 18.0, 18.0);
            painter.fill_rounded_rect(badge_r, 9.0, &t.subtle);
            draw_velt_mark(painter, badge_r.x + 4.5, badge_r.y + 9.0, &t.text_1);

            let mut x = ox + 43.0;
            let mut first = true;
            let draw_sep = |sx: f32| {
                painter.draw_line(
                    sx + 4.5,
                    oy + 9.0,
                    sx + 4.5,
                    oy + h - 9.0,
                    1.0,
                    &t.border_strong,
                );
            };
            painter.draw_line(
                ox + 39.5,
                oy + 9.0,
                ox + 39.5,
                oy + h - 9.0,
                1.0,
                &t.border_strong,
            );
            if cfg.metrics.has(METRIC_CPU) {
                let bw = 66.0;
                painter.draw_text(
                    "CPU",
                    Rect::new(x, oy + 7.0, 26.0, 16.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
                let pct = fmt_pill_pct(text_buf, "", metrics.cpu_pct.map(|_| cpu), false);
                painter.draw_text(
                    pct,
                    Rect::new(x + 26.0, oy + 6.0, 40.0, 17.0),
                    FontStyle::Mono,
                    TextAlign::Right,
                    &t.text_1,
                );
                if cfg.show_bars {
                    crate::components::widgets::draw_progress_bar(
                        painter,
                        &t,
                        Rect::new(x, oy + h - 10.0, bw, 3.0),
                        disp_cpu,
                        cpu_col,
                        1.5,
                        0.0,
                    );
                }
                x += bw;
                first = false;
            }
            if cfg.metrics.has(METRIC_MEM) {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                let bw = 66.0;
                painter.draw_text(
                    "MEM",
                    Rect::new(x, oy + 7.0, 28.0, 16.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
                let pct = fmt_pill_pct(text_buf, "", mem, false);
                painter.draw_text(
                    pct,
                    Rect::new(x + 28.0, oy + 6.0, 38.0, 17.0),
                    FontStyle::Mono,
                    TextAlign::Right,
                    &t.text_1,
                );
                if cfg.show_bars {
                    crate::components::widgets::draw_progress_bar(
                        painter,
                        &t,
                        Rect::new(x, oy + h - 10.0, bw, 3.0),
                        disp_mem,
                        mem_col,
                        1.5,
                        0.0,
                    );
                }
                x += bw;
                first = false;
            }
            if cfg.metrics.has(METRIC_NET) {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                let down = crate::format_text(
                    text_buf,
                    format_args!("↓ {}", PillRate(metrics.rx_bps, cfg.byte_unit)),
                );
                painter.draw_text(
                    down,
                    Rect::new(x, oy + 5.0, 78.0, 15.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_2,
                );
                let up = crate::format_text(
                    text_buf,
                    format_args!("↑ {}", PillRate(metrics.tx_bps, cfg.byte_unit)),
                );
                painter.draw_text(
                    up,
                    Rect::new(x, oy + 20.0, 78.0, 15.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_3,
                );
                x += 78.0;
                first = false;
            }
            if cfg.metrics.has(METRIC_GPU)
                && let Some(g) = metrics.gpu_pct
            {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                painter.draw_text(
                    "GPU",
                    Rect::new(x, oy + 5.0, 108.0, 14.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
                let pct = fmt_pill_pct(text_buf, "", g.round().clamp(0.0, 100.0) as u8, false);
                painter.draw_text(
                    pct,
                    Rect::new(x, oy + 19.0, 28.0, 16.0),
                    FontStyle::Mono,
                    TextAlign::Left,
                    &gpu_col,
                );
                text_buf.clear();
                write_gpu_vram(
                    text_buf,
                    metrics.gpu_vram_used_bytes,
                    metrics.gpu_vram_total_bytes,
                );
                painter.draw_text(
                    text_buf,
                    Rect::new(x + 28.0, oy + 19.0, 82.0, 16.0),
                    FontStyle::SmallMono,
                    TextAlign::Right,
                    &t.text_3,
                );
                x += 112.0;
                first = false;
            }
            if cfg.metrics.has(METRIC_NPU) {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                painter.draw_text(
                    "NPU",
                    Rect::new(x, oy + 5.0, 44.0, 14.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
                let pct = npu_label(text_buf, metrics.npu_pct, false);
                painter.draw_text(
                    pct,
                    Rect::new(x, oy + 19.0, 44.0, 16.0),
                    FontStyle::Mono,
                    TextAlign::Left,
                    &npu_col,
                );
                x += 44.0;
                first = false;
            }
            if cfg.metrics.has(METRIC_DISK)
                && let Some(d) = metrics.disk_pct
            {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                painter.draw_text(
                    "DSK",
                    Rect::new(x, oy + 5.0, 52.0, 14.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
                let pct = fmt_pill_pct(text_buf, "", d.round().clamp(0.0, 100.0) as u8, false);
                painter.draw_text(
                    pct,
                    Rect::new(x, oy + 19.0, 52.0, 16.0),
                    FontStyle::Mono,
                    TextAlign::Left,
                    &disk_col,
                );
                x += 52.0;
                first = false;
            }
            if cfg.metrics.has(METRIC_TEMP) {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                let temp = metrics.temp_celsius.unwrap_or(51);
                let txt = crate::format_text(text_buf, format_args!("{temp}°"));
                painter.draw_text(
                    txt,
                    Rect::new(x, oy, 40.0, h),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_2,
                );
            }
            let btn_r = Rect::new(ox + w - 28.0, oy + (h - 22.0) * 0.5, 22.0, 22.0);
            if let Some(slot) = clean_btn_out {
                *slot = Some(btn_r);
            }
            let btn_hover = hover.is_some_and(|(hx, hy)| btn_r.contains(hx, hy));
            painter.fill_rounded_rect(btn_r, 11.0, &if btn_hover { t.accent } else { t.subtle });
            painter.stroke_rounded_rect(btn_r, 11.0, 1.0, &t.border);
            draw_clean_sparkle(
                painter,
                btn_r.x + btn_r.w * 0.5,
                btn_r.y + btn_r.h * 0.5,
                &if btn_hover { t.accent_inv } else { t.text_2 },
            );
        }
        PillStyle::Card => {
            draw_grip_dots(painter, ox + 12.0, oy + 18.0, &t.text_3);
            let badge_r = Rect::new(ox + 22.0, oy + 9.0, 18.0, 18.0);
            painter.fill_rounded_rect(badge_r, 6.0, &t.subtle);
            draw_velt_mark(painter, badge_r.x + 4.5, badge_r.y + 9.0, &t.text_1);
            painter.draw_text(
                "Velvet",
                Rect::new(ox + 45.0, oy + 9.0, 54.0, 18.0),
                FontStyle::BodyMedium,
                TextAlign::Left,
                &t.text_1,
            );
            if cfg.metrics.has(METRIC_TEMP) || metrics.temp_celsius.is_some() {
                let temp = metrics.temp_celsius.unwrap_or(52);
                let txt = crate::format_text(text_buf, format_args!("· {temp}°C"));
                painter.draw_text(
                    txt,
                    Rect::new(ox + 82.0, oy + 10.0, 56.0, 16.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_3,
                );
            }
            let btn_r = Rect::new(ox + w - 76.0, oy + 8.0, 66.0, 22.0);
            if let Some(slot) = clean_btn_out {
                *slot = Some(btn_r);
            }
            let btn_hover = hover.is_some_and(|(hx, hy)| btn_r.contains(hx, hy));
            painter.fill_rounded_rect(btn_r, 6.0, &if btn_hover { t.accent } else { t.surface });
            if !btn_hover {
                painter.stroke_rounded_rect(btn_r, 6.0, 1.0, &t.border_strong);
            }
            painter.draw_text(
                "✦ 清理内存",
                btn_r,
                FontStyle::Small,
                TextAlign::Center,
                &if btn_hover { t.accent_inv } else { t.text_1 },
            );

            let pod_y = oy + 36.0;
            let pod_h = 58.0;
            let pod_w = (w - 28.0) * 0.5;
            let cpu_pod = Rect::new(ox + 10.0, pod_y, pod_w, pod_h);
            let mem_pod = Rect::new(ox + 18.0 + pod_w, pod_y, pod_w, pod_h);
            for pod in [cpu_pod, mem_pod] {
                painter.fill_rounded_rect(pod, 9.0, &t.subtle);
                painter.stroke_rounded_rect(pod, 9.0, 1.0, &t.border);
            }
            painter.draw_text(
                "CPU",
                Rect::new(cpu_pod.x + 10.0, cpu_pod.y + 7.0, 40.0, 15.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            let cpu_txt = fmt_pill_pct(text_buf, "", metrics.cpu_pct.map(|_| cpu), false);
            painter.draw_text(
                cpu_txt,
                Rect::new(cpu_pod.x + cpu_pod.w - 58.0, cpu_pod.y + 5.0, 48.0, 22.0),
                FontStyle::BodyMedium,
                TextAlign::Right,
                &t.text_1,
            );
            if cfg.show_bars {
                let spark_r = Rect::new(cpu_pod.x + 10.0, cpu_pod.y + 30.0, cpu_pod.w - 20.0, 20.0);
                painter.draw_sparkline(spark_r, &metrics.cpu_spark, 100.0, 1.6, cpu_col);
            }

            painter.draw_text(
                "内存",
                Rect::new(mem_pod.x + 10.0, mem_pod.y + 7.0, 44.0, 15.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            let mem_txt = fmt_pill_pct(text_buf, "", mem, false);
            painter.draw_text(
                mem_txt,
                Rect::new(mem_pod.x + 10.0, mem_pod.y + 21.0, 56.0, 20.0),
                FontStyle::BodyMedium,
                TextAlign::Left,
                &t.text_1,
            );
            text_buf.clear();
            crate::write_mem_unit(text_buf, metrics.mem_used_bytes, cfg.byte_unit);
            painter.draw_text(
                text_buf,
                Rect::new(mem_pod.x + 10.0, mem_pod.y + 40.0, 74.0, 14.0),
                FontStyle::SmallMono,
                TextAlign::Left,
                &t.text_3,
            );
            painter.draw_ring_progress(
                mem_pod.x + mem_pod.w - 22.0,
                mem_pod.y + 30.0,
                13.0,
                2.8,
                disp_mem,
                t.track,
                mem_col,
            );

            let foot_y = pod_y + pod_h + 8.0;
            painter.draw_line(ox + 10.0, foot_y, ox + w - 10.0, foot_y, 1.0, &t.border);
            if cfg.metrics.has(METRIC_NET) {
                let net = crate::format_text(
                    text_buf,
                    format_args!(
                        "↓ {}  ↑ {}",
                        PillRate(metrics.rx_bps, cfg.byte_unit),
                        PillRate(metrics.tx_bps, cfg.byte_unit)
                    ),
                );
                painter.draw_text(
                    net,
                    Rect::new(ox + 10.0, foot_y + 5.0, w - 192.0, 18.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_2,
                );
            }
            if cfg.metrics.has(METRIC_GPU)
                && let Some(g) = metrics.gpu_pct
            {
                let gpu = g.round().clamp(0.0, 100.0) as u8;
                text_buf.clear();
                {
                    use std::fmt::Write as _;
                    let _ = write!(text_buf, "GPU {gpu}% · ");
                }
                write_gpu_vram(
                    text_buf,
                    metrics.gpu_vram_used_bytes,
                    metrics.gpu_vram_total_bytes,
                );
                painter.draw_text(
                    text_buf,
                    Rect::new(ox + w - 176.0, foot_y + 5.0, 170.0, 18.0),
                    FontStyle::SmallMono,
                    TextAlign::Right,
                    &t.text_1,
                );
            }
        }
        PillStyle::Micro => {
            draw_grip_dots(painter, ox + 9.0, oy + h * 0.5, &t.text_3);
            let mut x = ox + 19.0;
            let mut first = true;
            let draw_sep = |sx: f32| {
                painter.draw_line(sx + 4.5, oy + 7.0, sx + 4.5, oy + h - 7.0, 1.0, &t.border);
            };
            if cfg.metrics.has(METRIC_CPU) {
                let lbl = fmt_pill_pct(text_buf, "C ", metrics.cpu_pct.map(|_| cpu), true);
                painter.draw_text(
                    lbl,
                    Rect::new(x, oy, 46.0, h - 2.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_1,
                );
                x += 46.0;
                first = false;
            }
            if cfg.metrics.has(METRIC_MEM) {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                let lbl = fmt_pill_pct(text_buf, "M ", mem, true);
                painter.draw_text(
                    lbl,
                    Rect::new(x, oy, 46.0, h - 2.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_1,
                );
                x += 46.0;
                first = false;
            }
            if cfg.metrics.has(METRIC_NET) {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                let net = crate::format_text(
                    text_buf,
                    format_args!(
                        "↓{} ↑{}",
                        PillRate(metrics.rx_bps, cfg.byte_unit),
                        PillRate(metrics.tx_bps, cfg.byte_unit)
                    ),
                );
                painter.draw_text(
                    net,
                    Rect::new(x, oy, 104.0, h - 2.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_2,
                );
                x += 104.0;
                first = false;
            }
            if cfg.metrics.has(METRIC_GPU)
                && let Some(g) = metrics.gpu_pct
            {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                let gpu = g.round().clamp(0.0, 100.0) as u8;
                text_buf.clear();
                {
                    use std::fmt::Write as _;
                    let _ = write!(text_buf, "G {gpu}% · ");
                }
                write_gpu_vram(
                    text_buf,
                    metrics.gpu_vram_used_bytes,
                    metrics.gpu_vram_total_bytes,
                );
                painter.draw_text(
                    text_buf,
                    Rect::new(x, oy, 134.0, h - 2.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_2,
                );
                x += 136.0;
                first = false;
            }
            if cfg.metrics.has(METRIC_NPU) {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                let lbl = npu_label(text_buf, metrics.npu_pct, true);
                painter.draw_text(
                    lbl,
                    Rect::new(x, oy, 46.0, h - 2.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_2,
                );
                x += 46.0;
                first = false;
            }
            if cfg.metrics.has(METRIC_DISK)
                && let Some(d) = metrics.disk_pct
            {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                let lbl = fmt_pill_pct(text_buf, "D ", d.round().clamp(0.0, 100.0) as u8, true);
                painter.draw_text(
                    lbl,
                    Rect::new(x, oy, 46.0, h - 2.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_2,
                );
                x += 46.0;
                first = false;
            }
            if cfg.metrics.has(METRIC_TEMP) {
                if !first {
                    draw_sep(x);
                    x += 10.0;
                }
                let temp = metrics.temp_celsius.unwrap_or(53);
                let txt = crate::format_text(text_buf, format_args!("{temp}°C"));
                painter.draw_text(
                    txt,
                    Rect::new(x, oy, 38.0, h - 2.0),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_2,
                );
            }
            if cfg.show_bars {
                let bar_w = (w - 12.0).max(4.0);
                let cpu_w = metrics
                    .cpu_pct
                    .map_or(0.0, |_| (bar_w * (disp_cpu / 100.0)).max(2.0));
                let mem_w = (bar_w * (disp_mem / 100.0)).min(bar_w - cpu_w).max(0.0);
                painter.fill_rounded_rect(
                    Rect::new(ox + 6.0, oy + h - 3.0, bar_w, 2.0),
                    1.0,
                    &t.track,
                );
                painter.fill_rounded_rect(
                    Rect::new(ox + 6.0, oy + h - 3.0, cpu_w, 2.0),
                    1.0,
                    &cpu_col,
                );
                if mem_w > 1.0 {
                    painter.fill_rounded_rect(
                        Rect::new(ox + 6.0 + cpu_w, oy + h - 3.0, mem_w, 2.0),
                        1.0,
                        &t.text_2,
                    );
                }
            }
        }
        PillStyle::Ring => {
            draw_grip_dots(painter, ox + 12.0, oy + 17.0, &t.text_3);
            painter.draw_text(
                "Velvet 仪表",
                Rect::new(ox + 21.0, oy + 8.0, 74.0, 18.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_1,
            );
            let temp = metrics.temp_celsius.unwrap_or(53);
            let t_txt = crate::format_text(text_buf, format_args!("{temp}°C"));
            painter.draw_text(
                t_txt,
                Rect::new(ox + w - 64.0, oy + 9.0, 34.0, 16.0),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_3,
            );
            let btn_r = Rect::new(ox + w - 26.0, oy + 8.0, 18.0, 18.0);
            if let Some(slot) = clean_btn_out {
                *slot = Some(btn_r);
            }
            let btn_hover = hover.is_some_and(|(hx, hy)| btn_r.contains(hx, hy));
            painter.fill_rounded_rect(btn_r, 5.0, &if btn_hover { t.accent } else { t.subtle });
            painter.stroke_rounded_rect(btn_r, 5.0, 1.0, &t.border);
            draw_clean_sparkle(
                painter,
                btn_r.x + btn_r.w * 0.5,
                btn_r.y + btn_r.h * 0.5,
                &if btn_hover { t.accent_inv } else { t.text_2 },
            );

            let left_cx = ox + w * 0.28;
            let right_cx = ox + w * 0.72;
            let cy = oy + 66.0;
            painter.draw_arc_gauge(left_cx, cy, 24.0, 3.2, disp_cpu, t.track, cpu_col);
            let cpu_txt = fmt_pill_pct(text_buf, "", metrics.cpu_pct.map(|_| cpu), false);
            painter.draw_text(
                cpu_txt,
                Rect::new(left_cx - 24.0, cy - 12.0, 48.0, 18.0),
                FontStyle::BodyMedium,
                TextAlign::Center,
                &t.text_1,
            );
            painter.draw_text(
                "CPU",
                Rect::new(left_cx - 20.0, cy + 5.0, 40.0, 14.0),
                FontStyle::Small,
                TextAlign::Center,
                &t.text_3,
            );
            if let Some(g) = metrics.gpu_pct {
                let gpu = g.round().clamp(0.0, 100.0) as u8;
                text_buf.clear();
                {
                    use std::fmt::Write as _;
                    let _ = write!(text_buf, "GPU {gpu}% · ");
                }
                write_gpu_vram(
                    text_buf,
                    metrics.gpu_vram_used_bytes,
                    metrics.gpu_vram_total_bytes,
                );
                painter.draw_text(
                    text_buf,
                    Rect::new(left_cx - 85.0, oy + 96.0, 170.0, 15.0),
                    FontStyle::SmallMono,
                    TextAlign::Center,
                    &t.text_3,
                );
            }

            painter.draw_arc_gauge(right_cx, cy, 24.0, 3.2, disp_mem, t.track, mem_col);
            let mem_txt = fmt_pill_pct(text_buf, "", mem, false);
            painter.draw_text(
                mem_txt,
                Rect::new(right_cx - 24.0, cy - 12.0, 48.0, 18.0),
                FontStyle::BodyMedium,
                TextAlign::Center,
                &t.text_1,
            );
            painter.draw_text(
                "内存",
                Rect::new(right_cx - 20.0, cy + 5.0, 40.0, 14.0),
                FontStyle::Small,
                TextAlign::Center,
                &t.text_3,
            );
            text_buf.clear();
            crate::write_mem_unit(text_buf, metrics.mem_used_bytes, cfg.byte_unit);
            painter.draw_text(
                text_buf,
                Rect::new(right_cx - 38.0, oy + 96.0, 76.0, 15.0),
                FontStyle::SmallMono,
                TextAlign::Center,
                &t.text_3,
            );

            let foot_y = oy + h - 28.0;
            painter.draw_line(ox + 10.0, foot_y, ox + w - 10.0, foot_y, 1.0, &t.border);
            let net = crate::format_text(
                text_buf,
                format_args!(
                    "↓{} · ↑{}",
                    PillRate(metrics.rx_bps, cfg.byte_unit),
                    PillRate(metrics.tx_bps, cfg.byte_unit)
                ),
            );
            painter.draw_text(
                net,
                Rect::new(ox + 10.0, foot_y + 5.0, w - 20.0, 18.0),
                FontStyle::SmallMono,
                TextAlign::Left,
                &t.text_2,
            );
        }
    }
}

pub struct FloatingPillView {
    painter: Painter,
    pub theme: Theme,
    pub width: f32,
    pub height: f32,
    pub hover: Option<(f32, f32)>,
    clean_btn_rect: Option<Rect>,
    anim_cpu: f32,
    anim_mem: f32,
    anim_init: bool,
    pulse_phase: f32,
    text_buf: String,
    dpi: u32,
}

impl FloatingPillView {
    pub fn new(dpi: u32, theme: Theme) -> windows_core::Result<Self> {
        Ok(Self {
            painter: Painter::new(dpi, 100)?,
            theme,
            width: 296.0,
            height: PILL_COMPACT_H,
            hover: None,
            clean_btn_rect: None,
            anim_cpu: 0.0,
            anim_mem: 0.0,
            anim_init: false,
            pulse_phase: 0.0,
            text_buf: String::with_capacity(96),
            dpi: dpi.max(96),
        })
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        let dpi = dpi.max(96);
        if self.dpi == dpi {
            return;
        }
        self.dpi = dpi;
        self.painter.set_dpi(dpi);
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.painter.resize(width, height);
    }

    pub fn set_render_preference(&mut self, pref: RenderPreference) {
        self.painter.set_render_preference(pref);
    }

    pub fn discard_resources(&mut self) {
        self.painter.discard_resources();
    }

    pub fn hit_test_clean_btn(&self, lx: f32, ly: f32) -> bool {
        self.clean_btn_rect.is_some_and(|r| r.contains(lx, ly))
    }

    fn smooth_metrics(&mut self, current_cpu: Option<f32>, mem_pct: f32) -> (f32, f32, u8, u8) {
        let cpu_pct = current_cpu.unwrap_or_default();
        if !self.anim_init || current_cpu.is_none() {
            self.anim_cpu = cpu_pct;
            self.anim_mem = mem_pct;
            self.anim_init = current_cpu.is_some();
        } else {
            self.anim_cpu += (cpu_pct - self.anim_cpu) * 0.35;
            self.anim_mem += (mem_pct - self.anim_mem) * 0.35;
        }
        let disp_cpu = self.anim_cpu.clamp(0.0, 100.0);
        let disp_mem = self.anim_mem.clamp(0.0, 100.0);
        let cpu = disp_cpu.round().clamp(0.0, 100.0) as u8;
        let mem = disp_mem.round().clamp(0.0, 100.0) as u8;
        (disp_cpu, disp_mem, cpu, mem)
    }

    pub fn paint(
        &mut self,
        hwnd: HWND,
        cfg: &PillDisplayConfig,
        metrics: PillMetrics,
        opacity_pct: u8,
    ) {
        let (disp_cpu, disp_mem, cpu, mem) = self.smooth_metrics(metrics.cpu_pct, metrics.mem_pct);
        self.pulse_phase = (self.pulse_phase + 0.22) % std::f32::consts::TAU;
        let t = resolve_pill_theme(&self.theme, cfg.surface);
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        if self.painter.begin_layered(hwnd, clear).is_err() {
            return;
        }
        let ideal = pill_dimensions(cfg, metrics.gpu_pct.is_some(), metrics.disk_pct.is_some());
        let (w, h) = self.painter.viewport_dip();
        self.width = w;
        self.height = h;
        self.clean_btn_rect = None;

        if w + 0.5 < ideal.0 || h + 0.5 < ideal.1 {
            self.paint_constrained(
                cfg.metrics,
                cfg.byte_unit,
                false,
                metrics,
                cpu,
                mem,
                t.text_1,
            );
            self.painter.end_layered(opacity_pct);
            return;
        }

        draw_floating_pill_widget(
            &self.painter,
            &self.theme,
            Rect::new(0.0, 0.0, w, h),
            cfg,
            metrics,
            disp_cpu,
            disp_mem,
            &mut self.text_buf,
            self.hover,
            Some(&mut self.clean_btn_rect),
        );
        self.painter.end_layered(opacity_pct);
    }
}

#[allow(clippy::too_many_arguments)]
impl FloatingPillView {
    fn paint_constrained(
        &mut self,
        enabled_metrics: MonitorMetrics,
        byte_unit: velt_core::ByteUnit,
        vertical: bool,
        metrics: PillMetrics,
        cpu: u8,
        mem: u8,
        text_color: D2D1_COLOR_F,
    ) {
        let enabled = [
            enabled_metrics.has(METRIC_CPU),
            enabled_metrics.has(METRIC_MEM),
            enabled_metrics.has(METRIC_NET),
            enabled_metrics.has(METRIC_GPU) && metrics.gpu_pct.is_some(),
            enabled_metrics.has(METRIC_DISK) && metrics.disk_pct.is_some(),
        ];
        let count = enabled.into_iter().filter(|&on| on).count();
        if count == 0 {
            return;
        }
        let rows = if vertical {
            count
        } else if self.height >= 28.0 {
            2.min(count)
        } else {
            1
        };
        let cols = count.div_ceil(rows);
        let content = Rect::new(
            3.0,
            2.0,
            (self.width - 6.0).max(0.0),
            (self.height - 4.0).max(0.0),
        );
        let cell_w = content.w / cols as f32;
        let cell_h = content.h / rows as f32;
        let mut index = 0;
        for (metric, on) in enabled.into_iter().enumerate() {
            if !on {
                continue;
            }
            let text = match metric {
                0 => fmt_pill_pct(
                    &mut self.text_buf,
                    "C ",
                    metrics.cpu_pct.map(|_| cpu),
                    false,
                ),
                1 => fmt_pill_pct(&mut self.text_buf, "M ", mem, false),
                2 => crate::format_text(
                    &mut self.text_buf,
                    format_args!(
                        "↓{} ↑{}",
                        PillRate(metrics.rx_bps, byte_unit),
                        PillRate(metrics.tx_bps, byte_unit)
                    ),
                ),
                3 => crate::format_text(
                    &mut self.text_buf,
                    format_args!(
                        "G {:.0}%",
                        Fixed::new(metrics.gpu_pct.unwrap_or(0.0).clamp(0.0, 100.0))
                    ),
                ),
                _ => crate::format_text(
                    &mut self.text_buf,
                    format_args!(
                        "D {:.0}%",
                        Fixed::new(metrics.disk_pct.unwrap_or(0.0).clamp(0.0, 100.0))
                    ),
                ),
            };
            let cell = Rect::new(
                content.x + (index % cols) as f32 * cell_w,
                content.y + (index / cols) as f32 * cell_h,
                cell_w,
                cell_h,
            );
            self.painter.draw_fitted_text(text, cell, text_color);
            index += 1;
        }
    }
}

struct PillRate(Option<u64>, velt_core::ByteUnit);

impl fmt::Display for PillRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(rate) => velt_core::write_compact_rate(f, rate, self.1),
            None => f.write_str("—"),
        }
    }
}

pub fn format_pill_rate(bps: u64) -> String {
    PillRate(Some(bps), velt_core::ByteUnit::Legacy).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use velt_core::METRIC_ALL_MASK;

    #[test]
    fn npu_missing_and_idle_have_distinct_labels_in_both_layouts() {
        let mut buf = String::with_capacity(16);
        for compact in [true, false] {
            for (sample, expected) in [
                (None, "—"),
                (Some(0.0), "0%"),
                (Some(63.8), "64%"),
                (None, "—"),
                (Some(f32::NAN), "—"),
                (Some(-1.0), "—"),
            ] {
                let label = npu_label(&mut buf, sample, compact);
                assert_eq!(label.trim_start_matches('N').trim(), expected);
            }
        }
    }

    #[test]
    fn isolated_network_pill_distinguishes_idle_and_missing_in_all_units() {
        use velt_core::ByteUnit;
        for unit in [ByteUnit::BinaryIec, ByteUnit::DecimalSi, ByteUnit::Legacy] {
            assert_eq!(PillRate(None, unit).to_string(), "—");
            assert_eq!(PillRate(Some(0), unit).to_string(), "0B");
        }
    }

    #[test]
    fn pill_rates_follow_byte_unit_setting() {
        use velt_core::ByteUnit;
        assert_eq!(
            PillRate(Some(1_048_576), ByteUnit::BinaryIec).to_string(),
            "1.0Mi"
        );
        assert_eq!(
            PillRate(Some(1_000_000), ByteUnit::DecimalSi).to_string(),
            "1.0M"
        );
        assert_eq!(PillRate(Some(1024), ByteUnit::BinaryIec).to_string(), "1Ki");
        assert_eq!(PillRate(Some(1000), ByteUnit::DecimalSi).to_string(), "1K");
        assert_eq!(PillRate(Some(512), ByteUnit::Legacy).to_string(), "512B");
    }

    #[test]
    fn pill_dimensions_vary_across_styles_gpu_and_disk() {
        let mut cfg = PillDisplayConfig {
            metrics: MonitorMetrics::from_bits(METRIC_ALL_MASK),
            ..Default::default()
        };
        let (cw_base, ch) = pill_dimensions(&cfg, false, false);
        assert_eq!(ch, PILL_COMPACT_H);
        let (cw_gpu, _) = pill_dimensions(&cfg, true, false);
        let (cw_both, _) = pill_dimensions(&cfg, true, true);
        assert!(cw_gpu > cw_base);
        assert!(cw_both > cw_gpu);

        cfg.style = PillStyle::Card;
        let (_, card_h) = pill_dimensions(&cfg, true, true);
        assert_eq!(card_h, PILL_CARD_H);

        cfg.style = PillStyle::Micro;
        let (mw_base, micro_h) = pill_dimensions(&cfg, false, false);
        let (mw_both, _) = pill_dimensions(&cfg, true, true);
        assert_eq!(micro_h, PILL_MICRO_H);
        assert!(mw_both > mw_base);
    }

    #[test]
    fn status_dot_color_follows_usage_thresholds() {
        let t = Theme::light();
        let normal = status_dot_color(&t, 20.0, 50.0);
        assert_eq!(normal.r, t.accent.r);
        let warn = status_dot_color(&t, 76.0, 50.0);
        assert_eq!(warn.r, t.amber.r);
        let crit = status_dot_color(&t, 40.0, 91.0);
        assert_eq!(crit.r, t.danger.r);
    }
}

#[test]
fn meter_fix_pill_unknown_not_zero() {
    let mut out = String::new();
    assert_eq!(fmt_pill_pct(&mut out, "C ", None, false), "C —");
    assert_eq!(fmt_pill_pct(&mut out, "", Some(0), false), "0%");
    assert_eq!(fmt_pill_pct(&mut out, "", Some(100), false), "100%");
}
