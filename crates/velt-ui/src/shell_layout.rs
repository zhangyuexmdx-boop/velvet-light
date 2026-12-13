//! Fixed 3-pane shell layout (sidebar + stacked header/body) matching Taffy's
//! Flexbox solver and cumulative pixel rounding without pulling `taffy` into
//! the runtime binary.

use crate::painter::Rect;
use crate::{HEADER_H, SIDEBAR_W};

#[derive(Default)]
pub(crate) struct ShellLayout;

impl ShellLayout {
    pub(crate) fn compute(&mut self, width: f32, height: f32) -> (Rect, Rect, Rect) {
        let sidebar_x = SIDEBAR_W.round();
        let header_y = HEADER_H.round();
        let main_w = (width - SIDEBAR_W).max(0.0);
        let body_h = (height - HEADER_H).max(0.0);
        let rounded_h = height.round();
        let rounded_main_w = (SIDEBAR_W + main_w).round() - sidebar_x;
        let rounded_body_h = (HEADER_H + body_h).round() - header_y;

        (
            Rect::new(0.0, 0.0, sidebar_x, rounded_h),
            Rect::new(sidebar_x, 0.0, rounded_main_w, header_y),
            Rect::new(sidebar_x, header_y, rounded_main_w, rounded_body_h),
        )
    }
}

/// Keep the selected pill, click target, and footer rules on the same DIP grid.
/// The footer never borrows space from the scrollable settings page.
#[derive(Clone, Copy)]
pub(crate) struct SidebarNav {
    pub(crate) headings: bool,
    pub(crate) divider: f32,
    pub(crate) version_divider: f32,
    top: f32,
    step: f32,
}

impl SidebarNav {
    pub(crate) fn new(height: f32) -> Self {
        let bottom = height.round();
        let divider = bottom - 80.5;
        let headings = divider >= 349.0;
        let top = if headings { 68.0 } else { 46.0 };
        let step = ((divider - 12.0 - top) / 4.0).floor().clamp(1.0, 44.0);
        Self {
            headings,
            divider,
            version_divider: bottom - 30.5,
            top,
            step,
        }
    }

    pub(crate) fn button(self, index: usize) -> Rect {
        let (y, h) = if index == 4 {
            (self.divider + 8.5, 33.0)
        } else {
            (
                self.top + self.step * index as f32,
                (self.step - 2.0).max(1.0),
            )
        };
        Rect::new(10.0, y, SIDEBAR_W - 20.0, h)
    }

    pub(crate) fn version(self) -> Rect {
        Rect::new(18.0, self.version_divider + 4.5, SIDEBAR_W - 76.0, 22.0)
    }

    pub(crate) fn architecture(self) -> Rect {
        Rect::new(SIDEBAR_W - 56.0, self.version().y, 38.0, self.version().h)
    }
}

/// Reserve the complete action column first, including inter-button spacing.
/// Apply the persisted widths as preferences, not hard minima. Restoring a
/// wide window therefore restores a user's widths without clipped row hits.
pub(crate) fn table_columns<const N: usize>(
    available: f32,
    desired: [f32; N],
    minimum: [f32; N],
    flex: usize,
    action_width: f32,
) -> [f32; N] {
    let budget = (available - action_width).max(0.0);
    let min_total = minimum.iter().sum::<f32>();
    let mut widths: [f32; N] = std::array::from_fn(|i| {
        if desired[i].is_finite() {
            desired[i].max(minimum[i])
        } else {
            minimum[i]
        }
    });
    let total = widths.iter().sum::<f32>();
    if total > budget {
        let available_extra = (budget - min_total).max(0.0);
        let fraction = available_extra / (total - min_total).max(1.0);
        let scale = (budget / min_total.max(1.0)).min(1.0);
        for i in 0..N {
            widths[i] = (minimum[i] * scale + (widths[i] - minimum[i]) * fraction).floor();
        }
    }
    widths[flex] += budget - widths.iter().sum::<f32>();
    widths
}

#[cfg(test)]
mod tests {
    use super::*;
    use taffy::{AvailableSpace, Dimension, FlexDirection, Size, Style, TaffyError, TaffyTree};

