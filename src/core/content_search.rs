//! Bounded worktree content search. Reads with `std::fs` and never opens a git repository.

use std::fs;
use std::path::{Component, Path};

/// Paths considered per search. Later entries are not opened.
const MAX_PATHS: usize = 2_500;
/// Skip files larger than this. A file of exactly this size is still searched.
const MAX_BYTES: u64 = 512_000;
const BINARY_PROBE: usize = 512;
const PREVIEW_CHARS: usize = 160;

/// One content-search row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentHit {
    pub path: String,
    pub line: u32, // 1-based
    pub preview: String,
}

/// Search `paths` relative to `root` for `query`.
///
/// The query is trimmed. Empty, or shorter than 2 characters, returns nothing.
/// No uppercase letter means case-insensitive; any uppercase letter is exact.
/// At most 2500 paths are scanned. Missing files, files larger than 512_000
/// bytes, and files with a NUL in the first 512 bytes are skipped. `..` is not
/// followed. A joined path that does not start with `root` is skipped. Never
/// returns more than `limit` hits.
pub fn search_contents(
    root: &Path,
    paths: &[String],
    query: &str,
    limit: usize,
) -> Vec<ContentHit> {
    if limit == 0 {
        return Vec::new();
    }
    let query = query.trim();
    if query.chars().nth(1).is_none() {
        return Vec::new();
    }
    let ignore_case = !query.chars().any(|ch| ch.is_uppercase());
    let mut hits = Vec::new();
    for rel in paths.iter().take(MAX_PATHS) {
        if hits.len() >= limit {
            break;
        }
        let Some(text) = read_searchable(root, rel) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            if hits.len() >= limit {
                break;
            }
            if !line_matches(line, query, ignore_case) {
                continue;
            }
            hits.push(ContentHit {
                path: rel.clone(),
                line: (index + 1) as u32,
                preview: preview_of(line),
            });
        }
    }
    hits
}

/// Join `root` + `rel` only. Never canonicalizes, so `..` cannot be resolved by the OS.
fn read_searchable(root: &Path, rel: &str) -> Option<String> {
    let relative = Path::new(rel);
    if relative.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    let full = root.join(relative);
    if !full.starts_with(root) {
        return None;
    }
    let meta = fs::metadata(&full).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let bytes = fs::read(&full).ok()?;
    if bytes.len() > MAX_BYTES as usize || has_nul_prefix(&bytes) {
        return None;
    }
    Some(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    })
}

fn has_nul_prefix(bytes: &[u8]) -> bool {
    let end = bytes.len().min(BINARY_PROBE);
    bytes[..end].contains(&0)
}

fn line_matches(line: &str, query: &str, ignore_case: bool) -> bool {
    if ignore_case {
        contains_ignore_case(line, query)
    } else {
        line.contains(query)
    }
}

fn contains_ignore_case(hay: &str, needle: &str) -> bool {
    if needle.is_ascii() {
        return contains_ignore_ascii(hay, needle);
    }
    hay.to_lowercase().contains(&needle.to_lowercase())
}

