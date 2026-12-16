//! Right pane: a full-height diff, with an optional code strip.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    ClipboardItem, Context, DragMoveEvent, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    ScrollDelta, ScrollEvent, ScrollHandle, ScrollStrategy, UniformListScrollHandle, Window,
    canvas, div, point, px, rgb, uniform_list,
};

use crate::core::{BlameLine, ColorSpan, EditorBuffer, FileDiff, HunkAction, highlight_line, language_choices, language_label};
use crate::ui::diff_view::{HunkClick, diff_text_px, diff_view, set_text_column_px};
use crate::ui::editor_find::{self, FindHit};
use crate::ui::line_input::{LineInput, line_field};
use crate::ui::theme;

const LINE_H: f32 = 22.0;
const CHAR_W: f32 = 7.4;
const GUTTER_W: f32 = 56.0;
/// Lines read for in-file find. A larger buffer is not scanned.
const FIND_SCAN_CAP: usize = 20_000;

/// What the editor asks the shell to do.
#[derive(Clone, Debug)]
pub enum EditorEvent {
    Close,
    Save {
        path: String,
        text: String,
    },
    Hunk {
        path: String,
        index: usize,
        action: HunkAction,
    },
    Find,
}

/// On-demand editor beside the graph.
pub struct CodeEditor {
    pub path: Option<String>,
    pub extension: String,
    pub buffer: EditorBuffer,
    pub blame: Vec<BlameLine>,
    pub diff: Option<FileDiff>,
    pub split: bool,
    pub show_diff: bool,
    /// Code lines, off until the header toggle is on.
    pub show_code: bool,
    pub readonly: bool,
    pub worktree: bool,
    content_width: f32,
    widest_line: usize,
    /// Horizontal text offset. Zero shows column 0; it only grows as the user scrolls right.
    h_scroll: f32,
    scroll: UniformListScrollHandle,
    /// Diff viewport, so the horizontal range can use the real pane width.
    diff_scroll: ScrollHandle,
    /// Bar origin x and width, written while the bar is painted.
    h_bar: Rc<Cell<(f32, f32)>>,
    /// One extra frame after the diff pane appears, so the thumb uses measured width.
    pane_kicked: Rc<Cell<bool>>,
    find: Option<LineInput>,
    find_at: usize,
    /// Matches for the open query. Refreshed when the query changes or the bar opens, not on paint.
    find_hits: Vec<FindHit>,
    language_open: bool,
    language_query: String,
    focus: FocusHandle,
}

