//! In-progress recovery and remote-tracking checkout.
//!
//! Library only. Menus do not call these yet. GPUI must not be imported here.
//! Nothing in this module fetches or pushes.

use std::path::Path;

use git2::build::CheckoutBuilder;
use git2::{BranchType, RepositoryState};

use crate::core::repo::{FileStatusKind, RepoError, StatusEntry, open_repo};

/// libgit2 repository state, and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepoProgress {
    /// No merge, rebase, cherry-pick, or revert is in progress.
    Clean,
    /// [`RepositoryState::Merge`].
    Merging,
    /// Rebase, interactive rebase, or rebase-merge.
    Rebasing,
    /// A cherry-pick, including a sequence.
    CherryPicking,
    /// A revert, including a sequence.
    Reverting,
    /// Bisect, mailbox apply, or any other libgit2 state.
    Other,
}

/// Read [`git2::Repository::state`] and map it. Does not inspect the worktree.
pub fn repo_progress(path: &Path) -> Result<RepoProgress, RepoError> {
    let repo = open_repo(path)?;
    Ok(map_state(repo.state()))
}

/// Abort a merge, rebase, cherry-pick, or revert.
///
/// A clean repository returns `Ok("Nothing to abort")` and HEAD is not moved.
pub fn abort_in_progress(path: &Path) -> Result<String, RepoError> {
    let repo = open_repo(path)?;
    match repo.state() {
        RepositoryState::Clean => Ok("Nothing to abort".to_string()),
        RepositoryState::Merge => {
            abort_merge(&repo)?;
            Ok("Aborted merge".to_string())
        }
        RepositoryState::Rebase
        | RepositoryState::RebaseInteractive
        | RepositoryState::RebaseMerge => {
            let mut rebase = repo.open_rebase(None)?;
            rebase.abort()?;
            Ok("Aborted rebase".to_string())
        }
        RepositoryState::CherryPick | RepositoryState::CherryPickSequence => {
            restore_head(&repo)?;
            Ok("Aborted cherry-pick".to_string())
        }
        RepositoryState::Revert | RepositoryState::RevertSequence => {
            restore_head(&repo)?;
            Ok("Aborted revert".to_string())
        }
        RepositoryState::Bisect
        | RepositoryState::ApplyMailbox
        | RepositoryState::ApplyMailboxOrRebase => Err(RepoError::NotFound(
            "cannot abort this repository state".into(),
        )),
    }
}

/// Create `local_name` at the commit of remote-tracking ref `remote_branch` and check it out.
///
/// `remote_branch` is a ref name such as `origin/main`, not a URL. Does not fetch or push.
/// Names that contain `..`, a newline, or start with `-` are rejected. An existing local
/// branch is left where it is.
pub fn checkout_remote_as_local(
    path: &Path,
    remote_branch: &str,
    local_name: &str,
) -> Result<String, RepoError> {
    refuse_name(remote_branch)?;
    refuse_name(local_name)?;
    let repo = open_repo(path)?;
    if repo.find_branch(local_name, BranchType::Local).is_ok() {
        return Err(RepoError::NotFound(format!(
            "branch {local_name} already exists"
        )));
    }
    let commit = remote_commit(&repo, remote_branch)?;
    repo.branch(local_name, &commit, false)?;
    let mut checkout = CheckoutBuilder::new();
    checkout.safe();
    if let Err(err) = repo.checkout_tree(commit.as_object(), Some(&mut checkout)) {
        if let Ok(mut created) = repo.find_branch(local_name, BranchType::Local) {
            let _ = created.delete();
        }
        return Err(err.into());
    }
    repo.set_head(&format!("refs/heads/{local_name}"))?;
    Ok(format!("Checked out {local_name} from {remote_branch}"))
}

fn map_state(state: RepositoryState) -> RepoProgress {
    match state {
        RepositoryState::Clean => RepoProgress::Clean,
        RepositoryState::Merge => RepoProgress::Merging,
        RepositoryState::Rebase
        | RepositoryState::RebaseInteractive
        | RepositoryState::RebaseMerge => RepoProgress::Rebasing,
        RepositoryState::CherryPick | RepositoryState::CherryPickSequence => {
            RepoProgress::CherryPicking
        }
        RepositoryState::Revert | RepositoryState::RevertSequence => RepoProgress::Reverting,
        RepositoryState::Bisect
        | RepositoryState::ApplyMailbox
        | RepositoryState::ApplyMailboxOrRebase => RepoProgress::Other,
    }
}

fn refuse_name(name: &str) -> Result<(), RepoError> {
    if name.is_empty()
        || name.starts_with('-')
        || name.contains("..")
        || name.contains('\n')
        || name.contains('\r')
    {
        return Err(RepoError::NotFound(format!("unsafe name {name:?}")));
    }
    Ok(())
}

