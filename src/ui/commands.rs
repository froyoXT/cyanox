//! Toolbar buttons, right-click menus, and name prompts.
//!
//! The shell owns the commands. This module only draws them.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, App, ElementId, IntoElement, Window, div, ease_out_quint,
    prelude::*, px, rgb,
};

use crate::ui::line_input::{LineInput, line_field};
use crate::ui::theme;

/// One row in a context menu.
pub struct MenuRow {
    pub label: String,
    pub danger: bool,
}

/// Draw a compact toolbar button. Disabled buttons do not fire `on_click`.
pub fn toolbar_button(
    id: impl Into<ElementId>,
    label: impl Into<String>,
    enabled: bool,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let label = label.into();
    let color = if enabled { theme::text() } else { theme::muted() };
    let mut button = div()
        .id(id)
        .h(px(22.))
        .px(px(8.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .rounded(px(3.))
        .text_size(px(12.))
        .text_color(color)
        .bg(theme::input_bg())
        .cursor_pointer();
    if enabled {
        button = button
            .hover(|style| style.bg(theme::hover()))
            .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
                on_click(window, cx);
            });
    }
    button.child(label)
}

/// Full-window dismiss layer with a menu panel at window coordinates.
pub fn menu_layer(
    x: f32,
    y: f32,
    title: String,
    rows: Vec<MenuRow>,
    on_pick: Rc<dyn Fn(usize, &mut Window, &mut App)>,
    on_dismiss: Rc<dyn Fn(&mut Window, &mut App)>,
) -> gpui::Div {
    let dismiss = on_dismiss.clone();
    div()
        .absolute()
        .size_full()
        .top_0()
        .left_0()
        .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
            dismiss(window, cx);
        })
        // Panel only. The dismiss layer stays put so an outside click still lands.
        // Opacity is paint-only; `top` moves the hitbox with the panel.
        .child(menu_panel(x, y, title, rows, on_pick).with_animation(
            "menu-panel",
            Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
            move |panel, delta| panel.opacity(delta).top(px(y - 4. * (1. - delta))),
        ))
}

fn menu_panel(
    x: f32,
    y: f32,
    title: String,
    rows: Vec<MenuRow>,
    on_pick: Rc<dyn Fn(usize, &mut Window, &mut App)>,
) -> gpui::Div {
    // One column, fixed width. A hash title is only a muted caption, never a bar.
    let mut panel = div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(240.))
        .py(px(4.))
        .flex()
        .flex_col()
        .overflow_hidden()
        .font_family(theme::UI_FONT)
        .bg(theme::sidebar_bg())
        .border_1()
        .border_color(theme::border())
        .rounded(px(4.))
        .shadow_lg()
        .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
            cx.stop_propagation();
        });
    if !title.is_empty() {
        panel = panel.child(
            div()
                .h(px(22.))
                .px(px(10.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .overflow_hidden()
                .text_size(px(11.))
                .text_color(theme::muted())
                .whitespace_nowrap()
                .text_ellipsis()
                .child(title),
        );
    }
    for (index, row) in rows.into_iter().enumerate() {
        let pick = on_pick.clone();
        let danger = row.danger;
        let color = if danger { rgb(0xf14c4c) } else { theme::text() };
        panel = panel.child(
            div()
                .id(("menu-row", index))
                .h(px(26.))
                .px(px(10.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .overflow_hidden()
                .text_size(px(13.))
                .text_color(color)
                .whitespace_nowrap()
                .text_ellipsis()
                .cursor_pointer()
                .hover(move |style| {
                    let style = style.bg(theme::selection());
                    if danger {
                        style.text_color(rgb(0xf14c4c))
                    } else {
                        style.text_color(rgb(theme::SELECTED_TEXT))
                    }
                })
                .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
                    cx.stop_propagation();
                    pick(index, window, cx);
                })
                .child(row.label),
        );
    }
    panel
}

/// Centered name or confirm card.
pub fn prompt_card(
    title: String,
    hint: String,
    input: Option<&LineInput>,
    confirm: String,
    on_confirm: Box<dyn Fn(&mut Window, &mut App) + 'static>,
    on_cancel: Box<dyn Fn(&mut Window, &mut App) + 'static>,
    on_key: Option<Box<dyn Fn(&gpui::KeyDownEvent, &mut Window, &mut App) + 'static>>,
) -> gpui::Div {
    let mut card = div()
        .w(px(420.))
        .p(px(16.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .bg(rgb(0x252526))
        .border_1()
        .border_color(theme::focus_border())
        .rounded(px(6.))
        .shadow_lg()
        .child(
            div()
                .text_size(px(14.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(0xffffff))
                .child(title),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(theme::text())
                .whitespace_normal()
                .child(hint),
        );
    if let Some(input) = input {
        let mut field = line_field("prompt-input", input, "Name", 388.);
        if let Some(on_key) = on_key {
            field = field.on_key_down(move |event, window, cx| on_key(event, window, cx));
        }
        card = card.child(field);
    }
    card.child(
        div()
            .flex()
            .flex_row()
            .justify_end()
            .gap(px(8.))
            .child(toolbar_button("prompt-cancel", "Cancel", true, on_cancel))
            .child(toolbar_button("prompt-ok", confirm, true, on_confirm)),
    )
}

/// Dimmed backdrop for [`prompt_card`].
pub fn prompt_layer(card: impl IntoElement) -> gpui::Div {
    div()
        .absolute()
        .size_full()
        .top_0()
        .left_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(0x000000).alpha(0.45))
        .child(card)
}