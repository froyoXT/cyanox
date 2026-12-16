//! Virtualized commit graph. The shell pushes [`DisplayRow`]s and listens for [`GraphEvent`].

use std::ops::Range;

use gpui::prelude::*;
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent,
    ScrollStrategy, SharedString, UniformListScrollHandle, Window, canvas, div, px, uniform_list,
};

use crate::core::Oid;
use crate::ui::graph_paint::{column_width, paint_row_rails};
use crate::ui::line_input::{LineInput, line_field};
use crate::ui::model::{DisplayRow, PillKind, RefPill};
use crate::ui::theme;

/// What the graph tells the shell.
#[derive(Clone, Debug)]
pub enum GraphEvent {
    /// The highlighted row changed, or a row was clicked.
    Select(usize),
    /// Enter or double-click on a row.
    Activate(usize),
    /// Right-click. Coordinates are window pixels.
    OpenMenu { index: usize, x: f32, y: f32 },
    /// The search field changed.
    Query(String),
    /// The author field changed.
    Author(String),
}

/// VS Code-style commit list with a GitLens lane column.
pub struct CommitGraph {
    /// Rows currently shown, newest first. Replace via [`Self::set_rows`]; labels are interned there.
    pub rows: Vec<DisplayRow>,
    /// Lane columns reserved by the layout.
    pub lane_count: usize,
    /// Highlighted row, if any.
    pub selected: Option<usize>,
    /// Message / author / hash filter. The shell applies it.
    pub query: LineInput,
    /// Author filter. The shell applies it.
    pub author: LineInput,
    /// True while a walk is in flight.
    pub loading: bool,
    /// Status text used when the list is empty and loading.
    pub message: String,
    /// Virtual list scroll handle.
    pub scroll: UniformListScrollHandle,
    /// Focus handle for keyboard navigation of the list.
    pub focus: FocusHandle,
    /// Interned labels for the current rows. A frame clones these, it does not allocate new `String`s.
    text: Vec<RowText>,
    /// Toolbar count. Rebuilt in [`Self::set_rows`], not on each frame.
    count_label: SharedString,
}

