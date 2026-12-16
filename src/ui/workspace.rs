//! Three-pane cyanox shell. Git I/O never runs on the UI thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use crossbeam_channel::Sender;
use gpui::{
    AppContext, ClipboardItem, Context, CursorStyle, DragMoveEvent, Entity, MouseDownEvent,
    PathPromptOptions, Subscription, Window, WindowControlArea, div, prelude::*, px, rgb,
};

use crate::core::{
    CommitInfo, CommitNode, GitCommand, LoadOptions, Oid, RepoSnapshot, ResetMode, commit_files,
    execute, layout, load,
};
use crate::state::{CommitDetails, FileList, InspectorModel, WorkerEvent, commit_visible};
use crate::ui::commands::{self, MenuRow};
use crate::ui::commit_graph::{CommitGraph, GraphEvent};
use crate::ui::format;
use crate::ui::explorer::{self, ExplorerFile};
use crate::ui::inspector::InspectorAction;
use crate::ui::line_input::LineInput;
use crate::ui::model::{DisplayRow, PillKind, RefPill};
use crate::ui::sidebar::{BranchClick, SideMenu, SidePane, SideTarget};
use crate::ui::source_control;
use crate::ui::theme;

const FIRST_PAGE: usize = 500;

#[derive(Clone)]
struct VisibleCommit {
    id: Oid,
    summary: String,
    author_name: String,
    author_email: String,
    message: String,
    relative_time: String,
    short_hash: String,
}

/// VS Code Dark+ shell around [`CommitGraph`].
pub struct Workspace {
    graph: Entity<CommitGraph>,
    snapshot: Option<Arc<RepoSnapshot>>,
    load_error: Option<String>,
    query: String,
    author_filter: String,
    tip: Option<String>,
    path: PathBuf,
    loading: bool,
    have_full: bool,
    ticket: u64,
    file_ticket: u64,
    open_oid: Option<Oid>,
    visible: Vec<VisibleCommit>,
    inspector: InspectorModel,
    tx: Sender<WorkerEvent>,
    row_tx: Sender<RowBatch>,
    row_ticket: u64,
    menu: Option<PopupMenu>,
    prompt: Option<NamePrompt>,
    notice: String,
    commit_message: LineInput,
    op_ticket: u64,
    editor: Entity<crate::ui::code_editor::CodeEditor>,
    editor_open: bool,
    editor_ticket: u64,
    #[allow(dead_code)]
    side_pane: SidePane,
    selector_open: bool,
    graph_open: bool,
    explorer_collapsed: bool,
    diff_collapsed: bool,
    graph_w: f32,
    explorer_w: f32,
    explorer_folders: bool,
    view_changes: bool,
    changes: Vec<crate::core::StatusEntry>,
    changes_ticket: u64,
    changes_loading: bool,
    changes_more: bool,
    source_open: bool,
    files_nested: bool,
    slider: Option<SliderDrag>,
    compare: Option<CompareSet>,
    compare_ticket: u64,
    tree: Vec<crate::core::TreeEntry>,
    expanded: std::collections::HashSet<String>,
    index: crate::core::NameIndex,
    index_ready: bool,
    index_gen: u64,
    recent: Vec<String>,
    finder: Option<Finder>,
    finder_focus: bool,
    global: Option<GlobalSearch>,
    global_focus: bool,
    /// Survives closing the panel so an in-flight search cannot match a new one.
    content_ticket: u64,
    pending_line: Option<u32>,
    rebase: Option<RebaseSheet>,
    rebase_ticket: u64,
    /// Kept alive so graph events keep arriving.
    #[allow(dead_code)]
    subscription: Subscription,
    /// Kept alive so editor save/close events keep arriving.
    #[allow(dead_code)]
    editor_sub: Subscription,
}

struct PopupMenu {
    x: f32,
    y: f32,
    title: String,
    actions: Vec<MenuAction>,
}

#[derive(Clone)]
enum MenuAction {
    Copy(String),
    Run(GitCommand),
    Prompt(PromptKind),
    OpenChanges(Oid),
    CompareRemote(Oid),
    CompareMergeBase(Oid),
    ComparePrompt(Oid),
    CopyHash(String),
    CopyMessage(String),
    Rebase(Oid),
}

#[derive(Clone)]
enum PromptKind {
    NewBranch { from: Oid, checkout: bool, here: bool },
    Rename { from: String },
    Tag { target: Oid },
    Compare { commit: Oid },
    Confirm { warning: String, command: GitCommand },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaneSlider {
    Graph,
    Explorer,
}

struct SliderDrag {
    pane: PaneSlider,
    origin_x: f32,
    origin_width: f32,
}

struct CompareSet {
    label: String,
    new_rev: String,
    files: Vec<crate::core::FileDiff>,
}

struct Finder {
    input: LineInput,
    selected: usize,
    hits: Vec<crate::core::FileHit>,
}

struct GlobalSearch {
    input: LineInput,
    selected: usize,
    hits: Vec<crate::core::ContentHit>,
    searching: bool,
    ticket: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RebaseVerb {
    Pick,
    Reword,
    Squash,
    Fixup,
    Drop,
}

impl RebaseVerb {
    fn label(self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Reword => "reword",
            Self::Squash => "squash",
            Self::Fixup => "fixup",
            Self::Drop => "drop",
        }
    }

    fn from_label(label: &str) -> Self {
        match label {
            "reword" => Self::Reword,
            "squash" => Self::Squash,
            "fixup" => Self::Fixup,
            "drop" => Self::Drop,
            _ => Self::Pick,
        }
    }
}

struct RebaseRow {
    entry: crate::core::interactive_rebase::CommitEntry,
    verb: RebaseVerb,
    reword: String,
}

struct RebaseSheet {
    onto: String,
    short: String,
    rows: Vec<RebaseRow>,
    editing: Option<usize>,
    picking: Option<usize>,
    scroll: gpui::ScrollHandle,
    input: LineInput,
}

struct SliderGhost;

impl gpui::Render for SliderGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl gpui::IntoElement {
        div().size(px(1.))
    }
}

struct NamePrompt {
    title: String,
    hint: String,
    input: LineInput,
    kind: PromptKind,
    confirm: String,
}