impl CodeEditor {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            path: None,
            extension: String::new(),
            buffer: EditorBuffer::from_text(""),
            blame: Vec::new(),
            diff: None,
            split: true,
            show_diff: true,
            show_code: false,
            readonly: true,
            worktree: false,
            content_width: 800.,
            widest_line: 0,
            h_scroll: 0.,
            scroll: UniformListScrollHandle::new(),
            diff_scroll: ScrollHandle::new(),
            h_bar: Rc::new(Cell::new((0., 0.))),
            pane_kicked: Rc::new(Cell::new(false)),
            find: None,
            find_at: 0,
            find_hits: Vec::new(),
            language_open: false,
            language_query: String::new(),
            focus: cx.focus_handle().tab_stop(true),
        }
    }

    pub fn open(
        &mut self,
        path: String,
        text: String,
        blame: Vec<BlameLine>,
        diff: Option<FileDiff>,
        readonly: bool,
        worktree: bool,
    ) {
        self.extension = path.rsplit('.').next().unwrap_or("").to_string();
        self.path = Some(path);
        self.buffer = EditorBuffer::from_text(&text);
        self.blame = blame;
        self.readonly = readonly;
        self.worktree = worktree;
        self.show_diff = diff.as_ref().is_some_and(diff_has_hunks);
        self.split = true;
        // View is the default. Diff stays one click away.
        self.show_code = true;
        self.readonly = true;
        let (width, widest) = line_metrics(&text);
        self.content_width = width;
        self.widest_line = widest;
        self.h_scroll = 0.;
        self.pane_kicked.set(false);
        self.pin_scroll_origin();
        self.diff = diff;
        self.find_at = 0;
        self.language_open = false;
        self.language_query.clear();
        if self.find.is_some() {
            self.refresh_find_hits();
            if !self.find_hits.is_empty() {
                self.reveal_find_hit();
            }
        } else {
            self.find_hits.clear();
        }
    }

    pub fn reveal_line(&mut self, line: u32) {
        let line = line.saturating_sub(1) as usize;
        self.buffer.move_to_line(line);
        self.h_scroll = 0.;
        self.scroll.scroll_to_item(line, ScrollStrategy::Center);
    }

    pub fn clear(&mut self) {
        self.path = None;
        self.buffer = EditorBuffer::from_text("");
        self.blame.clear();
        self.diff = None;
        self.find = None;
        self.find_hits.clear();
        self.find_at = 0;
        self.language_open = false;
        self.language_query.clear();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if self.language_open {
            self.language_key(event, cx);
            cx.stop_propagation();
            return;
        }
        // Ctrl+F is in-file find. Do not fall through to find-file (Ctrl+P).
        if mods.control && !mods.shift && key == "f" {
            self.toggle_find(window, cx);
            cx.stop_propagation();
            return;
        }
        if key == "escape" && self.find.is_some() {
            self.close_find(window, cx);
            cx.stop_propagation();
            return;
        }
        if key == "f3" {
            self.step_find(mods.shift, cx);
            return;
        }
        if mods.control && key == "p" {
            cx.emit(EditorEvent::Find);
            return;
        }
        if mods.control && key == "s" {
            self.save(cx);
            return;
        }
        if mods.control && !mods.shift && key == "c" {
            self.copy_view(cx);
            return;
        }
        if mods.control && key == "a" {
            self.buffer.select_all();
            cx.notify();
            return;
        }
        if mods.shift && matches!(key, "left" | "right" | "up" | "down") {
            match key {
                "left" => self.buffer.move_left(true),
                "right" => self.buffer.move_right(true),
                "up" => self.buffer.move_up(true),
                "down" => self.buffer.move_down(true),
                _ => {}
            }
            cx.notify();
            return;
        }
        if key == "left" && (self.readonly || mods.alt) {
            if self.scroll_x(if mods.shift { -240. } else { -64. }) {
                cx.notify();
            }
            return;
        }
        if key == "right" && (self.readonly || mods.alt) {
            if self.scroll_x(if mods.shift { 240. } else { 64. }) {
                cx.notify();
            }
            return;
        }
        if self.readonly {
            return;
        }
        if mods.control && key == "z" {
            self.buffer.undo();
            cx.notify();
            return;
        }
        if mods.control && (key == "y" || (mods.shift && key == "z")) {
            self.buffer.redo();
            cx.notify();
            return;
        }
        if mods.control || mods.alt {
            return;
        }
        match key {
            "backspace" => self.buffer.backspace(),
            "delete" => self.buffer.delete_forward(),
            "left" => self.buffer.move_left(mods.shift),
            "right" => self.buffer.move_right(mods.shift),
            "up" => self.buffer.move_up(mods.shift),
            "down" => self.buffer.move_down(mods.shift),
            "enter" => self.buffer.insert("\n"),
            "tab" => self.buffer.insert("    "),
            "space" => self.buffer.insert(" "),
            _ => {
                if let Some(text) = event.keystroke.key_char.as_deref() {
                    if text.chars().all(|ch| !ch.is_control()) {
                        self.buffer.insert(text);
                    }
                }
            }
        }
        let (line, _) = self.buffer.cursor_line_col();
        self.scroll.scroll_to_item(line, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn copy_view(&mut self, cx: &mut Context<Self>) {
        let text = self.buffer.selected_text().unwrap_or_else(|| {
            let (line, _) = self.buffer.cursor_line_col();
            self.buffer.line(line)
        });
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Leave View. Commit snapshots stay read-only; only a worktree file can be edited.
    fn begin_edit(&mut self, cx: &mut Context<Self>) {
        if !self.worktree || self.path.is_none() {
            return;
        }
        self.readonly = false;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        if self.readonly {
            return;
        }
        let text = self.buffer.text();
        self.buffer.mark_clean();
        cx.emit(EditorEvent::Save { path, text });
        cx.notify();
    }

    fn language_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if key == "escape" {
            self.language_open = false;
            self.language_query.clear();
            cx.notify();
            return;
        }
        if mods.control || mods.alt || mods.platform {
            return;
        }
        if key == "backspace" {
            self.language_query.pop();
            cx.notify();
            return;
        }
        if key == "enter" {
            if let Some(choice) = self.filtered_languages().into_iter().next() {
                self.extension = choice.token;
            }
            self.language_open = false;
            self.language_query.clear();
            cx.notify();
            return;
        }
        if let Some(text) = event.keystroke.key_char.as_deref() {
            if text.chars().all(|ch| !ch.is_control()) && self.language_query.len() < 40 {
                self.language_query.push_str(text);
                cx.notify();
            }
        }
    }

    fn filtered_languages(&self) -> Vec<crate::core::LanguageChoice> {
        let query = self.language_query.to_ascii_lowercase();
        language_choices()
            .iter()
            .filter(|choice| query.is_empty() || choice.name.to_ascii_lowercase().contains(&query))
            .cloned()
            .collect()
    }

    /// Ctrl+F opens the bar, and the same shortcut closes it.
    fn toggle_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_some() {
            self.close_find(window, cx);
        } else {
            self.open_find(window, cx);
        }
    }

    /// Open the in-file find bar and focus its field.
    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            self.find = Some(LineInput::new(cx));
            self.find_at = 0;
            self.refresh_find_hits();
        }
        if let Some(input) = self.find.as_ref() {
            input.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Move to the next or previous match and scroll that column into view.
    fn step_find(&mut self, backward: bool, cx: &mut Context<Self>) {
        let len = self.find_hits.len();
        if len == 0 {
            cx.notify();
            return;
        }
        let current = self.find_at.min(len - 1);
        self.find_at = editor_find::step_hit(len, current, backward);
        self.reveal_find_hit();
        cx.notify();
    }

    fn on_find_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if key == "escape" || (mods.control && !mods.shift && !mods.alt && key == "f") {
            self.close_find(window, cx);
            cx.stop_propagation();
            return;
        }
        if key == "enter" && !mods.control && !mods.platform && !mods.alt {
            self.step_find(mods.shift, cx);
            cx.stop_propagation();
            return;
        }
        if key == "f3" && !mods.control && !mods.platform && !mods.alt {
            self.step_find(mods.shift, cx);
            cx.stop_propagation();
            return;
        }
        let (consumed, changed) = {
            let Some(input) = self.find.as_mut() else {
                return;
            };
            let before = input.value.clone();
            let consumed = input.handle_key(event, cx);
            (consumed, input.value != before)
        };
        if changed {
            self.refresh_find_hits();
            self.find_at = 0;
            if !self.find_hits.is_empty() {
                self.reveal_find_hit();
            }
        }
        // Modifier shortcuts the field did not take (Ctrl+S, Ctrl+F) stay with the editor.
        if !consumed && (mods.control || mods.platform || mods.alt) {
            return;
        }
        cx.notify();
        cx.stop_propagation();
    }

    fn refresh_find_hits(&mut self) {
        let query = self
            .find
            .as_ref()
            .map(|input| input.value.clone())
            .unwrap_or_default();
        let lines: Vec<String> = if query.trim().is_empty() {
            Vec::new()
        } else {
            let limit = self.buffer.line_count().min(FIND_SCAN_CAP);
            (0..limit).map(|index| self.buffer.line(index)).collect()
        };
        self.find_hits = editor_find::find_hits(&lines, &query);
        if self.find_at >= self.find_hits.len() {
            self.find_at = 0;
        }
    }

    fn reveal_find_hit(&mut self) {
        let Some(hit) = self.find_hits.get(self.find_at).copied() else {
            return;
        };
        // Matches are buffer lines. Show the code pane so the jump is on screen.
        self.show_code = true;
        self.scroll
            .scroll_to_item(hit.line, ScrollStrategy::Center);
        let max = self.max_h_scroll();
        self.h_scroll = (hit.column as f32 * CHAR_W).clamp(0., max);
        self.buffer.move_to_line(hit.line);
        let start = self.buffer.cursor();
        self.buffer.move_to(start.saturating_add(hit.column), false);
    }

    fn find_status(&self) -> String {
        let len = self.find_hits.len();
        if len == 0 {
            return "No matches".to_string();
        }
        let current = self.find_at.min(len - 1) + 1;
        format!("{current}/{len}")
    }

    fn find_bar(&self, cx: &mut Context<Self>) -> gpui::Div {
        let Some(input) = self.find.as_ref() else {
            return div();
        };
        let status = self.find_status();
        let field = line_field("editor-find", input, "Find in file", 0.).on_key_down(cx.listener(
            |this, event: &KeyDownEvent, window, cx| {
                this.on_find_key(event, window, cx);
            },
        ));
        div()
            .h(px(32.))
            .w_full()
            .flex_shrink_0()
            .overflow_hidden()
            .px(px(8.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .bg(theme::sidebar_bg())
            .border_b_1()
            .border_color(theme::border())
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(div().flex_1().min_w_0().child(field))
            .child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_size(px(11.))
                    .text_color(theme::muted())
                    .child(status),
            )
            .child(tiny(
                "find-prev",
                "Previous",
                false,
                cx.listener(|this, _event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.step_find(true, cx);
                    if let Some(input) = this.find.as_ref() {
                        input.focus.focus(window, cx);
                    }
                }),
            ))
            .child(tiny(
                "find-next",
                "Next",
                false,
                cx.listener(|this, _event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.step_find(false, cx);
                    if let Some(input) = this.find.as_ref() {
                        input.focus.focus(window, cx);
                    }
                }),
            ))
            .child(tiny(
                "find-close",
                "Close",
                false,
                cx.listener(|this, _event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.close_find(window, cx);
                }),
            ))
    }
}

