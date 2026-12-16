//! Repository snapshot loader. GPUI must not be imported from this module.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::thread;

use crate::core::Oid;

/// Failure while opening a repository or reading its history, status, or diffs.
#[derive(Debug, thiserror::Error)]
pub enum RepoError {
    /// [`git2::Repository::discover`] failed.
    #[error("failed to open repository at {path}: {source}")]
    Open {
        path: String,
        #[source]
        source: git2::Error,
    },
    /// libgit2 rejected the request.
    #[error(transparent)]
    Git(#[from] git2::Error),
    /// Filesystem failure outside libgit2.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Object id was not a 20-byte SHA-1.
    #[error("unsupported object hash")]
    UnsupportedHash,
    /// Revspec, commit, or other named object was missing.
    #[error("not found: {0}")]
    NotFound(String),
}

/// Bounds for [`load`].
#[derive(Clone, Debug)]
pub struct LoadOptions {
    pub commit_limit: Option<usize>,
    /// Branch, tag, or `"HEAD"`. `None` walks all refs.
    pub tip: Option<String>,
    /// Skip the worktree status scan. Large trees make that scan the slow part of open.
    pub skip_status: bool,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            commit_limit: None,
            tip: None,
            skip_status: false,
        }
    }
}

/// One commit in a [`RepoSnapshot`], newest-first.
#[derive(Clone, Debug)]
pub struct CommitInfo {
    pub id: Oid,
    pub parents: Vec<Oid>,
    pub author_name: String,
    pub author_email: String,
    pub committer_time: i64,
    pub summary: String,
    pub message: String,
}

/// A local or remote branch tip.
#[derive(Clone, Debug)]
pub struct BranchInfo {
    pub name: String,
    pub target: Oid,
    pub is_head: bool,
    pub is_remote: bool,
}

/// A tag peeled to a commit when the tag points at one.
#[derive(Clone, Debug)]
pub struct TagInfo {
    pub name: String,
    pub target: Oid,
}

/// One stash entry. `index` is the stash list position.
#[derive(Clone, Debug)]
pub struct StashInfo {
    pub index: usize,
    pub oid: Oid,
    pub message: String,
}

/// One bit of `git status` for a path. A path may carry more than one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatusKind {
    IndexNew,
    IndexModified,
    IndexDeleted,
    IndexRenamed,
    IndexTypechange,
    WorktreeNew,
    WorktreeModified,
    WorktreeDeleted,
    WorktreeRenamed,
    WorktreeTypechange,
    Ignored,
    Conflicted,
}

/// A path reported by status, with every flag that applies.
#[derive(Clone, Debug)]
pub struct StatusEntry {
    pub path: String,
    pub old_path: Option<String>,
    pub kinds: Vec<FileStatusKind>,
}

/// How a path changed between a commit and its first parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    Typechange,
    Other,
}

/// One file in a commit diff. Line counts come from the patch, not a rendered diff.
#[derive(Clone, Debug)]
pub struct FileChange {
    pub path: String,
    pub old_path: Option<String>,
    pub kind: ChangeKind,
    pub additions: u32,
    pub deletions: u32,
}

/// A point-in-time read of a repository.
///
/// `commits` is newest-first, in topological plus committer-time order, and is
/// truncated to [`LoadOptions::commit_limit`] when that limit is set.
#[derive(Clone, Debug)]
pub struct RepoSnapshot {
    pub path: PathBuf,
    pub head: Option<Oid>,
    pub head_name: Option<String>,
    pub commits: Vec<CommitInfo>,
    pub branches: Vec<BranchInfo>,
    pub tags: Vec<TagInfo>,
    pub stashes: Vec<StashInfo>,
    pub status: Vec<StatusEntry>,
    pub truncated: bool,
}

/// Discover `path` (a repo root or any subdirectory) and read a snapshot.
pub fn load(path: &Path, options: &LoadOptions) -> Result<RepoSnapshot, RepoError> {
    let mut repo = open_repo(path)?;
    let root = repository_path(&repo);
    let (head, head_name) = read_head(&repo)?;
    let (commits, truncated) = walk_commits(&repo, options)?;
    let branches = collect_branches(&repo)?;
    let tags = collect_tags(&repo)?;
    let status = if options.skip_status {
        Vec::new()
    } else {
        collect_status(&repo)?
    };
    let stashes = collect_stashes(&mut repo)?;
    Ok(RepoSnapshot {
        path: root,
        head,
        head_name,
        commits,
        branches,
        tags,
        stashes,
        status,
        truncated,
    })
}

/// Diff `id` against its first parent, or against an empty tree when it is a root.
pub fn commit_files(repo_path: &Path, id: Oid) -> Result<Vec<FileChange>, RepoError> {
    let repo = open_repo(repo_path)?;
    let git_oid = oid_to_git(id)?;
    let commit = match repo.find_commit(git_oid) {
        Ok(commit) => commit,
        Err(err) if err.code() == git2::ErrorCode::NotFound => {
            return Err(RepoError::NotFound(id.to_string()));
        }
        Err(err) => return Err(err.into()),
    };
    let new_tree = commit.tree()?;
    let old_tree = if commit.parent_count() == 0 {
        None
    } else {
        Some(commit.parent(0)?.tree()?)
    };
    let mut changes = Vec::new();
    diff_trees_by_id(
        &repo,
        old_tree.as_ref(),
        Some(&new_tree),
        &mut String::new(),
        &mut changes,
    )?;
    if changes.len() <= 40 {
        return diff_files_with_lines(&repo, old_tree.as_ref(), &new_tree);
    }
    Ok(changes)
}

fn diff_files_with_lines(
    repo: &git2::Repository,
    old_tree: Option<&git2::Tree>,
    new_tree: &git2::Tree,
) -> Result<Vec<FileChange>, RepoError> {
    let mut diff = repo.diff_tree_to_tree(old_tree, Some(new_tree), None)?;
    diff.find_similar(None)?;
    let mut changes = Vec::new();
    let count = diff.deltas().len();
    for index in 0..count {
        let (kind, path, old_path) = {
            let Some(delta) = diff.get_delta(index) else {
                continue;
            };
            let Some(kind) = map_delta(delta.status()) else {
                continue;
            };
            let (path, old_path) = delta_paths(&delta);
            (kind, path, old_path)
        };
        let (additions, deletions) = patch_line_counts(&diff, index)?;
        changes.push(FileChange {
            path,
            old_path,
            kind,
            additions,
            deletions,
        });
    }
    Ok(changes)
}

fn diff_trees_by_id(
    repo: &git2::Repository,
    old: Option<&git2::Tree>,
    new: Option<&git2::Tree>,
    prefix: &mut String,
    out: &mut Vec<FileChange>,
) -> Result<(), RepoError> {
    let old_len = old.map(|tree| tree.len()).unwrap_or(0);
    let new_len = new.map(|tree| tree.len()).unwrap_or(0);
    let mut left = 0;
    let mut right = 0;
    while left < old_len || right < new_len {
        let old_entry = if left < old_len {
            old.and_then(|tree| tree.get(left))
        } else {
            None
        };
        let new_entry = if right < new_len {
            new.and_then(|tree| tree.get(right))
        } else {
            None
        };
        let order = match (&old_entry, &new_entry) {
            (Some(before), Some(after)) => entry_name_cmp(before, after),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };
        match order {
            Ordering::Equal => {
                let before = old_entry.unwrap();
                let after = new_entry.unwrap();
                let before_id = before.id();
                let after_id = after.id();
                let before_mode = before.filemode();
                let after_mode = after.filemode();
                let before_tree = before.kind() == Some(git2::ObjectType::Tree);
                let after_tree = after.kind() == Some(git2::ObjectType::Tree);
                if before_id != after_id || before_mode != after_mode {
                    let name = before.name_bytes().to_vec();
                    emit_changed(
                        repo, prefix, &name, before_id, before_tree, after_id, after_tree, out,
                    )?;
                }
                left += 1;
                right += 1;
            }
            Ordering::Less => {
                let before = old_entry.unwrap();
                let id = before.id();
                let is_tree = before.kind() == Some(git2::ObjectType::Tree);
                let name = before.name_bytes().to_vec();
                emit_side(repo, prefix, &name, id, is_tree, false, out)?;
                left += 1;
            }
            Ordering::Greater => {
                let after = new_entry.unwrap();
                let id = after.id();
                let is_tree = after.kind() == Some(git2::ObjectType::Tree);
                let name = after.name_bytes().to_vec();
                emit_side(repo, prefix, &name, id, is_tree, true, out)?;
                right += 1;
            }
        }
    }
    Ok(())
}

