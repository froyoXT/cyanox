//! Commit and worktree diffs, including word ranges inside changed lines.
//!
//! Hunk apply is a text splice so stage/unstage/discard of one hunk does not
//! depend on `git apply` matching the on-screen patch exactly.

use std::path::Path;

use similar::{ChangeTag, TextDiff};

use crate::core::blame::blame_file;
use crate::core::repo::{oid_from_git, oid_to_git, open_repo, ChangeKind, RepoError};
use crate::core::Oid;

/// One display line inside a hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub text: String,
    /// Byte ranges inside `text` that differ from the paired line.
    pub word_ranges: Vec<(usize, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Add,
    Delete,
}

/// A contiguous change. Line numbers are 1-based, matching git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffHunk {
    pub header: String,
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<DiffLine>,
}

/// One path in a diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub kind: ChangeKind,
    pub binary: bool,
    pub hunks: Vec<DiffHunk>,
}

/// A file ready for the split editor.
#[derive(Clone, Debug)]
pub struct OpenedFile {
    pub path: String,
    pub text: String,
    pub readonly: bool,
    pub worktree: bool,
    pub diff: Option<FileDiff>,
    pub blame: Vec<crate::core::blame::BlameLine>,
}

/// File text only. No blame and no diff, so a click on a large history stays instant.
pub fn read_text(
    repo_path: &Path,
    rel_path: &str,
    at: Option<Oid>,
    worktree: bool,
) -> Result<String, RepoError> {
    if worktree {
        return read_worktree_file(repo_path, rel_path);
    }
    let repo = open_repo(repo_path)?;
    let oid = at.ok_or_else(|| RepoError::NotFound("no commit selected".into()))?;
    blob_text(&repo, oid, rel_path)
}

/// Read a worktree file without opening the git database.
/// `..` and absolute paths are rejected so a query cannot escape the root.
pub fn read_worktree_file(root: &Path, rel_path: &str) -> Result<String, RepoError> {
    let rel = Path::new(rel_path);
    if rel.is_absolute()
        || rel
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(RepoError::NotFound(rel_path.to_string()));
    }
    let full = root.join(rel);
    if !full.is_file() {
        return Ok(String::new());
    }
    Ok(std::fs::read_to_string(full)?)
}

/// Load `rel_path` from the worktree, or from `at` when `worktree` is false.
pub fn open_file(
    repo_path: &Path,
    rel_path: &str,
    at: Option<Oid>,
    worktree: bool,
) -> Result<OpenedFile, RepoError> {
    let repo = open_repo(repo_path)?;
    let text = if worktree {
        worktree_text(&repo, rel_path).unwrap_or_default()
    } else {
        let oid = at.ok_or_else(|| RepoError::NotFound("no commit selected".into()))?;
        blob_text(&repo, oid, rel_path).unwrap_or_default()
    };
    let diff = if worktree {
        diff_one(&repo, rel_path, false)
            .ok()
            .flatten()
            .or_else(|| diff_one(&repo, rel_path, true).ok().flatten())
    } else if let Some(oid) = at {
        diff_commit_path(&repo, oid, rel_path).ok().flatten()
    } else {
        None
    };
    let _ = (repo_path, at);
    let blame = Vec::new();
    Ok(OpenedFile {
        path: rel_path.to_string(),
        text,
        readonly: !worktree,
        worktree,
        diff,
        blame,
    })
}

fn blob_text(repo: &git2::Repository, oid: Oid, rel_path: &str) -> Result<String, RepoError> {
    let commit = repo.find_commit(oid_to_git(oid)?)?;
    let entry = commit.tree()?.get_path(Path::new(rel_path))?;
    let blob = repo.find_blob(entry.id())?;
    Ok(String::from_utf8_lossy(blob.content()).into_owned())
}

/// What to do with one worktree hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkAction {
    /// Copy the hunk from the worktree into the index.
    Stage,
    /// Drop the hunk from the index, restoring the HEAD version of those lines.
    Unstage,
    /// Drop the hunk from the worktree.
    Discard,
}

/// Diff `id` against its first parent, or an empty tree when it is a root.
pub fn diff_commit(repo_path: &Path, id: Oid) -> Result<Vec<FileDiff>, RepoError> {
    let repo = open_repo(repo_path)?;
    let commit = repo.find_commit(oid_to_git(id)?)?;
    let new_tree = commit.tree()?;
    let old_tree = if commit.parent_count() == 0 {
        None
    } else {
        Some(commit.parent(0)?.tree()?)
    };
    let diff = repo.diff_tree_to_tree(old_tree.as_ref(), Some(&new_tree), None)?;
    files_from_diff(&diff)
}

