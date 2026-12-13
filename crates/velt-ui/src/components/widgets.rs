//! Reusable stateless widget helpers (buttons, badges, cards, segmented bars, switches, text inputs, chevrons).

use std::cell::Cell;

#[cfg(test)]
#[path = "settings_row_tests.rs"]
mod settings_row_tests;

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::painter::{FontStyle, Painter, Rect, TextAlign};
use crate::theme::Theme;
use crate::{HitRegion, UiAction, fade_color, lerp_color};

/// Draws an expand/collapse chevron vector icon via the painter.
#[inline]
pub fn draw_chevron(painter: &Painter, rect: Rect, expanded: bool, color: D2D1_COLOR_F) {
    painter.draw_chevron(rect, expanded, &color);
}

/// Draws a rounded card container and returns the inner `body` rectangle.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn push_hit(hit_regions: &mut Vec<HitRegion>, rect: Rect, action: UiAction) {
    hit_regions.push(HitRegion { rect, action });
}

#[inline(never)]
pub fn draw_card(
    painter: &Painter,
    rect: Rect,
    radius: f32,
    bg: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    pad_x: f32,
    pad_y: f32,
) -> Rect {
    draw_card_frame(painter, rect, radius, bg, border);
    Rect::new(
        rect.x + pad_x,
        rect.y + pad_y,
        (rect.w - pad_x * 2.0).max(0.0),
        (rect.h - pad_y * 2.0).max(0.0),
    )
}

/// Draws a rounded surface with a one-pixel border.
#[inline(never)]
pub(crate) fn draw_card_frame(
    painter: &Painter,
    rect: Rect,
    radius: f32,
    bg: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
) {
    painter.fill_rounded_rect(rect, radius, &bg);
    painter.stroke_rounded_rect(rect, radius, 1.0, &border);
}

/// Shared settings geometry, including right-aligned controls after narrow-window reflow.
#[cfg(test)]
pub(crate) struct SettingRow {
    pub title: Rect,
    pub description: Rect,
    pub control: Rect,
}

#[cfg(test)]
impl SettingRow {
    pub const INSET: f32 = 16.0;

    pub fn child_column(page: Rect) -> Rect {
        Rect::new(page.x, page.y, page.w, 0.0)
    }

    fn stacked(width: f32, control_width: f32) -> bool {
        control_width > 0.0 && width - 3.0 * Self::INSET - control_width < 240.0
    }

    pub fn height(width: f32, control_width: f32) -> f32 {
        if Self::stacked(width, control_width) {
            88.0
        } else {
            58.0
        }
    }

    pub fn layout(row: Rect, control_size: (f32, f32)) -> Self {
        let stacked = Self::stacked(row.w, control_size.0);
        let width = control_size.0.min((row.w - 2.0 * Self::INSET).max(0.0));
        let text_width = row.w
            - 2.0 * Self::INSET
            - if stacked || width == 0.0 {
                0.0
            } else {
                width + Self::INSET
            };
        Self {
            title: Rect::new(row.x + Self::INSET, row.y + 10.0, text_width, 18.0),
            description: Rect::new(row.x + Self::INSET, row.y + 30.0, text_width, 18.0),
            control: Rect::new(
                row.x + row.w - Self::INSET - width,
                row.y
                    + if stacked {
                        50.0
                    } else {
                        (row.h - control_size.1) * 0.5
                    },
                width,
                control_size.1,
            ),
        }
    }
}

#[inline(never)]
pub(crate) fn draw_modal_card(
    painter: &Painter,
    theme: &Theme,
    hit_regions: &mut Vec<HitRegion>,
    screen: Rect,
    size: (f32, f32),
    opacity: f32,
    dismiss: UiAction,
) -> Rect {
    let (width, height) = size;
    painter.fill_rect(
        screen,
        &D2D1_COLOR_F {
            r: 0.06,
            g: 0.09,
            b: 0.16,
            a: opacity,
        },
    );
    push_hit(hit_regions, screen, dismiss);
    let card = Rect::new(
        (screen.w - width) * 0.5,
        (screen.h - height) * 0.5,
        width,
        height,
    );
    painter.draw_shadow_rounded_rect(card, 12.0, 1.0);
    draw_card_frame(painter, card, 12.0, theme.surface, theme.border_strong);
    push_hit(hit_regions, card, UiAction::None);
    card
}