fn emit_changed(
    repo: &git2::Repository,
    prefix: &mut String,
    name: &[u8],
    before_id: git2::Oid,
    before_tree: bool,
    after_id: git2::Oid,
    after_tree: bool,
    out: &mut Vec<FileChange>,
) -> Result<(), RepoError> {
    match (before_tree, after_tree) {
        (true, true) => {
            let mark = push_name(prefix, name);
            let old_tree = repo.find_tree(before_id)?;
            let new_tree = repo.find_tree(after_id)?;
            diff_trees_by_id(repo, Some(&old_tree), Some(&new_tree), prefix, out)?;
            prefix.truncate(mark);
        }
        (false, false) => out.push(file_change(prefix, name, ChangeKind::Modified)),
        _ => out.push(file_change(prefix, name, ChangeKind::Typechange)),
    }
    Ok(())
}

fn emit_side(
    repo: &git2::Repository,
    prefix: &mut String,
    name: &[u8],
    id: git2::Oid,
    is_tree: bool,
    added: bool,
    out: &mut Vec<FileChange>,
) -> Result<(), RepoError> {
    if is_tree {
        let mark = push_name(prefix, name);
        let tree = repo.find_tree(id)?;
        if added {
            diff_trees_by_id(repo, None, Some(&tree), prefix, out)?;
        } else {
            diff_trees_by_id(repo, Some(&tree), None, prefix, out)?;
        }
        prefix.truncate(mark);
    } else {
        out.push(file_change(
            prefix,
            name,
            if added { ChangeKind::Added } else { ChangeKind::Deleted },
        ));
    }
    Ok(())
}

fn file_change(prefix: &str, name: &[u8], kind: ChangeKind) -> FileChange {
    let mut path = String::with_capacity(prefix.len() + name.len() + 1);
    path.push_str(prefix);
    if !prefix.is_empty() {
        path.push('/');
    }
    path.push_str(&String::from_utf8_lossy(name));
    FileChange {
        path,
        old_path: None,
        kind,
        additions: 0,
        deletions: 0,
    }
}

fn push_name(prefix: &mut String, name: &[u8]) -> usize {
    let mark = prefix.len();
    if !prefix.is_empty() {
        prefix.push('/');
    }
    prefix.push_str(&String::from_utf8_lossy(name));
    mark
}

fn entry_name_cmp(before: &git2::TreeEntry<'_>, after: &git2::TreeEntry<'_>) -> Ordering {
    let before_dir = before.kind() == Some(git2::ObjectType::Tree);
    let after_dir = after.kind() == Some(git2::ObjectType::Tree);
    let left = before.name_bytes();
    let right = after.name_bytes();
    let len = left.len().min(right.len());
    let cmp = left[..len].cmp(&right[..len]);
    if cmp != Ordering::Equal {
        return cmp;
    }
    let left_next = if left.len() == len && before_dir {
        b'/'
    } else {
        left.get(len).copied().unwrap_or(0)
    };
    let right_next = if right.len() == len && after_dir {
        b'/'
    } else {
        right.get(len).copied().unwrap_or(0)
    };
    left_next.cmp(&right_next)
}

pub(crate) fn open_repo(path: &Path) -> Result<git2::Repository, RepoError> {
    git2::Repository::discover(path).map_err(|source| RepoError::Open {
        path: path.display().to_string(),
        source,
    })
}

fn repository_path(repo: &git2::Repository) -> PathBuf {
    repo.workdir().unwrap_or_else(|| repo.path()).to_path_buf()
}

pub(crate) fn oid_from_git(oid: git2::Oid) -> Result<Oid, RepoError> {
    let bytes = oid.as_bytes();
    if bytes.len() < 20 {
        return Err(RepoError::UnsupportedHash);
    }
    if bytes.len() != 20 {
        return Err(RepoError::UnsupportedHash);
    }
    let mut raw = [0u8; 20];
    raw.copy_from_slice(bytes);
    Ok(Oid(raw))
}

pub(crate) fn oid_to_git(oid: Oid) -> Result<git2::Oid, RepoError> {
    git2::Oid::from_bytes(&oid.0).map_err(|_| RepoError::UnsupportedHash)
}

fn read_head(repo: &git2::Repository) -> Result<(Option<Oid>, Option<String>), RepoError> {
    match repo.head() {
        Ok(head) => {
            let name = head.shorthand().ok().map(str::to_string);
            Ok((reference_oid(&head)?, name))
        }
        Err(err)
            if err.code() == git2::ErrorCode::UnbornBranch
                || err.code() == git2::ErrorCode::NotFound =>
        {
            Ok((None, None))
        }
        Err(err) => Err(err.into()),
    }
}

fn reference_oid(reference: &git2::Reference<'_>) -> Result<Option<Oid>, RepoError> {
    if let Some(oid) = reference.target() {
        return Ok(Some(oid_from_git(oid)?));
    }
    match reference.peel_to_commit() {
        Ok(commit) => Ok(Some(oid_from_git(commit.id())?)),
        Err(err)
            if err.code() == git2::ErrorCode::NotFound
                || err.code() == git2::ErrorCode::InvalidSpec =>
        {
            Ok(None)
        }
        Err(err) => Err(err.into()),
    }
}

fn walk_commits(
    repo: &git2::Repository,
    options: &LoadOptions,
) -> Result<(Vec<CommitInfo>, bool), RepoError> {
    let (oids, truncated) = list_walk_oids(repo, options)?;
    // Messages are built only for the page that will be returned.
    let commits = commits_from_oids(repo, &oids)?;
    Ok((commits, truncated))
}

fn commits_from_oids(
    repo: &git2::Repository,
    oids: &[git2::Oid],
) -> Result<Vec<CommitInfo>, RepoError> {
    // The graph walk does not open commit objects. One repo reading 5967
    // cold objects was the slow half. A few readers keep the same order.
    if oids.len() < 512 {
        return commits_from_oids_one(repo, oids);
    }
    let path = repository_path(repo);
    let workers = 4;
    let chunk = oids.len().div_ceil(workers);
    let mut slots: Vec<Option<Result<Vec<CommitInfo>, String>>> = (0..workers).map(|_| None).collect();
    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for (index, slice) in oids.chunks(chunk).enumerate() {
            let path = path.clone();
            let owned = slice.to_vec();
            handles.push(scope.spawn(move || {
                let parsed = (|| {
                    let repo = open_repo(&path)?;
                    commits_from_oids_one(&repo, &owned)
                })();
                (index, parsed.map_err(|err| err.to_string()))
            }));
        }
        for handle in handles {
            if let Ok((index, parsed)) = handle.join() {
                if let Some(slot) = slots.get_mut(index) {
                    *slot = Some(parsed);
                }
            }
        }
    });
    let mut commits = Vec::with_capacity(oids.len());
    for slot in slots {
        let Some(parsed) = slot else {
            return Err(RepoError::NotFound("commit parse stopped".into()));
        };
        commits.extend(parsed.map_err(RepoError::NotFound)?);
    }
    Ok(commits)
}

fn commits_from_oids_one(
    repo: &git2::Repository,
    oids: &[git2::Oid],
) -> Result<Vec<CommitInfo>, RepoError> {
    let mut commits = Vec::with_capacity(oids.len());
    for oid in oids {
        let commit = match repo.find_commit(*oid) {
            Ok(commit) => commit,
            Err(err) if err.code() == git2::ErrorCode::NotFound => {
                return Err(RepoError::NotFound(oid.to_string()));
            }
            Err(err) => return Err(err.into()),
        };
        commits.push(commit_info(&commit)?);
    }
    Ok(commits)
}

