//! Middle pane. A selected commit shows its changed files. Otherwise the pane is HEAD's folders.

use std::collections::HashSet;
use std::rc::Rc;

use gpui::{AnyElement, App, IntoElement, MouseButton, Window, div, prelude::*, px, rgb};

use crate::core::{ChangeKind, TreeEntry};
use crate::ui::sidebar::{FileOpen, ToggleDir};
use crate::ui::theme;

/// One changed path in the commit file list.
#[derive(Clone)]
pub struct ExplorerFile {
    pub path: String,
    pub name: String,
    pub dir: String,
    pub mark: &'static str,
    pub color: u32,
}

/// Split `path` into the file name and the parent directory.
pub fn split_path(path: &str) -> (String, String) {
    let normalized = path.replace('\\', "/");
    match normalized.rsplit_once('/') {
        Some((dir, name)) => (name.to_string(), dir.to_string()),
        None => (normalized, String::new()),
    }
}

/// Git status letter and color for a commit file.
pub fn change_mark(kind: ChangeKind) -> (&'static str, u32) {
    match kind {
        ChangeKind::Added => ("A", 0x73c991),
        ChangeKind::Modified => ("M", 0xd7ba7d),
        ChangeKind::Deleted => ("D", 0xf14c4c),
        ChangeKind::Renamed => ("R", 0x5c9eff),
        ChangeKind::Copied => ("C", 0x5c9eff),
        ChangeKind::Typechange => ("T", 0xcca700),
        ChangeKind::Other => ("?", 0x9d9d9d),
    }
}

/// Segments of `path` on `/` or `\`. Empty pieces are dropped.
/// `.` and `..` are ordinary names and are never resolved.
fn normalized_segments(path: &str) -> Vec<String> {
    path.replace('\\', "/")
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect()
}

fn join_segment(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// Top-level directory names and the file paths grouped under them.
///
/// `..` is a name segment, not a parent escape, so it is never stripped.
pub fn folder_groups(files: &[ExplorerFile]) -> Vec<(String, Vec<String>)> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for file in files {
        let segments = normalized_segments(&file.path);
        if segments.len() < 2 {
            continue;
        }
        let top = &segments[0];
        if let Some((_, paths)) = groups.iter_mut().find(|(name, _)| name == top) {
            paths.push(file.path.clone());
        } else {
            groups.push((top.clone(), vec![file.path.clone()]));
        }
    }
    groups
}

struct CommitNode {
    name: String,
    path: String,
    is_dir: bool,
    mark: &'static str,
    color: u32,
    children: Vec<CommitNode>,
}

fn commit_tree(files: &[ExplorerFile]) -> Vec<CommitNode> {
    let mut roots = Vec::new();
    for file in files {
        let segments = normalized_segments(&file.path);
        if segments.is_empty() {
            continue;
        }
        insert_commit_file(&mut roots, "", &segments, file);
    }
    roots
}

fn insert_commit_file(
    nodes: &mut Vec<CommitNode>,
    parent: &str,
    segments: &[String],
    file: &ExplorerFile,
) {
    let name = &segments[0];
    if segments.len() == 1 {
        let label = if file.name.is_empty() {
            name.clone()
        } else {
            file.name.clone()
        };
        nodes.push(CommitNode {
            name: label,
            path: file.path.clone(),
            is_dir: false,
            mark: file.mark,
            color: file.color,
            children: Vec::new(),
        });
        return;
    }
    let dir_path = join_segment(parent, name);
    if let Some(dir) = nodes
        .iter_mut()
        .find(|node| node.is_dir && node.path == dir_path)
    {
        insert_commit_file(&mut dir.children, &dir_path, &segments[1..], file);
        return;
    }
    let mut dir = CommitNode {
        name: name.clone(),
        path: dir_path.clone(),
        is_dir: true,
        mark: "",
        color: 0,
        children: Vec::new(),
    };
    insert_commit_file(&mut dir.children, &dir_path, &segments[1..], file);
    nodes.push(dir);
}

