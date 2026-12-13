//! Processes tab: KPI strip, subbar, virtualized process table, and 3-tab inspector drawer.

use std::fmt::Write;

use crate::components::widgets;
use crate::painter::{FontStyle, Rect, TextAlign, UiGlyph};
use crate::theme::MetricKind;
use crate::*;
use velt_core::{
    PriorityClass, SignatureStatus, ThreadState, format_filetime_local, format_process_uptime,
    now_unix_secs,
};
use velt_state::{
    AppState, DrawerTab, LifecycleState, ProcessFilter, ProcessListItem, ProcessRow, SortColumn,
};

pub(crate) fn anomaly_suggestion(
    alert: &velt_state::Anomaly,
    row: &ProcessRow,
) -> (&'static str, UiAction) {
    use velt_state::AnomalyKind;
    match alert.kind {
        AnomalyKind::Memory | AnomalyKind::RuleMemory => (
            "一键修剪内存",
            UiAction::EmptyWorkingSetPid(row.pid, row.create_time),
        ),
        AnomalyKind::Hung => ("查看进程", UiAction::RevealAnomaly(alert.key)),
        AnomalyKind::Handles => (
            "查看线程与句柄",
            UiAction::SetDrawerTab(DrawerTab::ThreadsHandles),
        ),
        AnomalyKind::ChildProcesses | AnomalyKind::Cpu => {
            ("查看进程", UiAction::RevealAnomaly(alert.key))
        }
    }
}

fn write_anomaly_value(out: &mut String, kind: velt_state::AnomalyKind, value: u64) {
    if kind.is_memory() {
        write_mem(out, value);
    } else if kind == velt_state::AnomalyKind::Hung {
        out.push_str(if value == 0 { "已响应" } else { "无响应" });
    } else {
        let _ = write!(out, "{value}");
        if kind == velt_state::AnomalyKind::Cpu {
            out.push('%');
        }
    }
}

pub(crate) struct ProcessColumnWidths {
    pub(crate) name: f32,
    pub(crate) pid: f32,
    pub(crate) status: f32,
    pub(crate) cpu: f32,
    pub(crate) gpu: f32,
    pub(crate) mem: f32,
    pub(crate) disk: f32,
    pub(crate) net: f32,
    pub(crate) thr: f32,
    pub(crate) port: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct ExtraProcColSpec {
    pub(crate) bit: u32,
    pub(crate) label: &'static str,
    pub(crate) width: f32,
    pub(crate) align: TextAlign,
    pub(crate) mono: bool,
}

pub(crate) const EXTRA_PROC_COLS: [ExtraProcColSpec; 13] = [
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_RUNTIME,
        label: "运行时长",
        width: 78.0,
        align: TextAlign::Center,
        mono: true,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_KERNEL_USER_CPU,
        label: "内核/用户",
        width: 88.0,
        align: TextAlign::Center,
        mono: true,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_CONTEXT_SWITCHES,
        label: "上下文切换",
        width: 84.0,
        align: TextAlign::Center,
        mono: true,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_HARD_FAULTS,
        label: "硬页错误",
        width: 72.0,
        align: TextAlign::Center,
        mono: true,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_PAGED_POOL,
        label: "分页池",
        width: 76.0,
        align: TextAlign::Center,
        mono: true,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_NON_PAGED_POOL,
        label: "非分页池",
        width: 76.0,
        align: TextAlign::Center,
        mono: true,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_GPU_DEDICATED,
        label: "专用显存",
        width: 78.0,
        align: TextAlign::Center,
        mono: true,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_GPU_SHARED,
        label: "共享显存",
        width: 78.0,
        align: TextAlign::Center,
        mono: true,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_COMMAND_LINE,
        label: "命令行",
        width: 180.0,
        align: TextAlign::Left,
        mono: false,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_ARCH,
        label: "架构",
        width: 52.0,
        align: TextAlign::Center,
        mono: true,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_ELEVATED,
        label: "提权",
        width: 48.0,
        align: TextAlign::Center,
        mono: false,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_FILE_VERSION,
        label: "文件版本",
        width: 86.0,
        align: TextAlign::Center,
        mono: true,
    },
    ExtraProcColSpec {
        bit: velt_core::EXTRA_COL_POWER_USAGE,
        label: "功耗影响",
        width: 64.0,
        align: TextAlign::Center,
        mono: false,
    },
];

pub(crate) fn extra_cols_total_width(mask: u32) -> f32 {
    EXTRA_PROC_COLS
        .iter()
        .filter(|c| (mask & c.bit) != 0)
        .map(|c| c.width)
        .sum()
}

#[cfg(test)]
impl ProcessColumnWidths {
    pub(crate) fn total(&self) -> f32 {
        self.name
            + self.pid
            + self.status
            + self.cpu
            + self.gpu
            + self.mem
            + self.disk
            + self.net
            + self.thr
            + self.port
    }
}

const KPI_LABEL_OFFSET_X: f32 = 11.0;
const KPI_LABEL_W: f32 = 41.0;
const KPI_SPARK_MIN_GAP: f32 = 8.0;
const KPI_SPARK_MIN_W: f32 = 20.0;
const KPI_SPARK_MAX_W: f32 = 240.0;

#[derive(Clone, Copy, Debug)]
pub(crate) struct KpiTopLayout {
    pub(crate) label_rect: Rect,
    pub(crate) sparkline_rect: Option<Rect>,
    pub(crate) sample_count: usize,
}

/// Computes responsive top-row label and sparkline bounds for a process KPI card.
pub(crate) fn compute_kpi_top_layout(
    inner_x: f32,
    card_y: f32,
    inner_w: f32,
    card_h: f32,
) -> KpiTopLayout {
    let label_w = KPI_LABEL_W.min((inner_w - KPI_LABEL_OFFSET_X).max(0.0));
    let label_rect = Rect::new(inner_x + KPI_LABEL_OFFSET_X, card_y + 8.0, label_w, 16.0);
    let left_reserved = KPI_LABEL_OFFSET_X + label_w + KPI_SPARK_MIN_GAP;
    let available_w = (inner_w - left_reserved).max(0.0);
    if available_w < KPI_SPARK_MIN_W {
        return KpiTopLayout {
            label_rect,
            sparkline_rect: None,
            sample_count: 0,
        };
    }

    let target_w = (inner_w * 0.42).clamp(KPI_SPARK_MIN_W, KPI_SPARK_MAX_W);
    let spark_w = target_w.min(available_w).floor();
    let max_h = (card_h - 48.0).clamp(12.0, 17.0);
    let spark_h = (12.0 + (spark_w - KPI_SPARK_MIN_W) * 0.024).clamp(12.0, max_h);
    let spark_y = (card_y + 16.0 - spark_h * 0.5).round();
    let spark_x = inner_x + inner_w - spark_w;
    let sample_count = ((spark_w / 6.0).round() as usize).clamp(12, 32);

    KpiTopLayout {
        label_rect,
        sparkline_rect: Some(Rect::new(spark_x, spark_y, spark_w, spark_h)),
        sample_count,
    }
}

impl VeltUi {
    #[inline(never)]
    pub(crate) fn draw_processes_tab(
        &mut self,
        r: Rect,
        state: &AppState,
        items: &[ProcessListItem],
    ) {
        self.anomaly_hover_text.clear();
        let alerts = state.leak_alerts();
        if alerts.is_empty() {
            self.anomaly_banner_dismissed_count = 0;
        }
        let show_banner = !alerts.is_empty() && alerts.len() != self.anomaly_banner_dismissed_count;
        let banner_h = if show_banner { 36.0 } else { 0.0 };
        if show_banner {
            self.draw_anomaly_banner(Rect::new(r.x, r.y, r.w, banner_h), state);
        }

        let kpi_r = Rect::new(r.x, r.y + banner_h, r.w, KPI_H);
        self.draw_kpi_strip(kpi_r, state);

        let sub_r = Rect::new(r.x, kpi_r.y + kpi_r.h, r.w, SUBBAR_H);
        self.draw_process_subbar(sub_r, state);

        let work_y = sub_r.y + sub_r.h;
        let work_h = (r.y + r.h - work_y).max(1.0);
        let is_pro = false;
        self.drawer_open = false;
        self.dock_progress = 0.0;

        let anim_drawer_w = 0.0;
        let list_w = r.w;
        let key = (state.view_rev, state.selected_process);
        if self.selected_row_key != Some(key) {
            self.selected_row_index = state.selected_process.and_then(|identity| {
                items
                    .iter()
                    .position(|i| i.focus_key(state.mode) == Some(identity))
            });
            self.selected_row_key = Some(key);
        }
        let selected_idx = self.selected_row_index;
        let dock_h = 0.0;
        let list_r = Rect::new(r.x, work_y, list_w, (work_h - dock_h).max(1.0));
        self.draw_process_list(list_r, state, items, is_pro);
        if let Some(idx) = selected_idx
            && dock_h >= 6.0
        {
            let dock_clip = Rect::new(r.x, list_r.y + list_r.h, list_w, dock_h);
            let dock_r = Rect::new(r.x, list_r.y + list_r.h, list_w, 40.0);
            let _clip = self.painter.push_clip(dock_clip);
            self.draw_process_context_dock(dock_r, &items[idx].row, is_pro);
        }

        if anim_drawer_w >= 8.0 {
            let dw = self.drawer_width.min((r.w - 200.0).max(260.0));
            let drawer_r = Rect::new(r.x + list_w, work_y, dw, work_h);
            self.drawer_edge_x = Some((drawer_r.x, drawer_r.y, drawer_r.y + drawer_r.h));
            self.draw_pro_drawer(drawer_r, state, items);
        }
        if state.leak_filter_only && !items.iter().any(|i| i.category_header.is_none()) {
            self.painter.draw_text(
                if state.leak_detector.enabled {
                    "暂无异常进程 · 检测仍在继续"
                } else {
                    "异常检测已关闭"
                },
                Rect::new(list_r.x + 12.0, list_r.y + 60.0, list_r.w - 24.0, 28.0),
                FontStyle::Body,
                TextAlign::Center,
                &self.theme.text_2,
            );
        }
        if !self.anomaly_hover_text.is_empty() {
            let w = 360.0f32.min(r.w - 16.0);
            let hint = Rect::new(
                self.hover_pos.0.min(self.width - w - 8.0),
                (self.hover_pos.1 + 24.0).min(self.height - 54.0),
                w,
                44.0,
            );
            self.painter.fill_rounded_rect(hint, 6.0, &self.theme.ink);
            self.painter.draw_text(
                &self.anomaly_hover_text,
                Rect::new(hint.x + 10.0, hint.y, hint.w - 20.0, hint.h),
                FontStyle::Small,
                TextAlign::Left,
                &self.theme.ink_inv,
            );
        }
    }

    #[inline(never)]
    fn draw_anomaly_banner(&mut self, r: Rect, state: &AppState) {
        let t = self.theme;
        let alerts = state.leak_alerts();
        let Some(primary) = alerts.iter().max_by_key(|a| a.kind.severity()) else {
            return;
        };
        let bg = D2D1_COLOR_F {
            r: t.amber.r,
            g: t.amber.g,
            b: t.amber.b,
            a: 0.08,
        };
        let border = D2D1_COLOR_F {
            r: t.amber.r,
            g: t.amber.g,
            b: t.amber.b,
            a: 0.28,
        };
        self.painter.fill_rect(r, &bg);
        let line_y = (r.y + r.h).round() - 0.5;
        self.painter
            .draw_line(r.x, line_y, r.x + r.w, line_y, 1.0, &border);

        self.painter.draw_ui_glyph(
            UiGlyph::Warning,
            Rect::new(r.x + 14.0, r.y + 11.0, 14.0, 14.0),
            t.amber,
        );

        let close_r = Rect::new(r.x + r.w - 30.0, r.y + 6.0, 22.0, 24.0);
        let primary_row = state.latest.as_ref().and_then(|s| {
            s.processes
                .iter()
                .find(|p| velt_core::ProcessKey::from(*p) == primary.key)
        });
        let (act_label, act_action) = match (primary.kind, primary_row) {
            (velt_state::AnomalyKind::Memory | velt_state::AnomalyKind::RuleMemory, Some(p)) => (
                "修剪内存",
                UiAction::EmptyWorkingSetPid(p.pid, p.create_time),
            ),
            (velt_state::AnomalyKind::Hung, _) => {
                ("查看进程", UiAction::RevealAnomaly(primary.key))
            }
            _ => ("查看详情", UiAction::RevealAnomaly(primary.key)),
        };
        let act_w = 74.0;
        let loc_w = 70.0;
        let act_r = Rect::new((close_r.x - 6.0 - act_w).round(), r.y + 6.0, act_w, 24.0);
        let loc_r = Rect::new((act_r.x - 6.0 - loc_w).round(), r.y + 6.0, loc_w, 24.0);

        let proc_name = primary_row.map_or("进程", |p| p.name.as_str());
        self.label_buf.clear();
        let _ = write!(
            self.label_buf,
            "检测到 {} 项资源异常 · {} {}",
            alerts.len(),
            proc_name,
            primary.kind.label()
        );
        if primary.kind.is_memory() {
            let secs = primary.updated_ms.saturating_sub(primary.since_ms) / 1000;
            let _ = write!(self.label_buf, "（工作集 {secs}s 内由 ");
            write_mem_unit(&mut self.label_buf, primary.baseline_value, self.byte_unit);
            self.label_buf.push_str(" 升至 ");
            write_mem_unit(&mut self.label_buf, primary.current_value, self.byte_unit);
            if primary.current_value > primary.baseline_value {
                self.label_buf.push_str(" (+");
                write_mem_unit(
                    &mut self.label_buf,
                    primary.current_value - primary.baseline_value,
                    self.byte_unit,
                );
                self.label_buf.push(')');
            }
            self.label_buf.push('）');
        }
        let text_x = r.x + 34.0;
        let text_w = (loc_r.x - text_x - 10.0).max(40.0);
        self.painter.draw_text(
            &self.label_buf,
            Rect::new(text_x, r.y, text_w, r.h),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_1,
        );

        let allow_hover = !self.any_overlay_open() && !self.col_menu_open;
        let loc_hov = allow_hover && loc_r.contains(self.hover_pos.0, self.hover_pos.1);
        widgets::draw_card_frame(
            &self.painter,
            loc_r,
            5.0,
            if loc_hov { t.hover } else { t.surface },
            t.border_strong,
        );
        self.painter.draw_text(
            "定位进程",
            loc_r,
            FontStyle::Small,
            TextAlign::Center,
            &t.text_1,
        );
        self.push_hit(loc_r, UiAction::RevealAnomaly(primary.key));

        self.painter.fill_rounded_rect(act_r, 5.0, &t.ink);
        self.painter.draw_text(
            act_label,
            act_r,
            FontStyle::Small,
            TextAlign::Center,
            &t.ink_inv,
        );
        self.push_hit(act_r, act_action);

        let close_hov = allow_hover && close_r.contains(self.hover_pos.0, self.hover_pos.1);
        if close_hov {
            self.painter.fill_rounded_rect(close_r, 5.0, &t.hover);
        }
        self.painter.draw_text(
            "×",
            close_r,
            FontStyle::Body,
            TextAlign::Center,
            &if close_hov { t.text_1 } else { t.text_2 },
        );
        self.push_hit(close_r, UiAction::DismissAnomalyBanner);
    }

