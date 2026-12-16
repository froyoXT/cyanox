//! Single-line field. The parent owns the value and forwards keys.

use gpui::prelude::*;
use gpui::{App, Context, Div, ElementId, FocusHandle, KeyDownEvent, MouseButton, div, px, rgb};

use crate::ui::theme;

/// Focused single-line editor. `cursor` is a UTF-8 byte index on a char boundary.
pub struct LineInput {
    /// Current text. Newlines from paste are stripped.
    pub value: String,
    /// Insertion point, a byte index into [`Self::value`].
    pub cursor: usize,
    /// Focus handle the parent tracks.
    pub focus: FocusHandle,
    anchor: Option<usize>,
}

impl LineInput {
    /// Build an empty field and a tab-stop focus handle from any entity context.
    pub fn new(cx: &mut Context<impl Sized>) -> Self {
        Self::from_focus(cx.focus_handle().tab_stop(true))
    }

    /// Build an empty field around an existing focus handle.
    pub fn from_focus(focus: FocusHandle) -> Self {
        Self {
            value: String::new(),
            cursor: 0,
            focus,
            anchor: None,
        }
    }

    /// Handle a key while this field is focused.
    ///
    /// Characters insert, Backspace/Delete remove, arrows and Home/End move the
    /// cursor, Ctrl/Cmd-V pastes, Ctrl/Cmd-A selects all. Returns whether the
    /// key was consumed. Cursor motion does not change [`Self::value`].
    pub fn handle_key(&mut self, event: &KeyDownEvent, cx: &mut App) -> bool {
        if event.prefer_character_input
            && let Some(text) = event.keystroke.key_char.as_deref()
            && is_insertable(text)
        {
            self.insert(text);
            return true;
        }

        let mods = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if mods.control || mods.platform || mods.function {
            if mods.secondary(cx) && !mods.alt {
                match key {
                    "v" => {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            self.insert(&text);
                        }
                        return true;
                    }
                    "a" => {
                        self.anchor = Some(0);
                        self.cursor = self.value.len();
                        return true;
                    }
                    _ => return false,
                }
            }
            return false;
        }
        if mods.alt {
            return false;
        }

        match key {
            "backspace" => {
                self.backspace();
                true
            }
            "delete" => {
                self.delete_forward();
                true
            }
            "left" => {
                self.move_by(-1, mods.shift);
                true
            }
            "right" => {
                self.move_by(1, mods.shift);
                true
            }
            "home" => {
                self.move_to(0, mods.shift);
                true
            }
            "end" => {
                self.move_to(self.value.len(), mods.shift);
                true
            }
            _ => {
                if let Some(text) = event.keystroke.key_char.as_deref()
                    && is_insertable(text)
                {
                    self.insert(text);
                    true
                } else if key == "space" {
                    self.insert(" ");
                    true
                } else {
                    false
                }
            }
        }
    }

    fn insert(&mut self, text: &str) {
        self.delete_selection();
        let cursor = snap(&self.value, self.cursor);
        let clean: String = text.chars().filter(|ch| *ch != '\n' && *ch != '\r').collect();
        if clean.is_empty() {
            self.cursor = cursor;
            return;
        }
        self.value.insert_str(cursor, &clean);
        self.cursor = cursor + clean.len();
        self.anchor = None;
    }

    fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        let cursor = snap(&self.value, self.cursor);
        let prev = prev_boundary(&self.value, cursor);
        if prev == cursor {
            self.cursor = cursor;
            return;
        }
        self.value.replace_range(prev..cursor, "");
        self.cursor = prev;
        self.anchor = None;
    }

    fn delete_forward(&mut self) {
        if self.delete_selection() {
            return;
        }
        let cursor = snap(&self.value, self.cursor);
        let next = next_boundary(&self.value, cursor);
        if next == cursor {
            self.cursor = cursor;
            return;
        }
        self.value.replace_range(cursor..next, "");
        self.cursor = cursor;
        self.anchor = None;
    }

    fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection() else {
            return false;
        };
        if start == end {
            self.anchor = None;
            return false;
        }
        self.value.replace_range(start..end, "");
        self.cursor = start;
        self.anchor = None;
        true
    }

    fn move_by(&mut self, delta: isize, extend: bool) {
        let cursor = snap(&self.value, self.cursor);
        let next = if delta < 0 {
            prev_boundary(&self.value, cursor)
        } else {
            next_boundary(&self.value, cursor)
        };
        self.move_to(next, extend);
    }

    fn move_to(&mut self, offset: usize, extend: bool) {
        let offset = snap(&self.value, offset);
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(snap(&self.value, self.cursor));
            }
            self.cursor = offset;
        } else {
            self.cursor = offset;
            self.anchor = None;
        }
    }

    fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let cursor = snap(&self.value, self.cursor);
        let anchor = snap(&self.value, anchor);
        if anchor == cursor {
            None
        } else if anchor < cursor {
            Some((anchor, cursor))
        } else {
            Some((cursor, anchor))
        }
    }
}