impl Workspace {
    /// Open the repo from the first argument, or the current directory.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let graph = cx.new(|cx| {
            let mut graph = CommitGraph::new(cx);
            graph.set_loading(true, "Loading…");
            graph
        });
        let subscription = cx.subscribe(&graph, |this, _graph, event, cx| {
            this.on_graph_event(event, cx);
        });
        let editor = cx.new(crate::ui::code_editor::CodeEditor::new);
        let editor_sub = cx.subscribe(&editor, |this, _editor, event, cx| {
            this.on_editor_event(event, cx);
        });
        let (tx, rx) = crossbeam_channel::unbounded();
        let (row_tx, row_rx) = crossbeam_channel::unbounded();
        let mut workspace = Self {
            graph,
            snapshot: None,
            load_error: None,
            query: String::new(),
            author_filter: String::new(),
            tip: None,
            path: startup_path(),
            loading: true,
            have_full: false,
            ticket: 1,
            file_ticket: 0,
            open_oid: None,
            visible: Vec::new(),
            inspector: InspectorModel::empty(),
            tx,
            row_tx,
            row_ticket: 0,
            menu: None,
            prompt: None,
            notice: String::new(),
            commit_message: LineInput::new(cx),
            op_ticket: 0,
            editor,
            editor_open: false,
            editor_ticket: 0,
            side_pane: SidePane::Files,
            selector_open: false,
            graph_open: true,
            explorer_collapsed: false,
            diff_collapsed: false,
            graph_w: 440.,
            explorer_w: 280.,
            explorer_folders: true,
            view_changes: false,
            changes: Vec::new(),
            changes_ticket: 0,
            changes_loading: false,
            changes_more: false,
            source_open: true,
            files_nested: true,
            slider: None,
            compare: None,
            compare_ticket: 0,
            tree: Vec::new(),
            expanded: std::collections::HashSet::new(),
            index: crate::core::NameIndex::default(),
            index_ready: false,
            index_gen: 0,
            recent: Vec::new(),
            finder: None,
            finder_focus: false,
            global: None,
            global_focus: false,
            content_ticket: 0,
            pending_line: None,
            rebase: None,
            rebase_ticket: 0,
            subscription,
            editor_sub,
        };
        install_listener(rx, cx);
        install_row_listener(row_rx, cx);
        workspace.spawn_loads();
        workspace
    }

    fn on_graph_event(&mut self, event: &GraphEvent, cx: &mut Context<Self>) {
        match event {
            GraphEvent::Query(query) => {
                self.query = query.clone();
                defer_publish(cx);
            }
            GraphEvent::Author(author) => {
                self.author_filter = author.clone();
                defer_publish(cx);
            }
            GraphEvent::Select(index) | GraphEvent::Activate(index) => {
                self.open_commit(*index, true, cx);
            }
            GraphEvent::OpenMenu { index, x, y } => {
                self.open_commit_menu(*index, *x, *y, cx);
            }
        }
    }

    fn spawn_loads(&mut self) {
        self.spawn_page(false, Some(FIRST_PAGE));
        self.spawn_page(true, None);
        self.changes_ticket = self.changes_ticket.wrapping_add(1);
        self.changes_loading = true;
        self.spawn_changes();
    }

    fn spawn_changes(&self) {
        let path = self.path.clone();
        let ticket = self.changes_ticket;
        let tx = self.tx.clone();
        let _ = std::thread::Builder::new()
            .name("cyanox-changes".into())
            .spawn(move || {
                let result = crate::core::extra_ops::working_changes(&path)
                    .map_err(|err| err.to_string());
                let _ = tx.send(WorkerEvent::Changes { ticket, result });
            });
    }

    fn spawn_page(&self, full: bool, commit_limit: Option<usize>) {
        let path = self.path.clone();
        let tip = self.tip.clone();
        let ticket = self.ticket;
        let tx = self.tx.clone();
        let report = self.tx.clone();
        let name = if full {
            "cyanox-history"
        } else {
            "cyanox-history-page"
        };
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let options = LoadOptions {
                    commit_limit,
                    tip,
                    skip_status: true,
                };
                let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    load(&path, &options).map_err(|err| err.to_string())
                }));
                let result = match loaded {
                    Ok(inner) => inner,
                    Err(_) => Err("git worker panicked".to_string()),
                };
                let _ = tx.send(WorkerEvent::Page {
                    ticket,
                    full,
                    result,
                });
            });
        if spawned.is_err() {
            let _ = report.send(WorkerEvent::Page {
                ticket,
                full,
                result: Err("failed to start git worker".to_string()),
            });
        }
    }

    fn apply(
        &mut self,
        message: Result<WorkerEvent, crossbeam_channel::RecvError>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Ok(event) = message else {
            return false;
        };
        match event {
            WorkerEvent::Page {
                ticket,
                full,
                result,
            } => self.apply_page(ticket, full, result, cx),
            WorkerEvent::Files {
                ticket,
                oid,
                result,
            } => self.apply_files(ticket, oid, result, cx),
            WorkerEvent::Op { ticket, result } => self.apply_op(ticket, result, cx),
            WorkerEvent::Opened { ticket, result } => self.apply_opened(ticket, result, cx),
            WorkerEvent::Tree { result } => {
                self.tree = result.unwrap_or_default();
                cx.notify();
            }
            WorkerEvent::Dir { path, result } => {
                if let Ok(children) = result {
                    crate::core::fill_dir(&mut self.tree, &path, children);
                }
                cx.notify();
            }
            WorkerEvent::Index { generation, result } => {
                if generation == self.index_gen {
                    self.index = result.unwrap_or_default();
                    self.index_ready = true;
                    self.refresh_hits();
                    self.refresh_content_search();
                }
                cx.notify();
            }
            WorkerEvent::RebaseList { ticket, onto, result } => self.apply_rebase_list(ticket, onto, result, cx),
            WorkerEvent::Compared {
                ticket,
                label,
                new_rev,
                result,
            } => self.apply_compared(ticket, label, new_rev, result, cx),
            WorkerEvent::ContentSearch { ticket, hits } => self.apply_content_search(ticket, hits, cx),
            WorkerEvent::Changes { ticket, result } => self.apply_changes(ticket, result, cx),
        }
        true
    }

    fn apply_page(
        &mut self,
        ticket: u64,
        full: bool,
        result: Result<RepoSnapshot, String>,
        cx: &mut Context<Self>,
    ) {
        if ticket != self.ticket || (self.have_full && !full) {
            return;
        }
        match result {
            Ok(snapshot) => {
                if full {
                    self.have_full = true;
                }
                self.loading = !full;
                self.load_error = None;
                let root = snapshot.path.clone();
                self.snapshot = Some(Arc::new(snapshot));
                self.publish_rows(cx);
                self.spawn_tree(root.clone());
                self.spawn_index(root);
            }
            Err(err) => {
                self.loading = false;
                if self.snapshot.is_none() {
                    self.load_error = Some(err.clone());
                    self.visible.clear();
                    self.graph.update(cx, |graph, cx| {
                        graph.set_loading(true, err);
                        graph.set_rows(Vec::new(), 0);
                        cx.notify();
                    });
                } else {
                    self.load_error = Some(err);
                }
            }
        }
    }

    fn apply_files(
        &mut self,
        ticket: u64,
        oid: Oid,
        result: Result<Vec<crate::core::FileChange>, String>,
        cx: &mut Context<Self>,
    ) {
        if ticket != self.file_ticket || self.open_oid != Some(oid) {
            return;
        }
        let first = result.as_ref().ok().and_then(|files| files.first().map(|file| file.path.clone()));
        let InspectorModel::Commit(details) = &mut self.inspector else {
            return;
        };
        details.files = match result {
            Ok(files) => FileList::Ready(files),
            Err(err) => FileList::Failed(err),
        };
        if let Some(path) = first {
            self.open_editor_file(path, false, cx);
        }
    }

    fn apply_changes(
        &mut self,
        ticket: u64,
        result: Result<Vec<crate::core::StatusEntry>, String>,
        cx: &mut Context<Self>,
    ) {
        if ticket != self.changes_ticket {
            return;
        }
        self.changes_loading = false;
        match result {
            Ok(changes) => {
                self.changes = changes;
                if self.view_changes {
                    self.notice = if self.changes.is_empty() {
                        "No uncommitted changes".into()
                    } else {
                        format!("{} uncommitted file(s)", self.changes.len())
                    };
                }
            }
            Err(err) => self.notice = err,
        }
        cx.notify();
    }

    fn source_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let branch = self.branch_label();
        let rows = self.source_rows();
        let this = cx.entity().downgrade();
        let click = |action: fn(&mut Self, &mut Context<Self>)| {
            let this = this.clone();
            Rc::new(move |_window: &mut Window, app: &mut gpui::App| {
                let _ = this.update(app, |workspace, cx| action(workspace, cx));
            })
        };
        let on_open = {
            let this = cx.entity().downgrade();
            Rc::new(move |path: &str, _window: &mut Window, app: &mut gpui::App| {
                let path = path.to_string();
                let _ = this.update(app, |workspace, cx| {
                    workspace.changes_more = false;
                    workspace.open_editor_file(path, true, cx);
                });
            })
        };
        let on_key = {
            let this = cx.entity().downgrade();
            Rc::new(move |event: &gpui::KeyDownEvent, window: &mut gpui::Window, app: &mut gpui::App| {
                let _ = this.update(app, |workspace, cx| {
                    let enter = event.keystroke.key == "enter"
                        && (event.keystroke.modifiers.control || event.keystroke.modifiers.platform);
                    if workspace.commit_message.handle_key(event, cx) {
                        cx.notify();
                    } else if enter {
                        workspace.commit_staged(false, cx);
                    } else {
                        workspace.commit_message.focus.focus(window, cx);
                    }
                });
            })
        };
        source_control::panel(
            self.source_open,
            branch,
            &self.commit_message,
            rows,
            self.changes_loading,
            self.changes_more,
            click(Self::toggle_source),
            click(Self::stage_all),
            click(Self::refresh_changes),
            click(Self::toggle_changes_more),
            click(Self::commit_now),
            click(Self::toggle_changes_more),
            click(Self::unstage_all),
            click(Self::discard_all_changes),
            click(Self::stash_changes),
            on_open,
            {
                let this = cx.entity().downgrade();
                Rc::new(move |path: &str, _window: &mut Window, app: &mut gpui::App| {
                    let path = path.to_string();
                    let _ = this.update(app, |workspace, cx| {
                        workspace.changes_more = false;
                        workspace.spawn_op(GitCommand::Stage(vec![path]), cx);
                    });
                })
            },
            {
                let this = cx.entity().downgrade();
                Rc::new(move |path: &str, _window: &mut Window, app: &mut gpui::App| {
                    let path = path.to_string();
                    let _ = this.update(app, |workspace, cx| {
                        workspace.changes_more = false;
                        workspace.spawn_op(GitCommand::Unstage(vec![path]), cx);
                    });
                })
            },
            on_key,
        )
    }

    fn source_rows(&self) -> Vec<source_control::ChangeRow> {
        self.changes
            .iter()
            .map(|entry| {
                let (name, dir) = explorer::split_path(&entry.path);
                let (mark, color) = Self::status_mark(&entry.kinds);
                let lang = entry
                    .path
                    .rsplit('.')
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(4)
                    .collect::<String>()
                    .to_uppercase();
                source_control::ChangeRow {
                    path: entry.path.clone(),
                    name,
                    dir,
                    lang: if lang.is_empty() { "FILE".into() } else { lang },
                    mark,
                    color,
                    staged_only: !entry.kinds.iter().any(|kind| {
                        matches!(
                            kind,
                            crate::core::FileStatusKind::WorktreeNew
                                | crate::core::FileStatusKind::WorktreeModified
                                | crate::core::FileStatusKind::WorktreeDeleted
                                | crate::core::FileStatusKind::WorktreeRenamed
                                | crate::core::FileStatusKind::WorktreeTypechange
                                | crate::core::FileStatusKind::Conflicted
                        )
                    }),
                }
            })
            .collect()
    }

    fn commit_now(&mut self, cx: &mut Context<Self>) {
        self.changes_more = false;
        self.commit_staged(false, cx);
    }

    fn stage_all(&mut self, cx: &mut Context<Self>) {
        self.changes_more = false;
        self.spawn_op(GitCommand::StageAll, cx);
    }

    fn unstage_all(&mut self, cx: &mut Context<Self>) {
        self.changes_more = false;
        self.spawn_op(GitCommand::UnstageAll, cx);
    }

    fn stash_changes(&mut self, cx: &mut Context<Self>) {
        self.changes_more = false;
        self.spawn_op(
            GitCommand::Stash {
                message: self.commit_message.value.clone(),
            },
            cx,
        );
    }

    fn discard_all_changes(&mut self, cx: &mut Context<Self>) {
        self.changes_more = false;
        self.ask(
            "Discard all",
            "Discard all uncommitted changes?",
            "Discard",
            PromptKind::Confirm {
                warning: String::new(),
                command: GitCommand::DiscardAll,
            },
            cx,
        );
    }

    fn toggle_source(&mut self, cx: &mut Context<Self>) {
        self.source_open = !self.source_open;
        self.changes_more = false;
        cx.notify();
    }

    fn toggle_changes_more(&mut self, cx: &mut Context<Self>) {
        self.changes_more = !self.changes_more;
        cx.notify();
    }

    fn refresh_changes(&mut self, cx: &mut Context<Self>) {
        self.changes_more = false;
        self.changes_ticket = self.changes_ticket.wrapping_add(1);
        self.changes_loading = true;
        self.spawn_changes();
        cx.notify();
    }

    fn change_files(&self) -> Vec<crate::ui::explorer::ExplorerFile> {
        self.changes
            .iter()
            .map(|entry| {
                let (name, dir) = explorer::split_path(&entry.path);
                let (mark, color) = Self::status_mark(&entry.kinds);
                crate::ui::explorer::ExplorerFile {
                    path: entry.path.clone(),
                    name,
                    dir,
                    mark,
                    color,
                }
            })
            .collect()
    }

    fn status_mark(kinds: &[crate::core::FileStatusKind]) -> (&'static str, u32) {
    use crate::core::FileStatusKind::*;
    if kinds.iter().any(|kind| matches!(kind, Conflicted)) {
        ("!", 0xf14c4c)
    } else if kinds.iter().any(|kind| matches!(kind, WorktreeNew)) {
        ("?", 0x73c991)
    } else if kinds.iter().any(|kind| matches!(kind, IndexNew)) {
        ("A", 0x73c991)
    } else if kinds.iter().any(|kind| matches!(kind, IndexDeleted | WorktreeDeleted)) {
        ("D", 0xf14c4c)
    } else {
        ("M", 0xd7ba7d)
    }
}

    fn apply_content_search(
        &mut self,
        ticket: u64,
        hits: Vec<crate::core::ContentHit>,
        cx: &mut Context<Self>,
    ) {
        let Some(global) = self.global.as_mut() else {
            return;
        };
        if ticket != global.ticket {
            return;
        }
        let count = hits.len();
        global.hits = hits;
        global.searching = false;
        global.selected = global.selected.min(count.saturating_sub(1));
        cx.notify();
    }

    fn publish_rows(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot.as_ref() else {
            self.visible.clear();
            let message = self
                .load_error
                .clone()
                .unwrap_or_else(|| "Loading…".to_string());
            self.graph.update(cx, |graph, cx| {
                graph.set_loading(true, message);
                graph.set_rows(Vec::new(), 0);
                cx.notify();
            });
            self.open_oid = None;
            self.inspector = InspectorModel::Empty;
            return;
        };
        let snapshot = match snapshot {
            snapshot => snapshot.clone(),
        };
        self.row_ticket = self.row_ticket.wrapping_add(1);
        let ticket = self.row_ticket;
        let query = self.query.clone();
        let author = self.author_filter.clone();
        let now = unix_now();
        let tx = self.row_tx.clone();
        let _ = std::thread::Builder::new().name("cyanox-rows".into()).spawn(move || {
            let (visible, rows, lane_count) = rows_from(snapshot.as_ref(), &query, &author, now);
            let _ = tx.send(RowBatch {
                ticket,
                visible,
                rows,
                lane_count,
            });
        });
        let _ = cx;
    }

    fn apply_rows(&mut self, batch: RowBatch, cx: &mut Context<Self>) {
        if batch.ticket != self.row_ticket {
            return;
        }
        self.visible = batch.visible;
        let selected = self.graph.update(cx, |graph, cx| {
            graph.set_loading(false, "");
            graph.set_rows(batch.rows, batch.lane_count);
            let selected = graph.selected_index();
            cx.notify();
            selected
        });
        self.follow_selection(selected, cx);
    }

    fn follow_selection(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        match index {
            Some(index) => self.open_commit(index, false, cx),
            None => {
                self.open_oid = None;
                self.inspector = InspectorModel::Empty;
            }
        }
    }

    fn open_commit(&mut self, index: usize, refresh: bool, cx: &mut Context<Self>) {
        let Some(commit) = self.visible.get(index) else {
            return;
        };
        if !refresh && self.open_oid == Some(commit.id) && !self.files_failed() {
            return;
        }
        if refresh && self.files_in_flight(commit.id) {
            return;
        }
        let oid = commit.id;
        self.explorer_folders = false;
        self.compare = None;
        let details = CommitDetails {
            summary: commit.summary.clone(),
            author: author_line(&commit.author_name, &commit.author_email),
            relative_time: commit.relative_time.clone(),
            short_hash: commit.short_hash.clone(),
            message: if commit.message.is_empty() {
                commit.summary.clone()
            } else {
                commit.message.clone()
            },
            files: FileList::Loading,
        };
        self.open_oid = Some(oid);
        self.file_ticket = self.file_ticket.wrapping_add(1);
        let file_ticket = self.file_ticket;
        self.inspector = InspectorModel::Commit(details);
        self.spawn_files(oid, file_ticket);
        cx.notify();
    }

    fn files_failed(&self) -> bool {
        matches!(
            self.inspector,
            InspectorModel::Commit(ref details) if matches!(details.files, FileList::Failed(_))
        )
    }

    fn files_in_flight(&self, oid: Oid) -> bool {
        self.open_oid == Some(oid)
            && matches!(
                self.inspector,
                InspectorModel::Commit(ref details) if matches!(details.files, FileList::Loading)
            )
    }

    fn spawn_files(&self, oid: Oid, ticket: u64) {
        let path = self.repo_path();
        let tx = self.tx.clone();
        let report = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("cyanox-files".into())
            .spawn(move || {
                let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    commit_files(&path, oid).map_err(|err| err.to_string())
                }));
                let result = match loaded {
                    Ok(inner) => inner,
                    Err(_) => Err("git worker panicked".to_string()),
                };
                let _ = tx.send(WorkerEvent::Files {
                    ticket,
                    oid,
                    result,
                });
            });
        if spawned.is_err() {
            let _ = report.send(WorkerEvent::Files {
                ticket,
                oid,
                result: Err("failed to start git worker".to_string()),
            });
        }
    }

    fn load_tip(&mut self, name: String, cx: &mut Context<Self>) {
        let changed = self.tip.as_deref() != Some(name.as_str());
        self.tip = Some(name);
        self.ticket = self.ticket.wrapping_add(1);
        self.have_full = false;
        self.loading = true;
        self.load_error = None;
        if changed {
            self.snapshot = None;
            self.visible.clear();
            self.open_oid = None;
            self.inspector = InspectorModel::Empty;
            self.graph.update(cx, |graph, cx| {
                graph.set_loading(true, "Loading…");
                graph.set_rows(Vec::new(), 0);
                cx.notify();
            });
        }
        self.spawn_loads();
        cx.notify();
    }

    fn repo_path(&self) -> PathBuf {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.path.clone())
            .unwrap_or_else(|| self.path.clone())
    }

    fn shown_path(&self) -> &Path {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.path.as_path())
            .unwrap_or(self.path.as_path())
    }

    fn branch_label(&self) -> String {
        if let Some(tip) = &self.tip {
            return tip.clone();
        }
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.head_name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "HEAD".to_string())
    }

    fn status_right(&self) -> String {
        if self.snapshot.is_none() {
            return self
                .load_error
                .clone()
                .unwrap_or_else(|| "Loading…".to_string());
        }
        let count = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.commits.len())
            .unwrap_or(0);
        if self.loading && count == 0 {
            "Loading…".to_string()
        } else if let Some(err) = &self.load_error {
            format!("{count} commits — {err}")
        } else if !self.notice.is_empty() {
            format!("{count} commits — {}", self.notice)
        } else {
            format!("{count} commits")
        }
    }

    fn open_folder(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Repository".into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = match receiver.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = picked else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.switch_repo(path, cx));
        })
        .detach();
    }

    fn switch_repo(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.path = path;
        self.tip = None;
        self.snapshot = None;
        self.have_full = false;
        self.loading = true;
        self.load_error = None;
        self.menu = None;
        self.finder = None;
        self.global = None;
        self.global_focus = false;
        self.index = crate::core::NameIndex::default();
        self.index_ready = false;
        self.index_gen = self.index_gen.wrapping_add(1);
        self.tree.clear();
        self.notice = format!("Opening {}", self.path.display());
        self.ticket = self.ticket.wrapping_add(1);
        self.graph.update(cx, |graph, cx| {
            graph.set_loading(true, "Opening repository…");
            graph.set_rows(Vec::new(), 0);
            cx.notify();
        });
        self.spawn_loads();
        cx.notify();
    }

    fn open_commit_menu(&mut self, index: usize, x: f32, y: f32, cx: &mut Context<Self>) {
        let Some(commit) = self.visible.get(index) else {
            return;
        };
        let oid = commit.id;
        let short = commit.short_hash.clone();
        let full = oid.to_string();
        let subject = commit.summary.clone();
        let message = if commit.message.is_empty() {
            subject.clone()
        } else {
            commit.message.clone()
        };
        self.menu = Some(PopupMenu {
            x,
            y,
            title: short.clone(),
            actions: commit_actions(oid, short, full, subject, message),
        });
        cx.notify();
    }

    fn open_side_menu(&mut self, target: SideTarget, x: f32, y: f32, cx: &mut Context<Self>) {
        let (title, actions) = match target {
            SideTarget::Branch(name) => {
                let title = name.clone();
                let tip = self.snapshot.as_ref().and_then(|snapshot| {
                    snapshot
                        .branches
                        .iter()
                        .find(|branch| !branch.is_remote && branch.name == name)
                        .map(|branch| branch.target)
                });
                let mut actions = vec![
                    MenuAction::Run(GitCommand::Fetch),
                    MenuAction::Run(GitCommand::Pull),
                    MenuAction::Run(GitCommand::Push),
                    MenuAction::Run(GitCommand::CheckoutBranch(name.clone())),
                    MenuAction::Run(GitCommand::Merge(name.clone())),
                    MenuAction::Run(GitCommand::RebaseOnto(name.clone())),
                    MenuAction::Prompt(PromptKind::Rename { from: name.clone() }),
                ];
                if let Some(from) = tip {
                    actions.push(MenuAction::Prompt(PromptKind::NewBranch {
                        from,
                        checkout: false,
                        here: true,
                    }));
                }
                actions.push(MenuAction::Prompt(PromptKind::Confirm {
                    warning: format!(
                        "Delete branch {name} if it is fully merged? This does not delete commits."
                    ),
                    command: GitCommand::DeleteBranch {
                        name: name.clone(),
                        force: false,
                    },
                }));
                actions.push(MenuAction::Prompt(PromptKind::Confirm {
                    warning: format!("Delete branch {name}? This does not delete commits."),
                    command: GitCommand::DeleteBranch { name, force: true },
                }));
                (title, actions)
            }
            SideTarget::Remote(name) => (
                name.clone(),
                vec![
                    MenuAction::Run(GitCommand::Merge(name.clone())),
                    MenuAction::Run(GitCommand::RebaseOnto(name)),
                ],
            ),
            SideTarget::Tag(name) => {
                let oid = self.snapshot.as_ref().and_then(|snapshot| {
                    snapshot
                        .tags
                        .iter()
                        .find(|tag| tag.name == name)
                        .map(|tag| tag.target)
                });
                let mut actions = Vec::new();
                if let Some(oid) = oid {
                    actions.push(MenuAction::Run(GitCommand::CheckoutCommit(oid)));
                }
                actions.push(MenuAction::Prompt(PromptKind::Confirm {
                    warning: format!("Delete tag {name}?"),
                    command: GitCommand::DeleteTag(name.clone()),
                }));
                (name, actions)
            }
            SideTarget::Stash(index) => (
                format!("stash@{{{index}}}"),
                vec![
                    MenuAction::Run(GitCommand::StashApply(index)),
                    MenuAction::Run(GitCommand::StashPop(index)),
                    MenuAction::Prompt(PromptKind::Confirm {
                        warning: format!("Drop stash@{{{index}}}?"),
                        command: GitCommand::StashDrop(index),
                    }),
                ],
            ),
            SideTarget::Change(path) => (
                path.clone(),
                vec![
                    MenuAction::Copy(path.clone()),
                    MenuAction::Run(GitCommand::Stage(vec![path.clone()])),
                    MenuAction::Run(GitCommand::Unstage(vec![path.clone()])),
                    MenuAction::Prompt(PromptKind::Confirm {
                        warning: format!("Discard uncommitted changes in {path}?"),
                        command: GitCommand::Discard(vec![path]),
                    }),
                    MenuAction::Run(GitCommand::StageAll),
                    MenuAction::Run(GitCommand::UnstageAll),
                    MenuAction::Prompt(PromptKind::Confirm {
                        warning: "Discard all uncommitted changes? This cannot be undone.".into(),
                        command: GitCommand::DiscardAll,
                    }),
                ],
            ),
        };
        self.menu = Some(PopupMenu { x, y, title, actions });
        cx.notify();
    }

    fn inspector_action(&mut self, action: InspectorAction, cx: &mut Context<Self>) {
        let Some(commit) = self
            .open_oid
            .and_then(|oid| self.visible.iter().find(|item| item.id == oid).cloned())
        else {
            self.notice = "Select a commit first".into();
            cx.notify();
            return;
        };
        match action {
            InspectorAction::CopyHash => self.copy_text(commit.short_hash, cx),
            InspectorAction::CopyFull => self.copy_text(commit.id.to_string(), cx),
            InspectorAction::CopyMessage => {
                let text = if commit.message.is_empty() {
                    commit.summary
                } else {
                    commit.message
                };
                self.copy_text(text, cx);
            }
            InspectorAction::Checkout => {
                self.spawn_op(GitCommand::CheckoutCommit(commit.id), cx);
            }
            InspectorAction::NewBranch => self.ask(
                "New branch",
                "Branch name",
                "Create",
                PromptKind::NewBranch {
                    from: commit.id,
                    checkout: true,
                    here: false,
                },
                cx,
            ),
            InspectorAction::RebaseOnto => {
                self.spawn_op(GitCommand::RebaseOnto(commit.id.to_string()), cx);
            }
            InspectorAction::CherryPick => self.spawn_op(GitCommand::CherryPick(commit.id), cx),
            InspectorAction::Revert => self.spawn_op(GitCommand::Revert(commit.id), cx),
        }
    }

    fn copy_text(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.notice = format!("Copied {text}");
        self.menu = None;
        cx.notify();
    }

    fn ask(
        &mut self,
        title: impl Into<String>,
        hint: impl Into<String>,
        confirm: impl Into<String>,
        kind: PromptKind,
        cx: &mut Context<Self>,
    ) {
        self.prompt = Some(NamePrompt {
            title: title.into(),
            hint: hint.into(),
            input: LineInput::new(cx),
            kind,
            confirm: confirm.into(),
        });
        self.menu = None;
        cx.notify();
    }

    fn submit_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        let text = prompt.input.value.trim().to_string();
        match prompt.kind {
            PromptKind::NewBranch { from, checkout, .. } => {
                if text.is_empty() {
                    self.notice = "Branch name is empty".into();
                } else {
                    self.spawn_op(
                        GitCommand::CreateBranch {
                            name: text,
                            from,
                            checkout,
                        },
                        cx,
                    );
                }
            }
            PromptKind::Rename { from } => {
                if text.is_empty() {
                    self.notice = "New name is empty".into();
                } else {
                    self.spawn_op(
                        GitCommand::RenameBranch { from, to: text },
                        cx,
                    );
                }
            }
            PromptKind::Tag { target } => {
                if text.is_empty() {
                    self.notice = "Tag name is empty".into();
                } else {
                    self.spawn_op(
                        GitCommand::CreateTag {
                            name: text,
                            target,
                        },
                        cx,
                    );
                }
            }
            PromptKind::Compare { commit } => {
                if text.is_empty() {
                    self.notice = "Revision is empty".into();
                } else {
                    let label = format!("{text}..{}", commit.short());
                    self.spawn_compare(label, text, commit.to_hex(), cx);
                }
            }
            PromptKind::Confirm { command, .. } => self.spawn_op(command, cx),
        }
        cx.notify();
    }

    fn pick_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(action) = self
            .menu
            .as_ref()
            .and_then(|menu| menu.actions.get(index))
            .cloned()
        else {
            return;
        };
        self.menu = None;
        match action {
            MenuAction::Copy(text) | MenuAction::CopyHash(text) | MenuAction::CopyMessage(text) => {
                self.copy_text(text, cx)
            }
            MenuAction::Run(command) => self.spawn_op(command, cx),
            MenuAction::Prompt(PromptKind::Confirm { warning, command }) => {
                self.ask("Confirm", warning, "Confirm", PromptKind::Confirm { warning: String::new(), command }, cx);
            }
            MenuAction::Prompt(kind) => {
                let (title, hint, confirm) = match &kind {
                    PromptKind::NewBranch { .. } => ("Create Branch", "Branch name", "Create"),
                    PromptKind::Rename { .. } => ("Rename branch", "New name", "Rename"),
                    PromptKind::Tag { .. } => ("Create Tag", "Tag name", "Tag"),
                    PromptKind::Compare { .. } => ("Compare with", "Branch, tag, or hash", "Compare"),
                    PromptKind::Confirm { .. } => ("Confirm", "", "Confirm"),
                };
                self.ask(title, hint, confirm, kind, cx);
            }
            MenuAction::OpenChanges(oid) => self.open_changes(oid, cx),
            MenuAction::CompareRemote(oid) => self.compare_remote(oid, cx),
            MenuAction::CompareMergeBase(oid) => self.compare_merge_base(oid, cx),
            MenuAction::ComparePrompt(oid) => self.ask(
                "Compare with",
                "Branch, tag, or hash",
                "Compare",
                PromptKind::Compare { commit: oid },
                cx,
            ),
            MenuAction::Rebase(oid) => self.begin_rebase(oid, cx),
        }
    }

    fn spawn_op(&mut self, command: GitCommand, cx: &mut Context<Self>) {
        self.op_ticket = self.op_ticket.wrapping_add(1);
        let ticket = self.op_ticket;
        let path = self.repo_path();
        let tx = self.tx.clone();
        self.notice = "Working…".into();
        self.menu = None;
        let spawned = std::thread::Builder::new().name("cyanox-op".into()).spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                execute(&path, &command).map_err(|err| err.to_string())
            }));
            let result = match result {
                Ok(inner) => inner,
                Err(_) => Err("git command panicked".into()),
            };
            let _ = tx.send(WorkerEvent::Op { ticket, result });
        });
        if spawned.is_err() {
            self.notice = "failed to start git worker".into();
        }
        cx.notify();
    }

    fn apply_op(&mut self, ticket: u64, result: Result<String, String>, cx: &mut Context<Self>) {
        if ticket != self.op_ticket {
            return;
        }
        match result {
            Ok(message) => {
                self.notice = message;
                self.ticket = self.ticket.wrapping_add(1);
                self.have_full = false;
                self.loading = true;
                self.spawn_loads();
            }
            Err(err) => self.notice = err,
        }
        cx.notify();
    }

    fn click(
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Box<dyn Fn(&mut Window, &mut gpui::App) + 'static> {
        let this = cx.entity().downgrade();
        Box::new(move |_window, app| {
            let _ = this.update(app, |this, cx| action(this, cx));
        })
    }

    fn commit_staged(&mut self, amend: bool, cx: &mut Context<Self>) {
        let message = self.commit_message.value.trim().to_string();
        if message.is_empty() {
            self.notice = "Type a commit message first".into();
            cx.notify();
            return;
        }
        self.spawn_op(GitCommand::Commit { message, amend }, cx);
    }

    fn command_bar(&self, cx: &mut Context<Self>) -> gpui::Div {
        let has_commit = self.open_oid.is_some();
        let has_repo = self.snapshot.is_some();
        let message = self.commit_message.value.clone();
        div()
            .h(px(32.))
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .bg(rgb(0x2d2d2d))
            .border_b_1()
            .border_color(theme::border())
            .child(commands::toolbar_button(
                "open-folder",
                "Open Folder",
                true,
                Self::click(cx, |this, cx| this.open_folder(cx)),
            ))
            .child(commands::toolbar_button(
                "copy-sha",
                "Copy hash",
                has_commit,
                Self::click(cx, |this, cx| this.inspector_action(InspectorAction::CopyHash, cx)),
            ))
            .child(commands::toolbar_button(
                "copy-message",
                "Copy message",
                has_commit,
                Self::click(cx, |this, cx| {
                    this.inspector_action(InspectorAction::CopyMessage, cx)
                }),
            ))
            .child(commands::toolbar_button(
                "rebase-onto",
                "Rebase onto",
                has_commit,
                Self::click(cx, |this, cx| {
                    this.inspector_action(InspectorAction::RebaseOnto, cx)
                }),
            ))
            .child(commands::toolbar_button(
                "stage-all",
                "Stage all",
                has_repo,
                Self::click(cx, |this, cx| this.spawn_op(GitCommand::StageAll, cx)),
            ))
            .child(
                crate::ui::line_input::line_field("commit-message", &self.commit_message, "Commit message", 220.)
                    .on_key_down({
                        let this = cx.entity().downgrade();
                        move |event: &gpui::KeyDownEvent, window, app| {
                            let _ = this.update(app, |this, cx| {
                                if this.commit_message.handle_key(event, cx) {
                                    cx.notify();
                                } else if event.keystroke.key == "enter" {
                                    this.commit_staged(false, cx);
                                } else {
                                    this.commit_message.focus.focus(window, cx);
                                }
                            });
                        }
                    }),
            )
            .child(commands::toolbar_button(
                "commit",
                if message.is_empty() {
                    "Commit"
                } else {
                    "Commit staged"
                },
                has_repo,
                Self::click(cx, |this, cx| this.commit_staged(false, cx)),
            ))
            .child(commands::toolbar_button(
                "stash",
                "Stash",
                has_repo,
                Self::click(cx, |this, cx| {
                    this.spawn_op(
                        GitCommand::Stash {
                            message: this.commit_message.value.clone(),
                        },
                        cx,
                    )
                }),
            ))
            .child(commands::toolbar_button(
                "fetch",
                "Fetch",
                has_repo,
                Self::click(cx, |this, cx| this.spawn_op(GitCommand::Fetch, cx)),
            ))
            .child(commands::toolbar_button(
                "pull",
                "Pull",
                has_repo,
                Self::click(cx, |this, cx| this.spawn_op(GitCommand::Pull, cx)),
            ))
            .child(commands::toolbar_button(
                "push",
                "Push",
                has_repo,
                Self::click(cx, |this, cx| this.spawn_op(GitCommand::Push, cx)),
            ))
    }

    fn menu_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let menu = self.menu.as_ref()?;
        let rows = menu
            .actions
            .iter()
            .map(|action| MenuRow {
                label: action_label(action),
                danger: action_is_danger(action),
            })
            .collect();
        let on_pick = {
            let this = cx.entity().downgrade();
            Rc::new(move |index: usize, _window: &mut Window, app: &mut gpui::App| {
                let _ = this.update(app, |workspace, cx| workspace.pick_menu(index, cx));
            })
        };
        let on_dismiss = {
            let this = cx.entity().downgrade();
            Rc::new(move |_window: &mut Window, app: &mut gpui::App| {
                let _ = this.update(app, |workspace, cx| {
                    workspace.menu = None;
                    cx.notify();
                });
            })
        };
        Some(commands::menu_layer(
            menu.x,
            menu.y,
            menu.title.clone(),
            rows,
            on_pick,
            on_dismiss,
        ))
    }

    fn prompt_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let prompt = self.prompt.as_ref()?;
        let show_input = !matches!(prompt.kind, PromptKind::Confirm { .. });
        let card = commands::prompt_card(
            prompt.title.clone(),
            prompt.hint.clone(),
            show_input.then_some(&prompt.input),
            prompt.confirm.clone(),
            Self::click(cx, |this, cx| this.submit_prompt(cx)),
            Self::click(cx, |this, cx| {
                this.prompt = None;
                cx.notify();
            }),
            Some(Box::new({
                let this = cx.entity().downgrade();
                move |event: &gpui::KeyDownEvent, window, app| {
                    let _ = this.update(app, |this, cx| {
                        let Some(prompt) = this.prompt.as_mut() else {
                            return;
                        };
                        if prompt.input.handle_key(event, cx) {
                            cx.notify();
                        } else if event.keystroke.key == "enter" {
                            this.submit_prompt(cx);
                        } else if event.keystroke.key == "escape" {
                            this.prompt = None;
                            cx.notify();
                        } else {
                            prompt.input.focus.focus(window, cx);
                        }
                    });
                }
            })),
        );
        Some(commands::prompt_layer(card))
    }

    fn open_changes(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let Some(index) = self.visible.iter().position(|commit| commit.id == oid) else {
            self.notice = "Commit is not in the loaded graph".into();
            cx.notify();
            return;
        };
        self.open_commit(index, true, cx);
    }

    fn compare_remote(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let path = self.repo_path();
        let new_rev = oid.to_hex();
        let short = oid.short();
        self.compare_ticket = self.compare_ticket.wrapping_add(1);
        let ticket = self.compare_ticket;
        let tx = self.tx.clone();
        self.notice = "Comparing with remote…".into();
        let _ = std::thread::Builder::new().name("cyanox-compare".into()).spawn(move || {
            let result: Result<_, crate::core::repo::RepoError> = (|| {
                let old = crate::core::upstream_spec(&path)?.ok_or_else(|| {
                    crate::core::repo::RepoError::NotFound("no upstream branch".into())
                })?;
                let files = crate::core::diff_specs(&path, &old, &new_rev)?;
                Ok((old, files))
            })();
            let (label, result) = match result {
                Ok((old, files)) => (format!("{old}..{short}"), Ok(files)),
                Err(err) => (format!("remote..{short}"), Err(err.to_string())),
            };
            let _ = tx.send(WorkerEvent::Compared {
                ticket,
                label,
                new_rev,
                result,
            });
        });
        cx.notify();
    }

    fn compare_merge_base(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let new_rev = oid.to_hex();
        let short = oid.short();
        self.spawn_compare_job(format!("merge-base..{short}"), new_rev, cx, move |path, new_rev| {
            let base = crate::core::merge_base_spec(&path, "HEAD", &new_rev)?;
            let files = crate::core::diff_specs(&path, &base, &new_rev)?;
            Ok((format!("{base}..{short}"), files))
        });
    }

    fn spawn_compare(&mut self, label: String, old_spec: String, new_rev: String, cx: &mut Context<Self>) {
        self.spawn_compare_job(label, new_rev, cx, move |path, new_rev| {
            let files = crate::core::diff_specs(&path, &old_spec, &new_rev)?;
            Ok((format!("{old_spec}..{}", &new_rev[..new_rev.len().min(7)]), files))
        });
    }

    fn spawn_compare_job(
        &mut self,
        fallback: String,
        new_rev: String,
        cx: &mut Context<Self>,
        job: impl FnOnce(PathBuf, String) -> Result<(String, Vec<crate::core::FileDiff>), crate::core::repo::RepoError>
            + Send
            + 'static,
    ) {
        let path = self.repo_path();
        self.compare_ticket = self.compare_ticket.wrapping_add(1);
        let ticket = self.compare_ticket;
        let tx = self.tx.clone();
        self.notice = "Comparing…".into();
        let _ = std::thread::Builder::new().name("cyanox-compare".into()).spawn(move || {
            let (label, result) = match job(path, new_rev.clone()) {
                Ok((label, files)) => (label, Ok(files)),
                Err(err) => (fallback, Err(err.to_string())),
            };
            let _ = tx.send(WorkerEvent::Compared {
                ticket,
                label,
                new_rev,
                result,
            });
        });
        cx.notify();
    }

    fn apply_compared(
        &mut self,
        ticket: u64,
        label: String,
        new_rev: String,
        result: Result<Vec<crate::core::FileDiff>, String>,
        cx: &mut Context<Self>,
    ) {
        if ticket != self.compare_ticket {
            return;
        }
        match result {
            Ok(files) => {
                let first = files.first().map(|file| file.path.clone());
                self.notice = format!("{label} · {} files", files.len());
                self.compare = Some(CompareSet {
                    label,
                    new_rev,
                    files,
                });
                self.explorer_folders = false;
                if let Some(path) = first {
                    self.open_compare_file(path, cx);
                }
            }
            Err(err) => self.notice = err,
        }
        cx.notify();
    }

    fn open_from_explorer(&mut self, path: String, cx: &mut Context<Self>) {
        if self.view_changes {
            self.open_editor_file(path, true, cx);
            return;
        }
        let viewing_code = self.explorer_folders || self.editor.read(cx).show_code;
        if !viewing_code && !self.explorer_folders && self.compare.is_some() {
            self.open_compare_file(path, cx);
            return;
        }
        let worktree = self.explorer_folders || self.open_oid.is_none();
        if viewing_code {
            self.open_source(path, worktree, cx);
            return;
        }
        self.open_editor_file(path, worktree, cx);
    }

    fn open_source(&mut self, path: String, worktree: bool, cx: &mut Context<Self>) {
        self.remember(&path);
        self.editor_open = true;
        self.editor_ticket = self.editor_ticket.wrapping_add(1);
        let ticket = self.editor_ticket;
        let repo = self.repo_path();
        let at = if worktree { None } else { self.open_oid };
        let tx = self.tx.clone();
        self.notice = format!("Opening {path}");
        let _ = std::thread::Builder::new().name("cyanox-source".into()).spawn(move || {
            let text = crate::core::read_text(&repo, &path, at, worktree).unwrap_or_default();
            let opened = crate::core::OpenedFile {
                path,
                text,
                readonly: !worktree,
                worktree,
                diff: None,
                blame: Vec::new(),
            };
            let _ = tx.send(WorkerEvent::Opened {
                ticket,
                result: Ok(opened),
            });
        });
        cx.notify();
    }

    fn open_compare_file(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(diff) = self
            .compare
            .as_ref()
            .and_then(|compare| compare.files.iter().find(|file| file.path == path).cloned())
        else {
            return;
        };
        let rev = self
            .compare
            .as_ref()
            .map(|compare| compare.new_rev.clone())
            .unwrap_or_default();
        self.editor_open = true;
        self.editor_ticket = self.editor_ticket.wrapping_add(1);
        let ticket = self.editor_ticket;
        let repo = self.repo_path();
        let tx = self.tx.clone();
        let _ = std::thread::Builder::new().name("cyanox-compare-file".into()).spawn(move || {
            let text = crate::core::blob_at(&repo, &rev, &path).unwrap_or_default();
            let opened = crate::core::OpenedFile {
                path,
                text,
                readonly: true,
                worktree: false,
                diff: Some(diff),
                blame: Vec::new(),
            };
            let _ = tx.send(WorkerEvent::Opened {
                ticket,
                result: Ok(opened),
            });
        });
        cx.notify();
    }

    fn spawn_tree(&self, root: PathBuf) {
        let tx = self.tx.clone();
        let _ = std::thread::Builder::new().name("cyanox-tree".into()).spawn(move || {
            let result = crate::core::read_worktree(&root).map_err(|err| err.to_string());
            let _ = tx.send(WorkerEvent::Tree { result });
        });
    }

    fn spawn_index(&self, root: PathBuf) {
        let tx = self.tx.clone();
        let generation = self.index_gen;
        let _ = std::thread::Builder::new().name("cyanox-index".into()).spawn(move || {
            let result = crate::core::index_paths(&root)
                .map(crate::core::NameIndex::build)
                .map_err(|err| err.to_string());
            let _ = tx.send(WorkerEvent::Index { generation, result });
        });
    }

    fn spawn_dir(&self, relative: String) {
        let root = self.repo_path();
        let tx = self.tx.clone();
        let _ = std::thread::Builder::new().name("cyanox-dir".into()).spawn(move || {
            let result = crate::core::list_dir(&root, &relative).map_err(|err| err.to_string());
            let _ = tx.send(WorkerEvent::Dir {
                path: relative,
                result,
            });
        });
    }

    fn toggle_dir(cx: &mut Context<Self>) -> crate::ui::sidebar::ToggleDir {
        let this = cx.entity().downgrade();
        Rc::new(move |path, _window, app| {
            let path = path.to_string();
            let _ = this.update(app, |workspace, cx| {
                if workspace.expanded.contains(&path) {
                    workspace.expanded.remove(&path);
                } else {
                    workspace.expanded.insert(path.clone());
                    if crate::core::dir_unloaded(&workspace.tree, &path) {
                        workspace.spawn_dir(path);
                    }
                }
                cx.notify();
            });
        })
    }

    fn open_finder(&mut self, cx: &mut Context<Self>) {
        if self.finder.is_none() {
            self.finder = Some(Finder {
                input: LineInput::new(cx),
                selected: 0,
                hits: Vec::new(),
            });
        }
        self.finder_focus = true;
        self.global = None;
        self.global_focus = false;
        self.refresh_hits();
        cx.notify();
    }

    fn open_global(&mut self, cx: &mut Context<Self>) {
        if self.global.is_none() {
            self.global = Some(GlobalSearch {
                input: LineInput::new(cx),
                selected: 0,
                hits: Vec::new(),
                searching: false,
                ticket: 0,
            });
        }
        self.global_focus = true;
        self.finder = None;
        self.finder_focus = false;
        self.refresh_content_search();
        cx.notify();
    }

    fn refresh_hits(&mut self) {
        let Some(finder) = self.finder.as_ref() else {
            return;
        };
        let (query, _line) = crate::core::split_goto(&finder.input.value);
        let query = query.to_string();
        let hits = self.index.search(&query, &self.recent, 30);
        let Some(finder) = self.finder.as_mut() else {
            return;
        };
        finder.selected = finder.selected.min(hits.len().saturating_sub(1));
        finder.hits = hits;
    }

    fn refresh_content_search(&mut self) {
        if self.global.is_none() {
            return;
        }
        self.content_ticket = self.content_ticket.wrapping_add(1);
        let ticket = self.content_ticket;
        let query = self
            .global
            .as_ref()
            .map(|global| global.input.value.clone())
            .unwrap_or_default();
        if let Some(global) = self.global.as_mut() {
            global.ticket = ticket;
            global.searching = true;
        }
        let root = self.repo_path();
        let paths = self.index.paths();
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("cyanox-search".into())
            .spawn(move || {
                let hits = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::core::search_contents(&root, &paths, &query, 40)
                }))
                .unwrap_or_default();
                let _ = tx.send(WorkerEvent::ContentSearch { ticket, hits });
            });
        if spawned.is_err() {
            if let Some(global) = self.global.as_mut() {
                if global.ticket == ticket {
                    global.searching = false;
                }
            }
        }
    }

    fn open_hit(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(path) = self
            .finder
            .as_ref()
            .and_then(|finder| finder.hits.get(index).map(|hit| hit.path.clone()))
        else {
            return;
        };
        let line = self
            .finder
            .as_ref()
            .and_then(|finder| crate::core::split_goto(&finder.input.value).1);
        self.pending_line = line;
        self.remember(&path);
        self.finder = None;
        self.explorer_folders = true;
        self.open_editor_file(path, true, cx);
    }

    fn open_content_hit(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((path, line)) = self.global.as_ref().and_then(|global| {
            global
                .hits
                .get(index)
                .map(|hit| (hit.path.clone(), hit.line))
        }) else {
            return;
        };
        self.pending_line = Some(line);
        self.remember(&path);
        self.global = None;
        self.global_focus = false;
        self.explorer_folders = true;
        self.open_editor_file(path, true, cx);
    }

    fn remember(&mut self, path: &str) {
        self.recent.retain(|item| item != path);
        self.recent.insert(0, path.to_string());
        self.recent.truncate(12);
    }

    fn finder_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let finder = self.finder.as_ref()?;
        let this = cx.entity().downgrade();
        let on_pick = Rc::new(move |index: usize, _window: &mut Window, app: &mut gpui::App| {
            let _ = this.update(app, |workspace, cx| workspace.open_hit(index, cx));
        });
        let this = cx.entity().downgrade();
        let on_dismiss = Rc::new(move |_window: &mut Window, app: &mut gpui::App| {
            let _ = this.update(app, |workspace, cx| {
                workspace.finder = None;
                cx.notify();
            });
        });
        let this = cx.entity().downgrade();
        let on_key = Rc::new(move |event: &gpui::KeyDownEvent, window: &mut Window, app: &mut gpui::App| {
            let _ = this.update(app, |workspace, cx| {
                let Some(finder) = workspace.finder.as_mut() else {
                    return;
                };
                finder.input.focus.focus(window, cx);
                let key = event.keystroke.key.as_str();
                if key == "escape" {
                    workspace.finder = None;
                    cx.notify();
                    return;
                }
                if key == "down" {
                    if let Some(finder) = workspace.finder.as_mut() {
                        if finder.selected + 1 < finder.hits.len() {
                            finder.selected += 1;
                        }
                    }
                    cx.notify();
                    return;
                }
                if key == "up" {
                    if let Some(finder) = workspace.finder.as_mut() {
                        finder.selected = finder.selected.saturating_sub(1);
                    }
                    cx.notify();
                    return;
                }
                if key == "enter" {
                    let index = workspace.finder.as_ref().map(|finder| finder.selected).unwrap_or(0);
                    workspace.open_hit(index, cx);
                    return;
                }
                if workspace
                    .finder
                    .as_mut()
                    .is_some_and(|finder| finder.input.handle_key(event, cx))
                {
                    workspace.refresh_hits();
                }
                cx.notify();
            });
        });
        Some(crate::ui::quick_open::picker(
            &finder.input,
            &finder.hits,
            finder.selected,
            !self.index_ready,
            on_pick,
            on_dismiss,
            on_key,
        ))
    }

    fn global_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let global = self.global.as_ref()?;
        let this = cx.entity().downgrade();
        let on_pick = Rc::new(move |index: usize, _window: &mut Window, app: &mut gpui::App| {
            let _ = this.update(app, |workspace, cx| workspace.open_content_hit(index, cx));
        });
        let this = cx.entity().downgrade();
        let on_dismiss = Rc::new(move |_window: &mut Window, app: &mut gpui::App| {
            let _ = this.update(app, |workspace, cx| {
                workspace.global = None;
                workspace.global_focus = false;
                cx.notify();
            });
        });
        let this = cx.entity().downgrade();
        let on_key = Rc::new(
            move |event: &gpui::KeyDownEvent, window: &mut Window, app: &mut gpui::App| {
                let _ = this.update(app, |workspace, cx| {
                    let Some(global) = workspace.global.as_mut() else {
                        return;
                    };
                    global.input.focus.focus(window, cx);
                    let key = event.keystroke.key.as_str();
                    if key == "escape" {
                        workspace.global = None;
                        workspace.global_focus = false;
                        cx.notify();
                        return;
                    }
                    if key == "down" {
                        if let Some(global) = workspace.global.as_mut() {
                            if global.selected + 1 < global.hits.len() {
                                global.selected += 1;
                            }
                        }
                        cx.notify();
                        return;
                    }
                    if key == "up" {
                        if let Some(global) = workspace.global.as_mut() {
                            global.selected = global.selected.saturating_sub(1);
                        }
                        cx.notify();
                        return;
                    }
                    if key == "enter" {
                        let index = workspace
                            .global
                            .as_ref()
                            .map(|global| global.selected)
                            .unwrap_or(0);
                        workspace.open_content_hit(index, cx);
                        return;
                    }
                    let before = workspace
                        .global
                        .as_ref()
                        .map(|global| global.input.value.clone())
                        .unwrap_or_default();
                    if workspace
                        .global
                        .as_mut()
                        .is_some_and(|global| global.input.handle_key(event, cx))
                        && workspace
                            .global
                            .as_ref()
                            .is_some_and(|global| global.input.value != before)
                    {
                        workspace.refresh_content_search();
                    }
                    cx.notify();
                });
            },
        );
        Some(crate::ui::global_search::panel(
            &global.input,
            &global.hits,
            global.selected,
            global.searching,
            on_pick,
            on_dismiss,
            on_key,
        ))
    }

    fn pick_tab(cx: &mut Context<Self>) -> crate::ui::sidebar::TabClick {
        let this = cx.entity().downgrade();
        Rc::new(move |pane, _window, app| {
            let _ = this.update(app, |workspace, cx| {
                workspace.side_pane = pane;
                workspace.selector_open = false;
                cx.notify();
            });
        })
    }

    fn toggle_selector(cx: &mut Context<Self>) -> Rc<dyn Fn(&mut Window, &mut gpui::App)> {
        let this = cx.entity().downgrade();
        Rc::new(move |_window, app| {
            let _ = this.update(app, |workspace, cx| {
                workspace.selector_open = !workspace.selector_open;
                cx.notify();
            });
        })
    }

    fn begin_rebase(&mut self, oid: Oid, cx: &mut Context<Self>) {
        self.rebase_ticket = self.rebase_ticket.wrapping_add(1);
        let ticket = self.rebase_ticket;
        let onto = oid.to_hex();
        let path = self.repo_path();
        let tx = self.tx.clone();
        self.notice = "Reading commits to rebase…".into();
        self.menu = None;
        let _ = std::thread::Builder::new().name("cyanox-rebase-list".into()).spawn(move || {
            let result = crate::core::interactive_rebase::todos_after(&path, &onto)
                .map_err(|err| err.to_string());
            let _ = tx.send(WorkerEvent::RebaseList { ticket, onto, result });
        });
        cx.notify();
    }

    fn apply_rebase_list(
        &mut self,
        ticket: u64,
        onto: String,
        result: Result<Vec<crate::core::interactive_rebase::Todo>, String>,
        cx: &mut Context<Self>,
    ) {
        if ticket != self.rebase_ticket {
            return;
        }
        match result {
            Ok(todos) if todos.is_empty() => {
                self.notice = "Nothing to rebase. That commit is already HEAD.".into();
            }
            Ok(todos) => {
                let short = onto.chars().take(7).collect::<String>();
                let rows = todos
                    .into_iter()
                    .filter_map(|todo| match todo {
                        crate::core::interactive_rebase::Todo::Pick(entry) => {
                            let reword = entry.message.clone();
                            Some(RebaseRow {
                                entry,
                                verb: RebaseVerb::Pick,
                                reword,
                            })
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                self.notice = format!("{} commits onto {short}", rows.len());
                self.rebase = Some(RebaseSheet {
                    onto,
                    short,
                    rows,
                    editing: None,
                    picking: None,
                    scroll: gpui::ScrollHandle::new(),
                    input: LineInput::new(cx),
                });
            }
            Err(err) => self.notice = err,
        }
        cx.notify();
    }

    fn toggle_rebase_picker(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(sheet) = self.rebase.as_mut() else {
            return;
        };
        sheet.picking = if sheet.picking == Some(index) {
            None
        } else {
            Some(index)
        };
        cx.notify();
    }

    fn choose_rebase(&mut self, index: usize, label: &str, cx: &mut Context<Self>) {
        self.store_reword();
        let Some(sheet) = self.rebase.as_mut() else {
            return;
        };
        let Some(row) = sheet.rows.get_mut(index) else {
            return;
        };
        row.verb = RebaseVerb::from_label(label);
        let reword = row.verb == RebaseVerb::Reword;
        let message = row.reword.clone();
        sheet.picking = None;
        if reword {
            sheet.editing = Some(index);
            sheet.input.value = message;
            sheet.input.cursor = sheet.input.value.len();
        } else if sheet.editing == Some(index) {
            sheet.editing = None;
        }
        cx.notify();
    }

    fn store_reword(&mut self) {
        let Some(sheet) = self.rebase.as_mut() else {
            return;
        };
        let Some(index) = sheet.editing else {
            return;
        };
        let message = sheet.input.value.clone();
        if let Some(row) = sheet.rows.get_mut(index) {
            row.reword = message;
        }
    }

    fn start_rebase(&mut self, cx: &mut Context<Self>) {
        self.store_reword();
        let Some(sheet) = self.rebase.as_ref() else {
            return;
        };
        let onto = sheet.onto.clone();
        let todos = sheet
            .rows
            .iter()
            .map(|row| {
                let entry = row.entry.clone();
                match row.verb {
                    RebaseVerb::Pick => crate::core::interactive_rebase::Todo::Pick(entry),
                    RebaseVerb::Reword => {
                        crate::core::interactive_rebase::Todo::Reword(entry, row.reword.clone())
                    }
                    RebaseVerb::Squash => crate::core::interactive_rebase::Todo::Squash(entry),
                    RebaseVerb::Fixup => crate::core::interactive_rebase::Todo::Fixup(entry),
                    RebaseVerb::Drop => crate::core::interactive_rebase::Todo::Drop(entry),
                }
            })
            .collect::<Vec<_>>();
        if let Err(err) = crate::core::interactive_rebase::plan(&todos) {
            self.notice = err;
            cx.notify();
            return;
        }
        self.rebase = None;
        self.op_ticket = self.op_ticket.wrapping_add(1);
        let ticket = self.op_ticket;
        let path = self.repo_path();
        let tx = self.tx.clone();
        self.notice = "Rebasing…".into();
        let _ = std::thread::Builder::new().name("cyanox-rebase".into()).spawn(move || {
            let result = crate::core::interactive_rebase::apply(&path, &onto, &todos)
                .map_err(|err| err.to_string());
            let _ = tx.send(WorkerEvent::Op { ticket, result });
        });
        cx.notify();
    }

    fn rebase_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let sheet = self.rebase.as_ref()?;
        let rows = sheet
            .rows
            .iter()
            .map(|row| crate::ui::rebase_sheet::RebaseRowView {
                verb: row.verb.label(),
                short: row.entry.oid.chars().take(7).collect(),
                subject: row.entry.subject.clone(),
                danger: row.verb == RebaseVerb::Drop,
            })
            .collect::<Vec<_>>();
        let message = sheet.editing.map(|_| &sheet.input);
        let picking = sheet.picking;
        let scroll = sheet.scroll.clone();
        let this = cx.entity().downgrade();
        let on_toggle = Rc::new(move |index: usize, _window: &mut Window, app: &mut gpui::App| {
            let _ = this.update(app, |workspace, cx| workspace.toggle_rebase_picker(index, cx));
        });
        let this = cx.entity().downgrade();
        let on_choose = Rc::new(
            move |index: usize, label: &'static str, _window: &mut Window, app: &mut gpui::App| {
                let _ = this.update(app, |workspace, cx| workspace.choose_rebase(index, label, cx));
            },
        );
        let this = cx.entity().downgrade();
        let on_start = Rc::new(move |_window: &mut Window, app: &mut gpui::App| {
            let _ = this.update(app, |workspace, cx| workspace.start_rebase(cx));
        });
        let this = cx.entity().downgrade();
        let on_cancel = Rc::new(move |_window: &mut Window, app: &mut gpui::App| {
            let _ = this.update(app, |workspace, cx| {
                workspace.rebase = None;
                cx.notify();
            });
        });
        let this = cx.entity().downgrade();
        let on_key = Rc::new(move |event: &gpui::KeyDownEvent, window: &mut Window, app: &mut gpui::App| {
            let _ = this.update(app, |workspace, cx| {
                let Some(sheet) = workspace.rebase.as_mut() else {
                    return;
                };
                if event.keystroke.key.as_str() == "escape" {
                    if sheet.picking.is_some() {
                        sheet.picking = None;
                    } else {
                        workspace.rebase = None;
                    }
                    cx.notify();
                    return;
                }
                if sheet.editing.is_some() && sheet.input.handle_key(event, cx) {
                    let message = sheet.input.value.clone();
                    if let Some(index) = sheet.editing {
                        if let Some(row) = sheet.rows.get_mut(index) {
                            row.reword = message;
                        }
                    }
                    cx.notify();
                } else {
                    sheet.input.focus.focus(window, cx);
                }
            });
        });
        Some(crate::ui::rebase_sheet::sheet(
            &sheet.short,
            &rows,
            message,
            picking,
            &scroll,
            on_toggle,
            on_choose,
            on_start,
            on_cancel,
            on_key,
        ))
    }

    fn side_menu(cx: &mut Context<Self>) -> SideMenu {
        let this = cx.entity().downgrade();
        Rc::new(move |target, x, y, _window, app| {
            let _ = this.update(app, |workspace, cx| {
                workspace.open_side_menu(target, x, y, cx);
            });
        })
    }

    fn inspector_handler(cx: &mut Context<Self>) -> crate::ui::inspector::InspectorHandler {
        let this = cx.entity().downgrade();
        Rc::new(move |action, _window, app| {
            let _ = this.update(app, |workspace, cx| workspace.inspector_action(action, cx));
        })
    }

    fn listed_files(&self) -> Vec<ExplorerFile> {
        if let Some(compare) = &self.compare {
            return compare
                .files
                .iter()
                .map(|file| {
                    let (name, dir) = explorer::split_path(&file.path);
                    let (mark, color) = explorer::change_mark(file.kind);
                    ExplorerFile {
                        path: file.path.clone(),
                        name,
                        dir,
                        mark,
                        color,
                    }
                })
                .collect();
        }
        let InspectorModel::Commit(details) = &self.inspector else {
            return Vec::new();
        };
        let FileList::Ready(files) = &details.files else {
            return Vec::new();
        };
        files
            .iter()
            .map(|file| {
                let (name, dir) = explorer::split_path(&file.path);
                let (mark, color) = explorer::change_mark(file.kind);
                ExplorerFile {
                    path: file.path.clone(),
                    name,
                    dir,
                    mark,
                    color,
                }
            })
            .collect()
    }

    fn commit_list_hint(&self) -> (bool, Option<String>) {
        if self.compare.is_some() {
            return (false, None);
        }
        match &self.inspector {
            InspectorModel::Commit(details) => match &details.files {
                FileList::Loading => (true, None),
                FileList::Failed(err) => (false, Some(err.clone())),
                FileList::Ready(_) => (false, None),
            },
            InspectorModel::Empty => (false, Some("Select a commit".into())),
        }
    }

    fn file_open(cx: &mut Context<Self>, worktree: bool) -> crate::ui::inspector::FileOpen {
        let this = cx.entity().downgrade();
        Rc::new(move |path, _window, app| {
            let path = path.to_string();
            let _ = this.update(app, |workspace, cx| workspace.open_editor_file(path, worktree, cx));
        })
    }

    fn open_editor_file(&mut self, path: String, worktree: bool, cx: &mut Context<Self>) {
        self.remember(&path);
        self.editor_open = true;
        self.editor_ticket = self.editor_ticket.wrapping_add(1);
        let ticket = self.editor_ticket;
        let repo = self.repo_path();
        let at = if worktree { None } else { self.open_oid };
        let tx = self.tx.clone();
        self.notice = format!("Opening {path}");
        let spawned = std::thread::Builder::new()
            .name("cyanox-file".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::core::open_file(&repo, &path, at, worktree).map_err(|err| err.to_string())
                }));
                let result = match result {
                    Ok(inner) => inner,
                    Err(_) => Err("file open panicked".into()),
                };
                let _ = tx.send(WorkerEvent::Opened { ticket, result });
            });
        if spawned.is_err() {
            self.notice = "failed to start file worker".into();
        }
        cx.notify();
    }

    fn apply_opened(
        &mut self,
        ticket: u64,
        result: Result<crate::core::OpenedFile, String>,
        cx: &mut Context<Self>,
    ) {
        if ticket != self.editor_ticket {
            return;
        }
        match result {
            Ok(opened) => {
                self.notice = format!("Opened {}", opened.path);
                let line = self.pending_line.take();
                self.editor.update(cx, |editor, cx| {
                    editor.open(
                        opened.path,
                        opened.text,
                        opened.blame,
                        opened.diff,
                        opened.readonly,
                        opened.worktree,
                    );
                    if let Some(line) = line {
                        editor.reveal_line(line);
                    }
                    cx.notify();
                });
            }
            Err(err) => self.notice = err,
        }
        cx.notify();
    }

    fn on_editor_event(
        &mut self,
        event: &crate::ui::code_editor::EditorEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            crate::ui::code_editor::EditorEvent::Find => self.open_finder(cx),
            crate::ui::code_editor::EditorEvent::Close => {
                self.editor_open = false;
                cx.notify();
            }
            crate::ui::code_editor::EditorEvent::Save { path, text } => {
                self.save_editor_file(path.clone(), text.clone(), cx);
            }
            crate::ui::code_editor::EditorEvent::Hunk { path, index, action } => {
                let path = path.clone();
                let action = *action;
                let index = *index;
                self.op_ticket = self.op_ticket.wrapping_add(1);
                let ticket = self.op_ticket;
                let repo = self.repo_path();
                let tx = self.tx.clone();
                self.notice = "Applying hunk…".into();
                let _ = std::thread::Builder::new().name("cyanox-hunk".into()).spawn(move || {
                    let result = crate::core::apply_hunk(&repo, &path, index, action)
                        .map_err(|err| err.to_string());
                    let _ = tx.send(WorkerEvent::Op { ticket, result });
                });
                cx.notify();
            }
        }
    }

    fn save_editor_file(&mut self, rel: String, text: String, cx: &mut Context<Self>) {
        let root = self.repo_path();
        let tx = self.tx.clone();
        self.op_ticket = self.op_ticket.wrapping_add(1);
        let ticket = self.op_ticket;
        self.notice = format!("Saving {rel}");
        let _ = std::thread::Builder::new().name("cyanox-save".into()).spawn(move || {
            let result = std::fs::write(root.join(&rel), text)
                .map(|_| format!("Saved {rel}"))
                .map_err(|err| err.to_string());
            let _ = tx.send(WorkerEvent::Op { ticket, result });
        });
        cx.notify();
    }

    fn toggle_graph(&mut self, cx: &mut Context<Self>) {
        self.graph_open = !self.graph_open;
        if !self.graph_open {
            self.selector_open = false;
        }
        cx.notify();
    }

    fn toggle_explorer(&mut self, cx: &mut Context<Self>) {
        self.explorer_collapsed = !self.explorer_collapsed;
        cx.notify();
    }

    fn toggle_diff(&mut self, cx: &mut Context<Self>) {
        self.diff_collapsed = !self.diff_collapsed;
        cx.notify();
    }

    fn branch_click(cx: &mut Context<Self>) -> BranchClick {
        let this = cx.entity().downgrade();
        Rc::new(move |name, _window, app| {
            let name = name.to_string();
            let _ = this.update(app, |workspace, cx| {
                workspace.load_tip(name, cx);
            });
        })
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.finder_focus {
            if let Some(finder) = &self.finder {
                finder.input.focus.focus(window, cx);
            }
            self.finder_focus = false;
        }
        if self.global_focus {
            if let Some(global) = &self.global {
                global.input.focus.focus(window, cx);
            }
            self.global_focus = false;
        }
        let on_menu = Self::side_menu(cx);
        let folder = folder_name(self.shown_path());
        let path_label = self.shown_path().display().to_string();
        let branch = self.branch_label();
        let right = self.status_right();
        let graph_w = self.graph_w;
        let explorer_w = self.explorer_w;
        let graph_open = self.graph_open;
        let explorer_open = !self.explorer_collapsed;
        let diff_open = !self.diff_collapsed;
        let graph_absorb = graph_open && !explorer_open && !diff_open;
        let explorer_absorb = explorer_open && !diff_open;
        let diff_absorb = diff_open;
        let graph_dragging = self.slider.as_ref().is_some_and(|drag| drag.pane == PaneSlider::Graph);
        let explorer_dragging = self.slider.as_ref().is_some_and(|drag| drag.pane == PaneSlider::Explorer);
        let graph = self.graph.clone();
        let editor = self.editor.clone();
        let selected = self.editor.read(cx).path.clone();
        let files = if self.view_changes {
            self.change_files()
        } else if self.explorer_folders {
            Vec::new()
        } else {
            self.listed_files()
        };
        let (loading, list_error) = if self.view_changes {
            (self.changes_loading, None)
        } else if self.explorer_folders {
            (false, None)
        } else {
            self.commit_list_hint()
        };
        let commit_label = if let Some(compare) = &self.compare {
            compare.label.clone()
        } else {
            self.open_oid.map(|oid| oid.short()).unwrap_or_else(|| "Commit".into())
        };
        let head_label = branch.clone();
        let menu = self.menu_overlay(cx);
        let prompt = self.prompt_overlay(cx);
        let show_folders = {
            let this = cx.entity().downgrade();
            Rc::new(move |_window: &mut Window, app: &mut gpui::App| {
                let _ = this.update(app, |workspace, cx| {
                    workspace.view_changes = false;
                    workspace.explorer_folders = true;
                    cx.notify();
                });
            })
        };
        let show_commit = {
            let this = cx.entity().downgrade();
            Rc::new(move |_window: &mut Window, app: &mut gpui::App| {
                let _ = this.update(app, |workspace, cx| {
                    if workspace.open_oid.is_none() && workspace.compare.is_none() {
                        workspace.notice = "Select a commit".into();
                    }
                    workspace.view_changes = false;
                    workspace.explorer_folders = false;
                    cx.notify();
                });
            })
        };
        let show_changes = {
            let this = cx.entity().downgrade();
            Rc::new(move |_window: &mut Window, app: &mut gpui::App| {
                let _ = this.update(app, |workspace, cx| {
                    workspace.view_changes = true;
                    workspace.explorer_folders = false;
                    workspace.notice = if workspace.changes.is_empty() {
                        "No uncommitted changes".into()
                    } else {
                        format!("{} uncommitted file(s)", workspace.changes.len())
                    };
                    cx.notify();
                });
            })
        };
        let on_explorer = {
            let this = cx.entity().downgrade();
            Rc::new(move |path: &str, _window: &mut Window, app: &mut gpui::App| {
                let path = path.to_string();
                let _ = this.update(app, |workspace, cx| workspace.open_from_explorer(path, cx));
            })
        };
        let on_pick = {
            let this = cx.entity().downgrade();
            Rc::new(move |name: &str, _window: &mut Window, app: &mut gpui::App| {
                let name = name.to_string();
                let _ = this.update(app, |workspace, cx| {
                    workspace.selector_open = false;
                    workspace.load_tip(name, cx);
                });
            })
        };

        let mut root = div()
            .id("workspace")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme::editor_bg())
            .font_family(theme::UI_FONT)
            .text_color(theme::text())
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _window, cx| {
                let mods = &event.keystroke.modifiers;
                let key = event.keystroke.key.as_str();
                // Ctrl+Shift+F is content search. Do not fall through to find-file.
                if (mods.control || mods.platform) && mods.shift && !mods.alt && key == "f" {
                    this.open_global(cx);
                    cx.stop_propagation();
                    return;
                }
                if (mods.control || mods.platform) && !mods.shift && !mods.alt && key == "p" {
                    this.open_finder(cx);
                }
                if (mods.control || mods.platform) && mods.shift && !mods.alt && key == "e" {
                    this.editor.update(cx, |editor, cx| {
                        editor.show_code = !editor.show_code;
                        cx.notify();
                    });
                }
            }))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<PaneSlider>, _window, cx| {
                let Some((pane, origin_x, origin_width)) = this
                    .slider
                    .as_ref()
                    .map(|drag| (drag.pane, drag.origin_x, drag.origin_width))
                else {
                    return;
                };
                let next = (origin_width + event.event.position.x.as_f32() - origin_x).clamp(200., 880.);
                let prev = match pane {
                    PaneSlider::Graph => this.graph_w,
                    PaneSlider::Explorer => this.explorer_w,
                };
                if (next as i32) == (prev as i32) {
                    return;
                }
                match pane {
                    PaneSlider::Graph => this.graph_w = next,
                    PaneSlider::Explorer => this.explorer_w = next,
                }
                cx.notify();
            }))
            .child(title_bar(
                folder,
                path_label,
                Self::click(cx, |this, cx| this.open_folder(cx)),
                Self::click(cx, |this, cx| this.open_finder(cx)),
                graph_open,
                explorer_open,
                diff_open,
                Self::click(cx, |this, cx| this.toggle_graph(cx)),
                Self::click(cx, |this, cx| this.toggle_explorer(cx)),
                Self::click(cx, |this, cx| this.toggle_diff(cx)),
            ))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(
                        size_pane(graph_open, graph_w, graph_absorb)
                            .when(graph_open, |pane| {
                                pane.flex().flex_col().child(self.source_panel(cx)).child(graph_column(
                                    graph,
                                    true,
                                    branch.clone(),
                                    Self::click(cx, |this, cx| this.toggle_graph(cx)),
                                    Self::click(cx, |this, cx| {
                                        this.selector_open = !this.selector_open;
                                        cx.notify();
                                    }),
                                ))
                            }),
                    )
                    .when(graph_open && explorer_open, |row| {
                        row.child(pane_slider(
                            "slider-graph",
                            PaneSlider::Graph,
                            graph_dragging,
                            graph_w,
                            cx,
                        ))
                    })
                    .child(
                        size_pane(explorer_open, explorer_w, explorer_absorb)
                            .when(explorer_open, |pane| {
                                pane.child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .h_full()
                                        .overflow_hidden()
                                        .child(explorer::explorer(
                                            self.explorer_folders,
                                            &head_label,
                                            Some(&commit_label),
                                            &self.tree,
                                            &self.expanded,
                                            &files,
                                            selected.as_deref(),
                                            loading,
                                            list_error.as_deref(),
                                            on_explorer,
                                            Self::toggle_dir(cx),
                                            show_folders,
                                            show_commit,
                                            self.view_changes,
                                            show_changes,
                                            self.files_nested,
                                            {
                                                let this = cx.entity().downgrade();
                                                Rc::new(move |_window: &mut Window, app: &mut gpui::App| {
                                                    let _ = this.update(app, |workspace, cx| {
                                                        workspace.files_nested = !workspace.files_nested;
                                                        cx.notify();
                                                    });
                                                })
                                            },
                                        )),
                                )
                            }),
                    )
                    .when(explorer_open && diff_open, |row| {
                        row.child(pane_slider(
                            "slider-explorer",
                            PaneSlider::Explorer,
                            explorer_dragging,
                            explorer_w,
                            cx,
                        ))
                    })
                    .child(
                        size_pane(diff_open, 0., diff_absorb)
                            .when(diff_open, |pane| {
                                pane.child(
                                    div()
                                        .flex_1()
                                        .min_w(px(280.))
                                        .h_full()
                                        .overflow_hidden()
                                        .bg(theme::editor_bg())
                                        .child(editor),
                                )
                            }),
                    ),
            )
            .child(status_bar(branch, right));
        if self.selector_open && self.graph_open {
            let close = Self::click(cx, |this, cx| {
                this.selector_open = false;
                cx.notify();
            });
            root = root.child(
                div()
                    .id("selector-dismiss")
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| close(window, cx)),
            );
            root = root.child(branch_dropdown(
                self.snapshot.as_deref(),
                graph_w,
                on_pick,
                on_menu,
            ));
        }
        if let Some(menu) = menu {
            root = root.child(menu);
        }
        if let Some(prompt) = prompt {
            root = root.child(prompt);
        }
        if let Some(finder) = self.finder_overlay(cx) {
            root = root.child(finder);
        }
        if let Some(panel) = self.global_overlay(cx) {
            root = root.child(panel);
        }
        if let Some(rebase) = self.rebase_overlay(cx) {
            root = root.child(rebase);
        }
        root
    }
}

