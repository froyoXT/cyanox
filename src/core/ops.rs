//! Mutating git operations. The UI calls these off the render thread.
//!
//! A failed merge or rebase is aborted so the worktree is left on the
//! pre-command HEAD. Conflicts are reported; they are not left half-applied.

use std::path::Path;

use git2::{
    BranchType, CherrypickOptions, MergeOptions, ResetType, Signature, StashFlags,
};
use git2::build::CheckoutBuilder;

use crate::core::repo::{oid_to_git, open_repo, RepoError};
use crate::core::Oid;

/// How far [`execute`] moves HEAD and the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetMode {
    /// Move HEAD only. Index and worktree stay.
    Soft,
    /// Move HEAD and the index. Worktree stays.
    Mixed,
    /// Move HEAD, index, and worktree.
    Hard,
}

/// One UI command. Copy actions stay in the shell; they do not reach this module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitCommand {
    CheckoutBranch(String),
    CheckoutCommit(Oid),
    CreateBranch {
        name: String,
        from: Oid,
        checkout: bool,
    },
    DeleteBranch {
        name: String,
        force: bool,
    },
    RenameBranch {
        from: String,
        to: String,
    },
    Merge(String),
    RebaseOnto(String),
    CherryPick(Oid),
    Revert(Oid),
    Reset {
        target: Oid,
        mode: ResetMode,
    },
    Stage(Vec<String>),
    Unstage(Vec<String>),
    Discard(Vec<String>),
    StageAll,
    UnstageAll,
    DiscardAll,
    Commit {
        message: String,
        amend: bool,
    },
    Stash {
        message: String,
    },
    StashPop(usize),
    StashApply(usize),
    StashDrop(usize),
    CreateTag {
        name: String,
        target: Oid,
    },
    DeleteTag(String),
    Fetch,
    Pull,
    Push,
}

/// Run `command` in the repository that contains `path`.
pub fn execute(path: &Path, command: &GitCommand) -> Result<String, RepoError> {
    match command {
        GitCommand::CheckoutBranch(name) => checkout_branch(path, name),
        GitCommand::CheckoutCommit(oid) => checkout_commit(path, *oid),
        GitCommand::CreateBranch {
            name,
            from,
            checkout,
        } => create_branch(path, name, *from, *checkout),
        GitCommand::DeleteBranch { name, force } => delete_branch(path, name, *force),
        GitCommand::RenameBranch { from, to } => rename_branch(path, from, to),
        GitCommand::Merge(rev) => merge_rev(path, rev),
        GitCommand::RebaseOnto(rev) => rebase_onto(path, rev),
        GitCommand::CherryPick(oid) => cherry_pick(path, *oid),
        GitCommand::Revert(oid) => revert_commit(path, *oid),
        GitCommand::Reset { target, mode } => reset_to(path, *target, *mode),
        GitCommand::Stage(paths) => stage_paths(path, paths),
        GitCommand::Unstage(paths) => unstage_paths(path, paths),
        GitCommand::Discard(paths) => discard_paths(path, paths),
        GitCommand::StageAll => stage_all(path),
        GitCommand::UnstageAll => unstage_all(path),
        GitCommand::DiscardAll => discard_all(path),
        GitCommand::Commit { message, amend } => commit(path, message, *amend),
        GitCommand::Stash { message } => stash_save(path, message),
        GitCommand::StashPop(index) => stash_pop(path, *index),
        GitCommand::StashApply(index) => stash_apply(path, *index),
        GitCommand::StashDrop(index) => stash_drop(path, *index),
        GitCommand::CreateTag { name, target } => create_tag(path, name, *target),
        GitCommand::DeleteTag(name) => delete_tag(path, name),
        GitCommand::Fetch => fetch(path),
        GitCommand::Pull => pull(path),
        GitCommand::Push => push(path),
    }
}

fn checkout_branch(path: &Path, name: &str) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let reference = format!("refs/heads/{name}");
    repo.set_head(&reference)?;
    safe_checkout(&repo)?;
    Ok(format!("Checked out {name}"))
}