/// The explorer column. `folders` is HEAD's tree. Otherwise `files` is the selected commit.
pub fn explorer(
    folders: bool,
    head_label: &str,
    commit_label: Option<&str>,
    tree: &[TreeEntry],
    expanded: &HashSet<String>,
    files: &[ExplorerFile],
    selected: Option<&str>,
    loading: bool,
    error: Option<&str>,
    on_open: FileOpen,
    on_toggle: ToggleDir,
    on_show_folders: Rc<dyn Fn(&mut Window, &mut App)>,
    on_show_commit: Rc<dyn Fn(&mut Window, &mut App)>,
    changes: bool,
    on_show_changes: Rc<dyn Fn(&mut Window, &mut App)>,
    nested: bool,
    on_layout: Rc<dyn Fn(&mut Window, &mut App)>,
) -> impl IntoElement {
    if !folders && error.is_none() && !loading && !files.is_empty() {
        let rows = if nested {
            commit_folder_rows(files, expanded, selected, &on_open, &on_toggle)
        } else {
            flat_file_rows(files, selected, &on_open)
        };
        return div()
            .id("explorer")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme::sidebar_bg())
            .text_color(theme::text())
            .font_family(theme::UI_FONT)
            .child(header(
                folders,
                head_label,
                commit_label,
                on_show_folders,
                on_show_commit,
                changes,
                on_show_changes.clone(),
                true,
                nested,
                on_layout,
            ))
            .child(
                div()
                    .id("explorer-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(px(8.))
                    .children(rows),
            );
    }
    let mut rows: Vec<AnyElement> = Vec::new();
    rows.push(
        header(
            folders,
            head_label,
            commit_label,
            on_show_folders,
            on_show_commit,
            changes,
            on_show_changes,
            false,
            nested,
            on_layout,
        )
        .into_any_element(),
    );
    if folders {
        if tree.is_empty() {
            rows.push(hint("No files at HEAD").into_any_element());
        } else {
            push_tree(&mut rows, tree, 0, expanded, &on_open, &on_toggle);
        }
    } else if let Some(err) = error {
        rows.push(hint(err).into_any_element());
    } else if loading {
        rows.push(hint("Loading changes…").into_any_element());
    } else if files.is_empty() {
        rows.push(
            hint(if changes {
                "No uncommitted changes"
            } else {
                "No files in this commit"
            })
            .into_any_element(),
        );
    }
    div()
        .id("explorer")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme::sidebar_bg())
        .text_color(theme::text())
        .font_family(theme::UI_FONT)
        .child(
            div()
                .id("explorer-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .pb(px(8.))
                .children(rows),
        )
}

fn header(
    folders: bool,
    head_label: &str,
    commit_label: Option<&str>,
    on_show_folders: Rc<dyn Fn(&mut Window, &mut App)>,
    on_show_commit: Rc<dyn Fn(&mut Window, &mut App)>,
    changes: bool,
    on_show_changes: Rc<dyn Fn(&mut Window, &mut App)>,
    show_layout: bool,
    nested: bool,
    on_layout: Rc<dyn Fn(&mut Window, &mut App)>,
) -> gpui::Div {
    let commit = commit_label.unwrap_or("Commit");
    let mut bar = div()
        .h(px(28.))
        .px(px(6.))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.))
        .border_b_1()
        .border_color(theme::border())
        .child(switch(
            "explorer-head",
            head_label,
            folders && !changes,
            on_show_folders,
        ))
        .child(switch(
            "explorer-commit",
            commit,
            !folders && !changes,
            on_show_commit,
        ))
        .child(switch(
            "explorer-changes",
            "Changes",
            changes,
            on_show_changes,
        ));
    if show_layout {
        bar = bar.child(switch(
            "explorer-layout",
            if nested { "Flat" } else { "Tree" },
            false,
            on_layout,
        ));
    }
    bar
}

fn switch(
    id: &'static str,
    label: &str,
    active: bool,
    on_click: Rc<dyn Fn(&mut Window, &mut App)>,
) -> gpui::Stateful<gpui::Div> {
    let label = label.to_string();
    div()
        .id(id)
        .h(px(20.))
        .px(px(8.))
        .min_w_0()
        .flex()
        .items_center()
        .rounded(px(3.))
        .bg(if active {
            theme::selection()
        } else {
            theme::input_bg()
        })
        .text_size(px(12.))
        .text_color(if active { rgb(0xffffff) } else { theme::text() })
        .cursor_pointer()
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
            on_click(window, cx)
        })
        .child(
            div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        )
}

fn hint(text: &str) -> gpui::Div {
    div()
        .px(px(12.))
        .py(px(8.))
        .text_size(px(12.))
        .text_color(theme::muted())
        .child(text.to_string())
}

fn flat_file_rows(
    files: &[ExplorerFile],
    selected: Option<&str>,
    on_open: &FileOpen,
) -> Vec<gpui::AnyElement> {
    files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let path = file.path.clone();
            let open = on_open.clone();
            let active = selected == Some(file.path.as_str());
            div()
                .id(("explorer-flat", index))
                .h(px(22.))
                .w_full()
                .px(px(8.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .bg(if active { theme::selection() } else { theme::sidebar_bg() })
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_mouse_down(MouseButton::Left, move |_event, window, cx| open(&path, window, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(13.))
                        .text_color(if active { rgb(0xffffff) } else { theme::text() })
                        .child(file.name.clone()),
                )
                .child(
                    div()
                        .w(px(14.))
                        .flex_shrink_0()
                        .text_size(px(12.))
                        .text_color(rgb(file.color))
                        .child(file.mark),
                )
                .into_any_element()
        })
        .collect()
}

/// Collapsible folder rows for a commit file list.
///
/// Directories call `on_toggle` with the directory path. Files call `on_open` with the
/// file path, show the file name, and keep the status letter and color on the right.
/// Each depth indents by 12px. The selected file uses [`theme::selection`].
pub fn commit_folder_rows(
    files: &[ExplorerFile],
    expanded: &HashSet<String>,
    selected: Option<&str>,
    on_open: &FileOpen,
    on_toggle: &ToggleDir,
) -> Vec<gpui::AnyElement> {
    let mut rows = Vec::new();
    push_commit_nodes(
        &mut rows,
        &commit_tree(files),
        0,
        expanded,
        selected,
        on_open,
        on_toggle,
    );
    rows
}