impl EventEmitter<EditorEvent> for CodeEditor {}

impl Focusable for CodeEditor {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CodeEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let path = self.path.clone().unwrap_or_else(|| "No file".into());
        let dirty = self.buffer.dirty();
        let (line, _) = self.buffer.cursor_line_col();
        let blame = blame_for_line(&self.blame, (line + 1) as u32);
        let readonly = self.readonly;
        let show_code = self.show_code;
        let has_diff = self.diff.as_ref().is_some_and(diff_has_hunks);

        let mut column = div()
            .size_full()
            .min_h_0()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme::editor_bg())
            .font_family(theme::UI_FONT)
            .text_color(theme::text())
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, cx| {
                    this.focus.focus(window, cx);
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key(event, window, cx);
            }))
            .child(header(
                path.clone(),
                dirty,
                self.split,
                show_code,
                has_diff,
                readonly,
                self.worktree,
                self.find.is_some(),
                cx,
            ));
        if self.find.is_some() {
            column = column.child(self.find_bar(cx));
        }
        if self.path.is_none() {
            return column.child(empty_diff());
        }
        if blame.is_some() {
            column = column.child(blame_strip(blame));
        }
        if has_diff && !show_code {
            column = column.child(self.diff_panel(cx));
        } else {
            column = column.child(self.code_strip(true, cx));
        }
        if self.language_open {
            column = column.child(self.language_picker(cx));
        }
        column.child(self.language_status(cx))
    }
}

