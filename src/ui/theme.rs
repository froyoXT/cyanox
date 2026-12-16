//! VS Code Dark+ and GitLens graph metrics.
//!
//! Lane colors cycle by `color_id`. Fonts fall back inside GPUI when the
//! named family is not installed.

use gpui::{Rgba, rgb};

/// Editor background, `#1e1e1e`.
pub const EDITOR_BG: u32 = 0x1e1e1e;
/// Sidebar and toolbar background, `#252526`.
pub const SIDEBAR_BG: u32 = 0x252526;
/// Title bar and input fill, `#3c3c3c`.
pub const TITLE_BG: u32 = 0x3c3c3c;
/// Hairline borders, `#3c3c3c`.
pub const BORDER: u32 = 0x3c3c3c;
/// List selection, `#04395e`.
pub const SELECTION: u32 = 0x04395e;
/// List hover, `#2a2d2e`.
pub const HOVER: u32 = 0x2a2d2e;
/// Secondary text, `#9d9d9d`.
pub const MUTED: u32 = 0x9d9d9d;
/// Primary text, `#cccccc`.
pub const TEXT: u32 = 0xcccccc;
/// Status bar blue, `#007acc`.
pub const STATUS: u32 = 0x007acc;
/// Focus ring, `#007fd4`.
pub const FOCUS_BORDER: u32 = 0x007fd4;
/// Input fill, `#3c3c3c`.
pub const INPUT_BG: u32 = 0x3c3c3c;
/// Abbreviated hash, `#858585`.
pub const HASH: u32 = 0x858585;
/// Toolbar label, `#bbbbbb`.
pub const LABEL: u32 = 0xbbbbbb;
/// Selected text on the blue row.
pub const SELECTED_TEXT: u32 = 0xffffff;

/// Commit row height. `uniform_list` measures the first row, so this must stay exact.
pub const ROW_H: f32 = 24.0;
/// Horizontal pitch of one graph lane.
pub const LANE_W: f32 = 12.0;
/// Left inset before the first lane center.
pub const GUTTER: f32 = 12.0;
/// Commit dot radius.
pub const DOT_R: f32 = 3.5;
/// Rail stroke width.
pub const RAIL_W: f32 = 1.6;
/// Inner hole radius so the dot reads as a GitLens ring.
pub const HOLE_R: f32 = 1.4;
/// Extra radius of the selected-commit ring.
pub const SELECT_RING: f32 = 2.0;

/// UI font. GPUI falls back when Segoe UI is missing.
pub const UI_FONT: &str = "Segoe UI";
/// Hash font. GPUI falls back when Cascadia Mono is missing.
pub const MONO_FONT: &str = "Cascadia Mono";

/// Lane palette, cycled by `color_id`.
pub const LANE_PALETTE: [u32; 10] = [
    0x5c9eff, 0xf14c4c, 0x89d185, 0xcca700, 0xb180d7, 0xff8c42, 0x4ec9b0, 0xd670d6, 0x9cdcfe,
    0xce9178,
];

/// Editor background.
pub fn editor_bg() -> Rgba {
    rgb(EDITOR_BG)
}

/// Sidebar / toolbar background.
pub fn sidebar_bg() -> Rgba {
    rgb(SIDEBAR_BG)
}

/// Border and input fill.
pub fn border() -> Rgba {
    rgb(BORDER)
}

/// Selected row fill.
pub fn selection() -> Rgba {
    rgb(SELECTION)
}

/// Hovered row fill.
pub fn hover() -> Rgba {
    rgb(HOVER)
}

/// Muted label color.
pub fn muted() -> Rgba {
    rgb(MUTED)
}

/// Primary text color.
pub fn text() -> Rgba {
    rgb(TEXT)
}

/// Focus border.
pub fn focus_border() -> Rgba {
    rgb(FOCUS_BORDER)
}

/// Input fill.
pub fn input_bg() -> Rgba {
    rgb(INPUT_BG)
}

/// Abbreviated hash color.
pub fn hash() -> Rgba {
    rgb(HASH)
}

/// Toolbar label color.
pub fn label() -> Rgba {
    rgb(LABEL)
}

/// Lane color for a layout `color_id`. The palette repeats.
pub fn lane_color(color_id: u32) -> Rgba {
    rgb(LANE_PALETTE[(color_id as usize) % LANE_PALETTE.len()])
}