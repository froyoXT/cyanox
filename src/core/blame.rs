//! Line blame. Each returned row is one source line, copied out of the
//! libgit2 hunk before the blame object is dropped.

use std::path::Path;

use crate::core::repo::{oid_from_git, oid_to_git, open_repo, RepoError};
use crate::core::Oid;

/// Blame for one 1-based line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameLine {
    pub line: u32,
    pub oid: Oid,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub summary: String,
}

/// Blame `rel_path` at `at`, or at HEAD when `at` is `None`.
pub fn blame_file(
    repo_path: &Path,
    rel_path: &str,
    at: Option<Oid>,
) -> Result<Vec<BlameLine>, RepoError> {
    let repo = open_repo(repo_path)?;
    let mut options = git2::BlameOptions::new();
    if let Some(oid) = at {
        options.newest_commit(oid_to_git(oid)?);
    }
    let blame = repo.blame_file(Path::new(rel_path), Some(&mut options))?;
    let mut lines = Vec::new();
    for hunk in blame.iter() {
        let oid = oid_from_git(hunk.final_commit_id())?;
        let signature = hunk.final_signature();
        let author = signature
            .as_ref()
            .and_then(|sig| sig.name().ok())
            .unwrap_or("unknown")
            .to_string();
        let email = signature
            .as_ref()
            .and_then(|sig| sig.email().ok())
            .unwrap_or("")
            .to_string();
        let time = signature
            .as_ref()
            .map(|sig| sig.when().seconds())
            .unwrap_or(0);
        let summary = hunk
            .final_commit_id();
        let summary = repo
            .find_commit(summary)
            .ok()
            .and_then(|commit| commit.summary().ok().flatten().map(str::to_string))
            .unwrap_or_default();
        let start = hunk.final_start_line() as u32;
        let count = hunk.lines_in_hunk() as u32;
        for offset in 0..count {
            lines.push(BlameLine {
                line: start + offset,
                oid,
                author: author.clone(),
                email: email.clone(),
                time,
                summary: summary.clone(),
            });
        }
    }
    Ok(lines)
}