//! Rope-backed editor buffer and per-line syntax colors.
//!
//! Highlighting is per line, not a full parse state, so multiline strings can
//! be wrong. That keeps a 50k-line file from re-tokenizing the whole buffer
//! on every keystroke.

use std::cell::RefCell;
use std::ops::Range;
use std::sync::LazyLock;

use ropey::Rope;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Style, ThemeSet};
use syntect::parsing::SyntaxSet;

/// A colored byte span inside one line. `color` is `0xRRGGBB`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorSpan {
    pub range: Range<usize>,
    pub color: u32,
}

#[derive(Clone, Debug)]
struct Edit {
    start: usize,
    deleted: String,
    inserted: String,
}

/// Character-indexed buffer with a single-cursor undo stack.
#[derive(Clone, Debug)]
pub struct EditorBuffer {
    rope: Rope,
    cursor: usize,
    anchor: Option<usize>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    dirty: bool,
}

impl EditorBuffer {
    pub fn from_text(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
            cursor: 0,
            anchor: None,
            undo: Vec::new(),
            redo: Vec::new(),
            dirty: false,
        }
    }

    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_clean(&mut self) {
        self.dirty = false;
    }

    pub fn cursor(&self) -> usize {
        self.cursor.min(self.rope.len_chars())
    }

    pub fn line_count(&self) -> usize {
        self.rope.len_lines().max(1)
    }

    pub fn line(&self, index: usize) -> String {
        if index >= self.rope.len_lines() {
            return String::new();
        }
        self.rope
            .line(index)
            .to_string()
            .trim_end_matches(['\n', '\r'])
            .to_string()
    }

    pub fn select_all(&mut self) {
        if self.rope.len_chars() == 0 {
            self.anchor = None;
            self.cursor = 0;
            return;
        }
        self.anchor = Some(0);
        self.cursor = self.rope.len_chars();
    }

    pub fn select_line(&mut self, line: usize) {
        let last = self.rope.len_lines().saturating_sub(1);
        let line = line.min(last);
        let start = self.rope.line_to_char(line);
        let end = if line + 1 >= self.rope.len_lines() {
            self.rope.len_chars()
        } else {
            self.rope.line_to_char(line + 1)
        };
        self.anchor = Some(start);
        self.cursor = end;
    }

    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection()?;
        Some(self.rope.slice(start..end).to_string())
    }

    pub fn move_to_line(&mut self, line: usize) {
        let last = self.rope.len_lines().saturating_sub(1);
        let line = line.min(last);
        self.cursor = self.rope.line_to_char(line);
        self.anchor = None;
    }

    pub fn cursor_line_col(&self) -> (usize, usize) {
        let cursor = self.cursor();
        let line = self.rope.char_to_line(cursor);
        let col = cursor - self.rope.line_to_char(line);
        (line, col)
    }

    pub fn insert(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.delete_selection();
        let start = self.cursor();
        self.rope.insert(start, text);
        self.cursor = start + text.chars().count();
        self.push_undo(Edit {
            start,
            deleted: String::new(),
            inserted: text.to_string(),
        });
    }

    pub fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        let cursor = self.cursor();
        if cursor == 0 {
            return;
        }
        let start = cursor - 1;
        let deleted = self.rope.slice(start..cursor).to_string();
        self.rope.remove(start..cursor);
        self.cursor = start;
        self.push_undo(Edit {
            start,
            deleted,
            inserted: String::new(),
        });
    }

    pub fn delete_forward(&mut self) {
        if self.delete_selection() {
            return;
        }
        let cursor = self.cursor();
        if cursor >= self.rope.len_chars() {
            return;
        }
        let deleted = self.rope.slice(cursor..cursor + 1).to_string();
        self.rope.remove(cursor..cursor + 1);
        self.push_undo(Edit {
            start: cursor,
            deleted,
            inserted: String::new(),
        });
    }

    pub fn move_to(&mut self, cursor: usize, extend: bool) {
        let cursor = cursor.min(self.rope.len_chars());
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor());
            }
        } else {
            self.anchor = None;
        }
        self.cursor = cursor;
    }

    pub fn move_left(&mut self, extend: bool) {
        self.move_to(self.cursor().saturating_sub(1), extend);
    }

    pub fn move_right(&mut self, extend: bool) {
        self.move_to(self.cursor().saturating_add(1), extend);
    }

    pub fn move_up(&mut self, extend: bool) {
        let (line, col) = self.cursor_line_col();
        if line == 0 {
            self.move_to(0, extend);
            return;
        }
        self.move_to(self.line_col_to_char(line - 1, col), extend);
    }

    pub fn move_down(&mut self, extend: bool) {
        let (line, col) = self.cursor_line_col();
        if line + 1 >= self.rope.len_lines() {
            self.move_to(self.rope.len_chars(), extend);
            return;
        }
        self.move_to(self.line_col_to_char(line + 1, col), extend);
    }

    pub fn undo(&mut self) {
        let Some(edit) = self.undo.pop() else {
            return;
        };
        self.apply_inverse(&edit);
        self.redo.push(edit);
        self.dirty = true;
        self.anchor = None;
    }

    pub fn redo(&mut self) {
        let Some(edit) = self.redo.pop() else {
            return;
        };
        self.apply_forward(&edit);
        self.undo.push(edit);
        self.dirty = true;
        self.anchor = None;
    }

    fn line_col_to_char(&self, line: usize, col: usize) -> usize {
        let start = self.rope.line_to_char(line);
        let len = self.line(line).chars().count();
        start + col.min(len)
    }

    fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let cursor = self.cursor();
        if anchor == cursor {
            return None;
        }
        Some(if anchor < cursor {
            (anchor, cursor)
        } else {
            (cursor, anchor)
        })
    }

    fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection() else {
            return false;
        };
        let deleted = self.rope.slice(start..end).to_string();
        self.rope.remove(start..end);
        self.cursor = start;
        self.anchor = None;
        self.push_undo(Edit {
            start,
            deleted,
            inserted: String::new(),
        });
        true
    }

    fn push_undo(&mut self, edit: Edit) {
        self.undo.push(edit);
        self.redo.clear();
        self.dirty = true;
    }

    fn apply_inverse(&mut self, edit: &Edit) {
        let end = edit.start + edit.inserted.chars().count();
        if end <= self.rope.len_chars() && !edit.inserted.is_empty() {
            self.rope.remove(edit.start..end);
        }
        if !edit.deleted.is_empty() {
            self.rope.insert(edit.start, &edit.deleted);
        }
        self.cursor = edit.start + edit.deleted.chars().count();
    }

    fn apply_forward(&mut self, edit: &Edit) {
        let end = edit.start + edit.deleted.chars().count();
        if end <= self.rope.len_chars() && !edit.deleted.is_empty() {
            self.rope.remove(edit.start..end);
        }
        if !edit.inserted.is_empty() {
            self.rope.insert(edit.start, &edit.inserted);
        }
        self.cursor = edit.start + edit.inserted.chars().count();
    }
}

