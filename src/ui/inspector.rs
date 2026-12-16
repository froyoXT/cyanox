//! Commit inspector: summary, author, message, and file stats.

use std::rc::Rc;

use gpui::{App, MouseButton, Window, div, prelude::*, px, rgb};

use crate::core::FileChange;
use crate::state::{CommitDetails, FileList, InspectorModel, PathTone, change_tone, path_label};
use crate::ui::theme;

/// Inspector button. The shell performs the git or clipboard work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectorAction {
    CopyHash,
    CopyFull,
    CopyMessage,
    Checkout,
    NewBranch,
    RebaseOnto,
    CherryPick,
    Revert,
}

/// Click handler for inspector actions.
pub type InspectorHandler = Rc<dyn Fn(InspectorAction, &mut Window, &mut App)>;

/// Opens a changed file in the split editor.
pub type FileOpen = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// 380px inspector. Empty until a commit is highlighted.
pub fn inspector(
    model: &InspectorModel,
    on_action: InspectorHandler,
    on_file: FileOpen,
) -> impl IntoElement {
    let body = match model {
        InspectorModel::Empty => empty_state().into_any_element(),
        InspectorModel::Commit(details) => {
            commit_view(details, on_action, on_file).into_any_element()
        }
    };
    div()
        .id("inspector")
        .w(px(380.))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme::sidebar_bg())
        .text_color(theme::text())
        .font_family(theme::UI_FONT)
        .child(body)
}

fn empty_state() -> gpui::Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(13.))
        .text_color(theme::label())
        .child("Select a commit")
}

fn commit_view(
    details: &CommitDetails,
    on_action: InspectorHandler,
    on_file: FileOpen,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id("inspector-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(16.))
        .py(px(14.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .text_size(px(14.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(0xffffff))
                .whitespace_normal()
                .child(details.summary.clone()),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(theme::text())
                .whitespace_normal()
                .child(details.author.clone()),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .text_size(px(12.))
                .text_color(theme::muted())
                .child(
                    div()
                        .font_family(theme::MONO_FONT)
                        .text_color(theme::hash())
                        .child(details.short_hash.clone()),
                )
                .child(details.relative_time.clone()),
        )
        .child(action_row(on_action))
        .child(
            div()
                .text_sm()
                .text_color(rgb(0xcccccc))
                .whitespace_normal()
                .line_height(px(20.))
                .child(details.message.clone()),
        )
        .child(div().h(px(1.)).w_full().bg(theme::border()))
        .child(file_block(&details.files, on_file))
}

fn action_row(on_action: InspectorHandler) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(4.))
        .child(action_button("copy-hash", "Copy hash", InspectorAction::CopyHash, on_action.clone()))
        .child(action_button("copy-full", "Copy full hash", InspectorAction::CopyFull, on_action.clone()))
        .child(action_button("copy-msg", "Copy message", InspectorAction::CopyMessage, on_action.clone()))
        .child(action_button("checkout", "Checkout", InspectorAction::Checkout, on_action.clone()))
        .child(action_button("branch", "New branch", InspectorAction::NewBranch, on_action.clone()))
        .child(action_button("rebase", "Rebase onto", InspectorAction::RebaseOnto, on_action.clone()))
        .child(action_button("pick", "Cherry-pick", InspectorAction::CherryPick, on_action.clone()))
        .child(action_button("revert", "Revert", InspectorAction::Revert, on_action))
}

fn action_button(
    id: &'static str,
    label: &'static str,
    action: InspectorAction,
    on_action: InspectorHandler,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(22.))
        .px(px(6.))
        .flex()
        .items_center()
        .rounded(px(3.))
        .bg(theme::input_bg())
        .text_size(px(11.))
        .text_color(theme::text())
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
            on_action(action, window, cx);
        })
        .child(label)
}

fn file_block(files: &FileList, on_file: FileOpen) -> gpui::AnyElement {
    match files {
        FileList::Loading => note("Loading changes…", theme::label()).into_any_element(),
        FileList::Failed(err) => note(err.clone(), rgb(0xf14c4c)).into_any_element(),
        FileList::Ready(changes) if changes.is_empty() => {
            note("No file changes", theme::label()).into_any_element()
        }
        FileList::Ready(changes) => div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(
                changes
                    .iter()
                    .enumerate()
                    .map(|(index, change)| file_row(index, change, on_file.clone())),
            )
            .into_any_element(),
    }
}

fn file_row(index: usize, change: &FileChange, on_file: FileOpen) -> gpui::Stateful<gpui::Div> {
    let color = tone_rgb(change_tone(change.kind));
    let label = path_label(&change.path, change.old_path.as_deref());
    div()
        .id(("file", index))
        .min_h(px(22.))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .text_size(px(13.))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(gpui::MouseButton::Left, {
            let path = change.path.clone();
            move |_event, window, cx| on_file(&path, window, cx)
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(color)
                .child(label),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_color(rgb(0x89d185))
                .child(format!("+{}", change.additions)),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_color(rgb(0xf14c4c))
                .child(format!("-{}", change.deletions)),
        )
}

fn note(text: impl Into<String>, color: gpui::Rgba) -> gpui::Div {
    div()
        .text_size(px(13.))
        .text_color(color)
        .whitespace_normal()
        .child(text.into())
}

fn tone_rgb(tone: PathTone) -> gpui::Rgba {
    match tone {
        PathTone::Added => rgb(0x89d185),
        PathTone::Modified => rgb(0xe2c08d),
        PathTone::Deleted => rgb(0xf14c4c),
        PathTone::Muted => theme::muted(),
    }
}
