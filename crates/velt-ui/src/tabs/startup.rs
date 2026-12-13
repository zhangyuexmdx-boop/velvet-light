//! Startup items tab.

use std::sync::Arc;

use crate::components::table;
use crate::painter::{FontStyle, Rect, TextAlign};
use crate::*;
use velt_core::{StartupItem, StartupSource};

fn startup_impact(item: &StartupItem) -> (&'static str, u8) {
    let cmd = item.command.as_bytes();
    let contains_ci = |haystack: &[u8], needle: &[u8]| {
        haystack
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
    };
    if contains_ci(cmd, b"docker")
        || contains_ci(cmd, b"edge")
        || contains_ci(cmd, b"chrome")
        || contains_ci(cmd, b"teams")
        || contains_ci(cmd, b"discord")
        || contains_ci(cmd, b"steam")
        || contains_ci(cmd, b"onedrive")
        || contains_ci(cmd, b"electron")
    {
        ("高", 2)
    } else if contains_ci(cmd, b"powertoys")
        || contains_ci(cmd, b"wechat")
        || contains_ci(cmd, b"qq")
        || contains_ci(cmd, b"clash")
        || contains_ci(cmd, b"spotify")
        || matches!(item.source, StartupSource::StartupFolder)
    {
        ("中", 1)
    } else {
        ("低", 0)
    }
}

