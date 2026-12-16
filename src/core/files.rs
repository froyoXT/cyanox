//! Working-tree folder listing. Skips VCS and build junk so the sidebar stays usable.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

use crate::core::repo::RepoError;

/// One file or directory relative to the worktree root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    /// Child names have been read. Files are always loaded.
    pub loaded: bool,
    pub children: Vec<TreeEntry>,
}

const SKIP: &[&str] = &[
    ".git", "target", "node_modules", ".vs", ".alpackages", ".snapshot",
];
const DIR_CAP: usize = 400;
const INDEX_CAP: usize = 60_000;

/// One level of `root`. Directories are not walked until [`list_dir`].
pub fn read_worktree(root: &Path) -> Result<Vec<TreeEntry>, RepoError> {
    list_dir(root, "")
}

/// Immediate children of `relative`, or of `root` when `relative` is empty.
pub fn list_dir(root: &Path, relative: &str) -> Result<Vec<TreeEntry>, RepoError> {
    let absolute = if relative.is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    };
    let listing = fs::read_dir(&absolute)?;
    let mut entries = Vec::new();
    for item in listing {
        if entries.len() >= DIR_CAP {
            break;
        }
        let item = item?;
        let name = item.file_name().to_string_lossy().into_owned();
        if SKIP.contains(&name.as_str()) {
            continue;
        }
        let path = if relative.is_empty() {
            name.clone()
        } else {
            format!("{relative}/{name}")
        };
        let is_dir = item.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        entries.push(TreeEntry {
            name,
            path,
            is_dir,
            loaded: !is_dir,
            children: Vec::new(),
        });
    }
    sort_tree(&mut entries);
    Ok(entries)
}

/// File name index for quick open. Skips VCS and build directories. Capped.
/// Top-level directories are walked on a few threads. The file set is the same
/// as a single-thread walk; order is not.
pub fn index_paths(root: &Path) -> Result<Vec<IndexedFile>, RepoError> {
    let (mut files, mut dirs) = read_index_dir(root, "");
    let workers = thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(4)
        .clamp(2, 8);
    // The history tree hides 11k files under one top-level directory.
    // Expand until the jobs can fill the workers. The file set does not change.
    let mut depth = 0;
    while dirs.len() < workers.saturating_mul(2) && depth < 4 && !dirs.is_empty() {
        let mut next = Vec::new();
        for (path, rel) in dirs {
            let (found, subdirs) = read_index_dir(&path, &rel);
            files.extend(found);
            next.extend(subdirs);
            if files.len() >= INDEX_CAP {
                files.truncate(INDEX_CAP);
                next.clear();
                break;
            }
        }
        dirs = next;
        depth += 1;
    }
    let mut chunks: Vec<Vec<(PathBuf, String)>> = (0..workers).map(|_| Vec::new()).collect();
    for (index, dir) in dirs.into_iter().enumerate() {
        chunks[index % workers].push(dir);
    }
    let mut parts = Vec::with_capacity(workers);
    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for chunk in chunks {
            handles.push(scope.spawn(move || {
                let mut local = Vec::new();
                for (path, rel) in chunk {
                    if local.len() >= INDEX_CAP {
                        break;
                    }
                    index_tree(&path, &rel, &mut local);
                }
                local
            }));
        }
        for handle in handles {
            if let Ok(local) = handle.join() {
                parts.push(local);
            }
        }
    });
    for part in parts {
        files.extend(part);
        if files.len() >= INDEX_CAP {
            files.truncate(INDEX_CAP);
            break;
        }
    }
    Ok(files)
}

/// Tracked paths only. No status scan.
fn index_tracked(root: &Path) -> Option<Vec<IndexedFile>> {
    let repo = git2::Repository::discover(root).ok()?;
    let index = repo.index().ok()?;
    let mut files = Vec::with_capacity(index.len().min(INDEX_CAP));
    let mut seen = HashSet::new();
    for entry in index.iter() {
        if files.len() >= INDEX_CAP {
            break;
        }
        let path = String::from_utf8_lossy(&entry.path).replace('\\', "/");
        if path.split('/').any(|segment| is_skipped_name(segment)) {
            continue;
        }
        push_indexed(&mut files, &mut seen, path);
    }
    if files.is_empty() { None } else { Some(files) }
}

