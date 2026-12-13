//! Unified text input focus tracking, caret/selection math, and editing operations.

/// Identifies which text input control currently holds keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusedInput {
    #[default]
    None,
    Search,
    SettingsSearch,
    RunInput,
}

/// Owned text input buffer with caret, selection anchor, and select-all state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextInputState {
    pub text: String,
    pub caret: usize,
    pub sel_anchor: Option<usize>,
    pub selected_all: bool,
}

impl TextInputState {
    pub const fn new() -> Self {
        Self {
            text: String::new(),
            caret: 0,
            sel_anchor: None,
            selected_all: false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.caret = 0;
        self.sel_anchor = None;
        self.selected_all = false;
    }

    pub fn sync_caret_bounds(&mut self) {
        sync_caret_bounds(&self.text, &mut self.caret, &mut self.sel_anchor);
    }

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        selection_range(
            self.text.len(),
            self.caret,
            self.sel_anchor,
            self.selected_all,
        )
    }

    pub fn select_all(&mut self) {
        select_all_text(
            &self.text,
            &mut self.caret,
            &mut self.sel_anchor,
            &mut self.selected_all,
        );
    }

    pub fn delete_selection(&mut self) -> bool {
        delete_selection(
            &mut self.text,
            &mut self.caret,
            &mut self.sel_anchor,
            &mut self.selected_all,
        )
    }

    pub fn pop_char(&mut self) -> bool {
        pop_char_with_caret(
            &mut self.text,
            &mut self.caret,
            &mut self.sel_anchor,
            &mut self.selected_all,
        )
    }

    pub fn pop_word(&mut self) -> bool {
        pop_word_with_caret(
            &mut self.text,
            &mut self.caret,
            &mut self.sel_anchor,
            &mut self.selected_all,
        )
    }

    pub fn delete_forward(&mut self) -> bool {
        delete_forward_with_caret(
            &mut self.text,
            &mut self.caret,
            &mut self.sel_anchor,
            &mut self.selected_all,
        )
    }

    pub fn insert_str(&mut self, s: &str) -> bool {
        insert_str_with_caret(
            &mut self.text,
            &mut self.caret,
            &mut self.sel_anchor,
            &mut self.selected_all,
            s,
        );
        true
    }

    pub fn insert_char(&mut self, ch: char) -> bool {
        insert_char_with_caret(
            &mut self.text,
            &mut self.caret,
            &mut self.sel_anchor,
            &mut self.selected_all,
            ch,
        );
        true
    }

    pub fn move_caret(&mut self, vk: u16, ctrl: bool, shift: bool) -> bool {
        move_caret_in_text(
            &self.text,
            &mut self.caret,
            &mut self.sel_anchor,
            &mut self.selected_all,
            vk,
            ctrl,
            shift,
        )
    }
}

pub fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    if i == 0 {
        return 0;
    }
    i -= 1;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    if i >= s.len() {
        return s.len();
    }
    i += 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

pub fn prev_word_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 {
        let p = prev_char_boundary(s, i);
        if s[p..i].chars().next().is_some_and(char::is_whitespace) {
            i = p;
        } else {
            break;
        }
    }
    if i == 0 {
        return 0;
    }
    let is_word =
        |c: char| c.is_ascii_alphanumeric() || c == '_' || (!c.is_ascii() && !c.is_whitespace());
    let p0 = prev_char_boundary(s, i);
    let last_word = s[p0..i].chars().next().is_some_and(is_word);
    while i > 0 {
        let p = prev_char_boundary(s, i);
        let ch = s[p..i].chars().next();
        if ch.is_some_and(|c| !c.is_whitespace() && is_word(c) == last_word) {
            i = p;
        } else {
            break;
        }
    }
    i
}

pub fn next_word_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    let is_word =
        |c: char| c.is_ascii_alphanumeric() || c == '_' || (!c.is_ascii() && !c.is_whitespace());
    if i < s.len() {
        let n0 = next_char_boundary(s, i);
        if let Some(first) = s[i..n0].chars().next()
            && !first.is_whitespace()
        {
            let first_word = is_word(first);
            while i < s.len() {
                let n = next_char_boundary(s, i);
                if s[i..n]
                    .chars()
                    .next()
                    .is_some_and(|c| !c.is_whitespace() && is_word(c) == first_word)
                {
                    i = n;
                } else {
                    break;
                }
            }
        }
    }
    while i < s.len() {
        let n = next_char_boundary(s, i);
        if s[i..n].chars().next().is_some_and(char::is_whitespace) {
            i = n;
        } else {
            break;
        }
    }
    i
}