static SYNTAX: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);

/// Color the bytes of one source line. `extension` is `"rs"`, `"md"`, and so on.
///
/// A repeat of the same line and extension returns the stored spans. Painting
/// a visible page used to rebuild a syntect highlighter on every frame.
pub fn highlight_line(extension: &str, line: &str) -> Vec<ColorSpan> {
    if line.len() <= HIGHLIGHT_LINE_CAP {
        if let Some(spans) = cached_spans(extension, line) {
            return spans;
        }
    }
    let spans = highlight_line_uncached(extension, line);
    if line.len() <= HIGHLIGHT_LINE_CAP {
        store_spans(extension, line, &spans);
    }
    spans
}

/// One entry in the language picker. `token` is what [`highlight_line`] accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanguageChoice {
    pub name: String,
    pub token: String,
}

pub fn language_choices() -> &'static [LanguageChoice] {
    static CHOICES: LazyLock<Vec<LanguageChoice>> = LazyLock::new(build_language_choices);
    CHOICES.as_slice()
}

pub fn language_label(token: &str) -> String {
    if token.eq_ignore_ascii_case("al") {
        return "AL".into();
    }
    if token.is_empty() {
        return "Plain Text".into();
    }
    syntax_for(token).name.clone()
}

fn build_language_choices() -> Vec<LanguageChoice> {
    let mut choices = vec![
        LanguageChoice {
            name: "Plain Text".into(),
            token: "txt".into(),
        },
        LanguageChoice {
            name: "AL".into(),
            token: "al".into(),
        },
    ];
    for syntax in SYNTAX.syntaxes() {
        if syntax.name == "Plain Text" {
            continue;
        }
        let token = syntax
            .file_extensions
            .first()
            .cloned()
            .unwrap_or_else(|| syntax.name.to_ascii_lowercase());
        choices.push(LanguageChoice {
            name: syntax.name.clone(),
            token,
        });
    }
    choices.sort_by(|left, right| {
        left.name
            .to_ascii_lowercase()
            .cmp(&right.name.to_ascii_lowercase())
            .then(left.token.cmp(&right.token))
    });
    choices.dedup_by(|left, right| left.name == right.name);
    choices
}

fn syntax_for(token: &str) -> &'static syntect::parsing::SyntaxReference {
    let mapped = match token {
        "al" => "cs",
        other => other,
    };
    SYNTAX
        .find_syntax_by_extension(mapped)
        .or_else(|| SYNTAX.find_syntax_by_name(token))
        .or_else(|| SYNTAX.find_syntax_by_token(mapped))
        .unwrap_or_else(|| SYNTAX.find_syntax_plain_text())
}

fn highlight_line_uncached(extension: &str, line: &str) -> Vec<ColorSpan> {
    let syntax = syntax_for(extension);
    let theme = THEMES
        .themes
        .get("base16-ocean.dark")
        .or_else(|| THEMES.themes.values().next());
    let Some(theme) = theme else {
        return Vec::new();
    };
    let mut highlighter = HighlightLines::new(syntax, theme);
    let painted = highlighter
        .highlight_line(line, &SYNTAX)
        .unwrap_or_default();
    spans_from_styles(&painted)
}