/// Tracked index paths plus untracked worktree files. None when `root` is not a repo.
fn index_from_git(root: &Path) -> Option<Vec<IndexedFile>> {
    let repo = git2::Repository::discover(root).ok()?;
    let index = repo.index().ok()?;
    let mut files = Vec::with_capacity(index.len().min(INDEX_CAP));
    let mut seen = HashSet::new();
    for entry in index.iter() {
        if files.len() >= INDEX_CAP {
            break;
        }
        let path = String::from_utf8_lossy(&entry.path).replace('\\', "/");
        if path.split('/').any(|segment| is_skipped_name(segment)) {
            continue;
        }
        push_indexed(&mut files, &mut seen, path);
    }
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .update_index(false);
    if let Ok(statuses) = repo.statuses(Some(&mut opts)) {
        for entry in statuses.iter() {
            if files.len() >= INDEX_CAP {
                break;
            }
            if !entry.status().is_wt_new() {
                continue;
            }
            let Ok(path) = entry.path() else {
                continue;
            };
            let path = path.replace('\\', "/");
            if path.split('/').any(|segment| is_skipped_name(segment)) {
                continue;
            }
            push_indexed(&mut files, &mut seen, path);
        }
    }
    if files.is_empty() { None } else { Some(files) }
}

fn is_skipped_name(name: &str) -> bool {
    SKIP.iter().any(|skip| *skip == name)
}

fn push_indexed(files: &mut Vec<IndexedFile>, seen: &mut HashSet<String>, path: String) {
    if !seen.insert(path.clone()) {
        return;
    }
    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
    files.push(IndexedFile {
        name_fold: name.to_lowercase(),
        name,
        path,
    });
}

fn index_tree(dir: &Path, rel: &str, out: &mut Vec<IndexedFile>) {
    if out.len() >= INDEX_CAP {
        return;
    }
    let (files, subdirs) = read_index_dir(dir, rel);
    out.extend(files);
    for (path, child) in subdirs {
        if out.len() >= INDEX_CAP {
            break;
        }
        index_tree(&path, &child, out);
    }
}

fn read_index_dir(dir: &Path, rel: &str) -> (Vec<IndexedFile>, Vec<(PathBuf, String)>) {
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    let Ok(listing) = fs::read_dir(dir) else {
        return (files, subdirs);
    };
    for item in listing.flatten() {
        let os_name = item.file_name();
        if is_skipped(&os_name) {
            continue;
        }
        let Ok(kind) = item.file_type() else {
            continue;
        };
        // Symlinks are not followed, so `..` junctions cannot escape the tree.
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            let mut abs = dir.to_path_buf();
            abs.push(&os_name);
            let name = os_name.to_string_lossy();
            subdirs.push((abs, push_rel(rel, &name)));
            continue;
        }
        let name = os_name.to_string_lossy().into_owned();
        files.push(IndexedFile {
            path: push_rel(rel, &name),
            name_fold: fold_name(&name),
            name,
        });
    }
    (files, subdirs)
}

fn is_skipped(name: &std::ffi::OsStr) -> bool {
    SKIP.iter().any(|skip| name == *skip)
}

fn push_rel(parent: &str, name: &str) -> String {
    let mut rel =
        String::with_capacity(parent.len() + usize::from(!parent.is_empty()) + name.len());
    if !parent.is_empty() {
        rel.push_str(parent);
        rel.push('/');
    }
    rel.push_str(name);
    rel
}

fn fold_name(name: &str) -> String {
    if name.is_ascii() {
        name.to_ascii_lowercase()
    } else {
        name.to_lowercase()
    }
}
/// A path stored for name search. `name_fold` is lowercase so keystrokes do not allocate.
#[derive(Clone, Debug)]
pub struct IndexedFile {
    pub path: String,
    pub name: String,
    pub name_fold: String,
}

/// One quick-open row.
#[derive(Clone, Debug)]
pub struct FileHit {
    pub path: String,
    pub name: String,
    pub dir: String,
    pub recent: bool,
}

/// Split a trailing `:line` from a quick-open query.
pub fn split_goto(raw: &str) -> (&str, Option<u32>) {
    let raw = raw.trim();
    if let Some((left, right)) = raw.rsplit_once(':') {
        if !left.is_empty()
            && !right.is_empty()
            && right.chars().all(|ch| ch.is_ascii_digit())
            && let Ok(line) = right.parse::<u32>()
            && line > 0
        {
            return (left.trim(), Some(line));
        }
    }
    (raw, None)
}

