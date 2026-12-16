//! Quick open. A short list of name matches, not the whole tree.

use std::rc::Rc;

use gpui::{App, IntoElement, MouseButton, Window, div, prelude::*, px, rgb};

use crate::core::FileHit;
use crate::ui::line_input::{LineInput, line_field};
use crate::ui::theme;

pub type Pick = Rc<dyn Fn(usize, &mut Window, &mut App)>;
pub type MoveSel = Rc<dyn Fn(isize, &mut Window, &mut App)>;
pub type Dismiss = Rc<dyn Fn(&mut Window, &mut App)>;
pub type Key = Rc<dyn Fn(&gpui::KeyDownEvent, &mut Window, &mut App)>;

/// Top-center picker. `indexing` is true until the name index arrives.
pub fn picker(
    input: &LineInput,
    hits: &[FileHit],
    selected: usize,
    indexing: bool,
    on_pick: Pick,
    on_dismiss: Dismiss,
    on_key: Key,
) -> gpui::Div {
    let dismiss = on_dismiss.clone();
    let mut rows = div().flex().flex_col();
    if indexing && hits.is_empty() {
        rows = rows.child(hint("Indexing file names…"));
    } else if hits.is_empty() {
        rows = rows.child(hint("Type a file name"));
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
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| dismiss(window, cx))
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
                        .child(div().flex_1().min_w_0().child(line_field("find-file", input, "Search files by name", 0.)))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.))
                                .text_color(theme::muted())
                                .child("Ctrl+P"),
                        ),
                )
                .child(
                    div()
                        .id("find-results")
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

fn row(index: usize, hit: &FileHit, active: bool, on_pick: Pick) -> gpui::Stateful<gpui::Div> {
    let badge = badge(&hit.name);
    div()
        .id(("find-hit", index))
        .h(px(22.))
        .px(px(8.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .bg(if active { theme::selection() } else { rgb(0x252526) })
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| on_pick(index, window, cx))
        .child(
            div()
                .w(px(22.))
                .flex_shrink_0()
                .text_size(px(10.))
                .text_color(theme::label())
                .child(badge),
        )
        .child(
            div()
                .flex_shrink_0()
                .max_w(px(280.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(13.))
                .text_color(if active { rgb(0xffffff) } else { theme::text() })
                .child(hit.name.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(12.))
                .text_color(theme::muted())
                .child(hit.dir.clone()),
        )
        .children(hit.recent.then(|| {
            div()
                .flex_shrink_0()
                .text_size(px(11.))
                .text_color(theme::muted())
                .child("recently opened")
        }))
}

fn badge(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("");
    if ext.is_empty() || ext == name {
        return String::new();
    }
    ext.chars().take(3).collect::<String>().to_uppercase()
}