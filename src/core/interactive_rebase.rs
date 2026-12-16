//! Interactive rebase planner and replay. GPUI must not be imported here.
//!
//! [`plan`] is pure. [`apply`] runs off the UI thread: it checks out `onto`
//! and cherry-picks the kept commits with git2. A mixed reset is the wrong
//! start — it would move HEAD and leave the worktree behind — so the onto
//! tree is checked out instead. On conflict or any later error the pre-apply
//! HEAD is restored and cherry-pick state is cleared. The repository is not
//! left mid-rebase.
//!
//! `Edit` is intentionally absent. Stopping on a commit needs a conflict UI
//! this crate does not have.

use std::path::Path;

use git2::build::CheckoutBuilder;
use git2::{CherrypickOptions, Signature};

use crate::core::repo::{oid_from_git, oid_to_git, open_repo, RepoError};
use crate::core::Oid;

/// One commit a todo list can name. `oid` is the full 40-character hex id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitEntry {
    pub oid: String,
    pub subject: String,
    pub message: String,
}

/// What to do with one commit. There is no `Edit` variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Todo {
    Pick(CommitEntry),
    /// Replay the commit, but commit `message` instead of the original text.
    Reword(CommitEntry, String),
    Squash(CommitEntry),
    Fixup(CommitEntry),
    Drop(CommitEntry),
}

impl Todo {
    /// The commit this verb applies to.
    pub fn entry(&self) -> &CommitEntry {
        match self {
            Todo::Pick(entry)
            | Todo::Reword(entry, _)
            | Todo::Squash(entry)
            | Todo::Fixup(entry)
            | Todo::Drop(entry) => entry,
        }
    }
}

/// One cherry-pick in the replay. Dropped todos are omitted.
///
/// `message` is the text to write. [`Step::SquashIntoPrevious`] replaces the
/// previous replayed commit's message: squash joins subject+body onto it,
/// fixup keeps that previous message only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Pick { oid: String, message: String },
    SquashIntoPrevious { oid: String, message: String },
}

impl Step {
    fn oid(&self) -> &str {
        match self {
            Step::Pick { oid, .. } | Step::SquashIntoPrevious { oid, .. } => oid,
        }
    }

    fn message(&self) -> &str {
        match self {
            Step::Pick { message, .. } | Step::SquashIntoPrevious { message, .. } => message,
        }
    }

    fn amends_previous(&self) -> bool {
        matches!(self, Step::SquashIntoPrevious { .. })
    }
}

/// Validate `todos` and turn them into an ordered replay.
///
/// The first kept commit cannot be squash or fixup. A reword message must
/// contain a non-whitespace character. An empty list, or a list of only
/// drops, is valid and yields an empty replay; the caller resets to onto.
pub fn plan(todos: &[Todo]) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    let mut accumulated: Option<String> = None;

    for todo in todos {
        let oid = todo.entry().oid.clone();
        match todo {
            Todo::Drop(_) => continue,
            Todo::Reword(_, raw) => {
                let message = raw.trim();
                if message.is_empty() {
                    return Err("reword message is empty".into());
                }
                push_pick(&mut steps, &mut accumulated, &oid, message.to_string());
            }
            Todo::Pick(entry) => {
                push_pick(&mut steps, &mut accumulated, &oid, entry_text(entry));
            }
            Todo::Squash(entry) => {
                let previous = accumulated.as_deref().ok_or_else(|| {
                    "the first kept commit cannot be squash or fixup".to_string()
                })?;
                let message = join_messages(previous, &entry_text(entry));
                accumulated = Some(message.clone());
                steps.push(Step::SquashIntoPrevious { oid, message });
            }
            Todo::Fixup(_) => {
                let message = accumulated.clone().ok_or_else(|| {
                    "the first kept commit cannot be squash or fixup".to_string()
                })?;
                steps.push(Step::SquashIntoPrevious { oid, message });
            }
        }
    }

    Ok(steps)
}