/// Filename trigram index. A query of 3+ characters only scores names that share its first trigram.
#[derive(Clone, Debug, Default)]
pub struct NameIndex {
    files: Vec<IndexedFile>,
    trigrams: HashMap<u32, Vec<u32>>,
}

impl NameIndex {
    pub fn build(files: Vec<IndexedFile>) -> Self {
        let mut trigrams: HashMap<u32, Vec<u32>> = HashMap::new();
        for (index, file) in files.iter().enumerate() {
            let bytes = file.name_fold.as_bytes();
            if bytes.len() < 3 {
                continue;
            }
            for start in 0..=bytes.len() - 3 {
                let key = trigram_key(&bytes[start..start + 3]);
                trigrams.entry(key).or_default().push(index as u32);
            }
        }
        Self { files, trigrams }
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn paths(&self) -> Vec<String> {
        self.files.iter().map(|file| file.path.clone()).collect()
    }

    pub fn search(&self, query: &str, recent: &[String], limit: usize) -> Vec<FileHit> {
        if limit == 0 {
            return Vec::new();
        }
        let query = query.trim();
        if query.is_empty() {
            return recent.iter().take(limit).map(|path| hit_from_path(path, true)).collect();
        }
        let fold = query.to_lowercase();
        let bytes = fold.as_bytes();
        if bytes.len() >= 3 {
            if let Some(candidates) = self.trigrams.get(&trigram_key(&bytes[..3])) {
                return score_candidates(&self.files, candidates, &fold, recent, limit);
            }
        }
        search_files(&self.files, &fold, recent, limit)
    }
}

fn trigram_key(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2])
}

fn score_candidates(
    files: &[IndexedFile],
    candidates: &[u32],
    fold: &str,
    recent: &[String],
    limit: usize,
) -> Vec<FileHit> {
    let mut best: Vec<(i32, usize)> = Vec::new();
    for index in candidates.iter().map(|index| *index as usize) {
        let Some(file) = files.get(index) else {
            continue;
        };
        let mut score = score_name(&file.name_fold, &file.path, fold);
        if score == 0 {
            continue;
        }
        if recent.iter().any(|path| path == &file.path) {
            score += 20;
        }
        consider(&mut best, score, index, limit);
    }
    best.into_iter()
        .map(|(_, index)| {
            let file = &files[index];
            let recent_hit = recent.iter().any(|path| path == &file.path);
            let (name, dir) = split_owned(&file.path);
            FileHit {
                path: file.path.clone(),
                name,
                dir,
                recent: recent_hit,
            }
        })
        .collect()
}

/// Top `limit` name matches. An empty query returns `recent` only.
pub fn search_files(
    files: &[IndexedFile],
    query: &str,
    recent: &[String],
    limit: usize,
) -> Vec<FileHit> {
    if limit == 0 {
        return Vec::new();
    }
    let query = query.trim();
    if query.is_empty() {
        return recent
            .iter()
            .take(limit)
            .map(|path| hit_from_path(path, true))
            .collect();
    }
    let fold = query.to_lowercase();
    let mut best: Vec<(i32, usize)> = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let mut score = score_name(&file.name_fold, &file.path, &fold);
        if score == 0 {
            continue;
        }
        if recent.iter().any(|path| path == &file.path) {
            score += 20;
        }
        consider(&mut best, score, index, limit);
    }
    best.into_iter()
        .map(|(_, index)| {
            let file = &files[index];
            let recent = recent.iter().any(|path| path == &file.path);
            let (name, dir) = split_owned(&file.path);
            FileHit {
                path: file.path.clone(),
                name,
                dir,
                recent,
            }
        })
        .collect()
}

fn consider(best: &mut Vec<(i32, usize)>, score: i32, index: usize, limit: usize) {
    if best.len() < limit {
        best.push((score, index));
        if best.len() == limit {
            best.sort_by(|left, right| right.0.cmp(&left.0));
        }
        return;
    }
    if score <= best.last().map(|item| item.0).unwrap_or(0) {
        return;
    }
    best.pop();
    let pos = best.partition_point(|item| item.0 >= score);
    best.insert(pos, (score, index));
}

fn score_name(name_fold: &str, path: &str, query: &str) -> i32 {
    if name_fold == query {
        300
    } else if name_fold.starts_with(query) {
        200
    } else if name_fold.contains(query) {
        120
    } else if contains_ignore_ascii(path, query) {
        40
    } else {
        0
    }
}

