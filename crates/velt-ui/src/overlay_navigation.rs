//! Keyboard ownership for the topmost visible layer. No system action runs here.
use super::*;

#[derive(Default)]
pub(crate) struct OverlayNavigation {
    pub close: Option<usize>,
    pub(super) close_return: Option<(ActiveTab, FocusedInput)>,
    pub(super) confirm_return: Option<(ActiveTab, FocusedInput)>,
    layer: Option<Layer>,
    stop: usize,
    consume_space: bool,
    pub confirm: Option<usize>,
    pub confirm_action: Option<UiAction>,
    pub page: usize,
    pub pages: usize,
    pub menu: Option<usize>,
    pub submenu: Option<usize>,
    pub messages: VecDeque<String>,
    pub details: Option<usize>,
    copy_status: Option<bool>,
}

fn move_by(current: Option<usize>, length: usize, backwards: bool) -> usize {
    let start = current.unwrap_or(if backwards { 0 } else { length - 1 });
    if backwards {
        (start + length - 1) % length
    } else {
        (start + 1) % length
    }
}

fn menu_step(items: &[ContextMenuItem], focus: Option<usize>, backwards: bool) -> Option<usize> {
    let mut current = focus;
    for _ in 0..items.len() {
        let idx = move_by(current, items.len(), backwards);
        let item = &items[idx];
        if item.enabled && !item.is_header {
            return Some(idx);
        }
        current = Some(idx);
    }
    None
}

fn reveal_menu(items: &[ContextMenuItem], idx: usize, viewport: f32, offset: &mut f32) {
    let bottom = ContextMenuState::compute_items_height(&items[..=idx]);
    let top = bottom - ContextMenuState::item_height(&items[idx]);
    *offset = offset.max(bottom - viewport).min(top).max(0.);
}

impl VeltUi {
    pub fn swallow_overlay_char(&mut self, ch: char) -> bool {
        if std::mem::take(&mut self.overlay.consume_space) && ch == ' ' {
            return true;
        }
        self.close_modal_open
            || self.overlay.details.is_some()
            || self.context_menu.open
            || (!self.palette_open
                && (self.delete_confirm.is_some()
                    || self.col_picker_open
                    || self.col_menu_open
                    || (self.run_modal_open && self.focused_input != FocusedInput::RunInput)))
    }

    pub fn visible_message(&self) -> Option<&str> {
        if self.close_modal_open {
            return None;
        }
        self.overlay
            .messages
            .get(self.overlay.details?)
            .map(String::as_str)
    }

    pub fn set_message_copy_result(&mut self, copied: bool) {
        self.overlay.copy_status = Some(copied);
    }

    pub fn toggle_message_details(&mut self) {
        if self.overlay.details.take().is_none()
            && !self.any_overlay_open()
            && !self.overlay.messages.is_empty()
            && !self.col_menu_open
        {
            self.overlay.details = Some(0);
        }
        self.overlay.copy_status = None;
        self.overlay.page = 0;
    }

    pub(super) fn remember_message(&mut self, message: &str) {
        if self
            .overlay
            .messages
            .front()
            .is_some_and(|prev| prev == message)
        {
            return;
        }
        // A visible diagnostic remains pinned, even while more events arrive.
        if self.overlay.messages.len() >= 12 {
            if self.overlay.details == Some(11) {
                return;
            }
            self.overlay.messages.pop_back();
        }
        self.overlay.messages.push_front(message.to_owned());
        if let Some(index) = self.overlay.details.as_mut() {
            *index += 1;
        }
    }

    /// None means the focused page owns the event. Some(None) consumes it
    /// without dispatching an action, including before the first focus move.
    pub fn overlay_key(&mut self, vk: u16, shift: bool) -> Option<UiAction> {
        self.sync_overlay_focus();
        let action = self.route_overlay_key(vk, shift);
        self.overlay.consume_space = vk == 32 && action.is_some();
        action
    }