fn checkout_commit(path: &Path, oid: Oid) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let git_oid = oid_to_git(oid)?;
    repo.set_head_detached(git_oid)?;
    safe_checkout(&repo)?;
    Ok(format!("Checked out {} (detached)", oid.short()))
}

fn create_branch(path: &Path, name: &str, from: Oid, checkout: bool) -> Result<String, RepoError> {
    let name = name.trim();
    if name.is_empty() || name.contains([' ', '\t', '\\']) {
        return Err(RepoError::NotFound("branch name is empty or invalid".into()));
    }
    let repo = open_repo(path)?;
    let commit = repo.find_commit(oid_to_git(from)?)?;
    repo.branch(name, &commit, false)?;
    if checkout {
        repo.set_head(&format!("refs/heads/{name}"))?;
        safe_checkout(&repo)?;
        return Ok(format!("Created and checked out {name}"));
    }
    Ok(format!("Created {name}"))
}

fn delete_branch(path: &Path, name: &str, force: bool) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let mut branch = repo
        .find_branch(name, BranchType::Local)
        .map_err(|_| RepoError::NotFound(format!("branch {name}")))?;
    if branch.is_head() {
        return Err(RepoError::NotFound(
            "cannot delete the branch you have checked out".into(),
        ));
    }
    if force {
        branch.delete()?;
    } else {
        branch.delete()?;
    }
    Ok(format!("Deleted {name}"))
}

fn rename_branch(path: &Path, from: &str, to: &str) -> Result<String, RepoError> {
    let to = to.trim();
    if to.is_empty() {
        return Err(RepoError::NotFound("new branch name is empty".into()));
    }
    let repo = open_repo(path)?;
    let mut branch = repo
        .find_branch(from, BranchType::Local)
        .map_err(|_| RepoError::NotFound(format!("branch {from}")))?;
    branch.rename(to, false)?;
    Ok(format!("Renamed {from} to {to}"))
}

fn merge_rev(path: &Path, rev: &str) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let annotated = annotated(&repo, rev)?;
    let (analysis, _) = repo.merge_analysis(&[&annotated])?;
    if analysis.is_up_to_date() {
        return Ok(format!("Already up to date with {rev}"));
    }
    if analysis.is_fast_forward() {
        let commit = repo.find_commit(annotated.id())?;
        fast_forward(&repo, &commit)?;
        return Ok(format!("Fast-forwarded to {rev}"));
    }
    let mut options = MergeOptions::new();
    repo.merge(&[&annotated], Some(&mut options), None)?;
    if repo.index()?.has_conflicts() {
        abort_to_head(&repo)?;
        return Err(RepoError::NotFound(format!(
            "merge of {rev} has conflicts; aborted and restored HEAD"
        )));
    }
    let sig = signature(&repo)?;
    let tree_id = repo.index()?.write_tree()?;
    let tree = repo.find_tree(tree_id)?;
    let head = repo.head()?.peel_to_commit()?;
    let message = format!("Merge {rev}");
    repo.commit(
        Some("HEAD"),
        &sig,
        &sig,
        &message,
        &tree,
        &[&head, &repo.find_commit(annotated.id())?],
    )?;
    repo.cleanup_state()?;
    Ok(format!("Merged {rev}"))
}

fn rebase_onto(path: &Path, onto: &str) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    if repo.head_detached()? {
        return Err(RepoError::NotFound(
            "checkout a branch before rebasing".into(),
        ));
    }
    let onto_commit = annotated(&repo, onto)?;
    let mut rebase = repo.rebase(None, None, Some(&onto_commit), None)?;
    let sig = signature(&repo)?;
    let mut count = 0u32;
    loop {
        match rebase.next() {
            None => break,
            Some(Ok(_)) => {
                let conflicted = rebase
                    .inmemory_index()
                    .map(|index| index.has_conflicts())
                    .unwrap_or(false);
                if conflicted {
                    let _ = rebase.abort();
                    return Err(RepoError::NotFound(format!(
                        "rebase onto {onto} hit conflicts; aborted"
                    )));
                }
                rebase.commit(None, &sig, None)?;
                count += 1;
            }
            Some(Err(err)) => {
                let _ = rebase.abort();
                return Err(RepoError::NotFound(format!(
                    "rebase onto {onto} failed ({err}); aborted"
                )));
            }
        }
    }
    rebase.finish(Some(&sig))?;
    Ok(format!("Rebased {count} commit(s) onto {onto}"))
}

