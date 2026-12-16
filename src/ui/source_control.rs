//! Source Control on the graph pane. Uncommitted files and the commit actions.

use std::rc::Rc;

use gpui::{AnyElement, App, IntoElement, MouseButton, Window, div, prelude::*, px, rgb};

use crate::ui::line_input::{LineInput, line_field};
use crate::ui::theme;

pub type Click = Rc<dyn Fn(&mut Window, &mut App)>;
pub type OpenFile = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type Key = Rc<dyn Fn(&gpui::KeyDownEvent, &mut Window, &mut App)>;

/// One uncommitted path.
pub struct ChangeRow {
    pub path: String,
    pub name: String,
    pub dir: String,
    pub lang: String,
    pub mark: &'static str,
    pub color: u32,
    /// No worktree change left. The row action unstages instead of staging.
    pub staged_only: bool,
}

/// Message, Commit, the three buttons, and the file list.
#[allow(clippy::too_many_arguments)]
pub fn panel(
    open: bool,
    branch: String,
    input: &LineInput,
    changes: Vec<ChangeRow>,
    loading: bool,
    more: bool,
    on_toggle: Click,
    on_stage_all: Click,
    on_refresh: Click,
    on_more: Click,
    on_commit: Click,
    on_menu: Click,
    on_unstage: Click,
    on_discard: Click,
    on_stash: Click,
    on_open: OpenFile,
    on_stage: OpenFile,
    on_unstage_path: OpenFile,
    on_key: Key,
) -> AnyElement {
    let placeholder = format!("Message (Ctrl+Enter to commit on \"{branch}\")");
    let count = changes.len();
    let mut body = div()
        .id("source-control")
        .h(px(if open { 280. } else { 28. }))
        .w_full()
        .flex_shrink_0()
        .relative()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme::sidebar_bg())
        .border_b_1()
        .border_color(theme::border())
        .child(title_row(open, on_toggle, on_stage_all.clone(), on_refresh, on_more));
    if !open {
        return body.into_any_element();
    }
    body = body
        .child(message_row(input, &placeholder, on_key))
        .child(commit_row(on_commit, on_menu))
        .child(section_row(count, loading, on_stage_all));
    if more {
        body = body.child(more_menu(on_unstage, on_discard, on_stash));
    }
    if loading && changes.is_empty() {
        body = body.child(note("Reading changes..."));
    } else if changes.is_empty() {
        body = body.child(note("No uncommitted changes"));
    } else {
        let mut list = div()
            .id("source-changes")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col();
        for (index, row) in changes.iter().enumerate() {
            list = list.child(file_row(
                index,
                row,
                on_open.clone(),
                on_stage.clone(),
                on_unstage_path.clone(),
            ));
        }
        body = body.child(list);
    }
    body.into_any_element()
}

fn title_row(
    open: bool,
    on_toggle: Click,
    on_stage_all: Click,
    on_refresh: Click,
    on_more: Click,
) -> gpui::Div {
    div()
        .h(px(28.))
        .px(px(8.))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.))
        .child(
            div()
                .id("sc-toggle")
                .h(px(22.))
                .px(px(4.))
                .flex()
                .flex_1()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .rounded(px(3.))
                .hover(|style| style.bg(theme::hover()))
                .on_mouse_down(MouseButton::Left, move |_event, window, cx| on_toggle(window, cx))
                .child(if open { "v" } else { ">" })
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::label())
                        .child("SOURCE CONTROL"),
                ),
        )
        .child(icon_button("sc-stage", "+", on_stage_all))
        .child(icon_button("sc-refresh", "R", on_refresh))
        .child(icon_button("sc-more", "...", on_more))
}

fn message_row(input: &LineInput, placeholder: &str, on_key: Key) -> gpui::Div {
    div().px(px(8.)).pb(px(6.)).flex_shrink_0().child(
        line_field("source-commit-message", input, placeholder, 0.)
            .on_key_down(move |event, window, cx| on_key(event, window, cx)),
    )
}