/// A 22px field. `width <= 0` leaves width to the parent (`flex_1`).
/// The returned div is the layout shell; the inner element owns focus and the id.
pub fn line_field(
    id: impl Into<ElementId>,
    input: &LineInput,
    placeholder: &str,
    width: f32,
) -> Div {
    let mut shell = div().h(px(22.));
    if width > 0. {
        shell = shell.w(px(width)).flex_shrink_0();
    } else {
        shell = shell.min_w_0();
    }
    let max_chars = if width > 24. {
        ((width - 16.) / 7.).floor().max(8.) as usize
    } else {
        72
    };
    let focus = input.focus.clone();
    shell.child(
        div()
            .id(id)
            .size_full()
            .flex()
            .items_center()
            .px(px(6.))
            .bg(theme::input_bg())
            .border_1()
            .border_color(theme::border())
            .rounded(px(2.))
            .text_size(px(13.))
            .line_height(px(16.))
            .font_family(theme::UI_FONT)
            .text_color(theme::text())
            .overflow_hidden()
            .cursor_text()
            .track_focus(&input.focus)
            .focus(|style| style.border_color(theme::focus_border()))
            .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
                focus.focus(window, cx);
            })
            .child(field_text(input, placeholder, max_chars)),
    )
}

fn field_text(input: &LineInput, placeholder: &str, max_chars: usize) -> Div {
    if input.value.is_empty() {
        return div()
            .min_w_0()
            .overflow_hidden()
            .text_color(theme::muted())
            .whitespace_nowrap()
            .child(placeholder.to_string());
    }

    let start = slide_start(&input.value, input.cursor, max_chars);
    let shown = &input.value[start..];
    let cursor = snap(shown, input.cursor.saturating_sub(start));
    let (sel_start, sel_end) = clipped_selection(input, start, shown);

    let mut row = div().flex().items_center().min_w_0().overflow_hidden();
    if start > 0 {
        row = row.child(span("…", false));
    }
    paint_with_caret(row, shown, cursor, sel_start, sel_end)
}

fn clipped_selection(input: &LineInput, start: usize, shown: &str) -> (usize, usize) {
    let Some((sel_start, sel_end)) = input.selection() else {
        return (0, 0);
    };
    let sel_start = snap(shown, sel_start.saturating_sub(start));
    let sel_end = snap(shown, sel_end.saturating_sub(start));
    if sel_start >= sel_end {
        (0, 0)
    } else {
        (sel_start, sel_end)
    }
}

fn paint_with_caret(
    mut row: Div,
    shown: &str,
    cursor: usize,
    sel_start: usize,
    sel_end: usize,
) -> Div {
    let cursor = snap(shown, cursor);
    let mut marks = vec![0, cursor, shown.len()];
    if sel_start < sel_end {
        marks.push(snap(shown, sel_start));
        marks.push(snap(shown, sel_end));
    }
    marks.sort_unstable();
    marks.dedup();

    let mut caret_drawn = false;
    for pair in marks.windows(2) {
        let start = pair[0];
        let end = pair[1];
        if start == cursor && !caret_drawn {
            row = row.child(caret());
            caret_drawn = true;
        }
        if start < end {
            let selected = sel_start < sel_end && start >= sel_start && end <= sel_end;
            row = push_span(row, &shown[start..end], selected);
        }
    }
    if !caret_drawn {
        row = row.child(caret());
    }
    row
}

fn push_span(row: Div, text: &str, selected: bool) -> Div {
    if text.is_empty() {
        row
    } else {
        row.child(span(text, selected))
    }
}

fn span(text: &str, selected: bool) -> Div {
    let mut el = div().flex_shrink_0().whitespace_nowrap();
    if selected {
        el = el.bg(rgb(0x264f78)).text_color(rgb(0xffffff));
    }
    el.child(text.to_string())
}

fn caret() -> Div {
    div()
        .w(px(1.))
        .h(px(14.))
        .flex_shrink_0()
        .bg(theme::text())
}

fn slide_start(value: &str, cursor: usize, max_chars: usize) -> usize {
    let cursor = snap(value, cursor);
    let mut kept = 0usize;
    let mut start = cursor;
    for (index, _) in value[..cursor].char_indices().rev() {
        if kept == max_chars {
            break;
        }
        start = index;
        kept += 1;
    }
    start
}

fn snap(value: &str, index: usize) -> usize {
    let mut index = index.min(value.len());
    while index > 0 && !value.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn prev_boundary(value: &str, index: usize) -> usize {
    let index = snap(value, index);
    value[..index]
        .char_indices()
        .next_back()
        .map(|(offset, _)| offset)
        .unwrap_or(0)
}

fn next_boundary(value: &str, index: usize) -> usize {
    let index = snap(value, index);
    value[index..]
        .chars()
        .next()
        .map(|ch| index + ch.len_utf8())
        .unwrap_or(index)
}

fn is_insertable(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|ch| !ch.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_walks_back_to_a_char_boundary() {
        let text = "a🙂b";
        assert_eq!(snap(text, 0), 0);
        assert_eq!(snap(text, 1), 1);
        assert_eq!(snap(text, 2), 1);
        assert_eq!(snap(text, 3), 1);
        assert_eq!(snap(text, text.len()), text.len());
        assert_eq!(next_boundary(text, 1), 1 + "🙂".len());
        assert_eq!(prev_boundary(text, 1 + "🙂".len()), 1);
    }

    #[test]
    fn slide_keeps_the_cursor_in_the_window() {
        let text = "abcdefghijklmnopqrstuvwxyz";
        assert_eq!(slide_start(text, 10, 4), 6);
        assert_eq!(slide_start(text, 3, 8), 0);
    }
}