fn cherry_pick(path: &Path, oid: Oid) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let commit = repo.find_commit(oid_to_git(oid)?)?;
    let mut options = CherrypickOptions::new();
    repo.cherrypick(&commit, Some(&mut options))?;
    if repo.index()?.has_conflicts() {
        abort_to_head(&repo)?;
        return Err(RepoError::NotFound(
            "cherry-pick has conflicts; aborted".into(),
        ));
    }
    let sig = signature(&repo)?;
    let tree_id = repo.index()?.write_tree()?;
    let tree = repo.find_tree(tree_id)?;
    let head = repo.head()?.peel_to_commit()?;
    let raw = commit.message().unwrap_or("cherry-pick");
    let message = raw.trim().to_string();
    repo.commit(Some("HEAD"), &sig, &sig, &message, &tree, &[&head])?;
    repo.cleanup_state()?;
    Ok(format!("Cherry-picked {}", oid.short()))
}

fn revert_commit(path: &Path, oid: Oid) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let commit = repo.find_commit(oid_to_git(oid)?)?;
    repo.revert(&commit, None)?;
    if repo.index()?.has_conflicts() {
        abort_to_head(&repo)?;
        return Err(RepoError::NotFound("revert has conflicts; aborted".into()));
    }
    let sig = signature(&repo)?;
    let tree_id = repo.index()?.write_tree()?;
    let tree = repo.find_tree(tree_id)?;
    let head = repo.head()?.peel_to_commit()?;
    let summary = commit.summary().ok().flatten().unwrap_or("commit");
    let message = format!("Revert \"{summary}\"");
    repo.commit(Some("HEAD"), &sig, &sig, &message, &tree, &[&head])?;
    repo.cleanup_state()?;
    Ok(format!("Reverted {}", oid.short()))
}

fn reset_to(path: &Path, target: Oid, mode: ResetMode) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let commit = repo.find_commit(oid_to_git(target)?)?;
    let kind = match mode {
        ResetMode::Soft => ResetType::Soft,
        ResetMode::Mixed => ResetType::Mixed,
        ResetMode::Hard => ResetType::Hard,
    };
    let mut checkout = CheckoutBuilder::new();
    if mode == ResetMode::Hard {
        checkout.force();
    }
    repo.reset(commit.as_object(), kind, Some(&mut checkout))?;
    let label = match mode {
        ResetMode::Soft => "soft",
        ResetMode::Mixed => "mixed",
        ResetMode::Hard => "hard",
    };
    Ok(format!("Reset {label} to {}", target.short()))
}

fn stage_paths(path: &Path, paths: &[String]) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let workdir = repo.workdir().map(Path::to_path_buf);
    let mut index = repo.index()?;
    for rel in paths {
        let rel_path = Path::new(rel);
        let on_disk = workdir
            .as_ref()
            .is_some_and(|root| root.join(rel_path).is_file());
        if on_disk {
            index.add_path(rel_path)?;
        } else {
            index.remove_path(rel_path)?;
        }
    }
    index.write()?;
    Ok(format!("Staged {} path(s)", paths.len()))
}

fn unstage_paths(path: &Path, paths: &[String]) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let head = repo.head()?.peel_to_commit()?;
    let specs: Vec<&Path> = paths.iter().map(|item| Path::new(item)).collect();
    repo.reset_default(Some(head.as_object()), specs.as_slice())?;
    Ok(format!("Unstaged {} path(s)", paths.len()))
}