fn empty_diff() -> gpui::Div {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .px(px(24.))
        .child(
            div()
                .text_size(px(14.))
                .text_color(rgb(0xffffff))
                .child("Diff"),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(theme::muted())
                .text_center()
                .whitespace_normal()
                .child("Select a commit. Its first changed file opens here as a diff."),
        )
}

impl CodeEditor {
    fn language_status(&self, cx: &mut Context<Self>) -> gpui::Div {
        let label = language_label(&self.extension);
        let (line, col) = self.buffer.cursor_line_col();
        div()
            .h(px(22.))
            .w_full()
            .flex_shrink_0()
            .px(px(8.))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .bg(theme::sidebar_bg())
            .border_t_1()
            .border_color(theme::border())
            .text_size(px(11.))
            .text_color(theme::muted())
            .child(format!("Ln {}, Col {}", line + 1, col + 1))
            .child(
                div()
                    .id("language-mode")
                    .h(px(18.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .rounded(px(3.))
                    .text_color(theme::text())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, window, cx| {
                            cx.stop_propagation();
                            this.language_open = !this.language_open;
                            this.language_query.clear();
                            this.focus.focus(window, cx);
                            cx.notify();
                        }),
                    )
                    .child(label),
            )
    }

    fn language_picker(&self, cx: &mut Context<Self>) -> gpui::Div {
        let current = self.extension.clone();
        let choices = self.filtered_languages();
        let query = if self.language_query.is_empty() {
            "Select Language Mode".to_string()
        } else {
            self.language_query.clone()
        };
        let mut list = div()
            .id("language-list")
            .w(px(280.))
            .max_h(px(220.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .bg(rgb(0x252526))
            .border_1()
            .border_color(theme::border())
            .rounded(px(4.))
            .shadow_lg()
            .child(
                div()
                    .h(px(28.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(theme::border())
                    .text_size(px(12.))
                    .text_color(if self.language_query.is_empty() {
                        theme::muted()
                    } else {
                        theme::text()
                    })
                    .child(query),
            );
        if choices.is_empty() {
            list = list.child(
                div()
                    .px(px(8.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .text_color(theme::muted())
                    .child("No matching language"),
            );
        }
        for (index, choice) in choices.iter().enumerate() {
            let token = choice.token.clone();
            let selected = token == current;
            list = list.child(
                div()
                    .id(("language-choice", index))
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .text_color(theme::text())
                    .bg(if selected {
                        theme::selection()
                    } else {
                        rgb(0x252526)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.extension = token.clone();
                            this.language_open = false;
                            this.language_query.clear();
                            cx.notify();
                        }),
                    )
                    .child(choice.name.clone()),
            );
        }
        div()
            .absolute()
            .bottom(px(26.))
            .right(px(8.))
            .child(list)
    }

    fn diff_panel(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let Some(diff) = self.diff.as_ref() else {
            return div()
                .id("diff-empty")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(12.))
                .py(px(8.))
                .text_color(theme::muted())
                .child("No diff");
        };
        let path = self.path.clone().unwrap_or_default();
        let on_hunk = self.worktree.then(|| {
            let path = path.clone();
            let entity = cx.entity().clone();
            let click: HunkClick = std::rc::Rc::new(move |index, action, _window, cx| {
                entity.update(cx, |this, cx| {
                    if let Some(path) = this.path.clone() {
                        cx.emit(EditorEvent::Hunk {
                            path,
                            index,
                            action,
                        });
                    }
                });
                let _ = path;
            });
            click
        });
        let h_scroll = self.h_scroll.min(self.diff_max_scroll());
        set_text_column_px(self.diff_slice_px());
        let mut body = div().flex_1().min_h_0().relative().overflow_hidden().child(
            div()
                .id("diff-scroll")
                .size_full()
                .overflow_y_scroll()
                .overflow_x_hidden()
                .track_scroll(&self.diff_scroll)
                .child(diff_view(diff, self.split, on_hunk, h_scroll)),
        );
        if self.split {
            // The per-row rule stops at the last line. This one is pinned to the pane.
            body = body.child(Self::split_pane_rule());
        }
        div()
            .id("diff-panel")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(body)
            .child(self.h_scrollbar(cx))
    }

    /// Center rule for a side-by-side diff. Stretches with the pane, not the text.
    fn split_pane_rule() -> gpui::Div {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(2.))
            .left(gpui::relative(0.5))
            .ml(px(-1.))
            .bg(rgb(0x858585))
    }

    /// Fixed bottom strip. Sibling of the diff, so it cannot paint over it.
    fn code_strip(&self, fill: bool, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let count = self.buffer.line_count();
        let extension = self.extension.clone();
        let entity = cx.entity().clone();
        let mut pane = div()
            .id("code-pane")
            .w_full()
            .overflow_hidden()
            .flex()
            .flex_col();
        pane = if fill {
            pane.flex_1().min_h_0()
        } else {
            pane.h(px(160.))
                .flex_shrink_0()
                .border_t_1()
                .border_color(theme::border())
        };
        self.pin_scroll_origin();
        let h_scroll = self.h_scroll;
        let view_px = self.text_viewport();
        pane.on_scroll_wheel(cx.listener(move |this, event: &ScrollEvent, _window, cx| {
            let dx = horizontal_delta(event);
            if dx == 0. {
                return;
            }
            if this.scroll_x(-dx) {
                cx.notify();
            }
        }))
        .child(
            uniform_list(
                "code-lines",
                count,
                move |range: Range<usize>, _window, cx| {
                    let editor = entity.read(cx);
                    range
                        .map(|index| {
                            let pick = entity.clone();
                            line_row(
                                index,
                                &editor.buffer.line(index),
                                &extension,
                                editor.buffer.cursor_line_col(),
                                gutter_kind(editor.diff.as_ref(), index + 1),
                                h_scroll,
                                view_px,
                            )
                            .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                                pick.update(cx, |editor, cx| {
                                    editor.buffer.select_line(index);
                                    cx.notify();
                                });
                            })
                        })
                        .collect::<Vec<_>>()
                },
            )
            .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::FitList)
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0()
            .w_full(),
        )
        .child(self.h_scrollbar(cx))
    }