    fn route_overlay_key(&mut self, vk: u16, shift: bool) -> Option<UiAction> {
        let backwards = matches!(vk, 0x25 | 0x26) || (vk == 9 && shift);
        let step = matches!(vk, 9 | 0x25..=0x28);
        let activate = matches!(vk, 13 | 32);
        if self.close_modal_open {
            if vk == 27 {
                return Some(UiAction::CloseModalCancel);
            }
            if step {
                self.overlay.close =
                    Some(move_by(Some(self.overlay.close.unwrap_or(0)), 4, backwards));
            }
            return Some(match (activate, self.overlay.close) {
                (true, Some(0)) => UiAction::CloseModalCancel,
                (true, Some(1)) => UiAction::CloseModalToggleRemember,
                (true, Some(2)) => UiAction::CloseModalMinimizeToTray,
                (true, Some(3)) => UiAction::CloseModalExit,
                _ => UiAction::None,
            });
        }
        if let Some(layer) = self.extra_layer() {
            return self.extra_key(layer, vk, shift);
        }
        if let Some(index) = self.overlay.details {
            match vk {
                13 | 27 | 32 | 0x77 => self.toggle_message_details(),
                0x25 | 0x27 => {
                    self.overlay.details = Some(move_by(
                        Some(index),
                        self.overlay.messages.len(),
                        vk == 0x27,
                    ));
                    self.overlay.page = 0;
                    self.overlay.copy_status = None;
                }
                0x21 | 0x26 => self.overlay.page = self.overlay.page.saturating_sub(1),
                0x22 | 0x28 => {
                    self.overlay.page =
                        (self.overlay.page + 1).min(self.overlay.pages.saturating_sub(1))
                }
                _ => {}
            }
            return Some(UiAction::None);
        }
        if self.context_menu.open {
            return Some(self.menu_key(vk, shift));
        }
        if self.palette_open {
            return None;
        }
        if self.delete_confirm.is_some() {
            if vk == 27 {
                return Some(UiAction::CancelDeleteConfirm);
            }
            if step {
                self.overlay.confirm = Some(move_by(
                    Some(self.overlay.confirm.unwrap_or(0)),
                    2,
                    backwards,
                ));
            }
            match vk {
                0x21 => self.overlay.page = self.overlay.page.saturating_sub(1),
                0x22 => {
                    self.overlay.page =
                        (self.overlay.page + 1).min(self.overlay.pages.saturating_sub(1))
                }
                _ => {}
            }
            return Some(match (activate, self.overlay.confirm) {
                (true, Some(0)) => UiAction::CancelDeleteConfirm,
                (true, Some(1)) => self
                    .overlay
                    .confirm_action
                    .clone()
                    .filter(|action| confirmation_matches(self.delete_confirm.as_ref(), action))
                    .unwrap_or(UiAction::None),
                _ => UiAction::None,
            });
        }
        if vk == 0x77 && !self.any_overlay_open() && !self.col_menu_open {
            self.toggle_message_details();
            return Some(UiAction::None);
        }
        None
    }