fn discard_paths(path: &Path, paths: &[String]) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let workdir = repo.workdir().map(Path::to_path_buf);
    for rel in paths {
        let mut checkout = CheckoutBuilder::new();
        checkout.force().path(rel.as_str());
        if repo.checkout_head(Some(&mut checkout)).is_err() {
            if let Some(root) = &workdir {
                let target = root.join(rel);
                if target.is_file() {
                    std::fs::remove_file(&target)?;
                }
            }
        }
    }
    Ok(format!("Discarded {} path(s)", paths.len()))
}

fn stage_all(path: &Path) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let mut index = repo.index()?;
    index.add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)?;
    index.write()?;
    Ok("Staged all changes".into())
}

fn unstage_all(path: &Path) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let head = repo.head()?.peel_to_commit()?;
    let mut checkout = CheckoutBuilder::new();
    repo.reset(head.as_object(), ResetType::Mixed, Some(&mut checkout))?;
    Ok("Unstaged all changes".into())
}

fn discard_all(path: &Path) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let head = repo.head()?.peel_to_commit()?;
    let mut checkout = CheckoutBuilder::new();
    checkout.force();
    repo.reset(head.as_object(), ResetType::Hard, Some(&mut checkout))?;
    let workdir = repo.workdir().map(Path::to_path_buf);
    if let Some(root) = workdir {
        let statuses = repo.statuses(None)?;
        for entry in statuses.iter() {
            if entry.status().is_wt_new() {
                if let Ok(rel) = entry.path() {
                    let target = root.join(rel);
                    if target.is_file() {
                        let _ = std::fs::remove_file(target);
                    }
                }
            }
        }
    }
    Ok("Discarded uncommitted changes".into())
}

fn commit(path: &Path, message: &str, amend: bool) -> Result<String, RepoError> {
    let message = message.trim();
    if message.is_empty() {
        return Err(RepoError::NotFound("commit message is empty".into()));
    }
    let repo = open_repo(path)?;
    let sig = signature(&repo)?;
    let mut index = repo.index()?;
    let tree_id = index.write_tree()?;
    let tree = repo.find_tree(tree_id)?;
    let head = match repo.head() {
        Ok(head) => Some(head.peel_to_commit()?),
        Err(_) => None,
    };
    if amend {
        let head = head.ok_or_else(|| RepoError::NotFound("nothing to amend".into()))?;
        let parents: Vec<git2::Commit> = head.parents().collect();
        let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
        let author = head.author();
        repo.commit(Some("HEAD"), &author, &sig, message, &tree, &parent_refs)?;
        return Ok(format!("Amended {}", message.lines().next().unwrap_or(message)));
    }
    match head {
        Some(head) => {
            if head.tree_id() == tree.id() {
                return Err(RepoError::NotFound(
                    "nothing staged to commit — stage changes first".into(),
                ));
            }
            repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &[&head])?;
        }
        None => {
            repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &[])?;
        }
    }
    Ok(format!(
        "Committed {}",
        message.lines().next().unwrap_or(message)
    ))
}

fn stash_save(path: &Path, message: &str) -> Result<String, RepoError> {
    let mut repo = open_repo(path)?;
    let sig = signature(&repo)?;
    let message = if message.trim().is_empty() {
        "WIP"
    } else {
        message.trim()
    };
    repo.stash_save(&sig, message, Some(StashFlags::DEFAULT))?;
    Ok(format!("Stashed {message}"))
}

fn stash_pop(path: &Path, index: usize) -> Result<String, RepoError> {
    let mut repo = open_repo(path)?;
    repo.stash_pop(index, None)?;
    Ok(format!("Popped stash@{{{index}}}"))
}

fn stash_apply(path: &Path, index: usize) -> Result<String, RepoError> {
    let mut repo = open_repo(path)?;
    repo.stash_apply(index, None)?;
    Ok(format!("Applied stash@{{{index}}}"))
}

fn stash_drop(path: &Path, index: usize) -> Result<String, RepoError> {
    let mut repo = open_repo(path)?;
    repo.stash_drop(index)?;
    Ok(format!("Dropped stash@{{{index}}}"))
}