fn contains_ignore_ascii(hay: &str, needle: &str) -> bool {
    let hay = hay.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || needle.len() > hay.len() {
        return needle.is_empty();
    }
    hay.windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn hit_from_path(path: &str, recent: bool) -> FileHit {
    let (name, dir) = split_owned(path);
    FileHit {
        path: path.to_string(),
        name,
        dir,
        recent,
    }
}

fn split_owned(path: &str) -> (String, String) {
    match path.rsplit_once('/') {
        Some((dir, name)) => (name.to_string(), dir.to_string()),
        None => (path.to_string(), String::new()),
    }
}

/// Put `children` on the directory `path`. Returns false if that directory is not in the tree.
pub fn fill_dir(entries: &mut [TreeEntry], path: &str, children: Vec<TreeEntry>) -> bool {
    fill_dir_mut(entries, path, &mut Some(children))
}

fn fill_dir_mut(
    entries: &mut [TreeEntry],
    path: &str,
    children: &mut Option<Vec<TreeEntry>>,
) -> bool {
    for entry in entries {
        if entry.path == path {
            entry.children = children.take().unwrap_or_default();
            entry.loaded = true;
            return true;
        }
        if entry.is_dir && fill_dir_mut(&mut entry.children, path, children) {
            return true;
        }
    }
    false
}

/// True when `path` is a directory whose children have not been read.
pub fn dir_unloaded(entries: &[TreeEntry], path: &str) -> bool {
    for entry in entries {
        if entry.path == path {
            return entry.is_dir && !entry.loaded;
        }
        if entry.is_dir && dir_unloaded(&entry.children, path) {
            return true;
        }
    }
    false
}

fn sort_tree(entries: &mut [TreeEntry]) {
    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    for entry in entries.iter_mut() {
        sort_tree(&mut entry.children);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history_root() -> Option<std::path::PathBuf> {
        let raw = std::env::var_os("CYANOX_HISTORY_REPO")?;
        let root = std::path::PathBuf::from(raw);
        if root.join(".git").is_dir() {
            Some(root)
        } else {
            None
        }
    }

    #[test]
    #[test]
    fn index_git_keeps_tracked_and_untracked_files() {
        let dir = std::env::temp_dir().join(format!(
            "cyanox-git-index-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src").join("kept.al"), "tracked").unwrap();
        let repo = git2::Repository::init(&dir).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("src/kept.al")).unwrap();
        index.write().unwrap();
        std::fs::write(dir.join("src").join("new.al"), "untracked").unwrap();
        let indexed = index_paths(&dir).unwrap();
        let paths: Vec<_> = indexed.iter().map(|file| file.path.as_str()).collect();
        assert!(paths.contains(&"src/kept.al"), "{paths:?}");
        assert!(paths.contains(&"src/new.al"), "{paths:?}");
        assert!(paths.iter().all(|path| !path.contains(".git")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore = "compares the git index with the directory walk on the history repo"]
    fn history_index_git_matches_the_walk() {
        let Some(root_buf) = history_root() else {
            eprintln!("CYANOX_HISTORY_REPO is unset");
            return;
        };
        let root = root_buf.as_path();
        let walked_at = std::time::Instant::now();
        let walked = index_paths(root).unwrap();
        let walk_ms = walked_at.elapsed();
        let git_at = std::time::Instant::now();
        let git = index_from_git(root).expect("git index");
        let git_ms = git_at.elapsed();
        let tracked_at = std::time::Instant::now();
        let tracked = index_tracked(root).expect("tracked index");
        let tracked_ms = tracked_at.elapsed();
        eprintln!(
            "index tracked {tracked_ms:?} files {}",
            tracked.len()
        );
        let _ = tracked;
        let walked_set: std::collections::HashSet<_> =
            walked.iter().map(|file| file.path.clone()).collect();
        let git_set: std::collections::HashSet<_> =
            git.iter().map(|file| file.path.clone()).collect();
        let only_walk: Vec<_> = walked_set.difference(&git_set).take(8).collect();
        let only_git: Vec<_> = git_set.difference(&walked_set).take(8).collect();
        eprintln!(
            "index compare walk={:?} files={} git={:?} files={} only_walk={} only_git={} sample_walk={only_walk:?} sample_git={only_git:?}",
            walk_ms,
            walked.len(),
            git_ms,
            git.len(),
            walked_set.difference(&git_set).count(),
            git_set.difference(&walked_set).count(),
        );
        assert_eq!(walked_set, git_set, "git index dropped or added paths");
    }

    #[test]
    fn index_paths_keeps_nested_files_and_skips_git() {
        let dir = std::env::temp_dir().join(format!(
            "cyanox-index-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("src").join("bank")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("src").join("bank").join("app.al"), "codeunit").unwrap();
        std::fs::write(dir.join(".git").join("config"), "hidden").unwrap();
        let indexed = index_paths(&dir).unwrap();
        let paths: Vec<_> = indexed.iter().map(|file| file.path.as_str()).collect();
        assert!(paths.contains(&"src/bank/app.al"), "{paths:?}");
        assert!(paths.iter().all(|path| !path.contains(".git")));
        assert_eq!(indexed[0].name_fold, indexed[0].name.to_lowercase());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn folders_sort_before_files_and_git_is_skipped() {
        let dir = std::env::temp_dir().join(format!(
            "cyanox-tree-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join("src").join("main.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join("README.md"), "hi\n").unwrap();
        fs::write(dir.join(".git").join("config"), "").unwrap();
        let tree = read_worktree(&dir).unwrap();
        assert!(tree.iter().any(|entry| entry.name == "src" && entry.is_dir));
        assert!(tree.iter().any(|entry| entry.name == "README.md" && !entry.is_dir));
        assert!(tree.iter().all(|entry| entry.name != ".git"));
        assert!(tree[0].is_dir);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore = "times the local history repo; not part of the default suite"]
    fn history_repo_open_and_file_open_are_timed() {
        use std::time::Instant;
        let Some(root_buf) = history_root() else {
            eprintln!("CYANOX_HISTORY_REPO is unset");
            return;
        };
        let root = root_buf.as_path();
        let started = Instant::now();
        let snap = crate::core::load(
            root,
            &crate::core::LoadOptions {
                skip_status: true,
                ..crate::core::LoadOptions::default()
            },
        )
        .expect("load");
        eprintln!(
            "load skip_status {:?}	commits {}",
            started.elapsed(),
            snap.commits.len()
        );
        assert_eq!(snap.commits.len(), 5967, "commits dropped");
        let mut names: Vec<_> = snap.tags.iter().map(|tag| tag.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["22.1.55890.56216", "22.2.56969.57617"],
            "tags dropped"
        );
        assert!(
            snap.tags.iter().any(|tag| {
                tag.name == "22.1.55890.56216"
                    && tag.target.to_hex() == "5295a85462ce6bbe739628a3c185591d87ab9582"
            }),
            "tag target changed"
        );
        assert!(
            snap.tags.iter().any(|tag| {
                tag.name == "22.2.56969.57617"
                    && tag.target.to_hex() == "0a1899ca2646c262f9bbaea49b617355a7939912"
            }),
            "tag target changed"
        );
        let started = Instant::now();
        let root_listing = list_dir(root, "").expect("root dir");
        eprintln!(
            "list_dir root {:?}	entries {}",
            started.elapsed(),
            root_listing.len()
        );
        let started = Instant::now();
        let index = index_paths(root).expect("index");
        eprintln!("index_paths {:?}	files {}", started.elapsed(), index.len());
        let sample_path = index.iter().find(|file| file.name_fold.ends_with(".al")).expect("an al file").path.clone();
        let needle = index.iter().find(|file| file.path == sample_path).expect("sample").name_fold.clone();
        let needle = needle[..needle.len().min(8)].to_string();
        let started = Instant::now();
        let hits = search_files(&index, &needle, &[], 30);
        eprintln!(
            "search {:?}	hits {} first {}",
            started.elapsed(),
            hits.len(),
            hits.first().map(|hit| hit.path.as_str()).unwrap_or("-")
        );
        let started = Instant::now();
        let expected = hits.first().map(|hit| hit.path.clone());
        let started = Instant::now();
        let name_index = NameIndex::build(index);
        eprintln!("name index build {:?}", started.elapsed());
        let started = Instant::now();
        let fast = name_index.search(&needle, &[], 30);
        eprintln!("indexed search {:?}", started.elapsed());
        assert_eq!(fast.first().map(|hit| hit.path.clone()), expected);
        let opened = crate::core::open_file(root, &sample_path, None, true).expect("open");
        eprintln!(
            "open_file {:?}	bytes {} diff {}",
            started.elapsed(),
            opened.text.len(),
            opened.diff.is_some()
        );
        let started = Instant::now();
        let _opened_repo = crate::core::repo::open_repo(root).expect("open repo");
        let repo_open = started.elapsed();
        let started = Instant::now();
        let direct = crate::core::read_text(root, &sample_path, None, true).expect("direct read");
        let direct_read = started.elapsed();
        eprintln!(
            "worktree read {:?} vs open_repo {:?} bytes {} ratio {:.1}x",
            direct_read,
            repo_open,
            direct.len(),
            repo_open.as_secs_f64() / direct_read.as_secs_f64().max(0.000_001)
        );
        assert!(
            direct_read < repo_open,
            "worktree read {direct_read:?} was not faster than open_repo {repo_open:?}"
        );
        assert!(
            direct_read.as_millis() < 5,
            "worktree read {direct_read:?} is still a git open"
        );
        let started = Instant::now();
        let nodes: Vec<crate::core::CommitNode> = snap
            .commits
            .iter()
            .map(|commit| crate::core::CommitNode {
                id: commit.id,
                parents: commit.parents.clone(),
                committer_time: commit.committer_time,
            })
            .collect();
        let laid = crate::core::layout(&nodes);
        eprintln!(
            "layout {:?}	rows {} lanes {}",
            started.elapsed(),
            laid.rows.len(),
            laid.lane_count
        );
        let started = Instant::now();
        let _cloned: usize = snap.commits.iter().map(|commit| commit.message.len() + commit.summary.len()).sum();
        eprintln!("message bytes {_cloned} scan {:?}", started.elapsed());
        if let Some(head) = snap.head {
            let started = Instant::now();
            let files = crate::core::commit_files(root, head).expect("commit files");
            eprintln!("commit_files HEAD {:?}	files {}", started.elapsed(), files.len());
        }
        let started = Instant::now();
        let todos = crate::core::interactive_rebase::todos_after(root, "HEAD~1");
        match &todos {
            Ok(todos) => eprintln!("todos_after HEAD~1 {:?}	{}", started.elapsed(), todos.len()),
            Err(err) => eprintln!("todos_after HEAD~1 {:?}	ERR {err}", started.elapsed()),
        }
        assert!(!snap.commits.is_empty());
        assert!(!hits.is_empty());
    }

    /// Repeated calls on a repo named by CYANOX_HISTORY_REPO. Not part of the default suite.
    /// This test does not create commits.
    #[test]
    #[ignore = "saturates layout and commit_files on the local history repo"]
    fn history_repo_layout_and_commit_files_saturate() {
        use std::sync::Arc;
        use std::time::Instant;

        let Some(root_buf) = history_root() else {
            eprintln!("CYANOX_HISTORY_REPO is unset");
            return;
        };
        let root = root_buf.as_path();
        let snap = crate::core::load(
            root,
            &crate::core::LoadOptions {
                skip_status: true,
                ..crate::core::LoadOptions::default()
            },
        )
        .expect("load");
        let head = snap.head.expect("history head");
        let nodes: Vec<crate::core::CommitNode> = snap
            .commits
            .iter()
            .map(|commit| crate::core::CommitNode {
                id: commit.id,
                parents: commit.parents.clone(),
                committer_time: commit.committer_time,
            })
            .collect();
        let shared = Arc::new(nodes);

        let mut layout_only = Vec::new();
        let mut layout_marks = Vec::new();
        for _ in 0..12 {
            let started = Instant::now();
            let laid = crate::core::layout(&shared);
            layout_only.push(started.elapsed());
            layout_marks.push(layout_mark(&laid));
        }
        report("layout() sequential", &layout_only);
        assert!(layout_marks.iter().all(|mark| *mark == layout_marks[0]));
        assert!(layout_marks[0].0 > 200, "rows {}", layout_marks[0].0);
        let layout_median = median(&layout_only);
        assert!(
            layout_median.as_millis() < 51,
            "layout median {layout_median:?} is not under the 51ms baseline"
        );

        let wall = Instant::now();
        let mut concurrent_layout = Vec::new();
        std::thread::scope(|scope| {
            let mut joins = Vec::new();
            for _ in 0..4 {
                let nodes = Arc::clone(&shared);
                joins.push(scope.spawn(move || {
                    let mut times = Vec::new();
                    let mut marks = Vec::new();
                    for _ in 0..4 {
                        let started = Instant::now();
                        let laid = crate::core::layout(&nodes);
                        times.push(started.elapsed());
                        marks.push(layout_mark(&laid));
                    }
                    (times, marks)
                }));
            }
            for join in joins {
                let (times, marks) = join.join().expect("layout thread");
                assert!(marks.iter().all(|mark| *mark == layout_marks[0]));
                concurrent_layout.extend(times);
            }
        });
        eprintln!(
            "layout() concurrent 4x4 wall {:?}",
            wall.elapsed()
        );
        report("layout() concurrent", &concurrent_layout);
        let concurrent_max = concurrent_layout.iter().max().copied().unwrap_or_default();
        assert!(
            concurrent_max.as_millis() < 51,
            "concurrent layout max {concurrent_max:?} is not under 51ms"
        );

        let mut file_times = Vec::new();
        let mut file_marks = Vec::new();
        for _ in 0..6 {
            let started = Instant::now();
            let files = crate::core::commit_files(root, head).expect("commit_files");
            file_times.push(started.elapsed());
            file_marks.push(files_mark(&files));
        }
        report("commit_files sequential", &file_times);
        assert!(file_marks.iter().all(|mark| *mark == file_marks[0]));
        assert_eq!(file_marks[0].0, 727, "HEAD file count changed");
        let files_median = median(&file_times);
        assert!(
            files_median.as_millis() < 73,
            "commit_files median {files_median:?} is not under the 73ms baseline"
        );

        let wall = Instant::now();
        let mut concurrent_files = Vec::new();
        std::thread::scope(|scope| {
            let mut joins = Vec::new();
            for _ in 0..4 {
                joins.push(scope.spawn(|| {
                    let started = Instant::now();
                    let files = crate::core::commit_files(root, head).expect("concurrent commit_files");
                    (started.elapsed(), files_mark(&files))
                }));
            }
            for join in joins {
                let (elapsed, mark) = join.join().expect("commit_files thread");
                assert_eq!(mark, file_marks[0], "concurrent file list diverged");
                concurrent_files.push(elapsed);
            }
        });
        eprintln!("commit_files concurrent x4 wall {:?}", wall.elapsed());
        report("commit_files concurrent", &concurrent_files);
    }

    fn median(samples: &[std::time::Duration]) -> std::time::Duration {
        let mut ordered = samples.to_vec();
        ordered.sort();
        ordered[ordered.len() / 2]
    }

    fn report(label: &str, samples: &[std::time::Duration]) {
        let mid = median(samples);
        let min = samples.iter().min().copied().unwrap_or_default();
        let max = samples.iter().max().copied().unwrap_or_default();
        eprintln!(
            "{label} n={} min={min:?} median={mid:?} max={max:?}",
            samples.len()
        );
    }

    fn layout_mark(layout: &crate::core::GraphLayout) -> (usize, usize, u64) {
        let mut hash = layout.lane_count as u64;
        for row in &layout.rows {
            hash = hash
                .wrapping_mul(0x100000001B3)
                .wrapping_add(row.lane_index as u64)
                .wrapping_add(row.id.0[0] as u64);
        }
        (layout.rows.len(), layout.lane_count, hash)
    }

    fn files_mark(files: &[crate::core::FileChange]) -> (usize, u64) {
        let mut hash = files.len() as u64;
        for file in files {
            for byte in file.path.bytes() {
                hash = hash.wrapping_mul(0x100000001B3).wrapping_add(byte as u64);
            }
        }
        (files.len(), hash)
    }

    #[test]
    fn search_prefers_a_filename_prefix_over_a_path_hit() {
        let files = vec![
            IndexedFile {
                path: "src/old.rs".into(),
                name: "old.rs".into(),
                name_fold: "old.rs".into(),
            },
            IndexedFile {
                path: "NewPage.Page.al".into(),
                name: "NewPage.Page.al".into(),
                name_fold: "newpage.page.al".into(),
            },
        ];
        let hits = search_files(&files, "new", &[], 8);
        assert_eq!(hits[0].name, "NewPage.Page.al");
        assert_eq!(split_goto("NewPage.Page.al:12"), ("NewPage.Page.al", Some(12)));
    }
}