    fn text_viewport(&self) -> f32 {
        self.scroll
            .0
            .borrow()
            .last_item_size
            .map(|size| (size.item.width.as_f32() - GUTTER_W - 16.).max(120.))
            .unwrap_or(640.)
    }

    fn max_h_scroll(&self) -> f32 {
        if self.diff_open() {
            self.diff_max_scroll()
        } else {
            (self.content_width - self.text_viewport() - GUTTER_W).max(0.)
        }
    }

    fn diff_open(&self) -> bool {
        self.diff.as_ref().is_some_and(diff_has_hunks) && !self.show_code
    }

    fn diff_max_scroll(&self) -> f32 {
        let Some(diff) = self.diff.as_ref() else {
            return 0.;
        };
        (diff_text_px(diff) + 8. - self.diff_text_view()).max(0.)
    }

    fn measured_pane(&self) -> Option<f32> {
        let pane = self.diff_scroll.bounds().size.width.as_f32();
        (pane > 40.).then_some(pane)
    }

    /// Viewport used for the scroll range. Unmeasured panes stay small so the tail is reachable.
    fn diff_text_view(&self) -> f32 {
        match self.measured_pane() {
            Some(pane) if self.split => (pane * 0.5 - 46. - 24.).max(48.),
            Some(pane) => (pane - 32.).max(48.),
            None => 96.,
        }
    }

    /// Slice width. A little wider than the column, so the right edge is not a blank strip.
    fn diff_slice_px(&self) -> f32 {
        match self.measured_pane() {
            Some(pane) if self.split => (pane * 0.5 - 40.).max(80.),
            Some(pane) => pane.max(80.),
            None => 800.,
        }
    }

    fn scroll_x(&mut self, delta: f32) -> bool {
        let next = (self.h_scroll + delta).clamp(0., self.max_h_scroll());
        let moved = pixel_moved(self.h_scroll, next);
        self.h_scroll = next;
        moved
    }

    fn seek_bar(&mut self, pointer_x: f32, bar_x: f32, bar_w: f32) -> bool {
        if bar_w <= 1. {
            return false;
        }
        let next = h_scroll_from_pointer(pointer_x, bar_x, bar_w, self.max_h_scroll());
        let moved = pixel_moved(self.h_scroll, next);
        self.h_scroll = next;
        moved
    }

    /// A 14px strip under the lines. Sibling of the scroller, so it cannot paint over text.
    fn h_scrollbar(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let max = self.max_h_scroll();
        let scroll = self.h_scroll.clamp(0., max);
        let (left, width) = thumb_span(scroll, max, self.thumb_ratio(max));
        let slot = self.h_bar.clone();
        let kicked = self.pane_kicked.clone();
        let kick = self.diff_open() && !self.pane_kicked.get();
        div()
            .id("editor-h-scroll")
            .h(px(14.))
            .w_full()
            .flex_shrink_0()
            .relative()
            .bg(rgb(0x1e1e1e))
            .border_t_1()
            .border_color(theme::border())
            .child(
                canvas(
                    move |bounds, window, _| {
                        slot.set((bounds.origin.x.as_f32(), bounds.size.width.as_f32()));
                        if kick && !kicked.get() {
                            kicked.set(true);
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .w_full()
                .h(px(14.)),
            )
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .left(gpui::relative(left))
                    .w(gpui::relative(width))
                    .min_w(px(28.))
                    .h(px(8.))
                    .rounded(px(4.))
                    .bg(rgb(0x6e6e6e)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                    let (x, w) = this.h_bar.get();
                    if this.seek_bar(event.position.x.as_f32(), x, w) {
                        cx.notify();
                    }
                }),
            )
            .on_drag(HBarDrag, |_, _, _, cx| cx.new(|_| HScrollGhost))
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<HBarDrag>, _window, cx| {
                    let x = event.bounds.origin.x.as_f32();
                    let w = event.bounds.size.width.as_f32();
                    this.h_bar.set((x, w));
                    if this.seek_bar(event.event.position.x.as_f32(), x, w) {
                        cx.notify();
                    }
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _window, cx| {
                let delta = bar_wheel_delta(event);
                if delta == 0. {
                    return;
                }
                if this.scroll_x(-delta) {
                    cx.notify();
                }
            }))
    }

