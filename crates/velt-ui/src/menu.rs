//! Direct2D popup context menu layout, hit-testing, and rendering.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::painter::{FontStyle, Painter, Rect, RenderPreference, TextAlign};
use crate::theme::Theme;

const MENU_PAD_Y: f32 = 6.0;
const MENU_PAD_X: f32 = 6.0;
const HEADER_H: f32 = 28.0;
const SEP_H: f32 = 9.0;
const ITEM_H: f32 = 30.0;
pub const POPUP_MENU_WIDTH: f32 = 224.0;

#[derive(Debug, Clone)]
pub enum PopupMenuEntry {
    Header(String),
    Separator,
    Action {
        id: usize,
        label: String,
        checked: bool,
        danger: bool,
    },
}

pub struct PopupMenuLayout {
    pub width: f32,
    pub height: f32,
    pub rects: Vec<(usize, Rect)>,
}

impl PopupMenuLayout {
    pub fn compute(entries: &[PopupMenuEntry], width: f32) -> Self {
        let mut y = MENU_PAD_Y;
        let mut rects = Vec::new();
        for (idx, e) in entries.iter().enumerate() {
            let h = match e {
                PopupMenuEntry::Header(_) => HEADER_H,
                PopupMenuEntry::Separator => SEP_H,
                PopupMenuEntry::Action { .. } => ITEM_H,
            };
            rects.push((idx, Rect::new(MENU_PAD_X, y, width - MENU_PAD_X * 2.0, h)));
            y += h;
        }
        Self {
            width,
            height: y + MENU_PAD_Y,
            rects,
        }
    }

    pub fn hit_test(&self, entries: &[PopupMenuEntry], lx: f32, ly: f32) -> Option<usize> {
        for &(idx, r) in &self.rects {
            if r.contains(lx, ly)
                && let PopupMenuEntry::Action { id, .. } = entries[idx]
            {
                return Some(id);
            }
        }
        None
    }
}

pub struct PopupMenuView {
    painter: Painter,
    pub theme: Theme,
    pub entries: Vec<PopupMenuEntry>,
    pub layout: PopupMenuLayout,
}

impl PopupMenuView {
    pub fn new(
        dpi: u32,
        theme: Theme,
        entries: Vec<PopupMenuEntry>,
        render_pref: RenderPreference,
    ) -> windows_core::Result<Self> {
        let mut painter = Painter::new(dpi, 100)?;
        painter.set_render_preference(render_pref);
        let layout = PopupMenuLayout::compute(&entries, POPUP_MENU_WIDTH);
        Ok(Self {
            painter,
            theme,
            entries,
            layout,
        })
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        self.painter.set_dpi(dpi);
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.painter.resize(width, height);
    }

    pub fn hit_test_command(&self, lx: f32, ly: f32) -> Option<usize> {
        self.layout.hit_test(&self.entries, lx, ly)
    }

    pub fn paint(&mut self, hwnd: HWND, hover: Option<(f32, f32)>, pressed: bool) {
        let t = self.theme;
        if self.painter.begin(hwnd, t.panel).is_err() {
            return;
        }
        let w = self.layout.width;
        let h = self.layout.height;
        let outer = Rect::new(0.5, 0.5, w - 1.0, h - 1.0);
        self.painter.fill_rounded_rect(outer, 10.0, &t.panel);
        self.painter
            .stroke_rounded_rect(outer, 10.0, 1.0, &t.border_strong);

        let hovered_id = hover.and_then(|(x, y)| self.hit_test_command(x, y));

        for &(idx, r) in &self.layout.rects {
            match &self.entries[idx] {
                PopupMenuEntry::Header(text) => {
                    self.painter
                        .fill_circle(r.x + 12.0, r.y + r.h * 0.5, 3.0, &t.accent);
                    self.painter.draw_text(
                        text,
                        Rect::new(r.x + 22.0, r.y, r.w - 28.0, r.h),
                        FontStyle::SmallMono,
                        TextAlign::Left,
                        &t.text_2,
                    );
                }
                PopupMenuEntry::Separator => {
                    let sy = (r.y + r.h * 0.5).round() + 0.5;
                    self.painter
                        .draw_line(r.x + 6.0, sy, r.x + r.w - 6.0, sy, 1.0, &t.border);
                }
                PopupMenuEntry::Action {
                    id,
                    label,
                    checked,
                    danger,
                } => {
                    let is_hover = hovered_id == Some(*id);
                    if is_hover {
                        let bg = if *danger {
                            D2D1_COLOR_F {
                                r: t.danger.r,
                                g: t.danger.g,
                                b: t.danger.b,
                                a: if pressed { 0.20 } else { 0.13 },
                            }
                        } else if pressed {
                            t.selected
                        } else {
                            t.hover
                        };
                        self.painter.fill_rounded_rect(r, 6.0, &bg);
                    }
                    if *checked {
                        self.painter.draw_text(
                            "✓",
                            Rect::new(r.x + 6.0, r.y, 16.0, r.h),
                            FontStyle::Small,
                            TextAlign::Center,
                            &t.accent,
                        );
                    }
                    let fg = if *danger && is_hover {
                        t.danger
                    } else {
                        t.text_1
                    };
                    self.painter.draw_text(
                        label,
                        Rect::new(r.x + 26.0, r.y, r.w - 32.0, r.h),
                        FontStyle::Body,
                        TextAlign::Left,
                        &fg,
                    );
                }
            }
        }

        self.painter.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_menu_layout_and_hit_test_work() {
        let entries = vec![
            PopupMenuEntry::Header("Velt · CPU 12%".into()),
            PopupMenuEntry::Separator,
            PopupMenuEntry::Action {
                id: 1,
                label: "打开".into(),
                checked: false,
                danger: false,
            },
            PopupMenuEntry::Action {
                id: 2,
                label: "退出".into(),
                checked: false,
                danger: true,
            },
        ];
        let layout = PopupMenuLayout::compute(&entries, POPUP_MENU_WIDTH);
        assert!(layout.height > 90.0);
        assert_eq!(layout.hit_test(&entries, 40.0, 14.0), None);
        assert_eq!(layout.hit_test(&entries, 40.0, 52.0), Some(1));
        assert_eq!(layout.hit_test(&entries, 40.0, 82.0), Some(2));
    }
}