impl CommitGraph {
    /// Empty graph. Call [`Self::set_rows`] after the walk.
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            rows: Vec::new(),
            lane_count: 0,
            selected: None,
            query: LineInput::new(cx),
            author: LineInput::new(cx),
            loading: false,
            message: String::new(),
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle().tab_stop(true),
            text: Vec::new(),
            count_label: SharedString::new_static("0"),
        }
    }

    /// Replace the visible rows. Keeps the previous selection when that oid is still present.
    /// Otherwise selects the first row, or clears the selection when `rows` is empty.
    pub fn set_rows(&mut self, rows: Vec<DisplayRow>, lane_count: usize) {
        let previous = self
            .selected
            .and_then(|index| self.rows.get(index).map(|row| row.oid));
        self.text = rows.iter().map(RowText::from_row).collect();
        self.count_label = SharedString::from(rows.len().to_string());
        self.rows = rows;
        self.lane_count = lane_count;
        self.selected = match previous {
            Some(oid) => self
                .rows
                .iter()
                .position(|row| row.oid == oid)
                .or_else(|| self.rows.first().map(|_| 0)),
            None => self.rows.first().map(|_| 0),
        };
        if let Some(index) = self.selected {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    /// Toggle the loading state. `message` is shown when the list is empty.
    pub fn set_loading(&mut self, loading: bool, message: impl Into<String>) {
        self.loading = loading;
        self.message = message.into();
    }

    /// Highlighted index, if the list is non-empty and a row is selected.
    pub fn selected_index(&self) -> Option<usize> {
        self.selected.filter(|index| *index < self.rows.len())
    }

    /// Object id of the highlighted row.
    pub fn selected_oid(&self) -> Option<Oid> {
        self.selected_index()
            .and_then(|index| self.rows.get(index).map(|row| row.oid))
    }

    fn on_query_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.query.focus.is_focused(window) {
            return;
        }
        let before = self.query.value.clone();
        let before_cursor = self.query.cursor;
        if self.query.handle_key(event, cx) {
            if self.query.value != before {
                cx.emit(GraphEvent::Query(self.query.value.clone()));
            }
            // Boundary arrows and an empty paste consume the key without moving
            // the caret. Notifying anyway rebuilds every visible row.
            if field_needs_paint(&self.query, &before, before_cursor, event, cx) {
                cx.notify();
            }
        }
    }

    fn on_author_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.author.focus.is_focused(window) {
            return;
        }
        let before = self.author.value.clone();
        let before_cursor = self.author.cursor;
        if self.author.handle_key(event, cx) {
            if self.author.value != before {
                cx.emit(GraphEvent::Author(self.author.value.clone()));
            }
            if field_needs_paint(&self.author, &before, before_cursor, event, cx) {
                cx.notify();
            }
        }
    }

    fn on_graph_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            return;
        }
        let mods = &event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "up" => self.move_selection(-1, cx),
            "down" => self.move_selection(1, cx),
            "k" if !mods.shift => self.move_selection(-1, cx),
            "j" if !mods.shift => self.move_selection(1, cx),
            "home" if !mods.shift => self.jump(0, cx),
            "end" if !mods.shift => self.jump(self.rows.len().saturating_sub(1), cx),
            "enter" => {
                if let Some(index) = self.selected_index() {
                    cx.emit(GraphEvent::Activate(index));
                }
            }
            _ => {}
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        let next = match self.selected_index() {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) => index.saturating_add(delta as usize).min(last),
            None if delta < 0 => last,
            None => 0,
        };
        self.select(next, true, cx);
    }

    fn jump(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        self.select(index.min(self.rows.len() - 1), true, cx);
    }

    fn select(&mut self, index: usize, emit_always: bool, cx: &mut Context<Self>) {
        if index >= self.rows.len() {
            return;
        }
        let changed = self.selected != Some(index);
        self.selected = Some(index);
        // scroll_to_item only queues a request. The pixel offset moves in
        // prepaint, so measure that request against the current offset and
        // skip the rebuild unless the highlight or the viewport will move.
        let scroll_px = nearest_scroll_delta_px(&self.scroll, index, self.rows.len());
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        if changed || emit_always {
            cx.emit(GraphEvent::Select(index));
        }
        if changed || scroll_px >= 1.0 {
            cx.notify();
        }
    }

    fn render_rows(
        &self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Stateful<gpui::Div>> {
        let entity = cx.entity().clone();
        let mut items = Vec::with_capacity(range.len());
        for index in range {
            let Some(row) = self.rows.get(index) else {
                items.push(placeholder_row(index));
                continue;
            };
            items.push(render_row(
                index,
                row,
                self.text.get(index),
                self.selected == Some(index),
                self.lane_count,
                entity.clone(),
            ));
        }
        items
    }
}

impl EventEmitter<GraphEvent> for CommitGraph {}

impl Focusable for CommitGraph {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CommitGraph {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let loading = self.loading;
        let empty = self.rows.is_empty();

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::editor_bg())
            .font_family(theme::UI_FONT)
            .text_size(px(13.))
            .text_color(theme::text())
            .child(self.toolbar(cx))
            .child(self.body(loading, empty, cx))
    }
}

impl CommitGraph {
    fn toolbar(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .h(px(34.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .bg(theme::sidebar_bg())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::label())
                    .child("GRAPH"),
            )
            .child(
                line_field(
                    "graph-search",
                    &self.query,
                    "Search commits (message, author, hash)",
                    0.,
                )
                .flex_1()
                .on_key_down(cx.listener(|this, event, window, cx| {
                    this.on_query_key(event, window, cx);
                })),
            )
            .child(
                line_field("graph-author", &self.author, "Author", 160.)
                    .on_key_down(cx.listener(|this, event, window, cx| {
                        this.on_author_key(event, window, cx);
                    })),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .min_w(px(36.))
                    .text_xs()
                    .text_right()
                    .text_color(theme::muted())
                    .child(self.count_label.clone()),
            )
    }

    fn body(&self, loading: bool, empty: bool, cx: &mut Context<Self>) -> gpui::Div {
        let mut body = div()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                }),
            )
            .on_key_down(cx.listener(|this, event, window, cx| {
                this.on_graph_key(event, window, cx);
            }));

        if loading && empty {
            // Only the empty loading state shows this, and only when the shell set a custom message.
            let text = if self.message.is_empty() {
                SharedString::new_static("Loading commits…")
            } else {
                SharedString::from(self.message.as_str())
            };
            body = body.child(centered(text));
        } else if empty {
            body = body.child(centered("No commits"));
        } else {
            body = body.child(
                uniform_list(
                    "commit-graph",
                    self.rows.len(),
                    cx.processor(|this, range: Range<usize>, _window, cx| this.render_rows(range, cx)),
                )
                .track_scroll(&self.scroll)
                .size_full(),
            );
        }
        body
    }
}