/// Draws a compact outlined monospace badge.
#[inline(never)]
pub fn draw_mini_badge(painter: &Painter, theme: &Theme, rect: Rect, text: &str) {
    painter.stroke_rounded_rect(rect, 5.0, 1.0, &theme.border_strong);
    painter.draw_text(
        text,
        rect,
        FontStyle::SmallMono,
        TextAlign::Center,
        &theme.text_2,
    );
}

/// Draws a filled pill/capsule badge with optional border.
#[inline(never)]
pub fn draw_pill_badge(
    painter: &Painter,
    rect: Rect,
    text: &str,
    bg: D2D1_COLOR_F,
    fg: D2D1_COLOR_F,
    border: Option<D2D1_COLOR_F>,
    font: FontStyle,
) {
    let radius = (rect.h * 0.5).max(4.0);
    painter.fill_rounded_rect(rect, radius, &bg);
    if let Some(stroke) = border {
        painter.stroke_rounded_rect(rect, radius, 1.0, &stroke);
    }
    painter.draw_text(text, rect, font, TextAlign::Center, &fg);
}

#[derive(Clone, Copy)]
pub(crate) enum SegmentStyle {
    /// Track `theme.track` (r=7), active `theme.surface` (r=5), pad=2, gap=0.
    Compact,
    /// Track `theme.track` + border (r=7), active `theme.panel` + `border_strong` (r=5), hover, pad=3, gap=2.
    Bordered,
    /// Track `theme.subtle` + border (r=8), active `theme.panel` + border (r=6), pad=2, gap=0.
    #[allow(dead_code)]
    Subtle,
}