fn remote_commit<'repo>(
    repo: &'repo git2::Repository,
    remote_branch: &str,
) -> Result<git2::Commit<'repo>, RepoError> {
    let full = if let Some(rest) = remote_branch.strip_prefix("refs/remotes/") {
        if rest.is_empty() {
            return Err(RepoError::NotFound(format!(
                "remote branch {remote_branch}"
            )));
        }
        remote_branch.to_string()
    } else if remote_branch.starts_with("refs/") {
        return Err(RepoError::NotFound(format!(
            "not a remote-tracking ref: {remote_branch}"
        )));
    } else {
        format!("refs/remotes/{remote_branch}")
    };
    let reference = repo
        .find_reference(&full)
        .map_err(|_| RepoError::NotFound(format!("remote branch {remote_branch}")))?;
    reference.peel_to_commit().map_err(RepoError::from)
}

/// Merge records the pre-merge commit in `ORIG_HEAD`. Prefer that over the
/// current HEAD so a moved branch is put back. Cherry-pick and revert do not
/// update `ORIG_HEAD`, so they must not follow a stale one.
fn abort_merge(repo: &git2::Repository) -> Result<(), RepoError> {
    let head_oid = repo.head()?.peel_to_commit()?.id();
    let target_oid = match repo.find_reference("ORIG_HEAD") {
        Ok(reference) => reference
            .peel_to_commit()
            .map(|commit| commit.id())
            .unwrap_or(head_oid),
        Err(_) => head_oid,
    };
    let target = repo.find_commit(target_oid)?;
    let mut checkout = CheckoutBuilder::new();
    checkout.force();
    if target_oid != head_oid {
        repo.reset(
            target.as_object(),
            git2::ResetType::Hard,
            Some(&mut checkout),
        )?;
    } else {
        repo.checkout_tree(target.as_object(), Some(&mut checkout))?;
    }
    repo.cleanup_state()?;
    Ok(())
}

fn restore_head(repo: &git2::Repository) -> Result<(), RepoError> {
    let head = repo.head()?.peel_to_commit()?;
    let mut checkout = CheckoutBuilder::new();
    checkout.force();
    repo.checkout_tree(head.as_object(), Some(&mut checkout))?;
    repo.cleanup_state()?;
    Ok(())
}

