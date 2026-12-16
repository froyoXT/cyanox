//! Find inside the open code or diff. The query is matched per line.

/// One match. `line` is a visual row. `column` is a character index on that row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FindHit {
    pub line: usize,
    pub column: usize,
}

/// Case-sensitive when the query contains an uppercase letter. Otherwise folded.
///
/// A miss does not copy the line. Folded queries compare `char::to_lowercase` as
/// each character is read.
pub fn find_hits(lines: &[impl AsRef<str>], query: &str) -> Vec<FindHit> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    if query.chars().any(|ch| ch.is_uppercase()) {
        find_sensitive(lines, query)
    } else {
        find_folded(lines, query)
    }
}

/// Next or previous match, wrapping. `current` is the hit already shown.
pub fn step_hit(len: usize, current: usize, backward: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if backward {
        if current == 0 { len - 1 } else { current - 1 }
    } else {
        (current + 1) % len
    }
}

fn find_sensitive(lines: &[impl AsRef<str>], needle: &str) -> Vec<FindHit> {
    if needle.is_empty() {
        return Vec::new();
    }
    let needle_chars = needle.chars().count();
    let mut hits = Vec::new();
    for (line_index, line) in lines.iter().enumerate() {
        let raw = line.as_ref();
        if raw.len() < needle.len() {
            continue;
        }
        // ASCII: byte offset and character index are the same, so a miss is one scan.
        if raw.is_ascii() {
            for (column, _) in raw.match_indices(needle) {
                hits.push(FindHit {
                    line: line_index,
                    column,
                });
            }
            continue;
        }
        let mut seen_bytes = 0;
        let mut seen_chars = 0;
        for (byte_idx, _) in raw.match_indices(needle) {
            seen_chars += raw[seen_bytes..byte_idx].chars().count();
            hits.push(FindHit {
                line: line_index,
                column: seen_chars,
            });
            seen_bytes = byte_idx + needle.len();
            seen_chars += needle_chars;
        }
    }
    hits
}

fn find_folded(lines: &[impl AsRef<str>], query: &str) -> Vec<FindHit> {
    let needle: Vec<char> = query.chars().flat_map(|ch| ch.to_lowercase()).collect();
    let n = needle.len();
    if n == 0 {
        return Vec::new();
    }
    // ASCII lowercase matches `char::to_lowercase`. Those lines stay on the original bytes.
    let needle_is_ascii = needle.iter().all(|ch| ch.is_ascii());
    let mut hits = Vec::new();
    let mut window = std::collections::VecDeque::new();
    for (line_index, line) in lines.iter().enumerate() {
        let raw = line.as_ref();
        if raw.is_ascii() {
            if needle_is_ascii {
                push_ascii_folded(&mut hits, line_index, raw, &needle);
            }
            continue;
        }
        push_unicode_folded(&mut hits, line_index, raw, &needle, &mut window);
    }
    hits
}

fn push_ascii_folded(hits: &mut Vec<FindHit>, line_index: usize, raw: &str, needle: &[char]) {
    let hay = raw.as_bytes();
    let n = needle.len();
    let mut column = 0;
    while column + n <= hay.len() {
        let matched = hay[column..column + n]
            .iter()
            .zip(needle)
            .all(|(byte, want)| byte.to_ascii_lowercase() == *want as u8);
        if matched {
            hits.push(FindHit {
                line: line_index,
                column,
            });
            column += n;
        } else {
            column += 1;
        }
    }
}

