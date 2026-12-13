//! History telemetry panel rendered inside Performance > History.

use crate::painter::{ChartColors, FontStyle, Rect, TextAlign, UiGlyph};
use crate::theme::MetricKind;
use crate::*;
use velt_core::{now_unix_secs, summarize_history};
use velt_state::AppState;

/// Use a separate denominator: a missing reading is not a measured idle minute.
fn measured_stats(series: &[f32]) -> Option<(f32, f32)> {
    let mut count = 0_u32;
    let (mut peak, mut sum) = (0.0_f32, 0.0_f64);
    for &v in series.iter().filter(|v| v.is_finite()) {
        count += 1;
        peak = peak.max(v);
        sum += f64::from(v);
    }
    (count != 0).then(|| ((sum / f64::from(count)) as f32, peak))
}

#[cfg(test)]
#[test]
fn isolated_network_history_stats_ignore_gaps_but_count_idle_minutes() {
    assert_eq!(measured_stats(&[f32::NAN]), None);
    assert_eq!(measured_stats(&[0.0, f32::NAN, 8.0]), Some((4.0, 8.0)));
    assert_eq!(measured_stats(&[0.0]), Some((0.0, 0.0)));
}

fn history_fraction(timestamp: u64, range: (u64, u64)) -> f32 {
    (timestamp.saturating_sub(range.0) as f64 / range.1.saturating_sub(range.0).max(1) as f64)
        .clamp(0.0, 1.0) as f32
}

impl VeltUi {
    pub(crate) fn history_index_at(&self, x: f32) -> Option<usize> {
        let range = self.history_display_range?;
        let points = self
            .history_points
            .get(self.history_start..self.history_end)?;
        if points.is_empty() {
            return None;
        }
        let norm = ((x - self.history_plot.x) / self.history_plot.w.max(1.0)).clamp(0.0, 1.0);
        let timestamp =
            range.0 + (range.1.saturating_sub(range.0) as f64 * f64::from(norm)).round() as u64;
        let next = points.partition_point(|p| p.timestamp_secs < timestamp);
        Some(if next == 0 {
            0
        } else if next == points.len()
            || timestamp.abs_diff(points[next - 1].timestamp_secs)
                <= timestamp.abs_diff(points[next].timestamp_secs)
        {
            next - 1
        } else {
            next
        })
    }

    pub fn zoom_history_at(&mut self, cursor_x: f32, wheel_steps: f32) -> bool {
        if wheel_steps == 0.0 {
            return false;
        }
        let now = now_unix_secs();
        let default_span = if self.history_window_7d {
            SEVEN_DAYS_SECS
        } else {
            ONE_DAY_SECS
        };
        let (cur_start, cur_end) = self
            .history_zoom_range
            .or(self.history_display_range)
            .unwrap_or_else(|| (now.saturating_sub(default_span), now));
        let cur_span = cur_end.saturating_sub(cur_start).max(1);
        let norm = if self.history_plot.w > 0.0 {
            ((cursor_x - self.history_plot.x) / self.history_plot.w).clamp(0.0, 1.0)
        } else {
            0.5
        };
        let anchor = cur_start + (cur_span as f64 * f64::from(norm)).round() as u64;
        let steps = f64::from(wheel_steps.abs()).min(3.0);
        let scale = if wheel_steps > 0.0 {
            0.75_f64.powf(steps)
        } else {
            1.33_f64.powf(steps)
        };
        let new_span = ((cur_span as f64 * scale).round() as u64).clamp(300, default_span);
        if new_span >= default_span {
            if self.history_zoom_range.take().is_some() {
                self.history_cache_key = None;
                self.history_pinned_idx = None;
                return true;
            }
            return false;
        }
        let left = (new_span as f64 * f64::from(norm)).round() as u64;
        let mut new_start = anchor.saturating_sub(left);
        let mut new_end = new_start.saturating_add(new_span);
        if new_end > now {
            new_end = now;
            new_start = new_end.saturating_sub(new_span);
        }
        let min_start = now.saturating_sub(default_span);
        if new_start < min_start {
            new_start = min_start;
            new_end = (new_start + new_span).min(now);
        }
        self.history_zoom_range = Some((new_start, new_end));
        self.history_pinned_idx = None;
        self.history_cache_key = None;
        true
    }

