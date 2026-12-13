//! Grouped settings page: floating pill, monitoring and system behavior.

use std::fmt::Write as _;

use crate::painter::{FontStyle, Rect, TextAlign};
use crate::*;
use velt_state::AppState;

pub(crate) const SETTINGS_CATEGORIES: [&str; 3] = ["桌面浮窗", "监控与自动化", "系统与配置"];

const CATEGORY_SUBTITLES: [&str; 3] = [
    "独立桌面悬浮仪表 · 指标开关与位置锁定",
    "采样频率、告警阈值、全屏避让",
    "内存清理、开机自启、窗口行为与渲染",
];
const SIDEBAR_W: f32 = 176.0;
const GROUP_GAP: f32 = 22.0;
const CARD_RADIUS: f32 = 10.0;
const ROW_PAD_X: f32 = 16.0;

const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

impl VeltUi {
    #[inline(never)]
    pub(crate) fn draw_settings_tab(&mut self, r: Rect, state: &AppState) {
        let t = self.theme;
        let active = self.settings_category.min(SETTINGS_CATEGORIES.len() - 1);
        let wide = r.w >= 720.0;

        let content_area = if wide {
            let side = Rect::new(r.x, r.y, SIDEBAR_W, r.h);
            self.draw_settings_sidebar(side, active);
            Rect::new(r.x + SIDEBAR_W, r.y, (r.w - SIDEBAR_W).max(1.0), r.h)
        } else {
            let strip_h = 74.0;
            let strip = Rect::new(r.x, r.y, r.w, strip_h);
            self.draw_settings_compact_nav(strip, active);
            Rect::new(r.x, r.y + strip_h, r.w, (r.h - strip_h).max(1.0))
        };

        self.painter.fill_rect(content_area, &t.surface);
        // Keep recovery actions outside the scrolling viewport and its hit clipping.
        let content_area = if let Some(msg) = self.settings_warning {
            let narrow = content_area.w < 410.0;
            let height = if narrow { 66.0 } else { 42.0 };
            let left = content_area.x + 10.0;
            let y = content_area.y;
            let button_x = if narrow {
                left
            } else {
                content_area.x + content_area.w - 166.0
            };
            let button_y = y + if narrow { 30.0 } else { 6.0 };
            self.painter.draw_text(
                msg,
                Rect::new(
                    left,
                    y,
                    if narrow {
                        content_area.w - 20.0
                    } else {
                        button_x - left - 4.0
                    },
                    if narrow { 30.0 } else { height },
                ),
                FontStyle::Small,
                TextAlign::Left,
                &t.danger,
            );
            self.draw_system_icon_btn(
                Rect::new(button_x, button_y, 74.0, 30.0),
                "重试",
                2,
                false,
                UiAction::RetrySettingsSave,
            );
            self.draw_system_icon_btn(
                Rect::new(button_x + 82.0, button_y, 74.0, 30.0),
                "导出",
                0,
                false,
                UiAction::ExportSettingsJson,
            );
            Rect::new(
                content_area.x,
                y + height,
                content_area.w,
                (content_area.h - height).max(1.0),
            )
        } else {
            content_area
        };
        let pw = (content_area.w - 48.0).clamp(260.0, 820.0);
        let px = (content_area.x + (content_area.w - pw) * 0.5).floor();
        let searching = !self.settings_search.trim().is_empty();

        // Full right pane is scrollable so the page title scrolls cleanly with content.
        let viewport = Rect::new(
            content_area.x,
            content_area.y,
            content_area.w,
            content_area.h.max(1.0),
        );
        self.list_scroll.viewport = viewport;
        let hit_start = self.hit_regions.len();
        let dbl_start = self.dbl_regions.len();
        let rclick_start = self.rclick_regions.len();
        let input_start = self.text_input_rects.len();
        let clip = self.painter.push_clip(viewport);

        for pass in 0..2 {
            self.permission_status_rect = None;
            #[cfg(test)]
            self.settings_row_bounds.borrow_mut().clear();
            let offset = self.list_scroll.offset;
            let mut page = Rect::new(px, viewport.y + 18.0 - offset, pw, 0.0);
            self.painter.fill_rect(viewport, &t.surface);

            // Scrollable page header (title + subtitle + divider)
            if searching {
                let mut buf = std::mem::take(&mut self.label_buf);
                buf.clear();
                if crate::i18n::language() == crate::i18n::Language::En {
                    let _ = write!(&mut buf, "Results · \"{}\"", self.settings_search.trim());
                } else {
                    let _ = write!(&mut buf, "搜索结果 · \"{}\"", self.settings_search.trim());
                }
                self.painter.draw_text(
                    &buf,
                    Rect::new(page.x, page.y, page.w, 26.0),
                    FontStyle::Brand,
                    TextAlign::Left,
                    &t.text_1,
                );
                self.label_buf = buf;
                self.painter.draw_text(
                    "实时过滤全部 3 个设置分类中的匹配分组",
                    Rect::new(page.x, page.y + 28.0, page.w, 18.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
            } else {
                self.painter.draw_text(
                    SETTINGS_CATEGORIES[active],
                    Rect::new(page.x, page.y, page.w, 26.0),
                    FontStyle::Brand,
                    TextAlign::Left,
                    &t.text_1,
                );
                self.painter.draw_text(
                    CATEGORY_SUBTITLES[active],
                    Rect::new(page.x, page.y + 28.0, page.w, 18.0),
                    FontStyle::Small,
                    TextAlign::Left,
                    &t.text_3,
                );
            }
            let div_y = page.y + 56.0;
            self.painter
                .draw_line(px, div_y + 0.5, px + pw, div_y + 0.5, 1.0, &t.border);
            page.y = div_y + 18.0;

            if searching {
                self.draw_settings_search_results(&mut page, state);
            } else {
                match active {
                    0 => self.draw_floating_pill_page(&mut page, state),
                    1 => self.draw_monitoring_page(&mut page),
                    _ => self.draw_system_config_page(&mut page, state),
                }
            }

            self.list_scroll.content_h = page.y + 28.0 - (viewport.y - offset);
            self.clamp_list_scroll(viewport.h, self.list_scroll.content_h);
            if pass == 1 || (self.list_scroll.offset - offset).abs() < 0.5 {
                break;
            }
            self.hit_regions.truncate(hit_start);
            self.dbl_regions.truncate(dbl_start);
            self.rclick_regions.truncate(rclick_start);
            self.text_input_rects.truncate(input_start);
        }

        drop(clip);
        self.clip_regions_since(hit_start, dbl_start, rclick_start, viewport);
        if self
            .permission_focus
            .as_ref()
            .is_some_and(|a| !self.permission_available(a))
        {
            self.clear_permission_focus();
        }
    }

    fn draw_settings_sidebar(&mut self, side: Rect, active: usize) {
        let t = self.theme;
        self.painter.fill_rect(side, &t.sidebar);
        self.painter.draw_line(
            side.x + side.w - 0.5,
            side.y,
            side.x + side.w - 0.5,
            side.y + side.h,
            1.0,
            &t.border,
        );

        // Search box at top of left sidebar
        let search_r = Rect::new(side.x + 12.0, side.y + 14.0, side.w - 24.0, 30.0);
        let search_focused = self.is_input_focused(FocusedInput::SettingsSearch);
        let query = std::mem::take(&mut self.settings_search);
        self.draw_text_input(TextInputSpec {
            rect: search_r,
            text: &query,
            placeholder: "搜索设置项...",
            font: FontStyle::Small,
            radius: 7.0,
            bg: t.panel,
            border: if search_focused { t.ink } else { t.border },
            pad_left: 26.0,
            pad_right: if query.is_empty() { 10.0 } else { 24.0 },
            focused: search_focused,
            alpha: 1.0,
            focus_action: Some(UiAction::FocusSettingsSearch),
            clear_action: (!query.is_empty()).then_some((
                UiAction::ClearSettingsSearch,
                widgets::CloseBtnStyle::Ghost,
                true,
            )),
        });
        // Draw small magnifying glass icon inside search box
        let cx = search_r.x + 12.5;
        let cy = search_r.y + search_r.h * 0.5 - 0.5;
        self.painter.stroke_circle(cx, cy, 4.0, 1.2, &t.text_3);
        self.painter
            .draw_line(cx + 2.8, cy + 2.8, cx + 5.5, cy + 5.5, 1.2, &t.text_3);
        self.settings_search = query;

        // 6 navigation items
        let mut ny = search_r.y + search_r.h + 14.0;
        let searching = !self.settings_search.trim().is_empty();
        for (idx, label) in SETTINGS_CATEGORIES.iter().enumerate() {
            let item_r = Rect::new(side.x + 10.0, ny, side.w - 20.0, 34.0);
            let is_active = !searching && idx == active;
            let hovered =
                !self.any_overlay_open() && item_r.contains(self.hover_pos.0, self.hover_pos.1);

            if is_active {
                self.painter.fill_rounded_rect(item_r, 8.0, &t.nav_active);
                self.painter
                    .stroke_rounded_rect(item_r, 8.0, 1.0, &t.border);
            } else if hovered {
                self.painter.fill_rounded_rect(item_r, 8.0, &t.hover);
            }

            let icon_color = if is_active { t.text_1 } else { t.text_2 };
            let icon_r = Rect::new(item_r.x + 10.0, item_r.y + 9.0, 16.0, 16.0);
            self.draw_settings_nav_icon(idx, icon_r, &icon_color);

            let badge_w = if idx == 1 && self.floating_pill_enabled {
                34.0
            } else {
                0.0
            };
            self.painter.draw_text(
                label,
                Rect::new(
                    item_r.x + 32.0,
                    item_r.y,
                    item_r.w - 38.0 - badge_w,
                    item_r.h,
                ),
                if is_active {
                    FontStyle::BodyMedium
                } else {
                    FontStyle::Body
                },
                TextAlign::Left,
                if is_active { &t.text_1 } else { &t.text_2 },
            );

            if idx == 1 && self.floating_pill_enabled {
                let badge = Rect::new(item_r.x + item_r.w - 36.0, item_r.y + 8.0, 28.0, 18.0);
                self.painter.fill_rounded_rect(badge, 4.0, &t.panel);
                self.painter.stroke_rounded_rect(badge, 4.0, 1.0, &t.border);
                self.painter.draw_text(
                    "已开",
                    badge,
                    FontStyle::Small,
                    TextAlign::Center,
                    &t.text_2,
                );
            }

            self.push_hit(item_r, UiAction::JumpSettingsSection(idx));
            ny += 38.0;
        }
    }

    fn draw_settings_compact_nav(&mut self, strip: Rect, active: usize) {
        let t = self.theme;
        self.painter.fill_rect(strip, &t.surface);
        let search_r = Rect::new(strip.x + 12.0, strip.y + 6.0, strip.w - 24.0, 26.0);
        let search_focused = self.is_input_focused(FocusedInput::SettingsSearch);
        let query = std::mem::take(&mut self.settings_search);
        self.draw_text_input(TextInputSpec {
            rect: search_r,
            text: &query,
            placeholder: "搜索设置项...",
            font: FontStyle::Small,
            radius: 6.0,
            bg: t.panel,
            border: if search_focused { t.ink } else { t.border },
            pad_left: 10.0,
            pad_right: if query.is_empty() { 10.0 } else { 22.0 },
            focused: search_focused,
            alpha: 1.0,
            focus_action: Some(UiAction::FocusSettingsSearch),
            clear_action: (!query.is_empty()).then_some((
                UiAction::ClearSettingsSearch,
                widgets::CloseBtnStyle::Ghost,
                true,
            )),
        });
        self.settings_search = query;

        let tab_y = strip.y + 38.0;
        let gap = 4.0;
        let avail_w = (strip.w - 24.0 - gap * 5.0).max(60.0);
        let tab_w = (avail_w / 6.0).floor();
        let short_labels = ["浮窗", "监控", "系统"];
        for (idx, label) in short_labels.iter().enumerate() {
            let tr = Rect::new(
                strip.x + 12.0 + idx as f32 * (tab_w + gap),
                tab_y,
                tab_w,
                28.0,
            );
            let is_active = idx == active;
            if is_active {
                self.painter.fill_rounded_rect(tr, 6.0, &t.nav_active);
                self.painter.stroke_rounded_rect(tr, 6.0, 1.0, &t.border);
            }
            self.painter.draw_text(
                label,
                tr,
                FontStyle::Small,
                TextAlign::Center,
                if is_active { &t.text_1 } else { &t.text_2 },
            );
            self.push_hit(tr, UiAction::JumpSettingsSection(idx));
        }
        self.painter.draw_line(
            strip.x,
            strip.y + strip.h - 0.5,
            strip.x + strip.w,
            strip.y + strip.h - 0.5,
            1.0,
            &t.border,
        );
    }

    fn draw_settings_nav_icon(&self, idx: usize, r: Rect, color: &D2D1_COLOR_F) {
        let cx = r.x + r.w * 0.5;
        match idx {
            0 => {
                // Floating layers icon
                self.painter.stroke_rounded_rect(
                    Rect::new(r.x + 2.0, r.y + 3.0, 12.0, 7.0),
                    2.0,
                    1.2,
                    color,
                );
                self.painter
                    .draw_line(r.x + 4.0, r.y + 12.5, r.x + 12.0, r.y + 12.5, 1.2, color);
            }
            1 => {
                // Shield / monitoring icon
                self.painter
                    .draw_line(cx, r.y + 2.0, r.x + 13.0, r.y + 4.5, 1.2, color);
                self.painter
                    .draw_line(r.x + 13.0, r.y + 4.5, r.x + 12.0, r.y + 10.5, 1.2, color);
                self.painter
                    .draw_line(r.x + 12.0, r.y + 10.5, cx, r.y + 14.0, 1.2, color);
                self.painter
                    .draw_line(cx, r.y + 14.0, r.x + 4.0, r.y + 10.5, 1.2, color);
                self.painter
                    .draw_line(r.x + 4.0, r.y + 10.5, r.x + 3.0, r.y + 4.5, 1.2, color);
                self.painter
                    .draw_line(r.x + 3.0, r.y + 4.5, cx, r.y + 2.0, 1.2, color);
            }
            _ => {
                // Sliders / system config icon
                self.painter
                    .draw_line(r.x + 2.5, r.y + 4.5, r.x + 13.5, r.y + 4.5, 1.2, color);
                self.painter
                    .draw_line(r.x + 2.5, r.y + 8.5, r.x + 13.5, r.y + 8.5, 1.2, color);
                self.painter
                    .draw_line(r.x + 2.5, r.y + 12.5, r.x + 13.5, r.y + 12.5, 1.2, color);
                self.painter.fill_circle(r.x + 6.0, r.y + 4.5, 1.6, color);
                self.painter.fill_circle(r.x + 10.5, r.y + 8.5, 1.6, color);
                self.painter.fill_circle(r.x + 5.5, r.y + 12.5, 1.6, color);
            }
        }
    }

    fn draw_group_header(&self, page: &mut Rect, title: &str, right_hint: Option<&str>) {
        let t = self.theme;
        let h = 22.0;
        if let Some(hint) = right_hint {
            let split = (page.w * 0.48).min(280.0);
            self.painter.draw_text(
                title,
                Rect::new(page.x, page.y, split, h),
                FontStyle::BodyMedium,
                TextAlign::Left,
                &t.text_1,
            );
            if page.w >= 420.0 {
                self.painter.draw_text(
                    hint,
                    Rect::new(page.x + split, page.y, page.w - split, h),
                    FontStyle::Small,
                    TextAlign::Right,
                    &t.text_3,
                );
            }
        } else {
            self.painter.draw_text(
                title,
                Rect::new(page.x, page.y, page.w, h),
                FontStyle::BodyMedium,
                TextAlign::Left,
                &t.text_1,
            );
        }
        page.y += 28.0;
    }

    fn draw_grouped_card_shell(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        let t = self.theme;
        let card = Rect::new(x, y, w, h);
        self.painter.draw_mist_shadow(card, CARD_RADIUS, 1.0);
        self.painter.fill_rounded_rect(card, CARD_RADIUS, &t.panel);
        self.painter
            .stroke_rounded_rect(card, CARD_RADIUS, 1.0, &t.border);
        #[cfg(test)]
        self.settings_row_bounds.borrow_mut().push(card);
        card
    }

    fn grouped_row_height(card_w: f32, control_w: f32) -> f32 {
        if card_w < control_w + 180.0 {
            92.0
        } else {
            62.0
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_grouped_row(
        &self,
        card_x: f32,
        row_y: f32,
        card_w: f32,
        row_h: f32,
        divider: bool,
        title: &str,
        desc: &str,
        control_size: (f32, f32),
    ) -> Rect {
        let t = self.theme;
        if divider {
            self.painter.draw_line(
                card_x + ROW_PAD_X,
                row_y + 0.5,
                card_x + card_w - ROW_PAD_X,
                row_y + 0.5,
                1.0,
                &t.border,
            );
        }
        let stacked = card_w < control_size.0 + 180.0;
        let text_w = if stacked {
            (card_w - ROW_PAD_X * 2.0).max(40.0)
        } else {
            (card_w - ROW_PAD_X * 2.0 - control_size.0 - 16.0).max(40.0)
        };
        let title_y = if stacked { row_y + 10.0 } else { row_y + 12.0 };
        self.painter.draw_text(
            title,
            Rect::new(card_x + ROW_PAD_X, title_y, text_w, 20.0),
            FontStyle::BodyMedium,
            TextAlign::Left,
            &t.text_1,
        );
        self.painter.draw_text(
            desc,
            Rect::new(card_x + ROW_PAD_X, title_y + 20.0, text_w, 18.0),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );
        if stacked {
            let cw = control_size.0.min((card_w - ROW_PAD_X * 2.0).max(32.0));
            Rect::new(
                card_x + ROW_PAD_X,
                row_y + row_h - control_size.1 - 10.0,
                cw,
                control_size.1,
            )
        } else {
            Rect::new(
                card_x + card_w - ROW_PAD_X - control_size.0,
                row_y + (row_h - control_size.1) * 0.5,
                control_size.0,
                control_size.1,
            )
        }
    }

    fn draw_segmented_control(&mut self, r: Rect, items: &[(&str, bool, UiAction)]) {
        if items.is_empty() {
            return;
        }
        let t = self.theme;
        self.painter.fill_rounded_rect(r, 7.0, &t.subtle);
        self.painter.stroke_rounded_rect(r, 7.0, 1.0, &t.border);

        let pad = 2.5;
        let gap = 2.0;
        let n = items.len() as f32;
        let item_w = ((r.w - pad * 2.0 - gap * (n - 1.0)) / n).max(20.0);
        let item_h = (r.h - pad * 2.0).max(16.0);

        for (i, (label, selected, action)) in items.iter().enumerate() {
            let ir = Rect::new(
                r.x + pad + i as f32 * (item_w + gap),
                r.y + pad,
                item_w,
                item_h,
            );
            let hovered =
                !self.any_overlay_open() && ir.contains(self.hover_pos.0, self.hover_pos.1);
            if *selected {
                self.painter.fill_rounded_rect(ir, 5.5, &t.panel);
                self.painter.stroke_rounded_rect(ir, 5.5, 1.0, &t.border);
            } else if hovered {
                self.painter.fill_rounded_rect(ir, 5.5, &t.hover);
            }
            self.painter.draw_text(
                label,
                ir,
                FontStyle::Small,
                TextAlign::Center,
                if *selected { &t.text_1 } else { &t.text_2 },
            );
            self.push_hit(ir, action.clone());
            if self.permission_focus.as_ref() == Some(action) && !self.any_overlay_open() {
                self.painter.stroke_rounded_rect(ir, 5.5, 2.0, &t.focus);
            }
        }
    }

    fn draw_checkmark(&self, cx: f32, cy: f32, color: &D2D1_COLOR_F) {
        self.painter
            .draw_line(cx - 4.0, cy, cx - 1.0, cy + 3.0, 1.6, color);
        self.painter
            .draw_line(cx - 1.0, cy + 3.0, cx + 4.5, cy - 3.0, 1.6, color);
    }

    #[allow(dead_code)]
    fn draw_trash_icon(&self, r: Rect, color: &D2D1_COLOR_F) {
        let cx = r.x + r.w * 0.5;
        let cy = r.y + r.h * 0.5;
        self.painter
            .draw_line(cx - 5.0, cy - 4.0, cx + 5.0, cy - 4.0, 1.2, color);
        self.painter
            .draw_line(cx - 2.0, cy - 6.0, cx + 2.0, cy - 6.0, 1.2, color);
        self.painter
            .stroke_rounded_rect(Rect::new(cx - 4.0, cy - 4.0, 8.0, 9.5), 1.5, 1.2, color);
        self.painter
            .draw_line(cx - 1.5, cy - 1.5, cx - 1.5, cy + 3.0, 1.0, color);
        self.painter
            .draw_line(cx + 1.5, cy - 1.5, cx + 1.5, cy + 3.0, 1.0, color);
    }

    fn search_matches(&self, keywords: &str) -> bool {
        let q = self.settings_search.trim();
        if q.is_empty() {
            return true;
        }
        keywords.to_lowercase().contains(&q.to_lowercase())
    }

    fn draw_settings_search_results(&mut self, page: &mut Rect, state: &AppState) {
        let mut any = false;
        if self.search_matches("桌面浮窗 悬浮窗 预览 灵动胶囊 精工面板 极简微条 环形仪表 材质 不透明度 透明度 指标 双击 锁定 磁吸 穿透 pill float") {
            self.draw_floating_pill_page(page, state);
            any = true;
        }
        if self.search_matches("监控 自动化 场景 平衡办公 开发者 游戏免打扰 采样 刷新 频率 processor utility 异常检测 告警 阈值 全屏 避让") {
            self.draw_monitoring_page(page);
            any = true;
        }
        if self.search_matches(
            "系统与配置 开机自启 默认启动视图 置顶 悬停 冻结排序 硬件加速 direct2d autostart",
        ) {
            self.draw_system_config_page(page, state);
            any = true;
        }
        if !any {
            let empty_r = Rect::new(page.x, page.y + 24.0, page.w, 80.0);
            widgets::draw_empty_state(
                &self.painter,
                &self.theme,
                empty_r,
                "未找到匹配的设置项，请尝试其他关键词",
                None,
                None,
            );
            page.y += 120.0;
        }
    }

    // =========================================================================
    // Page 0: 外观与排版 (Screenshot 1 + Follow System)
    // =========================================================================

    fn draw_floating_pill_page(&mut self, page: &mut Rect, state: &AppState) {
        let _ = state;
        let row_h = Self::grouped_row_height(page.w, 34.0);
        let rows = 8.0;
        let card = self.draw_grouped_card_shell(page.x, page.y, page.w, row_h * rows);
        let mut ry = card.y;
        let switch = |ui: &mut Self,
                      ry: f32,
                      title: &str,
                      desc: &str,
                      on: bool,
                      action: UiAction| {
            let c =
                ui.draw_grouped_row(card.x, ry, card.w, row_h, false, title, desc, (32.0, 18.0));
            ui.draw_pill_switch(c, on, action);
        };
        switch(
            self,
            ry,
            "桌面悬浮胶囊",
            "置顶显示轻量硬件读数",
            self.floating_pill_enabled,
            UiAction::ToggleFloatingPill,
        );
        ry += row_h;
        for (label, bit, desc) in [
            ("CPU", velt_core::METRIC_CPU, "显示处理器占用"),
            ("内存", velt_core::METRIC_MEM, "显示物理内存占用"),
            ("网络", velt_core::METRIC_NET, "显示实时收发速率"),
            ("GPU", velt_core::METRIC_GPU, "显示显卡利用率"),
            ("磁盘", velt_core::METRIC_DISK, "显示磁盘吞吐"),
            ("温度", velt_core::METRIC_TEMP, "显示传感器温度"),
        ] {
            switch(
                self,
                ry,
                label,
                desc,
                self.floating_pill_metrics.has(bit),
                UiAction::ToggleFloatingPillMetric(bit),
            );
            ry += row_h;
        }
        switch(
            self,
            ry,
            "锁定位置",
            "防止拖动改变胶囊位置",
            self.floating_pill_locked,
            UiAction::ToggleFloatingPillLocked,
        );
        page.y += card.h + GROUP_GAP;
    }

    fn draw_monitoring_page(&mut self, page: &mut Rect) {
        self.draw_monitoring_presets(page);
        self.draw_monitoring_sampling_card(page);
        self.draw_monitoring_fullscreen_card(page);
        if self.leak_detection_enabled && !self.leak_ignored_processes.is_empty() {
            self.draw_ignored_process_settings(page);
        }
    }

    fn draw_monitoring_presets(&mut self, page: &mut Rect) {
        self.draw_group_header(
            page,
            "场景方案一键配置",
            Some("保留当前主题配色，仅调整采样与避让策略"),
        );
        let t = self.theme;
        let cols = if page.w >= 540.0 { 3 } else { 1 };
        let gap = 10.0;
        let card_w = if cols == 3 {
            ((page.w - gap * 2.0) / 3.0).floor()
        } else {
            page.w
        };
        let card_h = 84.0;
        let active_preset = if self.sample_interval_ms == 500 && self.cpu_alert_threshold == 70 {
            Some(1u8)
        } else if self.sample_interval_ms == 2000 && !self.leak_detection_enabled {
            Some(2u8)
        } else if self.sample_interval_ms == 1000 && self.cpu_alert_threshold == 85 {
            Some(0u8)
        } else {
            None
        };
        let presets = [
            (0u8, "平衡办公", "1.0s 节拍 · 85% 告警 · 全屏自动避让"),
            (1u8, "开发者深度监控", "0.5s 高频 · 70% 敏感告警 · 保持常显"),
            (2u8, "游戏免打扰", "2.0s 节能 · 全屏隐藏浮窗并静默提醒"),
        ];

        for (i, (id, title, desc)) in presets.iter().enumerate() {
            let cx = if cols == 3 {
                page.x + i as f32 * (card_w + gap)
            } else {
                page.x
            };
            let cy = if cols == 3 {
                page.y
            } else {
                page.y + i as f32 * (card_h + 8.0)
            };
            let cr = Rect::new(cx, cy, card_w, card_h);
            let selected = active_preset == Some(*id);
            let hovered =
                !self.any_overlay_open() && cr.contains(self.hover_pos.0, self.hover_pos.1);
            self.painter.fill_rounded_rect(cr, CARD_RADIUS, &t.panel);
            self.painter.stroke_rounded_rect(
                cr,
                CARD_RADIUS,
                if selected { 1.6 } else { 1.0 },
                if selected {
                    &t.ink
                } else if hovered {
                    &t.border_strong
                } else {
                    &t.border
                },
            );
            #[cfg(test)]
            self.settings_row_bounds.borrow_mut().push(cr);

            self.draw_preset_icon(cr.x + 14.0, cr.y + 17.0, *id, &t.text_1);
            self.painter.draw_text(
                title,
                Rect::new(cr.x + 33.0, cr.y + 14.0, cr.w - 54.0, 20.0),
                FontStyle::BodyMedium,
                TextAlign::Left,
                &t.text_1,
            );
            self.painter.draw_text(
                desc,
                Rect::new(cr.x + 14.0, cr.y + 38.0, cr.w - 28.0, 34.0),
                FontStyle::Small,
                TextAlign::Left,
                &t.text_3,
            );
            if selected {
                self.draw_checkmark(cr.x + cr.w - 18.0, cr.y + 24.0, &t.ink);
            }
            self.push_hit(cr, UiAction::ApplyMonitorPreset(*id));
        }

        page.y += if cols == 3 {
            card_h + GROUP_GAP
        } else {
            3.0 * card_h + 16.0 + GROUP_GAP
        };
    }

    fn draw_preset_icon(&self, x: f32, y: f32, preset_id: u8, color: &D2D1_COLOR_F) {
        match preset_id {
            0 => {
                // Lightning bolt (平衡办公)
                self.painter
                    .draw_line(x + 8.0, y + 1.0, x + 3.0, y + 7.5, 1.35, color);
                self.painter
                    .draw_line(x + 3.0, y + 7.5, x + 7.5, y + 7.5, 1.35, color);
                self.painter
                    .draw_line(x + 7.5, y + 7.5, x + 5.0, y + 13.5, 1.35, color);
                self.painter
                    .draw_line(x + 5.0, y + 13.5, x + 11.0, y + 6.5, 1.35, color);
                self.painter
                    .draw_line(x + 11.0, y + 6.5, x + 6.8, y + 6.5, 1.35, color);
            }
            1 => {
                // Terminal prompt >_ (开发者深度监控)
                self.painter
                    .draw_line(x + 2.0, y + 3.5, x + 6.0, y + 7.0, 1.4, color);
                self.painter
                    .draw_line(x + 6.0, y + 7.0, x + 2.0, y + 10.5, 1.4, color);
                self.painter
                    .draw_line(x + 7.5, y + 11.0, x + 12.5, y + 11.0, 1.4, color);
            }
            _ => {
                // Gamepad (游戏免打扰)
                self.painter.stroke_rounded_rect(
                    Rect::new(x + 1.0, y + 3.0, 12.0, 8.0),
                    3.0,
                    1.25,
                    color,
                );
                // D-pad on left
                self.painter
                    .draw_line(x + 3.5, y + 7.0, x + 6.5, y + 7.0, 1.2, color);
                self.painter
                    .draw_line(x + 5.0, y + 5.5, x + 5.0, y + 8.5, 1.2, color);
                // Action buttons on right
                self.painter.fill_circle(x + 9.2, y + 6.2, 0.9, color);
                self.painter.fill_circle(x + 10.8, y + 7.8, 0.9, color);
            }
        }
    }

    fn draw_monitoring_sampling_card(&mut self, page: &mut Rect) {
        self.draw_group_header(page, "采样引擎与告警红线", None);
        let h1 = Self::grouped_row_height(page.w, 192.0);
        let h2 = Self::grouped_row_height(page.w, 34.0);
        let h3 = Self::grouped_row_height(page.w, 34.0);
        let h4 = Self::grouped_row_height(page.w, 174.0);
        let h5 = Self::grouped_row_height(page.w, 174.0);
        let card = self.draw_grouped_card_shell(page.x, page.y, page.w, h1 + h2 + h3 + h4 + h5);

        let mut ry = card.y;
        let c1 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h1,
            false,
            "遥测刷新节拍",
            "控制主界面、图表与浮窗的数据采集频率",
            (192.0, 30.0),
        );
        self.draw_segmented_control(
            c1,
            &[
                (
                    "0.5 秒",
                    self.sample_interval_ms == 500,
                    UiAction::SetSampleInterval(500),
                ),
                (
                    "1.0 秒",
                    self.sample_interval_ms == 1000,
                    UiAction::SetSampleInterval(1000),
                ),
                (
                    "2.0 秒",
                    self.sample_interval_ms == 2000,
                    UiAction::SetSampleInterval(2000),
                ),
            ],
        );
        ry += h1;

        let c2 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h2,
            true,
            "CPU 口径计入频率变化 (Processor Utility)",
            "与 Windows 任务管理器保持一致的动态睿频占用率计算",
            (32.0, 18.0),
        );
        self.draw_pill_switch(c2, self.cpu_use_utility, UiAction::ToggleCpuUseUtility);
        ry += h2;

        let c3 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h3,
            true,
            "实时资源异常检测",
            "后台识别内存持续泄漏、句柄暴涨与无响应进程",
            (32.0, 18.0),
        );
        self.draw_pill_switch(
            c3,
            self.leak_detection_enabled,
            UiAction::ToggleLeakDetection,
        );
        ry += h3;

        let c4 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h4,
            true,
            "CPU 持续高负载告警阈值",
            "单进程或整机持续高于阈值时触发高亮提醒",
            (174.0, 30.0),
        );
        self.draw_segmented_control(
            c4,
            &[
                (
                    "70%",
                    self.cpu_alert_threshold == 70,
                    UiAction::SetCpuAlertThreshold(70),
                ),
                (
                    "85%",
                    self.cpu_alert_threshold == 85,
                    UiAction::SetCpuAlertThreshold(85),
                ),
                (
                    "95%",
                    self.cpu_alert_threshold == 95,
                    UiAction::SetCpuAlertThreshold(95),
                ),
            ],
        );
        ry += h4;

        let c5 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h5,
            true,
            "物理内存占用告警阈值",
            "物理内存占用突破红线时触发状态警示",
            (174.0, 30.0),
        );
        self.draw_segmented_control(
            c5,
            &[
                (
                    "75%",
                    self.mem_alert_threshold == 75,
                    UiAction::SetMemAlertThreshold(75),
                ),
                (
                    "85%",
                    self.mem_alert_threshold == 85,
                    UiAction::SetMemAlertThreshold(85),
                ),
                (
                    "90%",
                    self.mem_alert_threshold == 90,
                    UiAction::SetMemAlertThreshold(90),
                ),
            ],
        );

