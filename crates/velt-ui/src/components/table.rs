//! Shared virtualized table primitives (header row, row shell, inline actions).

use crate::painter::{Painter, Rect};
use crate::theme::Theme;

/// Precomputed visible row slice for a fixed-height virtualized list.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VisibleRows {
    pub first: usize,
    pub count: usize,
    pub stride: f32,
    pub row_h: f32,
    pub list_y: f32,
    pub bottom_y: f32,
    pub offset: f32,
}

impl VisibleRows {
    #[inline(never)]
    pub(crate) fn from_scroll(viewport: Rect, bottom_y: f32, row_h: f32, offset: f32) -> Self {
        let stride = row_h + 1.0;
        let first = (offset / stride).floor().max(0.0) as usize;
        let count = ((viewport.h / stride).ceil() as usize) + 2;
        Self {
            first,
            count,
            stride,
            row_h,
            list_y: viewport.y,
            bottom_y,
            offset,
        }
    }

    #[inline(never)]
    pub(crate) fn row_rect(&self, body: Rect, idx: usize) -> Option<Rect> {
        let ry = (self.list_y + 2.0 + idx as f32 * self.stride - self.offset).round();
        if ry + self.row_h < self.list_y || ry > self.bottom_y {
            return None;
        }
        Some(Rect::new(body.x + 10.0, ry, body.w - 22.0, self.row_h))
    }
}

/// Draws a standard table row background (selected + accent overlay, or hover highlight).
#[inline(never)]
pub(crate) fn draw_row_shell(
    painter: &Painter,
    theme: &Theme,
    rr: Rect,
    selected: bool,
    hovered: bool,
) {
    if selected {
        painter.fill_rounded_rect(rr, 8.0, &theme.selected);
        painter.fill_rounded_rect(rr, 6.0, &theme.accent_soft);
        if theme.high_contrast {
            painter.stroke_rounded_rect(rr, 6.0, 2.0, &theme.focus);
        }
    } else if hovered {
        painter.fill_rounded_rect(rr, 8.0, &theme.hover);
        if theme.high_contrast {
            painter.stroke_rounded_rect(rr, 6.0, 1.0, &theme.text_1);
        }
    }
}