impl VeltUi {
    #[inline(never)]
    pub(crate) fn draw_startup_tab(&mut self, r: Rect) {
        let mut label_buf = std::mem::take(&mut self.label_buf);
        let t = self.theme;
        let startups = std::mem::take(&mut self.startups);
        let enabled_cnt = startups.iter().filter(|item| item.enabled).count();
        self.startup_enabled = enabled_cnt;
        let exes = std::mem::take(&mut self.startup_exes);
        let body = self.draw_page_header(
            r,
            "开机启动",
            "管理注册表 Run 与启动目录中的开机自启项（非破坏性开关）",
            "",
        );
        let summary_txt = if crate::i18n::language() == crate::i18n::Language::En {
            format_text(
                &mut label_buf,
                format_args!("{enabled_cnt} / {} enabled", startups.len()),
            )
        } else {
            format_text(
                &mut label_buf,
                format_args!("{enabled_cnt} / {} 已启用", startups.len()),
            )
        };
        self.painter.draw_text(
            summary_txt,
            Rect::new(r.x + r.w - 24.0 - 140.0, r.y + 18.0, 140.0, 20.0),
            FontStyle::SmallMono,
            TextAlign::Right,
            &t.text_3,
        );

        let hdr = Rect::new(
            body.x + 24.0,
            body.y + 4.0,
            (body.w - 48.0).max(40.0),
            COLHDR_H - 4.0,
        );
        self.painter.fill_rect(
            Rect::new(hdr.x, hdr.y - 4.0, hdr.w, COLHDR_H),
            &fade_color(t.subtle, 0.62),
        );
        let hline_y = (hdr.y + hdr.h).round() - 0.5;
        let hsplit = (hdr.w * 0.5).round();
        self.painter.fill_rect(
            Rect::new(hdr.x, hline_y, hsplit, 1.0),
            &fade_color(t.accent_fill_a, 0.32),
        );
        self.painter.fill_rect(
            Rect::new(hdr.x + hsplit, hline_y, (hdr.w - hsplit).max(0.0), 1.0),
            &fade_color(t.accent_fill_b, 0.20),
        );
        let state_w = 64.0;
        let [name_w, cmd_w, impact_w, src_w] = crate::shell_layout::table_columns(
            hdr.w,
            [self.col_w(3, 0, 200.0), 80., 72., self.col_w(3, 1, 104.0)],
            [110., 72., 58., 70.],
            1,
            state_w,
        );

        self.painter.draw_text(
            "应用",
            Rect::new(hdr.x + 12.0, hdr.y, (name_w - 12.0).max(20.0), hdr.h),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );
        let c0 = ColSide {
            col_idx: 0,
            default_w: 200.0,
            min_w: 120.0,
            max_w: 720.0,
        };
        let c1 = ColSide {
            col_idx: 1,
            default_w: 104.0,
            min_w: 56.0,
            max_w: 320.0,
        };
        self.push_col_divider(hdr.x + name_w, hdr, 3, Some(c0), None);
        self.painter.draw_text(
            "命令行 / 路径",
            Rect::new(
                hdr.x + name_w + 12.0,
                hdr.y,
                (cmd_w - 12.0).max(20.0),
                hdr.h,
            ),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_3,
        );
        self.draw_static_col_divider(hdr.x + name_w + cmd_w, hdr);
        self.painter.draw_text(
            "启动影响",
            Rect::new(hdr.x + name_w + cmd_w, hdr.y, impact_w, hdr.h),
            FontStyle::Small,
            TextAlign::Center,
            &t.text_3,
        );
        self.push_col_divider(hdr.x + name_w + cmd_w + impact_w, hdr, 3, None, Some(c1));
        self.painter.draw_text(
            "来源",
            Rect::new(hdr.x + name_w + cmd_w + impact_w, hdr.y, src_w, hdr.h),
            FontStyle::Small,
            TextAlign::Center,
            &t.text_3,
        );
        self.draw_static_col_divider(hdr.x + name_w + cmd_w + impact_w + src_w, hdr);
        self.painter.draw_text(
            "状态",
            Rect::new(
                hdr.x + name_w + cmd_w + impact_w + src_w,
                hdr.y,
                state_w,
                hdr.h,
            ),
            FontStyle::Small,
            TextAlign::Center,
            &t.text_3,
        );

        let vis = self.begin_virtual_table(body, body.y + COLHDR_H, startups.len());
        let hit_start = self.hit_regions.len();
        let dbl_start = self.dbl_regions.len();
        let rclick_start = self.rclick_regions.len();
        let _clip = self.painter.push_clip(self.list_scroll.viewport);

        for (idx, item) in startups
            .iter()
            .enumerate()
            .take((vis.first + vis.count).min(startups.len()))
            .skip(vis.first)
        {
            let Some(rr) = vis.row_rect(body, idx) else {
                continue;
            };
            let hovered = !self.any_overlay_open()
                && !self.col_menu_open
                && rr.contains(self.hover_pos.0, self.hover_pos.1);
            table::draw_row_shell(
                &self.painter,
                &t,
                rr,
                self.is_context_startup(&item.id),
                hovered,
            );
            let exe = exes.get(idx).map_or("", String::as_str);
            self.draw_process_icon(exe, Rect::new(rr.x + 10.0, rr.y + 9.0, 18.0, 18.0));
            self.painter.draw_text(
                &item.name,
                Rect::new(rr.x + 36.0, rr.y, name_w - 40.0, rr.h),
                FontStyle::BodyMedium,
                TextAlign::Left,
                &t.text_1,
            );
            self.painter.draw_text(
                &item.command,
                Rect::new(
                    rr.x + 10.0 + name_w + 12.0,
                    rr.y,
                    (cmd_w - 20.0).max(20.0),
                    rr.h,
                ),
                FontStyle::SmallMono,
                TextAlign::Left,
                &t.text_3,
            );
            let (impact_lbl, impact_lvl) = startup_impact(item);
            let impact_col = match impact_lvl {
                2 => t.amber,
                1 => t.text_2,
                _ => t.text_3,
            };
            self.painter.draw_text(
                impact_lbl,
                Rect::new(rr.x + 10.0 + name_w + cmd_w, rr.y, impact_w, rr.h),
                FontStyle::Small,
                TextAlign::Center,
                &impact_col,
            );
            let src_label = match item.source {
                StartupSource::RegistryCurrentUser => "HKCU\\Run",
                StartupSource::RegistryLocalMachine => "HKLM\\Run",
                StartupSource::StartupFolder => "启动目录",
            };
            self.painter.draw_text(
                src_label,
                Rect::new(rr.x + 10.0 + name_w + cmd_w + impact_w, rr.y, src_w, rr.h),
                FontStyle::SmallMono,
                TextAlign::Center,
                &t.text_3,
            );
            let state_x = rr.x + 10.0 + name_w + cmd_w + impact_w + src_w;
            let sw_r = Rect::new(
                (state_x + (state_w - 32.0) * 0.5).round(),
                rr.y + 9.0,
                32.0,
                18.0,
            );
            let id_key = self
                .startup_id_keys
                .get(idx)
                .cloned()
                .unwrap_or_else(|| Arc::from(item.id.as_str()));
            self.draw_pill_switch(
                sw_r,
                item.enabled,
                UiAction::ToggleStartup(Arc::clone(&id_key)),
            );
        }
        self.startups = startups;
        self.startup_exes = exes;
        self.label_buf = label_buf;
        drop(_clip);
        self.clip_regions_since(
            hit_start,
            dbl_start,
            rclick_start,
            self.list_scroll.viewport,
        );
    }
}
