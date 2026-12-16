//! Pure Git domain. GPUI must not be imported from this module.
pub mod blame;
pub mod files;
pub mod diff;
pub mod editor_buffer;
pub mod graph_layout;
pub mod interactive_rebase;
pub mod ops;
pub mod repo;
pub mod extra_ops;

mod content_search;

pub use content_search::{search_contents, ContentHit};
pub use graph_layout::{
    CommitNode, CurveLink, EdgeRoute, GlyphRow, GraphEdge, GraphLayout, GraphRow, LaneGlyph, Oid, layout,
};
pub use blame::{blame_file, BlameLine};
pub use diff::{
    apply_hunk, blob_at, diff_commit, diff_specs, diff_staged, diff_worktree, merge_base_spec,
    open_file, read_text, upstream_spec, DiffHunk, DiffLine, DiffLineKind, FileDiff, HunkAction, OpenedFile,
};
pub use editor_buffer::{highlight_line, language_choices, language_label, ColorSpan, EditorBuffer, LanguageChoice};
pub use files::{dir_unloaded, fill_dir, index_paths, list_dir, read_worktree, search_files, split_goto, FileHit, IndexedFile, NameIndex, TreeEntry};
pub use ops::{execute, GitCommand, ResetMode};
pub use repo::{
    BranchInfo, ChangeKind, CommitInfo, FileChange, FileStatusKind, LoadOptions, RepoError,
    RepoSnapshot, StashInfo, StatusEntry, TagInfo, commit_files, load,
};
