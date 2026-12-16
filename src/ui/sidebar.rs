//! VS Code Dark+ sidebar: branches, remotes, tags, stashes, and working tree.

use std::rc::Rc;

use gpui::{AnyElement, App, IntoElement, MouseButton, MouseDownEvent, Window, div, prelude::*, px, rgb};

use std::collections::HashSet;

use crate::core::{BranchInfo, RepoSnapshot, StashInfo, StatusEntry, TagInfo, TreeEntry};
use crate::state::{PathTone, path_label, status_tone};
use crate::ui::theme;

/// Click handler for a local branch name. The workspace reloads with that tip.
pub type BranchClick = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// What a right-click in the sidebar refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SideTarget {
    Branch(String),
    Remote(String),
    Tag(String),
    Stash(usize),
    Change(String),
}

/// Right-click handler. Coordinates are window pixels.
pub type SideMenu = Rc<dyn Fn(SideTarget, f32, f32, &mut Window, &mut App)>;

/// Left click on a working-tree file opens it in the editor.
pub type FileOpen = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Which sidebar list is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidePane {
    Branches,
    Remotes,
    Tags,
    Stashes,
    Changes,
    Files,
}

impl SidePane {
    pub fn label(self) -> &'static str {
        match self {
            Self::Branches => "Branches",
            Self::Remotes => "Remotes",
            Self::Tags => "Tags",
            Self::Stashes => "Stashes",
            Self::Changes => "Changes",
            Self::Files => "Files",
        }
    }

    pub fn all() -> [Self; 6] {
        [
            Self::Branches,
            Self::Remotes,
            Self::Tags,
            Self::Stashes,
            Self::Changes,
            Self::Files,
        ]
    }
}

/// Expand or collapse a folder path.
pub type ToggleDir = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Switch the sidebar tab.
pub type TabClick = Rc<dyn Fn(SidePane, &mut Window, &mut App)>;

/// 248px sidebar. Local branch clicks call `on_local_branch`.
pub fn sidebar(
    snapshot: Option<&RepoSnapshot>,
    active_tip: Option<&str>,
    load_error: Option<&str>,
    on_local_branch: BranchClick,
    on_menu: SideMenu,
    on_open: FileOpen,
    pane: SidePane,
    tree: &[TreeEntry],
    expanded: &HashSet<String>,
    on_toggle: ToggleDir,
    on_tab: TabClick,
    selector_open: bool,
    on_selector: Rc<dyn Fn(&mut Window, &mut App)>,
) -> impl IntoElement {
    let mut rows: Vec<AnyElement> = Vec::new();
    rows.push(selector(pane, selector_open, on_tab, on_selector).into_any_element());
    if selector_open {
        return sidebar_shell(rows);
    }
    if pane == SidePane::Files {
        if tree.is_empty() {
            rows.push(hint("No files yet".into(), PathTone::Muted).into_any_element());
        } else {
            push_tree(&mut rows, tree, 0, expanded, &on_open, &on_toggle);
        }
        return sidebar_shell(rows);
    }
    fill_pane(
        &mut rows,
        pane,
        snapshot,
        active_tip,
        load_error,
        on_local_branch,
        on_menu,
        on_open,
    );
    sidebar_shell(rows)
}

fn fill_pane(
    rows: &mut Vec<AnyElement>,
    pane: SidePane,
    snapshot: Option<&RepoSnapshot>,
    active_tip: Option<&str>,
    load_error: Option<&str>,
    on_local_branch: BranchClick,
    on_menu: SideMenu,
    on_open: FileOpen,
) {
    let Some(snapshot) = snapshot else {
        let (text, tone) = match load_error {
            Some(err) => (err.to_string(), PathTone::Deleted),
            None => ("Loading…".to_string(), PathTone::Muted),
        };
        rows.push(hint(text, tone).into_any_element());
        return;
    };
    match pane {
        SidePane::Branches => {
            let mut any = false;
            for branch in snapshot.branches.iter().filter(|branch| !branch.is_remote) {
                if !any {
                    rows.push(
                        caption("Right-click: checkout, merge, rebase, rename, delete")
                            .into_any_element(),
                    );
                    any = true;
                }
                rows.push(
                    branch_row(branch, active_tip, on_local_branch.clone(), on_menu.clone())
                        .into_any_element(),
                );
            }
            if !any {
                rows.push(
                    caption("No branches. Right-click a commit to create one.").into_any_element(),
                );
            }
        }
        SidePane::Remotes => {
            let mut any = false;
            for branch in snapshot.branches.iter().filter(|branch| branch.is_remote) {
                if !any {
                    rows.push(caption("Right-click: merge, rebase").into_any_element());
                    any = true;
                }
                let name = branch.name.clone();
                rows.push(
                    menu_row(
                        format!("remote:{name}"),
                        name,
                        theme::text(),
                        false,
                        SideTarget::Remote(branch.name.clone()),
                        on_menu.clone(),
                    )
                    .into_any_element(),
                );
            }
            if !any {
                rows.push(caption("No remote-tracking branches.").into_any_element());
            }
        }
        SidePane::Tags => {
            if snapshot.tags.is_empty() {
                rows.push(caption("No tags. Right-click a commit to tag it.").into_any_element());
            } else {
                rows.push(caption("Right-click: checkout, delete").into_any_element());
                for tag in &snapshot.tags {
                    rows.push(tag_row(tag, on_menu.clone()).into_any_element());
                }
            }
        }
        SidePane::Stashes => {
            if snapshot.stashes.is_empty() {
                rows.push(caption("No stashes.").into_any_element());
            } else {
                rows.push(caption("Right-click: apply, pop, drop").into_any_element());
                for stash in &snapshot.stashes {
                    rows.push(stash_row(stash, on_menu.clone()).into_any_element());
                }
            }
        }
        SidePane::Changes => {
            if snapshot.status.is_empty() {
                rows.push(hint("Clean working tree".into(), PathTone::Muted).into_any_element());
            }
            rows.push(
                caption("Right-click a file to stage, unstage, or discard.").into_any_element(),
            );
            for (index, entry) in snapshot.status.iter().enumerate() {
                rows.push(
                    status_row(index, entry, on_menu.clone(), on_open.clone()).into_any_element(),
                );
            }
        }
        SidePane::Files => {}
    }
}

