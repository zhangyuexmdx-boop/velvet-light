//! Local model page: runtimes, tokens per second, power and VRAM projects.

use crate::painter::{FontStyle, Rect, TextAlign};
use crate::theme::Theme;
use crate::*;
use velt_ai::{AiPhase, AiSnapshot, ProjectGroup, RuntimeStatus, RuntimeView};
use velt_state::AppState;

const RUNTIME_CARD_H: f32 = 78.0;
const RUNTIME_GAP: f32 = 8.0;
const PROJECT_ROW_H: f32 = 28.0;

impl VeltUi {
    #[inline(never)]
    pub(crate) fn draw_models_tab(&mut self, r: Rect, state: &AppState) {
        let body = self.draw_page_header(
            r,
            "AI 模型",
            "本地推理服务的显存、功耗与吞吐 · 曲线记录最近 3 分钟",
            "",
        );
        let t = self.theme;
        let inner = Rect::new(
            body.x + 24.0,
            body.y + 14.0,
            (body.w - 48.0).max(240.0),
            (body.h - 28.0).max(120.0),
        );

        let Some(snapshot) = self.ai.clone() else {
            self.draw_ai_empty(inner, "正在扫描本地模型服务…", &t);
            return;
        };
        if snapshot.phase == AiPhase::Scanning {
            self.draw_ai_empty(inner, "正在扫描本地模型服务…", &t);
            return;
        }

        let kpi_h = 74.0;
        self.draw_ai_kpis(Rect::new(inner.x, inner.y, inner.w, kpi_h), &snapshot, &t);

        let mut content_y = inner.y + kpi_h + 16.0;
        let mut content_h = (inner.y + inner.h - content_y).max(120.0);
        let model_row_h = 86.0;
        if content_h > model_row_h + 220.0 && snapshot.active_models() > 0 {
            self.draw_ai_model_cards(
                Rect::new(inner.x, content_y, inner.w, model_row_h),
                &snapshot,
                &t,
            );
            content_y += model_row_h + 16.0;
            content_h = (inner.y + inner.h - content_y).max(120.0);
        }
        if inner.w < 820.0 {
            let runtime_h = (content_h * 0.44).max(150.0);
            let left = Rect::new(inner.x, content_y, inner.w, runtime_h);
            let right = Rect::new(
                inner.x,
                content_y + runtime_h + 14.0,
                inner.w,
                (content_h - runtime_h - 14.0).max(100.0),
            );
            self.draw_ai_runtimes(left, &snapshot, &t);
            self.draw_ai_projects(right, &snapshot, state, &t);
        } else {
            let left_w = (inner.w * 0.44).clamp(300.0, 440.0);
            let left = Rect::new(inner.x, content_y, left_w, content_h);
            let right = Rect::new(
                inner.x + left_w + 16.0,
                content_y,
                (inner.w - left_w - 16.0).max(220.0),
                content_h,
            );
            self.draw_ai_runtimes(left, &snapshot, &t);
            self.draw_ai_projects(right, &snapshot, state, &t);
        }
    }

    fn draw_ai_empty(&self, rect: Rect, message: &str, t: &Theme) {
        self.painter.fill_rounded_rect(rect, 10.0, &t.panel);
        self.painter.stroke_rounded_rect(rect, 10.0, 1.0, &t.border);
        self.painter.draw_text(
            message,
            Rect::new(
                rect.x + 20.0,
                rect.y + rect.h * 0.5 - 10.0,
                rect.w - 40.0,
                20.0,
            ),
            FontStyle::Body,
            TextAlign::Center,
            &t.text_3,
        );
    }