/// Replay `todos` onto `onto_rev` in the repository that contains `repo_path`.
///
/// Checks out `onto_rev` (not a mixed reset), then cherry-picks each kept
/// commit. Reword commits the cherry-pick with the new message. Squash and
/// fixup amend the previous replayed commit so the planned message replaces
/// it. Returns a short status line, or [`RepoError`].
///
/// If checkout or any cherry-pick fails, HEAD — the branch ref when one was
/// attached, otherwise the detached commit — and the worktree are restored
/// to the pre-apply commit and cherry-pick state is removed.
/// Commits after `onto_rev` on HEAD's first-parent line, oldest first, all `Pick`.
///
/// `onto_rev` itself is not included. Fails when it is not a first-parent
/// ancestor within 40 commits, so a click on an unrelated commit does not
/// invent a range.
pub fn todos_after(repo_path: &Path, onto_rev: &str) -> Result<Vec<Todo>, RepoError> {
    let repo = open_repo(repo_path)?;
    let onto = resolve_rev(&repo, onto_rev)?;
    let onto_id = onto.id();
    let mut commit = repo.head()?.peel_to_commit()?;
    let mut found = Vec::new();
    for _ in 0..40 {
        if commit.id() == onto_id {
            found.reverse();
            return Ok(found.into_iter().map(|commit| Todo::Pick(entry_from(&commit))).collect());
        }
        found.push(commit.clone());
        if commit.parent_count() == 0 {
            break;
        }
        commit = commit.parent(0)?;
    }
    if commit.id() == onto_id {
        found.reverse();
        return Ok(found.into_iter().map(|commit| Todo::Pick(entry_from(&commit))).collect());
    }
    Err(RepoError::NotFound(
        "that commit is not a first-parent ancestor of HEAD, or the range is longer than 40".into(),
    ))
}

fn entry_from(commit: &git2::Commit<'_>) -> CommitEntry {
    CommitEntry {
        oid: commit.id().to_string(),
        subject: commit.summary().ok().flatten().unwrap_or("commit").to_string(),
        message: commit.message().unwrap_or("").to_string(),
    }
}

pub fn apply(repo_path: &Path, onto_rev: &str, todos: &[Todo]) -> Result<String, RepoError> {
    let steps = plan(todos).map_err(RepoError::NotFound)?;
    let repo = open_repo(repo_path)?;
    let (original_oid, branch) = current_head(&repo)?;
    let onto = resolve_rev(&repo, onto_rev)?;
    for step in &steps {
        let _commit = commit_from_hex(&repo, step.oid())?;
    }
    let sig = signature(&repo)?;

    if let Err(err) = checkout_onto(&repo, &onto, branch.as_deref()) {
        return abort_err(&repo, original_oid, branch.as_deref(), err);
    }
    for step in &steps {
        if let Err(err) = replay_step(&repo, step, &sig, branch.as_deref()) {
            return abort_err(&repo, original_oid, branch.as_deref(), err);
        }
    }
    if let Err(err) = repo.cleanup_state() {
        return abort_err(&repo, original_oid, branch.as_deref(), err.into());
    }
    Ok(success_message(&repo, onto_rev, &steps))
}

fn push_pick(steps: &mut Vec<Step>, accumulated: &mut Option<String>, oid: &str, message: String) {
    *accumulated = Some(message.clone());
    steps.push(Step::Pick {
        oid: oid.to_string(),
        message,
    });
}

/// Full text of a commit. `message` already holds subject+body when its first
/// line is the subject. A body-only `message` is joined to `subject`.
fn entry_text(entry: &CommitEntry) -> String {
    let subject = entry.subject.trim();
    let message = entry.message.trim();
    if message.is_empty() {
        return subject.to_string();
    }
    if subject.is_empty() {
        return message.to_string();
    }
    let first_line = message.lines().next().unwrap_or("");
    if first_line.trim() == subject {
        message.to_string()
    } else {
        format!("{subject}\n\n{message}")
    }
}

fn join_messages(previous: &str, addition: &str) -> String {
    let previous = previous.trim();
    let addition = addition.trim();
    if previous.is_empty() {
        return addition.to_string();
    }
    if addition.is_empty() {
        return previous.to_string();
    }
    format!("{previous}\n\n{addition}")
}