/// Children before parents, newest committer time first. One sort, not two.
fn list_walk_oids(
    repo: &git2::Repository,
    options: &LoadOptions,
) -> Result<(Vec<git2::Oid>, bool), RepoError> {
    let graph = load_commit_graph(repo);
    let tips = collect_tips(repo, options)?;
    if tips.is_empty() {
        return Ok((Vec::new(), false));
    }
    let discovered = discover_commits(repo, graph.as_ref(), &tips)?;
    if discovered.0.is_empty() {
        return Err(RepoError::NotFound("empty walk".to_string()));
    }
    let (oids, truncated) = emit_topo_time(&discovered, options.commit_limit)?;
    if oids.is_empty() && !truncated {
        return Err(RepoError::NotFound("empty walk".to_string()));
    }
    Ok((oids, truncated))
}

struct WalkNode {
    oid: git2::Oid,
    time: i64,
    parent_start: u32,
    parent_count: u16,
}

fn discover_commits(
    repo: &git2::Repository,
    graph: Option<&CommitGraph>,
    tips: &[git2::Oid],
) -> Result<(Vec<WalkNode>, Vec<u32>), RepoError> {
    let mut index = HashMap::with_capacity(
        graph.map(|graph| graph.index.len()).unwrap_or(0) + tips.len(),
    );
    let mut nodes = Vec::new();
    let mut parent_oids = Vec::new();
    let mut stack = tips.to_vec();
    while let Some(oid) = stack.pop() {
        if index.contains_key(&oid) {
            continue;
        }
        let parent_start = u32::try_from(parent_oids.len()).unwrap_or(u32::MAX);
        if parent_start == u32::MAX {
            return Err(RepoError::NotFound(oid.to_string()));
        }
        let time = push_parents(repo, graph, oid, &mut parent_oids)?;
        let added = parent_oids.len() - parent_start as usize;
        let parent_count = u16::try_from(added).map_err(|_| RepoError::NotFound(oid.to_string()))?;
        let node_index = u32::try_from(nodes.len()).map_err(|_| RepoError::NotFound(oid.to_string()))?;
        index.insert(oid, node_index);
        nodes.push(WalkNode {
            oid,
            time,
            parent_start,
            parent_count,
        });
        for parent in &parent_oids[parent_start as usize..] {
            if !index.contains_key(parent) {
                stack.push(*parent);
            }
        }
    }
    let mut parents = Vec::with_capacity(parent_oids.len());
    for parent in parent_oids {
        let Some(parent_index) = index.get(&parent).copied() else {
            return Err(RepoError::NotFound(parent.to_string()));
        };
        parents.push(parent_index);
    }
    Ok((nodes, parents))
}

fn push_parents(
    repo: &git2::Repository,
    graph: Option<&CommitGraph>,
    oid: git2::Oid,
    out: &mut Vec<git2::Oid>,
) -> Result<i64, RepoError> {
    if let Some(graph) = graph {
        if let Some((time, parents)) = graph.parents(&oid) {
            out.extend_from_slice(parents);
            return Ok(time);
        }
    }
    let commit = match repo.find_commit(oid) {
        Ok(commit) => commit,
        Err(err) if err.code() == git2::ErrorCode::NotFound => {
            return Err(RepoError::NotFound(oid.to_string()));
        }
        Err(err) => return Err(err.into()),
    };
    let time = commit.time().seconds();
    out.extend(commit.parent_ids());
    Ok(time)
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
struct Ready {
    time: i64,
    oid: git2::Oid,
    index: u32,
}

fn emit_topo_time(
    discovered: &(Vec<WalkNode>, Vec<u32>),
    limit: Option<usize>,
) -> Result<(Vec<git2::Oid>, bool), RepoError> {
    let (nodes, parents) = discovered;
    let mut children = vec![0u32; nodes.len()];
    for node in nodes {
        let start = node.parent_start as usize;
        let end = start + node.parent_count as usize;
        let Some(slice) = parents.get(start..end) else {
            return Err(RepoError::NotFound("empty walk".to_string()));
        };
        for &parent in slice {
            let Some(count) = children.get_mut(parent as usize) else {
                return Err(RepoError::NotFound("empty walk".to_string()));
            };
            *count += 1;
        }
    }
    let mut heap = BinaryHeap::new();
    for (index, node) in nodes.iter().enumerate() {
        if children[index] == 0 {
            heap.push(Ready {
                time: node.time,
                oid: node.oid,
                index: index as u32,
            });
        }
    }
    let mut oids = Vec::new();
    let mut truncated = false;
    while let Some(ready) = heap.pop() {
        if limit.is_some_and(|limit| oids.len() >= limit) {
            truncated = true;
            break;
        }
        oids.push(ready.oid);
        let node = &nodes[ready.index as usize];
        let start = node.parent_start as usize;
        let end = start + node.parent_count as usize;
        let Some(slice) = parents.get(start..end) else {
            return Err(RepoError::NotFound("empty walk".to_string()));
        };
        for &parent in slice {
            let Some(left) = children.get_mut(parent as usize) else {
                return Err(RepoError::NotFound("empty walk".to_string()));
            };
            if *left == 0 {
                return Err(RepoError::NotFound("empty walk".to_string()));
            }
            *left -= 1;
            if *left == 0 {
                let parent_node = &nodes[parent as usize];
                heap.push(Ready {
                    time: parent_node.time,
                    oid: parent_node.oid,
                    index: parent,
                });
            }
        }
    }
    if !truncated && oids.len() != nodes.len() {
        return Err(RepoError::NotFound("empty walk".to_string()));
    }
    Ok((oids, truncated))
}

fn collect_tips(
    repo: &git2::Repository,
    options: &LoadOptions,
) -> Result<Vec<git2::Oid>, RepoError> {
    if let Some(tip) = options.tip.as_deref() {
        return Ok(vec![resolve_tip(repo, tip)?]);
    }
    let mut tips = Vec::new();
    let mut seen = HashSet::new();
    // Heads already point at commits. Peeling each one reads the object.
    for (glob, peel) in [
        ("refs/heads/*", false),
        ("refs/tags/*", true),
        ("refs/stash/*", false),
    ] {
        append_glob_tips(repo, glob, peel, &mut tips, &mut seen)?;
    }
    // Remote tips are the slow glob: dozens of loose ref files, read one by one.
    // Packed refs and loose files are both kept. Loose wins, as git does.
    append_remote_tips(repo, &mut tips, &mut seen)?;
    match repo.head() {
        Ok(head) => {
            if let Some(oid) = reference_commit(&head, false)? {
                if seen.insert(oid) {
                    tips.push(oid);
                }
            }
        }
        Err(err)
            if err.code() == git2::ErrorCode::UnbornBranch
                || err.code() == git2::ErrorCode::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    Ok(tips)
}

fn append_walk_tips(
    repo: &git2::Repository,
    tips: &mut Vec<git2::Oid>,
    seen: &mut HashSet<git2::Oid>,
) -> Result<(), RepoError> {
    let references = repo.references()?;
    for item in references {
        let reference = item?;
        let Ok(name) = reference.name() else {
            continue;
        };
        let peel = if name.starts_with("refs/tags/") {
            true
        } else if name.starts_with("refs/heads/") || name.starts_with("refs/remotes/") {
            false
        } else {
            continue;
        };
        let Some(oid) = reference_commit(&reference, peel)? else {
            continue;
        };
        if seen.insert(oid) {
            tips.push(oid);
        }
    }
    Ok(())
}

fn append_remote_tips(
    repo: &git2::Repository,
    tips: &mut Vec<git2::Oid>,
    seen: &mut HashSet<git2::Oid>,
) -> Result<(), RepoError> {
    for oid in remote_tracking_oids(repo)? {
        if seen.insert(oid) {
            tips.push(oid);
        }
    }
    Ok(())
}

fn remote_tracking_oids(repo: &git2::Repository) -> Result<Vec<git2::Oid>, RepoError> {
    let git = repo.commondir();
    let mut direct = HashMap::new();
    if let Ok(text) = std::fs::read_to_string(git.join("packed-refs")) {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            let Some((hex, name)) = line.split_once(' ') else {
                continue;
            };
            if !name.starts_with("refs/remotes/") {
                continue;
            }
            if let Ok(oid) = git2::Oid::from_str(hex) {
                direct.insert(name.to_string(), oid);
            }
        }
    }
    let files = loose_remote_files(&git.join("refs").join("remotes"));
    let mut symbolic = Vec::new();
    for (name, body) in read_loose_refs(git, &files)? {
        let body = body.trim();
        if let Some(target) = body.strip_prefix("ref:") {
            symbolic.push((name, target.trim().to_string()));
            continue;
        }
        let Some(hex) = body.split_whitespace().next() else {
            continue;
        };
        if let Ok(oid) = git2::Oid::from_str(hex) {
            direct.insert(name, oid);
        }
    }
    let mut oids = Vec::with_capacity(direct.len());
    let mut seen = HashSet::new();
    for oid in direct.values().copied() {
        if seen.insert(oid) {
            oids.push(oid);
        }
    }
    for (_, target) in symbolic {
        let oid = if let Some(oid) = direct.get(&target).copied() {
            oid
        } else {
            match repo.refname_to_id(&target) {
                Ok(oid) => oid,
                Err(_) => continue,
            }
        };
        if seen.insert(oid) {
            oids.push(oid);
        }
    }
    Ok(oids)
}

fn loose_remote_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(listing) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in listing.flatten() {
            let path = item.path();
            let Ok(kind) = item.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                if path.is_file() {
                    files.push(path);
                }
                continue;
            }
            if kind.is_dir() {
                dirs.push(path);
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) == Some("lock") {
                continue;
            }
            files.push(path);
        }
    }
    files
}