fn commit_row(on_commit: Click, on_menu: Click) -> gpui::Div {
    div()
        .px(px(8.))
        .pb(px(8.))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .gap(px(1.))
        .child(
            div()
                .id("sc-commit")
                .h(px(28.))
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .rounded_l(px(3.))
                .bg(rgb(0x0e639c))
                .text_size(px(13.))
                .text_color(rgb(0xffffff))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(0x1177bb)))
                .on_mouse_down(MouseButton::Left, move |_event, window, cx| on_commit(window, cx))
                .child("Commit"),
        )
        .child(
            div()
                .id("sc-commit-more")
                .h(px(28.))
                .w(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_r(px(3.))
                .bg(rgb(0x0e639c))
                .text_size(px(12.))
                .text_color(rgb(0xffffff))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(0x1177bb)))
                .on_mouse_down(MouseButton::Left, move |_event, window, cx| on_menu(window, cx))
                .child("v"),
        )
}

fn more_menu(on_unstage: Click, on_discard: Click, on_stash: Click) -> gpui::Div {
    div()
        .absolute()
        .top(px(96.))
        .right(px(8.))
        .w(px(190.))
        .py(px(4.))
        .flex()
        .flex_col()
        .bg(rgb(0x252526))
        .border_1()
        .border_color(theme::border())
        .rounded(px(4.))
        .shadow_lg()
        .child(menu_item("sc-unstage", "Unstage all", false, on_unstage))
        .child(menu_item("sc-discard", "Discard all changes...", true, on_discard))
        .child(menu_item("sc-stash", "Stash", false, on_stash))
}

fn section_row(count: usize, loading: bool, on_stage_all: Click) -> gpui::Div {
    let badge = if loading { "...".to_string() } else { count.to_string() };
    div()
        .h(px(24.))
        .px(px(8.))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .text_size(px(12.))
        .text_color(theme::text())
        .child("Changes")
        .child(
            div()
                .px(px(6.))
                .h(px(16.))
                .flex()
                .items_center()
                .rounded(px(8.))
                .bg(rgb(0x3c3c3c))
                .text_size(px(11.))
                .child(badge),
        )
        .child(div().flex_1())
        .child(icon_button("sc-stage-changes", "+", on_stage_all))
}

fn file_row(
    index: usize,
    row: &ChangeRow,
    on_open: OpenFile,
    on_stage: OpenFile,
    on_unstage_path: OpenFile,
) -> gpui::Stateful<gpui::Div> {
    let path = row.path.clone();
    let action_path = row.path.clone();
    let staged_only = row.staged_only;
    div()
        .id(("sc-file", index))
        .h(px(22.))
        .px(px(8.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| on_open(&path, window, cx))
        .child(
            div()
                .px(px(4.))
                .h(px(16.))
                .flex()
                .items_center()
                .rounded(px(2.))
                .bg(rgb(0x0e639c))
                .text_size(px(10.))
                .text_color(rgb(0xffffff))
                .child(row.lang.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(13.))
                .text_color(theme::text())
                .child(row.name.clone()),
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
                .child(row.dir.clone()),
        )
        .child(stage_button(
            index,
            action_path,
            staged_only,
            on_stage,
            on_unstage_path,
        ))
        .child(
            div()
                .w(px(16.))
                .flex_shrink_0()
                .text_size(px(12.))
                .text_color(rgb(row.color))
                .child(row.mark),
        )
}

fn stage_button(
    index: usize,
    path: String,
    staged_only: bool,
    on_stage: OpenFile,
    on_unstage_path: OpenFile,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(("sc-stage-file", index))
        .w(px(18.))
        .h(px(18.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .text_size(px(14.))
        .text_color(theme::text())
        .cursor_pointer()
        .hover(|style| style.bg(theme::selection()))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
            cx.stop_propagation();
            if staged_only {
                on_unstage_path(&path, window, cx);
            } else {
                on_stage(&path, window, cx);
            }
        })
        .child(if staged_only { "-" } else { "+" })
}

fn icon_button(id: &'static str, mark: &'static str, on_click: Click) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(22.))
        .px(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .text_size(px(12.))
        .text_color(theme::text())
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| on_click(window, cx))
        .child(mark)
}

fn menu_item(
    id: &'static str,
    label: &'static str,
    danger: bool,
    on_click: Click,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(26.))
        .px(px(10.))
        .flex()
        .items_center()
        .text_size(px(12.))
        .text_color(if danger { rgb(0xf14c4c) } else { theme::text() })
        .cursor_pointer()
        .hover(|style| style.bg(theme::selection()))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| on_click(window, cx))
        .child(label)
}

fn note(text: &'static str) -> gpui::Div {
    div()
        .px(px(12.))
        .py(px(8.))
        .text_size(px(12.))
        .text_color(theme::muted())
        .child(text)
}