fn success_message(repo: &git2::Repository, onto_rev: &str, steps: &[Step]) -> String {
    let commits = steps
        .iter()
        .filter(|step| matches!(step, Step::Pick { .. }))
        .count();
    let short = repo
        .head()
        .ok()
        .and_then(|head| head.peel_to_commit().ok())
        .and_then(|commit| oid_from_git(commit.id()).ok())
        .map(|oid| oid.short())
        .unwrap_or_else(|| "HEAD".into());
    format!("Replayed {commits} commit(s) onto {onto_rev} ({short})")
}

fn current_head(repo: &git2::Repository) -> Result<(git2::Oid, Option<String>), RepoError> {
    let head = repo
        .head()
        .map_err(|_| RepoError::NotFound("no HEAD to rebase".into()))?;
    let oid = head.peel_to_commit()?.id();
    if repo.head_detached()? || !head.is_branch() {
        return Ok((oid, None));
    }
    Ok((oid, Some(head.name()?.to_string())))
}

fn resolve_rev<'repo>(
    repo: &'repo git2::Repository,
    rev: &str,
) -> Result<git2::Commit<'repo>, RepoError> {
    let object = repo
        .revparse_single(rev)
        .map_err(|_| RepoError::NotFound(format!("revision {rev}")))?;
    object
        .peel_to_commit()
        .map_err(|_| RepoError::NotFound(format!("revision {rev}")))
}

fn oid_from_hex(hex: &str) -> Result<Oid, RepoError> {
    let hex = hex.trim();
    if hex.len() != 40 || !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(RepoError::NotFound(format!("revision {hex}")));
    }
    let mut bytes = [0u8; 20];
    for (index, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let text = std::str::from_utf8(chunk)
            .map_err(|_| RepoError::NotFound(format!("revision {hex}")))?;
        bytes[index] = u8::from_str_radix(text, 16)
            .map_err(|_| RepoError::NotFound(format!("revision {hex}")))?;
    }
    Ok(Oid::from_bytes(bytes))
}

fn commit_from_hex<'repo>(
    repo: &'repo git2::Repository,
    hex: &str,
) -> Result<git2::Commit<'repo>, RepoError> {
    let oid = oid_to_git(oid_from_hex(hex)?)?;
    repo.find_commit(oid)
        .map_err(|_| RepoError::NotFound(format!("revision {hex}")))
}

/// Check out `commit` and point the current branch, or detached HEAD, at it.
///
/// Mixed reset is wrong here: it would move HEAD and the index but leave the
/// worktree on the pre-rebase files, and the next cherry-pick would apply
/// against that tree.
fn checkout_onto(
    repo: &git2::Repository,
    commit: &git2::Commit,
    branch: Option<&str>,
) -> Result<(), RepoError> {
    force_checkout(repo, commit)?;
    point_head_at(repo, commit.id(), branch)
}

fn force_checkout(repo: &git2::Repository, commit: &git2::Commit) -> Result<(), RepoError> {
    let tree = commit.tree()?;
    {
        let mut index = repo.index()?;
        index.read_tree(&tree)?;
        index.write()?;
    }
    let mut checkout = CheckoutBuilder::new();
    checkout.force();
    repo.checkout_tree(commit.as_object(), Some(&mut checkout))?;
    Ok(())
}

fn point_head_at(
    repo: &git2::Repository,
    oid: git2::Oid,
    branch: Option<&str>,
) -> Result<(), RepoError> {
    if let Some(full) = branch {
        let mut reference = repo.find_reference(full)?;
        reference.set_target(oid, "cyanox: interactive rebase")?;
        repo.set_head(full)?;
    } else {
        repo.set_head_detached(oid)?;
    }
    Ok(())
}