    fn menu_key(&mut self, vk: u16, shift: bool) -> UiAction {
        let backwards = vk == 0x26 || (vk == 9 && shift);
        let step = matches!(vk, 9 | 0x26 | 0x28);
        if let Some(parent) = self.context_menu.active_submenu {
            if matches!(vk, 27 | 0x25) {
                self.overlay.menu = Some(parent);
                self.overlay.submenu = None;
                self.context_menu.active_submenu = None;
                self.context_menu.submenu_rect = None;
                return UiAction::None;
            }
            let Some(entry) = self.context_menu.items.get(parent) else {
                self.close_context_menu();
                return UiAction::None;
            };
            let items = &entry.submenu;
            if step {
                self.overlay.submenu = menu_step(items, self.overlay.submenu, backwards);
                if let Some(idx) = self.overlay.submenu {
                    reveal_menu(
                        items,
                        idx,
                        self.height - 2. * (MENU_MARGIN + MENU_PAD),
                        &mut self.context_menu.submenu_scroll_y,
                    );
                }
            } else if matches!(vk, 13 | 32)
                && let Some(item) = self.overlay.submenu.and_then(|i| items.get(i))
                && item.enabled
                && !item.is_header
            {
                return item.action.clone();
            }
            return UiAction::None;
        }
        if vk == 27 {
            return UiAction::CloseContextMenu;
        }
        let items = &self.context_menu.items;
        if step {
            self.overlay.menu = menu_step(items, self.overlay.menu, backwards);
            if let Some(idx) = self.overlay.menu {
                let header = if self.context_menu.title.is_empty() {
                    0.
                } else {
                    28.
                };
                reveal_menu(
                    items,
                    idx,
                    self.height - 2. * (MENU_MARGIN + MENU_PAD) - header,
                    &mut self.context_menu_scroll,
                );
            }
        } else if matches!(vk, 13 | 32 | 0x27)
            && let Some(idx) = self.overlay.menu
            && let Some(item) = items.get(idx)
            && item.enabled
            && !item.is_header
        {
            if !item.submenu.is_empty() {
                self.overlay.submenu = menu_step(&item.submenu, None, false);
                self.open_context_submenu(idx);
            } else if vk != 0x27 {
                return item.action.clone();
            }
        }
        UiAction::None
    }

    pub(super) fn focus_ring(&self, r: Rect) {
        self.painter.stroke_rounded_rect(
            Rect::new(r.x - 2., r.y - 2., r.w + 4., r.h + 4.),
            7.,
            1.5,
            &self.theme.focus,
        );
    }

    pub(super) fn draw_message_details(&mut self) {
        let Some(index) = self.overlay.details else {
            return;
        };
        let Some(message) = self.overlay.messages.get(index) else {
            return;
        };
        let t = self.theme;
        let text_w = MESSAGE_MODAL_W - MESSAGE_MODAL_PAD_X * 2.0;
        let wrapped_lines = count_wrapped_lines(&self.painter, message, text_w);
        let layout = MessageModalLayout::for_line_count(wrapped_lines);
        self.overlay.pages = layout.total_pages;
        self.overlay.page = self.overlay.page.min(layout.total_pages.saturating_sub(1));

        let card = widgets::draw_modal_card(
            &self.painter,
            &t,
            &mut self.hit_regions,
            Rect::new(0., 0., self.width, self.height),
            (layout.card_w, layout.card_h),
            0.28,
            UiAction::ToggleMessageDetails,
        );
        let x = card.x + MESSAGE_MODAL_PAD_X;
        let w = card.w - MESSAGE_MODAL_PAD_X * 2.0;
        self.painter.draw_text(
            "最近消息",
            Rect::new(x, card.y + 16., w, 24.),
            FontStyle::Brand,
            TextAlign::Left,
            &t.text_1,
        );
        self.overlay.pages = draw_pages(
            &self.painter,
            message,
            Rect::new(x, card.y + layout.body_y_off, w, layout.body_h),
            self.overlay.page,
            MESSAGE_MAX_ROWS,
            &t.text_1,
        );
        let meta = format_message_meta(
            &mut self.fmt_buf,
            index + 1,
            self.overlay.messages.len(),
            self.overlay.page + 1,
            self.overlay.pages,
        );
        self.painter.draw_text(
            meta,
            Rect::new(x, card.y + layout.meta_y_off, w, 20.),
            FontStyle::Small,
            TextAlign::Left,
            &t.text_2,
        );
        let (status, status_color) = match self.overlay.copy_status {
            Some(true) => ("已复制完整内容", &t.success),
            Some(false) => ("复制失败，请重试", &t.danger),
            None => ("Ctrl+C 复制全文", &t.text_2),
        };
        self.painter.draw_text(
            status,
            Rect::new(x, card.y + layout.footer_y_off, w - 110., 30.),
            FontStyle::Small,
            TextAlign::Left,
            status_color,
        );
        let close = Rect::new(
            card.x + card.w - MESSAGE_MODAL_PAD_X - 94.,
            card.y + layout.footer_y_off,
            94.,
            30.,
        );
        self.draw_outline_btn_inner(
            close,
            "关闭 · Esc",
            false,
            false,
            UiAction::ToggleMessageDetails,
            true,
            1.,
            FontStyle::Small,
        );
        self.focus_ring(close);
    }
}