    #[test]
    fn table_actions_fit_a_minimum_client_and_persisted_oversize_columns() {
        for width in [683., 720., 800., 960., 1240.] {
            let available = width - SIDEBAR_W - 40.;
            for drag in [false, true] {
                let name = if drag { 720. } else { 170. };
                let secondary = if drag { 320. } else { 66. };
                let users = table_columns(
                    available,
                    [140., 108., 94., 82., 102.],
                    [110., 50., 56., 58., 76.],
                    0,
                    96.,
                );
                let services = table_columns(
                    available,
                    [name, secondary, 80., 84., 90.],
                    [106., 48., 42., 58., 64.],
                    2,
                    128.,
                );
                let startup = table_columns(
                    available,
                    [name, 80., 72., secondary],
                    [110., 72., 58., 70.],
                    1,
                    64.,
                );
                for (cols, reserved, controls) in [
                    (users.as_slice(), 96., 74.),
                    (services.as_slice(), 128., 114.),
                    (startup.as_slice(), 64., 32.),
                ] {
                    assert!(cols.iter().all(|w| *w > 0.));
                    let edge = cols.iter().sum::<f32>();
                    assert_eq!(edge + reserved, available);
                    let right = (edge + (reserved - controls) / 2.).round() + controls;
                    assert!(right <= available);
                }
            }
        }
    }

    #[test]
    fn fixed_shell_matches_dynamic_flexbox_tree() -> Result<(), TaffyError> {
        let mut tree = TaffyTree::<()>::new();
        let sidebar = tree.new_leaf(Style {
            size: Size {
                width: Dimension::Length(SIDEBAR_W),
                height: Dimension::Percent(1.0),
            },
            flex_shrink: 0.0,
            ..Style::DEFAULT
        })?;
        let header = tree.new_leaf(Style {
            size: Size {
                width: Dimension::Percent(1.0),
                height: Dimension::Length(HEADER_H),
            },
            flex_shrink: 0.0,
            ..Style::DEFAULT
        })?;
        let body = tree.new_leaf(Style {
            flex_grow: 1.0,
            size: Size {
                width: Dimension::Percent(1.0),
                height: Dimension::Auto,
            },
            ..Style::DEFAULT
        })?;
        let main = tree.new_with_children(
            Style {
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                size: Size {
                    width: Dimension::Auto,
                    height: Dimension::Percent(1.0),
                },
                ..Style::DEFAULT
            },
            &[header, body],
        )?;
        let root = tree.new_with_children(
            Style {
                flex_direction: FlexDirection::Row,
                size: Size {
                    width: Dimension::Percent(1.0),
                    height: Dimension::Percent(1.0),
                },
                ..Style::DEFAULT
            },
            &[sidebar, main],
        )?;
        let mut fixed = ShellLayout;
        for width in [
            0.0, 1.0, 63.5, SIDEBAR_W, 279.9, 640.0, 940.25, 1280.0, 3840.0, 16384.0,
        ] {
            for height in [
                0.0, 1.0, 47.5, HEADER_H, 80.2, 360.0, 800.0, 2160.75, 8192.0,
            ] {
                let (sb_r, hdr_r, body_r) = fixed.compute(width, height);
                tree.compute_layout(
                    root,
                    Size {
                        width: AvailableSpace::Definite(width),
                        height: AvailableSpace::Definite(height),
                    },
                )?;
                let sb = tree.layout(sidebar)?;
                let mn = tree.layout(main)?;
                let hd = tree.layout(header)?;
                let bd = tree.layout(body)?;
                let as_tuple = |r: Rect| (r.x, r.y, r.w, r.h);
                assert_eq!(
                    as_tuple(sb_r),
                    (sb.location.x, sb.location.y, sb.size.width, sb.size.height),
                    "sidebar viewport {width} x {height}"
                );
                assert_eq!(
                    as_tuple(hdr_r),
                    (
                        mn.location.x + hd.location.x,
                        mn.location.y + hd.location.y,
                        hd.size.width,
                        hd.size.height,
                    ),
                    "header viewport {width} x {height}"
                );
                assert_eq!(
                    as_tuple(body_r),
                    (
                        mn.location.x + bd.location.x,
                        mn.location.y + bd.location.y,
                        bd.size.width,
                        bd.size.height,
                    ),
                    "body viewport {width} x {height}"
                );
            }
        }
        Ok(())
    }
}