fn read_loose_refs(git: &Path, files: &[PathBuf]) -> Result<Vec<(String, String)>, RepoError> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let workers = 8.min(files.len());
    let chunk = files.len().div_ceil(workers);
    let mut slots: Vec<Option<Vec<(String, String)>>> = (0..workers).map(|_| None).collect();
    let read = thread::scope(|scope| {
        let mut handles = Vec::new();
        for (index, slice) in files.chunks(chunk).enumerate() {
            let owned = slice.to_vec();
            let git = git.to_path_buf();
            handles.push(scope.spawn(move || {
                let mut local = Vec::with_capacity(owned.len());
                for path in owned {
                    let name = loose_ref_name(&git, &path)
                        .ok_or_else(|| std::io::Error::other(path.display().to_string()))?;
                    let body = std::fs::read_to_string(&path)?;
                    local.push((name, body));
                }
                Ok::<_, std::io::Error>((index, local))
            }));
        }
        for handle in handles {
            let (index, local) = handle
                .join()
                .map_err(|_| std::io::Error::other("remote ref read stopped"))??;
            if let Some(slot) = slots.get_mut(index) {
                *slot = Some(local);
            }
        }
        Ok::<_, std::io::Error>(())
    })?;
    let _ = read;
    let mut out = Vec::new();
    for slot in slots {
        let Some(local) = slot else {
            return Err(RepoError::NotFound("remote ref read stopped".into()));
        };
        out.extend(local);
    }
    Ok(out)
}

fn loose_ref_name(git: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(git).ok()?;
    let name = rel.to_string_lossy().replace('\\', "/");
    if name.starts_with("refs/") {
        Some(name)
    } else {
        None
    }
}