fn commit_actions(
    oid: Oid,
    short: String,
    full: String,
    _subject: String,
    message: String,
) -> Vec<MenuAction> {
    vec![
        MenuAction::OpenChanges(oid),
        MenuAction::Run(GitCommand::CheckoutCommit(oid)),
        MenuAction::Prompt(PromptKind::NewBranch {
            from: oid,
            checkout: true,
            here: false,
        }),
        MenuAction::Prompt(PromptKind::Tag { target: oid }),
        MenuAction::Run(GitCommand::CherryPick(oid)),
        MenuAction::Run(GitCommand::Revert(oid)),
        MenuAction::Run(GitCommand::Reset {
            target: oid,
            mode: ResetMode::Soft,
        }),
        MenuAction::Run(GitCommand::Reset {
            target: oid,
            mode: ResetMode::Mixed,
        }),
        MenuAction::Prompt(PromptKind::Confirm {
            warning: format!("Hard reset to {short}? This discards uncommitted changes."),
            command: GitCommand::Reset {
                target: oid,
                mode: ResetMode::Hard,
            },
        }),
        MenuAction::CompareRemote(oid),
        MenuAction::CompareMergeBase(oid),
        MenuAction::ComparePrompt(oid),
        MenuAction::CopyHash(full),
        MenuAction::CopyMessage(message),
        MenuAction::Rebase(oid),
    ]
}