/// Folded column is an index in the `to_lowercase` stream, same as a pre-folded scan.
/// Hits do not overlap: a match consumes `needle.len()` folded characters.
fn push_unicode_folded(
    hits: &mut Vec<FindHit>,
    line_index: usize,
    raw: &str,
    needle: &[char],
    window: &mut std::collections::VecDeque<char>,
) {
    let n = needle.len();
    window.clear();
    if window.capacity() < n {
        window.reserve(n);
    }
    let mut produced = 0;
    for ch in raw.chars() {
        for lower in ch.to_lowercase() {
            window.push_back(lower);
            produced += 1;
            if window.len() < n {
                continue;
            }
            if window.iter().eq(needle) {
                hits.push(FindHit {
                    line: line_index,
                    column: produced - n,
                });
                window.clear();
            } else {
                window.pop_front();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_is_case_folded_until_the_query_has_an_uppercase_letter() {
        let lines = ["RequiredTestIsolation = Disabled;", "trigger OnRun()"];
        let folded = find_hits(&lines, "required");
        assert_eq!(folded, vec![FindHit { line: 0, column: 0 }]);
        assert_eq!(find_hits(&lines, "Required").len(), 1);
        assert!(find_hits(&lines, "REQUIRED").is_empty());
        assert!(find_hits(&lines, "   ").is_empty());
    }

    #[test]
    fn find_reports_every_hit_on_a_line_and_steps_wrap() {
        let lines = ["aa aa", "none"];
        let hits = find_hits(&lines, "aa");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].column, 3);
        assert_eq!(step_hit(2, 1, false), 0);
        assert_eq!(step_hit(2, 0, true), 1);
    }

    #[test]
    fn find_hits_only_line_1999_in_two_thousand_medium_lines() {
        let filler = "fn reconcile(batch: &Batch, cursor: usize) -> Status { cursor.checked_add(batch.n).is_some() }";
        assert!(filler.is_ascii());
        assert!(
            (60..=160).contains(&filler.len()),
            "fixture should be a medium source line, got {}",
            filler.len()
        );
        assert!(!filler.to_ascii_lowercase().contains("zyx_mark"));
        let mut lines = vec![filler.to_string(); 2000];
        lines[1999] = format!("{filler} ZYX_MARK");
        let started = std::time::Instant::now();
        let hits = find_hits(&lines, "zyx_mark");
        println!("find_hits on 2000 medium lines: {:?}", started.elapsed());
        assert_eq!(
            hits,
            vec![FindHit {
                line: 1999,
                column: filler.len() + 1,
            }]
        );
    }

    #[test]
    fn case_sensitive_miss_returns_nothing() {
        let lines = ["Café already open", "cafe is lowercase ascii"];
        assert!(find_hits(&lines, "CAFÉ").is_empty());
    }

    /// Old per-line fold, kept as the match-rule oracle. Tiny inputs only.
    fn reference_hits(lines: &[&str], query: &str) -> Vec<FindHit> {
        let query = query.trim();
        if query.is_empty() {
            return Vec::new();
        }
        let folded = !query.chars().any(|ch| ch.is_uppercase());
        let needle: String = if folded {
            query.chars().flat_map(|ch| ch.to_lowercase()).collect()
        } else {
            query.to_string()
        };
        let needle_chars: Vec<char> = needle.chars().collect();
        let n = needle_chars.len();
        if n == 0 {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for (line_index, raw) in lines.iter().enumerate() {
            let haystack: String = if folded {
                raw.chars().flat_map(|ch| ch.to_lowercase()).collect()
            } else {
                (*raw).to_string()
            };
            let chars: Vec<char> = haystack.chars().collect();
            if chars.len() < n {
                continue;
            }
            let mut column = 0;
            while column + n <= chars.len() {
                if chars[column..column + n] == needle_chars[..] {
                    hits.push(FindHit {
                        line: line_index,
                        column,
                    });
                    column += n;
                } else {
                    column += 1;
                }
            }
        }
        hits
    }

    #[test]
    fn find_hits_matches_the_previous_fold_rules() {
        let samples: [&[&str]; 8] = [
            &["RequiredTestIsolation = Disabled;", "trigger OnRun()"],
            &["aa aa", "none", "aaa", "aaaa", "abaa"],
            &["xİ", "İİ", "İ", "i\u{0307}"],
            &["\u{212A}elvin", "kelvin", "KELVIN"],
            &["éé Café", "ÉÉ café", ""],
            &["", "   ", "a"],
            &["AaAa", "aaaa", "aaa"],
            &["fn item() { return 1; }", "FN ITEM"],
        ];
        let queries = [
            "required",
            "Required",
            "REQUIRED",
            "aa",
            "aaa",
            "  aa  ",
            "i",
            "i\u{0307}",
            "k",
            "Café",
            "café",
            "CAFÉ",
            "",
            "   ",
            "A",
            "item",
            "ITEM",
        ];
        for lines in samples {
            for query in queries {
                assert_eq!(
                    find_hits(lines, query),
                    reference_hits(lines, query),
                    "query {query:?} lines {lines:?}"
                );
            }
        }
    }
}