    fn thumb_ratio(&self, max: f32) -> f32 {
        if max <= 1. {
            return 1.;
        }
        let content = if self.diff_open() {
            self.diff.as_ref().map(diff_text_px).unwrap_or(0.) + 8.
        } else {
            (self.content_width - GUTTER_W).max(1.)
        };
        let view = if self.diff_open() {
            self.diff_text_view()
        } else {
            self.text_viewport()
        };
        (view / content).clamp(0.08, 0.92)
    }

    fn pin_scroll_origin(&self) {
        let handle = &self.scroll.0.borrow().base_handle;
        let offset = handle.offset();
        if offset.x != px(0.) {
            handle.set_offset(point(px(0.), offset.y));
        }
    }
}

fn diff_has_hunks(diff: &FileDiff) -> bool {
    !diff.hunks.is_empty()
}

fn header(
    path: String,
    dirty: bool,
    split: bool,
    show_code: bool,
    has_diff: bool,
    readonly: bool,
    worktree: bool,
    finding: bool,
    cx: &mut Context<CodeEditor>,
) -> gpui::Div {
    let mut bar = div()
        .h(px(28.))
        .w_full()
        .overflow_hidden()
        .flex_shrink_0()
        .px(px(8.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .bg(theme::sidebar_bg())
        .border_b_1()
        .border_color(theme::border());
    if has_diff {
        bar = bar
            .child(tiny(
                "split",
                if split { "Unified" } else { "Side by side" },
                false,
                cx.listener(|this, _event: &gpui::MouseDownEvent, _window, cx| {
                    this.split = !this.split;
                    cx.notify();
                }),
            ))
            .child(tiny(
                "view",
                "View",
                show_code,
                cx.listener(|this, _event: &gpui::MouseDownEvent, _window, cx| {
                    this.show_code = true;
                    cx.notify();
                }),
            ))
            .child(tiny(
                "diff",
                "Diff",
                !show_code,
                cx.listener(|this, _event: &gpui::MouseDownEvent, _window, cx| {
                    this.show_code = false;
                    this.pane_kicked.set(false);
                    cx.notify();
                }),
            ));
    }
    bar.child(tiny(
        "save",
        mode_label(readonly, worktree),
        !readonly,
        cx.listener(|this, _event: &gpui::MouseDownEvent, _window, cx| {
            if this.readonly {
                this.begin_edit(cx);
            } else {
                this.save(cx);
            }
        }),
    ))
    .child(tiny(
        "find",
        "Find",
        finding,
        cx.listener(|this, _event: &gpui::MouseDownEvent, window, cx| {
            cx.stop_propagation();
            this.toggle_find(window, cx);
        }),
    ))
    .child(
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(px(12.))
            .child(if dirty { format!("● {path}") } else { path }),
    )
}

fn mode_label(readonly: bool, worktree: bool) -> &'static str {
    if !readonly {
        "Save"
    } else if worktree {
        "Edit"
    } else {
        "View"
    }
}

fn tiny(
    id: &'static str,
    label: &'static str,
    on: bool,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .h(px(20.))
        .px(px(6.))
        .flex()
        .items_center()
        .rounded(px(3.))
        .bg(if on {
            theme::selection()
        } else {
            theme::input_bg()
        })
        .text_size(px(11.))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(MouseButton::Left, on_click)
        .child(label)
}

fn blame_strip(blame: Option<&BlameLine>) -> gpui::Div {
    let text = match blame {
        Some(line) => format!(
            "{} • {} • {}",
            line.author,
            crate::ui::format::relative_time(line.time, unix_now()),
            line.summary
        ),
        None => "No blame for this line".into(),
    };
    div()
        .h(px(22.))
        .flex_shrink_0()
        .px(px(8.))
        .flex()
        .items_center()
        .text_size(px(11.))
        .text_color(theme::muted())
        .bg(rgb(0x252526))
        .border_b_1()
        .border_color(theme::border())
        .child(text)
}

fn display_line(text: &str) -> String {
    text.replace('\t', "    ")
}

fn line_width(text: &str) -> f32 {
    GUTTER_W + 24. + display_line(text).chars().count() as f32 * CHAR_W
}

fn line_metrics(text: &str) -> (f32, usize) {
    let mut width = 800f32;
    let mut index = 0usize;
    for (i, line) in text.lines().enumerate() {
        let w = line_width(line);
        if w > width {
            width = w;
            index = i;
        }
    }
    (width, index)
}

/// Map a pointer inside the horizontal bar to a scroll offset.
///
/// A click at 25% of the bar seeks to 25% of `max`. A drag is the same
/// mapping at the new pointer x, so a 10px move is `(10 / bar_w) * max`,
/// not a jump to the end.
fn h_scroll_from_pointer(pointer_x: f32, bar_x: f32, bar_w: f32, max: f32) -> f32 {
    if !(bar_w > 1.) || !(max > 0.) {
        return 0.;
    }
    let fraction = ((pointer_x - bar_x) / bar_w).clamp(0., 1.);
    fraction * max
}

/// Wheel over the bar. Vertical ticks count too, and one event stays a small step.
fn bar_wheel_delta(event: &ScrollEvent) -> f32 {
    let raw = match &event.delta {
        ScrollDelta::Pixels(delta) => {
            let x = delta.x.as_f32();
            if x.abs() > 0.5 { x } else { delta.y.as_f32() }
        }
        ScrollDelta::Lines(delta) => {
            let lines = if delta.x.abs() > 0.01 {
                delta.x
            } else {
                delta.y
            };
            lines * 32.
        }
    };
    raw.clamp(-96., 96.)
}

fn thumb_span(scroll: f32, max: f32, ratio: f32) -> (f32, f32) {
    let width = if max <= 1. {
        1.
    } else {
        ratio.clamp(0.08, 0.92)
    };
    let pos = if max <= 1. {
        0.
    } else {
        (scroll / max).clamp(0., 1.)
    };
    (pos * (1. - width), width)
}

#[derive(Clone, Copy)]
struct HBarDrag;

struct HScrollGhost;

impl Render for HScrollGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size(px(1.))
    }
}

