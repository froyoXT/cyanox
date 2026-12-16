//! GitLens-style rails and commit rings. Layout already decided the glyphs.

use gpui::{
    Bounds, LineCap, LineJoin, PathBuilder, PathStyle, Pixels, Point, Rgba, Window, point, px, rgb,
};

use crate::core::GlyphRow;
use crate::ui::theme;

/// Width of the graph column for `lane_count` lanes, including the left gutter
/// and enough right pad that a selected ring is not clipped.
pub fn column_width(lane_count: usize) -> f32 {
    theme::GUTTER + lane_count as f32 * theme::LANE_W + theme::DOT_R + theme::SELECT_RING + 2.0
}

/// Paint one row of rails, elbows, and the commit ring.
///
/// Lane centers sit at `bounds.left + GUTTER + lane * LANE_W + LANE_W / 2`.
/// Straight rails stop `DOT_R` short of a commit so they do not cross the hole.
/// Down elbows leave this lane toward `CurveLink.lane`'s bottom center.
/// Up elbows arrive from the other lane's top into this lane.
pub fn paint_row_rails(
    bounds: Bounds<Pixels>,
    glyphs: &GlyphRow,
    selected: bool,
    commit_lane: usize,
    window: &mut Window,
) {
    let y_top = bounds.top();
    let y_mid = bounds.center().y;
    let y_bot = bounds.bottom();
    let dot = px(theme::DOT_R);
    let hole = px(theme::HOLE_R);
    let ring = px(theme::DOT_R + theme::SELECT_RING);
    let editor = theme::editor_bg();
    let selected_ring = rgb(0xffffff);
    let mut colors = ColorMemo::new();

    for lane in 0..glyphs.len() {
        let glyph = glyphs.glyph(lane);
        let down = glyphs.down_curves(lane);
        let up = glyphs.up_curves(lane);
        if glyph.is_bare() && down.is_empty() && up.is_empty() {
            continue;
        }
        let x = lane_x(bounds, lane);
        let gap = if glyph.is_commit { dot } else { px(0.) };

        if glyph.up_straight || glyph.down_straight {
            let color = colors.get(glyph.color_id);
            if glyph.up_straight && glyph.down_straight && !glyph.is_commit {
                paint_line(window, point(x, y_top), point(x, y_bot), color);
            } else if glyph.up_straight && glyph.down_straight {
                paint_gapped_rail(window, x, y_top, y_mid, y_bot, gap, color);
            } else if glyph.up_straight {
                paint_line(window, point(x, y_top), point(x, y_mid - gap), color);
            } else {
                paint_line(window, point(x, y_mid + gap), point(x, y_bot), color);
            }
        }

        for curve in down {
            let from_y = if glyph.is_commit { y_mid + dot } else { y_mid };
            let from = point(x, from_y);
            let to = point(lane_x(bounds, curve.lane), y_bot);
            paint_elbow(window, from, to, colors.get(curve.color_id));
        }
        for curve in up {
            let to_y = if glyph.is_commit { y_mid - dot } else { y_mid };
            let from = point(lane_x(bounds, curve.lane), y_top);
            let to = point(x, to_y);
            paint_elbow(window, from, to, colors.get(curve.color_id));
        }

        if glyph.is_commit {
            let center = point(x, y_mid);
            if selected && lane == commit_lane {
                paint_disc(window, center, ring, selected_ring);
            }
            paint_disc(window, center, dot, colors.get(glyph.color_id));
            paint_disc(window, center, hole, editor);
        }
    }
}

fn lane_x(bounds: Bounds<Pixels>, lane: usize) -> Pixels {
    bounds.left()
        + px(theme::GUTTER)
        + px(lane as f32 * theme::LANE_W)
        + px(theme::LANE_W * 0.5)
}

/// Last two `color_id`s on this row. A hit does not call `lane_color`.
struct ColorMemo {
    ids: [u32; 2],
    colors: [Rgba; 2],
    len: u8,
}

impl ColorMemo {
    fn new() -> Self {
        Self {
            ids: [0, 0],
            colors: [Rgba::default(), Rgba::default()],
            len: 0,
        }
    }

    fn get(&mut self, id: u32) -> Rgba {
        if self.len > 0 && self.ids[0] == id {
            return self.colors[0];
        }
        if self.len > 1 && self.ids[1] == id {
            return self.colors[1];
        }
        let color = theme::lane_color(id);
        if self.len == 0 {
            self.ids[0] = id;
            self.colors[0] = color;
            self.len = 1;
        } else if self.len == 1 {
            self.ids[1] = id;
            self.colors[1] = color;
            self.len = 2;
        } else {
            self.ids[0] = self.ids[1];
            self.colors[0] = self.colors[1];
            self.ids[1] = id;
            self.colors[1] = color;
        }
        color
    }
}

