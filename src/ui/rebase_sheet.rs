//! Interactive rebase todo list. Each row's action is a picker, not a cycle button.

use std::rc::Rc;

use gpui::{App, IntoElement, MouseButton, ScrollHandle, Window, div, prelude::*, px, rgb};

use crate::ui::line_input::{LineInput, line_field};
use crate::ui::theme;

pub type IndexClick = Rc<dyn Fn(usize, &mut Window, &mut App)>;
pub type Choose = Rc<dyn Fn(usize, &'static str, &mut Window, &mut App)>;
pub type Click = Rc<dyn Fn(&mut Window, &mut App)>;
pub type Key = Rc<dyn Fn(&gpui::KeyDownEvent, &mut Window, &mut App)>;

/// Git rebase verbs, in picker order. Drop is the only destructive one.
pub const VERBS: &[(&str, bool)] = &[
    ("pick", false),
    ("reword", false),
    ("squash", false),
    ("fixup", false),
    ("drop", true),
];

pub struct RebaseRowView {
    pub verb: &'static str,
    pub short: String,
    pub subject: String,
    pub danger: bool,
}

/// Centered todo list. The message field is shown only while a row is being reworded.
pub fn sheet(
    onto: &str,
    rows: &[RebaseRowView],
    message: Option<&LineInput>,
    picking: Option<usize>,
    scroll: &ScrollHandle,
    on_toggle: IndexClick,
    on_choose: Choose,
    on_start: Click,
    on_cancel: Click,
    on_key: Key,
) -> gpui::Div {
    let cancel = on_cancel.clone();
    let mut list = div()
        .id("rebase-rows")
        .max_h(px(360.))
        .overflow_y_scroll()
        .track_scroll(scroll);
    for (index, row) in rows.iter().enumerate() {
        let toggle = on_toggle.clone();
        let open = picking == Some(index);
        list = list.child(
            div()
                .id(("rebase-row", index))
                .h(px(26.))
                .px(px(8.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .bg(if open { rgb(0x2a2d2e) } else { rgb(0x00000000) })
                .hover(|style| style.bg(theme::hover()))
                .child(verb_picker(index, row.verb, row.danger, open, toggle))
                .child(
                    div()
                        .w(px(64.))
                        .text_size(px(12.))
                        .text_color(theme::hash())
                        .child(row.short.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(13.))
                        .child(row.subject.clone()),
                ),
        );
    }
    let mut card = div()
        .w(px(560.))
        .flex()
        .flex_col()
        .relative()
        .rounded(px(4.))
        .border_1()
        .border_color(theme::border())
        .bg(rgb(0x252526))
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_event, _, cx| cx.stop_propagation())
        .on_key_down(move |event, window, cx| on_key(event, window, cx))
        .child(
            div()
                .h(px(32.))
                .px(px(12.))
                .flex()
                .items_center()
                .text_size(px(13.))
                .text_color(rgb(0xffffff))
                .child(format!("Rebase onto {onto}")),
        )
        .child(list);
    if let Some(input) = message {
        card = card.child(
            div()
                .px(px(12.))
                .py(px(6.))
                .child(line_field("rebase-reword", input, "Reword message", 0.)),
        );
    }
    card = card.child(
        div()
            .h(px(36.))
            .px(px(8.))
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(6.))
            .child(button("rebase-cancel", "Cancel", false, on_cancel))
            .child(button("rebase-start", "Start", true, on_start)),
    );
    if let Some(index) = picking {
        if index < rows.len() {
            let scrolled = -scroll.offset().y.as_f32();
            card = card.child(verb_menu(
                index,
                rows.len(),
                scrolled,
                rows[index].verb,
                on_choose,
            ));
        }
    }
    div()
        .absolute()
        .size_full()
        .top_0()
        .left_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(0x80000000))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| cancel(window, cx))
        .child(card)
}

