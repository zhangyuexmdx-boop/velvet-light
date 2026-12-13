//! Unified scroll state, input physics, scrollbar rendering/dragging, and hit-region clipping.

use crate::painter::{Painter, Rect};
use crate::theme::Theme;
use crate::{DoubleClickRegion, HitRegion, RClickRegion};

/// Horizontal viewport with wheel and thumb-drag input.
#[derive(Debug, Clone, Copy, Default)]
pub struct HorizontalScroll {
    pub viewport: Rect,
    pub content_w: f32,
    pub offset: f32,
    pub thumb: Rect,
    drag_offset: Option<f32>,
}

impl HorizontalScroll {
    pub fn max_scroll(&self) -> f32 {
        (self.content_w - self.viewport.w).max(0.0)
    }

    pub fn scroll(&mut self, steps: f32) -> bool {
        let old = self.offset;
        self.offset = (old - steps * 72.0).clamp(0.0, self.max_scroll());
        self.offset != old
    }

    pub fn draw(&mut self, painter: &Painter, theme: Theme) {
        self.offset = self.offset.clamp(0.0, self.max_scroll());
        self.thumb = Rect::default();
        if self.max_scroll() == 0.0 {
            return;
        }
        let r = self.viewport;
        let w = (r.w * r.w / self.content_w).max(24.0).min(r.w);
        let x = r.x + (r.w - w) * self.offset / self.max_scroll();
        painter.fill_rounded_rect(Rect::new(r.x, r.y + r.h - 8.0, r.w, 4.0), 2.0, &theme.track);
        self.thumb = Rect::new(x, r.y + r.h - 12.0, w, 12.0);
        painter.fill_rounded_rect(
            Rect::new(x, r.y + r.h - 8.0, w, 4.0),
            2.0,
            &theme.border_strong,
        );
    }

    pub fn start_drag(&mut self, x: f32, y: f32) -> bool {
        if self.thumb.w > 0.0 && self.thumb.contains(x, y) {
            self.drag_offset = Some(x - self.thumb.x);
            true
        } else {
            false
        }
    }

    pub fn drag(&mut self, x: f32) -> bool {
        let Some(grab) = self.drag_offset else {
            return false;
        };
        let old = self.offset;
        self.offset = ((x - grab - self.viewport.x) / (self.viewport.w - self.thumb.w).max(1.0))
            .clamp(0.0, 1.0)
            * self.max_scroll();
        old != self.offset
    }

    pub fn stop_drag(&mut self) {
        self.drag_offset = None;
    }
}

/// Alias emphasizing the unified scrollable viewport model.
pub type ScrollView = ScrollState;

/// Single source of truth for a scrollable region's offset, target, viewport, and scrollbar thumb.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScrollState {
    pub offset: f32,
    pub target: f32,
    pub viewport: Rect,
    pub content_h: f32,
    pub thumb: Rect,
    pub dragging: bool,
    pub drag_offset: f32,
}

impl ScrollState {
    #[inline]
    pub fn reset(&mut self) {
        self.offset = 0.0;
        self.target = 0.0;
    }

    #[inline]
    pub fn max_scroll(&self) -> f32 {
        (self.content_h - self.viewport.h).max(0.0)
    }

    #[inline]
    pub fn clamp(&mut self, viewport_h: f32, content_h: f32) {
        let max_scroll = (content_h - viewport_h).max(0.0);
        self.offset = self.offset.clamp(0.0, max_scroll);
        self.target = self.target.clamp(0.0, max_scroll);
    }

    /// Shared wheel + scrollbar input physics.
    pub fn apply_scroll_input(
        offset: &mut f32,
        target: &mut f32,
        max_scroll: f32,
        delta: f32,
        immediate: bool,
    ) -> bool {
        let prev_offset = *offset;
        let prev_target = *target;
        let next = (*target + delta).clamp(0.0, max_scroll);
        *target = if next <= 0.01 { 0.0 } else { next };
        if immediate {
            *offset = *target;
        } else {
            let diff = *target - *offset;
            if diff.abs() <= 0.5 {
                *offset = *target;
            } else {
                *offset += diff * 0.35;
            }
        }
        (*offset - prev_offset).abs() > 0.001
            || (*target - prev_target).abs() > 0.001
            || (*offset - *target).abs() > 0.01
    }

    #[inline]
    pub fn apply_input(&mut self, max_scroll: f32, delta: f32, immediate: bool) -> bool {
        Self::apply_scroll_input(
            &mut self.offset,
            &mut self.target,
            max_scroll,
            delta,
            immediate,
        )
    }