fn action_label(action: &MenuAction) -> String {
    match action {
        MenuAction::Copy(text) if text.len() <= 12 => format!("Copy {text}"),
        MenuAction::Copy(text) if text.len() == 40 => "Copy full hash".into(),
        MenuAction::Copy(text) if text.contains('\n') || text.len() > 48 => "Copy message".into(),
        MenuAction::Copy(_) => "Copy subject".into(),
        MenuAction::Run(GitCommand::CheckoutCommit(_)) => "Checkout (Detached)".into(),
        MenuAction::Run(GitCommand::CheckoutBranch(name)) => format!("Checkout {name}"),
        MenuAction::Run(GitCommand::Merge(name)) => format!("Merge {name} into HEAD"),
        MenuAction::Run(GitCommand::RebaseOnto(name)) => format!("Rebase HEAD onto {name}"),
        MenuAction::Run(GitCommand::CherryPick(_)) => "Cherry Pick".into(),
        MenuAction::Run(GitCommand::Revert(_)) => "Revert".into(),
        MenuAction::Run(GitCommand::Reset {
            mode: ResetMode::Soft,
            ..
        }) => "Reset soft to this".into(),
        MenuAction::Run(GitCommand::Reset {
            mode: ResetMode::Mixed,
            ..
        }) => "Reset mixed to this".into(),
        MenuAction::Run(GitCommand::Stage(_)) => "Stage".into(),
        MenuAction::Run(GitCommand::Unstage(_)) => "Unstage".into(),
        MenuAction::Run(GitCommand::StageAll) => "Stage all".into(),
        MenuAction::Run(GitCommand::UnstageAll) => "Unstage all".into(),
        MenuAction::Run(GitCommand::StashApply(_)) => "Apply stash".into(),
        MenuAction::Run(GitCommand::StashPop(_)) => "Pop stash".into(),
        MenuAction::Run(GitCommand::Fetch) => "Fetch".into(),
        MenuAction::Run(GitCommand::Pull) => "Pull".into(),
        MenuAction::Run(GitCommand::Push) => "Push".into(),
        MenuAction::Prompt(PromptKind::NewBranch { here: true, .. }) => "Create branch here".into(),
        MenuAction::Prompt(PromptKind::NewBranch { .. }) => "Create Branch...".into(),
        MenuAction::Prompt(PromptKind::Rename { .. }) => "Rename…".into(),
        MenuAction::Prompt(PromptKind::Tag { .. }) => "Create Tag...".into(),
        MenuAction::Prompt(PromptKind::Compare { .. }) => "Compare with...".into(),
        MenuAction::OpenChanges(_) => "Open Changes".into(),
        MenuAction::CompareRemote(_) => "Compare with Remote".into(),
        MenuAction::CompareMergeBase(_) => "Compare with Merge Base".into(),
        MenuAction::ComparePrompt(_) => "Compare with...".into(),
        MenuAction::CopyHash(_) => "Copy Commit Hash".into(),
        MenuAction::CopyMessage(_) => "Copy Commit Message".into(),
        MenuAction::Rebase(_) => "Interactive Rebase...".into(),
        MenuAction::Prompt(PromptKind::Confirm { command, .. }) => match command {
            GitCommand::DeleteBranch { force: true, .. } => "Force delete branch…".into(),
            GitCommand::DeleteBranch { .. } => "Delete branch…".into(),
            GitCommand::DeleteTag(_) => "Delete tag…".into(),
            GitCommand::StashDrop(_) => "Drop stash…".into(),
            GitCommand::Discard(_) => "Discard changes…".into(),
            GitCommand::DiscardAll => "Discard all changes…".into(),
            GitCommand::Reset { mode: ResetMode::Hard, .. } => "Hard reset…".into(),
            GitCommand::Reset { mode: ResetMode::Soft, .. } => "Reset soft to this".into(),
            GitCommand::Reset { mode: ResetMode::Mixed, .. } => "Reset mixed to this".into(),
            _ => "Confirm…".into(),
        },
        MenuAction::Run(_) => "Run".into(),
    }
}