fn is_degenerate(from: Point<Pixels>, to: Point<Pixels>) -> bool {
    (to.y - from.y).abs() < px(0.4) && (to.x - from.x).abs() < px(0.4)
}

/// Both halves of a commit rail. Two subpaths keep the dot gap and round caps;
/// one stroke replaces the second outline build.
fn paint_gapped_rail(
    window: &mut Window,
    x: Pixels,
    y_top: Pixels,
    y_mid: Pixels,
    y_bot: Pixels,
    gap: Pixels,
    color: impl Into<gpui::Background>,
) {
    let up_from = point(x, y_top);
    let up_to = point(x, y_mid - gap);
    let down_from = point(x, y_mid + gap);
    let down_to = point(x, y_bot);
    let up = !is_degenerate(up_from, up_to);
    let down = !is_degenerate(down_from, down_to);
    if up && down {
        let mut builder = rail();
        builder.move_to(up_from);
        builder.line_to(up_to);
        builder.move_to(down_from);
        builder.line_to(down_to);
        paint_built(window, builder, color);
    } else if up {
        paint_line(window, up_from, up_to, color);
    } else if down {
        paint_line(window, down_from, down_to, color);
    }
}

fn paint_line(
    window: &mut Window,
    from: Point<Pixels>,
    to: Point<Pixels>,
    color: impl Into<gpui::Background>,
) {
    if is_degenerate(from, to) {
        return;
    }
    let mut builder = rail();
    builder.move_to(from);
    builder.line_to(to);
    paint_built(window, builder, color);
}

fn paint_elbow(
    window: &mut Window,
    from: Point<Pixels>,
    to: Point<Pixels>,
    color: impl Into<gpui::Background>,
) {
    if is_degenerate(from, to) {
        return;
    }
    let bend = (to.y - from.y) * 0.55;
    let control_a = point(from.x, from.y + bend);
    let control_b = point(to.x, to.y - bend);
    let mut builder = rail();
    builder.move_to(from);
    builder.cubic_bezier_to(to, control_a, control_b);
    paint_built(window, builder, color);
}

fn paint_disc(
    window: &mut Window,
    center: Point<Pixels>,
    radius: Pixels,
    color: impl Into<gpui::Background>,
) {
    if radius <= px(0.) {
        return;
    }
    let right = point(center.x + radius, center.y);
    let left = point(center.x - radius, center.y);
    let mut builder = PathBuilder::fill();
    builder.move_to(right);
    builder.arc_to(point(radius, radius), px(0.), false, false, left);
    builder.arc_to(point(radius, radius), px(0.), false, false, right);
    builder.close();
    paint_built(window, builder, color);
}

fn rail() -> PathBuilder {
    let mut builder = PathBuilder::stroke(px(theme::RAIL_W));
    if let PathStyle::Stroke(options) = &mut builder.style {
        options.line_cap = LineCap::Round;
        options.line_join = LineJoin::Round;
    }
    builder
}

fn paint_built(
    window: &mut Window,
    builder: PathBuilder,
    color: impl Into<gpui::Background>,
) {
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    #[test]
    fn column_grows_by_lane_pitch() {
        let one = column_width(1);
        let two = column_width(2);
        assert!((two - one - theme::LANE_W).abs() < 0.01);
        assert!(one > theme::GUTTER + theme::LANE_W);
    }

    #[test]
    fn zero_width_bounds_do_not_panic_and_lane_zero_is_left_of_lane_one() {
        let origin = point(px(8.), px(4.));
        let zero = Bounds {
            origin,
            size: size(px(0.), px(24.)),
        };
        let wide = Bounds {
            origin,
            size: size(px(240.), px(24.)),
        };
        let lane0 = lane_x(zero, 0);
        let lane1 = lane_x(zero, 1);
        assert!(lane0.as_f32().is_finite() && lane1.as_f32().is_finite());
        assert!(lane0.as_f32() < lane1.as_f32());
        assert!((lane1.as_f32() - lane0.as_f32() - theme::LANE_W).abs() < 0.01);
        assert_eq!(lane0, lane_x(wide, 0));
        assert_eq!(lane1, lane_x(wide, 1));
    }

    #[test]
    fn color_memo_matches_lane_color() {
        let mut memo = ColorMemo::new();
        assert_eq!(memo.get(0), theme::lane_color(0));
        assert_eq!(memo.get(1), theme::lane_color(1));
        assert_eq!(memo.get(0), theme::lane_color(0));
        assert_eq!(memo.get(10), theme::lane_color(10));
        assert_eq!(memo.get(1), theme::lane_color(1));
    }
}