fn centered(message: impl IntoElement) -> gpui::Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme::muted())
        .child(message)
}

/// Text, caret, or select-all highlight will paint differently.
///
/// `LineInput` keeps its selection anchor private. Ctrl/Cmd-A is the one
/// consumed key that can highlight text without moving `cursor`.
fn field_needs_paint(
    input: &LineInput,
    before_value: &str,
    before_cursor: usize,
    event: &KeyDownEvent,
    cx: &App,
) -> bool {
    if input.value != before_value || input.cursor != before_cursor {
        return true;
    }
    let mods = &event.keystroke.modifiers;
    (mods.control || mods.platform || mods.function)
        && mods.secondary(cx)
        && !mods.alt
        && event.keystroke.key.as_str() == "a"
}

/// Pixels `UniformListScrollHandle::scroll_to_item` (`Nearest`) will move the
/// visible offset. The handle applies that scroll in prepaint, not here.
///
/// Returns at least `1.0` when the viewport has not been measured, so the
/// caller still notifies and the deferred scroll can run.
fn nearest_scroll_delta_px(scroll: &UniformListScrollHandle, index: usize, row_count: usize) -> f32 {
    if row_count == 0 {
        return 0.0;
    }
    let state = scroll.0.borrow();
    if state.y_flipped {
        return 1.0;
    }
    let viewport = state
        .last_item_size
        .map(|size| size.item.height.as_f32())
        .filter(|height| height.is_finite() && *height > 0.0)
        .or_else(|| {
            let height = state.base_handle.bounds().size.height.as_f32();
            (height.is_finite() && height > 0.0).then_some(height)
        });
    let Some(viewport) = viewport else {
        return 1.0;
    };
    let item_h = theme::ROW_H;
    let content_h = item_h * row_count as f32;
    let current = state.base_handle.offset().y.as_f32();
    if !current.is_finite() {
        return 1.0;
    }
    // uniform_list clamps an overscrolled offset before applying Nearest.
    let mut offset_y = current;
    let floor = viewport - content_h;
    if offset_y != 0.0 && offset_y < floor {
        offset_y = floor;
    }
    let scroll_top = -offset_y;
    let item_top = item_h * index as f32;
    let item_bottom = item_top + item_h;
    let max_scroll = (content_h - viewport).max(0.0);
    let next = if item_top < scroll_top {
        -item_top.clamp(0.0, max_scroll)
    } else if item_bottom > scroll_top + viewport {
        -(item_bottom - viewport).clamp(0.0, max_scroll)
    } else {
        offset_y
    };
    (next - current).abs()
}

fn placeholder_row(index: usize) -> gpui::Stateful<gpui::Div> {
    div()
        .id(("commit-row", index))
        .h(px(theme::ROW_H))
        .min_h(px(theme::ROW_H))
        .max_h(px(theme::ROW_H))
        .w_full()
}