fn verb_picker(
    index: usize,
    verb: &str,
    danger: bool,
    open: bool,
    on_toggle: IndexClick,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(("rebase-verb", index))
        .w(px(84.))
        .h(px(20.))
        .px(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .rounded(px(3.))
        .border_1()
        .border_color(if open { rgb(0x0e639c) } else { theme::border() })
        .bg(theme::input_bg())
        .text_size(px(12.))
        .text_color(if danger { rgb(0xf14c4c) } else { theme::text() })
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
            cx.stop_propagation();
            on_toggle(index, window, cx);
        })
        .child(verb.to_string())
        .child(div().text_size(px(9.)).text_color(theme::muted()).child("\u{25be}"))
}

fn verb_menu(
    index: usize,
    row_count: usize,
    scrolled: f32,
    current: &str,
    on_choose: Choose,
) -> gpui::Stateful<gpui::Div> {
    let top = menu_top(index, row_count, scrolled);
    let mut menu = div()
        .id(("rebase-picker", index))
        .absolute()
        .top(px(top))
        .left(px(8.))
        .w(px(132.))
        .py(px(4.))
        .flex()
        .flex_col()
        .rounded(px(4.))
        .border_1()
        .border_color(theme::border())
        .bg(rgb(0x252526))
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_event, _, cx| cx.stop_propagation());
    for (label, danger) in VERBS {
        let choose = on_choose.clone();
        let selected = *label == current;
        menu = menu.child(
            div()
                .id(format!("rebase-choice-{index}-{label}"))
                .h(px(22.))
                .px(px(8.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .bg(if selected { rgb(0x094771) } else { rgb(0x00000000) })
                .hover(|style| style.bg(if selected { rgb(0x094771) } else { theme::hover() }))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
                    cx.stop_propagation();
                    choose(index, label, window, cx);
                })
                .child(
                    div()
                        .w(px(10.))
                        .text_size(px(11.))
                        .text_color(rgb(0xffffff))
                        .child(if selected { "\u{2713}" } else { "" }),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(if *danger && !selected {
                            rgb(0xf14c4c)
                        } else {
                            theme::text()
                        })
                        .child(*label),
                ),
        );
    }
    menu
}

/// Place the menu under the row, or above it when the list would clip it.
fn menu_top(index: usize, row_count: usize, scrolled: f32) -> f32 {
    const HEADER: f32 = 32.;
    const ROW: f32 = 26.;
    const MENU: f32 = 5. * 22. + 8.;
    let list_h = (row_count as f32 * ROW).min(360.);
    let list_bottom = HEADER + list_h;
    let row_top = HEADER + index as f32 * ROW - scrolled;
    let below = row_top + ROW;
    let top = if below + MENU > list_bottom && row_top - MENU >= HEADER {
        row_top - MENU
    } else {
        below
    };
    top.clamp(HEADER, (list_bottom - MENU).max(HEADER))
}

fn button(id: &'static str, label: &'static str, primary: bool, on_click: Click) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(22.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(3.))
        .bg(if primary { rgb(0x0e639c) } else { theme::input_bg() })
        .text_size(px(12.))
        .text_color(if primary { rgb(0xffffff) } else { theme::text() })
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| on_click(window, cx))
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_lists_every_rebase_verb_and_marks_only_drop_dangerous() {
        let names: Vec<&str> = VERBS.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["pick", "reword", "squash", "fixup", "drop"]);
        assert_eq!(VERBS.iter().filter(|(_, danger)| *danger).count(), 1);
        assert!(VERBS[4].1);
    }

    #[test]
    fn picker_opens_under_the_row_and_flips_before_the_list_clips_it() {
        let under = menu_top(0, 12, 0.);
        assert_eq!(under, 58.);
        let flipped = menu_top(11, 12, 0.);
        assert!(flipped < 32. + 11. * 26., "last row should open upward, got {flipped}");
        assert!(flipped >= 32.);
    }
}