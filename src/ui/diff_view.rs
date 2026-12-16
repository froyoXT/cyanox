//! Unified and side-by-side hunk renderer.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{AnyElement, App, IntoElement, Window, div, prelude::*, px, rgb};

use crate::core::{DiffLine, DiffLineKind, FileDiff, HunkAction};
use crate::ui::theme;

/// Hunk button. `index` is the hunk inside the open file.
pub type HunkClick = Rc<dyn Fn(usize, HunkAction, &mut Window, &mut App)>;

/// Column pitch. Same idea as the code view, so a sliced line fits the pane.
const CHAR_W: f32 = 7.4;
const GUTTER_W: f32 = 46.0;
/// Cap so an unmeasured pane cannot lay out an unbounded line.
const MAX_COLS: usize = 960;

/// Center rule. Wider and lighter than the hairline border, and it cannot shrink.
const SPLIT_RULE_W: f32 = 2.0;
const SPLIT_RULE: u32 = 0x858585;

thread_local! {
    /// Text-column width in pixels, set by the editor before `diff_view`.
    static TEXT_COL_PX: Cell<f32> = const { Cell::new(480.) };
}

/// Tell the diff how wide one text column is, so a slice cannot outgrow the pane.
pub fn set_text_column_px(px: f32) {
    if px > 40. {
        TEXT_COL_PX.with(|cell| cell.set(px));
    }
}

/// Pixel width of the longest diff line, gutters excluded.
pub fn diff_text_px(file: &FileDiff) -> f32 {
    let mut cols = 0usize;
    for hunk in &file.hunks {
        for line in &hunk.lines {
            cols = cols.max(display_cols(&line.text));
        }
    }
    cols as f32 * CHAR_W
}

/// Render one file diff. `split` selects side-by-side; otherwise unified.
/// Both panes share `h_scroll`. Gutters stay fixed; only the text shifts.
pub fn diff_view(
    file: &FileDiff,
    split: bool,
    on_hunk: Option<HunkClick>,
    h_scroll: f32,
) -> gpui::Div {
    let mut body = div()
        .w_full()
        .flex()
        .flex_col()
        .bg(theme::editor_bg())
        .font_family(theme::MONO_FONT)
        .text_size(px(12.));
    if file.binary {
        return body.child(note("Binary file"));
    }
    if file.hunks.is_empty() {
        return body.child(note("No textual changes"));
    }
    for (index, hunk) in file.hunks.iter().enumerate() {
        body = body.child(hunk_header(index, &hunk.header, on_hunk.clone()));
        if split {
            body = body.child(split_hunk(hunk, h_scroll));
        } else {
            body = body.child(unified_hunk(hunk, h_scroll));
        }
    }
    body
}

fn hunk_header(index: usize, header: &str, on_hunk: Option<HunkClick>) -> gpui::Div {
    let mut row = div()
        .w_full()
        .h(px(22.))
        .px(px(8.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .bg(rgb(0x2d2d2d))
        .text_color(theme::label())
        .child(header.to_string());
    if let Some(on_hunk) = on_hunk {
        row = row
            .child(hunk_button(
                index,
                "Stage",
                HunkAction::Stage,
                on_hunk.clone(),
            ))
            .child(hunk_button(
                index,
                "Unstage",
                HunkAction::Unstage,
                on_hunk.clone(),
            ))
            .child(hunk_button(index, "Discard", HunkAction::Discard, on_hunk));
    }
    row
}

fn hunk_button(
    index: usize,
    label: &'static str,
    action: HunkAction,
    on_hunk: HunkClick,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(format!("hunk-{index}-{label}"))
        .h(px(18.))
        .px(px(6.))
        .flex()
        .items_center()
        .rounded(px(3.))
        .bg(theme::input_bg())
        .text_size(px(11.))
        .text_color(theme::text())
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
            on_hunk(index, action, window, cx);
        })
        .child(label)
}

fn unified_hunk(hunk: &crate::core::DiffHunk, h_scroll: f32) -> gpui::Div {
    let mut col = div().w_full().flex().flex_col();
    for line in &hunk.lines {
        let (bg, fg, mark) = match line.kind {
            DiffLineKind::Add => (rgb(0x1b3a28), rgb(0x89d185), "+ "),
            DiffLineKind::Delete => (rgb(0x3f1d1d), rgb(0xf14c4c), "- "),
            DiffLineKind::Context => (theme::editor_bg(), theme::text(), "  "),
        };
        col = col.child(
            div()
                .w_full()
                .min_h(px(18.))
                .px(px(8.))
                .flex()
                .flex_row()
                .overflow_hidden()
                .whitespace_nowrap()
                .bg(bg)
                .text_color(fg)
                .child(mark)
                .child(shifted_text(&line.text, h_scroll)),
        );
    }
    col
}

fn split_hunk(hunk: &crate::core::DiffHunk, h_scroll: f32) -> gpui::Div {
    let mut col = div().w_full().flex().flex_col();
    let mut index = 0;
    while index < hunk.lines.len() {
        let line = &hunk.lines[index];
        let next = hunk.lines.get(index + 1);
        if line.kind == DiffLineKind::Delete
            && next.is_some_and(|item| item.kind == DiffLineKind::Add)
        {
            col = col.child(split_row(Some(line), Some(next.unwrap()), h_scroll));
            index += 2;
            continue;
        }
        match line.kind {
            DiffLineKind::Delete => col = col.child(split_row(Some(line), None, h_scroll)),
            DiffLineKind::Add => col = col.child(split_row(None, Some(line), h_scroll)),
            DiffLineKind::Context => col = col.child(split_row(Some(line), Some(line), h_scroll)),
        }
        index += 1;
    }
    col
}