/// Diff the tree of `old_spec` against the tree of `new_spec`.
/// Specs are anything `rev-parse` accepts: hashes, `HEAD`, `origin/main`.
pub fn diff_specs(
    repo_path: &Path,
    old_spec: &str,
    new_spec: &str,
) -> Result<Vec<FileDiff>, RepoError> {
    let repo = open_repo(repo_path)?;
    let old = repo.revparse_single(old_spec)?.peel_to_tree()?;
    let new = repo.revparse_single(new_spec)?.peel_to_tree()?;
    let diff = repo.diff_tree_to_tree(Some(&old), Some(&new), None)?;
    files_from_diff(&diff)
}

/// Merge base of two revspecs, as a hex object id.
pub fn merge_base_spec(repo_path: &Path, left: &str, right: &str) -> Result<String, RepoError> {
    let repo = open_repo(repo_path)?;
    let left_id = repo.revparse_single(left)?.peel_to_commit()?.id();
    let right_id = repo.revparse_single(right)?.peel_to_commit()?.id();
    Ok(repo.merge_base(left_id, right_id)?.to_string())
}

/// Upstream of HEAD, or `origin/HEAD` when the branch has no tracking branch.
pub fn upstream_spec(repo_path: &Path) -> Result<Option<String>, RepoError> {
    let repo = open_repo(repo_path)?;
    let head = match repo.head() {
        Ok(head) => head,
        Err(err)
            if err.code() == git2::ErrorCode::UnbornBranch
                || err.code() == git2::ErrorCode::NotFound =>
        {
            return Ok(None);
        }
        Err(err) => return Err(err.into()),
    };
    let branch = git2::Branch::wrap(head);
    if let Ok(upstream) = branch.upstream() {
        if let Ok(Some(name)) = upstream.name() {
            return Ok(Some(name.to_string()));
        }
    }
    if repo.find_reference("refs/remotes/origin/HEAD").is_ok() {
        return Ok(Some("origin/HEAD".into()));
    }
    Ok(None)
}

/// Blob text at `rev` for `rel_path`. Missing blobs are an error.
pub fn blob_at(repo_path: &Path, rev: &str, rel_path: &str) -> Result<String, RepoError> {
    let repo = open_repo(repo_path)?;
    let oid = oid_from_git(repo.revparse_single(rev)?.peel_to_commit()?.id())?;
    blob_text(&repo, oid, rel_path)
}

fn same_path(left: &str, right: &str) -> bool {
    left.replace('\\', "/") == right.replace('\\', "/")
}

/// Diff one path. `staged` is HEAD against the index; otherwise index against the worktree.
fn diff_one(
    repo: &git2::Repository,
    rel: &str,
    staged: bool,
) -> Result<Option<FileDiff>, RepoError> {
    let mut opts = git2::DiffOptions::new();
    opts.pathspec(rel);
    opts.disable_pathspec_match(true);
    let diff = if staged {
        let head = repo.head()?.peel_to_tree()?;
        repo.diff_tree_to_index(Some(&head), None, Some(&mut opts))?
    } else {
        repo.diff_index_to_workdir(None, Some(&mut opts))?
    };
    Ok(files_from_diff(&diff)?
        .into_iter()
        .find(|file| same_path(&file.path, rel)))
}

fn diff_commit_path(
    repo: &git2::Repository,
    id: Oid,
    rel: &str,
) -> Result<Option<FileDiff>, RepoError> {
    let commit = repo.find_commit(oid_to_git(id)?)?;
    let new_tree = commit.tree()?;
    let old_tree = if commit.parent_count() == 0 {
        None
    } else {
        Some(commit.parent(0)?.tree()?)
    };
    let mut opts = git2::DiffOptions::new();
    opts.pathspec(rel);
    opts.disable_pathspec_match(true);
    let diff = repo.diff_tree_to_tree(old_tree.as_ref(), Some(&new_tree), Some(&mut opts))?;
    Ok(files_from_diff(&diff)?
        .into_iter()
        .find(|file| same_path(&file.path, rel)))
}

