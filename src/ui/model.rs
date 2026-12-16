//! Rows the commit graph paints. The shell fills these from the repo walk.

use crate::core::{GlyphRow, Oid};

/// What a ref decoration means. Colors live in the graph, not here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PillKind {
    /// Current `HEAD`.
    Head,
    /// Local branch.
    Branch,
    /// Remote-tracking branch.
    Remote,
    /// Tag.
    Tag,
    /// Stash entry.
    Stash,
}

/// One ref chip drawn after the commit summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefPill {
    /// Display label, without a `refs/` prefix.
    pub label: String,
    /// Which palette to use.
    pub kind: PillKind,
}

/// One visible commit. Glyphs come from [`crate::core::layout`]; the graph does not re-solve the DAG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayRow {
    /// Full object id.
    pub oid: Oid,
    /// First line of the commit message.
    pub summary: String,
    /// Author name.
    pub author: String,
    /// Short hex, typically 7 characters.
    pub short_hash: String,
    /// Preformatted relative time. See [`crate::ui::format::relative_time`].
    pub relative_time: String,
    /// Lane that owns the commit dot.
    pub lane_index: usize,
    /// Palette index for the commit dot.
    pub color_id: u32,
    /// More than one parent.
    pub is_merge: bool,
    /// Per-lane paint instructions for this row. Index is the lane.
    pub glyphs: GlyphRow,
    /// Refs pointing at this commit, already ordered for display.
    pub pills: Vec<RefPill>,
}