//! Geometry invariants for settings rows, independent of rendering and DPI.

use super::{Rect, SettingRow};

#[test]
fn settings_rows_keep_the_right_edge_and_control_inset_across_reflow() {
    for width in [260.0, 456.0, 568.0, 720.0, 820.0] {
        let root = Rect::new(123.5, 40.0, width, 0.0);
        let mut column = root;
        for _depth in 0..=2 {
            assert_eq!(column.x, root.x);
            assert_eq!(column.w, root.w);
            assert_eq!(column.x + column.w, root.x + root.w);
            for control_width in [32.0, 80.0, 124.0, 128.0, 152.0, 178.0, 288.0, 312.0] {
                for control_height in [18.0, 26.0, 28.0] {
                    let row = Rect::new(
                        column.x,
                        column.y,
                        column.w,
                        SettingRow::height(column.w, control_width),
                    );
                    let layout = SettingRow::layout(row, (control_width, control_height));
                    let right = root.x + root.w - SettingRow::INSET;
                    assert_eq!(layout.control.x + layout.control.w, right);
                    assert_eq!(layout.title.x, row.x + SettingRow::INSET);
                    assert_eq!(layout.title.x, layout.description.x);
                    assert_eq!(layout.title.w, layout.description.w);
                    for rect in [layout.title, layout.description, layout.control] {
                        assert!(rect.w > 0.0 && rect.h > 0.0);
                        assert!(rect.x >= row.x && rect.x + rect.w <= row.x + row.w);
                        assert!(rect.y >= row.y && rect.y + rect.h <= row.y + row.h);
                    }
                    if row.h > 60.0 {
                        assert!(layout.description.y + layout.description.h <= layout.control.y);
                    } else {
                        assert!(
                            layout.title.x + layout.title.w + SettingRow::INSET <= layout.control.x
                        );
                    }
                }
            }
            column = SettingRow::child_column(column);
        }
    }
}