fn action_is_danger(action: &MenuAction) -> bool {
    match action {
        MenuAction::Run(GitCommand::Revert(_)) => true,
        MenuAction::Run(GitCommand::Reset { mode, .. }) => *mode == ResetMode::Hard,
        MenuAction::Prompt(PromptKind::Confirm {
            command: GitCommand::DeleteBranch { force, .. },
            ..
        }) => *force,
        MenuAction::Prompt(PromptKind::Confirm {
            command: GitCommand::Reset { mode, .. },
            ..
        }) => *mode == ResetMode::Hard,
        MenuAction::Prompt(PromptKind::Confirm { .. }) => true,
        _ => false,
    }
}

struct RowBatch {
    ticket: u64,
    visible: Vec<VisibleCommit>,
    rows: Vec<DisplayRow>,
    lane_count: usize,
}

fn install_row_listener(rx: crossbeam_channel::Receiver<RowBatch>, cx: &mut Context<Workspace>) {
    cx.spawn(async move |this, cx| {
        loop {
            let message = cx
                .background_spawn({
                    let rx = rx.clone();
                    async move { rx.recv() }
                })
                .await;
            let Ok(batch) = message else {
                break;
            };
            let keep = this
                .update(cx, |this, cx| {
                    this.apply_rows(batch, cx);
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        }
    })
    .detach();
}

fn install_listener(rx: crossbeam_channel::Receiver<WorkerEvent>, cx: &mut Context<Workspace>) {
    cx.spawn(async move |this, cx| {
        loop {
            let message = cx
                .background_spawn({
                    let rx = rx.clone();
                    async move { rx.recv() }
                })
                .await;
            let keep_going = this
                .update(cx, |this, cx| {
                    let keep_going = this.apply(message, cx);
                    cx.notify();
                    keep_going
                })
                .unwrap_or(false);
            if !keep_going {
                break;
            }
        }
    })
    .detach();
}

/// Layout after the graph finishes emitting, so `set_rows` is not re-entrant.
fn defer_publish(cx: &mut Context<Workspace>) {
    cx.spawn(async move |this, cx| {
        let _ = this.update(cx, |this, cx| {
            this.publish_rows(cx);
            cx.notify();
        });
    })
    .detach();
}

fn rows_from(
    snapshot: &RepoSnapshot,
    query: &str,
    author_filter: &str,
    now: i64,
) -> (Vec<VisibleCommit>, Vec<DisplayRow>, usize) {
    let filtered: Vec<&CommitInfo> = snapshot
        .commits
        .iter()
        .filter(|commit| {
            let short_hash = commit.id.short();
            let full_hash = commit.id.to_string();
            commit_visible(
                &commit.summary,
                &commit.author_name,
                &short_hash,
                &full_hash,
                query,
                author_filter,
            )
        })
        .collect();
    let nodes: Vec<CommitNode> = filtered
        .iter()
        .map(|commit| CommitNode {
            id: commit.id,
            parents: commit.parents.clone(),
            committer_time: commit.committer_time,
        })
        .collect();
    let laid_out = layout(&nodes);
    let by_id: HashMap<Oid, &CommitInfo> =
        filtered.iter().map(|commit| (commit.id, *commit)).collect();
    let mut pills = pills_for(snapshot);
    let mut visible = Vec::with_capacity(laid_out.rows.len());
    let mut rows = Vec::with_capacity(laid_out.rows.len());
    for graph_row in laid_out.rows {
        let Some(commit) = by_id.get(&graph_row.id) else {
            continue;
        };
        let short_hash = commit.id.short();
        let relative_time = format::relative_time(commit.committer_time, now);
        visible.push(VisibleCommit {
            id: commit.id,
            summary: commit.summary.clone(),
            author_name: commit.author_name.clone(),
            author_email: commit.author_email.clone(),
            message: commit.message.clone(),
            relative_time: relative_time.clone(),
            short_hash: short_hash.clone(),
        });
        rows.push(DisplayRow {
            oid: commit.id,
            summary: commit.summary.clone(),
            author: commit.author_name.clone(),
            short_hash,
            relative_time,
            lane_index: graph_row.lane_index,
            color_id: graph_row.color_id,
            is_merge: graph_row.is_merge,
            glyphs: graph_row.glyphs,
            pills: pills.remove(&commit.id).unwrap_or_default(),
        });
    }
    (visible, rows, laid_out.lane_count)
}

fn pills_for(snapshot: &RepoSnapshot) -> HashMap<Oid, Vec<RefPill>> {
    let mut pills: HashMap<Oid, Vec<RefPill>> = HashMap::new();
    let mut head_covered = false;
    for branch in &snapshot.branches {
        let kind = if branch.is_head {
            head_covered = true;
            PillKind::Head
        } else if branch.is_remote {
            PillKind::Remote
        } else {
            PillKind::Branch
        };
        push_pill(
            &mut pills,
            branch.target,
            RefPill {
                label: branch.name.clone(),
                kind,
            },
        );
    }
    if !head_covered {
        if let (Some(head), Some(name)) = (snapshot.head, snapshot.head_name.clone()) {
            if !name.is_empty() {
                push_pill(
                    &mut pills,
                    head,
                    RefPill {
                        label: name,
                        kind: PillKind::Head,
                    },
                );
            }
        }
    }
    for tag in &snapshot.tags {
        push_pill(
            &mut pills,
            tag.target,
            RefPill {
                label: tag.name.clone(),
                kind: PillKind::Tag,
            },
        );
    }
    for stash in &snapshot.stashes {
        let label = if stash.message.trim().is_empty() {
            format!("stash@{{{}}}", stash.index)
        } else {
            stash.message.clone()
        };
        push_pill(
            &mut pills,
            stash.oid,
            RefPill {
                label,
                kind: PillKind::Stash,
            },
        );
    }
    for list in pills.values_mut() {
        list.sort_by(|left, right| {
            pill_rank(left.kind)
                .cmp(&pill_rank(right.kind))
                .then_with(|| left.label.cmp(&right.label))
        });
    }
    pills
}

fn push_pill(pills: &mut HashMap<Oid, Vec<RefPill>>, oid: Oid, pill: RefPill) {
    let list = pills.entry(oid).or_default();
    if !list
        .iter()
        .any(|existing| existing.kind == pill.kind && existing.label == pill.label)
    {
        list.push(pill);
    }
}

fn pill_rank(kind: PillKind) -> u8 {
    match kind {
        PillKind::Head => 0,
        PillKind::Branch => 1,
        PillKind::Remote => 2,
        PillKind::Tag => 3,
        PillKind::Stash => 4,
    }
}

fn file_strip(
    model: &crate::state::InspectorModel,
    selected: &Option<String>,
    on_file: crate::ui::inspector::FileOpen,
) -> gpui::Div {
    let files = match model {
        crate::state::InspectorModel::Commit(details) => match &details.files {
            crate::state::FileList::Ready(files) => files.clone(),
            _ => Vec::new(),
        },
        crate::state::InspectorModel::Empty => Vec::new(),
    };
    let mut row = div()
        .h(px(28.))
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.))
        .px(px(6.))
        .bg(rgb(0x252526))
        .border_b_1()
        .border_color(theme::border());
    if files.is_empty() {
        return row.child(
            div()
                .text_size(px(12.))
                .text_color(theme::muted())
                .child("Files appear here when you select a commit"),
        );
    }
    for (index, file) in files.iter().enumerate() {
        let active = selected.as_deref() == Some(file.path.as_str());
        let path = file.path.clone();
        let open = on_file.clone();
        row = row.child(
            div()
                .id(("strip", index))
                .h(px(20.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(3.))
                .bg(if active { theme::selection() } else { theme::input_bg() })
                .text_size(px(11.))
                .text_color(if active { rgb(0xffffff) } else { theme::text() })
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
                    open(&path, window, cx);
                })
                .child(file.path.clone()),
        );
    }
    row
}