fn replay_step(
    repo: &git2::Repository,
    step: &Step,
    sig: &Signature<'static>,
    branch: Option<&str>,
) -> Result<(), RepoError> {
    let source = commit_from_hex(repo, step.oid())?;
    let mut options = CherrypickOptions::new();
    if source.parent_count() > 1 {
        options.mainline(1);
    }
    repo.cherrypick(&source, Some(&mut options)).map_err(|err| {
        RepoError::NotFound(format!("interactive rebase failed ({err}); aborted"))
    })?;
    if repo.index()?.has_conflicts() {
        return Err(RepoError::NotFound(
            "interactive rebase hit conflicts; aborted".into(),
        ));
    }

    let tree_id = {
        let mut index = repo.index()?;
        index.write_tree()?
    };
    let tree = repo.find_tree(tree_id)?;
    let head = repo.head()?.peel_to_commit()?;
    // `commit(Some("HEAD"), ...)` refuses a parent that is not the current
    // tip, so squash/fixup create the object and then move the branch.
    let new_id = if step.amends_previous() {
        let parents: Vec<git2::Commit> = head.parents().collect();
        let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
        let author = head.author();
        repo.commit(None, &author, sig, step.message(), &tree, &parent_refs)?
    } else {
        let author = source.author();
        repo.commit(None, &author, sig, step.message(), &tree, &[&head])?
    };
    point_head_at(repo, new_id, branch)?;
    repo.cleanup_state()?;
    Ok(())
}

/// Put the repository back on the pre-apply commit.
///
/// The branch ref is moved back when HEAD was attached. The index and
/// worktree are force-checked out to that commit — not mixed-reset, which
/// would leave conflict markers in the worktree. Cherry-pick state is
/// cleared even if the checkout fails.
fn abort_to(
    repo: &git2::Repository,
    oid: git2::Oid,
    branch: Option<&str>,
) -> Result<(), RepoError> {
    let _ = repo.cleanup_state();
    let commit = repo.find_commit(oid)?;
    let restored = force_checkout(repo, &commit).and_then(|_| point_head_at(repo, oid, branch));
    let cleaned = repo.cleanup_state().map_err(RepoError::from);
    restored.and(cleaned)
}