pub fn pop_word_segment(s: &mut String) {
    while s.chars().next_back().is_some_and(char::is_whitespace) {
        s.pop();
    }
    let Some(last) = s.chars().next_back() else {
        return;
    };
    let is_word =
        |c: char| c.is_ascii_alphanumeric() || c == '_' || (!c.is_ascii() && !c.is_whitespace());
    if is_word(last) {
        while s.chars().next_back().is_some_and(is_word) {
            s.pop();
        }
    } else {
        while s
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace() && !is_word(c))
        {
            s.pop();
        }
    }
}

pub fn sync_caret_bounds(text: &str, caret: &mut usize, sel_anchor: &mut Option<usize>) {
    let clamp_boundary = |idx: usize| -> usize {
        let mut i = idx.min(text.len());
        while i > 0 && !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    *caret = clamp_boundary(*caret);
    if let Some(a) = *sel_anchor {
        *sel_anchor = Some(clamp_boundary(a));
    }
}

pub fn selection_range(
    text_len: usize,
    caret: usize,
    sel_anchor: Option<usize>,
    selected_all: bool,
) -> Option<(usize, usize)> {
    if selected_all && text_len > 0 {
        return Some((0, text_len));
    }
    let anchor = sel_anchor?.min(text_len);
    let caret = caret.min(text_len);
    if anchor != caret {
        Some((anchor.min(caret), anchor.max(caret)))
    } else {
        None
    }
}

pub fn select_all_text(
    text: &str,
    caret: &mut usize,
    sel_anchor: &mut Option<usize>,
    selected_all: &mut bool,
) {
    *caret = text.len();
    if text.is_empty() {
        *sel_anchor = None;
        *selected_all = false;
    } else {
        *sel_anchor = Some(0);
        *selected_all = true;
    }
}

pub fn delete_selection(
    text: &mut String,
    caret: &mut usize,
    sel_anchor: &mut Option<usize>,
    selected_all: &mut bool,
) -> bool {
    sync_caret_bounds(text, caret, sel_anchor);
    let Some((s0, s1)) = selection_range(text.len(), *caret, *sel_anchor, *selected_all) else {
        return false;
    };
    text.replace_range(s0..s1, "");
    *caret = s0;
    *sel_anchor = None;
    *selected_all = false;
    true
}

pub fn pop_char_with_caret(
    text: &mut String,
    caret: &mut usize,
    sel_anchor: &mut Option<usize>,
    selected_all: &mut bool,
) -> bool {
    if delete_selection(text, caret, sel_anchor, selected_all) {
        return true;
    }
    sync_caret_bounds(text, caret, sel_anchor);
    if *caret > 0 {
        let prev = prev_char_boundary(text, *caret);
        text.replace_range(prev..*caret, "");
        *caret = prev;
        *sel_anchor = None;
    }
    true
}

pub fn pop_word_with_caret(
    text: &mut String,
    caret: &mut usize,
    sel_anchor: &mut Option<usize>,
    selected_all: &mut bool,
) -> bool {
    if delete_selection(text, caret, sel_anchor, selected_all) {
        return true;
    }
    sync_caret_bounds(text, caret, sel_anchor);
    let prev = prev_word_boundary(text, *caret);
    if prev < *caret {
        text.replace_range(prev..*caret, "");
        *caret = prev;
        *sel_anchor = None;
    }
    true
}

pub fn delete_forward_with_caret(
    text: &mut String,
    caret: &mut usize,
    sel_anchor: &mut Option<usize>,
    selected_all: &mut bool,
) -> bool {
    if delete_selection(text, caret, sel_anchor, selected_all) {
        return true;
    }
    sync_caret_bounds(text, caret, sel_anchor);
    if *caret < text.len() {
        let next = next_char_boundary(text, *caret);
        text.replace_range(*caret..next, "");
        *sel_anchor = None;
        return true;
    }
    false
}

pub fn insert_str_with_caret(
    text: &mut String,
    caret: &mut usize,
    sel_anchor: &mut Option<usize>,
    selected_all: &mut bool,
    insert: &str,
) {
    sync_caret_bounds(text, caret, sel_anchor);
    let (s0, s1) = if *selected_all {
        (0, text.len())
    } else {
        selection_range(text.len(), *caret, *sel_anchor, false).unwrap_or((*caret, *caret))
    };
    text.replace_range(s0..s1, insert);
    *caret = s0 + insert.len();
    *sel_anchor = None;
    *selected_all = false;
}

pub fn insert_char_with_caret(
    text: &mut String,
    caret: &mut usize,
    sel_anchor: &mut Option<usize>,
    selected_all: &mut bool,
    ch: char,
) {
    let mut enc = [0u8; 4];
    let s = ch.encode_utf8(&mut enc);
    insert_str_with_caret(text, caret, sel_anchor, selected_all, s);
}

pub fn move_caret_in_text(
    text: &str,
    caret: &mut usize,
    sel_anchor: &mut Option<usize>,
    selected_all: &mut bool,
    vk: u16,
    ctrl: bool,
    shift: bool,
) -> bool {
    if !matches!(vk, 0x23 | 0x24 | 0x25 | 0x27) {
        return false;
    }
    sync_caret_bounds(text, caret, sel_anchor);
    let len = text.len();
    let had_sel = selection_range(len, *caret, *sel_anchor, *selected_all);
    if shift && sel_anchor.is_none() {
        *sel_anchor = Some(if *selected_all { 0 } else { *caret });
    }
    *selected_all = false;
    let next_pos = match vk {
        0x24 => 0,
        0x23 => len,
        0x25 => {
            if !shift && let Some((s0, _)) = had_sel {
                s0
            } else if ctrl {
                prev_word_boundary(text, *caret)
            } else {
                prev_char_boundary(text, *caret)
            }
        }
        0x27 => {
            if !shift && let Some((_, s1)) = had_sel {
                s1
            } else if ctrl {
                next_word_boundary(text, *caret)
            } else {
                next_char_boundary(text, *caret)
            }
        }
        _ => *caret,
    };
    *caret = next_pos;
    if !shift || *sel_anchor == Some(*caret) {
        *sel_anchor = None;
    }
    true
}

pub fn insert_hex_str(text: &mut String, selected_all: &mut bool, s: &str) {
    if *selected_all {
        text.clear();
        *selected_all = false;
    }
    for c in s.chars() {
        if text.len() < 7 && (c == '#' || c.is_ascii_hexdigit()) {
            text.push(c.to_ascii_uppercase());
        }
    }
}

pub fn insert_hex_char(text: &mut String, selected_all: &mut bool, ch: char) -> bool {
    if *selected_all {
        text.clear();
        *selected_all = false;
    }
    if text.len() < 7 && (ch == '#' || ch.is_ascii_hexdigit()) {
        text.push(ch.to_ascii_uppercase());
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_input_state_edits_selects_and_moves_caret() {
        let mut input = TextInputState::new();
        input.insert_str("hello world");
        assert_eq!(input.text, "hello world");
        assert_eq!(input.caret, 11);

        assert!(input.move_caret(0x25, true, true));
        assert_eq!(input.selection_range(), Some((6, 11)));
        assert!(input.insert_str("velt"));
        assert_eq!(input.text, "hello velt");
        assert_eq!(input.caret, 10);

        input.select_all();
        assert!(input.selected_all);
        assert_eq!(input.selection_range(), Some((0, 10)));
        assert!(input.pop_char());
        assert!(input.is_empty());
        assert!(!input.selected_all);
    }

    #[test]
    fn word_and_forward_delete_respect_utf8_boundaries() {
        let mut input = TextInputState::new();
        input.insert_str("进程/foo");
        assert!(input.move_caret(0x24, false, false));
        assert_eq!(input.caret, 0);
        assert!(input.delete_forward());
        assert_eq!(input.text, "程/foo");
        assert!(input.move_caret(0x23, false, false));
        assert!(input.pop_word());
        assert_eq!(input.text, "程/");
    }

    #[test]
    fn hex_input_filters_and_caps_at_seven_chars() {
        let mut s = String::new();
        let mut sel = false;
        insert_hex_str(&mut s, &mut sel, "#1a2b3c4d");
        assert_eq!(s, "#1A2B3C");
        sel = true;
        assert!(insert_hex_char(&mut s, &mut sel, 'f'));
        assert_eq!(s, "F");
        assert!(!insert_hex_char(&mut s, &mut sel, 'z'));
    }
}