#[derive(Clone, Copy)]
pub(crate) struct SegmentItem<'a> {
    pub label: &'a str,
    pub active: bool,
    pub width: Option<f32>,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn draw_segmented_control(
    painter: &Painter,
    theme: &Theme,
    hover_pos: (f32, f32),
    allow_hover: bool,
    hit_regions: &mut Vec<HitRegion>,
    track_r: Rect,
    items: &[SegmentItem<'_>],
    style: SegmentStyle,
    font: FontStyle,
    make_action: &mut dyn FnMut(usize) -> UiAction,
) {
    if items.is_empty() {
        return;
    }
    let (pad, gap, track_r_rad, seg_rad, track_bg, track_border) = match style {
        SegmentStyle::Compact => (2.0, 0.0, 7.0, 5.0, theme.track, None),
        SegmentStyle::Bordered => (3.0, 2.0, 7.0, 5.0, theme.track, Some(theme.border)),
        SegmentStyle::Subtle => (2.0, 0.0, 8.0, 6.0, theme.subtle, Some(theme.border)),
    };
    painter.fill_rounded_rect(track_r, track_r_rad, &track_bg);
    if let Some(b) = track_border {
        painter.stroke_rounded_rect(track_r, track_r_rad, 1.0, &b);
    }
    let mut fixed_sum = 0.0_f32;
    let mut auto_count = 0usize;
    for item in items {
        if let Some(w) = item.width {
            fixed_sum += w;
        } else {
            auto_count += 1;
        }
    }
    let total_gap = gap * items.len().saturating_sub(1) as f32;
    let avail = (track_r.w - pad * 2.0 - total_gap - fixed_sum).max(0.0);
    let auto_w = if auto_count > 0 {
        avail / auto_count as f32
    } else {
        0.0
    };
    let seg_h = match style {
        SegmentStyle::Bordered => (track_r.h - pad * 2.0).round(),
        _ => track_r.h - pad * 2.0,
    };
    let mut x = track_r.x + pad;
    let uniform = fixed_sum == 0.0;
    for (i, item) in items.iter().enumerate() {
        let w = item.width.unwrap_or(auto_w);
        let cur_x = if uniform {
            track_r.x + pad + i as f32 * (auto_w + gap)
        } else {
            x
        };
        let sr = match style {
            SegmentStyle::Bordered => Rect::new(cur_x.round(), (track_r.y + pad).round(), w, seg_h),
            _ => Rect::new(cur_x, track_r.y + pad, w, seg_h),
        };
        let hovered = allow_hover && sr.contains(hover_pos.0, hover_pos.1);
        match style {
            SegmentStyle::Compact => {
                if item.active {
                    painter.fill_rounded_rect(sr, seg_rad, &theme.surface);
                }
            }
            SegmentStyle::Bordered => {
                if item.active {
                    draw_card_frame(painter, sr, seg_rad, theme.panel, theme.border_strong);
                } else if hovered {
                    painter.fill_rounded_rect(sr, seg_rad, &theme.hover);
                }
            }
            SegmentStyle::Subtle => {
                if item.active {
                    draw_card_frame(painter, sr, seg_rad, theme.panel, theme.border);
                }
            }
        }
        let fg = match style {
            SegmentStyle::Compact => {
                if item.active {
                    theme.text_1
                } else {
                    theme.text_2
                }
            }
            SegmentStyle::Bordered | SegmentStyle::Subtle => {
                if item.active {
                    theme.text_1
                } else {
                    theme.text_3
                }
            }
        };
        painter.draw_text(item.label, sr, font, TextAlign::Center, &fg);
        push_hit(hit_regions, sr, make_action(i));
        x += w + gap;
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
pub(crate) enum FilterPillStyle {
    InkCapsule,
    AccentCapsule,
    TrackChip { radius: f32 },
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn draw_checkbox(
    painter: &Painter,
    theme: &Theme,
    box_r: Rect,
    checked: bool,
    hovered: bool,
    use_ink: bool,
    unchecked_bg: D2D1_COLOR_F,
    alpha: f32,
) {
    let active_bg = if use_ink { theme.ink } else { theme.accent };
    let active_fg = if use_ink {
        theme.ink_inv
    } else {
        theme.accent_inv
    };
    painter.fill_rounded_rect(
        box_r,
        4.0,
        &fade_color(if checked { active_bg } else { unchecked_bg }, alpha),
    );
    painter.stroke_rounded_rect(
        box_r,
        4.0,
        1.0,
        &fade_color(
            if checked || hovered {
                if use_ink { theme.ink } else { theme.focus }
            } else {
                theme.text_3
            },
            alpha,
        ),
    );
    if checked {
        painter.draw_text(
            "✓",
            box_r,
            FontStyle::Small,
            TextAlign::Center,
            &fade_color(active_fg, alpha),
        );
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn draw_checkbox_row(
    painter: &Painter,
    theme: &Theme,
    hover_pos: (f32, f32),
    mouse_down: bool,
    hit_regions: &mut Vec<HitRegion>,
    row_r: Rect,
    label: &str,
    checked: bool,
    use_ink: bool,
    alpha: f32,
    action: UiAction,
) {
    let hovered = row_r.contains(hover_pos.0, hover_pos.1);
    let pressed = hovered && mouse_down;
    let bg_r = Rect::new(row_r.x - 4.0, row_r.y - 1.0, row_r.w + 8.0, row_r.h + 2.0);
    if pressed {
        painter.fill_rounded_rect(bg_r, 6.0, &fade_color(theme.selected, alpha));
    } else if hovered {
        painter.fill_rounded_rect(bg_r, 6.0, &fade_color(theme.hover, alpha));
    }
    let box_r = Rect::new(row_r.x, row_r.y + (row_r.h - 15.0) * 0.5, 15.0, 15.0);
    draw_checkbox(
        painter,
        theme,
        box_r,
        checked,
        hovered,
        use_ink,
        theme.subtle,
        alpha,
    );
    painter.draw_text(
        label,
        Rect::new(row_r.x + 22.0, row_r.y, (row_r.w - 22.0).max(0.0), row_r.h),
        FontStyle::Small,
        TextAlign::Left,
        &fade_color(if hovered { theme.text_1 } else { theme.text_2 }, alpha),
    );
    push_hit(hit_regions, row_r, action);
}

#[inline(never)]
pub(crate) fn threshold_metric_color(
    theme: &Theme,
    pct: f32,
    normal: D2D1_COLOR_F,
) -> D2D1_COLOR_F {
    if pct > 90.0 {
        theme.danger
    } else if pct > 75.0 {
        theme.amber
    } else {
        normal
    }
}

#[inline(never)]
pub(crate) fn draw_progress_bar(
    painter: &Painter,
    theme: &Theme,
    rect: Rect,
    pct: f32,
    color: D2D1_COLOR_F,
    min_fill_w: f32,
    min_pct: f32,
) {
    let radius = rect.h * 0.5;
    painter.fill_rounded_rect(rect, radius, &theme.track);
    let clamped = pct.clamp(0.0, 100.0);
    let fill_w = (rect.w * (clamped / 100.0)).max(if clamped > min_pct { min_fill_w } else { 0.0 });
    if fill_w > 0.0 {
        painter.fill_rounded_rect(Rect::new(rect.x, rect.y, fill_w, rect.h), radius, &color);
    }
}

#[derive(Clone, Copy)]
pub(crate) enum CloseBtnStyle {
    Ghost,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn draw_close_icon_btn(
    painter: &Painter,
    theme: &Theme,
    hover_pos: (f32, f32),
    mouse_down: bool,
    allow_hover: bool,
    hit_regions: &mut Vec<HitRegion>,
    rect: Rect,
    style: CloseBtnStyle,
    action: UiAction,
) {
    let hovered = allow_hover && rect.contains(hover_pos.0, hover_pos.1);
    match style {
        CloseBtnStyle::Ghost => {
            if hovered {
                painter.fill_rounded_rect(
                    rect,
                    5.0,
                    &if mouse_down {
                        theme.selected
                    } else {
                        theme.hover
                    },
                );
            }
            painter.draw_text(
                "×",
                rect,
                FontStyle::BodyMedium,
                TextAlign::Center,
                &if hovered { theme.text_1 } else { theme.text_3 },
            );
        }
    }
    push_hit(hit_regions, rect, action);
}

#[inline(never)]
pub(crate) fn draw_empty_state(
    painter: &Painter,
    theme: &Theme,
    rect: Rect,
    title: &str,
    subtitle: Option<&str>,
    framed_radius: Option<f32>,
) {
    if let Some(radius) = framed_radius {
        draw_card_frame(painter, rect, radius, theme.panel, theme.border);
    }
    if let Some(sub) = subtitle {
        let cy = rect.y + rect.h * 0.36;
        painter.draw_text(
            title,
            Rect::new(rect.x, cy, rect.w, 24.0),
            FontStyle::BodyMedium,
            TextAlign::Center,
            &theme.text_1,
        );
        painter.draw_text(
            sub,
            Rect::new(rect.x + 24.0, cy + 28.0, (rect.w - 48.0).max(40.0), 18.0),
            FontStyle::SmallMono,
            TextAlign::Center,
            &theme.text_3,
        );
    } else {
        painter.draw_text(
            title,
            rect,
            FontStyle::Small,
            TextAlign::Center,
            &theme.text_3,
        );
    }
}

#[inline(never)]
pub(crate) fn draw_stat_tiles(
    painter: &Painter,
    theme: &Theme,
    x: f32,
    y: f32,
    total_w: f32,
    tile_h: f32,
    items: &[(&str, &str)],
) {
    if items.is_empty() {
        return;
    }
    let count = items.len() as f32;
    let sw = ((total_w - (count - 1.0) * 10.0) / count).max(40.0);
    for (i, (k, v)) in items.iter().enumerate() {
        let sx = x + i as f32 * (sw + 10.0);
        let tile = Rect::new(sx, y, sw, tile_h);
        draw_card_frame(painter, tile, 9.0, theme.panel, theme.border);
        painter.draw_text(
            k,
            Rect::new(sx + 12.0, y + 10.0, sw - 24.0, 14.0),
            FontStyle::Small,
            TextAlign::Left,
            &theme.text_3,
        );
        painter.draw_text(
            v,
            Rect::new(sx + 12.0, y + 28.0, sw - 24.0, 20.0),
            FontStyle::Mono,
            TextAlign::Left,
            &theme.text_1,
        );
    }
}

#[derive(Clone, Copy)]
pub(crate) struct UnderlineTabItem<'a> {
    pub label: &'a str,
    pub width: f32,
    pub active: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct UnderlineTabsStyle {
    pub gap: f32,
    pub hover_radius: f32,
    pub active_font: FontStyle,
    pub inactive_font: FontStyle,
    pub hover_brighten: bool,
    pub inactive_muted: bool,
}

/// Draws a horizontal strip of underline-style tabs and registers hit regions.
/// Returns the `(x, w)` of the active tab if present.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn draw_underline_tabs(
    painter: &Painter,
    theme: &Theme,
    hover_pos: (f32, f32),
    allow_hover: bool,
    hit_regions: &mut Vec<HitRegion>,
    x0: f32,
    y: f32,
    h: f32,
    style: UnderlineTabsStyle,
    items: &[UnderlineTabItem<'_>],
    make_action: &mut dyn FnMut(usize) -> Option<UiAction>,
) -> Option<(f32, f32)> {
    let mut x = x0;
    let mut active_span = None;
    for (i, item) in items.iter().enumerate() {
        let tr = Rect::new(x, y, item.width, h);
        let hovered = allow_hover && tr.contains(hover_pos.0, hover_pos.1);
        if style.hover_radius > 0.0 && hovered {
            painter.fill_rounded_rect(tr, style.hover_radius, &theme.hover);
        }
        let color = if item.active || (style.hover_brighten && hovered) {
            &theme.text_1
        } else if style.inactive_muted {
            &theme.text_3
        } else {
            &theme.text_2
        };
        painter.draw_text(
            item.label,
            tr,
            if item.active {
                style.active_font
            } else {
                style.inactive_font
            },
            TextAlign::Center,
            color,
        );
        if item.active {
            active_span = Some((tr.x, tr.w));
        }
        if let Some(action) = make_action(i) {
            push_hit(hit_regions, tr, action);
        }
        x += item.width + style.gap;
    }
    active_span
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn draw_outline_btn(
    painter: &Painter,
    theme: &Theme,
    hover_pos: (f32, f32),
    mouse_down: bool,
    hit_regions: &mut Vec<HitRegion>,
    rect: Rect,
    glyph: Option<crate::painter::UiGlyph>,
    label: &str,
    active: bool,
    danger: bool,
    action: UiAction,
    allow_hover: bool,
    alpha: f32,
    font: FontStyle,
) {
    let hovered = allow_hover && rect.contains(hover_pos.0, hover_pos.1);
    let pressed = hovered && mouse_down;
    let fg = if danger {
        if pressed {
            painter.fill_rounded_rect(rect, 6.0, &fade_color(theme.danger, 0.16 * alpha));
        } else if hovered {
            painter.fill_rounded_rect(rect, 6.0, &fade_color(theme.danger, 0.08 * alpha));
        }
        let border_alpha = if pressed || hovered { 0.85 } else { 0.38 };
        painter.stroke_rounded_rect(
            rect,
            6.0,
            1.0,
            &fade_color(theme.danger, border_alpha * alpha),
        );
        fade_color(theme.danger, alpha)
    } else {
        if pressed {
            painter.fill_rounded_rect(rect, 6.0, &fade_color(theme.selected, alpha));
        } else if active {
            painter.fill_rounded_rect(rect, 6.0, &fade_color(theme.accent_soft, alpha));
        } else if hovered {
            painter.fill_rounded_rect(rect, 6.0, &fade_color(theme.hover, alpha));
        }
        painter.stroke_rounded_rect(
            rect,
            6.0,
            1.0,
            &fade_color(
                if active || hovered {
                    theme.focus
                } else {
                    theme.border_strong
                },
                alpha,
            ),
        );
        fade_color(
            if active || hovered {
                theme.text_1
            } else {
                theme.text_2
            },
            alpha,
        )
    };
    if let Some(g) = glyph {
        let glyph_s = 12.0_f32;
        let gap = 5.0_f32;
        let text_w = painter.measure_text_width(label, font);
        let content_w = (glyph_s + gap + text_w).min((rect.w - 8.0).max(glyph_s));
        let start_x = (rect.x + (rect.w - content_w) * 0.5).round();
        let glyph_y = (rect.y + (rect.h - glyph_s) * 0.5).round();
        painter.draw_ui_glyph(g, Rect::new(start_x, glyph_y, glyph_s, glyph_s), fg);
        let text_x = start_x + glyph_s + gap;
        let text_avail = (rect.x + rect.w - text_x - 3.0).max(8.0);
        painter.draw_text(
            label,
            Rect::new(text_x, rect.y, text_avail, rect.h),
            font,
            TextAlign::Left,
            &fg,
        );
    } else {
        painter.draw_text(label, rect, font, TextAlign::Center, &fg);
    }
    push_hit(hit_regions, rect, action);
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn draw_segmented_two(
    painter: &Painter,
    theme: &Theme,
    hover_pos: (f32, f32),
    allow_hover: bool,
    hit_regions: &mut Vec<HitRegion>,
    track_r: Rect,
    first_w: f32,
    first_label: &str,
    second_label: &str,
    first_active: bool,
    anim_t: f32,
    first_action: UiAction,
    second_action: UiAction,
) {
    let pad = 3.0;
    let gap = 2.0;
    let seg_h = (track_r.h - pad * 2.0).round();
    let seg1_r = Rect::new(
        (track_r.x + pad).round(),
        (track_r.y + pad).round(),
        first_w.round(),
        seg_h,
    );
    let seg2_w = (track_r.w - pad * 2.0 - first_w - gap).max(20.0).round();
    let seg2_r = Rect::new(
        (seg1_r.x + seg1_r.w + gap).round(),
        (track_r.y + pad).round(),
        seg2_w,
        seg_h,
    );

    painter.fill_rounded_rect(track_r, 7.0, &theme.track);
    painter.stroke_rounded_rect(track_r, 7.0, 1.0, &theme.border);

    let clamped = anim_t.clamp(0.0, 1.0);
    let thumb_r = Rect::new(
        (seg1_r.x + (seg2_r.x - seg1_r.x) * clamped).round(),
        seg1_r.y,
        (seg1_r.w + (seg2_r.w - seg1_r.w) * clamped).round(),
        seg_h,
    );

    for (seg_r, active) in [(seg1_r, first_active), (seg2_r, !first_active)] {
        let hovered = allow_hover && seg_r.contains(hover_pos.0, hover_pos.1);
        if !active && hovered {
            painter.fill_rounded_rect(seg_r, 5.0, &theme.hover);
        }
    }

    painter.fill_rounded_rect(thumb_r, 5.0, &theme.surface);
    painter.stroke_rounded_rect(thumb_r, 5.0, 1.0, &theme.border);

    for (seg_r, label, active, action) in [
        (seg1_r, first_label, first_active, first_action),
        (seg2_r, second_label, !first_active, second_action),
    ] {
        painter.draw_text(
            label,
            seg_r,
            FontStyle::Small,
            TextAlign::Center,
            &if active { theme.text_1 } else { theme.text_2 },
        );
        push_hit(hit_regions, seg_r, action);
    }
}

#[inline(never)]
pub(crate) fn draw_pill_switch(
    painter: &Painter,
    theme: &Theme,
    hit_regions: &mut Vec<HitRegion>,
    sw_r: Rect,
    pos: f32,
    action: UiAction,
) {
    let pos = pos.clamp(0.0, 1.0);
    let track_col = lerp_color(theme.border_strong, theme.accent, pos);
    let knob_col = lerp_color(theme.ink_inv, theme.accent_inv, pos);
    painter.fill_rounded_rect(sw_r, 9.0, &track_col);
    painter.stroke_rounded_rect(sw_r, 9.0, 1.0, &theme.focus);
    let knob_x = sw_r.x + 9.0 + 14.0 * pos;
    painter.fill_circle(knob_x, sw_r.y + 9.0, 7.0, &knob_col);
    push_hit(hit_regions, sw_r, action);
}

#[inline(never)]
pub fn draw_kv(painter: &Painter, theme: &Theme, r: Rect, k: &str, v: &str, mono: bool) {
    painter.draw_text(
        k,
        Rect::new(r.x, r.y, r.w, 14.0),
        FontStyle::Small,
        TextAlign::Left,
        &theme.text_3,
    );
    painter.draw_text(
        v,
        Rect::new(r.x, r.y + 16.0, r.w - 4.0, 18.0),
        if mono {
            FontStyle::SmallMono
        } else {
            FontStyle::Small
        },
        TextAlign::Left,
        &theme.text_1,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn draw_text_with_caret_sel(
    painter: &Painter,
    theme: &Theme,
    text_selected_all: bool,
    window_focused: bool,
    caret_visible: bool,
    search_text_overflow: &Cell<f32>,
    active_ime_pos: &Cell<Option<(f32, f32)>>,
    text: &str,
    placeholder: &str,
    rect: Rect,
    style: FontStyle,
    focused: bool,
    alpha: f32,
    search_state: Option<(usize, Option<(usize, usize)>)>,
) {
    let _clip = painter.push_clip(rect);
    let mut overflow = 0.0_f32;
    let caret_pos = search_state.map_or(text.len(), |(c, _)| c.min(text.len()));
    let sel_range = search_state.map(|(_, s)| s).unwrap_or_else(|| {
        (focused && text_selected_all && !text.is_empty()).then_some((0, text.len()))
    });

    if text.is_empty() {
        if !focused {
            painter.draw_text(
                placeholder,
                rect,
                style,
                TextAlign::Left,
                &fade_color(theme.text_3, alpha),
            );
        }
    } else {
        let text_w = painter.measure_text_width(text, style);
        let caret_w = if caret_pos == text.len() {
            text_w
        } else {
            painter.measure_text_width(&text[..caret_pos], style)
        };
        let max_overflow = (text_w - (rect.w - 3.0)).max(0.0);
        if search_state.is_some() {
            let prev = search_text_overflow.get().clamp(0.0, max_overflow);
            overflow = if caret_w - prev > (rect.w - 4.0).max(0.0) {
                (caret_w - (rect.w - 4.0).max(0.0)).min(max_overflow)
            } else if caret_w < prev {
                caret_w.max(0.0)
            } else {
                prev
            };
        } else {
            overflow = max_overflow;
        }
        let text_rect = Rect::new(rect.x - overflow, rect.y, text_w + 8.0, rect.h);
        if let Some((s0, s1)) = sel_range
            && s1 > s0
        {
            let x0 = painter.measure_text_width(&text[..s0], style);
            let x1 = if s1 == text.len() {
                text_w
            } else {
                painter.measure_text_width(&text[..s1], style)
            };
            let sel_h = match style {
                FontStyle::Small | FontStyle::SmallMono => 16.0,
                _ => 18.0,
            };
            let sel_y = (rect.y + (rect.h - sel_h) * 0.5).round();
            let sel_a = 0.22;
            painter.fill_rounded_rect(
                Rect::new(
                    (rect.x - overflow + x0).round(),
                    sel_y,
                    (x1 - x0).ceil().max(4.0),
                    sel_h,
                ),
                3.0,
                &fade_color(theme.accent, sel_a * alpha),
            );
        }
        painter.draw_text(
            text,
            text_rect,
            style,
            TextAlign::Left,
            &fade_color(theme.text_1, alpha),
        );
    }
    if search_state.is_some() {
        search_text_overflow.set(overflow);
    }
    if focused {
        let caret_w = if text.is_empty() || caret_pos == 0 {
            0.0
        } else {
            painter.measure_text_width(&text[..caret_pos], style)
        };
        let caret_x = (rect.x - overflow + caret_w)
            .clamp(rect.x, (rect.x + rect.w - 2.0).max(rect.x))
            .round()
            + 0.25;
        let caret_h = match style {
            FontStyle::Small | FontStyle::SmallMono => 14.0,
            _ => 16.0,
        };
        let caret_y = (rect.y + (rect.h - caret_h) * 0.5).round();
        active_ime_pos.set(Some((caret_x, caret_y + caret_h + 2.0)));
        let has_nonempty_sel = sel_range.is_some_and(|(s0, s1)| s1 > s0);
        if window_focused && caret_visible && !has_nonempty_sel {
            painter.fill_rect(
                Rect::new(caret_x, caret_y, 1.5, caret_h),
                &fade_color(theme.ink, alpha),
            );
        }
    }
}