fn sidebar_shell(rows: Vec<AnyElement>) -> impl IntoElement {
    div()
        .id("sidebar")
        .w(px(248.))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme::sidebar_bg())
        .text_color(theme::text())
        .font_family(theme::UI_FONT)
        .child(
            div()
                .id("sidebar-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .pb(px(8.))
                .children(rows),
        )
}

fn selector(
    pane: SidePane,
    open: bool,
    on_tab: TabClick,
    on_selector: Rc<dyn Fn(&mut Window, &mut App)>,
) -> gpui::Div {
    let mut box_ = div().px(px(8.)).pt(px(8.)).flex().flex_col().gap(px(2.));
    box_ = box_.child(
        div()
            .id("side-selector")
            .h(px(26.))
            .px(px(8.))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .rounded(px(3.))
            .bg(theme::input_bg())
            .text_size(px(12.))
            .text_color(rgb(0xffffff))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
                on_selector(window, cx);
            })
            .child(pane.label())
            .child(if open { "▴" } else { "▾" }),
    );
    if open {
        for choice in SidePane::all() {
            let pick = on_tab.clone();
            let active = choice == pane;
            box_ = box_.child(
                div()
                    .id(format!("side-{}", choice.label()))
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(3.))
                    .bg(if active { theme::selection() } else { theme::sidebar_bg() })
                    .text_size(px(12.))
                    .text_color(theme::text())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
                        pick(choice, window, cx);
                    })
                    .child(choice.label()),
            );
        }
    }
    box_
}

fn push_tree(
    rows: &mut Vec<AnyElement>,
    entries: &[TreeEntry],
    depth: usize,
    expanded: &HashSet<String>,
    on_open: &FileOpen,
    on_toggle: &ToggleDir,
) {
    for entry in entries {
        rows.push(tree_row(entry, depth, expanded.contains(&entry.path), on_open.clone(), on_toggle.clone()).into_any_element());
        if entry.is_dir && expanded.contains(&entry.path) {
            push_tree(rows, &entry.children, depth + 1, expanded, on_open, on_toggle);
        }
    }
}

fn tree_row(
    entry: &TreeEntry,
    depth: usize,
    open: bool,
    on_open: FileOpen,
    on_toggle: ToggleDir,
) -> gpui::Stateful<gpui::Div> {
    let path = entry.path.clone();
    let is_dir = entry.is_dir;
    let mark = if is_dir { if open { "v" } else { ">" } } else { " " };
    div()
        .id(format!("tree-{path}"))
        .h(px(22.))
        .w_full()
        .pl(px(8. + depth as f32 * 12.))
        .pr(px(8.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .text_size(px(13.))
        .text_color(if is_dir { theme::label() } else { theme::text() })
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
            if is_dir {
                on_toggle(&path, window, cx);
            } else {
                on_open(&path, window, cx);
            }
        })
        .child(
            div()
                .w(px(10.))
                .text_size(px(11.))
                .text_color(theme::muted())
                .child(mark),
        )
        .child(entry.name.clone())
}

fn section(title: &'static str) -> gpui::Div {
    div()
        .px(px(12.))
        .pt(px(12.))
        .pb(px(4.))
        .text_size(px(11.))
        .text_color(theme::label())
        .child(title)
}

fn hint(text: String, tone: PathTone) -> gpui::Div {
    div()
        .h(px(22.))
        .px(px(12.))
        .flex()
        .items_center()
        .text_size(px(13.))
        .text_color(tone_rgb(tone))
        .child(text)
}