const MESSAGE_MODAL_W: f32 = 460.0;
const MESSAGE_MODAL_PAD_X: f32 = 18.0;
const MESSAGE_LINE_H: f32 = 20.0;
const MESSAGE_MAX_ROWS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MessageModalLayout {
    pub card_w: f32,
    pub card_h: f32,
    pub body_y_off: f32,
    pub body_h: f32,
    pub meta_y_off: f32,
    pub footer_y_off: f32,
    pub visible_rows: usize,
    pub total_pages: usize,
}

impl MessageModalLayout {
    pub(crate) fn for_line_count(wrapped_lines: usize) -> Self {
        let lines = wrapped_lines.max(1);
        let visible_rows = lines.min(MESSAGE_MAX_ROWS);
        let total_pages = lines.div_ceil(MESSAGE_MAX_ROWS);
        let body_y_off = 50.0;
        let body_h = visible_rows as f32 * MESSAGE_LINE_H;
        let meta_y_off = body_y_off + body_h + 14.0;
        let footer_y_off = meta_y_off + 20.0 + 14.0;
        let card_h = footer_y_off + 30.0 + 16.0;
        Self {
            card_w: MESSAGE_MODAL_W,
            card_h,
            body_y_off,
            body_h,
            meta_y_off,
            footer_y_off,
            visible_rows,
            total_pages,
        }
    }
}

pub(crate) fn format_message_meta(
    buf: &mut String,
    msg_num: usize,
    msg_total: usize,
    page_num: usize,
    total_pages: usize,
) -> &str {
    if total_pages > 1 {
        format_text(
            buf,
            format_args!(
                "← → 消息 {msg_num}/{msg_total}     PgUp/PgDn 页 {page_num}/{total_pages}"
            ),
        )
    } else {
        format_text(buf, format_args!("← → 消息 {msg_num}/{msg_total}"))
    }
}

// Conservative character budget plus measured wrapping handles paths with no spaces.
// Page through all Unicode scalar boundaries; never truncate the original clipboard data.
fn for_each_wrapped_line(
    painter: &Painter,
    text: &str,
    max_w: f32,
    mut visit: impl FnMut(usize, &str),
) -> usize {
    let mut line = 0;
    for paragraph in text.split('\n') {
        let mut tail = paragraph;
        loop {
            let mut end = tail.char_indices().nth(52).map_or(tail.len(), |(n, _)| n);
            while end > 0 && painter.measure_text_width(&tail[..end], FontStyle::Small) > max_w - 4.
            {
                let prev = tail[..end].char_indices().next_back().map_or(0, |(i, _)| i);
                if prev == 0 {
                    break;
                }
                end = prev;
            }
            visit(line, &tail[..end]);
            line += 1;
            if end == tail.len() {
                break;
            }
            tail = &tail[end..];
        }
    }
    line
}

pub(super) fn count_wrapped_lines(painter: &Painter, text: &str, max_w: f32) -> usize {
    for_each_wrapped_line(painter, text, max_w, |_, _| {})
}

pub(super) fn draw_pages(
    painter: &Painter,
    text: &str,
    area: Rect,
    page: usize,
    rows: usize,
    color: &D2D1_COLOR_F,
) -> usize {
    let line = for_each_wrapped_line(painter, text, area.w, |idx, slice| {
        if idx / rows == page {
            painter.draw_text(
                slice,
                Rect::new(
                    area.x,
                    area.y + (idx % rows) as f32 * MESSAGE_LINE_H,
                    area.w,
                    MESSAGE_LINE_H,
                ),
                FontStyle::Small,
                TextAlign::Left,
                color,
            );
        }
    });
    line.div_ceil(rows)
}