fn append_glob_tips(
    repo: &git2::Repository,
    glob: &str,
    peel: bool,
    tips: &mut Vec<git2::Oid>,
    seen: &mut HashSet<git2::Oid>,
) -> Result<(), RepoError> {
    let references = match repo.references_glob(glob) {
        Ok(references) => references,
        Err(err) if err.code() == git2::ErrorCode::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    for item in references {
        let reference = item?;
        let Some(oid) = reference_commit(&reference, peel)? else {
            continue;
        };
        if seen.insert(oid) {
            tips.push(oid);
        }
    }
    Ok(())
}

fn reference_commit(
    reference: &git2::Reference<'_>,
    peel: bool,
) -> Result<Option<git2::Oid>, RepoError> {
    if let Some(oid) = reference.target_peel() {
        return Ok(Some(oid));
    }
    if !peel {
        if let Some(oid) = reference.target() {
            return Ok(Some(oid));
        }
    }
    match reference.peel_to_commit() {
        Ok(commit) => Ok(Some(commit.id())),
        Err(err)
            if matches!(
                err.code(),
                git2::ErrorCode::NotFound
                    | git2::ErrorCode::InvalidSpec
                    | git2::ErrorCode::Invalid
                    | git2::ErrorCode::Peel
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(err.into()),
    }
}

fn resolve_tip(repo: &git2::Repository, tip: &str) -> Result<git2::Oid, RepoError> {
    let object = repo.revparse_single(tip).map_err(|err| {
        if err.code() == git2::ErrorCode::NotFound {
            RepoError::NotFound(tip.to_string())
        } else {
            RepoError::Git(err)
        }
    })?;
    let commit = object.peel_to_commit().map_err(|err| {
        if matches!(
            err.code(),
            git2::ErrorCode::NotFound | git2::ErrorCode::InvalidSpec | git2::ErrorCode::Invalid
        ) {
            RepoError::NotFound(tip.to_string())
        } else {
            RepoError::Git(err)
        }
    })?;
    Ok(commit.id())
}

/// On-disk commit-graph, either a single file or a `commit-graphs` chain.
///
/// libgit2 1.9 opens only `objects/info/commit-graph`. A chain lives in
/// `objects/info/commit-graphs/` and is not visible to that call. This reads
/// whichever file is already on disk and never writes one.
struct CommitGraph {
    index: HashMap<git2::Oid, u32>,
    times: Vec<i64>,
    parent_ofs: Vec<u32>,
    parent_oids: Vec<git2::Oid>,
}

impl CommitGraph {
    fn parents(&self, oid: &git2::Oid) -> Option<(i64, &[git2::Oid])> {
        let index = *self.index.get(oid)? as usize;
        let start = self.parent_ofs[index] as usize;
        let end = self.parent_ofs[index + 1] as usize;
        Some((self.times[index], &self.parent_oids[start..end]))
    }
}

fn load_commit_graph(repo: &git2::Repository) -> Option<CommitGraph> {
    let info = repo.commondir().join("objects").join("info");
    let chain_dir = info.join("commit-graphs");
    let chain_file = chain_dir.join("commit-graph-chain");
    if chain_file.is_file() {
        if let Some(graph) = load_commit_graph_chain(&chain_dir, &chain_file) {
            return Some(graph);
        }
    }
    let single = info.join("commit-graph");
    if single.is_file() {
        let bytes = std::fs::read(&single).ok()?;
        let layer = parse_graph_bytes(&bytes, 0)?;
        return assemble_graph(&[layer]);
    }
    None
}

fn load_commit_graph_chain(dir: &Path, chain_file: &Path) -> Option<CommitGraph> {
    let text = std::fs::read_to_string(chain_file).ok()?;
    let hashes: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if hashes.is_empty() {
        return None;
    }
    let mut layers = Vec::with_capacity(hashes.len());
    let mut base_commits = 0u32;
    for (index, hash) in hashes.iter().enumerate() {
        if hash.len() != 40 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let path = dir.join(format!("graph-{}.graph", hash.to_ascii_lowercase()));
        let bytes = std::fs::read(&path).ok()?;
        let layer = parse_graph_bytes(&bytes, base_commits)?;
        if layer.base_count as usize != index {
            return None;
        }
        if index > 0 && !base_hashes_match(&hashes[..index], &layer.base_hashes) {
            return None;
        }
        base_commits = base_commits.checked_add(u32::try_from(layer.oids.len()).ok()?)?;
        layers.push(layer);
    }
    assemble_graph(&layers)
}

fn base_hashes_match(expected: &[&str], got: &[[u8; 20]]) -> bool {
    if expected.len() != got.len() {
        return false;
    }
    expected.iter().zip(got).all(|(hex, bytes)| hex_eq(hex, bytes))
}

fn hex_eq(hex: &str, bytes: &[u8; 20]) -> bool {
    if hex.len() != 40 {
        return false;
    }
    let mut decoded = [0u8; 20];
    for (index, byte) in decoded.iter_mut().enumerate() {
        let start = index * 2;
        let Some(value) = u8::from_str_radix(&hex[start..start + 2], 16).ok() else {
            return false;
        };
        *byte = value;
    }
    decoded == *bytes
}

struct GraphLayer {
    oids: Vec<git2::Oid>,
    times: Vec<i64>,
    parents: Vec<Option<Vec<u32>>>,
    base_count: u8,
    base_hashes: Vec<[u8; 20]>,
}

const PARENT_NONE: u32 = 0x7000_0000;
const PARENT_LAST: u32 = 0x8000_0000;

fn parse_graph_bytes(bytes: &[u8], base_commits: u32) -> Option<GraphLayer> {
    if bytes.len() < 8 + 20 || &bytes[0..4] != b"CGPH" || bytes[4] != 1 || bytes[5] != 1 {
        return None;
    }
    let chunk_count = bytes[6] as usize;
    let base_count = bytes[7];
    let toc_len = chunk_count.checked_add(1)?.checked_mul(12)?;
    if bytes.len() < 8 + toc_len + 20 {
        return None;
    }
    let mut chunks = Vec::with_capacity(chunk_count + 1);
    for index in 0..=chunk_count {
        let off = 8 + index * 12;
        let id = [bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]];
        let pos = read_be_u64(bytes, off + 4)?;
        chunks.push((id, pos));
    }
    let trailer = bytes.len() - 20;
    let (last_id, last_pos) = chunks[chunk_count];
    if last_id != [0, 0, 0, 0] || last_pos as usize != trailer {
        return None;
    }
    let oidf = chunk_slice(bytes, &chunks, *b"OIDF")?;
    if oidf.len() != 256 * 4 {
        return None;
    }
    let mut fanout = [0u32; 256];
    for index in 0..256 {
        fanout[index] = read_be_u32(oidf, index * 4)?;
        if index > 0 && fanout[index] < fanout[index - 1] {
            return None;
        }
    }
    let commit_count = fanout[255] as usize;
    if commit_count == 0 {
        return None;
    }
    let max_pos = base_commits.checked_add(u32::try_from(commit_count).ok()?)?;
    let oidl = chunk_slice(bytes, &chunks, *b"OIDL")?;
    let cdat = chunk_slice(bytes, &chunks, *b"CDAT")?;
    if oidl.len() != commit_count * 20 || cdat.len() != commit_count * 36 {
        return None;
    }
    let edges = match chunk_slice(bytes, &chunks, *b"EDGE") {
        Some(edges) if edges.len() % 4 == 0 => edges,
        Some(_) => return None,
        None => &[],
    };
    let mut oids = Vec::with_capacity(commit_count);
    let mut times = Vec::with_capacity(commit_count);
    let mut parents = Vec::with_capacity(commit_count);
    let mut seen_first = [0u32; 256];
    let mut previous: Option<git2::Oid> = None;
    for index in 0..commit_count {
        let oid = git2::Oid::from_bytes(&oidl[index * 20..index * 20 + 20]).ok()?;
        if previous.is_some_and(|previous| oid <= previous) {
            return None;
        }
        previous = Some(oid);
        seen_first[oid.as_bytes()[0] as usize] += 1;
        let rec = index * 36;
        let p1 = read_be_u32(cdat, rec + 20)?;
        let p2 = read_be_u32(cdat, rec + 24)?;
        let generation = read_be_u32(cdat, rec + 28)?;
        let time_lo = read_be_u32(cdat, rec + 32)?;
        let time = (time_lo as u64) | (((generation as u64) & 3) << 32);
        oids.push(oid);
        times.push(time as i64);
        parents.push(decode_parents(p1, p2, edges, max_pos));
    }
    let mut running = 0u32;
    for index in 0..256 {
        running += seen_first[index];
        if running != fanout[index] {
            return None;
        }
    }
    let base_hashes = match chunk_slice(bytes, &chunks, *b"BASE") {
        Some(raw) => {
            if base_count == 0 || raw.len() != base_count as usize * 20 {
                return None;
            }
            let mut hashes = Vec::with_capacity(base_count as usize);
            for index in 0..base_count as usize {
                let mut hash = [0u8; 20];
                hash.copy_from_slice(&raw[index * 20..index * 20 + 20]);
                hashes.push(hash);
            }
            hashes
        }
        None if base_count == 0 => Vec::new(),
        None => return None,
    };
    Some(GraphLayer {
        oids,
        times,
        parents,
        base_count,
        base_hashes,
    })
}

fn chunk_slice<'a>(bytes: &'a [u8], chunks: &[([u8; 4], u64)], id: [u8; 4]) -> Option<&'a [u8]> {
    let index = chunks.iter().position(|(chunk_id, _)| *chunk_id == id)?;
    let start = usize::try_from(chunks[index].1).ok()?;
    let end = usize::try_from(chunks.get(index + 1)?.1).ok()?;
    bytes.get(start..end)
}

fn decode_parents(p1: u32, p2: u32, edges: &[u8], max_pos: u32) -> Option<Vec<u32>> {
    if p1 == PARENT_NONE {
        if p2 != PARENT_NONE {
            return None;
        }
        return Some(Vec::new());
    }
    if p1 & PARENT_LAST != 0 || p1 >= max_pos {
        return None;
    }
    let mut parents = vec![p1];
    if p2 == PARENT_NONE {
        return Some(parents);
    }
    if p2 & PARENT_LAST != 0 {
        let mut index = (p2 & !PARENT_LAST) as usize;
        loop {
            let value = read_be_u32(edges, index * 4)?;
            let pos = value & !PARENT_LAST;
            if pos >= max_pos {
                return None;
            }
            parents.push(pos);
            index += 1;
            if value & PARENT_LAST != 0 {
                break;
            }
        }
        return Some(parents);
    }
    if p2 >= max_pos {
        return None;
    }
    parents.push(p2);
    Some(parents)
}

fn assemble_graph(layers: &[GraphLayer]) -> Option<CommitGraph> {
    let mut all_oids = Vec::new();
    for layer in layers {
        all_oids.extend_from_slice(&layer.oids);
    }
    let mut index = HashMap::new();
    let mut times = Vec::new();
    let mut parent_ofs = vec![0u32];
    let mut parent_oids = Vec::new();
    for layer in layers {
        for (slot, oid) in layer.oids.iter().enumerate() {
            let Some(raw) = layer.parents.get(slot).and_then(Option::as_ref) else {
                continue;
            };
            let mut resolved = Vec::with_capacity(raw.len());
            let mut ok = true;
            for &pos in raw {
                let Some(parent) = all_oids.get(pos as usize).copied() else {
                    ok = false;
                    break;
                };
                resolved.push(parent);
            }
            if !ok || index.contains_key(oid) {
                continue;
            }
            let Some(slot_time) = layer.times.get(slot).copied() else {
                return None;
            };
            index.insert(*oid, u32::try_from(times.len()).ok()?);
            times.push(slot_time);
            parent_oids.extend(resolved);
            parent_ofs.push(u32::try_from(parent_oids.len()).ok()?);
        }
    }
    if index.is_empty() {
        return None;
    }
    Some(CommitGraph {
        index,
        times,
        parent_ofs,
        parent_oids,
    })
}

fn read_be_u32(bytes: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    Some(u32::from_be_bytes(bytes.get(off..end)?.try_into().ok()?))
}

fn read_be_u64(bytes: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    Some(u64::from_be_bytes(bytes.get(off..end)?.try_into().ok()?))
}

fn commit_info(commit: &git2::Commit<'_>) -> Result<CommitInfo, RepoError> {
    let id = oid_from_git(commit.id())?;
    let mut parents = Vec::with_capacity(commit.parent_count());
    for parent in commit.parent_ids() {
        parents.push(oid_from_git(parent)?);
    }
    let author = commit.author();
    let message = String::from_utf8_lossy(commit.message_bytes()).into_owned();
    // The first line is already in `message`. Do not copy the commit bytes again.
    let summary_end = message.find('\n').unwrap_or(message.len());
    let summary = message[..summary_end].to_string();
    Ok(CommitInfo {
        id,
        parents,
        author_name: String::from_utf8_lossy(author.name_bytes()).into_owned(),
        author_email: String::from_utf8_lossy(author.email_bytes()).into_owned(),
        committer_time: commit.time().seconds(),
        summary,
        message,
    })
}