fn contains_ignore_ascii(hay: &str, needle: &str) -> bool {
    let hay = hay.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || needle.len() > hay.len() {
        return false;
    }
    hay.windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn preview_of(line: &str) -> String {
    let trimmed = line.trim();
    match trimmed.char_indices().nth(PREVIEW_CHARS) {
        Some((end, _)) => trimmed[..end].to_string(),
        None => trimmed.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "cyanox-content-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn query_finds_the_right_line_and_path() {
        let dir = Scratch::new("find");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src").join("lib.rs"),
            "fn main() {}\n  // Needle lives here  \ngamma\n",
        )
        .unwrap();
        fs::write(dir.path().join("readme.txt"), "nothing to see\n").unwrap();
        let paths = vec![
            "missing.txt".to_string(),
            "src/lib.rs".to_string(),
            "readme.txt".to_string(),
        ];

        let hits = search_contents(dir.path(), &paths, "needle", 40);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "src/lib.rs");
        assert_eq!(hits[0].line, 2);
        assert_eq!(hits[0].preview, "// Needle lives here");

        let exact = search_contents(dir.path(), &paths, "Needle", 40);
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].path, "src/lib.rs");
        assert_eq!(exact[0].line, 2);

        assert!(search_contents(dir.path(), &paths, "NEEDLE", 40).is_empty());
    }

    #[test]
    fn dotdot_path_is_skipped() {
        let base = Scratch::new("dotdot");
        let root = base.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let secret = base.path().join("secret.txt");
        fs::write(&secret, "needle outside\n").unwrap();
        fs::write(root.join("notes..txt"), "needle inside\n").unwrap();

        let hits = search_contents(
            &root,
            &[
                "../secret.txt".to_string(),
                secret.to_string_lossy().into_owned(),
                "notes..txt".to_string(),
            ],
            "needle",
            40,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "notes..txt");
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[0].preview, "needle inside");
    }

    #[test]
    fn one_character_query_returns_nothing() {
        let dir = Scratch::new("short");
        fs::write(dir.path().join("a.txt"), "a\nab\n").unwrap();
        let paths = ["a.txt".to_string()];
        assert!(search_contents(dir.path(), &paths, "a", 40).is_empty());
        assert!(search_contents(dir.path(), &paths, "  a  ", 40).is_empty());
        assert!(search_contents(dir.path(), &paths, "", 40).is_empty());
        assert!(search_contents(dir.path(), &paths, "   ", 40).is_empty());

        let found = search_contents(dir.path(), &paths, "ab", 40);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, 2);
        assert_eq!(found[0].preview, "ab");
    }

    #[test]
    fn limit_is_honored() {
        let dir = Scratch::new("limit");
        fs::write(dir.path().join("a.txt"), "hit\nhit\nhit\nhit\n").unwrap();
        fs::write(dir.path().join("b.txt"), "hit\n").unwrap();
        let paths = ["a.txt".to_string(), "b.txt".to_string()];

        let hits = search_contents(dir.path(), &paths, "hit", 2);
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|hit| hit.path == "a.txt"));
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[1].line, 2);
        assert!(hits.iter().all(|hit| hit.preview == "hit"));
        assert!(search_contents(dir.path(), &paths, "hit", 0).is_empty());
    }

    #[test]
    fn preview_is_trimmed_and_capped_at_160_chars() {
        let dir = Scratch::new("preview");
        fs::write(
            dir.path().join("wide.txt"),
            format!("  {}  \n", "é".repeat(200)),
        )
        .unwrap();
        let hits = search_contents(dir.path(), &["wide.txt".to_string()], "éé", 40);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[0].preview.chars().count(), 160);
        assert!(hits[0].preview.chars().all(|ch| ch == 'é'));
    }

    #[test]
    fn skips_missing_binary_and_oversized_files() {
        let dir = Scratch::new("skip");
        fs::write(dir.path().join("bin.dat"), b"needle\0hidden").unwrap();
        let mut big = vec![b'x'; 512_001];
        big[..6].copy_from_slice(b"needle");
        fs::write(dir.path().join("big.txt"), &big).unwrap();
        let mut late = vec![b'y'; 600];
        late[..6].copy_from_slice(b"needle");
        late[520] = 0;
        fs::write(dir.path().join("late.txt"), &late).unwrap();
        fs::write(dir.path().join("ok.txt"), "needle ok\n").unwrap();

        let hits = search_contents(
            dir.path(),
            &[
                "missing.txt".to_string(),
                "bin.dat".to_string(),
                "big.txt".to_string(),
                "late.txt".to_string(),
                "ok.txt".to_string(),
            ],
            "needle",
            40,
        );
        assert_eq!(
            hits.iter().map(|hit| hit.path.as_str()).collect::<Vec<_>>(),
            vec!["late.txt", "ok.txt"]
        );
    }

    #[test]
    fn scans_at_most_2500_paths() {
        let dir = Scratch::new("cap");
        fs::write(dir.path().join("ok.txt"), "needle\n").unwrap();
        let mut paths = vec!["missing.txt".to_string(); 2_500];
        paths.push("ok.txt".to_string());
        assert!(search_contents(dir.path(), &paths, "needle", 40).is_empty());

        paths[0] = "ok.txt".to_string();
        let hits = search_contents(dir.path(), &paths, "needle", 40);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "ok.txt");
        assert_eq!(hits[0].line, 1);
    }
}