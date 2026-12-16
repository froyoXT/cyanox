//! Models that cross the worker-thread boundary.
//!
//! Git reads run on `std::thread`. The workspace applies [`WorkerEvent`]s on the
//! UI thread and never calls libgit2 itself.

use crate::core::{ChangeKind, FileChange, FileStatusKind, Oid, RepoSnapshot};

/// A message produced by a background git read.
pub enum WorkerEvent {
    /// A history page. `full` is the unlimited walk that follows the first 500.
    Page {
        ticket: u64,
        full: bool,
        result: Result<RepoSnapshot, String>,
    },
    /// Diff for the commit the user selected.
    Files {
        ticket: u64,
        oid: Oid,
        result: Result<Vec<FileChange>, String>,
    },
    /// A mutating git command finished.
    Op {
        ticket: u64,
        result: Result<String, String>,
    },
    /// A file opened into the editor.
    Opened {
        ticket: u64,
        result: Result<crate::core::OpenedFile, String>,
    },
    /// Working-tree folder listing.
    Tree {
        result: Result<Vec<crate::core::TreeEntry>, String>,
    },
    /// One directory listed for the explorer. Does not walk the rest of the tree.
    Dir {
        path: String,
        result: Result<Vec<crate::core::TreeEntry>, String>,
    },
    /// Filename index for quick open.
    Index {
        generation: u64,
        result: Result<crate::core::NameIndex, String>,
    },
    /// Commits to replay onto a selected commit.
    RebaseList {
        ticket: u64,
        onto: String,
        result: Result<Vec<crate::core::interactive_rebase::Todo>, String>,
    },
    /// A compare-with diff, not the commit's parent diff.
    Compared {
        ticket: u64,
        label: String,
        new_rev: String,
        result: Result<Vec<crate::core::FileDiff>, String>,
    },
    /// Workspace content search. Stale `ticket`s are ignored on the UI thread.
    ContentSearch {
        ticket: u64,
        hits: Vec<crate::core::ContentHit>,
    },
    /// Uncommitted paths. Loaded apart from history so the graph walk stays fast.
    Changes {
        ticket: u64,
        result: Result<Vec<crate::core::StatusEntry>, String>,
    },
}

/// Right-hand pane. Empty until a commit is highlighted.
#[derive(Clone, Debug)]
pub enum InspectorModel {
    Empty,
    Commit(CommitDetails),
}

/// Commit metadata shown immediately, plus the file list once it arrives.
#[derive(Clone, Debug)]
pub struct CommitDetails {
    pub summary: String,
    pub author: String,
    pub relative_time: String,
    pub short_hash: String,
    pub message: String,
    pub files: FileList,
}

/// File list for the open commit.
#[derive(Clone, Debug)]
pub enum FileList {
    Loading,
    Ready(Vec<FileChange>),
    Failed(String),
}

impl InspectorModel {
    pub fn empty() -> Self {
        Self::Empty
    }
}

/// How a path should be colored in the sidebar or inspector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathTone {
    Added,
    Modified,
    Deleted,
    Muted,
}

/// Case-insensitive summary / author / hash filter applied before a fresh layout.
pub fn commit_visible(
    summary: &str,
    author: &str,
    short_hash: &str,
    full_hash: &str,
    query: &str,
    author_filter: &str,
) -> bool {
    let author_filter = author_filter.trim();
    if !author_filter.is_empty() && !contains_ignore_case(author, author_filter) {
        return false;
    }
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    contains_ignore_case(summary, query)
        || contains_ignore_case(author, query)
        || contains_ignore_case(short_hash, query)
        || contains_ignore_case(full_hash, query)
}

/// Prefer deleted, then added, then modified. Ignored-only paths are muted.
pub fn status_tone(kinds: &[FileStatusKind]) -> PathTone {
    let mut added = false;
    let mut modified = false;
    for kind in kinds {
        match kind {
            FileStatusKind::IndexDeleted | FileStatusKind::WorktreeDeleted => {
                return PathTone::Deleted;
            }
            FileStatusKind::IndexNew | FileStatusKind::WorktreeNew => added = true,
            FileStatusKind::IndexModified
            | FileStatusKind::WorktreeModified
            | FileStatusKind::IndexRenamed
            | FileStatusKind::WorktreeRenamed
            | FileStatusKind::IndexTypechange
            | FileStatusKind::WorktreeTypechange
            | FileStatusKind::Conflicted => modified = true,
            FileStatusKind::Ignored => {}
        }
    }
    if modified {
        PathTone::Modified
    } else if added {
        PathTone::Added
    } else {
        PathTone::Muted
    }
}

/// Color a commit diff the same way status rows are colored.
pub fn change_tone(kind: ChangeKind) -> PathTone {
    match kind {
        ChangeKind::Added | ChangeKind::Copied => PathTone::Added,
        ChangeKind::Deleted => PathTone::Deleted,
        ChangeKind::Modified | ChangeKind::Renamed | ChangeKind::Typechange | ChangeKind::Other => {
            PathTone::Modified
        }
    }
}

/// `old → new` when a rename recorded the previous path.
pub fn path_label(path: &str, old_path: Option<&str>) -> String {
    match old_path {
        Some(old) if !old.is_empty() && old != path => format!("{old} → {path}"),
        _ => path.to_string(),
    }
}

fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::{PathTone, commit_visible, status_tone};
    use crate::core::FileStatusKind;

    #[test]
    fn query_and_author_filter_both_apply() {
        assert!(commit_visible(
            "Fix graph rails",
            "Ada Lovelace",
            "abc1234",
            "abc1234deadbeef",
            "rails",
            "ada",
        ));
        assert!(!commit_visible(
            "Fix graph rails",
            "Ada Lovelace",
            "abc1234",
            "abc1234deadbeef",
            "rails",
            "grace",
        ));
        assert!(commit_visible(
            "Fix graph rails",
            "Ada Lovelace",
            "abc1234",
            "abc1234deadbeef",
            "ABC1234DEAD",
            "",
        ));
        assert!(!commit_visible(
            "Fix graph rails",
            "Ada Lovelace",
            "abc1234",
            "abc1234deadbeef",
            "missing",
            "",
        ));
    }

    #[test]
    fn deleted_wins_over_added() {
        assert_eq!(
            status_tone(&[FileStatusKind::IndexNew, FileStatusKind::WorktreeDeleted]),
            PathTone::Deleted
        );
        assert_eq!(status_tone(&[FileStatusKind::WorktreeNew]), PathTone::Added);
        assert_eq!(
            status_tone(&[FileStatusKind::WorktreeModified]),
            PathTone::Modified
        );
    }
}