fn title_bar(
    folder: String,
    path_label: String,
    on_open: impl Fn(&mut Window, &mut gpui::App) + 'static,
    on_find: impl Fn(&mut Window, &mut gpui::App) + 'static,
    graph_open: bool,
    files_open: bool,
    diff_open: bool,
    on_graph: impl Fn(&mut Window, &mut gpui::App) + 'static,
    on_files: impl Fn(&mut Window, &mut gpui::App) + 'static,
    on_diff: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id("titlebar")
        .window_control_area(WindowControlArea::Drag)
        .h(px(35.))
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.))
        .px(px(12.))
        .bg(rgb(theme::TITLE_BG))
        .text_size(px(13.))
        .child(
            div()
                .flex_shrink_0()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(0xffffff))
                .child("cyanox"),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_color(theme::text())
                .child(folder),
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
                .child(path_label),
        )
        .child(pane_button("pane-graph", "Graph", graph_open, on_graph))
        .child(pane_button("pane-files", "Files", files_open, on_files))
        .child(pane_button("pane-diff", "Diff", diff_open, on_diff))
        .child(
            div()
                .id("find-file-button")
                .h(px(22.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(3.))
                .bg(theme::input_bg())
                .text_size(px(12.))
                .text_color(theme::text())
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
                    on_find(window, cx);
                })
                .child("Find file")
                .child(
                    div()
                        .ml(px(6.))
                        .text_size(px(11.))
                        .text_color(theme::muted())
                        .child("Ctrl+P"),
                ),
        )
        .child(
            div()
                .id("open-folder")
                .h(px(22.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(3.))
                .bg(rgb(0x0e639c))
                .text_size(px(12.))
                .text_color(rgb(0xffffff))
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
                    on_open(window, cx);
                })
                .child("Open Folder"),
        )
}