fn horizontal_delta(event: &ScrollEvent) -> f32 {
    match &event.delta {
        ScrollDelta::Pixels(delta) => {
            if delta.x.as_f32().abs() > 0.5 {
                delta.x.as_f32()
            } else if event.modifiers.shift {
                delta.y.as_f32()
            } else {
                0.
            }
        }
        ScrollDelta::Lines(delta) => {
            if delta.x.abs() > 0.01 {
                delta.x * 48.
            } else if event.modifiers.shift {
                delta.y * 48.
            } else {
                0.
            }
        }
    }
}

fn line_row(
    index: usize,
    text: &str,
    extension: &str,
    cursor: (usize, usize),
    gutter: GutterKind,
    h_scroll: f32,
    _view_px: f32,
) -> gpui::Stateful<gpui::Div> {
    let active = cursor.0 == index;
    let gutter_color = match gutter {
        GutterKind::Add => rgb(0x89d185),
        GutterKind::Modify => rgb(0xe2c08d),
        GutterKind::None => rgb(0x3c3c3c),
    };
    let mut line = div()
        .id(("code-line", index))
        .h(px(LINE_H))
        .min_h(px(LINE_H))
        .max_h(px(LINE_H))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_start()
        .flex_shrink_0()
        .overflow_hidden()
        .font_family(theme::MONO_FONT)
        .text_size(px(13.))
        .whitespace_nowrap()
        .bg(if active {
            rgb(0x2a2d2e)
        } else {
            theme::editor_bg()
        })
        .child(
            div()
                .w(px(3.))
                .h(px(LINE_H))
                .flex_shrink_0()
                .bg(gutter_color),
        )
        .child(
            div()
                .w(px(GUTTER_W))
                .pr(px(12.))
                .flex_shrink_0()
                .text_right()
                .font_family(theme::MONO_FONT)
                .whitespace_nowrap()
                .text_color(if active {
                    theme::text()
                } else {
                    theme::muted()
                })
                .child(format!("{}", index + 1)),
        );
    let body = shifted_code(text, extension, h_scroll, active.then_some(cursor.1));
    line.child(
        div()
            .flex_1()
            .min_w_0()
            .h(px(LINE_H))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_color(theme::text())
            .child(body),
    )
}

/// Columns visible at `scroll_px`. The slice stays inside the pane, so a long
/// line cannot grow a scrollbar over the text or cover the gutter.
/// True when the painted pixel changed. Sub-pixel drag events must not rebuild the pane.
fn pixel_moved(before: f32, after: f32) -> bool {
    (before as i32) != (after as i32)
}

/// Shift a stable highlighted line. Slicing the text made every scroll column a new
/// syntect key, so a drag re-tokenized every visible row.
fn shifted_code(text: &str, extension: &str, h_scroll: f32, caret: Option<usize>) -> gpui::Div {
    let long = text.len() > 512;
    let (shown, shift, caret_col) = if long {
        let (start, slice) = column_window(text, h_scroll, 512. * CHAR_W);
        let col = caret.map(|col| col.saturating_sub(start));
        (slice, 0., col)
    } else if text.as_bytes().contains(&b'\t') {
        (display_line(text), -h_scroll, caret)
    } else {
        (text.to_string(), -h_scroll, caret)
    };
    let inner = if let Some(col) = caret_col {
        caret_line(&shown, extension, col)
    } else {
        colored_line(&shown, extension)
    };
    div().ml(px(shift)).flex_shrink_0().child(inner)
}