/// Uncommitted paths. Does not walk the whole tree and does not fetch.
pub fn working_changes(path: &Path) -> Result<Vec<StatusEntry>, RepoError> {
    let repo = open_repo(path)?;
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .update_index(false);
    let statuses = repo.statuses(Some(&mut opts))?;
    let mut out = Vec::new();
    for entry in statuses.iter() {
        if out.len() >= 4_000 {
            break;
        }
        let Ok(path) = entry.path() else {
            continue;
        };
        let status = entry.status();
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
        if status.is_wt_new() {
            kinds.push(FileStatusKind::WorktreeNew);
        }
        if status.is_wt_modified() {
            kinds.push(FileStatusKind::WorktreeModified);
        }
        if status.is_wt_deleted() {
            kinds.push(FileStatusKind::WorktreeDeleted);
        }
        if status.is_conflicted() {
            kinds.push(FileStatusKind::Conflicted);
        }
        if kinds.is_empty() {
            continue;
        }
        out.push(StatusEntry {
            path: path.replace('\\', "/"),
            old_path: None,
            kinds,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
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
        let path = std::env::temp_dir().join(format!("cyanox-extra-{nanos}-{n}"));
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn identity(repo: &git2::Repository) {
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Tester").unwrap();
        config.set_str("user.email", "tester@example.com").unwrap();
        let _ = config.set_str("core.autocrlf", "false");
    }

    fn signature(repo: &git2::Repository) -> git2::Signature<'static> {
        repo.signature().unwrap()
    }

    fn commit_file(repo: &git2::Repository, file: &str, body: &str, message: &str) -> git2::Oid {
        let root = repo.workdir().unwrap();
        fs::write(root.join(file), body).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new(file)).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = signature(repo);
        let parents: Vec<git2::Commit> = repo
            .head()
            .ok()
            .and_then(|head| head.peel_to_commit().ok())
            .into_iter()
            .collect();
        let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
        repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parent_refs)
            .unwrap()
    }

    fn checkout_head(repo: &git2::Repository) {
        let mut checkout = CheckoutBuilder::new();
        checkout.force();
        repo.checkout_head(Some(&mut checkout)).unwrap();
    }

    /// Init, one commit, and a second branch that has its own commit.
    fn init_two_branches() -> (TempDir, git2::Repository, String) {
        let dir = temp_dir();
        let repo = git2::Repository::init(&dir.0).unwrap();
        identity(&repo);
        commit_file(&repo, "file.txt", "base\n", "base");
        let default = repo.head().unwrap().shorthand().unwrap().to_string();
        let base_oid = repo.head().unwrap().peel_to_commit().unwrap().id();
        let base = repo.find_commit(base_oid).unwrap();
        repo.branch("second", &base, false).unwrap();
        drop(base);
        (dir, repo, default)
    }

    fn head_oid(repo: &git2::Repository) -> git2::Oid {
        repo.head().unwrap().peel_to_commit().unwrap().id()
    }

    #[test]
    fn clean_repo_reports_clean_and_abort_is_a_noop() {
        let (dir, repo, _default) = init_two_branches();
        let before = head_oid(&repo);
        fs::write(dir.0.join("file.txt"), "dirty\n").unwrap();
        assert_eq!(repo_progress(&dir.0).unwrap(), RepoProgress::Clean);
        let message = abort_in_progress(&dir.0).unwrap();
        assert_eq!(message, "Nothing to abort");
        let reopened = git2::Repository::open(&dir.0).unwrap();
        assert_eq!(head_oid(&reopened), before);
        assert_eq!(repo_progress(&dir.0).unwrap(), RepoProgress::Clean);
        assert_eq!(
            fs::read_to_string(dir.0.join("file.txt")).unwrap(),
            "dirty\n"
        );
    }

    #[test]
    fn checkout_remote_as_local_rejects_dotdot_and_dash() {
        let (dir, repo, _default) = init_two_branches();
        let before = head_oid(&repo);
        for (remote, local) in [
            ("../evil", "ok"),
            ("-n", "ok"),
            ("origin/main", "../evil"),
            ("origin/main", "-n"),
            ("origin/../main", "kept"),
            ("origin/main", "bad\nname"),
        ] {
            let err = checkout_remote_as_local(&dir.0, remote, local).unwrap_err();
            assert!(
                err.to_string().contains("unsafe"),
                "{remote:?} {local:?} => {err}"
            );
        }
        assert_eq!(head_oid(&repo), before);
        assert!(repo.find_branch("ok", BranchType::Local).is_err());
        assert!(repo.find_branch("kept", BranchType::Local).is_err());
    }

    #[test]
    fn checkout_remote_as_local_from_local_remote_tracking_ref() {
        // No network and no configured remote. A remote-tracking ref can be
        // created locally with git2; the happy path resolves that ref only.
        let (dir, repo, default) = init_two_branches();
        repo.set_head(&format!("refs/heads/second")).unwrap();
        checkout_head(&repo);
        let second = commit_file(&repo, "file.txt", "second\n", "second");
        repo.set_head(&format!("refs/heads/{default}")).unwrap();
        checkout_head(&repo);
        repo.reference(
            "refs/remotes/origin/second",
            second,
            false,
            "remote-tracking ref without a remote",
        )
        .unwrap();
        assert!(repo.find_remote("origin").is_err());

        let message = checkout_remote_as_local(&dir.0, "origin/second", "from-remote").unwrap();
        assert!(message.contains("from-remote"), "{message}");
        let reopened = git2::Repository::open(&dir.0).unwrap();
        let head = reopened.head().unwrap();
        assert_eq!(head.shorthand().unwrap(), "from-remote");
        assert_eq!(head.target().unwrap(), second);
        assert_eq!(
            fs::read_to_string(dir.0.join("file.txt")).unwrap(),
            "second\n"
        );
        assert_eq!(
            reopened
                .find_reference("refs/remotes/origin/second")
                .unwrap()
                .target()
                .unwrap(),
            second
        );
        assert!(reopened.find_remote("origin").is_err());

        let again = checkout_remote_as_local(&dir.0, "origin/second", "from-remote").unwrap_err();
        assert!(again.to_string().contains("already exists"), "{again}");
        let reopened = git2::Repository::open(&dir.0).unwrap();
        assert_eq!(reopened.head().unwrap().target().unwrap(), second);
    }

    #[test]
    fn abort_merge_clears_conflicts_and_keeps_head() {
        let (dir, repo, default) = init_two_branches();
        repo.set_head("refs/heads/second").unwrap();
        checkout_head(&repo);
        commit_file(&repo, "file.txt", "other\n", "other");
        let other = head_oid(&repo);
        repo.set_head(&format!("refs/heads/{default}")).unwrap();
        checkout_head(&repo);
        commit_file(&repo, "file.txt", "ours\n", "ours");
        let head_before = head_oid(&repo);
        {
            let repo = git2::Repository::open(&dir.0).unwrap();
            let annotated = repo.find_annotated_commit(other).unwrap();
            let mut options = git2::MergeOptions::new();
            repo.merge(&[&annotated], Some(&mut options), None).unwrap();
            assert!(repo.index().unwrap().has_conflicts());
            assert_eq!(repo_progress(&dir.0).unwrap(), RepoProgress::Merging);
        }
        let message = abort_in_progress(&dir.0).unwrap();
        assert_eq!(message, "Aborted merge");
        let repo = git2::Repository::open(&dir.0).unwrap();
        assert_eq!(repo_progress(&dir.0).unwrap(), RepoProgress::Clean);
        assert_eq!(head_oid(&repo), head_before);
        assert!(!repo.index().unwrap().has_conflicts());
        assert_eq!(
            fs::read_to_string(dir.0.join("file.txt")).unwrap(),
            "ours\n"
        );
    }

    #[test]
    fn abort_cherry_pick_and_revert_restore_clean_head() {
        let (dir, repo, default) = init_two_branches();
        repo.set_head("refs/heads/second").unwrap();
        checkout_head(&repo);
        let other = commit_file(&repo, "file.txt", "other\n", "other");
        repo.set_head(&format!("refs/heads/{default}")).unwrap();
        checkout_head(&repo);
        commit_file(&repo, "file.txt", "ours\n", "ours");
        let head_before = head_oid(&repo);
        {
            let repo = git2::Repository::open(&dir.0).unwrap();
            let commit = repo.find_commit(other).unwrap();
            let mut options = git2::CherrypickOptions::new();
            repo.cherrypick(&commit, Some(&mut options)).unwrap();
            assert_eq!(repo_progress(&dir.0).unwrap(), RepoProgress::CherryPicking);
        }
        assert_eq!(abort_in_progress(&dir.0).unwrap(), "Aborted cherry-pick");
        let repo = git2::Repository::open(&dir.0).unwrap();
        assert_eq!(repo_progress(&dir.0).unwrap(), RepoProgress::Clean);
        assert_eq!(head_oid(&repo), head_before);
        assert_eq!(
            fs::read_to_string(dir.0.join("file.txt")).unwrap(),
            "ours\n"
        );

        let reverted = commit_file(&repo, "note.txt", "note\n", "note");
        commit_file(&repo, "note.txt", "rewritten\n", "rewrite note");
        let head_before = head_oid(&repo);
        {
            let repo = git2::Repository::open(&dir.0).unwrap();
            let commit = repo.find_commit(reverted).unwrap();
            let mut options = git2::RevertOptions::new();
            repo.revert(&commit, Some(&mut options)).unwrap();
            assert_eq!(repo_progress(&dir.0).unwrap(), RepoProgress::Reverting);
        }
        assert_eq!(abort_in_progress(&dir.0).unwrap(), "Aborted revert");
        let repo = git2::Repository::open(&dir.0).unwrap();
        assert_eq!(repo_progress(&dir.0).unwrap(), RepoProgress::Clean);
        assert_eq!(head_oid(&repo), head_before);
        assert_eq!(
            fs::read_to_string(dir.0.join("note.txt")).unwrap(),
            "rewritten\n"
        );
    }

    #[test]
    fn abort_rebase_restores_the_branch_tip() {
        let (dir, repo, default) = init_two_branches();
        repo.set_head("refs/heads/second").unwrap();
        checkout_head(&repo);
        commit_file(&repo, "side.txt", "side\n", "side");
        let feature_oid = head_oid(&repo);
        repo.set_head(&format!("refs/heads/{default}")).unwrap();
        checkout_head(&repo);
        commit_file(&repo, "file.txt", "main-move\n", "main move");
        repo.set_head("refs/heads/second").unwrap();
        checkout_head(&repo);
        {
            let repo = git2::Repository::open(&dir.0).unwrap();
            let onto_oid = repo
                .find_reference(&format!("refs/heads/{default}"))
                .unwrap()
                .target()
                .unwrap();
            let onto = repo.find_annotated_commit(onto_oid).unwrap();
            let rebase = repo.rebase(None, None, Some(&onto), None).unwrap();
            drop(rebase);
            assert_eq!(repo_progress(&dir.0).unwrap(), RepoProgress::Rebasing);
        }
        assert_eq!(abort_in_progress(&dir.0).unwrap(), "Aborted rebase");
        let repo = git2::Repository::open(&dir.0).unwrap();
        assert_eq!(repo_progress(&dir.0).unwrap(), RepoProgress::Clean);
        let head = repo.head().unwrap();
        assert_eq!(head.shorthand().unwrap(), "second");
        assert_eq!(head.target().unwrap(), feature_oid);
    }
}