fn status_bar(branch: String, right: String) -> gpui::Div {
    div()
        .h(px(22.))
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(10.))
        .bg(rgb(theme::STATUS))
        .text_size(px(12.))
        .text_color(rgb(0xffffff))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(branch),
        )
        .child(
            div()
                .flex_shrink_0()
                .ml(px(12.))
                .max_w(px(640.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(right),
        )
}

fn pane_span(open: bool, saved: f32, absorb: bool) -> (f32, bool) {
    if !open {
        (0., false)
    } else if absorb {
        (saved, true)
    } else {
        (saved, false)
    }
}

fn size_pane(open: bool, saved: f32, absorb: bool) -> gpui::Div {
    let (width, flex) = pane_span(open, saved, absorb);
    let pane = div().h_full().overflow_hidden().flex().flex_row();
    if flex {
        pane.flex_1().min_w(px(0.))
    } else {
        pane.w(px(width)).flex_shrink_0()
    }
}

fn pane_button(
    id: &'static str,
    label: &'static str,
    open: bool,
    on_toggle: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(22.))
        .px(px(8.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .rounded(px(3.))
        .bg(if open { theme::selection() } else { theme::input_bg() })
        .text_size(px(12.))
        .text_color(if open { rgb(0xffffff) } else { theme::muted() })
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
            on_toggle(window, cx);
        })
        .child(label)
}