fn abort_err(
    repo: &git2::Repository,
    original: git2::Oid,
    branch: Option<&str>,
    err: RepoError,
) -> Result<String, RepoError> {
    if let Err(abort_err) = abort_to(repo, original, branch) {
        return Err(RepoError::NotFound(format!(
            "{err}; abort also failed: {abort_err}"
        )));
    }
    Err(err)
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
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use git2::build::CheckoutBuilder;

    use crate::core::repo::oid_from_git;
    use crate::core::Oid;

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
        let path = std::env::temp_dir().join(format!("cyanox-rebase-{nanos}-{n}"));
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn identity(repo: &git2::Repository) {
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Tester").unwrap();
        config.set_str("user.email", "tester@example.com").unwrap();
        config.set_str("core.autocrlf", "false").unwrap();
        config.set_str("core.filemode", "false").unwrap();
    }

    fn write_and_commit(repo: &git2::Repository, file: &str, body: &str, message: &str) -> Oid {
        let root = repo.workdir().unwrap().to_path_buf();
        fs::write(root.join(file), body).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new(file)).unwrap();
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

    fn head_name(repo: &git2::Repository) -> String {
        repo.head().unwrap().shorthand().unwrap().to_string()
    }

    fn checkout_branch(repo: &git2::Repository, name: &str) {
        repo.set_head(&format!("refs/heads/{name}")).unwrap();
        let mut checkout = CheckoutBuilder::new();
        checkout.force();
        repo.checkout_head(Some(&mut checkout)).unwrap();
    }

    fn branch_from_head(repo: &git2::Repository, name: &str) {
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch(name, &head, false).unwrap();
        checkout_branch(repo, name);
    }

    fn entry(oid: &str, subject: &str, message: &str) -> CommitEntry {
        CommitEntry {
            oid: oid.to_string(),
            subject: subject.to_string(),
            message: message.to_string(),
        }
    }

    fn entry_oid(oid: Oid, subject: &str, message: &str) -> CommitEntry {
        entry(&oid.to_hex(), subject, message)
    }

    #[test]
    fn plan_rejects_squash_first_and_empty_reword() {
        let squash_first = plan(&[Todo::Squash(entry("1", "fix", "fix"))]).unwrap_err();
        assert!(
            squash_first.contains("squash") || squash_first.contains("first"),
            "{squash_first}"
        );
        let fixup_first = plan(&[Todo::Fixup(entry("1", "fix", "fix"))]).unwrap_err();
        assert!(
            fixup_first.contains("fixup") || fixup_first.contains("first"),
            "{fixup_first}"
        );
        let after_drop = plan(&[
            Todo::Drop(entry("1", "gone", "gone")),
            Todo::Squash(entry("2", "fix", "fix")),
        ])
        .unwrap_err();
        assert!(after_drop.contains("first"), "{after_drop}");
        let empty_reword = plan(&[Todo::Reword(entry("1", "fix", "fix"), "  \n\t".into())])
            .unwrap_err();
        assert!(
            empty_reword.to_lowercase().contains("empty"),
            "{empty_reword}"
        );

        assert!(plan(&[]).unwrap().is_empty());
        assert!(plan(&[Todo::Drop(entry("1", "gone", "gone"))])
            .unwrap()
            .is_empty());

        let reworded = plan(&[Todo::Reword(entry("abc", "old", "old"), "  kept  ".into())]).unwrap();
        assert_eq!(
            reworded,
            vec![Step::Pick {
                oid: "abc".into(),
                message: "kept".into(),
            }]
        );
    }

    #[test]
    fn plan_squash_joins_subject_body_and_fixup_keeps_previous() {
        let steps = plan(&[
            Todo::Pick(entry("a", "alpha", "alpha\n\nfirst body")),
            Todo::Squash(entry("b", "beta", "only the body")),
            Todo::Fixup(entry("c", "gamma", "gamma should not appear")),
            Todo::Drop(entry("d", "delta", "delta")),
        ])
        .unwrap();

        let joined = "alpha\n\nfirst body\n\nbeta\n\nonly the body";
        assert_eq!(
            steps,
            vec![
                Step::Pick {
                    oid: "a".into(),
                    message: "alpha\n\nfirst body".into(),
                },
                Step::SquashIntoPrevious {
                    oid: "b".into(),
                    message: joined.into(),
                },
                Step::SquashIntoPrevious {
                    oid: "c".into(),
                    message: joined.into(),
                },
            ]
        );
    }

    #[test]
    fn apply_pick_replays_one_commit_onto_main() {
        let (dir, repo) = init();
        write_and_commit(&repo, "file.txt", "base\n", "base");
        let onto_name = head_name(&repo);
        branch_from_head(&repo, "feature");
        let side = write_and_commit(&repo, "other.txt", "side\n", "side work");
        checkout_branch(&repo, &onto_name);
        let main_move = write_and_commit(&repo, "file.txt", "main\n", "main move");
        checkout_branch(&repo, "feature");

        let result = apply(
            &dir.0,
            &onto_name,
            &[Todo::Pick(entry_oid(side, "side work", "side work"))],
        )
        .unwrap();
        assert!(result.contains("Replayed"), "{result}");
        assert!(result.contains(&onto_name), "{result}");

        let head = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.summary().unwrap(), Some("side work"));
        assert_eq!(oid_from_git(head.parent(0).unwrap().id()).unwrap(), main_move);
        assert_eq!(head_name(&repo), "feature");
        assert!(!repo.head_detached().unwrap());
        assert_eq!(fs::read_to_string(dir.0.join("file.txt")).unwrap(), "main\n");
        assert_eq!(fs::read_to_string(dir.0.join("other.txt")).unwrap(), "side\n");
        let main_ref = repo
            .find_reference(&format!("refs/heads/{onto_name}"))
            .unwrap();
        assert_eq!(
            oid_from_git(main_ref.target().unwrap()).unwrap(),
            main_move
        );
    }

    #[test]
    fn apply_drop_skips_a_commit() {
        let (dir, repo) = init();
        let base = write_and_commit(&repo, "file.txt", "base\n", "base");
        let onto_name = head_name(&repo);
        branch_from_head(&repo, "feature");
        let dropped = write_and_commit(&repo, "a.txt", "a\n", "add a");
        let kept = write_and_commit(&repo, "b.txt", "b\n", "add b");

        apply(
            &dir.0,
            &onto_name,
            &[
                Todo::Drop(entry_oid(dropped, "add a", "add a")),
                Todo::Pick(entry_oid(kept, "add b", "add b")),
            ],
        )
        .unwrap();

        let head = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.summary().unwrap(), Some("add b"));
        assert_eq!(head.parent_count(), 1);
        assert_eq!(oid_from_git(head.parent(0).unwrap().id()).unwrap(), base);
        assert!(!dir.0.join("a.txt").exists());
        assert_eq!(fs::read_to_string(dir.0.join("b.txt")).unwrap(), "b\n");
        assert_eq!(fs::read_to_string(dir.0.join("file.txt")).unwrap(), "base\n");
    }

    #[test]
    fn apply_squash_combines_two_messages_into_one_commit() {
        let (dir, repo) = init();
        let base = write_and_commit(&repo, "file.txt", "base\n", "base");
        let onto_name = head_name(&repo);
        branch_from_head(&repo, "feature");
        let first = write_and_commit(&repo, "a.txt", "a\n", "add a\n\nbody a");
        let second = write_and_commit(&repo, "b.txt", "b\n", "add b\n\nbody b");

        apply(
            &dir.0,
            &onto_name,
            &[
                Todo::Pick(entry_oid(first, "add a", "add a\n\nbody a")),
                Todo::Squash(entry_oid(second, "add b", "add b\n\nbody b")),
            ],
        )
        .unwrap();

        let head = repo.head().unwrap().peel_to_commit().unwrap();
        let message = head.message().unwrap();
        assert!(message.contains("add a"), "{message}");
        assert!(message.contains("body a"), "{message}");
        assert!(message.contains("add b"), "{message}");
        assert!(message.contains("body b"), "{message}");
        assert_eq!(head.parent_count(), 1);
        assert_eq!(oid_from_git(head.parent(0).unwrap().id()).unwrap(), base);
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "a\n");
        assert_eq!(fs::read_to_string(dir.0.join("b.txt")).unwrap(), "b\n");
    }

    #[test]
    fn apply_reword_changes_the_message() {
        let (dir, repo) = init();
        let base = write_and_commit(&repo, "file.txt", "base\n", "base");
        let onto_name = head_name(&repo);
        branch_from_head(&repo, "feature");
        let original = write_and_commit(&repo, "note.txt", "note\n", "old subject");

        apply(
            &dir.0,
            &onto_name,
            &[Todo::Reword(
                entry_oid(original, "old subject", "old subject"),
                "fresh subject\n\nrewritten body".into(),
            )],
        )
        .unwrap();

        let head = repo.head().unwrap().peel_to_commit().unwrap();
        let message = head.message().unwrap();
        assert_eq!(head.summary().unwrap(), Some("fresh subject"));
        assert!(message.contains("rewritten body"), "{message}");
        assert!(!message.contains("old subject"), "{message}");
        assert_eq!(oid_from_git(head.parent(0).unwrap().id()).unwrap(), base);
        assert_eq!(fs::read_to_string(dir.0.join("note.txt")).unwrap(), "note\n");
    }

    #[test]
    fn apply_conflict_aborts_to_pre_apply_head() {
        let (dir, repo) = init();
        write_and_commit(&repo, "file.txt", "base\n", "base");
        let onto_name = head_name(&repo);
        branch_from_head(&repo, "feature");
        let feature = write_and_commit(&repo, "file.txt", "feature\n", "feature edit");
        checkout_branch(&repo, &onto_name);
        write_and_commit(&repo, "file.txt", "main\n", "main edit");
        checkout_branch(&repo, "feature");
        let before = repo.head().unwrap().peel_to_commit().unwrap().id();

        let err = apply(
            &dir.0,
            &onto_name,
            &[Todo::Pick(entry_oid(feature, "feature edit", "feature edit"))],
        )
        .unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("conflict") || text.contains("aborted"),
            "{text}"
        );

        let after = repo.head().unwrap().peel_to_commit().unwrap().id();
        assert_eq!(before, after);
        assert_eq!(head_name(&repo), "feature");
        assert!(!repo.head_detached().unwrap());
        assert_eq!(repo.state(), git2::RepositoryState::Clean);
        assert_eq!(fs::read_to_string(dir.0.join("file.txt")).unwrap(), "feature\n");
    }
}