/// Same size, padding, and muted color as hint(), but wraps so a long
/// right-click line stays inside the 248px pane.
fn caption(text: &'static str) -> gpui::Div {
    div()
        .w_full()
        .max_w(px(248.))
        .px(px(12.))
        .text_size(px(13.))
        .line_height(px(22.))
        .text_color(tone_rgb(PathTone::Muted))
        .whitespace_normal()
        .child(text)
}

fn branch_row(
    branch: &BranchInfo,
    active_tip: Option<&str>,
    on_local_branch: BranchClick,
    on_menu: SideMenu,
) -> gpui::Stateful<gpui::Div> {
    let name = branch.name.clone();
    let active = active_tip == Some(name.as_str());
    let clicked = on_local_branch;
    let name_for_click = name.clone();
    let mut row = div()
        .id(format!("branch:{name}"))
        .h(px(22.))
        .w_full()
        .px(px(8.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .text_size(px(13.))
        .text_color(theme::text())
        .hover(|style| style.bg(theme::hover()))
        .on_click(move |_event, window, cx| {
            clicked(&name_for_click, window, cx);
        })
        .on_mouse_down(MouseButton::Right, {
            let name = name.clone();
            move |event: &MouseDownEvent, window, cx| {
                on_menu(
                    SideTarget::Branch(name.clone()),
                    event.position.x.as_f32(),
                    event.position.y.as_f32(),
                    window,
                    cx,
                );
            }
        });
    if active {
        row = row.bg(theme::selection());
    }
    row.child(head_dot(branch.is_head))
        .child(ellipsis_label(name))
}

fn tag_row(tag: &TagInfo, on_menu: SideMenu) -> gpui::Stateful<gpui::Div> {
    let name = tag.name.clone();
    menu_row(
        format!("tag:{name}"),
        name.clone(),
        theme::text(),
        false,
        SideTarget::Tag(name),
        on_menu,
    )
}

fn stash_row(stash: &StashInfo, on_menu: SideMenu) -> gpui::Stateful<gpui::Div> {
    let label = if stash.message.trim().is_empty() {
        format!("stash@{{{}}}", stash.index)
    } else {
        stash.message.clone()
    };
    menu_row(
        format!("stash:{}", stash.index),
        label,
        theme::text(),
        false,
        SideTarget::Stash(stash.index),
        on_menu,
    )
}

fn status_row(
    index: usize,
    entry: &StatusEntry,
    on_menu: SideMenu,
    on_open: FileOpen,
) -> gpui::Stateful<gpui::Div> {
    let color = tone_rgb(status_tone(&entry.kinds));
    let label = path_label(&entry.path, entry.old_path.as_deref());
    div()
        .id(("change", index))
        .h(px(22.))
        .w_full()
        .px(px(12.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .text_size(px(13.))
        .text_color(color)
        .hover(|style| style.bg(theme::hover()))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, {
            let path = entry.path.clone();
            move |_event, window, cx| on_open(&path, window, cx)
        })
        .on_mouse_down(MouseButton::Right, {
            let path = entry.path.clone();
            move |event: &MouseDownEvent, window, cx| {
                on_menu(
                    SideTarget::Change(path.clone()),
                    event.position.x.as_f32(),
                    event.position.y.as_f32(),
                    window,
                    cx,
                );
            }
        })
        .child(div().size(px(8.)).flex_shrink_0().rounded(px(2.)).bg(color))
        .child(ellipsis_label(label))
}

fn menu_row(
    id: impl Into<gpui::ElementId>,
    label: String,
    color: gpui::Rgba,
    head: bool,
    target: SideTarget,
    on_menu: SideMenu,
) -> gpui::Stateful<gpui::Div> {
    static_row(id, label, color, head).on_mouse_down(
        MouseButton::Right,
        move |event: &MouseDownEvent, window, cx| {
            on_menu(
                target.clone(),
                event.position.x.as_f32(),
                event.position.y.as_f32(),
                window,
                cx,
            );
        },
    )
}

fn static_row(
    id: impl Into<gpui::ElementId>,
    label: String,
    color: gpui::Rgba,
    head: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(22.))
        .w_full()
        .px(px(8.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .text_size(px(13.))
        .text_color(color)
        .hover(|style| style.bg(theme::hover()))
        .child(head_dot(head))
        .child(ellipsis_label(label))
}

fn head_dot(head: bool) -> gpui::Div {
    let slot = div().w(px(8.)).flex().items_center().justify_center();
    if head {
        slot.child(div().size(px(6.)).rounded_full().bg(rgb(0xffffff)))
    } else {
        slot
    }
}

fn ellipsis_label(label: String) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(label)
}

fn tone_rgb(tone: PathTone) -> gpui::Rgba {
    match tone {
        PathTone::Added => rgb(0x89d185),
        PathTone::Modified => rgb(0xe2c08d),
        PathTone::Deleted => rgb(0xf14c4c),
        PathTone::Muted => theme::muted(),
    }
}