    fn draw_ai_kpis(&mut self, rect: Rect, snapshot: &AiSnapshot, t: &Theme) {
        let gap = 10.0;
        let gpu = snapshot.gpu.as_ref();
        let power = gpu
            .and_then(|gpu| gpu.power_watts)
            .map_or_else(|| "—".to_owned(), |watts| format!("{watts:.0} W"));
        let power_sub = gpu.map_or_else(
            || "无功率传感器".to_owned(),
            |gpu| {
                let temp = gpu
                    .temp_celsius
                    .map_or_else(String::new, |temp| format!(" · {temp}°C"));
                format!("{}{}", gpu.utilization_percent.round(), temp)
            },
        );
        let vram = gpu.map_or_else(|| "—".to_owned(), |gpu| fmt_gib(gpu.vram_used_bytes));
        let vram_sub = gpu.map_or_else(
            || "无显存数据".to_owned(),
            |gpu| {
                format!(
                    "共 {} · 预留 {} MB",
                    fmt_gib(gpu.vram_total_bytes),
                    snapshot.reserve_mib
                )
            },
        );
        let alloc = format!("{:.1} GB", snapshot.headroom_mib as f64 / 1024.0);
        let tokens = if snapshot.total_tokens_per_sec > 0.0 {
            format!("{:.0}", snapshot.total_tokens_per_sec)
        } else {
            "—".to_owned()
        };
        let token_sub = format!("tok/s · AI 显存 {}", fmt_gib(snapshot.total_ai_vram_bytes));

        // metric id selects the inline sparkline: 0 power, 1 VRAM, 3 tokens.
        let mut cards_data = vec![
            ("GPU 功耗", power, power_sub, Some(0u8)),
            ("显存占用", vram, vram_sub, Some(1)),
            (
                "可分配",
                alloc,
                format!(
                    "{} 个项目 · {} 进程",
                    snapshot.group_count, snapshot.process_count
                ),
                None,
            ),
            ("模型吞吐", tokens, token_sub, Some(3)),
        ];
        if rect.w < 740.0 {
            cards_data.truncate(3);
        }
        let cards = cards_data.len();
        let width = (rect.w - gap * (cards as f32 - 1.0)) / cards as f32;
        for (index, (label, value, sub, metric)) in cards_data.iter().enumerate() {
            let card = Rect::new(rect.x + (width + gap) * index as f32, rect.y, width, rect.h);
            self.painter.draw_mist_shadow(card, 12.0, 1.0);
            self.painter.fill_rounded_rect(card, 12.0, &t.panel);
            self.painter.stroke_rounded_rect(card, 12.0, 1.0, &t.border);
            self.painter.fill_circle(
                card.x + 17.0,
                card.y + 16.0,
                5.0,
                &fade_color(t.accent_fill_b, 0.22),
            );
            self.painter
                .fill_circle(card.x + 17.0, card.y + 16.0, 2.6, &t.accent_fill_b);
            self.painter.draw_text(
                label,
                Rect::new(card.x + 26.0, card.y + 8.0, card.w - 38.0, 16.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            let chart_slot = (card.w * 0.42).clamp(28.0, 120.0);
            let text_w = (card.w - chart_slot - 30.0).max(38.0);
            self.painter.draw_text(
                value,
                Rect::new(card.x + 12.0, card.y + 26.0, text_w, 26.0),
                FontStyle::KpiValue,
                TextAlign::Left,
                &t.text_1,
            );
            self.painter.draw_text(
                sub,
                Rect::new(card.x + 12.0, card.y + 52.0, card.w - 24.0, 14.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            if let Some(metric) = metric {
                let (history, max_value, color) = match metric {
                    0 => (
                        &snapshot.power_history,
                        spark_max(snapshot.power_history.as_slice(), 50.0),
                        t.accent,
                    ),
                    1 => {
                        let total = gpu.map_or(1.0, |gpu| {
                            (gpu.vram_total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)) as f32
                        });
                        let color = if snapshot.pressure() == "crit" {
                            t.danger
                        } else {
                            t.accent
                        };
                        (&snapshot.vram_history, total.max(1.0), color)
                    }
                    _ => (
                        &snapshot.token_history,
                        spark_max(snapshot.token_history.as_slice(), 10.0),
                        t.success,
                    ),
                };
                let chart = Rect::new(
                    card.x + card.w - chart_slot - 12.0,
                    card.y + 12.0,
                    chart_slot,
                    (card.h - 46.0).max(18.0),
                );
                self.painter
                    .draw_sparkline(chart, history.as_slice(), max_value, 1.4, color);
            }
        }
    }

    /// One porcelain card per loaded model instance, in a single responsive row.
    #[inline(never)]
    fn draw_ai_model_cards(&mut self, rect: Rect, snapshot: &AiSnapshot, t: &Theme) {
        let total = snapshot.active_models();
        if total == 0 || rect.w < 240.0 {
            return;
        }
        let gap = 10.0;
        let cols = (((rect.w + gap) / 230.0).floor() as usize).clamp(2, 4);
        let show = total.min(cols);
        let overflow = total.saturating_sub(show);
        let slots = if overflow > 0 { cols } else { show };
        let card_w = ((rect.w - gap * (slots as f32 - 1.0)) / slots as f32).max(120.0);

        let mut drawn = 0usize;
        for runtime in &snapshot.runtimes {
            let loaded = runtime.models.iter().filter(|model| model.loaded).count();
            for model in runtime.models.iter().filter(|model| model.loaded) {
                let card = Rect::new(
                    rect.x + (card_w + gap) * drawn as f32,
                    rect.y,
                    card_w,
                    rect.h,
                );
                let active = runtime.running > 0 && loaded == 1;
                let (status, dot) = if active {
                    ("运行中", t.success)
                } else {
                    ("已挂载", t.amber)
                };
                self.painter.draw_mist_shadow(card, 12.0, 0.9);
                self.painter.fill_rounded_rect(card, 12.0, &t.panel);
                self.painter.stroke_rounded_rect(card, 12.0, 1.0, &t.border);
                self.painter.fill_rounded_rect(
                    Rect::new(card.x + 1.0, card.y + 12.0, 2.5, (card.h - 24.0).max(6.0)),
                    1.25,
                    &if active { t.accent_fill_a } else { t.border },
                );
                if active {
                    self.painter.fill_circle(
                        card.x + 18.0,
                        card.y + 17.0,
                        6.5,
                        &fade_color(t.success, 0.22),
                    );
                }
                self.painter
                    .fill_circle(card.x + 18.0, card.y + 17.0, 3.4, &dot);
                self.painter.draw_text(
                    status,
                    Rect::new(card.x + 27.0, card.y + 9.0, 64.0, 16.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &dot,
                );
                self.painter.draw_text(
                    &format!("{} :{}", runtime.label, runtime.port),
                    Rect::new(card.x + card.w - 128.0, card.y + 9.0, 116.0, 16.0),
                    FontStyle::SmallMono,
                    TextAlign::Right,
                    &t.text_3,
                );
                self.painter.draw_text(
                    &model.name,
                    Rect::new(
                        card.x + 14.0,
                        card.y + 28.0,
                        (card.w - 28.0).max(60.0),
                        18.0,
                    ),
                    FontStyle::BodyMedium,
                    TextAlign::Left,
                    &t.text_1,
                );
                let vram = if model.vram_bytes > 0 {
                    Some(model.vram_bytes)
                } else if runtime.vram_bytes > 0 && loaded > 0 {
                    Some(runtime.vram_bytes / loaded as u64)
                } else {
                    None
                };
                let vram_text = vram.map_or_else(|| "—".to_owned(), fmt_gib);
                let rate_text = match runtime.tokens_per_sec {
                    Some(rate) if loaded == 1 => format!("{rate:.1} tok/s"),
                    Some(rate) if active => format!("共享 {rate:.1} tok/s"),
                    _ => "— tok/s".to_owned(),
                };
                self.painter.draw_text(
                    &format!("显存 {vram_text} · {rate_text}"),
                    Rect::new(
                        card.x + 14.0,
                        card.y + 48.0,
                        (card.w - 28.0).max(60.0),
                        15.0,
                    ),
                    FontStyle::SmallMono,
                    TextAlign::Left,
                    &t.text_2,
                );
                let mut footer = String::from(runtime.base.trim_start_matches("http://"));
                if model.expires_at.is_some() {
                    footer.push_str(" · 到期自动卸载");
                }
                self.painter.draw_text(
                    &footer,
                    Rect::new(
                        card.x + 14.0,
                        card.y + 66.0,
                        (card.w - 92.0).max(40.0),
                        14.0,
                    ),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
                let btn = Rect::new(card.x + card.w - 66.0, card.y + 58.0, 54.0, 20.0);
                if runtime.supports_unload {
                    self.draw_outline_btn(
                        btn,
                        "卸载",
                        false,
                        false,
                        UiAction::AiUnloadModel {
                            base: runtime.base.clone().into(),
                            model: model.name.clone().into(),
                            kind: velt_ai::RuntimeKind::ALL
                                .iter()
                                .position(|kind| *kind == runtime.kind)
                                .unwrap_or(0) as u8,
                        },
                    );
                } else if runtime.host_pid > 0 {
                    self.draw_outline_btn(
                        btn,
                        "结束",
                        false,
                        true,
                        UiAction::AiStopRuntime {
                            key: runtime.key.clone().into(),
                            pid: runtime.host_pid,
                            create_time: runtime.host_create_time,
                            label: runtime.label.clone().into(),
                        },
                    );
                }
                drawn += 1;
                if drawn >= show {
                    break;
                }
            }
            if drawn >= show {
                break;
            }
        }
        if overflow > 0 {
            let card = Rect::new(
                rect.x + (card_w + gap) * drawn as f32,
                rect.y,
                card_w,
                rect.h,
            );
            self.painter
                .fill_rounded_rect(card, 12.0, &fade_color(t.accent_soft, 0.55));
            self.painter.stroke_rounded_rect(card, 12.0, 1.0, &t.border);
            self.painter.draw_text(
                &format!("另有 {overflow} 个已载模型"),
                Rect::new(
                    card.x + 14.0,
                    card.y + 24.0,
                    (card.w - 28.0).max(60.0),
                    18.0,
                ),
                FontStyle::BodyMedium,
                TextAlign::Left,
                &t.text_2,
            );
            self.painter.draw_text(
                "在推理服务卡片中查看",
                Rect::new(
                    card.x + 14.0,
                    card.y + 46.0,
                    (card.w - 28.0).max(60.0),
                    15.0,
                ),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
        }
    }

    fn draw_ai_runtimes(&mut self, rect: Rect, snapshot: &AiSnapshot, t: &Theme) {
        self.painter.draw_text(
            "推理服务",
            Rect::new(rect.x, rect.y, rect.w - 90.0, 20.0),
            FontStyle::BodyMedium,
            TextAlign::Left,
            &t.text_1,
        );
        let list_y = rect.y + 30.0;
        if snapshot.runtimes.is_empty() {
            let card = Rect::new(rect.x, list_y, rect.w, 96.0);
            self.painter.fill_rounded_rect(card, 10.0, &t.panel);
            self.painter.stroke_rounded_rect(card, 10.0, 1.0, &t.border);
            self.painter.draw_text(
                "未发现本地模型服务",
                Rect::new(card.x + 16.0, card.y + 18.0, card.w - 32.0, 20.0),
                FontStyle::BodyMedium,
                TextAlign::Left,
                &t.text_2,
            );
            self.painter.draw_text(
                "支持 Ollama、llama.cpp、Strata 与 OpenAI 兼容端点",
                Rect::new(card.x + 16.0, card.y + 44.0, card.w - 32.0, 18.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            return;
        }

        let visible = ((rect.h - 30.0 + RUNTIME_GAP) / (RUNTIME_CARD_H + RUNTIME_GAP))
            .floor()
            .max(1.0) as usize;
        for (index, runtime) in snapshot.runtimes.iter().take(visible).enumerate() {
            let card = Rect::new(
                rect.x,
                list_y + (RUNTIME_CARD_H + RUNTIME_GAP) * index as f32,
                rect.w,
                RUNTIME_CARD_H,
            );
            self.draw_ai_runtime_card(card, runtime, t);
        }
        if snapshot.runtimes.len() > visible {
            self.painter.draw_text(
                &format!("另有 {} 个服务未显示", snapshot.runtimes.len() - visible),
                Rect::new(rect.x, list_y + rect.h, rect.w, 16.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
        }
    }

    fn draw_ai_runtime_card(&mut self, card: Rect, runtime: &RuntimeView, t: &Theme) {
        self.painter.draw_mist_shadow(card, 12.0, 1.0);
        self.painter.fill_rounded_rect(card, 12.0, &t.panel);
        self.painter.stroke_rounded_rect(card, 12.0, 1.0, &t.border);
        self.painter.fill_rounded_rect(
            Rect::new(card.x + 1.0, card.y + 12.0, 2.5, (card.h - 24.0).max(6.0)),
            1.25,
            &if runtime.status == RuntimeStatus::Online {
                t.accent_fill_a
            } else {
                t.border
            },
        );

        let (monogram, logo_color) = match runtime.kind {
            velt_ai::RuntimeKind::Ollama => ("OL", t.success),
            velt_ai::RuntimeKind::LlamaCpp => ("LC", t.accent),
            velt_ai::RuntimeKind::Strata => ("ST", t.accent_deep),
            velt_ai::RuntimeKind::OpenAi => ("AI", t.ink),
        };
        let logo = Rect::new(card.x + 12.0, card.y + 8.0, 26.0, 26.0);
        self.painter
            .fill_rounded_rect(logo, 8.0, &fade_color(logo_color, 0.14));
        self.painter
            .stroke_rounded_rect(logo, 8.0, 1.0, &fade_color(logo_color, 0.32));
        self.painter.draw_text(
            monogram,
            logo,
            FontStyle::SmallMono,
            TextAlign::Center,
            &logo_color,
        );
        let dot_color = match runtime.status {
            RuntimeStatus::Online => t.success,
            RuntimeStatus::Degraded => t.amber,
            RuntimeStatus::Offline => t.text_3,
        };
        self.painter.fill_circle(
            logo.x + logo.w - 3.0,
            logo.y + logo.h - 3.0,
            3.2,
            &dot_color,
        );
        self.painter
            .fill_circle(logo.x + logo.w - 3.0, logo.y + logo.h - 3.0, 1.4, &t.panel);

        let right_w = 122.0;
        let title = if let Some(version) = &runtime.version {
            format!("{} · {}", runtime.label, version)
        } else {
            runtime.label.clone()
        };
        self.painter.draw_text(
            &title,
            Rect::new(
                card.x + 46.0,
                card.y + 8.0,
                (card.w - 46.0 - right_w - 8.0).max(70.0),
                18.0,
            ),
            FontStyle::BodyMedium,
            TextAlign::Left,
            &t.text_1,
        );
        let rate = runtime
            .tokens_per_sec
            .map_or_else(|| "— tok/s".to_owned(), |rate| format!("{rate:.1} tok/s"));
        self.painter.draw_text(
            &rate,
            Rect::new(card.x + card.w - 12.0 - 110.0, card.y + 8.0, 110.0, 16.0),
            FontStyle::SmallMono,
            TextAlign::Right,
            &t.accent,
        );
        let watts = runtime
            .power_watts
            .map_or_else(|| "—".to_owned(), |watts| format!("{watts:.0}W"));
        self.painter.draw_text(
            &format!("{watts} · {}", fmt_gib(runtime.vram_bytes)),
            Rect::new(card.x + card.w - 12.0 - 122.0, card.y + 26.0, 122.0, 14.0),
            FontStyle::SmallMono,
            TextAlign::Right,
            &t.text_3,
        );
        self.painter.draw_text(
            &runtime.base,
            Rect::new(
                card.x + 46.0,
                card.y + 26.0,
                (card.w - 46.0 - right_w - 8.0).max(60.0),
                14.0,
            ),
            FontStyle::SmallMono,
            TextAlign::Left,
            &t.text_3,
        );

        let mut action_x = card.x + card.w - 12.0;
        if runtime.host_pid > 0 {
            let armed = self.ai_armed.as_deref() == Some(runtime.key.as_str());
            action_x -= 58.0;
            self.draw_outline_btn(
                Rect::new(action_x, card.y + 46.0, 58.0, 22.0),
                if armed { "确认" } else { "停止" },
                armed,
                true,
                UiAction::AiStopRuntime {
                    key: runtime.key.clone().into(),
                    pid: runtime.host_pid,
                    create_time: runtime.host_create_time,
                    label: runtime.label.clone().into(),
                },
            );
            action_x -= 8.0;
            action_x -= 54.0;
            self.draw_outline_btn(
                Rect::new(action_x, card.y + 46.0, 54.0, 22.0),
                if runtime.paused { "恢复" } else { "暂停" },
                false,
                false,
                UiAction::AiPauseRuntime {
                    key: runtime.key.clone().into(),
                    pid: runtime.host_pid,
                    create_time: runtime.host_create_time,
                    paused: runtime.paused,
                },
            );
        }

        if !runtime.note.is_empty() && runtime.status != RuntimeStatus::Online {
            self.painter.draw_text(
                &runtime.note,
                Rect::new(card.x + 96.0, card.y + 64.0, card.w - 190.0, 18.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
        }
    }

    fn draw_ai_projects(&mut self, rect: Rect, snapshot: &AiSnapshot, state: &AppState, t: &Theme) {
        self.painter.draw_text(
            "项目显存归属",
            Rect::new(rect.x, rect.y, rect.w - 140.0, 20.0),
            FontStyle::BodyMedium,
            TextAlign::Left,
            &t.text_1,
        );
        let pressure = pressure_label(snapshot);
        self.painter.draw_text(
            pressure,
            Rect::new(rect.x + rect.w - 132.0, rect.y + 1.0, 132.0, 18.0),
            FontStyle::SmallMono,
            TextAlign::Right,
            &if snapshot.pressure() == "crit" {
                t.danger
            } else if snapshot.pressure() == "warn" {
                t.amber
            } else {
                t.text_3
            },
        );

        let panel = Rect::new(
            rect.x - 12.0,
            rect.y + 24.0,
            rect.w + 24.0,
            (rect.h - 28.0).max(60.0),
        );
        self.painter.draw_mist_shadow(panel, 12.0, 1.0);
        self.painter.fill_rounded_rect(panel, 12.0, &t.panel);
        self.painter
            .stroke_rounded_rect(panel, 12.0, 1.0, &t.border);

        let wide = rect.w >= 500.0;
        let show_power = rect.w >= 680.0;
        let action_w = 112.0;
        let vram_w = 74.0;
        let power_w = if show_power { 58.0 } else { 0.0 };
        let cpu_w = if wide { 48.0 } else { 0.0 };
        let ram_w = if wide { 64.0 } else { 0.0 };
        let name_w = (rect.w - action_w - vram_w - power_w - cpu_w - ram_w - 22.0).max(90.0);

        let hdr_y = rect.y + 40.0;
        self.painter.fill_rect(
            Rect::new(panel.x + 1.0, hdr_y - 8.0, panel.w - 2.0, 26.0),
            &fade_color(t.subtle, 0.62),
        );
        let mut x = rect.x;
        for (label, width, align) in [
            ("项目", name_w, TextAlign::Left),
            ("显存", vram_w, TextAlign::Right),
            ("功耗", power_w, TextAlign::Right),
            ("CPU", cpu_w, TextAlign::Right),
            ("内存", ram_w, TextAlign::Right),
        ] {
            if width <= 0.0 {
                continue;
            }
            self.painter.draw_text(
                label,
                Rect::new(x, hdr_y, width, 18.0),
                FontStyle::Small,
                align,
                &t.text_3,
            );
            x += width;
        }
        let hline_y = (hdr_y + 20.0).round() - 0.5;
        let hsplit = (rect.w * 0.5).round();
        self.painter.fill_rect(
            Rect::new(rect.x, hline_y, hsplit, 1.0),
            &fade_color(t.accent_fill_a, 0.32),
        );
        self.painter.fill_rect(
            Rect::new(rect.x + hsplit, hline_y, (rect.w - hsplit).max(0.0), 1.0),
            &fade_color(t.accent_fill_b, 0.22),
        );

        if snapshot.projects.is_empty() {
            self.painter.draw_text(
                "启动本地模型后，这里会按项目显示 GPU 占用",
                Rect::new(rect.x, hdr_y + 36.0, rect.w, 18.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            return;
        }

        let rows_top = hdr_y + 26.0;
        let visible = (((rect.y + rect.h - rows_top) / PROJECT_ROW_H).floor() as usize).max(1);
        for (index, project) in snapshot.projects.iter().take(visible).enumerate() {
            let row = Rect::new(
                rect.x,
                rows_top + PROJECT_ROW_H * index as f32,
                rect.w,
                PROJECT_ROW_H,
            );
            self.draw_ai_project_row(
                row,
                project,
                state,
                t,
                wide,
                show_power,
                [name_w, vram_w, power_w, cpu_w, ram_w, action_w],
            );
        }
        if snapshot.projects.len() > visible {
            self.painter.draw_text(
                &format!("另有 {} 个项目未显示", snapshot.projects.len() - visible),
                Rect::new(rect.x, rows_top + rect.h, rect.w, 16.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_ai_project_row(
        &mut self,
        row: Rect,
        project: &ProjectGroup,
        state: &AppState,
        t: &Theme,
        wide: bool,
        show_power: bool,
        cols: [f32; 6],
    ) {
        let [name_w, vram_w, power_w, cpu_w, ram_w, action_w] = cols;
        let paused = project.pids.iter().all(|(pid, created)| {
            state
                .latest
                .as_ref()
                .and_then(|snapshot| {
                    snapshot
                        .processes
                        .iter()
                        .find(|process| process.pid == *pid && process.create_time == *created)
                })
                .is_some_and(|process| process.is_suspended)
        });
        if row.y as i32 % 2 == 0 {
            self.painter.fill_rect(row, &t.subtle);
        }
        let mut x = row.x;
        let label_color = t.text_1;
        self.draw_process_icon(
            &project.icon_path,
            Rect::new(row.x + 6.0, row.y + 6.0, 16.0, 16.0),
        );
        self.painter.draw_text(
            &project.label,
            Rect::new(x + 28.0, row.y + 5.0, (name_w - 32.0).max(40.0), 18.0),
            FontStyle::Small,
            TextAlign::Left,
            &label_color,
        );
        x += name_w;
        let vram = if project.estimated {
            format!("≈{}", fmt_gib(project.vram_bytes))
        } else {
            fmt_gib(project.vram_bytes)
        };
        self.painter.draw_text(
            &vram,
            Rect::new(x, row.y + 5.0, vram_w, 18.0),
            FontStyle::SmallMono,
            TextAlign::Right,
            &t.text_2,
        );
        x += vram_w;
        if show_power {
            self.painter.draw_text(
                &project
                    .power_watts
                    .map_or_else(|| "—".to_owned(), |watts| format!("{watts:.0}W")),
                Rect::new(x, row.y + 5.0, power_w, 18.0),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_3,
            );
        }
        x += power_w;
        if wide {
            self.painter.draw_text(
                &format!("{:.0}%", project.cpu_percent.clamp(0.0, 100.0)),
                Rect::new(x, row.y + 5.0, cpu_w, 18.0),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_3,
            );
            x += cpu_w;
            self.painter.draw_text(
                &fmt_gib(project.ram_bytes),
                Rect::new(x, row.y + 5.0, ram_w, 18.0),
                FontStyle::SmallMono,
                TextAlign::Right,
                &t.text_3,
            );
        }
        if action_w > 0.0 {
            let armed = self.ai_armed.as_deref() == Some(project.key.as_str());
            self.draw_outline_btn(
                Rect::new(
                    row.x + row.w - 10.0 - 50.0 - 8.0 - 54.0,
                    row.y + 3.0,
                    54.0,
                    22.0,
                ),
                if armed { "确认" } else { "结束" },
                armed,
                true,
                UiAction::AiStopProject {
                    key: project.key.clone().into(),
                    label: project.label.clone().into(),
                },
            );
            self.draw_outline_btn(
                Rect::new(row.x + row.w - 10.0 - 50.0, row.y + 3.0, 50.0, 22.0),
                if paused { "恢复" } else { "暂停" },
                false,
                false,
                UiAction::AiPauseProject {
                    key: project.key.clone().into(),
                    paused,
                },
            );
        }
    }
}

fn spark_max(values: &[f32], floor: f32) -> f32 {
    values
        .iter()
        .copied()
        .fold(floor, f32::max)
        .mul_add(1.1, 0.0)
}

fn fmt_gib(bytes: u64) -> String {
    if bytes == 0 {
        return "—".to_owned();
    }
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gib >= 1.0 {
        format!("{gib:.1} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn pressure_label(snapshot: &AiSnapshot) -> &'static str {
    match snapshot.pressure() {
        "crit" => "显存紧张",
        "warn" => "显存偏高",
        "ok" => "显存充足",
        _ => "显存未知",
    }
}