    /// Advances smooth scroll interpolation toward `target`; returns `true` while still animating.
    #[inline]
    pub fn step_animation(&mut self, scroll_decay: f32) -> bool {
        const SNAP_EPS: f32 = 0.25;
        if (self.offset - self.target).abs() > SNAP_EPS {
            self.offset += (self.target - self.offset) * scroll_decay;
            if (self.offset - self.target).abs() <= SNAP_EPS {
                self.offset = self.target;
                false
            } else {
                true
            }
        } else {
            self.offset = self.target;
            false
        }
    }

    #[inline]
    pub fn start_drag(&mut self, x: f32, y: f32) -> bool {
        if self.thumb.w > 0.0 && self.thumb.contains(x, y) {
            self.dragging = true;
            self.drag_offset = y - self.thumb.y;
            return true;
        }
        false
    }

    pub fn drag(&mut self, y: f32) -> bool {
        if !self.dragging {
            return false;
        }
        let max_scroll = self.max_scroll();
        let track_h = (self.viewport.h - self.thumb.h).max(1.0);
        let rel = ((y - self.drag_offset) - self.viewport.y).clamp(0.0, track_h);
        let ratio = rel / track_h;
        let delta = ratio * max_scroll - self.target;
        self.apply_input(max_scroll, delta, true)
    }

    #[inline]
    pub fn stop_drag(&mut self) {
        self.dragging = false;
    }

    /// Renders the main list scrollbar and updates `self.thumb` for hit-testing.
    pub fn draw_scrollbar(&mut self, painter: &Painter, theme: Theme, hover_pos: (f32, f32)) {
        if self.viewport.h <= 0.0 || self.content_h <= self.viewport.h + 1.0 {
            return;
        }
        let max_scroll = (self.content_h - self.viewport.h).max(1.0);
        if self.offset > max_scroll {
            self.offset = max_scroll;
            self.target = max_scroll;
        }
        let ratio = (self.viewport.h / self.content_h).clamp(0.08, 1.0);
        let thumb_h = (self.viewport.h * ratio).max(28.0);
        let track_h = (self.viewport.h - thumb_h).max(1.0);
        let thumb_y = self.viewport.y + (self.offset / max_scroll) * track_h;
        let thumb_x = self.viewport.x + self.viewport.w - 8.0;
        let thumb = Rect::new(thumb_x, thumb_y, 4.5, thumb_h);
        let hovered = self.dragging || thumb.contains(hover_pos.0, hover_pos.1);
        let mut color = if hovered {
            theme.text_3
        } else {
            theme.border_strong
        };
        color.a = if hovered { 0.75 } else { 0.55 };
        painter.fill_rounded_rect(thumb, 2.5, &color);
        self.thumb = Rect::new(thumb.x - 4.0, thumb.y, 12.0, thumb.h);
    }

    /// Renders a lightweight scrollbar inside a secondary panel such as the inspector drawer.
    pub fn draw_drawer_scrollbar(
        &self,
        painter: &Painter,
        theme: Theme,
        list_r: Rect,
        content_h: f32,
    ) {
        if list_r.h <= 0.0 || content_h <= list_r.h + 1.0 {
            return;
        }
        let max_scroll = (content_h - list_r.h).max(1.0);
        let offset = self.offset.clamp(0.0, max_scroll);
        let ratio = (list_r.h / content_h).clamp(0.08, 1.0);
        let thumb_h = (list_r.h * ratio).max(24.0);
        let track_h = (list_r.h - thumb_h).max(1.0);
        let thumb_y = list_r.y + (offset / max_scroll) * track_h;
        let thumb = Rect::new(list_r.x + list_r.w - 5.0, thumb_y, 4.0, thumb_h);
        let mut color = theme.border_strong;
        color.a = 0.6;
        painter.fill_rounded_rect(thumb, 2.0, &color);
    }

    /// Clips all hit, double-click, and right-click regions pushed since the given indices to `clip`.
    pub(crate) fn clip_regions_since(
        hit_regions: &mut Vec<HitRegion>,
        dbl_regions: &mut Vec<DoubleClickRegion>,
        rclick_regions: &mut Vec<RClickRegion>,
        hit_start: usize,
        dbl_start: usize,
        rclick_start: usize,
        clip: Rect,
    ) {
        let mut i = hit_start;
        while i < hit_regions.len() {
            if let Some(clipped) = hit_regions[i].rect.intersect(clip) {
                hit_regions[i].rect = clipped;
                i += 1;
            } else {
                hit_regions.remove(i);
            }
        }
        let mut i = dbl_start;
        while i < dbl_regions.len() {
            if let Some(clipped) = dbl_regions[i].rect.intersect(clip) {
                dbl_regions[i].rect = clipped;
                i += 1;
            } else {
                dbl_regions.remove(i);
            }
        }
        let mut i = rclick_start;
        while i < rclick_regions.len() {
            if let Some(clipped) = rclick_regions[i].rect.intersect(clip) {
                rclick_regions[i].rect = clipped;
                i += 1;
            } else {
                rclick_regions.remove(i);
            }
        }
    }
}