/// Unstaged changes: index against the worktree.
pub fn diff_worktree(repo_path: &Path) -> Result<Vec<FileDiff>, RepoError> {
    let repo = open_repo(repo_path)?;
    let diff = repo.diff_index_to_workdir(None, None)?;
    files_from_diff(&diff)
}

/// Staged changes: HEAD tree against the index.
pub fn diff_staged(repo_path: &Path) -> Result<Vec<FileDiff>, RepoError> {
    let repo = open_repo(repo_path)?;
    let head = repo.head()?.peel_to_tree()?;
    let diff = repo.diff_tree_to_index(Some(&head), None, None)?;
    files_from_diff(&diff)
}

/// Apply one hunk of the current worktree or staged diff.
pub fn apply_hunk(
    repo_path: &Path,
    path: &str,
    hunk_index: usize,
    action: HunkAction,
) -> Result<String, RepoError> {
    let files = match action {
        HunkAction::Stage | HunkAction::Discard => diff_worktree(repo_path)?,
        HunkAction::Unstage => diff_staged(repo_path)?,
    };
    let file = files
        .iter()
        .find(|file| file.path == path)
        .ok_or_else(|| RepoError::NotFound(format!("no diff for {path}")))?;
    let hunk = file
        .hunks
        .get(hunk_index)
        .ok_or_else(|| RepoError::NotFound(format!("hunk {hunk_index} in {path}")))?;
    let repo = open_repo(repo_path)?;
    match action {
        HunkAction::Stage => {
            let original = index_text(&repo, path)?;
            let next = splice_hunk(&original, hunk);
            write_index(&repo, path, &next)?;
            Ok(format!("Staged hunk {} in {path}", hunk_index + 1))
        }
        HunkAction::Unstage => {
            let original = index_text(&repo, path)?;
            let next = reverse_hunk(&original, hunk);
            write_index(&repo, path, &next)?;
            Ok(format!("Unstaged hunk {} in {path}", hunk_index + 1))
        }
        HunkAction::Discard => {
            let original = worktree_text(&repo, path)?;
            let next = reverse_hunk(&original, hunk);
            write_worktree(&repo, path, &next)?;
            Ok(format!("Discarded hunk {} in {path}", hunk_index + 1))
        }
    }
}

fn files_from_diff(diff: &git2::Diff) -> Result<Vec<FileDiff>, RepoError> {
    let mut files = Vec::new();
    let count = diff.deltas().len();
    for index in 0..count {
        let Some(patch) = git2::Patch::from_diff(diff, index)? else {
            continue;
        };
        let delta = patch.delta();
        let binary = delta.old_file().is_binary() || delta.new_file().is_binary();
        let (path, old_path) = delta_paths(&delta);
        let kind = map_delta(delta.status());
        let mut hunks = Vec::new();
        if !binary {
            for hunk_index in 0..patch.num_hunks() {
                let (hunk, line_count) = patch.hunk(hunk_index)?;
                let mut lines = Vec::new();
                for line_index in 0..line_count {
                    let line = patch.line_in_hunk(hunk_index, line_index)?;
                    let kind = match line.origin() {
                        '+' => DiffLineKind::Add,
                        '-' => DiffLineKind::Delete,
                        _ => DiffLineKind::Context,
                    };
                    let text = String::from_utf8_lossy(line.content())
                        .trim_end_matches(['\n', '\r'])
                        .to_string();
                    lines.push(DiffLine {
                        kind,
                        old_line: line.old_lineno(),
                        new_line: line.new_lineno(),
                        text,
                        word_ranges: Vec::new(),
                    });
                }
                mark_words(&mut lines);
                hunks.push(DiffHunk {
                    header: format!(
                        "@@ -{},{} +{},{} @@",
                        hunk.old_start(),
                        hunk.old_lines(),
                        hunk.new_start(),
                        hunk.new_lines()
                    ),
                    old_start: hunk.old_start(),
                    old_lines: hunk.old_lines(),
                    new_start: hunk.new_start(),
                    new_lines: hunk.new_lines(),
                    lines,
                });
            }
        }
        files.push(FileDiff {
            path,
            old_path,
            kind,
            binary,
            hunks,
        });
    }
    Ok(files)
}