    #[inline(never)]
    pub(crate) fn draw_kpi_strip(&mut self, r: Rect, state: &AppState) {
        let t = self.theme;
        let line_y = (r.y + r.h).round() - 0.5;
        self.painter
            .draw_line(r.x, line_y, r.x + r.w, line_y, 1.0, &t.border);

        if self.kpi_key != Some((state.view_rev, self.byte_unit)) {
            let (cpu_v, cpu_s, mem_v, mem_s, dsk_v, dsk_s, net_v, gpu_v, gpu_s) =
                if let Some(snap) = &state.latest {
                    let s = &snap.summary;
                    (
                        s.cpu_rate().map_or_else(
                            || "待采样".to_owned(),
                            |cpu| format!("{:.1}%", Fixed::new(cpu)),
                        ),
                        format!("{:.2} GHz", Fixed::new(s.cpu_mhz as f64 / 1000.0)),
                        format_mem_unit(s.memory_used_bytes, self.byte_unit),
                        format!(
                            "/ {}",
                            format_mem_unit(s.memory_total_bytes, self.byte_unit)
                        ),
                        if s.disk_active_available {
                            format!("{:.1}%", Fixed::new(s.disk_active_percent))
                        } else {
                            "—".to_owned()
                        },
                        if s.disk_throughput_available {
                            format_rate_unit(s.disk_total_bytes_per_sec, self.byte_unit)
                        } else {
                            "—".to_owned()
                        },
                        s.network_rates().map_or_else(
                            || "—".to_owned(),
                            |(rx, tx)| format_rate_unit(rx.saturating_add(tx), self.byte_unit),
                        ),
                        if s.telemetry_pending {
                            "待采样".to_owned()
                        } else if s.gpu_name.is_empty() {
                            "—".to_owned()
                        } else {
                            format!("{:.1}%", Fixed::new(s.gpu_utilization_percent as f64))
                        },
                        if s.telemetry_pending {
                            "初始化中".to_owned()
                        } else if s.gpu_name.is_empty() {
                            "无独立 GPU".to_owned()
                        } else {
                            s.gpu_name.clone()
                        },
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

            self.kpi_text = [
                (cpu_v, cpu_s),
                (mem_v, mem_s),
                (dsk_v, dsk_s),
                (
                    net_v,
                    match state
                        .latest
                        .as_ref()
                        .map(|s| s.summary.network_availability())
                    {
                        Some(velt_core::NetworkAvailability::Unavailable) => "采集失败",
                        Some(velt_core::NetworkAvailability::Disconnected) => "已断开",
                        Some(velt_core::NetworkAvailability::Ready) => {
                            if state
                                .latest
                                .as_ref()
                                .is_some_and(|s| s.summary.process_net_access_denied)
                            {
                                "进程网速需管理员权限"
                            } else {
                                "实时"
                            }
                        }
                        _ => "待采样",
                    }
                    .to_owned(),
                ),
                (gpu_v, gpu_s),
            ];

            self.kpi_key = Some((state.view_rev, self.byte_unit));
        }
        let (cpu_pct, mem_pct, dsk_pct, net_pct, gpu_pct) = if let Some(snap) = &state.latest {
            let s = &snap.summary;
            let mp = if s.memory_total_bytes > 0 {
                (s.memory_used_bytes as f32 / s.memory_total_bytes as f32) * 100.0
            } else {
                0.0
            };
            let dp = if !s.disk_active_available {
                0.0
            } else {
                s.disk_active_percent.clamp(0.0, 100.0)
            };
            let np = if let Some((rx, tx)) = s.network_rates()
                && s.net_link_speed_bps > 0
            {
                (rx.max(tx) as f64 * 800.0 / s.net_link_speed_bps as f64).clamp(0.0, 100.0) as f32
            } else {
                0.0
            };
            let gp = if s.gpu_name.is_empty() || s.telemetry_pending {
                0.0
            } else {
                s.gpu_utilization_percent.clamp(0.0, 100.0)
            };
            (
                s.cpu_rate().unwrap_or_default().clamp(0.0, 100.0),
                mp,
                dp,
                np,
                gp,
            )
        } else {
            (0.0, 0.0, 0.0, 0.0, 0.0)
        };
        self.kpi_pct_targets = [cpu_pct, mem_pct, dsk_pct, net_pct, gpu_pct];
        let kpi_meta = [
            ("CPU", PerfMetric::Cpu, MetricKind::Cpu),
            ("内存", PerfMetric::Memory, MetricKind::Memory),
            ("磁盘", PerfMetric::Disk, MetricKind::Disk),
            ("网络", PerfMetric::Network, MetricKind::Network),
            ("GPU", PerfMetric::Gpu, MetricKind::Gpu),
        ];
        let mut cpu_hist_buf = [0.0f32; 60];
        let mut mem_hist_buf = [0.0f32; 60];
        let mut dsk_hist_buf = [0.0f32; 60];
        let mut net_hist_buf = [0.0f32; 60];
        let mut gpu_hist_buf = [0.0f32; 60];
        let cpu_hist = state.cpu_history.copy_values(&mut cpu_hist_buf);
        let mem_hist = state.mem_history.copy_values(&mut mem_hist_buf);
        let dsk_hist = state.disk_history.copy_values(&mut dsk_hist_buf);
        let net_hist = state.net_history.copy_values(&mut net_hist_buf);
        let gpu_hist = state.gpu_history.copy_values(&mut gpu_hist_buf);
        let kpi_series: [(&[f32], f32); 5] = [
            (cpu_hist, 100.0),
            (mem_hist, 100.0),
            (dsk_hist, 50.0),
            (net_hist, 10.0),
            (gpu_hist, 100.0),
        ];
        let pad_x = 24.0;
        let gap = 10.0;
        let card_w = ((r.w - pad_x * 2.0 - gap * 4.0) / 5.0).max(60.0);
        let card_h = (r.h - 12.0).max(60.0);
        for (i, ((val, sub), (lbl, pmetric, mkind))) in
            self.kpi_text.iter().zip(kpi_meta).enumerate()
        {
            let card_x = (r.x + pad_x + i as f32 * (card_w + gap)).round();
            let cell_r = Rect::new(card_x, r.y + 6.0, card_w.floor(), card_h);
            let hov =
                !self.any_overlay_open() && cell_r.contains(self.hover_pos.0, self.hover_pos.1);
            let mcol = t.metric_color(mkind);
            self.painter.draw_mist_shadow(cell_r, 12.0, 1.0);
            self.painter
                .fill_rounded_rect(cell_r, 12.0, &if hov { t.hover } else { t.panel });
            self.painter.stroke_rounded_rect(
                cell_r,
                12.0,
                1.0,
                &if hov { t.border_strong } else { t.border },
            );

            let inner_x = cell_r.x + 12.0;
            let inner_w = (cell_r.w - 24.0).max(24.0);
            let top_layout = compute_kpi_top_layout(inner_x, cell_r.y, inner_w, card_h);
            self.painter
                .fill_circle(inner_x + 3.5, cell_r.y + 15.5, 3.0, &mcol);
            self.painter.draw_text(
                lbl,
                top_layout.label_rect,
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            let (s_vals, s_max) = kpi_series[i];
            if let Some(spark_r) = top_layout.sparkline_rect {
                let tail = if s_vals.len() > top_layout.sample_count {
                    &s_vals[s_vals.len() - top_layout.sample_count..]
                } else {
                    s_vals
                };
                self.painter.draw_sparkline(spark_r, tail, s_max, 1.5, mcol);
            }
            let val_w = (inner_w * 0.58).max(56.0);
            self.painter.draw_text(
                val,
                Rect::new(inner_x, cell_r.y + 27.0, val_w, 24.0),
                FontStyle::KpiValue,
                TextAlign::Left,
                &t.text_1,
            );
            if inner_w > 96.0 {
                self.painter.draw_text(
                    sub,
                    Rect::new(
                        inner_x + val_w,
                        cell_r.y + 31.0,
                        (inner_w - val_w).max(12.0),
                        18.0,
                    ),
                    FontStyle::SmallMono,
                    TextAlign::Right,
                    &t.text_3,
                );
            }
            let bar_y = (cell_r.y + cell_r.h - 10.0).round();
            let anim_pct = self.anim_kpi_pct[i].clamp(0.0, 100.0);
            let bar_c = if i == 3 {
                mcol
            } else {
                widgets::threshold_metric_color(&t, anim_pct, mcol)
            };
            widgets::draw_progress_bar(
                &self.painter,
                &t,
                Rect::new(inner_x, bar_y, inner_w, 3.5),
                anim_pct,
                bar_c,
                2.0,
                0.5,
            );
            widgets::push_hit(
                &mut self.hit_regions,
                cell_r,
                UiAction::JumpPerfMetric(pmetric),
            );
        }
    }

    pub(crate) fn draw_process_context_dock(&mut self, r: Rect, row: &ProcessRow, is_pro: bool) {
        let t = self.theme;
        self.painter.fill_rect(r, &t.panel);
        let top_y = r.y.round() + 0.5;
        self.painter
            .draw_line(r.x, top_y, r.x + r.w, top_y, 1.0, &t.border);

        let btn_y = (r.y + (r.h - 26.0) * 0.5).round();
        let end_r = Rect::new(r.x + r.w - 18.0 - 74.0, btn_y, 74.0, 26.0);
        let sep_x = (end_r.x - 10.0).round() + 0.5;
        let mut cursor_x = sep_x - 10.0;

        if is_pro {
            let insp_r = Rect::new(cursor_x - 58.0, btn_y, 58.0, 26.0);
            self.draw_outline_btn(
                insp_r,
                "检查器",
                self.drawer_open,
                false,
                UiAction::ToggleDrawer,
            );
            cursor_x = insp_r.x - 6.0;
        }
        let eco_r = Rect::new(cursor_x - 66.0, btn_y, 66.0, 26.0);
        self.draw_outline_btn(
            eco_r,
            "效率模式",
            row.is_efficiency_mode,
            false,
            UiAction::SetEfficiencyModePid(row.pid, row.create_time, !row.is_efficiency_mode),
        );
        cursor_x = eco_r.x - 6.0;

        let susp_r = Rect::new(cursor_x - 54.0, btn_y, 54.0, 26.0);
        self.draw_outline_btn(
            susp_r,
            if row.is_suspended { "恢复" } else { "挂起" },
            row.is_suspended,
            false,
            UiAction::ToggleSuspendSelected,
        );
        self.painter.draw_line(
            sep_x,
            btn_y + 5.0,
            sep_x,
            btn_y + 21.0,
            1.0,
            &t.border_strong,
        );
        self.draw_outline_btn(end_r, "结束任务", false, true, UiAction::EndSelected);

        let icon_r = Rect::new(r.x + 18.0, (r.y + (r.h - 18.0) * 0.5).round(), 18.0, 18.0);
        self.draw_process_icon(&row.exe_path, icon_r);

        let info_x = icon_r.x + 26.0;
        let info_w = (susp_r.x - 12.0 - info_x).max(40.0);
        let mem_mb = row.memory_bytes as f64 / (1024.0 * 1024.0);
        let summary = format_text(
            &mut self.fmt_buf,
            format_args!(
                "{}  ·  PID {}  ·  CPU {:.1}%  ·  {:.1} MB",
                row.name,
                row.pid,
                Fixed::new(row.cpu_percent),
                Fixed::new(mem_mb)
            ),
        );
        self.painter.draw_text(
            summary,
            Rect::new(info_x, r.y, info_w, r.h),
            FontStyle::SmallMono,
            TextAlign::Left,
            &t.text_2,
        );
    }

    #[inline(never)]
    pub(crate) fn draw_process_subbar(&mut self, r: Rect, state: &AppState) {
        let t = self.theme;
        let line_y = (r.y + r.h).round() - 0.5;
        self.painter
            .draw_line(r.x, line_y, r.x + r.w, line_y, 1.0, &t.border);

        // Left: borderless underline filter tabs with cached live counts
        if self.subbar_counts_key != Some(state.view_rev) {
            self.cached_subbar_counts = if let Some(snap) = state.latest.as_ref() {
                let mut app = 0usize;
                let mut bg = 0usize;
                let mut sys = 0usize;
                let mut high = 0usize;
                for p in &snap.processes {
                    if p.group == velt_core::ProcessGroup::App {
                        app += 1;
                    } else if p.group == velt_core::ProcessGroup::Background {
                        bg += 1;
                    }
                    if p.category == velt_core::ProcessCategory::Windows
                        || p.group == velt_core::ProcessGroup::System
                    {
                        sys += 1;
                    }
                    if p.cpu_percent >= 3.0 || p.private_working_set >= 512 * 1024 * 1024 {
                        high += 1;
                    }
                }
                (true, snap.processes.len(), app, bg, sys, high)
            } else {
                (false, 0, 0, 0, 0, 0)
            };
            self.subbar_counts_key = Some(state.view_rev);
        }
        let (has_snap, all_cnt, app_cnt, bg_cnt, sys_cnt, high_cnt) = self.cached_subbar_counts;
        let show_counts = has_snap && r.w >= 680.0;
        let filters = [
            (
                ProcessFilter::All,
                "全部",
                all_cnt,
                if show_counts { 68.0 } else { 48.0 },
            ),
            (
                ProcessFilter::App,
                "应用",
                app_cnt,
                if show_counts { 64.0 } else { 48.0 },
            ),
            (
                ProcessFilter::Background,
                "后台",
                bg_cnt,
                if show_counts { 68.0 } else { 48.0 },
            ),
            (
                ProcessFilter::System,
                "系统应用",
                sys_cnt,
                if show_counts { 88.0 } else { 64.0 },
            ),
            (
                ProcessFilter::HighUsage,
                "高占用",
                high_cnt,
                if show_counts { 76.0 } else { 60.0 },
            ),
        ];

        let x = r.x + 24.0;
        let mut labels_buf = [0u8; 160];
        let mut label_spans = [(0usize, 0usize); 5];
        let mut cur = 0usize;
        if show_counts {
            for (i, &(_, lbl, cnt, _)) in filters.iter().enumerate() {
                let s = format_text(&mut self.fmt_buf, format_args!("{lbl} {cnt}"));
                let n = s.len().min(labels_buf.len() - cur);
                labels_buf[cur..cur + n].copy_from_slice(&s.as_bytes()[..n]);
                label_spans[i] = (cur, cur + n);
                cur += n;
            }
        }
        let tab_label = |i: usize, fallback: &'static str| -> &str {
            if show_counts {
                let (a, b) = label_spans[i];
                std::str::from_utf8(&labels_buf[a..b]).unwrap_or(fallback)
            } else {
                fallback
            }
        };
        let tab_items = [
            widgets::UnderlineTabItem {
                label: tab_label(0, filters[0].1),
                width: filters[0].3,
                active: !state.leak_filter_only && state.filter == filters[0].0,
            },
            widgets::UnderlineTabItem {
                label: tab_label(1, filters[1].1),
                width: filters[1].3,
                active: !state.leak_filter_only && state.filter == filters[1].0,
            },
            widgets::UnderlineTabItem {
                label: tab_label(2, filters[2].1),
                width: filters[2].3,
                active: !state.leak_filter_only && state.filter == filters[2].0,
            },
            widgets::UnderlineTabItem {
                label: tab_label(3, filters[3].1),
                width: filters[3].3,
                active: !state.leak_filter_only && state.filter == filters[3].0,
            },
            widgets::UnderlineTabItem {
                label: tab_label(4, filters[4].1),
                width: filters[4].3,
                active: !state.leak_filter_only && state.filter == filters[4].0,
            },
        ];
        let mut target_ul = widgets::draw_underline_tabs(
            &self.painter,
            &t,
            self.hover_pos,
            !self.any_overlay_open() && !self.col_menu_open,
            &mut self.hit_regions,
            x,
            r.y,
            r.h - 1.0,
            widgets::UnderlineTabsStyle {
                gap: 4.0,
                hover_radius: 0.0,
                active_font: FontStyle::BodyMedium,
                inactive_font: FontStyle::Small,
                hover_brighten: true,
                inactive_muted: false,
            },
            &tab_items,
            &mut |i| Some(UiAction::SetFilter(filters[i].0)),
        )
        .map_or((x + 8.0, 32.0), |(tx, tw)| {
            (tx + 8.0, (tw - 16.0).max(12.0))
        });

        let leak_count = state.leak_alerts().len();
        let tabs_end_x =
            x + filters.iter().map(|f| f.3).sum::<f32>() + (filters.len() as f32) * 4.0;
        let ctrl_y = (r.y + (r.h - 26.0) * 0.5).round();
        let pause_w = 64.0;
        let pause_r = Rect::new(r.x + r.w - 24.0 - pause_w, ctrl_y, pause_w, 26.0);

        if leak_count > 0 || state.leak_filter_only {
            let anom_w = if show_counts { 64.0 } else { 44.0 };
            if tabs_end_x + anom_w <= pause_r.x - 18.0 {
                let anom_r = Rect::new(tabs_end_x, r.y, anom_w, r.h - 1.0);
                let anom_lbl = if show_counts {
                    format_text(&mut self.fmt_buf, format_args!("异常 {leak_count}"))
                } else {
                    "异常"
                };
                self.painter.draw_text(
                    anom_lbl,
                    anom_r,
                    if state.leak_filter_only {
                        FontStyle::BodyMedium
                    } else {
                        FontStyle::Small
                    },
                    TextAlign::Center,
                    &t.amber,
                );
                self.push_hit(anom_r, UiAction::ToggleLeakFilter);
                if state.leak_filter_only {
                    target_ul = (anom_r.x + 8.0, (anom_r.w - 16.0).max(12.0));
                }
            }
        }

        self.filter_underline_target = target_ul;
        let ul_x = *self.filter_underline_x.get_or_insert(target_ul.0);
        let ul_w = *self.filter_underline_w.get_or_insert(target_ul.1);
        self.painter.fill_rounded_rect(
            Rect::new(ul_x.round(), r.y + r.h - 2.5, ul_w.round(), 2.0),
            1.0,
            &if state.leak_filter_only {
                t.amber
            } else {
                t.accent
            },
        );

        // Right: streamlined 3-control cluster (Normal|Pro + View menu + Live/Paused pill)
        let pause_hov = !self.any_overlay_open()
            && !self.col_menu_open
            && pause_r.contains(self.hover_pos.0, self.hover_pos.1);
        let pause_bg = if state.paused {
            D2D1_COLOR_F {
                r: t.amber.r,
                g: t.amber.g,
                b: t.amber.b,
                a: 0.14,
            }
        } else if pause_hov {
            t.hover
        } else {
            t.subtle
        };
        self.painter.fill_rounded_rect(pause_r, 13.0, &pause_bg);
        self.painter.stroke_rounded_rect(
            pause_r,
            13.0,
            1.0,
            &if state.paused { t.amber } else { t.border },
        );
        self.painter.fill_circle(
            pause_r.x + 11.0,
            pause_r.y + 13.0,
            3.0,
            &if state.paused { t.amber } else { t.accent },
        );
        let sample_lbl = if state.paused {
            "已冻结"
        } else {
            match self.sample_interval_ms {
                500 => "0.5s",
                2000 => "2.0s",
                _ => "1.0s",
            }
        };
        self.painter.draw_text(
            sample_lbl,
            Rect::new(pause_r.x + 18.0, pause_r.y, pause_r.w - 22.0, pause_r.h),
            FontStyle::SmallMono,
            TextAlign::Left,
            &if state.paused { t.amber } else { t.text_2 },
        );
        self.push_hit(pause_r, UiAction::TogglePause);
    }

    pub(crate) fn compute_process_column_widths(
        &self,
        hdr_w: f32,
        is_pro: bool,
    ) -> ProcessColumnWidths {
        let pid = if is_pro { self.col_w(0, 0, 60.0) } else { 0.0 };
        let status = if self.show_col_status {
            self.col_w(0, 1, 78.0)
        } else {
            0.0
        };
        let cpu = self.col_w(0, 2, if is_pro { 62.0 } else { 66.0 });
        let gpu = if self.show_col_gpu {
            self.col_w(0, 3, 56.0)
        } else {
            0.0
        };
        let mem = self.col_w(0, 4, if is_pro { 82.0 } else { 86.0 });
        let disk = if self.show_col_disk {
            self.col_w(0, 5, 76.0)
        } else {
            0.0
        };
        let net = if self.show_col_net {
            self.col_w(0, 6, 68.0)
        } else {
            0.0
        };
        let thr = if self.show_col_threads {
            self.col_w(0, 7, 78.0)
        } else {
            0.0
        };
        let port = if is_pro { 58.0 } else { 0.0 };
        let extra = extra_cols_total_width(self.proc_extra_cols);
        let fixed = pid + status + cpu + gpu + mem + disk + net + thr + port + extra;
        // The horizontal scroller already handles persisted and optional columns.
        // Preserve enough room for the expand affordance, icon and a useful name.
        let name = (hdr_w - fixed).max(154.0);
        ProcessColumnWidths {
            name,
            pid,
            status,
            cpu,
            gpu,
            mem,
            disk,
            net,
            thr,
            port,
        }
    }

    #[inline(never)]
    pub(crate) fn draw_process_list(
        &mut self,
        r: Rect,
        state: &AppState,
        items: &[ProcessListItem],
        is_pro: bool,
    ) {
        let t = self.theme;
        let viewport = r;
        let header_hits = self.hit_regions.len();
        let header_dbl = self.dbl_regions.len();
        let header_rclick = self.rclick_regions.len();
        let _table_clip = self.painter.push_clip(viewport);
        let band = Rect::new(
            viewport.x + 24.0,
            viewport.y,
            (viewport.w - 48.0).max(40.0),
            COLHDR_H,
        );
        self.painter.fill_rect(band, &fade_color(t.subtle, 0.62));
        let hline_y = (viewport.y + COLHDR_H).round() - 0.5;
        let hsplit = (band.w * 0.5).round();
        self.painter.fill_rect(
            Rect::new(band.x, hline_y, hsplit, 1.0),
            &fade_color(t.accent_fill_a, 0.35),
        );
        self.painter.fill_rect(
            Rect::new(band.x + hsplit, hline_y, (band.w - hsplit).max(0.0), 1.0),
            &fade_color(t.accent_fill_b, 0.22),
        );
        let mut hdr_r = Rect::new(
            r.x + 24.0,
            r.y + 4.0,
            (r.w - 48.0).max(40.0),
            COLHDR_H - 4.0,
        );

        let cols = self.compute_process_column_widths(hdr_r.w, is_pro);
        let content_w = cols.name
            + cols.pid
            + cols.status
            + cols.cpu
            + cols.gpu
            + cols.mem
            + cols.disk
            + cols.net
            + cols.thr
            + cols.port
            + extra_cols_total_width(self.proc_extra_cols)
            + 40.0;
        self.process_hscroll.viewport = viewport;
        self.process_hscroll.content_w = content_w;
        self.process_hscroll.offset = self
            .process_hscroll
            .offset
            .clamp(0.0, self.process_hscroll.max_scroll());
        let scroll_x = self.process_hscroll.offset.round();
        let bar_h = if content_w > viewport.w { 14.0 } else { 0.0 };
        let r = Rect::new(
            viewport.x - scroll_x,
            viewport.y,
            content_w,
            viewport.h - bar_h,
        );
        hdr_r.x -= scroll_x;
        hdr_r.w = content_w - 40.0;
        let (name_w, pid_w, status_w, cpu_w, gpu_w, mem_w, disk_w, net_w, thr_w, port_w) = (
            cols.name,
            cols.pid,
            cols.status,
            cols.cpu,
            cols.gpu,
            cols.mem,
            cols.disk,
            cols.net,
            cols.thr,
            cols.port,
        );

        let mut label_buf = std::mem::take(&mut self.label_buf);
        let name_label = if state.search_query.trim().is_empty() {
            "名称"
        } else {
            let shown = items
                .iter()
                .filter(|i| i.category_header.is_none() && !i.is_group_child)
                .count();
            let unit = if is_pro { "项" } else { "项（含组）" };
            format_text(&mut label_buf, format_args!("名称 · 匹配 {shown} {unit}"))
        };
        self.draw_sortable_col_header(
            state,
            SortColumn::Name,
            name_label,
            Rect::new(hdr_r.x, hdr_r.y, name_w, hdr_r.h),
            FontStyle::Small,
            TextAlign::Left,
            false,
            true,
        );
        self.label_buf = label_buf;
        let mut cx = hdr_r.x + name_w;
        let mut prev_col: Option<ColSide> = None;
        if is_pro {
            let cur = ColSide {
                col_idx: 0,
                default_w: 60.0,
                min_w: 56.0,
                max_w: 320.0,
            };
            self.push_col_divider(cx, hdr_r, 0, prev_col, Some(cur));
            prev_col = Some(cur);
            self.draw_sortable_col_header(
                state,
                SortColumn::Pid,
                "PID",
                Rect::new(cx, hdr_r.y, pid_w, hdr_r.h),
                FontStyle::SmallMono,
                TextAlign::Center,
                true,
                true,
            );
            cx += pid_w;
        }
        if self.show_col_status {
            let cur = ColSide {
                col_idx: 1,
                default_w: 78.0,
                min_w: 56.0,
                max_w: 320.0,
            };
            self.push_col_divider(cx, hdr_r, 0, prev_col, Some(cur));
            prev_col = Some(cur);
            self.draw_sortable_col_header(
                state,
                SortColumn::Status,
                "状态",
                Rect::new(cx, hdr_r.y, status_w, hdr_r.h),
                FontStyle::Small,
                TextAlign::Center,
                true,
                true,
            );
            cx += status_w;
        }
        let cpu_col = ColSide {
            col_idx: 2,
            default_w: 64.0,
            min_w: 56.0,
            max_w: 320.0,
        };
        self.push_col_divider(cx, hdr_r, 0, prev_col, Some(cpu_col));
        prev_col = Some(cpu_col);
        self.draw_sortable_col_header(
            state,
            SortColumn::Cpu,
            "CPU",
            Rect::new(cx, hdr_r.y, cpu_w, hdr_r.h),
            FontStyle::Small,
            TextAlign::Center,
            true,
            true,
        );
        cx += cpu_w;
        if self.show_col_gpu {
            let cur = ColSide {
                col_idx: 3,
                default_w: 56.0,
                min_w: 56.0,
                max_w: 320.0,
            };
            self.push_col_divider(cx, hdr_r, 0, prev_col, Some(cur));
            prev_col = Some(cur);
            self.draw_sortable_col_header(
                state,
                SortColumn::Gpu,
                "GPU",
                Rect::new(cx, hdr_r.y, gpu_w, hdr_r.h),
                FontStyle::Small,
                TextAlign::Center,
                true,
                true,
            );
            cx += gpu_w;
        }
        let mem_col = ColSide {
            col_idx: 4,
            default_w: 84.0,
            min_w: 56.0,
            max_w: 320.0,
        };
        self.push_col_divider(cx, hdr_r, 0, prev_col, Some(mem_col));
        prev_col = Some(mem_col);
        let mem_has_right =
            self.show_col_disk || self.show_col_net || self.show_col_threads || is_pro;
        self.draw_sortable_col_header(
            state,
            SortColumn::Memory,
            "内存",
            Rect::new(cx, hdr_r.y, mem_w, hdr_r.h),
            FontStyle::Small,
            TextAlign::Center,
            true,
            mem_has_right,
        );
        cx += mem_w;
        if self.show_col_disk {
            let cur = ColSide {
                col_idx: 5,
                default_w: 76.0,
                min_w: 56.0,
                max_w: 320.0,
            };
            self.push_col_divider(cx, hdr_r, 0, prev_col, Some(cur));
            prev_col = Some(cur);
            let disk_has_right = self.show_col_net || self.show_col_threads || is_pro;
            self.draw_sortable_col_header(
                state,
                SortColumn::Disk,
                "磁盘",
                Rect::new(cx, hdr_r.y, disk_w, hdr_r.h),
                FontStyle::Small,
                TextAlign::Center,
                true,
                disk_has_right,
            );
            cx += disk_w;
        }
        if self.show_col_net {
            let cur = ColSide {
                col_idx: 6,
                default_w: 68.0,
                min_w: 56.0,
                max_w: 320.0,
            };
            self.push_col_divider(cx, hdr_r, 0, prev_col, Some(cur));
            prev_col = Some(cur);
            let net_has_right = self.show_col_threads || is_pro;
            self.draw_sortable_col_header(
                state,
                SortColumn::Net,
                "网络",
                Rect::new(cx, hdr_r.y, net_w, hdr_r.h),
                FontStyle::Small,
                TextAlign::Center,
                true,
                net_has_right,
            );
            cx += net_w;
        }
        if self.show_col_threads {
            let cur = ColSide {
                col_idx: 7,
                default_w: 78.0,
                min_w: 56.0,
                max_w: 320.0,
            };
            self.push_col_divider(cx, hdr_r, 0, prev_col, Some(cur));
            self.draw_sortable_col_header(
                state,
                SortColumn::Threads,
                "线程",
                Rect::new(cx, hdr_r.y, thr_w, hdr_r.h),
                FontStyle::Small,
                TextAlign::Right,
                true,
                is_pro,
            );
            cx += thr_w;
        }
        if is_pro {
            self.draw_static_col_divider(cx, hdr_r);
            self.draw_sortable_col_header(
                state,
                SortColumn::Port,
                "端口",
                Rect::new(cx, hdr_r.y, port_w, hdr_r.h),
                FontStyle::Small,
                TextAlign::Center,
                true,
                self.proc_extra_cols != 0,
            );
            cx += port_w;
        }
        if self.proc_extra_cols != 0 {
            for spec in EXTRA_PROC_COLS {
                if (self.proc_extra_cols & spec.bit) == 0 {
                    continue;
                }
                self.draw_static_col_divider(cx, hdr_r);
                self.painter.draw_text(
                    spec.label,
                    Rect::new(cx + 4.0, hdr_r.y, (spec.width - 8.0).max(16.0), hdr_r.h),
                    FontStyle::Small,
                    spec.align,
                    &t.text_3,
                );
                cx += spec.width;
            }
        }
        self.clip_regions_since(header_hits, header_dbl, header_rclick, viewport);
        self.col_dividers.retain(|d| {
            d.table_id != 0 || (d.x >= viewport.x + 5.0 && d.x <= viewport.x + viewport.w - 5.0)
        });
        let list_y = r.y + COLHDR_H;
        let list_h = (r.y + r.h - list_y).max(1.0);
        self.list_scroll.viewport = Rect::new(viewport.x, list_y, viewport.w, list_h);
        let stride = self.row_height() + 1.0;
        self.list_scroll.content_h = items.len() as f32 * stride + 8.0;
        self.clamp_list_scroll(list_h, self.list_scroll.content_h);

        let first_idx = (self.list_scroll.offset / stride).floor().max(0.0) as usize;
        let visible_cnt = ((list_h / stride).ceil() as usize) + 2;
        let hit_start = self.hit_regions.len();
        let dbl_start = self.dbl_regions.len();
        let rclick_start = self.rclick_regions.len();
        let _clip = self.painter.push_clip(self.list_scroll.viewport);

        for (offset_i, item) in items.iter().enumerate().skip(first_idx).take(visible_cnt) {
            let ry = (list_y + 2.0 + (offset_i as f32) * stride - self.list_scroll.offset).round();
            if ry + self.row_height() < list_y || ry > r.y + r.h {
                continue;
            }
            if item.category_header.is_some() || item.is_group_child {
                continue;
            }
            if let Some(header) = item.category_header {
                let rr = Rect::new(r.x + 24.0, ry, r.w - 48.0, self.row_height());
                let hovered = !self.any_overlay_open()
                    && !self.col_menu_open
                    && rr.contains(self.hover_pos.0, self.hover_pos.1);
                self.push_hit(rr, UiAction::ToggleCategory(header.category));
                if hovered {
                    self.painter.fill_rounded_rect(rr, 8.0, &t.hover);
                }
                widgets::draw_chevron(
                    &self.painter,
                    Rect::new(rr.x + 10.0, rr.y, 18.0, rr.h),
                    !header.collapsed,
                    if hovered { t.text_1 } else { t.text_2 },
                );
                let label = format_text(
                    &mut self.fmt_buf,
                    format_args!("{} ({})", header.category.label(), header.count),
                );
                self.painter.draw_text(
                    label,
                    Rect::new(rr.x + 28.0, rr.y, (rr.w - 40.0).max(60.0), rr.h),
                    FontStyle::BodyMedium,
                    TextAlign::Left,
                    &t.text_2,
                );
                let line_y = (rr.y + rr.h).round() - 0.5;
                self.painter.draw_line(
                    rr.x + 10.0,
                    line_y,
                    rr.x + rr.w - 10.0,
                    line_y,
                    1.0,
                    &t.border,
                );
                continue;
            }
            let row = &item.row;
            let rr = Rect::new(r.x + 24.0, ry, r.w - 48.0, self.row_height());
            let identity = item.focus_key(state.mode);
            if let Some((pid, created)) = identity {
                self.push_hit(rr, UiAction::SelectProcess(pid, created));
            }
            let ctx_selected = identity.is_some() && self.context_process_instance() == identity;
            let selected =
                identity.is_some() && (state.selected_process == identity || ctx_selected);
            let hovered = !self.any_overlay_open()
                && !self.col_menu_open
                && rr.contains(self.hover_pos.0, self.hover_pos.1);

            if selected {
                self.painter.fill_rounded_rect(rr, 8.0, &t.selected);
                if ctx_selected {
                    self.draw_row_accent(rr);
                }
            } else if item.lifecycle == LifecycleState::New {
                self.painter.fill_rounded_rect(
                    rr,
                    8.0,
                    &D2D1_COLOR_F {
                        r: 0.09,
                        g: 0.64,
                        b: 0.29,
                        a: 0.11,
                    },
                );
            } else if item.lifecycle == LifecycleState::Exited {
                self.painter.fill_rounded_rect(
                    rr,
                    8.0,
                    &D2D1_COLOR_F {
                        r: 0.86,
                        g: 0.15,
                        b: 0.15,
                        a: 0.10,
                    },
                );
            } else if hovered {
                self.painter.fill_rounded_rect(rr, 8.0, &t.hover);
            }

            let indent = if item.is_group_child {
                22.0
            } else if state.tree_view {
                (row.depth as f32) * 16.0
            } else {
                0.0
            };
            let cell_x = rr.x + 10.0 + indent;

            let icon_r = Rect::new(cell_x + 20.0, rr.y + 9.0, 18.0, 18.0);
            self.draw_process_icon(&row.exe_path, icon_r);
            let aggregate = !is_pro && !item.is_group_child && row.child_count > 1;
            let anomaly_count = state.anomaly_count_for_row(row, aggregate);
            let is_watched = false;
            let inline_icons_w =
                if is_watched { 18.0 } else { 0.0 } + if anomaly_count > 0 { 18.0 } else { 0.0 };

            let (primary_raw, secondary_exe) = row.display_name();
            let has_group_count = !is_pro && !item.is_group_child && row.child_count > 1;
            let primary = if has_group_count {
                format_text(
                    &mut self.fmt_buf,
                    format_args!("{primary_raw}  ({})", row.child_count),
                )
            } else {
                primary_raw
            };

            let label_x = icon_r.x + icon_r.w + 8.0;
            let label_w = (rr.x + 10.0 + name_w - label_x - 8.0 - inline_icons_w).max(20.0);
            let primary_style = if selected {
                FontStyle::BodyMedium
            } else if item.is_group_child {
                FontStyle::Small
            } else {
                FontStyle::Body
            };
            let primary_color = if row.is_suspended {
                t.text_3
            } else if item.is_group_child {
                t.text_2
            } else {
                t.text_1
            };
            let mut primary_measured = self.painter.measure_text_width(primary_raw, primary_style);
            if has_group_count {
                self.label_buf.clear();
                let _ = write!(self.label_buf, "  ({})", row.child_count);
                primary_measured += self
                    .painter
                    .measure_text_width(&self.label_buf, primary_style);
            }
            let secondary_measured =
                secondary_exe.map(|exe| self.painter.measure_text_width(exe, FontStyle::Small));
            let cell_layout = if row.semantic_tag.is_empty() && secondary_exe.is_none() {
                NameCellLayout {
                    primary_rect_w: label_w,
                    tag_rect: None,
                    tag_text_rect: None,
                    secondary_rect: None,
                }
            } else {
                let tag_measured = (!row.semantic_tag.is_empty()).then(|| {
                    self.painter
                        .measure_text_width(&row.semantic_tag, FontStyle::Small)
                });
                layout_name_cell_segments(
                    label_x,
                    label_w,
                    primary_measured,
                    tag_measured,
                    secondary_measured,
                )
            };
            self.painter.draw_text(
                primary,
                Rect::new(label_x, rr.y, cell_layout.primary_rect_w, rr.h),
                primary_style,
                TextAlign::Left,
                &primary_color,
            );
            if let Some((pill_x, pill_w)) = cell_layout.tag_rect {
                let pill_bg = D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.055,
                };
                self.painter.fill_rounded_rect(
                    Rect::new(pill_x.round(), (rr.y + 9.0).round(), pill_w.round(), 18.0),
                    4.0,
                    &pill_bg,
                );
                if let Some((text_x, text_w)) = cell_layout.tag_text_rect {
                    self.painter.draw_text(
                        &row.semantic_tag,
                        Rect::new(text_x, rr.y, text_w, rr.h),
                        FontStyle::Small,
                        TextAlign::Left,
                        &t.text_2,
                    );
                }
            }
            let mut inline_x = if let (Some(exe), Some((sec_x, sec_w))) =
                (secondary_exe, cell_layout.secondary_rect)
            {
                let sec_measured = secondary_measured.unwrap_or(0.0);
                self.painter.draw_text(
                    exe,
                    Rect::new(sec_x, rr.y, sec_w, rr.h),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
                (sec_x + sec_measured.min(sec_w) + 6.0).round()
            } else if let Some((pill_x, pill_w)) = cell_layout.tag_rect {
                (pill_x + pill_w + 6.0).round()
            } else {
                (label_x + primary_measured.min(cell_layout.primary_rect_w) + 6.0).round()
            };
            let max_inline_x = (rr.x + 10.0 + name_w - inline_icons_w - 4.0).max(label_x);
            if inline_x > max_inline_x {
                inline_x = max_inline_x.round();
            }
            let inline_y = (rr.y + (rr.h - 13.0) * 0.5).round();
            if is_watched {
                self.painter.draw_ui_glyph(
                    UiGlyph::Eye,
                    Rect::new(inline_x, inline_y, 13.0, 13.0),
                    t.text_3,
                );
                inline_x += 17.0;
            }
            if anomaly_count > 0 {
                let key = velt_core::ProcessKey::new(row.pid, row.create_time);
                let affected = |a: &&velt_state::Anomaly| {
                    a.key == key
                        || (aggregate
                            && state.latest.as_ref().is_some_and(|s| {
                                s.processes.iter().any(|p| {
                                    velt_core::ProcessKey::from(p) == a.key
                                        && p.name.eq_ignore_ascii_case(&row.name)
                                })
                            }))
                };
                let worst = state
                    .leak_alerts()
                    .iter()
                    .filter(affected)
                    .max_by_key(|a| a.kind.severity());
                let color = if worst.is_some_and(|a| a.kind.severity() >= 2) {
                    t.danger
                } else {
                    t.amber
                };
                let warn_r = Rect::new(inline_x, inline_y, 13.0, 13.0);
                self.painter.draw_ui_glyph(UiGlyph::Warning, warn_r, color);
                if !self.any_overlay_open()
                    && Rect::new(warn_r.x - 3.0, rr.y, 19.0, rr.h)
                        .contains(self.hover_pos.0, self.hover_pos.1)
                {
                    let total = state.leak_alerts().iter().filter(affected).count();
                    if let Some(worst) = worst {
                        let _ = write!(
                            self.anomaly_hover_text,
                            "{anomaly_count} 个进程 · {} · 共 {total} 项异常",
                            worst.kind.label()
                        );
                    }
                }
            }

            let mut vx = rr.x + 10.0 + name_w;
            if is_pro {
                self.painter.draw_text(
                    format_text(&mut self.fmt_buf, format_args!("{}", row.pid)),
                    Rect::new(vx, rr.y, pid_w, rr.h),
                    FontStyle::Mono,
                    TextAlign::Center,
                    &t.text_3,
                );
                vx += pid_w;
            }
            if self.show_col_status {
                let status_style = if item.is_group_child {
                    FontStyle::Small
                } else {
                    FontStyle::Body
                };
                if row.is_hung {
                    self.painter.draw_text(
                        "无响应",
                        Rect::new(vx, rr.y, status_w, rr.h),
                        status_style,
                        TextAlign::Center,
                        &t.danger,
                    );
                } else if row.is_suspended {
                    self.painter.draw_text(
                        "已挂起",
                        Rect::new(vx, rr.y, status_w, rr.h),
                        status_style,
                        TextAlign::Center,
                        &t.amber,
                    );
                } else {
                    self.painter.draw_text(
                        "运行中",
                        Rect::new(vx, rr.y, status_w, rr.h),
                        status_style,
                        TextAlign::Center,
                        &t.text_3,
                    );
                }
                vx += status_w;
            }
            self.painter.draw_text(
                format_text(
                    &mut self.fmt_buf,
                    format_args!("{:.1}%", Fixed::new(row.cpu_percent)),
                ),
                Rect::new(vx, rr.y, cpu_w, rr.h),
                FontStyle::Mono,
                TextAlign::Center,
                &if row.cpu_percent >= 5.0 {
                    t.text_1
                } else {
                    t.text_2
                },
            );
            vx += cpu_w;
            if self.show_col_gpu {
                let gpu_txt = if row.gpu_percent >= 0.1 {
                    format_text(
                        &mut self.fmt_buf,
                        format_args!("{:.1}%", Fixed::new(row.gpu_percent)),
                    )
                } else {
                    "—"
                };
                self.painter.draw_text(
                    gpu_txt,
                    Rect::new(vx, rr.y, gpu_w, rr.h),
                    FontStyle::Mono,
                    TextAlign::Center,
                    &if row.gpu_percent >= 1.0 {
                        t.text_1
                    } else {
                        t.text_3
                    },
                );
                vx += gpu_w;
            }
            self.painter.draw_text(
                format_mem_unit_into(&mut self.fmt_buf, row.memory_bytes, self.byte_unit),
                Rect::new(vx, rr.y, mem_w, rr.h),
                FontStyle::Mono,
                TextAlign::Center,
                &t.text_2,
            );
            vx += mem_w;
            if self.show_col_disk {
                let dsk_txt = format_rate_unit_into(
                    &mut self.fmt_buf,
                    row.disk_bytes_per_sec,
                    self.byte_unit,
                );
                self.painter.draw_text(
                    dsk_txt,
                    Rect::new(vx, rr.y, disk_w, rr.h),
                    FontStyle::Mono,
                    TextAlign::Center,
                    &t.text_3,
                );
                vx += disk_w;
            }
            if self.show_col_net {
                let net_txt = if state.latest.as_ref().is_some_and(|s| {
                    s.summary.telemetry_pending
                        || s.summary
                            .pid_rates_pending
                            .contains(&velt_core::ProcessKey::new(row.pid, row.create_time))
                }) {
                    "待采样"
                } else if row.net_bps > 0 {
                    format_rate_unit_into(&mut self.fmt_buf, row.net_bps, self.byte_unit)
                } else if state
                    .latest
                    .as_ref()
                    .is_some_and(|s| s.summary.process_net_access_denied)
                {
                    "需管理员"
                } else {
                    "—"
                };
                self.painter.draw_text(
                    net_txt,
                    Rect::new(vx, rr.y, net_w, rr.h),
                    FontStyle::Mono,
                    TextAlign::Center,
                    &if row.net_bps > 0 { t.text_1 } else { t.text_3 },
                );
                vx += net_w;
            }
            if self.show_col_threads {
                let th_txt = format_text(&mut self.fmt_buf, format_args!("{}", row.threads));
                self.painter.draw_text(
                    th_txt,
                    Rect::new(vx, rr.y, (thr_w - 10.0).max(16.0), rr.h),
                    FontStyle::Mono,
                    TextAlign::Right,
                    &t.text_3,
                );
                vx += thr_w;
            }
            if is_pro {
                let (port_txt, port_color) = if let Some(p) = row.primary_port {
                    (
                        format_text(&mut self.fmt_buf, format_args!(":{p}")),
                        t.text_1,
                    )
                } else {
                    ("—", t.text_3)
                };
                self.painter.draw_text(
                    port_txt,
                    Rect::new(vx, rr.y, port_w, rr.h),
                    FontStyle::Mono,
                    TextAlign::Center,
                    &port_color,
                );
                vx += port_w;
            }
            if self.proc_extra_cols != 0 {
                self.draw_extra_proc_cells(row, vx, rr);
            }

            if item.lifecycle == LifecycleState::Exited {
                continue;
            }
            if identity.is_none() {
                continue;
            }
            let title_start = self.context_titles.len();
            let _ = write!(self.context_titles, "{} · PID {}", row.name, row.pid);
            self.rclick_regions.push(RClickRegion {
                rect: rr,
                title: title_start..self.context_titles.len(),
                target: ContextTarget::Process {
                    pid: row.pid,
                    create_time: row.create_time,
                    has_children: item.has_children,
                    is_expanded: item.is_expanded,
                    is_suspended: row.is_suspended,
                    has_exe: !row.exe_path.is_empty(),
                    has_window: !row.window_title.is_empty(),
                    is_watched: false,
                    is_explorer: row.name.eq_ignore_ascii_case("explorer.exe"),
                },
            });
        }
        drop(_clip);
        self.clip_regions_since(
            hit_start,
            dbl_start,
            rclick_start,
            self.list_scroll.viewport,
        );
        self.process_hscroll.draw(&self.painter, t);
    }

    fn draw_extra_proc_cells(&mut self, row: &ProcessRow, mut vx: f32, rr: Rect) {
        let t = self.theme;
        let now_secs = now_unix_secs();
        for spec in EXTRA_PROC_COLS {
            if (self.proc_extra_cols & spec.bit) == 0 {
                continue;
            }
            let cell_r = Rect::new(vx + 4.0, rr.y, (spec.width - 8.0).max(16.0), rr.h);
            let style = if spec.mono {
                FontStyle::SmallMono
            } else {
                FontStyle::Small
            };
            let mut color = t.text_3;
            let text: &str = match spec.bit {
                velt_core::EXTRA_COL_RUNTIME => {
                    if row.create_time <= 0 {
                        "—"
                    } else {
                        const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
                        let start_unix =
                            (row.create_time as u64 / 10_000_000).saturating_sub(EPOCH_DIFF_SECS);
                        let secs = now_secs.saturating_sub(start_unix);
                        let d = secs / 86_400;
                        let h = (secs % 86_400) / 3600;
                        let m = (secs % 3600) / 60;
                        let s = secs % 60;
                        if d > 0 {
                            format_text(&mut self.fmt_buf, format_args!("{d}d {h}h"))
                        } else if h > 0 {
                            format_text(&mut self.fmt_buf, format_args!("{h}h {m}m"))
                        } else if m > 0 {
                            format_text(&mut self.fmt_buf, format_args!("{m}m {s}s"))
                        } else {
                            format_text(&mut self.fmt_buf, format_args!("{s}s"))
                        }
                    }
                }
                velt_core::EXTRA_COL_KERNEL_USER_CPU => format_text(
                    &mut self.fmt_buf,
                    format_args!(
                        "{:.1}%/{:.1}%",
                        Fixed::new(row.kernel_percent),
                        Fixed::new(row.user_percent)
                    ),
                ),
                velt_core::EXTRA_COL_CONTEXT_SWITCHES => {
                    if row.context_switches >= 1_000_000 {
                        format_text(
                            &mut self.fmt_buf,
                            format_args!(
                                "{:.1}M",
                                Fixed::new(row.context_switches as f64 / 1_000_000.0)
                            ),
                        )
                    } else if row.context_switches >= 1_000 {
                        format_text(
                            &mut self.fmt_buf,
                            format_args!(
                                "{:.1}K",
                                Fixed::new(row.context_switches as f64 / 1_000.0)
                            ),
                        )
                    } else {
                        format_text(&mut self.fmt_buf, format_args!("{}", row.context_switches))
                    }
                }
                velt_core::EXTRA_COL_HARD_FAULTS => {
                    format_text(&mut self.fmt_buf, format_args!("{}", row.hard_faults))
                }
                velt_core::EXTRA_COL_PAGED_POOL => {
                    if row.paged_pool_bytes == 0 {
                        "—"
                    } else {
                        format_mem_unit_into(
                            &mut self.fmt_buf,
                            row.paged_pool_bytes,
                            self.byte_unit,
                        )
                    }
                }
                velt_core::EXTRA_COL_NON_PAGED_POOL => {
                    if row.non_paged_pool_bytes == 0 {
                        "—"
                    } else {
                        format_mem_unit_into(
                            &mut self.fmt_buf,
                            row.non_paged_pool_bytes,
                            self.byte_unit,
                        )
                    }
                }
                velt_core::EXTRA_COL_GPU_DEDICATED => {
                    if row.gpu_dedicated_bytes == 0 {
                        "—"
                    } else {
                        color = t.text_2;
                        format_mem_unit_into(
                            &mut self.fmt_buf,
                            row.gpu_dedicated_bytes,
                            self.byte_unit,
                        )
                    }
                }
                velt_core::EXTRA_COL_GPU_SHARED => {
                    if row.gpu_shared_bytes == 0 {
                        "—"
                    } else {
                        format_mem_unit_into(
                            &mut self.fmt_buf,
                            row.gpu_shared_bytes,
                            self.byte_unit,
                        )
                    }
                }
                velt_core::EXTRA_COL_COMMAND_LINE => {
                    if row.command_line.is_empty() {
                        "—"
                    } else {
                        color = t.text_2;
                        &row.command_line
                    }
                }
                velt_core::EXTRA_COL_ARCH => {
                    if row.arch.is_empty() {
                        "—"
                    } else {
                        &row.arch
                    }
                }
                velt_core::EXTRA_COL_ELEVATED => {
                    if row.is_elevated() {
                        color = t.text_1;
                        "是"
                    } else {
                        "否"
                    }
                }
                velt_core::EXTRA_COL_FILE_VERSION => {
                    if row.file_version.is_empty() {
                        "—"
                    } else {
                        &row.file_version
                    }
                }
                velt_core::EXTRA_COL_POWER_USAGE => {
                    let (label, lvl) = row.power_usage_level();
                    if lvl >= 3 {
                        color = t.amber;
                    } else if lvl >= 2 {
                        color = t.text_1;
                    }
                    label
                }
                _ => "—",
            };
            self.painter
                .draw_text(text, cell_r, style, spec.align, &color);
            vx += spec.width;
        }
    }

    #[inline(never)]
    pub(crate) fn draw_col_menu(&mut self, tree_view: bool) {
        let t = self.theme;
        let cols_r = self.col_menu_anchor;
        self.push_hit(
            Rect::new(0.0, 0.0, self.width, self.height),
            UiAction::ToggleColMenu,
        );
        let pop_w = 168.0;
        let pop_h = 328.0;
        let pop_x =
            (cols_r.x + cols_r.w - pop_w).clamp(12.0, (self.width - pop_w - 12.0).max(12.0));
        let pop_r = Rect::new(pop_x, cols_r.y + cols_r.h + 4.0, pop_w, pop_h);
        self.painter.draw_shadow_rounded_rect(pop_r, 9.0, 0.85);
        widgets::draw_card_frame(&self.painter, pop_r, 9.0, t.surface, t.border_strong);
        self.push_hit(pop_r, UiAction::None);

        let tree_ir = Rect::new(pop_r.x + 6.0, pop_r.y + 6.0, pop_w - 12.0, 28.0);
        if tree_ir.contains(self.hover_pos.0, self.hover_pos.1) {
            self.painter.fill_rounded_rect(tree_ir, 6.0, &t.hover);
        }
        self.painter.draw_text(
            if tree_view { "✓" } else { "" },
            Rect::new(tree_ir.x + 6.0, tree_ir.y, 16.0, tree_ir.h),
            FontStyle::Small,
            TextAlign::Center,
            &t.accent,
        );
        self.painter.draw_text(
            "父子进程树",
            Rect::new(tree_ir.x + 24.0, tree_ir.y, tree_ir.w - 28.0, tree_ir.h),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_1,
        );
        self.push_hit(tree_ir, UiAction::ToggleTreeView);

        let sep_y = (pop_r.y + 39.0).round() + 0.5;
        self.painter.draw_line(
            pop_r.x + 10.0,
            sep_y,
            pop_r.x + pop_w - 10.0,
            sep_y,
            1.0,
            &t.border,
        );

        let col_items = [
            (0usize, "状态", self.show_col_status),
            (1, "GPU %", self.show_col_gpu),
            (2, "磁盘速率", self.show_col_disk),
            (3, "网络速率", self.show_col_net),
            (4, "线程 / 句柄", self.show_col_threads),
        ];
        for (idx, lbl, on) in col_items {
            let ir = Rect::new(
                pop_r.x + 6.0,
                pop_r.y + 44.0 + idx as f32 * 30.0,
                pop_w - 12.0,
                28.0,
            );
            let hov = ir.contains(self.hover_pos.0, self.hover_pos.1);
            if hov {
                self.painter.fill_rounded_rect(ir, 6.0, &t.hover);
            }
            self.painter.draw_text(
                if on { "✓" } else { "" },
                Rect::new(ir.x + 6.0, ir.y, 16.0, ir.h),
                FontStyle::Small,
                TextAlign::Center,
                &t.accent,
            );
            self.painter.draw_text(
                lbl,
                Rect::new(ir.x + 24.0, ir.y, ir.w - 28.0, ir.h),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_1,
            );
            self.push_hit(ir, UiAction::ToggleProcCol(idx));
        }

        let sep2_y = (pop_r.y + 198.0).round() + 0.5;
        self.painter.draw_line(
            pop_r.x + 10.0,
            sep2_y,
            pop_r.x + pop_w - 10.0,
            sep2_y,
            1.0,
            &t.border,
        );
        let ops = [
            (0usize, "运行新任务...", UiAction::OpenRunModal),
            (
                1,
                "导出当前页为 CSV…",
                UiAction::ExportCsv(ActiveTab::Processes),
            ),
            (
                3,
                if self.proc_leak_filter {
                    "✓ 仅显示异常进程"
                } else {
                    "仅显示异常进程"
                },
                UiAction::ToggleLeakFilter,
            ),
        ];
        for (idx, lbl, action) in ops {
            let ir = Rect::new(
                pop_r.x + 6.0,
                pop_r.y + 204.0 + idx as f32 * 30.0,
                pop_w - 12.0,
                28.0,
            );
            if ir.contains(self.hover_pos.0, self.hover_pos.1) {
                self.painter.fill_rounded_rect(ir, 6.0, &t.hover);
            }
            self.painter.draw_text(
                lbl,
                Rect::new(ir.x + 10.0, ir.y, ir.w - 16.0, ir.h),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_1,
            );
            self.push_hit(ir, action);
        }
    }

    #[inline(never)]
    pub(crate) fn draw_pro_drawer(&mut self, r: Rect, state: &AppState, items: &[ProcessListItem]) {
        let t = self.theme;
        self.drawer_panel_rect = r;
        self.painter.fill_rect(r, &t.panel);
        let div_x = r.x.round() + 0.5;
        self.painter
            .draw_line(div_x, r.y, div_x, r.y + r.h, 1.0, &t.border);

        let close_r = Rect::new(r.x + r.w - 14.0 - 24.0, r.y + 12.0, 24.0, 24.0);
        let close_hovered = !self.any_overlay_open()
            && !self.col_menu_open
            && close_r.contains(self.hover_pos.0, self.hover_pos.1);
        if close_hovered {
            self.painter.fill_rounded_rect(
                close_r,
                6.0,
                &if self.mouse_down { t.selected } else { t.hover },
            );
        }
        self.painter.draw_text(
            "×",
            close_r,
            FontStyle::BodyMedium,
            TextAlign::Center,
            &if close_hovered { t.text_1 } else { t.text_3 },
        );
        self.push_hit(close_r, UiAction::CloseDrawer);

        let key = (state.view_rev, state.selected_process);
        if self.selected_row_key != Some(key) {
            self.selected_row_index = state.selected_process.and_then(|identity| {
                items
                    .iter()
                    .position(|i| i.focus_key(state.mode) == Some(identity))
            });
            self.selected_row_key = Some(key);
        }
        let selected_row = self
            .selected_row_index
            .and_then(|i| items.get(i))
            .map(|i| &i.row);

        let Some(row) = selected_row else {
            self.painter.draw_text(
                "请在左侧选择一个可见进程",
                r,
                FontStyle::Small,
                TextAlign::Center,
                &t.text_3,
            );
            return;
        };

        let top_h = 120.0;
        let px = r.x + 16.0;
        let pw = r.w - 32.0;

        let icon_box = Rect::new(px, r.y + 13.0, 28.0, 28.0);
        widgets::draw_card_frame(&self.painter, icon_box, 6.0, t.subtle, t.border);
        let icon_r = Rect::new(icon_box.x + 5.0, icon_box.y + 5.0, 18.0, 18.0);
        self.draw_process_icon(&row.exe_path, icon_r);

        let arch = if row.arch.is_empty() {
            "x64"
        } else {
            &row.arch
        };
        let integrity = if row.integrity.is_empty() {
            "—"
        } else {
            &row.integrity
        };

        let title_x = icon_box.x + icon_box.w + 10.0;
        let title_w = (close_r.x - title_x - 8.0).max(60.0);
        self.painter.draw_text(
            &row.name,
            Rect::new(title_x, r.y + 10.0, title_w, 20.0),
            FontStyle::BodyMedium,
            TextAlign::Left,
            &t.text_1,
        );
        let subtitle = if !row.desc.is_empty() {
            row.desc.as_ref()
        } else if !row.window_title.is_empty() {
            row.window_title.as_str()
        } else {
            arch
        };
        self.painter.draw_text(
            subtitle,
            Rect::new(title_x, r.y + 29.0, title_w, 16.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );

        let (trust_badge, trust_col) = self
            .selected_trust
            .as_ref()
            .filter(|(pid, _)| *pid == row.pid)
            .map(|(_, tr)| match &tr.status {
                SignatureStatus::Verified => {
                    if tr.path_anomaly.is_some() {
                        ("路径异常", t.amber)
                    } else {
                        ("已签名", t.success)
                    }
                }
                SignatureStatus::Unsigned => ("未签名", t.text_3),
                SignatureStatus::Invalid(_) => ("签名无效", t.danger),
                SignatureStatus::Unknown => ("未知", t.text_3),
            })
            .unwrap_or(("校验中", t.text_3));

        let meta_prefix = format_text(
            &mut self.fmt_buf,
            format_args!(
                "PID {} · PPID {} · {} · 完整性 {} · ",
                row.pid, row.ppid, arch, integrity
            ),
        );
        let prefix_w = self
            .painter
            .measure_text_width(meta_prefix, FontStyle::SmallMono)
            .min((pw - 48.0).max(40.0));
        self.painter.draw_text(
            meta_prefix,
            Rect::new(px, r.y + 52.0, prefix_w + 4.0, 16.0),
            FontStyle::SmallMono,
            TextAlign::Left,
            &t.text_3,
        );
        self.painter.draw_text(
            trust_badge,
            Rect::new(
                px + prefix_w + 2.0,
                r.y + 52.0,
                (pw - prefix_w - 2.0).max(36.0),
                16.0,
            ),
            FontStyle::Small,
            TextAlign::Left,
            &trust_col,
        );

        let is_watched = false;
        let act_y = r.y + 78.0;
        let q1 = Rect::new(px, act_y, 68.0, 28.0);
        let q2 = Rect::new(px + 74.0, act_y, 78.0, 28.0);
        let q_dir = Rect::new(px + 158.0, act_y, 28.0, 28.0);
        let q3_w = 96.0_f32.min((pw - 190.0).max(78.0));
        let q3 = Rect::new(px + pw - q3_w, act_y, q3_w, 28.0);
        self.draw_outline_icon_btn(
            q1,
            if row.is_suspended {
                UiGlyph::Play
            } else {
                UiGlyph::Pause
            },
            if row.is_suspended { "恢复" } else { "挂起" },
            row.is_suspended,
            false,
            UiAction::ToggleSuspendSelected,
        );
        self.draw_outline_icon_btn(
            q2,
            UiGlyph::Eye,
            if is_watched { "追踪中" } else { "追踪" },
            is_watched,
            false,
            UiAction::ToggleWatchProcessPid(row.pid, row.create_time),
        );
        widgets::draw_card_frame(&self.painter, q_dir, 6.0, t.surface, t.border_strong);
        self.painter.draw_ui_glyph(
            UiGlyph::Folder,
            Rect::new(q_dir.x + 7.0, q_dir.y + 7.0, 14.0, 14.0),
            t.text_2,
        );
        self.push_hit(q_dir, UiAction::OpenSelectedLocation);
        self.draw_outline_icon_btn(
            q3,
            UiGlyph::Stop,
            "结束进程树",
            false,
            true,
            UiAction::EndTreeSelected,
        );

        let tabs_y = (r.y + top_h).round() + 0.5;
        self.painter
            .draw_line(r.x, tabs_y, r.x + r.w, tabs_y, 1.0, &t.border);

        let tabs_h = 34.0;
        let tab_w = (r.w - 24.0) / 3.0;
        let mod_label = if self.selected_modules.is_empty() {
            "模块"
        } else {
            format_text(
                &mut self.fmt_buf,
                format_args!("模块 ({})", self.selected_modules.len()),
            )
        };
        let drawer_tabs = [
            widgets::UnderlineTabItem {
                label: "概览",
                width: tab_w,
                active: state.drawer_tab == DrawerTab::Overview,
            },
            widgets::UnderlineTabItem {
                label: mod_label,
                width: tab_w,
                active: state.drawer_tab == DrawerTab::Modules,
            },
            widgets::UnderlineTabItem {
                label: "线程 & 句柄",
                width: tab_w,
                active: state.drawer_tab == DrawerTab::ThreadsHandles,
            },
        ];
        widgets::draw_underline_tabs(
            &self.painter,
            &t,
            self.hover_pos,
            false,
            &mut self.hit_regions,
            r.x + 12.0,
            tabs_y,
            tabs_h,
            widgets::UnderlineTabsStyle {
                gap: 0.0,
                hover_radius: 0.0,
                active_font: FontStyle::Small,
                inactive_font: FontStyle::Small,
                hover_brighten: false,
                inactive_muted: true,
            },
            &drawer_tabs,
            &mut |i| {
                Some(UiAction::SetDrawerTab(match i {
                    0 => DrawerTab::Overview,
                    1 => DrawerTab::Modules,
                    _ => DrawerTab::ThreadsHandles,
                }))
            },
        );
        // Sliding drawer tab indicator
        let ind_x = r.x + 12.0 + self.dtab_indicator_x * tab_w + 6.0;
        let ind_y = (tabs_y + tabs_h - 1.5).round();
        self.painter
            .draw_line(ind_x, ind_y, ind_x + tab_w - 12.0, ind_y, 2.0, &t.ink);

        let body_y = (tabs_y + tabs_h).round() + 0.5;
        self.painter
            .draw_line(r.x, body_y, r.x + r.w, body_y, 1.0, &t.border);

        let body_r = Rect::new(
            px,
            body_y + 12.0,
            (r.w - 22.0).max(100.0),
            (r.y + r.h - body_y - 16.0).max(1.0),
        );
        if self.detail_loading {
            self.painter.draw_text(
                "正在读取进程信息…",
                body_r,
                FontStyle::Small,
                TextAlign::Center,
                &t.text_3,
            );
            return;
        }
        let mut body_r = body_r;
        if let Some(message) = self.detail_notice {
            self.painter.draw_text(
                message,
                Rect::new(body_r.x, body_r.y, body_r.w, 22.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.amber,
            );
            body_r.y += 24.0;
            body_r.h = (body_r.h - 24.0).max(1.0);
        }
        match state.drawer_tab {
            DrawerTab::Overview => self.draw_drawer_overview(body_r, state, row),
            DrawerTab::Modules => self.draw_drawer_modules(body_r),
            DrawerTab::ThreadsHandles => self.draw_drawer_threads_and_handles(body_r, row),
        }
    }

    pub(crate) fn draw_drawer_scrollbar(&self, list_r: Rect, content_h: f32) {
        self.drawer_scroll
            .draw_drawer_scrollbar(&self.painter, self.theme, list_r, content_h);
    }

    #[inline(never)]
    pub(crate) fn draw_drawer_overview(&mut self, r: Rect, state: &AppState, row: &ProcessRow) {
        let mut label_buf = std::mem::take(&mut self.label_buf);
        let t = self.theme;
        // Keep elapsed time frozen with the displayed snapshot, including paused sampling.
        let time_key = (row.create_time, state.view_rev);
        if self.process_time_key != Some(time_key) {
            self.process_time_text = format!(
                "{} · {}",
                format_filetime_local(row.create_time),
                format_process_uptime(row.create_time)
            );
            self.process_time_key = Some(time_key);
        }
        let cores = self
            .selected_detail
            .as_ref()
            .filter(|d| d.pid == row.pid)
            .map(|d| d.system_affinity_mask.count_ones().min(16) as usize)
            .unwrap_or(8);
        let core_rows = cores.div_ceil(4);
        let key = velt_core::ProcessKey::new(row.pid, row.create_time);
        let rule_count = state.leak_detector.memory_rule_matches(key).count();
        let extra_rule_height = |kind| {
            if kind == velt_state::AnomalyKind::RuleMemory {
                rule_count as f32 * 20.0
            } else {
                0.0
            }
        };
        let pending_rates = state
            .latest
            .as_ref()
            .is_some_and(|s| s.summary.pid_rates_pending.contains(&key));
        let leak_card_h = state
            .leak_detector
            .alerts_for(key)
            .map(|alert| 180.0 + extra_rule_height(alert.kind))
            .sum::<f32>()
            + if pending_rates { 24.0 } else { 0.0 };
        let cw = (r.w - 16.0).max(80.0);
        let content_h = 520.0 + 210.0 + leak_card_h + core_rows as f32 * 30.0 + 16.0;
        self.drawer_scroll.viewport = r;
        self.drawer_scroll.content_h = content_h;
        self.clamp_drawer_scroll(r.h, content_h);

        let hit_start = self.hit_regions.len();
        let dbl_start = self.dbl_regions.len();
        let rclick_start = self.rclick_regions.len();
        let _clip = self.painter.push_clip(r);

        let mut y = r.y - self.drawer_scroll.offset;
        let mut buf = std::mem::take(&mut self.fmt_buf);

        if pending_rates {
            self.painter.draw_text(
                "此实例的网络 / GPU 速率尚未就绪",
                Rect::new(r.x, y, cw, 20.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.amber,
            );
            y += 24.0;
        }
        for alert in state.leak_detector.alerts_for(key) {
            let card_r = Rect::new(r.x, y, cw, 170.0 + extra_rule_height(alert.kind));
            let color = if alert.kind.severity() >= 2 {
                t.danger
            } else {
                t.amber
            };
            self.painter.fill_rounded_rect(card_r, 8.0, &t.subtle);
            let title = format_text(
                &mut buf,
                format_args!("{} · {}", alert.kind.label(), alert.phase.label()),
            );
            self.painter.draw_text(
                title,
                Rect::new(r.x + 10.0, y + 8.0, cw - 20.0, 18.0),
                FontStyle::BodyMedium,
                TextAlign::Left,
                &color,
            );
            label_buf.clear();
            let _ = write!(
                label_buf,
                "{} 秒 · ",
                alert.updated_ms.saturating_sub(alert.since_ms) / 1000
            );
            write_anomaly_value(&mut label_buf, alert.kind, alert.baseline_value);
            label_buf.push_str(" → ");
            write_anomaly_value(&mut label_buf, alert.kind, alert.current_value);
            self.painter.draw_text(
                &label_buf,
                Rect::new(r.x + 10.0, y + 30.0, cw - 20.0, 18.0),
                FontStyle::SmallMono,
                TextAlign::Left,
                &t.text_2,
            );
            label_buf.clear();
            if alert.kind == velt_state::AnomalyKind::Hung {
                label_buf.push_str("恢复条件：连续响应 5 秒");
            } else {
                label_buf.push_str("触发 ≥ ");
                write_anomaly_value(&mut label_buf, alert.kind, alert.threshold);
                label_buf.push_str(" · 恢复 ≤ ");
                write_anomaly_value(&mut label_buf, alert.kind, alert.recovery_threshold);
            }
            self.painter.draw_text(
                &label_buf,
                Rect::new(r.x + 10.0, y + 51.0, cw - 20.0, 18.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_2,
            );
            self.painter.draw_text(
                alert.kind.threshold_label(),
                Rect::new(r.x + 10.0, y + 72.0, cw - 20.0, 18.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            if alert.kind == velt_state::AnomalyKind::RuleMemory {
                for (id, threshold) in state.leak_detector.memory_rule_matches(key) {
                    label_buf.clear();
                    let _ = write!(label_buf, "规则 #{id} · ≥ ");
                    write_anomaly_value(&mut label_buf, alert.kind, threshold);
                    self.painter.draw_text(
                        &label_buf,
                        Rect::new(r.x + 10.0, y + 92.0, cw - 20.0, 18.0),
                        FontStyle::Small,
                        TextAlign::Left,
                        &t.text_2,
                    );
                    y += 20.0;
                }
            }
            let action = anomaly_suggestion(alert, row);
            self.draw_outline_btn(
                Rect::new(r.x + 10.0, y + 99.0, cw - 20.0, 26.0),
                action.0,
                false,
                false,
                action.1,
            );
            let bw = (cw - 28.0) / 2.0;
            self.draw_outline_btn(
                Rect::new(r.x + 10.0, y + 132.0, bw, 26.0),
                if alert.muted {
                    "本实例已静音"
                } else {
                    "本实例静音"
                },
                alert.muted,
                false,
                UiAction::MuteAnomaly(key),
            );
            self.draw_outline_btn(
                Rect::new(r.x + 18.0 + bw, y + 132.0, bw, 26.0),
                "忽略此程序",
                false,
                false,
                UiAction::IgnoreAnomalyProgram(key),
            );
            y += 180.0;
        }

        let c3_w = cw / 3.0;
        let user_str = if row.user.is_empty() {
            "—"
        } else {
            &row.user
        };
        self.draw_kv(Rect::new(r.x, y, c3_w, 34.0), "用户", user_str, false);
        self.draw_kv(
            Rect::new(r.x + c3_w, y, c3_w, 34.0),
            "会话",
            format_text(&mut buf, format_args!("Session {}", row.session_id)),
            true,
        );
        let energy_lbl = if row.is_efficiency_mode {
            "效率"
        } else if row.cpu_percent >= 12.0 || row.gpu_percent >= 15.0 {
            "高"
        } else if row.cpu_percent >= 2.0 || row.gpu_percent >= 2.0 {
            "中"
        } else {
            "低"
        };
        self.draw_kv(
            Rect::new(r.x + c3_w * 2.0, y, c3_w, 34.0),
            "能耗评估",
            energy_lbl,
            false,
        );
        y += 46.0;
        self.painter.draw_line(
            r.x,
            y.round() + 0.5,
            r.x + cw,
            y.round() + 0.5,
            1.0,
            &t.border,
        );
        y += 12.0;

        let c2_w = cw * 0.5;
        label_buf.clear();
        write_mem_unit(&mut label_buf, row.memory_bytes, self.byte_unit);
        label_buf.push_str(" / ");
        write_mem_unit(&mut label_buf, row.commit_bytes, self.byte_unit);
        self.draw_kv(
            Rect::new(r.x, y, c2_w, 34.0),
            "私有工作集 / 提交",
            &label_buf,
            true,
        );
        self.draw_kv(
            Rect::new(r.x + c2_w, y, c2_w, 34.0),
            "CPU 内核 / 用户态",
            format_text(
                &mut buf,
                format_args!(
                    "{:.1}% / {:.1}%",
                    Fixed::new(row.kernel_percent),
                    Fixed::new(row.user_percent)
                ),
            ),
            true,
        );
        y += 44.0;
        label_buf.clear();
        write_mem_unit(&mut label_buf, row.read_total_bytes, self.byte_unit);
        label_buf.push_str(" / ");
        write_mem_unit(&mut label_buf, row.write_total_bytes, self.byte_unit);
        self.draw_kv(
            Rect::new(r.x, y, c2_w, 34.0),
            "累计 I/O 读 / 写",
            &label_buf,
            true,
        );
        self.draw_kv(
            Rect::new(r.x + c2_w, y, c2_w, 34.0),
            "线程 / 句柄",
            format_text(&mut buf, format_args!("{} / {}", row.threads, row.handles)),
            true,
        );
        y += 44.0;
        let trust_ref = self
            .selected_trust
            .as_ref()
            .filter(|(pid, _)| *pid == row.pid)
            .map(|(_, tr)| tr);
        self.draw_kv(
            Rect::new(r.x, y, c2_w, 34.0),
            "启动时间 · 运行时长",
            &self.process_time_text,
            true,
        );
        let pub_r = Rect::new(r.x + c2_w, y, c2_w, 34.0);
        self.painter.draw_text(
            "发布者与签名",
            Rect::new(pub_r.x, pub_r.y, pub_r.w, 14.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );
        let (pub_verified, pub_text) = match trust_ref {
            Some(tr) => match (&tr.status, tr.signer.as_deref()) {
                (SignatureStatus::Verified, Some(signer)) => (true, signer),
                (SignatureStatus::Verified, None) => (true, "已签名 (可信)"),
                (SignatureStatus::Unsigned, _) => (false, "未签名"),
                (SignatureStatus::Invalid(_), Some(signer)) => (false, signer),
                (SignatureStatus::Invalid(_), None) => (false, "签名无效"),
                (SignatureStatus::Unknown, _) => (false, "未知"),
            },
            None => (false, "校验中…"),
        };
        if pub_verified {
            self.painter.draw_ui_glyph(
                UiGlyph::ShieldCheck,
                Rect::new(pub_r.x, pub_r.y + 18.0, 13.0, 13.0),
                t.success,
            );
            self.painter.draw_text(
                pub_text,
                Rect::new(
                    pub_r.x + 17.0,
                    pub_r.y + 16.0,
                    (pub_r.w - 20.0).max(20.0),
                    18.0,
                ),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_1,
            );
        } else {
            self.painter.draw_text(
                pub_text,
                Rect::new(pub_r.x, pub_r.y + 16.0, (pub_r.w - 4.0).max(20.0), 18.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_2,
            );
        }
        self.fmt_buf = buf;
        y += 46.0;
        self.painter.draw_line(
            r.x,
            y.round() + 0.5,
            r.x + cw,
            y.round() + 0.5,
            1.0,
            &t.border,
        );
        y += 14.0;

        self.painter.draw_text(
            "可执行文件路径",
            Rect::new(r.x, y, 120.0, 16.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );
        let copy_r = Rect::new(r.x + cw - 48.0, y, 48.0, 16.0);
        self.painter.draw_ui_glyph(
            UiGlyph::Copy,
            Rect::new(copy_r.x, copy_r.y + 2.0, 12.0, 12.0),
            t.text_2,
        );
        self.painter.draw_text(
            "复制",
            Rect::new(copy_r.x + 14.0, copy_r.y, 34.0, 16.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_2,
        );
        self.push_hit(copy_r, UiAction::CopyCommandLine);
        y += 22.0;

        let cmd_r = Rect::new(r.x, y, cw, 52.0);
        widgets::draw_card_frame(&self.painter, cmd_r, 7.0, t.subtle, t.border);
        let exe_text = if !row.exe_path.is_empty() {
            row.exe_path.as_ref()
        } else {
            self.selected_detail
                .as_ref()
                .filter(|d| d.pid == row.pid)
                .map(|d| {
                    if !d.exe_path.is_empty() {
                        d.exe_path.as_str()
                    } else if !d.command_line.is_empty() {
                        d.command_line.as_str()
                    } else {
                        "—"
                    }
                })
                .unwrap_or("—")
        };
        self.painter.draw_text(
            exe_text,
            Rect::new(cmd_r.x + 8.0, cmd_r.y + 6.0, cmd_r.w - 16.0, cmd_r.h - 12.0),
            FontStyle::SmallMonoWrap,
            TextAlign::Left,
            &t.text_2,
        );
        y += 62.0;

        let quick_w = ((cw - 6.0) / 2.0).max(60.0);
        let eco_r = Rect::new(r.x, y, quick_w, 26.0);
        let trim_r = Rect::new(r.x + quick_w + 6.0, y, quick_w, 26.0);
        self.draw_outline_icon_btn(
            eco_r,
            UiGlyph::Leaf,
            "效率模式",
            row.is_efficiency_mode,
            false,
            UiAction::SetEfficiencyModePid(row.pid, row.create_time, !row.is_efficiency_mode),
        );
        self.draw_outline_icon_btn(
            trim_r,
            UiGlyph::Scissors,
            "修剪内存",
            false,
            false,
            UiAction::EmptyWorkingSetPid(row.pid, row.create_time),
        );
        y += 34.0;

        let sha_r = Rect::new(r.x, y, cw, 24.0);
        self.draw_outline_btn(
            sha_r,
            "复制 SHA-256",
            false,
            false,
            UiAction::CopyProcessSha256Pid(row.pid),
        );
        y += 34.0;

        let cur_prio = self
            .selected_detail
            .as_ref()
            .filter(|d| d.pid == row.pid)
            .map(|d| d.priority_class);
        let prio_label = match cur_prio {
            Some(PriorityClass::Idle) => "低",
            Some(PriorityClass::BelowNormal) => "低于正常",
            Some(PriorityClass::Normal) => "正常",
            Some(PriorityClass::AboveNormal) => "高于正常",
            Some(PriorityClass::High) => "高",
            Some(PriorityClass::Realtime) => "实时",
            None => "—",
        };
        self.painter.draw_text(
            "CPU 调度优先级",
            Rect::new(r.x, y, 120.0, 16.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );
        self.painter.draw_text(
            prio_label,
            Rect::new(r.x + cw - 80.0, y, 80.0, 16.0),
            FontStyle::SmallMono,
            TextAlign::Right,
            &t.text_2,
        );
        y += 22.0;

        let p_seg = Rect::new(r.x, y, cw, 26.0);
        let prio_items = [
            widgets::SegmentItem {
                label: "低",
                active: cur_prio == Some(PriorityClass::Idle),
                width: None,
            },
            widgets::SegmentItem {
                label: "低于正常",
                active: cur_prio == Some(PriorityClass::BelowNormal),
                width: None,
            },
            widgets::SegmentItem {
                label: "正常",
                active: cur_prio == Some(PriorityClass::Normal),
                width: None,
            },
            widgets::SegmentItem {
                label: "高于正常",
                active: cur_prio == Some(PriorityClass::AboveNormal),
                width: None,
            },
            widgets::SegmentItem {
                label: "高",
                active: cur_prio == Some(PriorityClass::High),
                width: None,
            },
        ];
        widgets::draw_segmented_control(
            &self.painter,
            &t,
            self.hover_pos,
            false,
            &mut self.hit_regions,
            p_seg,
            &prio_items,
            widgets::SegmentStyle::Compact,
            FontStyle::Small,
            &mut |i| {
                UiAction::SetPrioritySelected(match i {
                    0 => PriorityClass::Idle,
                    1 => PriorityClass::BelowNormal,
                    2 => PriorityClass::Normal,
                    3 => PriorityClass::AboveNormal,
                    _ => PriorityClass::High,
                })
            },
        );
        y += 40.0;

        let _ = y;
        drop(_clip);
        self.clip_regions_since(hit_start, dbl_start, rclick_start, r);
        self.draw_drawer_scrollbar(r, content_h);
        self.label_buf = label_buf;
    }

    #[inline(never)]
    pub(crate) fn draw_drawer_threads_and_handles(&mut self, r: Rect, row: &ProcessRow) {
        let t = self.theme;
        let cw = (r.w - 16.0).max(80.0);
        let thread_hdr_h = 22.0;
        let thread_stride = 42.0;
        let handle_hdr_h = 26.0;
        let handle_stride = 34.0;
        let threads_len = self.selected_threads.len();
        let handles_len = self.selected_handles.len();

        let threads_block_h = if threads_len == 0 {
            28.0
        } else {
            threads_len as f32 * thread_stride
        };
        let handles_block_h = if handles_len == 0 {
            28.0
        } else {
            handles_len as f32 * handle_stride
        };
        let content_h =
            thread_hdr_h + threads_block_h + 10.0 + handle_hdr_h + handles_block_h + 6.0;
        self.drawer_scroll.viewport = r;
        self.drawer_scroll.content_h = content_h;
        let max_scroll = (content_h - r.h).max(0.0);
        if self.drawer_scroll.offset > max_scroll {
            self.drawer_scroll.offset = max_scroll;
            self.drawer_scroll.target = max_scroll;
        }

        let hit_start = self.hit_regions.len();
        let dbl_start = self.dbl_regions.len();
        let rclick_start = self.rclick_regions.len();
        let _clip = self.painter.push_clip(r);

        let mut y = (r.y - self.drawer_scroll.offset).round();
        if y + 16.0 >= r.y && y <= r.y + r.h {
            self.painter.draw_text(
                format_text(&mut self.fmt_buf, format_args!("线程 ({})", row.threads)),
                Rect::new(r.x, y, 160.0, 16.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            self.painter.draw_text(
                "TID · 状态 · 控制",
                Rect::new(r.x + cw - 130.0, y, 130.0, 16.0),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_3,
            );
        }
        y += thread_hdr_h;

        if threads_len == 0 {
            if y + 24.0 >= r.y && y <= r.y + r.h {
                self.painter.draw_text(
                    self.detail_notice.unwrap_or("未返回线程"),
                    Rect::new(r.x, y, cw, 24.0),
                    FontStyle::Small,
                    TextAlign::Center,
                    &t.text_3,
                );
            }
            y += 28.0;
        } else {
            let mut idx = 0usize;
            while idx < threads_len {
                let ry = y + idx as f32 * thread_stride;
                if ry + 38.0 >= r.y && ry <= r.y + r.h {
                    let th = &self.selected_threads[idx];
                    let mr = Rect::new(r.x, ry, cw, 38.0);
                    self.painter.fill_rounded_rect(mr, 7.0, &t.subtle);
                    let st = match th.state {
                        ThreadState::Running => "Running",
                        ThreadState::Ready => "Ready",
                        ThreadState::Waiting => "Waiting",
                        ThreadState::Standby => "Standby",
                        ThreadState::Terminated => "Terminated",
                        ThreadState::Transition => "Transition",
                        ThreadState::Initialized => "Init",
                        ThreadState::Unknown => "Unknown",
                    };
                    let btn_w = 42.0;
                    let text_w = (mr.w - btn_w - 72.0).max(60.0);
                    self.painter.draw_text(
                        format_text(&mut self.fmt_buf, format_args!("TID {} · {}", th.tid, st)),
                        Rect::new(mr.x + 9.0, mr.y + 3.0, text_w, 16.0),
                        FontStyle::SmallMono,
                        TextAlign::Left,
                        &t.text_1,
                    );
                    let cpu_ms = (th.kernel_time_100ns + th.user_time_100ns) / 10_000;
                    self.painter.draw_text(
                        format_text(
                            &mut self.fmt_buf,
                            format_args!("P{} · {cpu_ms}ms · {}", th.priority, th.wait_reason),
                        ),
                        Rect::new(mr.x + 9.0, mr.y + 19.0, text_w, 15.0),
                        FontStyle::SmallMono,
                        TextAlign::Left,
                        &t.text_3,
                    );
                    let is_suspended = th.wait_reason == "Suspended";
                    let btn_r = Rect::new(mr.x + mr.w - btn_w - 8.0, mr.y + 8.0, btn_w, 22.0);
                    let (btn_lbl, btn_act) = if is_suspended {
                        ("恢复", UiAction::ResumeThread(th.tid))
                    } else {
                        ("暂停", UiAction::SuspendThread(th.tid))
                    };
                    self.draw_outline_btn(btn_r, btn_lbl, false, false, btn_act);
                }
                idx += 1;
            }
            y += threads_len as f32 * thread_stride;
        }

        y += 10.0;
        if y + 18.0 >= r.y && y <= r.y + r.h {
            self.painter.draw_text(
                format_text(
                    &mut self.fmt_buf,
                    format_args!(
                        "文件句柄 & 端口 ({}) {}",
                        handles_len,
                        if handles_len > 0 {
                            self.handles_notice.unwrap_or("")
                        } else {
                            ""
                        }
                    ),
                ),
                Rect::new(r.x, y + 4.0, cw, 16.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
        }
        y += handle_hdr_h;

        if handles_len == 0 {
            if y + 24.0 >= r.y && y <= r.y + r.h {
                self.painter.draw_text(
                    self.handles_notice.unwrap_or("未返回文件句柄或端口"),
                    Rect::new(r.x, y, cw, 24.0),
                    FontStyle::Small,
                    TextAlign::Center,
                    &t.text_3,
                );
            }
        } else {
            for (idx, h) in self.selected_handles.iter().enumerate() {
                let ry = y + idx as f32 * handle_stride;
                if ry + 30.0 < r.y || ry > r.y + r.h {
                    continue;
                }
                let mr = Rect::new(r.x, ry, cw, 30.0);
                self.painter.fill_rounded_rect(mr, 7.0, &t.subtle);
                let badge_r = Rect::new(mr.x + 8.0, mr.y + 5.0, 52.0, 20.0);
                self.draw_mini_badge(badge_r, &h.kind);
                self.painter.draw_text(
                    &h.target,
                    Rect::new(badge_r.x + 58.0, mr.y, (mr.w - 74.0).max(40.0), mr.h),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_2,
                );
            }
        }

        drop(_clip);
        self.clip_regions_since(hit_start, dbl_start, rclick_start, r);
        self.draw_drawer_scrollbar(r, content_h);
    }

    #[inline(never)]
    pub(crate) fn draw_drawer_modules(&mut self, r: Rect) {
        let t = self.theme;
        let cw = (r.w - 16.0).max(80.0);
        self.painter.draw_text(
            format_text(
                &mut self.fmt_buf,
                format_args!("已加载模块 ({})", self.selected_modules.len()),
            ),
            Rect::new(r.x, r.y, 160.0, 16.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );
        self.painter.draw_text(
            "基址 · 大小",
            Rect::new(r.x + cw - 120.0, r.y, 120.0, 16.0),
            FontStyle::SmallMono,
            TextAlign::Right,
            &t.text_3,
        );
        let list_r = Rect::new(r.x, r.y + 24.0, r.w, (r.h - 24.0).max(1.0));
        if self.selected_modules.is_empty() {
            self.painter.draw_text(
                self.detail_notice.unwrap_or("当前没有已加载模块"),
                Rect::new(list_r.x, list_r.y + 16.0, cw, 24.0),
                FontStyle::Small,
                TextAlign::Center,
                &t.text_3,
            );
            return;
        }
        let stride = 34.0;
        let content_h = self.selected_modules.len() as f32 * stride + 4.0;
        self.drawer_scroll.viewport = list_r;
        self.drawer_scroll.content_h = content_h;
        let max_scroll = (content_h - list_r.h).max(0.0);
        if self.drawer_scroll.offset > max_scroll {
            self.drawer_scroll.offset = max_scroll;
            self.drawer_scroll.target = max_scroll;
        }
        let first_idx = (self.drawer_scroll.offset / stride).floor().max(0.0) as usize;
        let visible_cnt = ((list_r.h / stride).ceil() as usize) + 2;

        let _clip = self.painter.push_clip(list_r);
        for (idx, m) in self
            .selected_modules
            .iter()
            .enumerate()
            .skip(first_idx)
            .take(visible_cnt)
        {
            let ry = (list_r.y + idx as f32 * stride - self.drawer_scroll.offset).round();
            if ry + 30.0 < list_r.y || ry > list_r.y + list_r.h {
                continue;
            }
            let mr = Rect::new(list_r.x, ry, cw, 30.0);
            self.painter.fill_rounded_rect(mr, 7.0, &t.subtle);
            let meta_w = 132.0;
            self.painter.draw_text(
                &m.name,
                Rect::new(mr.x + 9.0, mr.y, (mr.w - meta_w - 18.0).max(60.0), mr.h),
                FontStyle::SmallMono,
                TextAlign::Left,
                &t.text_1,
            );
            self.fmt_buf.clear();
            let _ = write!(self.fmt_buf, "0x{:X} · ", m.base_addr);
            write_mem(&mut self.fmt_buf, u64::from(m.size_bytes));
            self.painter.draw_text(
                &self.fmt_buf,
                Rect::new(mr.x + mr.w - meta_w - 8.0, mr.y, meta_w, mr.h),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_3,
            );
        }
        drop(_clip);
        self.draw_drawer_scrollbar(list_r, content_h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kpi_inner_w_for_window(win_w: f32) -> f32 {
        let content_w = (win_w - SIDEBAR_W).max(200.0);
        let pad_x = 24.0;
        let gap = 10.0;
        let card_w = ((content_w - pad_x * 2.0 - gap * 3.0) / 4.0)
            .max(60.0)
            .floor();
        (card_w - 24.0).max(24.0)
    }

    #[test]
    fn kpi_sparkline_scales_monotonically_and_never_overlaps_across_viewports() {
        let viewports = [720.0_f32, 960.0, 1280.0, 1920.0, 2560.0];
        let mut prev_w = 0.0_f32;
        let inner_x = 12.0_f32;
        let card_y = 6.0_f32;
        let card_h = (KPI_H - 12.0).max(60.0);

        for win_w in viewports {
            let inner_w = kpi_inner_w_for_window(win_w);
            let layout = compute_kpi_top_layout(inner_x, card_y, inner_w, card_h);
            let spark = layout
                .sparkline_rect
                .unwrap_or_else(|| panic!("expected sparkline at window width {win_w}"));

            assert!(
                spark.w > prev_w,
                "sparkline width should grow monotonically: {prev_w} -> {} at {win_w}",
                spark.w
            );
            prev_w = spark.w;

            let label_right = layout.label_rect.x + layout.label_rect.w;
            assert!(
                spark.x >= label_right + KPI_SPARK_MIN_GAP - 0.01,
                "sparkline overlaps or crowds label at {win_w}: label_right={label_right}, spark_x={}",
                spark.x
            );
            assert!(
                (spark.x + spark.w - (inner_x + inner_w)).abs() < 0.01,
                "sparkline should align to card right padding at {win_w}"
            );
            assert!(
                spark.y >= card_y + 6.0 && spark.y + spark.h <= card_y + 26.0,
                "sparkline should stay cleanly in top row above value text at {win_w}"
            );
            assert!(
                (12.0..=17.0).contains(&spark.h),
                "sparkline height out of range at {win_w}: {}",
                spark.h
            );
        }

        let ultra_narrow = compute_kpi_top_layout(inner_x, card_y, 50.0, card_h);
        assert!(
            ultra_narrow.sparkline_rect.is_none(),
            "sparkline must hide gracefully when inner_w is too narrow"
        );
    }
}