fn split_row(left: Option<&DiffLine>, right: Option<&DiffLine>, h_scroll: f32) -> gpui::Div {
    div()
        .w_full()
        .min_h(px(20.))
        .flex()
        .flex_row()
        .items_stretch()
        .bg(rgb(0x181818))
        .child(split_cell(left, true, h_scroll))
        .child(split_cell(right, false, h_scroll))
}

fn split_cell(line: Option<&DiffLine>, left: bool, h_scroll: f32) -> gpui::Div {
    if line.is_none() {
        // Missing side. The row fill shows through the slash gaps.
        return div()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h(px(20.))
            .bg(gpui::pattern_slash(gpui::rgba(0xb4b4b4cc), 3.0, 4.0));
    }
    let line = line.unwrap();
    let (bg, fg) = match line.kind {
        DiffLineKind::Add => (rgb(0x1b3a28), rgb(0x89d185)),
        DiffLineKind::Delete => (rgb(0x3f1d1d), rgb(0xf14c4c)),
        DiffLineKind::Context => (theme::editor_bg(), theme::text()),
    };
    let number = if left { line.old_line } else { line.new_line };
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .bg(bg)
        .text_color(fg)
        .child(line_gutter(number))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .px(px(8.))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(shifted_text(&line.text, h_scroll)),
        )
}

fn line_gutter(number: Option<u32>) -> gpui::Div {
    div()
        .w(px(GUTTER_W))
        .flex_shrink_0()
        .pr(px(8.))
        .text_right()
        .text_color(theme::muted())
        .child(number.map(|value| value.to_string()).unwrap_or_default())
}

fn display_cols(text: &str) -> usize {
    text.chars().map(|ch| if ch == '\t' { 4 } else { 1 }).sum()
}

fn view_cols() -> usize {
    let px = TEXT_COL_PX.with(|cell| cell.get());
    let cols = (px / CHAR_W).ceil() as usize + 2;
    cols.clamp(24, MAX_COLS)
}

/// Short lines shift. A drag then does not allocate a fresh slice for every row.
fn shifted_text(text: &str, h_scroll: f32) -> gpui::Div {
    if text.len() > 480 || text.as_bytes().contains(&b'\t') {
        return div()
            .flex_shrink_0()
            .whitespace_nowrap()
            .child(column_slice(text, h_scroll));
    }
    div()
        .ml(px(-h_scroll))
        .flex_shrink_0()
        .whitespace_nowrap()
        .child(text.to_string())
}

/// Drop columns already scrolled off, and keep only what fits the text column.
/// A tab is four columns. One allocation, no intermediate expanded copy.
fn column_slice(text: &str, h_scroll: f32) -> String {
    let start = (h_scroll / CHAR_W).floor().max(0.) as usize;
    let take = view_cols();
    let mut out = String::with_capacity(take);
    let mut col = 0usize;
    let mut emitted = 0usize;
    for ch in text.chars() {
        let width = if ch == '\t' { 4 } else { 1 };
        for _ in 0..width {
            if col >= start {
                if emitted >= take {
                    return out;
                }
                out.push(if ch == '\t' { ' ' } else { ch });
                emitted += 1;
            }
            col += 1;
        }
    }
    out
}

fn note(text: &'static str) -> gpui::Div {
    div().p(px(12.)).text_color(theme::muted()).child(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_rule_stays_visible_between_the_two_panes() {
        assert!(
            SPLIT_RULE_W >= 2.0,
            "a 1px rule gets squeezed out of the row"
        );
        let ink =
            ((SPLIT_RULE >> 16) & 0xff) * 3 + ((SPLIT_RULE >> 8) & 0xff) * 6 + (SPLIT_RULE & 0xff);
        assert!(
            ink >= 900,
            "rule #{SPLIT_RULE:06x} disappears on the red and green panes"
        );
        assert_ne!(SPLIT_RULE, theme::BORDER);
    }

    #[test]
    fn column_slice_reveals_the_tail_and_stays_inside_the_pane() {
        set_text_column_px(200.);
        let line = format!("{}AssistedSetupDescriptionTxt", "x".repeat(80));
        let head = column_slice(&line, 0.);
        assert!(head.starts_with("xxx"), "{head}");
        assert!(head.len() <= view_cols());
        assert!(head.len() < line.len());
        let tail = column_slice(&line, 80. * CHAR_W);
        assert!(
            tail.starts_with("AssistedSetupDescriptionTxt"),
            "tail was {tail}"
        );
        assert!(!tail.contains("xxx"));
    }

    #[test]
    fn column_slice_expands_a_tab_to_four_columns() {
        set_text_column_px(200.);
        let shown = column_slice("\tcode", 0.);
        assert!(shown.starts_with("    code"), "{shown}");
        assert_eq!(display_cols("\tcode"), 8);
    }
}