fn mark_words(lines: &mut [DiffLine]) {
    let mut index = 0;
    while index < lines.len() {
        if lines[index].kind == DiffLineKind::Delete
            && lines.get(index + 1).is_some_and(|line| line.kind == DiffLineKind::Add)
        {
            let (old_ranges, new_ranges) = word_ranges(&lines[index].text, &lines[index + 1].text);
            lines[index].word_ranges = old_ranges;
            lines[index + 1].word_ranges = new_ranges;
            index += 2;
        } else {
            index += 1;
        }
    }
}

/// Byte ranges that changed, for the old string and the new string.
pub fn word_ranges(old: &str, new: &str) -> (Vec<(usize, usize)>, Vec<(usize, usize)>) {
    let diff = TextDiff::from_chars(old, new);
    let mut old_ranges = Vec::new();
    let mut new_ranges = Vec::new();
    let mut old_at = 0usize;
    let mut new_at = 0usize;
    for change in diff.iter_all_changes() {
        let value = change.value();
        let len = value.len();
        match change.tag() {
            ChangeTag::Equal => {
                old_at += len;
                new_at += len;
            }
            ChangeTag::Delete => {
                if len > 0 {
                    old_ranges.push((old_at, old_at + len));
                }
                old_at += len;
            }
            ChangeTag::Insert => {
                if len > 0 {
                    new_ranges.push((new_at, new_at + len));
                }
                new_at += len;
            }
        }
    }
    (old_ranges, new_ranges)
}

/// Replace the hunk's old span in `original` with the hunk's new lines.
pub fn splice_hunk(original: &str, hunk: &DiffHunk) -> String {
    let mut lines: Vec<&str> = split_lines(original);
    let start = hunk.old_start.saturating_sub(1) as usize;
    let remove = hunk.old_lines as usize;
    let replacement = new_side(hunk);
    let owned: Vec<String> = replacement;
    let start = start.min(lines.len());
    let end = (start + remove).min(lines.len());
    let mut out = Vec::new();
    out.extend_from_slice(&lines[..start]);
    for line in &owned {
        out.push(line.as_str());
    }
    out.extend_from_slice(&lines[end..]);
    let _ = &mut lines;
    join_lines(&out.iter().map(|line| (*line).to_string()).collect::<Vec<_>>(), original.ends_with('\n') || original.is_empty())
}

fn reverse_hunk(current: &str, hunk: &DiffHunk) -> String {
    let mut flipped = hunk.clone();
    std::mem::swap(&mut flipped.old_start, &mut flipped.new_start);
    std::mem::swap(&mut flipped.old_lines, &mut flipped.new_lines);
    for line in &mut flipped.lines {
        line.kind = match line.kind {
            DiffLineKind::Add => DiffLineKind::Delete,
            DiffLineKind::Delete => DiffLineKind::Add,
            DiffLineKind::Context => DiffLineKind::Context,
        };
        std::mem::swap(&mut line.old_line, &mut line.new_line);
    }
    splice_hunk(current, &flipped)
}

fn new_side(hunk: &DiffHunk) -> Vec<String> {
    hunk.lines
        .iter()
        .filter(|line| line.kind != DiffLineKind::Delete)
        .map(|line| line.text.clone())
        .collect()
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let trimmed = text.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return Vec::new();
    }
    trimmed.split('\n').map(|line| line.trim_end_matches('\r')).collect()
}

fn join_lines(lines: &[String], trailing_newline: bool) -> String {
    let mut out = lines.join("\n");
    if trailing_newline && !out.is_empty() {
        out.push('\n');
    }
    out
}

fn delta_paths(delta: &git2::DiffDelta) -> (String, Option<String>) {
    let new_path = delta
        .new_file()
        .path()
        .map(|path| path.to_string_lossy().into_owned());
    let old_path = delta
        .old_file()
        .path()
        .map(|path| path.to_string_lossy().into_owned());
    let path = new_path.clone().or(old_path.clone()).unwrap_or_default();
    let old_path = old_path.filter(|old| Some(old) != new_path.as_ref());
    (path, old_path)
}

fn map_delta(status: git2::Delta) -> ChangeKind {
    match status {
        git2::Delta::Added => ChangeKind::Added,
        git2::Delta::Deleted => ChangeKind::Deleted,
        git2::Delta::Renamed => ChangeKind::Renamed,
        git2::Delta::Copied => ChangeKind::Copied,
        git2::Delta::Typechange => ChangeKind::Typechange,
        git2::Delta::Modified => ChangeKind::Modified,
        _ => ChangeKind::Other,
    }
}