fn collect_branches(repo: &git2::Repository) -> Result<Vec<BranchInfo>, RepoError> {
    // `repo.branches` opens each loose ref on one thread. The names and
    // targets are the same when read from packed-refs plus those files.
    branches_from_refs(repo)
}

/// Same branches as [`collect_branches`], without a libgit2 branch iterator.
fn branches_from_refs(repo: &git2::Repository) -> Result<Vec<BranchInfo>, RepoError> {
    let head = head_ref_name(repo);
    let mut branches = namespace_branches(repo, "refs/heads/", false, head.as_deref())?;
    branches.extend(namespace_branches(
        repo,
        "refs/remotes/",
        true,
        head.as_deref(),
    )?);
    Ok(branches)
}

fn head_ref_name(repo: &git2::Repository) -> Option<String> {
    let text = std::fs::read_to_string(repo.path().join("HEAD")).ok()?;
    text.trim().strip_prefix("ref:").map(|name| name.trim().to_string())
}

fn namespace_branches(
    repo: &git2::Repository,
    prefix: &str,
    remote: bool,
    head: Option<&str>,
) -> Result<Vec<BranchInfo>, RepoError> {
    let git = repo.commondir();
    let mut direct = HashMap::new();
    if let Ok(text) = std::fs::read_to_string(git.join("packed-refs")) {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            let Some((hex, name)) = line.split_once(' ') else {
                continue;
            };
            if !name.starts_with(prefix) {
                continue;
            }
            if let Ok(oid) = git2::Oid::from_str(hex) {
                direct.insert(name.to_string(), oid);
            }
        }
    }
    let tail = prefix.trim_start_matches("refs/");
    let files = loose_remote_files(&git.join("refs").join(tail));
    let mut symbolic = Vec::new();
    for (name, body) in read_loose_refs(git, &files)? {
        if !name.starts_with(prefix) {
            continue;
        }
        let body = body.trim();
        if let Some(target) = body.strip_prefix("ref:") {
            symbolic.push((name, target.trim().to_string()));
            continue;
        }
        let Some(hex) = body.split_whitespace().next() else {
            continue;
        };
        if let Ok(oid) = git2::Oid::from_str(hex) {
            direct.insert(name, oid);
        }
    }
    let mut branches = Vec::with_capacity(direct.len() + symbolic.len());
    for (name, oid) in &direct {
        let Some(short) = name.strip_prefix(prefix) else {
            continue;
        };
        branches.push(BranchInfo {
            name: short.to_string(),
            target: oid_from_git(*oid)?,
            is_head: head == Some(name.as_str()),
            is_remote: remote,
        });
    }
    for (name, target) in symbolic {
        let oid = if let Some(oid) = direct.get(&target).copied() {
            oid
        } else {
            match repo.refname_to_id(&target) {
                Ok(oid) => oid,
                Err(_) => continue,
            }
        };
        let Some(short) = name.strip_prefix(prefix) else {
            continue;
        };
        branches.push(BranchInfo {
            name: short.to_string(),
            target: oid_from_git(oid)?,
            is_head: head == Some(name.as_str()),
            is_remote: remote,
        });
    }
    Ok(branches)
}

