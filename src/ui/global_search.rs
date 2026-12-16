//! Search text across files. A short list of content hits, not the whole tree.

use std::rc::Rc;

use gpui::{App, IntoElement, MouseButton, Window, div, prelude::*, px, rgb};

use crate::core::ContentHit;
use crate::ui::line_input::{LineInput, line_field};
use crate::ui::theme;

pub type Pick = Rc<dyn Fn(usize, &mut Window, &mut App)>;
pub type Dismiss = Rc<dyn Fn(&mut Window, &mut App)>;
pub type Key = Rc<dyn Fn(&gpui::KeyDownEvent, &mut Window, &mut App)>;

/// Top-center content search. `searching` is true while a query is in flight.
pub fn panel(
    input: &LineInput,
    hits: &[ContentHit],
    selected: usize,
    searching: bool,
    on_pick: Pick,
    on_dismiss: Dismiss,
    on_key: Key,
) -> gpui::Div {
    let dismiss = on_dismiss.clone();
    let query_short = input.value.trim().chars().count() < 2;
    let mut rows = div().flex().flex_col();
    if searching && hits.is_empty() {
        rows = rows.child(hint("Searching…"));
    } else if hits.is_empty() && query_short {
        rows = rows.child(hint("Type at least 2 characters"));
    } else if hits.is_empty() {
        rows = rows.child(hint("No matches"));
    } else {
        for (index, hit) in hits.iter().enumerate() {
            rows = rows.child(row(index, hit, index == selected, on_pick.clone()));
        }
    }
    div()
        .absolute()
        .size_full()
        .top_0()
        .left_0()
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
            dismiss(window, cx)
        })
        .child(
            div()
                .absolute()
                .top(px(48.))
                .left(px(80.))
                .w(px(640.))
                .max_h(px(420.))
                .flex()
                .flex_col()
                .rounded(px(4.))
                .border_1()
                .border_color(theme::focus_border())
                .bg(rgb(0x252526))
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_event, _, cx| cx.stop_propagation())
                .on_key_down(move |event, window, cx| on_key(event, window, cx))
                .child(
                    div()
                        .px(px(8.))
                        .py(px(6.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .border_b_1()
                        .border_color(theme::border())
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_size(px(12.))
                                .text_color(theme::text())
                                .child("Search in files"),
                        )
                        .child(div().flex_1().min_w_0().child(line_field(
                            "global-search",
                            input,
                            "Search text in files",
                            0.,
                        )))
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_size(px(11.))
                                .text_color(theme::muted())
                                .child("Ctrl+Shift+F"),
                        ),
                )
                .child(
                    div()
                        .id("global-search-results")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(rows),
                ),
        )
}

fn hint(text: &'static str) -> gpui::Div {
    div()
        .px(px(12.))
        .py(px(8.))
        .text_size(px(12.))
        .text_color(theme::muted())
        .child(text)
}

fn row(index: usize, hit: &ContentHit, active: bool, on_pick: Pick) -> gpui::Stateful<gpui::Div> {
    let ink = if active { rgb(0xffffff) } else { theme::text() };
    div()
        .id(("content-hit", index))
        .h(px(22.))
        .px(px(8.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .bg(if active {
            theme::selection()
        } else {
            rgb(0x252526)
        })
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
            on_pick(index, window, cx)
        })
        .child(
            div()
                .flex_shrink_0()
                .max_w(px(280.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(12.))
                .text_color(theme::muted())
                .child(hit.path.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_size(px(12.))
                .text_color(ink)
                .child(format!("line {}", hit.line)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(13.))
                .text_color(ink)
                .child(hit.preview.clone()),
        )
}