fn push_commit_nodes(
    rows: &mut Vec<AnyElement>,
    nodes: &[CommitNode],
    depth: usize,
    expanded: &HashSet<String>,
    selected: Option<&str>,
    on_open: &FileOpen,
    on_toggle: &ToggleDir,
) {
    for node in nodes {
        let open = node.is_dir && expanded.contains(&node.path);
        let index = rows.len();
        rows.push(
            commit_node_row(
                index,
                node,
                depth,
                open,
                selected,
                on_open.clone(),
                on_toggle.clone(),
            )
            .into_any_element(),
        );
        if open {
            push_commit_nodes(
                rows,
                &node.children,
                depth + 1,
                expanded,
                selected,
                on_open,
                on_toggle,
            );
        }
    }
}

fn commit_node_row(
    index: usize,
    node: &CommitNode,
    depth: usize,
    open: bool,
    selected: Option<&str>,
    on_open: FileOpen,
    on_toggle: ToggleDir,
) -> gpui::Stateful<gpui::Div> {
    let path = node.path.clone();
    let is_dir = node.is_dir;
    let active = !is_dir && selected == Some(node.path.as_str());
    let cue = if is_dir {
        if open { "v" } else { ">" }
    } else {
        " "
    };
    let letter = if is_dir { "" } else { node.mark };
    let label = node.name.clone();
    let color = node.color;
    div()
        .id(("commit-folder", index))
        .h(px(22.))
        .w_full()
        .pl(px(8. + depth as f32 * 12.))
        .pr(px(8.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .bg(if active {
            theme::selection()
        } else {
            theme::sidebar_bg()
        })
        .text_size(px(13.))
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
                .flex_shrink_0()
                .text_size(px(11.))
                .text_color(theme::muted())
                .child(cue),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(if active {
                    rgb(0xffffff)
                } else if is_dir {
                    theme::label()
                } else {
                    theme::text()
                })
                .child(label),
        )
        .child(
            div()
                .w(px(14.))
                .flex_shrink_0()
                .text_size(px(12.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(color))
                .child(letter),
        )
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
        let open = expanded.contains(&entry.path);
        rows.push(
            tree_row(entry, depth, open, on_open.clone(), on_toggle.clone()).into_any_element(),
        );
        if entry.is_dir && open {
            push_tree(
                rows,
                &entry.children,
                depth + 1,
                expanded,
                on_open,
                on_toggle,
            );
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
    let mark = if is_dir {
        if open { "v" } else { ">" }
    } else {
        " "
    };
    div()
        .id(format!("explorer-tree-{path}"))
        .h(px(22.))
        .w_full()
        .pl(px(8. + depth as f32 * 12.))
        .pr(px(8.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .text_size(px(13.))
        .text_color(if is_dir {
            theme::label()
        } else {
            theme::text()
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> ExplorerFile {
        let (name, dir) = split_path(path);
        ExplorerFile {
            path: path.to_string(),
            name,
            dir,
            mark: "M",
            color: 0xd7ba7d,
        }
    }

    #[test]
    fn split_path_keeps_the_parent_and_name() {
        assert_eq!(
            split_path("src/codeunit/Consumer.al"),
            ("Consumer.al".into(), "src/codeunit".into())
        );
        assert_eq!(split_path("README.md"), ("README.md".into(), String::new()));
    }

    #[test]
    fn marks_match_git_status_letters() {
        assert_eq!(change_mark(ChangeKind::Added).0, "A");
        assert_eq!(change_mark(ChangeKind::Modified).0, "M");
        assert_eq!(change_mark(ChangeKind::Deleted).0, "D");
    }

    #[test]
    fn folder_groups_nests_under_directory_and_keeps_dotdot() {
        let nested = [file("a/b/c.al"), file("a/d.al")];
        assert_eq!(
            folder_groups(&nested),
            vec![("a".into(), vec!["a/b/c.al".into(), "a/d.al".into()])]
        );

        let dotted = [file("a/../b.al"), file("../c.al"), file("a/b/../../d.al")];
        let groups = folder_groups(&dotted);
        let under_a = groups
            .iter()
            .find(|(dir, _)| dir == "a")
            .expect("directory a");
        assert_eq!(
            under_a.1,
            vec!["a/../b.al".to_string(), "a/b/../../d.al".to_string()]
        );
        let dotdot = groups.iter().find(|(dir, _)| dir == "..").expect("..");
        assert_eq!(dotdot.1, vec!["../c.al".to_string()]);
        assert!(
            groups.iter().all(|(dir, paths)| {
                dir != "b.al"
                    && dir != "c.al"
                    && dir != "d.al"
                    && paths
                        .iter()
                        .all(|path| path != "b.al" && path != "c.al" && path != "d.al")
            }),
            ".. must not be stripped or used as a parent escape"
        );
    }
}