fn collect_tags(repo: &git2::Repository) -> Result<Vec<TagInfo>, RepoError> {
    // tag_foreach lists every ref name, then looks each tag up again.
    // A tag glob reads only refs/tags. The peel is unchanged.
    let references = match repo.references_glob("refs/tags/*") {
        Ok(references) => references,
        Err(err) if err.code() == git2::ErrorCode::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    let mut tags = Vec::new();
    for item in references {
        let reference = item?;
        let name = tag_short_name(&reference);
        let direct = if let Some(oid) = reference.target() {
            oid
        } else {
            repo.refname_to_id(reference.name()?)?
        };
        let target = match repo.find_object(direct, None) {
            Ok(object) => match object.peel_to_commit() {
                Ok(commit) => oid_from_git(commit.id())?,
                Err(_) => oid_from_git(object.id())?,
            },
            Err(_) => oid_from_git(direct)?,
        };
        tags.push(TagInfo { name, target });
    }
    Ok(tags)
}

fn tag_short_name(reference: &git2::Reference<'_>) -> String {
    let name = String::from_utf8_lossy(reference.name_bytes());
    name.strip_prefix("refs/tags/")
        .unwrap_or(name.as_ref())
        .to_string()
}

fn collect_stashes(repo: &mut git2::Repository) -> Result<Vec<StashInfo>, RepoError> {
    let mut raw = Vec::new();
    repo.stash_foreach(|index, message, oid| {
        raw.push((index, message.to_string(), *oid));
        true
    })?;
    raw.into_iter()
        .map(|(index, message, oid)| {
            Ok(StashInfo {
                index,
                oid: oid_from_git(oid)?,
                message,
            })
        })
        .collect()
}

fn collect_status(repo: &git2::Repository) -> Result<Vec<StatusEntry>, RepoError> {
    let mut opts = git2::StatusOptions::new();
    opts.show(git2::StatusShow::IndexAndWorkdir)
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .renames_head_to_index(true)
        .renames_index_to_workdir(true)
        .update_index(false);
    let statuses = repo.statuses(Some(&mut opts))?;
    let mut entries = Vec::new();
    for entry in statuses.iter() {
        let kinds = status_kinds(entry.status());
        if kinds.is_empty() {
            continue;
        }
        let (path, old_path) = status_paths(&entry);
        entries.push(StatusEntry {
            path,
            old_path,
            kinds,
        });
    }
    Ok(entries)
}

fn status_kinds(status: git2::Status) -> Vec<FileStatusKind> {
    let mut kinds = Vec::new();
    if status.is_index_new() {
        kinds.push(FileStatusKind::IndexNew);
    }
    if status.is_index_modified() {
        kinds.push(FileStatusKind::IndexModified);
    }
    if status.is_index_deleted() {
        kinds.push(FileStatusKind::IndexDeleted);
    }
    if status.is_index_renamed() {
        kinds.push(FileStatusKind::IndexRenamed);
    }
    if status.is_index_typechange() {
        kinds.push(FileStatusKind::IndexTypechange);
    }
    if status.is_wt_new() {
        kinds.push(FileStatusKind::WorktreeNew);
    }
    if status.is_wt_modified() {
        kinds.push(FileStatusKind::WorktreeModified);
    }
    if status.is_wt_deleted() {
        kinds.push(FileStatusKind::WorktreeDeleted);
    }
    if status.is_wt_renamed() {
        kinds.push(FileStatusKind::WorktreeRenamed);
    }
    if status.is_wt_typechange() {
        kinds.push(FileStatusKind::WorktreeTypechange);
    }
    if status.is_ignored() {
        kinds.push(FileStatusKind::Ignored);
    }
    if status.is_conflicted() {
        kinds.push(FileStatusKind::Conflicted);
    }
    kinds
}

fn status_paths(entry: &git2::StatusEntry<'_>) -> (String, Option<String>) {
    let mut path = None;
    let mut old_path = None;
    for delta in [entry.index_to_workdir(), entry.head_to_index()]
        .into_iter()
        .flatten()
    {
        let new = delta.new_file().path().map(path_to_string);
        let old = delta.old_file().path().map(path_to_string);
        if path.is_none() {
            path = new.clone().or(old.clone());
        }
        if old_path.is_none() {
            if let (Some(old), Some(new)) = (old, new) {
                if old != new {
                    old_path = Some(old);
                }
            }
        }
    }
    let path = path.unwrap_or_else(|| String::from_utf8_lossy(entry.path_bytes()).into_owned());
    let old_path = old_path.filter(|old| old != &path);
    (path, old_path)
}

fn map_delta(delta: git2::Delta) -> Option<ChangeKind> {
    Some(match delta {
        git2::Delta::Added => ChangeKind::Added,
        git2::Delta::Modified => ChangeKind::Modified,
        git2::Delta::Deleted => ChangeKind::Deleted,
        git2::Delta::Renamed => ChangeKind::Renamed,
        git2::Delta::Copied => ChangeKind::Copied,
        git2::Delta::Typechange => ChangeKind::Typechange,
        git2::Delta::Ignored
        | git2::Delta::Untracked
        | git2::Delta::Unreadable
        | git2::Delta::Conflicted => ChangeKind::Other,
        git2::Delta::Unmodified => return None,
    })
}

fn delta_paths(delta: &git2::DiffDelta<'_>) -> (String, Option<String>) {
    let old = delta.old_file().path().map(path_to_string);
    let new = delta.new_file().path().map(path_to_string);
    let path = new.clone().or(old.clone()).unwrap_or_default();
    let old_path = old.filter(|old| old != &path);
    (path, old_path)
}

fn patch_line_counts(diff: &git2::Diff<'_>, index: usize) -> Result<(u32, u32), RepoError> {
    match git2::Patch::from_diff(diff, index)? {
        Some(patch) => {
            let (_context, additions, deletions) = patch.line_stats()?;
            Ok((as_u32(additions), as_u32(deletions)))
        }
        None => Ok((0, 0)),
    }
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn as_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        ChangeKind, FileStatusKind, LoadOptions, RepoError, commit_files, commits_from_oids, load,
        list_walk_oids, load_commit_graph, open_repo, resolve_tip,
    };
    use crate::core::Oid;

    fn history_root() -> Option<PathBuf> {
        let raw = std::env::var_os("CYANOX_HISTORY_REPO")?;
        let root = PathBuf::from(raw);
        if root.join(".git").is_dir() {
            Some(root)
        } else {
            None
        }
    }

    /// Temp repo root. Declare the `git2::Repository` after this value so it is
    /// dropped before the directory is removed.
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock")
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("cyanox-{label}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            remove_force(&self.path);
        }
    }

    fn remove_force(path: &Path) {
        fn clear_readonly(path: &Path) {
            let Ok(meta) = std::fs::symlink_metadata(path) else {
                return;
            };
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(path, perms);
            }
            if meta.file_type().is_dir() {
                if let Ok(entries) = std::fs::read_dir(path) {
                    for entry in entries.flatten() {
                        clear_readonly(&entry.path());
                    }
                }
            }
        }
        for _ in 0..8 {
            clear_readonly(path);
            if std::fs::remove_dir_all(path).is_ok() || !path.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    }

    fn init_repo(path: &Path) -> git2::Repository {
        let repo = git2::Repository::init(path).expect("init");
        let mut config = repo.config().expect("config");
        config
            .set_str("user.name", "cyanox")
            .expect("user.name");
        config
            .set_str("user.email", "cyanox@example.com")
            .expect("user.email");
        config.set_bool("core.autocrlf", false).expect("autocrlf");
        config.set_bool("core.filemode", false).expect("filemode");
        repo
    }

    fn commit_file(repo: &git2::Repository, rel: &str, contents: &str, message: &str) -> Oid {
        let workdir = repo.workdir().expect("workdir");
        std::fs::write(workdir.join(rel), contents).expect("write file");
        let mut index = repo.index().expect("index");
        index.add_path(Path::new(rel)).expect("index.add_path");
        index.write().expect("index.write");
        let tree_oid = index.write_tree().expect("write_tree");
        let tree = repo.find_tree(tree_oid).expect("tree");
        let signature =
            git2::Signature::now("cyanox", "cyanox@example.com").expect("signature");
        let parent = repo.head().ok().and_then(|head| head.peel_to_commit().ok());
        let parents: Vec<_> = parent.iter().collect();
        let oid = repo
            .commit(
                Some("HEAD"),
                &signature,
                &signature,
                message,
                &tree,
                &parents,
            )
            .expect("commit");
        Oid(oid.as_bytes().try_into().expect("sha1"))
    }

    #[test]
    fn discover_missing_path_returns_err() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("cyanox-missing-{}-{nanos}", std::process::id()));
        assert!(!path.exists());
        let err = load(&path, &LoadOptions::default());
        assert!(matches!(err, Err(RepoError::Open { .. })), "{err:?}");
    }

    #[test]
    fn load_two_commits_parent_head_and_local_branch() {
        let dir = TempDir::new("two-commits");
        let repo = init_repo(dir.path());
        commit_file(&repo, "file.txt", "one\n", "first");
        commit_file(&repo, "file.txt", "two\n", "second");
        drop(repo);

        let snap = load(dir.path(), &LoadOptions::default()).expect("load");
        assert_eq!(snap.commits.len(), 2);
        assert_eq!(snap.commits[0].summary, "second");
        assert_eq!(snap.commits[1].summary, "first");
        assert!(snap.commits[1].parents.is_empty());
        assert_eq!(snap.commits[0].parents, vec![snap.commits[1].id]);
        assert_eq!(snap.head, Some(snap.commits[0].id));
        assert!(!snap.truncated);
        assert!(
            snap.branches.iter().any(|branch| {
                !branch.is_remote && branch.is_head && snap.head == Some(branch.target)
            }),
            "expected a local HEAD branch, got {:?}",
            snap.branches
        );

        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).expect("nested");
        let from_sub = load(&nested, &LoadOptions::default()).expect("discover subdirectory");
        assert_eq!(from_sub.commits.len(), 2);
        assert_eq!(from_sub.head, snap.head);

        let tipped = load(
            dir.path(),
            &LoadOptions {
                tip: Some("HEAD".to_string()),
                ..LoadOptions::default()
            },
        )
        .expect("tip");
        assert_eq!(tipped.commits.len(), 2);
        assert_eq!(tipped.head, snap.head);
        let missing = load(
            dir.path(),
            &LoadOptions {
                tip: Some("refs/heads/does-not-exist".to_string()),
                ..LoadOptions::default()
            },
        );
        assert!(
            matches!(missing, Err(RepoError::NotFound(_))),
            "{missing:?}"
        );
    }

    #[test]
    fn lightweight_tag_v1_is_listed() {
        let dir = TempDir::new("tag");
        let repo = init_repo(dir.path());
        let oid = commit_file(&repo, "file.txt", "one\n", "first");
        {
            let object = repo
                .find_object(git2::Oid::from_bytes(&oid.0).expect("oid"), None)
                .expect("object");
            repo.tag_lightweight("v1", &object, false).expect("tag");
        }
        drop(repo);

        let snap = load(dir.path(), &LoadOptions::default()).expect("load");
        assert!(
            snap.tags
                .iter()
                .any(|tag| tag.name == "v1" && tag.target == oid),
            "expected lightweight tag v1, got {:?}",
            snap.tags
        );
    }

    #[test]
    fn annotated_and_nested_tags_keep_their_commits() {
        let dir = TempDir::new("tags-peel");
        let repo = init_repo(dir.path());
        let oid = commit_file(&repo, "file.txt", "one\n", "first");
        {
            let object = repo
                .find_object(git2::Oid::from_bytes(&oid.0).expect("oid"), None)
                .expect("object");
            let signature =
                git2::Signature::now("cyanox", "cyanox@example.com").expect("signature");
            repo.tag("v1", &object, &signature, "release\n", false)
                .expect("annotated");
            repo.tag_lightweight("release/v2", &object, false)
                .expect("nested");
        }
        drop(repo);

        let snap = load(dir.path(), &LoadOptions::default()).expect("load");
        assert_eq!(snap.tags.len(), 2, "tags dropped: {:?}", snap.tags);
        assert!(
            snap.tags
                .iter()
                .any(|tag| tag.name == "v1" && tag.target == oid),
            "annotated tag did not peel, got {:?}",
            snap.tags
        );
        assert!(
            snap.tags
                .iter()
                .any(|tag| tag.name == "release/v2" && tag.target == oid),
            "nested tag dropped, got {:?}",
            snap.tags
        );
    }

    #[test]
    fn remote_only_commit_stays_in_the_walk() {
        let dir = TempDir::new("remote-tip");
        let repo = init_repo(dir.path());
        let first = commit_file(&repo, "a.txt", "a\n", "first");
        let second = commit_file(&repo, "b.txt", "b\n", "second");
        let head_name = repo.head().expect("head").name().expect("head name").to_string();
        repo.reference(
            "refs/remotes/origin/feature",
            git2::Oid::from_bytes(&second.0).expect("oid"),
            true,
            "remote",
        )
        .expect("remote ref");
        repo.reference(
            &head_name,
            git2::Oid::from_bytes(&first.0).expect("oid"),
            true,
            "reset",
        )
        .expect("reset head");
        drop(repo);

        let snap = load(dir.path(), &LoadOptions::default()).expect("load");
        assert!(
            snap.commits.iter().any(|commit| commit.id == second),
            "remote tip dropped, got {:?}",
            snap.commits.iter().map(|commit| commit.summary.clone()).collect::<Vec<_>>()
        );
        assert!(snap.commits.iter().any(|commit| commit.id == first));
    }

    #[test]
    fn untracked_file_is_worktree_new() {
        let dir = TempDir::new("status");
        let repo = init_repo(dir.path());
        commit_file(&repo, "file.txt", "one\n", "first");
        std::fs::write(dir.path().join("other.txt"), "untracked\n").expect("other.txt");
        drop(repo);

        let snap = load(dir.path(), &LoadOptions::default()).expect("load");
        let entry = snap
            .status
            .iter()
            .find(|entry| entry.path == "other.txt")
            .unwrap_or_else(|| panic!("missing other.txt in {:?}", snap.status));
        assert!(
            entry.kinds.contains(&FileStatusKind::WorktreeNew),
            "{entry:?}"
        );
    }

    #[test]
    fn commit_files_missing_repo_and_bad_oid_fail_closed() {
        let missing_path = std::env::temp_dir().join(format!(
            "cyanox-missing-repo-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let missing = commit_files(&missing_path, Oid::from_bytes([0x11; 20]));
        let shown = missing
            .as_ref()
            .err()
            .map(|err| err.to_string())
            .unwrap_or_default();
        eprintln!("missing repo: {shown}");
        assert!(shown.len() < 500, "error unbounded: {shown}");
        assert!(matches!(missing, Err(RepoError::Open { .. })), "{missing:?}");

        let dir = TempDir::new("bad-oid");
        let _repo = init_repo(dir.path());
        let bad = commit_files(dir.path(), Oid::from_bytes([0xab; 20]));
        let shown = bad
            .as_ref()
            .err()
            .map(|err| err.to_string())
            .unwrap_or_default();
        eprintln!("bad oid: {shown}");
        assert!(shown.len() < 500, "error unbounded: {shown}");
        assert!(matches!(bad, Err(RepoError::NotFound(_))), "{bad:?}");
    }

    #[test]
    fn commit_files_second_commit_is_modified() {
        let dir = TempDir::new("files");
        let repo = init_repo(dir.path());
        commit_file(&repo, "file.txt", "one\n", "first");
        let second = commit_file(&repo, "file.txt", "two\n", "second");
        drop(repo);

        let files = commit_files(dir.path(), second).expect("commit_files");
        let change = files
            .iter()
            .find(|change| change.path == "file.txt")
            .unwrap_or_else(|| panic!("missing file.txt in {files:?}"));
        assert_eq!(change.kind, ChangeKind::Modified);
        assert!(change.additions > 0 || change.deletions > 0, "{change:?}");
    }

    #[test]
    fn commit_limit_keeps_newest_and_marks_truncated() {
        let dir = TempDir::new("limit");
        let repo = init_repo(dir.path());
        commit_file(&repo, "file.txt", "one\n", "first");
        commit_file(&repo, "file.txt", "two\n", "second");
        drop(repo);

        let snap = load(
            dir.path(),
            &LoadOptions {
                commit_limit: Some(1),
                ..LoadOptions::default()
            },
        )
        .expect("load");
        assert_eq!(snap.commits.len(), 1);
        assert_eq!(snap.commits[0].summary, "second");
        assert!(snap.truncated);
    }

    #[test]
    fn load_does_not_write_commit_graph() {
        let dir = TempDir::new("no-graph-write");
        let repo = init_repo(dir.path());
        commit_file(&repo, "file.txt", "one\n", "first");
        drop(repo);
        load(dir.path(), &LoadOptions::default()).expect("load");
        let info = dir.path().join(".git").join("objects").join("info");
        assert!(!info.join("commit-graph").exists());
        assert!(!info.join("commit-graphs").exists());
    }

    #[test]
    #[ignore = "times the local history repo walk; not part of the default suite"]
    fn history_walk_list_and_parse_are_timed() {
        let Some(root_buf) = history_root() else {
            eprintln!("CYANOX_HISTORY_REPO is unset");
            return;
        };
        let root = root_buf.as_path();
        let repo = open_repo(root).expect("open");
        assert!(
            load_commit_graph(&repo).is_some(),
            "on-disk commit-graph was not read"
        );
        let options = LoadOptions::default();
        let listed = std::time::Instant::now();
        let (oids, truncated) = list_walk_oids(&repo, &options).expect("list");
        let list_time = listed.elapsed();
        let parsed = std::time::Instant::now();
        let commits = commits_from_oids(&repo, &oids).expect("parse");
        eprintln!(
            "walk parts list={list_time:?} parse={:?} commits={}",
            parsed.elapsed(),
            commits.len()
        );
        assert!(!truncated);
        assert!(!commits.is_empty(), "empty walk");
        for sample in [0usize, commits.len() / 2, commits.len() - 1] {
            let commit = repo.find_commit(oids[sample]).expect("sample");
            let git_summary = commit
                .summary_bytes()
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .unwrap_or_default();
            assert_eq!(commits[sample].summary, git_summary, "summary changed at {sample}");
            assert_eq!(
                commits[sample].message,
                String::from_utf8_lossy(commit.message_bytes()).into_owned(),
                "message dropped at {sample}"
            );
        }
        let expected = revwalk_oids(&repo, &options).expect("revwalk");
        assert_same_commit_set(&oids, &expected);
    }

    fn assert_same_commit_set(got: &[git2::Oid], want: &[git2::Oid]) {
        use std::collections::HashSet;
        let mut got_sorted = got.to_vec();
        let mut want_sorted = want.to_vec();
        got_sorted.sort_unstable();
        want_sorted.sort_unstable();
        if got_sorted == want_sorted {
            return;
        }
        let got_set: HashSet<_> = got.iter().copied().collect();
        let want_set: HashSet<_> = want.iter().copied().collect();
        let missing: Vec<_> = want
            .iter()
            .filter(|oid| !got_set.contains(*oid))
            .take(8)
            .collect();
        let extra: Vec<_> = got
            .iter()
            .filter(|oid| !want_set.contains(*oid))
            .take(8)
            .collect();
        panic!(
            "commit set changed got {} want {} missing {missing:?} extra {extra:?}",
            got.len(),
            want.len()
        );
    }

    fn revwalk_oids(
        repo: &git2::Repository,
        options: &LoadOptions,
    ) -> Result<Vec<git2::Oid>, RepoError> {
        let mut walk = repo.revwalk()?;
        walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)?;
        if let Some(tip) = options.tip.as_deref() {
            walk.push(resolve_tip(repo, tip)?)?;
        } else {
            for glob in [
                "refs/heads/*",
                "refs/remotes/*",
                "refs/tags/*",
                "refs/stash",
            ] {
                match walk.push_glob(glob) {
                    Ok(()) => {}
                    Err(err) if err.code() == git2::ErrorCode::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
            match walk.push_head() {
                Ok(()) => {}
                Err(err)
                    if err.code() == git2::ErrorCode::NotFound
                        || err.code() == git2::ErrorCode::UnbornBranch => {}
                Err(err) => return Err(err.into()),
            }
        }
        let mut oids = Vec::new();
        for item in walk {
            oids.push(item?);
        }
        if oids.is_empty() {
            return Err(RepoError::NotFound("empty walk".to_string()));
        }
        Ok(oids)
    }
}