const HIGHLIGHT_SLOTS: usize = 512;
const HIGHLIGHT_LINE_CAP: usize = 4096;

struct HighlightSlot {
    hash: u64,
    extension: String,
    line: String,
    spans: Vec<ColorSpan>,
}

thread_local! {
    static HIGHLIGHTS: RefCell<Vec<Option<HighlightSlot>>> = RefCell::new(Vec::new());
}

fn line_hash(extension: &str, line: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in extension.bytes().chain(line.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^ (line.len() as u64)
}

fn cached_spans(extension: &str, line: &str) -> Option<Vec<ColorSpan>> {
    let hash = line_hash(extension, line);
    HIGHLIGHTS.with(|slots| {
        let slots = slots.borrow();
        let slot = slots.get(hash as usize % HIGHLIGHT_SLOTS)?.as_ref()?;
        if slot.hash == hash && slot.extension == extension && slot.line == line {
            Some(slot.spans.clone())
        } else {
            None
        }
    })
}

fn store_spans(extension: &str, line: &str, spans: &[ColorSpan]) {
    let hash = line_hash(extension, line);
    let index = hash as usize % HIGHLIGHT_SLOTS;
    HIGHLIGHTS.with(|slots| {
        let mut slots = slots.borrow_mut();
        if slots.is_empty() {
            slots.resize_with(HIGHLIGHT_SLOTS, || None);
        }
        slots[index] = Some(HighlightSlot {
            hash,
            extension: extension.to_string(),
            line: line.to_string(),
            spans: spans.to_vec(),
        });
    });
}

/// Theme palettes include near-black inks. On the `#1e1e1e` editor those spans disappear.
fn readable_on_dark(color: syntect::highlighting::Color) -> u32 {
    if color.a == 0 {
        return 0xD4D4D4;
    }
    let ink = color.r as u32 * 3 + color.g as u32 * 6 + color.b as u32;
    if ink < 900 {
        0xD4D4D4
    } else {
        ((color.r as u32) << 16) | ((color.g as u32) << 8) | color.b as u32
    }
}

fn spans_from_styles(parts: &[(Style, &str)]) -> Vec<ColorSpan> {
    let mut spans = Vec::new();
    let mut at = 0usize;
    for (style, text) in parts {
        let len = text.len();
        if len == 0 {
            continue;
        }
        spans.push(ColorSpan {
            range: at..at + len,
            color: readable_on_dark(style.foreground),
        });
        at += len;
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_undo_and_redo_round_trip() {
        let mut buffer = EditorBuffer::from_text("ab");
        buffer.move_to(2, false);
        buffer.insert("c");
        assert_eq!(buffer.text(), "abc");
        assert!(buffer.dirty());
        buffer.undo();
        assert_eq!(buffer.text(), "ab");
        buffer.redo();
        assert_eq!(buffer.text(), "abc");
    }

    #[test]
    fn highlight_colors_stay_readable_on_a_dark_editor() {
        let spans = highlight_line(
            "al",
            "    YearlyLicenseCostLbl: Label 'Yearly license cost';",
        );
        assert!(!spans.is_empty());
        for span in spans {
            let r = (span.color >> 16) & 0xff;
            let g = (span.color >> 8) & 0xff;
            let b = span.color & 0xff;
            let ink = r * 3 + g * 6 + b;
            assert!(ink >= 900, "span color #{:06x} is too dark", span.color);
        }
    }

    #[test]
    fn highlight_repeat_matches_the_first_paint() {
        let line = "    YearlyLicenseCostLbl: Label 'Yearly license cost';";
        let cold_at = std::time::Instant::now();
        let first = highlight_line("al", line);
        let cold = cold_at.elapsed();
        let warm_at = std::time::Instant::now();
        for _ in 0..40 {
            assert_eq!(highlight_line("al", line), first);
        }
        let warm = warm_at.elapsed();
        eprintln!("highlight cold {cold:?} warm40 {warm:?}");
        assert!(warm < cold * 40, "cached paints were not cheaper than 40 cold paints");
    }

    #[test]
    fn backspace_removes_the_character_before_the_cursor() {
        let mut buffer = EditorBuffer::from_text("ab");
        buffer.move_to(2, false);
        buffer.backspace();
        assert_eq!(buffer.text(), "a");
        assert_eq!(buffer.cursor(), 1);
    }

    #[test]
    fn highlight_rust_line_returns_spans() {
        let spans = highlight_line("rs", "fn main() {}");
        assert!(!spans.is_empty());
        assert!(spans.iter().any(|span| !span.range.is_empty()));
    }

    #[test]
    fn rust_and_al_are_selectable_languages() {
        let choices = super::language_choices();
        assert!(choices.iter().any(|choice| choice.name == "Rust" && choice.token == "rs"));
        assert!(choices.iter().any(|choice| choice.name == "AL" && choice.token == "al"));
        assert_eq!(super::language_label("rs"), "Rust");
        assert_eq!(super::language_label("al"), "AL");
        assert!(choices.len() > 20, "language list collapsed");
    }
}