fn index_text(repo: &git2::Repository, path: &str) -> Result<String, RepoError> {
    let index = repo.index()?;
    match index.get_path(Path::new(path), 0) {
        Some(entry) => {
            let blob = repo.find_blob(entry.id)?;
            Ok(String::from_utf8_lossy(blob.content()).into_owned())
        }
        None => Ok(String::new()),
    }
}

fn worktree_text(repo: &git2::Repository, path: &str) -> Result<String, RepoError> {
    let root = repo
        .workdir()
        .ok_or_else(|| RepoError::NotFound("bare repository".into()))?;
    let full = root.join(path);
    if !full.exists() {
        return Ok(String::new());
    }
    Ok(std::fs::read_to_string(full)?)
}

fn write_index(repo: &git2::Repository, path: &str, text: &str) -> Result<(), RepoError> {
    let mut index = repo.index()?;
    let blob = repo.blob(text.as_bytes())?;
    let entry = index
        .get_path(Path::new(path), 0)
        .ok_or_else(|| RepoError::NotFound(format!("index entry {path}")))?;
    let mut updated = entry;
    updated.id = blob;
    updated.file_size = text.len() as u32;
    index.add(&updated)?;
    index.write()?;
    Ok(())
}

fn write_worktree(repo: &git2::Repository, path: &str, text: &str) -> Result<(), RepoError> {
    let root = repo
        .workdir()
        .ok_or_else(|| RepoError::NotFound("bare repository".into()))?;
    std::fs::write(root.join(path), text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[test]
    fn worktree_read_skips_git_and_rejects_escape() {
        let dir = std::env::temp_dir().join(format!(
            "cyanox-read-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src").join("app.json"), "{\"name\":1}\n").unwrap();
        let text = read_worktree_file(&dir, "src/app.json").unwrap();
        assert!(text.contains("name"));
        assert!(read_worktree_file(&dir, "../secret").is_err());
        assert!(read_worktree_file(&dir, "missing.json").unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn word_ranges_mark_the_changed_token() {
        let (old, new) = word_ranges("let value = 1;", "let value = 2;");
        assert_eq!(old, vec![(12, 13)]);
        assert_eq!(new, vec![(12, 13)]);
    }

    #[test]
    fn commit_diff_and_blame_see_the_second_edit() {
        let dir = std::env::temp_dir().join(format!(
            "cyanox-diff-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let repo = git2::Repository::init(&dir).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Tester").unwrap();
        config.set_str("user.email", "tester@example.com").unwrap();
        let write = |body: &str, message: &str| {
            std::fs::write(dir.join("note.txt"), body).unwrap();
            let mut index = repo.index().unwrap();
            index.add_path(std::path::Path::new("note.txt")).unwrap();
            index.write().unwrap();
            let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
            let sig = repo.signature().unwrap();
            let parents: Vec<git2::Commit> = repo
                .head()
                .ok()
                .and_then(|head| head.peel_to_commit().ok())
                .into_iter()
                .collect();
            let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
            repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parent_refs)
                .unwrap()
        };
        write("one\n", "first");
        let second = write("two\n", "second");
        let oid = crate::core::repo::oid_from_git(second).unwrap();
        let files = diff_commit(&dir, oid).unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0].hunks.iter().any(|hunk| {
            hunk.lines.iter().any(|line| line.text == "two" && line.kind == DiffLineKind::Add)
        }));
        let ranged = diff_specs(&dir, "HEAD~1", "HEAD").unwrap();
        assert_eq!(ranged.len(), 1);
        assert_eq!(ranged[0].path, "note.txt");
        let blame = crate::core::blame::blame_file(&dir, "note.txt", Some(oid)).unwrap();
        assert!(blame.iter().any(|line| line.summary == "second"));
        drop(repo);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn splice_replaces_only_the_hunk() {
        let hunk = DiffHunk {
            header: String::new(),
            old_start: 2,
            old_lines: 1,
            new_start: 2,
            new_lines: 1,
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Delete,
                    old_line: Some(2),
                    new_line: None,
                    text: "old".into(),
                    word_ranges: Vec::new(),
                },
                DiffLine {
                    kind: DiffLineKind::Add,
                    old_line: None,
                    new_line: Some(2),
                    text: "new".into(),
                    word_ranges: Vec::new(),
                },
            ],
        };
        assert_eq!(splice_hunk("a\nold\nc\n", &hunk), "a\nnew\nc\n");
    }
}