    pub(crate) fn draw_history_panel(&mut self, right_r: Rect, px: f32, pw: f32, state: &AppState) {
        let overlay_open = self.any_overlay_open();
        let panel_clip = right_r;
        let hit_start = self.hit_regions.len();
        let dbl_start = self.dbl_regions.len();
        let rclick_start = self.rclick_regions.len();
        let _clip = self.painter.push_clip(right_r);

        self.history_view_mode = HistoryViewMode::System;
        self.draw_history_unified(right_r, px, pw, overlay_open, state);
        drop(_clip);
        self.clip_regions_since(hit_start, dbl_start, rclick_start, panel_clip);
    }

    fn draw_history_unified(
        &mut self,
        right_r: Rect,
        px: f32,
        pw: f32,
        overlay_open: bool,
        _state: &AppState,
    ) {
        let t = self.theme;
        let narrow = pw < 520.0;
        let header_h = if narrow { 86.0 } else { 56.0 };
        let chart_card_h = 212.0;
        let total_content_h: f32 = 16.0 + header_h + 12.0 + chart_card_h + 20.0;

        let viewport = right_r;
        self.list_scroll.viewport = viewport;
        self.list_scroll.content_h = total_content_h.max(viewport.h);
        self.clamp_list_scroll(viewport.h, self.list_scroll.content_h);
        let y0 = (right_r.y + 16.0 - self.list_scroll.offset).round();

        // 1. Header: title + subtitle on left; [回到最新] + [24 小时 | 7 天] + ZoomOut + ZoomIn on right
        let btn_sz = 26.0;
        let ctrl_y = if narrow { y0 + 50.0 } else { y0 + 2.0 };
        let zoom_in_r = Rect::new((px + pw - btn_sz).round(), ctrl_y, btn_sz, btn_sz);
        let zoom_out_r = Rect::new((zoom_in_r.x - btn_sz - 6.0).round(), ctrl_y, btn_sz, btn_sz);
        let seg1_w = 56.0;
        let seg2_w = 44.0;
        let win_track_w = seg1_w + seg2_w + 8.0;
        let win_track_r = Rect::new(
            (zoom_out_r.x - win_track_w - 8.0).round(),
            ctrl_y,
            win_track_w,
            26.0,
        );
        let reset_w = 64.0;
        let reset_r = Rect::new(
            (win_track_r.x - reset_w - 6.0).round(),
            ctrl_y,
            reset_w,
            26.0,
        );

        let title_w = if narrow {
            pw
        } else {
            let right_edge = if self.history_zoom_range.is_some() {
                reset_r.x
            } else {
                win_track_r.x
            };
            (right_edge - px - 12.0).max(120.0)
        };
        self.painter.draw_text(
            "系统历史趋势 · 最近 CPU、内存与磁盘曲线",
            Rect::new(px, y0, title_w, 24.0),
            FontStyle::Brand,
            TextAlign::Left,
            &t.text_1,
        );
        self.painter.draw_text(
            "支持滚轮缩放时间窗口，查看 24 小时与 7 天长期趋势",
            Rect::new(px, y0 + 26.0, title_w, 16.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );

        if self.history_zoom_range.is_some() {
            self.draw_outline_btn(reset_r, "回到最新", true, false, UiAction::ResetHistoryZoom);
        }

        self.draw_segmented_two(
            win_track_r,
            seg1_w,
            "24 小时",
            "7 天",
            !self.history_window_7d,
            self.history_seg_x,
            UiAction::SetHistoryWindow7d(false),
            UiAction::SetHistoryWindow7d(true),
        );

        for (r, glyph, action) in [
            (zoom_out_r, UiGlyph::ZoomOut, UiAction::ZoomHistoryOut),
            (zoom_in_r, UiGlyph::ZoomIn, UiAction::ZoomHistoryIn),
        ] {
            let hov = !overlay_open && r.contains(self.hover_pos.0, self.hover_pos.1);
            widgets::draw_card_frame(
                &self.painter,
                r,
                6.0,
                if hov { t.hover } else { t.panel },
                t.border,
            );
            let ir = Rect::new(r.x + 6.0, r.y + 6.0, 14.0, 14.0);
            self.painter.draw_ui_glyph(glyph, ir, t.text_2);
            self.push_hit(r, action);
        }

        // Refresh history series cache
        let now = now_unix_secs();
        let window_secs = if self.history_window_7d {
            SEVEN_DAYS_SECS
        } else {
            ONE_DAY_SECS
        };
        let (range_start, range_end) = self
            .history_zoom_range
            .unwrap_or_else(|| (now.saturating_sub(window_secs), now));

        let key = (
            self.history_points.len(),
            range_end / 60,
            self.history_window_7d,
            self.history_metric,
            self.history_zoom_range,
        );
        let history_changed = self.history_cache_key != Some(key);
        if history_changed {
            self.history_start = self
                .history_points
                .partition_point(|p| p.timestamp_secs < range_start);
            self.history_end = self
                .history_points
                .partition_point(|p| p.timestamp_secs <= range_end)
                .max(self.history_start);
            let points = &self.history_points[self.history_start..self.history_end];
            self.history_summary = summarize_history(&points.iter().collect::<Vec<_>>());
            self.history_cpu.clear();
            self.history_x.clear();
            self.history_display_range = Some((range_start, range_end));
            for point in points {
                self.history_x.push(history_fraction(
                    point.timestamp_secs,
                    (range_start, range_end),
                ));
                let val = match self.history_metric {
                    HistoryMetric::Cpu => point.cpu_percent,
                    HistoryMetric::Memory => point.memory_percent,
                    HistoryMetric::Disk => point.disk_kbps as f32 / 1024.0,
                    HistoryMetric::Network => {
                        point.net_kbps.map_or(f32::NAN, |v| v as f32 / 1024.0)
                    }
                };
                self.history_cpu.push(val);
            }
            self.history_max = match self.history_metric {
                HistoryMetric::Cpu | HistoryMetric::Memory => 100.0,
                HistoryMetric::Disk | HistoryMetric::Network => {
                    (self.history_cpu.iter().copied().fold(0.0_f32, f32::max) * 1.15).max(2.0)
                }
            };
            self.history_revision = self.history_revision.wrapping_add(1);
            self.history_cache_key = Some(key);
        }

        // 2. Card 1: Trend Chart
        let chart_y = y0 + header_h + 12.0;
        let chart_r = Rect::new(px, chart_y, pw, chart_card_h);
        self.painter.draw_mist_shadow(chart_r, 12.0, 1.0);
        widgets::draw_card_frame(&self.painter, chart_r, 12.0, t.panel, t.border);

        let cur_span = range_end.saturating_sub(range_start).max(1) as f32;
        let zoom_mult = (window_secs as f32 / cur_span).max(1.0);
        let win_label = if self.history_window_7d {
            "7天"
        } else {
            "24小时"
        };
        let metric_label = match self.history_metric {
            HistoryMetric::Cpu => "CPU 综合负载",
            HistoryMetric::Memory => "物理内存使用",
            HistoryMetric::Disk => "磁盘吞吐",
            HistoryMetric::Network => "网络吞吐",
        };
        let mut tbuf = std::mem::take(&mut self.label_buf);
        let chart_title = format_text(
            &mut tbuf,
            format_args!(
                "过去{win_label} {metric_label}走势（支持滚轮缩放 · {:.1}x）",
                Fixed::new(zoom_mult)
            ),
        );
        self.painter.draw_text(
            chart_title,
            Rect::new(
                chart_r.x + 14.0,
                chart_r.y + 12.0,
                (chart_r.w - 290.0).max(120.0),
                18.0,
            ),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_2,
        );

        let stats = measured_stats(&self.history_cpu);
        let (avg_v, max_v) = stats.unwrap_or_default();
        let is_pct = matches!(
            self.history_metric,
            HistoryMetric::Cpu | HistoryMetric::Memory
        );
        let stat_right = if stats.is_none() {
            "均值 —  ·  峰值 —"
        } else if is_pct {
            format_text(
                &mut tbuf,
                format_args!(
                    "均值 {:.1}%  ·  峰值 {:.1}%",
                    Fixed::new(avg_v),
                    Fixed::new(max_v)
                ),
            )
        } else {
            format_text(
                &mut tbuf,
                format_args!(
                    "均值 {:.2} MB/s  ·  峰值 {:.2} MB/s",
                    Fixed::new(avg_v),
                    Fixed::new(max_v)
                ),
            )
        };
        self.painter.draw_text(
            stat_right,
            Rect::new(chart_r.x + chart_r.w - 220.0, chart_r.y + 12.0, 206.0, 18.0),
            FontStyle::SmallMono,
            TextAlign::Right,
            &t.text_1,
        );
        self.label_buf = tbuf;

        // Compact metric switcher pills (subtle, inside top-right of chart header if wide enough)
        let m_w = 34.0;
        let m_track_w = m_w * 4.0 + 12.0;
        let m_track_r = Rect::new(
            (chart_r.x + chart_r.w - 220.0 - m_track_w - 8.0).max(chart_r.x + 14.0),
            chart_r.y + 10.0,
            m_track_w,
            22.0,
        );
        let metric_seg_items = [
            widgets::SegmentItem {
                label: "CPU",
                active: self.history_metric == HistoryMetric::Cpu,
                width: Some(m_w),
            },
            widgets::SegmentItem {
                label: "内存",
                active: self.history_metric == HistoryMetric::Memory,
                width: Some(m_w),
            },
            widgets::SegmentItem {
                label: "磁盘",
                active: self.history_metric == HistoryMetric::Disk,
                width: Some(m_w),
            },
            widgets::SegmentItem {
                label: "网络",
                active: self.history_metric == HistoryMetric::Network,
                width: Some(m_w),
            },
        ];
        widgets::draw_segmented_control(
            &self.painter,
            &t,
            self.hover_pos,
            !overlay_open,
            &mut self.hit_regions,
            m_track_r,
            &metric_seg_items,
            widgets::SegmentStyle::Bordered,
            FontStyle::Small,
            &mut |i| {
                UiAction::SetHistoryMetric(match i {
                    0 => HistoryMetric::Cpu,
                    1 => HistoryMetric::Memory,
                    2 => HistoryMetric::Disk,
                    _ => HistoryMetric::Network,
                })
            },
        );

        let plot_r = Rect::new(
            chart_r.x + 14.0,
            chart_r.y + 38.0,
            (chart_r.w - 28.0).max(40.0),
            (chart_r.h - 50.0).max(20.0),
        );
        self.history_plot = plot_r;
        self.history_hover_idx = None;
        let pts_len = self.history_end.saturating_sub(self.history_start);
        if pts_len == 0 || stats.is_none() {
            self.painter.draw_text(
                if pts_len != 0 {
                    "当前时段没有可用采样"
                } else if self.history_zoom_range.is_some() {
                    "当前缩放时段内暂无记录，可滚轮缩小或点击缩小按钮"
                } else {
                    "每分钟自动记录一次资源使用情况"
                },
                plot_r,
                FontStyle::Small,
                TextAlign::Center,
                &t.text_3,
            );
        } else {
            let mkind = match self.history_metric {
                HistoryMetric::Cpu => MetricKind::Cpu,
                HistoryMetric::Memory => MetricKind::Memory,
                HistoryMetric::Disk => MetricKind::Disk,
                HistoryMetric::Network => MetricKind::Network,
            };
            let stroke_col = t.metric_color(mkind);
            let mut area_fill = stroke_col;
            area_fill.a = 0.12;
            self.painter.draw_area_chart_x(
                1,
                self.history_revision,
                plot_r,
                (&self.history_cpu, &self.history_x),
                self.history_max,
                ChartColors {
                    stroke: stroke_col,
                    fill: area_fill,
                    grid: t.border,
                },
            );
            self.push_hit(plot_r, UiAction::TogglePinHistoryPoint);
            let hover_idx = if !overlay_open
                && viewport.contains(self.hover_pos.0, self.hover_pos.1)
                && plot_r.contains(self.hover_pos.0, self.hover_pos.1)
            {
                self.history_index_at(self.hover_pos.0)
            } else {
                None
            };
            self.history_hover_idx = hover_idx;
            if let Some(active_idx) = hover_idx.or(self.history_pinned_idx.filter(|&i| i < pts_len))
                && pts_len >= 2
                && self.history_cpu[active_idx].is_finite()
            {
                let cx = plot_r.x + self.history_x[active_idx] * plot_r.w;
                self.painter.draw_line(
                    cx,
                    plot_r.y,
                    cx,
                    plot_r.y + plot_r.h,
                    1.0,
                    &t.border_strong,
                );
                let pad_y = 10.0;
                let usable_h = (plot_r.h - pad_y * 2.0).max(1.0);
                let val_y = plot_r.y + plot_r.h
                    - pad_y
                    - (self.history_cpu[active_idx] / self.history_max).clamp(0.0, 1.0) * usable_h;
                self.painter.fill_circle(cx, val_y, 4.0, &t.panel);
                self.painter.stroke_circle(cx, val_y, 4.0, 1.5, &stroke_col);
            }
        }
    }
}