fn create_tag(path: &Path, name: &str, target: Oid) -> Result<String, RepoError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(RepoError::NotFound("tag name is empty".into()));
    }
    let repo = open_repo(path)?;
    let object = repo.find_commit(oid_to_git(target)?)?.into_object();
    repo.tag_lightweight(name, &object, false)?;
    Ok(format!("Tagged {name}"))
}

fn delete_tag(path: &Path, name: &str) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    repo.tag_delete(name)?;
    Ok(format!("Deleted tag {name}"))
}

fn fetch(path: &Path) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let mut remote = origin(&repo)?;
    let name = remote.name().ok().flatten().unwrap_or("origin").to_string();
    remote.fetch(&[] as &[&str], None, None)?;
    Ok(format!("Fetched {name}"))
}

fn pull(path: &Path) -> Result<String, RepoError> {
    fetch(path)?;
    let repo = open_repo(path)?;
    let head_name = repo
        .head()?
        .shorthand()
        .ok()
        .map(str::to_string)
        .ok_or_else(|| RepoError::NotFound("detached HEAD cannot pull".into()))?;
    let upstream = format!("origin/{head_name}");
    drop(repo);
    merge_rev(path, &upstream).or_else(|err| {
        Err(RepoError::NotFound(format!(
            "fetched, but merging {upstream} failed: {err}"
        )))
    })
}

fn push(path: &Path) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    let head_name = repo
        .head()?
        .shorthand()
        .ok()
        .map(str::to_string)
        .ok_or_else(|| RepoError::NotFound("detached HEAD cannot push".into()))?;
    let mut remote = origin(&repo)?;
    let spec = format!("refs/heads/{head_name}:refs/heads/{head_name}");
    remote.push(&[spec.as_str()], None)?;
    Ok(format!("Pushed {head_name}"))
}

fn origin(repo: &git2::Repository) -> Result<git2::Remote, RepoError> {
    if let Ok(remote) = repo.find_remote("origin") {
        return Ok(remote);
    }
    let names = repo.remotes()?;
    let name = names
        .get(0)?
        .ok_or_else(|| RepoError::NotFound("no remotes configured".into()))?;
    repo.find_remote(name)
        .map_err(|_| RepoError::NotFound(format!("remote {name}")))
}

fn annotated<'a>(
    repo: &'a git2::Repository,
    rev: &str,
) -> Result<git2::AnnotatedCommit<'a>, RepoError> {
    let object = repo
        .revparse_single(rev)
        .map_err(|_| RepoError::NotFound(format!("revision {rev}")))?;
    let commit = object.peel_to_commit()?;
    repo.find_annotated_commit(commit.id())
        .map_err(RepoError::from)
}

fn fast_forward(repo: &git2::Repository, commit: &git2::Commit) -> Result<(), RepoError> {
    let mut checkout = CheckoutBuilder::new();
    checkout.safe();
    repo.checkout_tree(commit.as_object(), Some(&mut checkout))?;
    let mut head = repo.head()?;
    head.set_target(commit.id(), "cyanox: fast-forward")?;
    Ok(())
}

fn safe_checkout(repo: &git2::Repository) -> Result<(), RepoError> {
    let mut checkout = CheckoutBuilder::new();
    checkout.safe();
    repo.checkout_head(Some(&mut checkout))?;
    Ok(())
}

fn abort_to_head(repo: &git2::Repository) -> Result<(), RepoError> {
    let head = repo.head()?.peel_to_commit()?;
    let mut checkout = CheckoutBuilder::new();
    checkout.force();
    repo.checkout_tree(head.as_object(), Some(&mut checkout))?;
    repo.cleanup_state()?;
    Ok(())
}