/// Only the frontmost layer gets a tab stop. The update card is non-modal:
/// F6 (or Tab on an idle page) visits it, not the first key the user types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Layer {
    Picker,
    Run,
    Columns,
}

impl VeltUi {
    pub(super) fn extra_layer(&self) -> Option<Layer> {
        if self.close_modal_open {
            return None;
        }
        if self.overlay.details.is_some() || self.context_menu.open || self.palette_open {
            return None;
        }
        if self.delete_confirm.is_some() {
            return None;
        }
        if self.col_picker_open {
            return Some(Layer::Picker);
        }
        if self.run_modal_open {
            return Some(Layer::Run);
        }
        self.col_menu_open.then_some(Layer::Columns)
    }

    pub(super) fn stop_count(&self, layer: Layer) -> usize {
        match layer {
            Layer::Picker => 7 + tabs::processes::EXTRA_PROC_COLS.len(),
            Layer::Run => 4,
            Layer::Columns => 9,
        }
    }

    pub(super) fn stop_action(&self, layer: Layer, i: usize) -> UiAction {
        use UiAction as A;
        if i >= self.stop_count(layer) {
            return A::None;
        }
        match layer {
            Layer::Picker => match i {
                0..=4 => A::ToggleProcCol(i),
                _ if i + 1 == self.stop_count(layer) => A::CloseColPicker,
                _ if i + 2 == self.stop_count(layer) => A::ResetProcCols,
                _ => A::ToggleExtraProcCol(tabs::processes::EXTRA_PROC_COLS[i - 5].bit),
            },
            Layer::Run => [
                A::FocusRunInput,
                A::ToggleRunAsAdmin,
                A::CloseRunModal,
                A::SubmitRunModal,
            ][i]
                .clone(),
            Layer::Columns => match i {
                0 => A::ToggleTreeView,
                1..=5 => A::ToggleProcCol(i - 1),
                6 => A::OpenRunModal,
                7 => A::ExportCsv(ActiveTab::Processes),
                _ => A::ToggleLeakFilter,
            },
        }
    }

    pub(super) fn sync_overlay_focus(&mut self) {
        let layer = self.extra_layer();
        if self.overlay.layer != layer {
            self.overlay.layer = layer;
            self.overlay.stop = 0;
        }
        if let Some(layer) = layer {
            if self.overlay.stop >= self.stop_count(layer) {
                self.overlay.stop = 0;
            }
            if layer == Layer::Run && self.focused_input == FocusedInput::RunInput {
                self.overlay.stop = 0;
            }
        }
    }

    pub(super) fn focused_stop(&self, layer: Layer) -> usize {
        if self.overlay.layer == Some(layer) {
            self.overlay.stop
        } else {
            0
        }
    }

    pub(super) fn focused_hit(&self, layer: Layer) -> Option<usize> {
        let i = self.focused_stop(layer);
        let a = self.stop_action(layer, i);
        self.hit_regions
            .iter()
            .enumerate()
            .rev()
            .find(|(_, h)| h.action == a && (h.rect.w < self.width || h.rect.h < self.height))
            .map(|(index, _)| index)
    }

    pub(super) fn draw_extra_focus(&mut self) {
        self.sync_overlay_focus();
        if let Some(layer) = self.extra_layer()
            && let Some(index) = self.focused_hit(layer)
            && self.hit_regions[index].action != UiAction::FocusRunInput
        {
            self.focus_ring(self.hit_regions[index].rect);
        }
    }