fn column_window(text: &str, scroll_px: f32, view_px: f32) -> (usize, String) {
    let start = (scroll_px / CHAR_W).floor().max(0.) as usize;
    let cols = ((view_px / CHAR_W).ceil() as usize).clamp(8, 240);
    let shown: String = text.chars().skip(start).take(cols).collect();
    (start, shown)
}

fn caret_line(text: &str, extension: &str, col: usize) -> gpui::Div {
    let chars: Vec<char> = text.chars().collect();
    let col = col.min(chars.len());
    let before: String = chars[..col].iter().collect();
    let after: String = chars[col..].iter().collect();
    div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .whitespace_nowrap()
        .child(colored_line(&before, extension))
        .child(div().w(px(1.)).h(px(14.)).bg(rgb(0xffffff)))
        .child(colored_line(&after, extension))
}

fn colored_line(text: &str, extension: &str) -> gpui::Div {
    let spans = highlight_line(extension, text);
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .whitespace_nowrap();
    if spans.is_empty() {
        return row.text_color(theme::text()).child(text.to_string());
    }
    for span in spans {
        let slice = text.get(span.range.clone()).unwrap_or("");
        row = row.child(span_text(slice, span.color));
    }
    row
}

fn span_text(text: &str, color: u32) -> gpui::Div {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .font_family(theme::MONO_FONT)
        .text_color(rgb(color))
        .child(text.to_string())
}

#[derive(Clone, Copy)]
enum GutterKind {
    None,
    Add,
    Modify,
}

fn gutter_kind(diff: Option<&FileDiff>, line: usize) -> GutterKind {
    let Some(diff) = diff else {
        return GutterKind::None;
    };
    let line = line as u32;
    for hunk in &diff.hunks {
        let mut saw_delete = false;
        for entry in &hunk.lines {
            if entry.kind == crate::core::DiffLineKind::Delete {
                saw_delete = true;
            }
            if entry.new_line == Some(line) && entry.kind == crate::core::DiffLineKind::Add {
                return if saw_delete {
                    GutterKind::Modify
                } else {
                    GutterKind::Add
                };
            }
        }
    }
    GutterKind::None
}

fn blame_for_line(lines: &[BlameLine], line: u32) -> Option<&BlameLine> {
    lines.iter().find(|entry| entry.line == line)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_gate_ignores_a_subpixel_move() {
        assert!(!pixel_moved(12.2, 12.8));
        assert!(pixel_moved(12.2, 13.0));
    }

    #[test]
    fn column_window_starts_at_zero_and_reaches_the_tail() {
        let line = format!(
            "{}GuidedExperience.AddTranslation(); AssistedSetupDescriptionTxt);",
            " ".repeat(8)
        );
        let (start, head) = column_window(&line, 0., 200.);
        assert_eq!(start, 0);
        assert!(head.starts_with("        GuidedExperience"));
        assert!(head.len() < line.len());
        let phrase_at = line.find("AssistedSetupDescriptionTxt").unwrap();
        let tail_px = phrase_at as f32 * CHAR_W;
        let (scrolled, tail) = column_window(&line, tail_px, 200.);
        assert!(scrolled > 0);
        assert!(
            tail.starts_with("AssistedSetupDescriptionTxt"),
            "tail was {tail}"
        );
        assert!(!tail.contains("GuidedExperience"));
    }

    #[test]
    fn track_click_seeks_by_fraction_and_thumb_drag_is_a_small_delta() {
        let max = 1000.;
        let bar_x = 40.;
        let bar_w = 400.;
        let click = h_scroll_from_pointer(bar_x + bar_w * 0.25, bar_x, bar_w, max);
        assert!(
            (click - max * 0.25).abs() < 0.5,
            "25% click was {click}, expected {}",
            max * 0.25
        );
        let grabbed = h_scroll_from_pointer(bar_x + 80., bar_x, bar_w, max);
        let dragged = h_scroll_from_pointer(bar_x + 90., bar_x, bar_w, max);
        let delta = (dragged - grabbed).abs();
        assert!(delta > 1., "10px drag did not move");
        assert!(delta < max * 0.1, "10px drag jumped by {delta}");
        assert!(dragged < max - 1., "drag jumped to the end ({dragged})");
        assert_eq!(h_scroll_from_pointer(bar_x - 20., bar_x, bar_w, max), 0.);
        assert!((h_scroll_from_pointer(bar_x + bar_w + 30., bar_x, bar_w, max) - max).abs() < 0.5);
    }
}

#[allow(dead_code)]
fn _span_used(span: ColorSpan) -> Range<usize> {
    span.range
}