fn signature(repo: &git2::Repository) -> Result<Signature<'static>, RepoError> {
    if let Ok(sig) = repo.signature() {
        return Ok(sig);
    }
    Signature::now("cyanox", "cyanox@localhost").map_err(RepoError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    use crate::core::repo::oid_from_git;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir() -> TempDir {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("cyanox-ops-{nanos}-{n}"));
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn identity(repo: &git2::Repository) {
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Tester").unwrap();
        config.set_str("user.email", "tester@example.com").unwrap();
    }

    fn write_and_commit(repo: &git2::Repository, file: &str, body: &str, message: &str) -> Oid {
        let root = repo.workdir().unwrap().to_path_buf();
        fs::write(root.join(file), body).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new(file)).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = repo.signature().unwrap();
        let parents: Vec<git2::Commit> = repo
            .head()
            .ok()
            .and_then(|head| head.peel_to_commit().ok())
            .into_iter()
            .collect();
        let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
        let oid = repo
            .commit(Some("HEAD"), &sig, &sig, message, &tree, &parent_refs)
            .unwrap();
        oid_from_git(oid).unwrap()
    }

    fn init() -> (TempDir, git2::Repository) {
        let dir = temp_dir();
        let repo = git2::Repository::init(&dir.0).unwrap();
        identity(&repo);
        (dir, repo)
    }

    #[test]
    fn stage_and_commit_then_copy_is_not_required() {
        let (dir, repo) = init();
        fs::write(dir.0.join("note.txt"), "hello\n").unwrap();
        let staged = execute(&dir.0, &GitCommand::Stage(vec!["note.txt".into()])).unwrap();
        assert!(staged.contains("Staged"));
        let committed = execute(
            &dir.0,
            &GitCommand::Commit {
                message: "add note".into(),
                amend: false,
            },
        )
        .unwrap();
        assert!(committed.contains("add note"));
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.summary().unwrap(), Some("add note"));
    }

    #[test]
    fn stage_deleted_file_removes_it_from_the_index() {
        let (dir, repo) = init();
        write_and_commit(&repo, "note.txt", "hello\n", "add note");
        fs::remove_file(dir.0.join("note.txt")).unwrap();
        let staged = execute(&dir.0, &GitCommand::Stage(vec!["note.txt".into()])).unwrap();
        assert!(staged.contains("Staged"));
        let mut index = repo.index().unwrap();
        index.read(true).unwrap();
        assert!(index.get_path(std::path::Path::new("note.txt"), 0).is_none());
    }

    #[test]
    fn checkout_create_and_rebase_replays_onto_main() {
        let (dir, repo) = init();
        let base = write_and_commit(&repo, "file.txt", "base\n", "base");
        write_and_commit(&repo, "file.txt", "main\n", "main move");
        execute(
            &dir.0,
            &GitCommand::CreateBranch {
                name: "feature".into(),
                from: base,
                checkout: true,
            },
        )
        .unwrap();
        write_and_commit(&repo, "other.txt", "side\n", "side work");
        let result = execute(&dir.0, &GitCommand::RebaseOnto("master".into()))
            .or_else(|_| execute(&dir.0, &GitCommand::RebaseOnto("main".into())))
            .unwrap();
        assert!(result.contains("Rebased"), "{result}");
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.summary().unwrap(), Some("side work"));
        assert_eq!(head.parent(0).unwrap().summary().unwrap(), Some("main move"));
    }

    #[test]
    fn merge_fast_forwards() {
        let (dir, repo) = init();
        let base = write_and_commit(&repo, "file.txt", "base\n", "base");
        execute(
            &dir.0,
            &GitCommand::CreateBranch {
                name: "topic".into(),
                from: base,
                checkout: true,
            },
        )
        .unwrap();
        write_and_commit(&repo, "file.txt", "topic\n", "topic");
        execute(&dir.0, &GitCommand::CheckoutBranch("master".into()))
            .or_else(|_| execute(&dir.0, &GitCommand::CheckoutBranch("main".into())))
            .unwrap();
        let merged = execute(&dir.0, &GitCommand::Merge("topic".into())).unwrap();
        assert!(merged.contains("Fast-forwarded"), "{merged}");
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.summary().unwrap(), Some("topic"));
    }

    #[test]
    fn empty_commit_message_is_rejected() {
        let (dir, _repo) = init();
        let err = execute(
            &dir.0,
            &GitCommand::Commit {
                message: "   ".into(),
                amend: false,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("empty"));
    }
}