    fn extra_key(&mut self, layer: Layer, vk: u16, shift: bool) -> Option<UiAction> {
        use UiAction as A;
        if vk == 27 {
            self.overlay.stop = 0;
            return Some(match layer {
                Layer::Picker => A::CloseColPicker,
                Layer::Run => A::CloseRunModal,
                Layer::Columns => A::ToggleColMenu,
            });
        }
        let edit = layer == Layer::Run
            && self.overlay.stop == 0
            && self.focused_input == FocusedInput::RunInput;
        if edit && !matches!(vk, 9 | 13) {
            return None;
        }
        if vk == 9 || matches!(vk, 0x25..=0x28) {
            self.overlay.stop = move_by(
                Some(self.overlay.stop),
                self.stop_count(layer),
                vk == 9 && shift || matches!(vk, 0x25 | 0x26),
            );
            if layer == Layer::Run {
                if self.overlay.stop == 0 {
                    self.set_focused_input(FocusedInput::RunInput);
                } else {
                    self.clear_text_focus();
                }
            }
        } else if matches!(vk, 13 | 32) {
            let action = if edit {
                A::SubmitRunModal
            } else {
                self.stop_action(layer, self.overlay.stop)
            };
            if action == A::FocusRunInput {
                self.set_focused_input(FocusedInput::RunInput);
            }
            // Re-arming a restart or reopening a card requires a fresh,
            // deliberate focus move, even when two keys precede a repaint.
            if matches!(action, A::CloseRunModal | A::CloseColPicker) {
                self.overlay.stop = 0;
            }
            return Some(action);
        }
        Some(A::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolated_overlay_layers_keep_keyboard_and_character_ownership() -> windows_core::Result<()> {
        let mut ui = VeltUi::new(96)?;
        ui.set_focused_input(FocusedInput::Search);
        ui.open_close_modal();
        ui.dismiss_close_modal();
        assert_eq!(ui.focused_input, FocusedInput::Search);
        ui.open_delete_startup_confirm("demo-id".into(), "demo".into(), false);
        ui.cancel_delete_confirm();
        assert_eq!(ui.focused_input, FocusedInput::Search);
        ui.run_modal_open = true;
        ui.set_focused_input(FocusedInput::RunInput);
        assert_eq!(ui.overlay_key(32, false), None);
        assert!(!ui.swallow_overlay_char(' '));
        assert_eq!(ui.overlay_key(9, false), Some(UiAction::None));
        assert_eq!(ui.overlay_key(32, false), Some(UiAction::ToggleRunAsAdmin));
        assert!(ui.swallow_overlay_char(' '));
        assert!(ui.swallow_overlay_char('x'));
        ui.overlay_key(9, true);
        assert_eq!(ui.focused_input, FocusedInput::RunInput);
        ui.overlay_key(9, true);
        assert_eq!(ui.overlay_key(13, false), Some(UiAction::SubmitRunModal));
        ui.run_modal_open = false;
        ui.col_picker_open = true;
        assert_eq!(ui.overlay_key(32, false), Some(UiAction::ToggleProcCol(0)));
        ui.overlay_key(9, true);
        assert_eq!(ui.overlay_key(13, false), Some(UiAction::CloseColPicker));
        ui.col_picker_open = false;
        ui.col_menu_open = true;
        assert_eq!(ui.overlay_key(32, false), Some(UiAction::ToggleTreeView));
        ui.overlay_key(0x26, false);
        assert_eq!(ui.overlay_key(13, false), Some(UiAction::ToggleLeakFilter));
        ui.col_menu_open = false;

        Ok(())
    }

    #[test]
    fn overlay_navigation_consumes_keys_and_requires_an_explicit_target() -> windows_core::Result<()>
    {
        let mut ui = VeltUi::new(96)?;
        ui.open_close_modal();
        assert_eq!(ui.overlay_key(13, false), Some(UiAction::None));
        assert_eq!(ui.overlay_key(9, true), Some(UiAction::None));
        assert_eq!(ui.overlay_key(32, false), Some(UiAction::CloseModalExit));
        assert_eq!(ui.overlay_key(27, false), Some(UiAction::CloseModalCancel));
        ui.dismiss_close_modal();
        ui.open_delete_startup_confirm("sample-id".into(), "sample startup".into(), false);
        assert_eq!(ui.overlay_key(13, false), Some(UiAction::None));
        ui.overlay_key(9, false);
        assert_eq!(ui.overlay_key(13, false), Some(UiAction::None));
        ui.overlay.confirm_action = Some(UiAction::ConfirmDeleteStartup("stale-id".into()));
        assert_eq!(ui.overlay_key(13, false), Some(UiAction::None));
        ui.overlay.confirm_action = Some(UiAction::ConfirmDeleteStartup("sample-id".into()));
        assert_eq!(ui.overlay_key(13, false), ui.overlay.confirm_action);
        ui.cancel_delete_confirm();
        ui.context_menu.open = true;
        ui.context_menu.items = vec![
            ContextMenuItem::header("section", false),
            ContextMenuItem::action("disabled", "", false, false, false, UiAction::OpenRunModal),
            ContextMenuItem::action("enabled", "", true, false, false, UiAction::OpenPalette),
        ];
        ui.overlay_key(0x28, false);
        assert_eq!(ui.overlay_key(13, false), Some(UiAction::OpenPalette));
        ui.close_context_menu();
        ui.show_toast("诊断详情：".repeat(120));
        ui.clear_toast();
        ui.overlay_key(0x77, false);
        let visible = ui.visible_message().unwrap().to_owned();
        ui.show_toast("更新的消息");
        assert_eq!(ui.visible_message(), Some(visible.as_str()));
        ui.overlay_key(27, false);
        assert!(ui.visible_message().is_none());
        Ok(())
    }

    #[test]
    fn message_modal_layout_adapts_height_and_hides_single_page_hint() -> windows_core::Result<()> {
        let ui = VeltUi::new(96)?;
        let text_w = MESSAGE_MODAL_W - MESSAGE_MODAL_PAD_X * 2.0;

        let short_lines = count_wrapped_lines(&ui.painter, "已设为系统默认任务管理器", text_w);
        assert_eq!(short_lines, 1);
        let short_layout = MessageModalLayout::for_line_count(short_lines);
        assert_eq!(short_layout.visible_rows, 1);
        assert_eq!(short_layout.total_pages, 1);
        assert_eq!(short_layout.body_h, MESSAGE_LINE_H);
        assert!(short_layout.card_h < 200.0);

        let mid_lines = count_wrapped_lines(&ui.painter, "第一行\n第二行\n第三行", text_w);
        assert_eq!(mid_lines, 3);
        let mid_layout = MessageModalLayout::for_line_count(mid_lines);
        assert_eq!(mid_layout.visible_rows, 3);
        assert_eq!(mid_layout.total_pages, 1);
        assert!(mid_layout.card_h > short_layout.card_h);

        let long_msg = "详细诊断信息：服务与进程监控日志记录。".repeat(25);
        let long_lines = count_wrapped_lines(&ui.painter, &long_msg, text_w);
        assert!(long_lines > MESSAGE_MAX_ROWS);
        let long_layout = MessageModalLayout::for_line_count(long_lines);
        assert_eq!(long_layout.visible_rows, MESSAGE_MAX_ROWS);
        assert!(long_layout.total_pages >= 2);
        assert_eq!(long_layout.body_h, MESSAGE_MAX_ROWS as f32 * MESSAGE_LINE_H);
        assert!(long_layout.card_h > mid_layout.card_h);
        assert_eq!(
            long_layout.card_h,
            MessageModalLayout::for_line_count(100).card_h
        );

        let mut buf = String::new();
        let single_meta = format_message_meta(&mut buf, 2, 12, 1, short_layout.total_pages);
        assert_eq!(single_meta, "← → 消息 2/12");
        assert!(!single_meta.contains("PgUp/PgDn"));

        let multi_meta = format_message_meta(&mut buf, 2, 12, 1, long_layout.total_pages);
        assert!(multi_meta.contains("← → 消息 2/12"));
        assert!(multi_meta.contains("PgUp/PgDn 页 1/"));
        Ok(())
    }
}