fn graph_column(
    graph: Entity<crate::ui::commit_graph::CommitGraph>,
    open: bool,
    branch: String,
    on_graph: Box<dyn Fn(&mut Window, &mut gpui::App)>,
    on_branch: Box<dyn Fn(&mut Window, &mut gpui::App)>,
) -> gpui::Div {
    let mut column = div()
        .flex_1()
        .min_w(px(0.))
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme::editor_bg())
        .child(
            div()
                .h(px(28.))
                .px(px(6.))
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .bg(theme::sidebar_bg())
                .border_b_1()
                .border_color(theme::border())
                .child(
                    div()
                        .id("graph-collapse")
                        .h(px(22.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .rounded(px(3.))
                        .text_size(px(12.))
                        .text_color(theme::label())
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::hover()))
                        .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| on_graph(window, cx))
                        .child(if open { "▾" } else { "▸" })
                        .child("Graph"),
                )
                .child(
                    div()
                        .id("branch-selector")
                        .h(px(22.))
                        .px(px(8.))
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_between()
                        .rounded(px(3.))
                        .bg(theme::input_bg())
                        .text_size(px(12.))
                        .text_color(rgb(0xffffff))
                        .cursor_pointer()
                        .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
                            on_branch(window, cx);
                        })
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(branch),
                        )
                        .child("▾"),
                ),
        );
    if open {
        column = column.child(div().flex_1().min_h_0().overflow_hidden().child(graph));
    }
    column
}

fn pane_slider(
    id: &'static str,
    pane: PaneSlider,
    dragging: bool,
    origin_width: f32,
    cx: &mut Context<Workspace>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .w(px(6.))
        .h_full()
        .flex_shrink_0()
        .cursor(CursorStyle::ResizeColumn)
        .bg(if dragging { rgb(0x007acc) } else { rgb(0x3c3c3c) })
        .hover(|style| style.bg(rgb(0x007acc)))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                this.slider = Some(SliderDrag {
                    pane,
                    origin_x: event.position.x.as_f32(),
                    origin_width,
                });
                cx.notify();
            }),
        )
        .on_drag(pane, |_pane, _offset, _window, cx| cx.new(|_| SliderGhost))
}

fn branch_dropdown(
    snapshot: Option<&RepoSnapshot>,
    width: f32,
    on_pick: BranchClick,
    on_menu: SideMenu,
) -> gpui::Stateful<gpui::Div> {
    let mut list = div()
        .id("branch-drop")
        .absolute()
        .top(px(64.))
        .left(px(4.))
        .w(px((width - 8.).max(180.)))
        .max_h(px(420.))
        .overflow_y_scroll()
        .py(px(4.))
        .rounded(px(4.))
        .border_1()
        .border_color(theme::border())
        .bg(rgb(0x252526))
        .shadow_lg()
        .child(
            div()
                .px(px(8.))
                .py(px(4.))
                .text_size(px(11.))
                .text_color(theme::muted())
                .child("Right-click to checkout, merge, rebase"),
        );
    let Some(snapshot) = snapshot else {
        return list.child(div().px(px(8.)).text_size(px(12.)).text_color(theme::muted()).child("Loading…"));
    };
    list = list.child(drop_label("Branches"));
    for branch in snapshot.branches.iter().filter(|branch| !branch.is_remote) {
        list = list.child(drop_row(
            format!("pick-b-{}", branch.name),
            branch.name.clone(),
            branch.is_head,
            SideTarget::Branch(branch.name.clone()),
            true,
            on_pick.clone(),
            on_menu.clone(),
        ));
    }
    list = list.child(drop_label("Remotes"));
    for branch in snapshot.branches.iter().filter(|branch| branch.is_remote) {
        list = list.child(drop_row(
            format!("pick-r-{}", branch.name),
            branch.name.clone(),
            false,
            SideTarget::Remote(branch.name.clone()),
            true,
            on_pick.clone(),
            on_menu.clone(),
        ));
    }
    list = list.child(drop_label("Tags"));
    for tag in &snapshot.tags {
        list = list.child(drop_row(
            format!("pick-t-{}", tag.name),
            tag.name.clone(),
            false,
            SideTarget::Tag(tag.name.clone()),
            true,
            on_pick.clone(),
            on_menu.clone(),
        ));
    }
    list = list.child(drop_label("Stashes"));
    if snapshot.stashes.is_empty() {
        list = list.child(div().px(px(8.)).h(px(22.)).text_size(px(12.)).text_color(theme::muted()).child("None"));
    }
    for stash in &snapshot.stashes {
        list = list.child(drop_row(
            format!("pick-s-{}", stash.index),
            stash.message.clone(),
            false,
            SideTarget::Stash(stash.index),
            false,
            on_pick.clone(),
            on_menu.clone(),
        ));
    }
    list
}

fn drop_label(text: &'static str) -> gpui::Div {
    div()
        .px(px(8.))
        .pt(px(6.))
        .text_size(px(11.))
        .text_color(theme::label())
        .child(text)
}

fn drop_row(
    id: String,
    label: String,
    active: bool,
    target: SideTarget,
    pickable: bool,
    on_pick: BranchClick,
    on_menu: SideMenu,
) -> gpui::Stateful<gpui::Div> {
    let pick_name = label.clone();
    let menu_target = target.clone();
    div()
        .id(id)
        .h(px(24.))
        .px(px(8.))
        .flex()
        .items_center()
        .text_size(px(12.))
        .text_color(if active { rgb(0xffffff) } else { theme::text() })
        .bg(if active { theme::selection() } else { rgb(0x252526) })
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
            if pickable {
                on_pick(&pick_name, window, cx);
            }
        })
        .on_mouse_down(gpui::MouseButton::Right, move |event: &MouseDownEvent, window, cx| {
            on_menu(
                menu_target.clone(),
                event.position.x.as_f32(),
                event.position.y.as_f32(),
                window,
                cx,
            );
        })
        .child(
            div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        )
}

fn splitter() -> gpui::Div {
    div().w(px(1.)).h_full().flex_shrink_0().bg(theme::border())
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("repository")
        .to_string()
}

fn author_line(name: &str, email: &str) -> String {
    if email.is_empty() {
        name.to_string()
    } else if name.is_empty() {
        email.to_string()
    } else {
        format!("{name} <{email}>")
    }
}

fn startup_path() -> PathBuf {
    std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::pane_span;

    #[test]
    fn pane_span_keeps_saved_width() {
        let saved = 440.0;
        assert_eq!(pane_span(false, saved, true), (0.0, false));
        assert_eq!(pane_span(true, saved, true), (saved, true));
        assert_eq!(pane_span(true, saved, false), (saved, false));
        assert_eq!(saved, 440.0);
    }
}