        page.y += h1 + h2 + h3 + h4 + h5 + GROUP_GAP;
    }

    fn draw_monitoring_fullscreen_card(&mut self, page: &mut Rect) {
        self.draw_group_header(
            page,
            "全屏与游戏自动避让",
            Some("检测到独占/无边框全屏应用时自动生效"),
        );
        let h1 = Self::grouped_row_height(page.w, 34.0);
        let h2 = Self::grouped_row_height(page.w, 34.0);
        let h3 = Self::grouped_row_height(page.w, 34.0);
        let card = self.draw_grouped_card_shell(page.x, page.y, page.w, h2 + h3);

        let mut ry = card.y;
        let c1 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h1,
            false,
            "全屏时自动隐藏桌面浮窗",
            "避免游戏或全屏播放视频时遮挡画面",
            (32.0, 18.0),
        );
        self.draw_pill_switch(
            c1,
            self.floating_pill_auto_hide_fullscreen,
            UiAction::ToggleFloatingPillAutoHide,
        );
        ry += h1;

        let c2 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h2,
            true,
            "全屏时自动降频采样",
            "全屏期间自动将采样节拍降至 2.0 秒以减少 CPU 唤醒",
            (32.0, 18.0),
        );
        self.draw_pill_switch(
            c2,
            self.fullscreen_throttle_sampling,
            UiAction::ToggleFullscreenThrottleSampling,
        );
        ry += h2;

        let c3 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h3,
            true,
            "全屏时静默非紧急异常提醒",
            "全屏期间暂不弹出非紧急进程异常通知卡片",
            (32.0, 18.0),
        );
        self.draw_pill_switch(
            c3,
            self.fullscreen_silence_alerts,
            UiAction::ToggleFullscreenSilenceAlerts,
        );

        page.y += h1 + h2 + h3 + GROUP_GAP;
    }

    #[inline(never)]
    fn draw_ignored_process_settings(&mut self, page: &mut Rect) {
        self.draw_group_header(page, "已忽略的异常进程", None);
        let t = self.theme;
        let row_h = 44.0;
        let hdr_h = 46.0;
        let card_h = hdr_h + self.leak_ignored_processes.len() as f32 * row_h;
        let card = self.draw_grouped_card_shell(page.x, page.y, page.w, card_h);

        self.painter.draw_text(
            "这些进程不会再触发异常检测告警",
            Rect::new(card.x + ROW_PAD_X, card.y, card.w - 130.0, hdr_h),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_2,
        );
        self.draw_outline_btn(
            Rect::new(card.x + card.w - ROW_PAD_X - 88.0, card.y + 9.0, 88.0, 28.0),
            "恢复全部",
            false,
            false,
            UiAction::RestoreAllLeakIgnored,
        );

        let body = self.list_scroll.viewport;
        let ignored = std::mem::take(&mut self.leak_ignored_processes);
        let rows_y = card.y + hdr_h;
        let first = ((body.y - rows_y) / row_h).floor().max(0.0) as usize;
        let count = (body.h / row_h).ceil().max(0.0) as usize + 2;
        for (idx, name) in ignored.iter().enumerate().skip(first).take(count) {
            let ry = rows_y + idx as f32 * row_h;
            if ry + row_h >= body.y && ry <= body.y + body.h {
                self.painter.draw_line(
                    card.x + ROW_PAD_X,
                    ry + 0.5,
                    card.x + card.w - ROW_PAD_X,
                    ry + 0.5,
                    1.0,
                    &t.border,
                );
                self.painter.draw_text(
                    name,
                    Rect::new(card.x + ROW_PAD_X, ry, card.w - 110.0, row_h),
                    FontStyle::Mono,
                    TextAlign::Left,
                    &t.text_1,
                );
                self.draw_outline_btn(
                    Rect::new(card.x + card.w - ROW_PAD_X - 64.0, ry + 8.0, 64.0, 28.0),
                    "恢复",
                    false,
                    false,
                    UiAction::RestoreLeakIgnored(idx),
                );
            }
        }
        self.leak_ignored_processes = ignored;
        page.y += card_h + GROUP_GAP;
    }

    // =========================================================================
    // Page 4: 快捷键与交互 (Screenshot 10)
    // =========================================================================

    // =========================================================================
    // Page 5: 系统与配置 (Screenshot 11)
    // =========================================================================

    fn permission_available(&self, action: &UiAction) -> bool {
        let min_height = match action {
            UiAction::RequestElevation if !self.is_elevated => 29.5,
            _ => return false,
        };
        self.active_tab == ActiveTab::Settings
            && !self.any_overlay_open()
            && !self.col_menu_open
            && !self.any_input_focused()
            && self
                .hit_regions
                .iter()
                .any(|h| h.action == *action && h.rect.h >= min_height)
    }

    pub fn clear_permission_focus(&mut self) {
        self.permission_focus = None;
    }

    /// Moving focus never changes the saved policy or starts a process.
    pub fn permission_key(&mut self, vk: u16) -> Option<UiAction> {
        let controls = [UiAction::RequestElevation];
        let current = self
            .permission_focus
            .take()
            .filter(|a| self.permission_available(a));
        if vk == 9 {
            let next = current
                .as_ref()
                .and_then(|a| controls.iter().position(|c| a == c))
                .map_or(0, |i| i + 1);
            self.permission_focus = controls
                .into_iter()
                .skip(next)
                .find(|a| self.permission_available(a));
            return (current.is_some() || self.permission_focus.is_some())
                .then_some(UiAction::None);
        }
        let current = current?;
        match vk {
            27 => {}
            13 | 32 => return Some(current),
            _ => {
                self.permission_focus = Some(current);
                return None;
            }
        }
        Some(UiAction::None)
    }

    fn draw_system_config_page(&mut self, page: &mut Rect, _state: &AppState) {
        self.draw_group_header(
            page,
            "内存清理",
            Some("释放后台进程工作集与低优先级待机列表"),
        );
        let h_mem = Self::grouped_row_height(page.w, 96.0);
        let h_last = Self::grouped_row_height(page.w, 96.0);
        let h_clean = Self::grouped_row_height(page.w, 150.0);
        let card = self.draw_grouped_card_shell(page.x, page.y, page.w, h_mem + h_last + h_clean);
        let t = self.theme;
        let total = self.memory_overview.phys_total_bytes.max(1);
        let used = self.memory_overview.phys_used_bytes.min(total);
        let pct = used as f64 / total as f64 * 100.0;
        let mut buf = std::mem::take(&mut self.label_buf);
        let mut ry = card.y;

        buf.clear();
        buf.push_str("已用 ");
        write_mem_unit(&mut buf, used, self.byte_unit);
        buf.push_str(" / ");
        write_mem_unit(&mut buf, total, self.byte_unit);
        let c_mem = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h_mem,
            false,
            "物理内存",
            &buf,
            (96.0, 24.0),
        );
        buf.clear();
        let _ = write!(&mut buf, "{pct:.1}%");
        self.painter.draw_text(
            &buf,
            c_mem,
            FontStyle::BodyMedium,
            TextAlign::Right,
            &t.text_1,
        );
        ry += h_mem;

        buf.clear();
        buf.push_str("本次会话累计 ");
        write_mem_unit(&mut buf, self.mem_session_freed_bytes, self.byte_unit);
        let c_last = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h_last,
            true,
            "上次释放",
            &buf,
            (96.0, 24.0),
        );
        buf.clear();
        match self.mem_last_freed_bytes {
            Some(bytes) => write_mem_unit(&mut buf, bytes, self.byte_unit),
            None => buf.push('—'),
        }
        self.painter
            .draw_text(&buf, c_last, FontStyle::Mono, TextAlign::Right, &t.text_1);
        ry += h_last;

        let c_clean = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h_clean,
            true,
            "手动清理",
            "按需执行一次，不修改系统设置，也不结束任何进程",
            (150.0, 32.0),
        );
        self.draw_primary_btn_inner(
            c_clean,
            "立即温和清理",
            UiAction::CleanSystemMemory,
            true,
            1.0,
        );
        self.label_buf = buf;
        page.y += h_mem + h_last + h_clean + GROUP_GAP;

        self.draw_group_header(page, "启动与窗口", None);
        let h_auto = Self::grouped_row_height(page.w, 34.0);
        let h_tab = Self::grouped_row_height(page.w, 128.0);
        let h_pin = Self::grouped_row_height(page.w, 34.0);
        let h_hover = Self::grouped_row_height(page.w, 34.0);
        let card =
            self.draw_grouped_card_shell(page.x, page.y, page.w, h_auto + h_tab + h_pin + h_hover);
        let mut ry = card.y;
        let c0 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h_auto,
            false,
            "开机自动启动",
            "随 Windows 登录启动 Velvet Light",
            (32.0, 18.0),
        );
        self.draw_pill_switch(
            c0,
            matches!(self.launch_at_startup, AutostartState::Enabled),
            UiAction::ToggleLaunchAtStartup,
        );
        ry += h_auto;
        let c1 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h_tab,
            false,
            "默认启动视图",
            "打开主窗口时默认展示的功能标签页",
            (128.0, 30.0),
        );
        let tab_label = ActiveTab::from_nav_index(self.default_tab).title();
        self.draw_outline_btn(c1, tab_label, false, false, UiAction::CycleDefaultTab);
        ry += h_tab;
        let c2 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h_pin,
            true,
            "主窗口始终置顶",
            "保持 Velvet Light 窗口悬浮于其他常规应用之上",
            (32.0, 18.0),
        );
        self.draw_pill_switch(c2, self.always_on_top, UiAction::ToggleAlwaysOnTop);
        ry += h_pin;
        let c3 = self.draw_grouped_row(
            card.x,
            ry,
            card.w,
            h_hover,
            true,
            "悬停列表时冻结排序跳动",
            "鼠标停留在进程表格上时锁定行顺序，防止误点",
            (32.0, 18.0),
        );
        self.draw_pill_switch(c3, self.hover_pause_sort, UiAction::ToggleHoverPauseSort);
        page.y += h_auto + h_tab + h_pin + h_hover + GROUP_GAP;

        self.draw_group_header(page, "系统集成", None);
        let h_taskmgr = Self::grouped_row_height(page.w, 34.0);
        let card_taskmgr = self.draw_grouped_card_shell(page.x, page.y, page.w, h_taskmgr);
        let c_taskmgr = self.draw_grouped_row(
            card_taskmgr.x,
            card_taskmgr.y,
            card_taskmgr.w,
            h_taskmgr,
            false,
            "接管系统任务管理器",
            "运行 taskmgr.exe 时直接打开 Velvet Light（首次开启需管理员授权）",
            (32.0, 18.0),
        );
        self.draw_pill_switch(
            c_taskmgr,
            self.taskmgr_takeover,
            UiAction::ToggleTaskmgrTakeover,
        );
        page.y += h_taskmgr + GROUP_GAP;

        self.draw_group_header(page, "渲染", None);
        let h_gpu = Self::grouped_row_height(page.w, 34.0);
        let card2 = self.draw_grouped_card_shell(page.x, page.y, page.w, h_gpu);
        let c4 = self.draw_grouped_row(
            card2.x,
            card2.y,
            card2.w,
            h_gpu,
            false,
            "Direct2D 硬件加速渲染",
            "使用 GPU 合成高帧率图表与平滑滚动（关闭后回退软件渲染）",
            (32.0, 18.0),
        );
        self.draw_pill_switch(
            c4,
            self.painter.render_preference() == RenderPreference::Auto,
            UiAction::ToggleHardwareAcceleration,
        );
        page.y += h_gpu + GROUP_GAP;
    }

    fn draw_system_icon_btn(
        &mut self,
        r: Rect,
        label: &str,
        icon_kind: u8,
        danger: bool,
        action: UiAction,
    ) {
        let t = self.theme;
        let hov = !self.any_overlay_open() && r.contains(self.hover_pos.0, self.hover_pos.1);
        let bg = if danger {
            if hov {
                rgba(0xEF, 0x44, 0x44, 0.12)
            } else {
                t.panel
            }
        } else if hov {
            t.nav_active
        } else {
            t.panel
        };
        let border = if danger {
            t.danger
        } else if hov {
            t.border_strong
        } else {
            t.border
        };
        let fg = if danger { t.danger } else { t.text_1 };
        self.painter.fill_rounded_rect(r, 7.0, &bg);
        self.painter.stroke_rounded_rect(r, 7.0, 1.0, &border);

        let ix = r.x + 11.0;
        let cy = r.y + r.h * 0.5;
        match icon_kind {
            0 => {
                // Download arrow into tray (导出 JSON)
                self.painter
                    .draw_line(ix + 5.0, cy - 4.5, ix + 5.0, cy + 2.0, 1.25, &fg);
                self.painter
                    .draw_line(ix + 2.5, cy - 0.5, ix + 5.0, cy + 2.2, 1.25, &fg);
                self.painter
                    .draw_line(ix + 7.5, cy - 0.5, ix + 5.0, cy + 2.2, 1.25, &fg);
                self.painter
                    .draw_line(ix + 1.5, cy + 4.2, ix + 8.5, cy + 4.2, 1.25, &fg);
            }
            1 => {
                // Upload arrow from tray (导入配置)
                self.painter
                    .draw_line(ix + 5.0, cy + 2.2, ix + 5.0, cy - 4.2, 1.25, &fg);
                self.painter
                    .draw_line(ix + 2.5, cy - 1.5, ix + 5.0, cy - 4.2, 1.25, &fg);
                self.painter
                    .draw_line(ix + 7.5, cy - 1.5, ix + 5.0, cy - 4.2, 1.25, &fg);
                self.painter
                    .draw_line(ix + 1.5, cy + 4.2, ix + 8.5, cy + 4.2, 1.25, &fg);
            }
            2 => {
                // Circular reset arrow (恢复默认)
                self.painter
                    .draw_arc_gauge(ix + 5.2, cy + 0.2, 4.3, 1.25, 100.0, fg, fg);
                self.painter
                    .draw_line(ix + 1.2, cy - 3.6, ix + 1.2, cy - 0.6, 1.25, &fg);
                self.painter
                    .draw_line(ix + 1.2, cy - 0.6, ix + 4.2, cy - 0.6, 1.25, &fg);
            }
            _ => {
                // Sparkle / update star (检查更新)
                self.painter
                    .draw_line(ix + 5.0, cy - 4.5, ix + 5.0, cy + 4.5, 1.2, &fg);
                self.painter.draw_line(ix + 0.8, cy, ix + 9.2, cy, 1.2, &fg);
                self.painter
                    .draw_line(ix + 2.4, cy - 2.6, ix + 7.6, cy + 2.6, 1.0, &fg);
                self.painter
                    .draw_line(ix + 7.6, cy - 2.6, ix + 2.4, cy + 2.6, 1.0, &fg);
            }
        }
        self.painter.draw_text(
            label,
            Rect::new(r.x + 24.0, r.y, r.w - 30.0, r.h),
            FontStyle::Small,
            TextAlign::Center,
            &fg,
        );
        self.push_hit(r, action);
    }
}