fn render_row(
    index: usize,
    row: &DisplayRow,
    text: Option<&RowText>,
    selected: bool,
    lane_count: usize,
    entity: gpui::Entity<CommitGraph>,
) -> gpui::Stateful<gpui::Div> {
    // Width comes from the layout glyphs already on the row. Paint reads those same glyphs.
    let glyph_lanes = row.glyphs.len();
    let commit_lane = row.lane_index;
    let width = column_width(lane_count.max(glyph_lanes));
    let summary = row_label(text.map(|text| &text.summary), &row.summary);
    let author = row_label(text.map(|text| &text.author), &row.author);
    let relative_time = row_label(text.map(|text| &text.relative_time), &row.relative_time);
    let short_hash = row_label(text.map(|text| &text.short_hash), &row.short_hash);
    let summary_color = if selected {
        gpui::rgb(theme::SELECTED_TEXT)
    } else {
        theme::text()
    };

    let mut element = div()
        .id(("commit-row", index))
        .h(px(theme::ROW_H))
        .min_h(px(theme::ROW_H))
        .max_h(px(theme::ROW_H))
        .w_full()
        .flex()
        .flex_row()
        .flex_nowrap()
        .items_center()
        .gap(px(8.))
        .pr(px(8.))
        .overflow_hidden()
        .line_height(px(theme::ROW_H))
        .cursor_pointer();

    if selected {
        element = element.bg(theme::selection());
    } else {
        element = element.hover(|style| style.bg(theme::hover()));
    }

    let clicked = entity.clone();
    let painted = entity.clone();
    element
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
            let clicks = event.click_count;
            clicked.update(cx, |this, cx| {
                if index >= this.rows.len() {
                    return;
                }
                this.focus.focus(window, cx);
                this.select(index, true, cx);
                if clicks >= 2 {
                    cx.emit(GraphEvent::Activate(index));
                }
            });
        })
        .on_mouse_down(MouseButton::Right, {
            let clicked = entity.clone();
            move |event: &MouseDownEvent, window, cx| {
                let x = event.position.x.as_f32();
                let y = event.position.y.as_f32();
                clicked.update(cx, |this, cx| {
                    if index >= this.rows.len() {
                        return;
                    }
                    this.focus.focus(window, cx);
                    this.select(index, true, cx);
                    cx.emit(GraphEvent::OpenMenu { index, x, y });
                });
            }
        })
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, app| {
                    let graph = painted.read(app);
                    if let Some(row) = graph.rows.get(index) {
                        paint_row_rails(bounds, &row.glyphs, selected, commit_lane, window);
                    }
                },
            )
            .w(px(width))
            .h(px(theme::ROW_H))
            .flex_shrink_0(),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(140.))
                .flex_shrink(0.)
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(summary_color)
                .child(summary),
        )
        .child(pills(&row.pills, text.map(|text| text.pills.as_slice()).unwrap_or(&[])))
        .child(meta_cell(author, 120., false))
        .child(meta_cell(relative_time, 52., true))
        .child(meta_cell(short_hash, 64., true))
}

fn meta_cell(label: SharedString, width: f32, hash: bool) -> gpui::Div {
    let mut cell = div()
        .max_w(px(width))
        .min_w(px(0.))
        .flex_shrink(1.)
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_xs()
        .text_color(if hash { theme::hash() } else { theme::muted() });
    if hash {
        cell = cell.font_family(theme::MONO_FONT).text_right();
    }
    cell.child(label)
}

fn pills(pills: &[RefPill], labels: &[SharedString]) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .flex_nowrap()
        .items_center()
        .gap(px(4.))
        .min_w(px(0.))
        .flex_shrink(1.)
        .overflow_hidden()
        .children(pills.iter().enumerate().map(|(index, pill)| {
            let label = labels
                .get(index)
                .cloned()
                .unwrap_or_else(|| SharedString::from(pill.label.as_str()));
            pill_chip(pill.kind, label)
        }))
}

fn pill_chip(kind: PillKind, label: SharedString) -> gpui::Div {
    let (text, border) = pill_colors(kind);
    div()
        .h(px(16.))
        .px(px(6.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .rounded(px(3.))
        .border_1()
        .border_color(border)
        .bg(border.alpha(0.2))
        .text_size(px(11.))
        .line_height(px(14.))
        .text_color(text)
        .whitespace_nowrap()
        .child(label)
}

/// Labels already stored on a [`DisplayRow`], interned so the virtualizer can reuse them.
struct RowText {
    summary: SharedString,
    author: SharedString,
    relative_time: SharedString,
    short_hash: SharedString,
    pills: Vec<SharedString>,
}

impl RowText {
    fn from_row(row: &DisplayRow) -> Self {
        Self {
            summary: SharedString::from(row.summary.as_str()),
            author: SharedString::from(row.author.as_str()),
            relative_time: SharedString::from(row.relative_time.as_str()),
            short_hash: SharedString::from(row.short_hash.as_str()),
            pills: row
                .pills
                .iter()
                .map(|pill| SharedString::from(pill.label.as_str()))
                .collect(),
        }
    }
}

fn row_label(cached: Option<&SharedString>, fallback: &str) -> SharedString {
    match cached {
        Some(label) => label.clone(),
        None => SharedString::from(fallback),
    }
}

fn pill_colors(kind: PillKind) -> (gpui::Rgba, gpui::Rgba) {
    match kind {
        PillKind::Head => (gpui::rgb(0xe2c08d), gpui::rgb(0xc8a000)),
        PillKind::Branch => (gpui::rgb(0x9cdcfe), gpui::rgb(0x007acc)),
        PillKind::Remote => (gpui::rgb(0x73c991), gpui::rgb(0x3fb950)),
        PillKind::Tag => (gpui::rgb(0xcca700), gpui::rgb(0xcca700)),
        PillKind::Stash => (gpui::rgb(0xb180d7), gpui::rgb(0xb180d7)),
    }
}