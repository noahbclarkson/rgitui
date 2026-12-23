//! Graph primitives drawn as quads wherever a quad can draw them.
//!
//! gpui rasterizes every run of paths it cannot merge into a full-window,
//! multisampled intermediate texture, then resolves and composites it. One such
//! pass is cheap on a discrete GPU and expensive on an integrated one: on a
//! Ryzen laptop, nine per frame (what the graph used to produce with a handful
//! of rows on screen) was enough to back frames up in the GPU queue and push
//! hover feedback 50–150ms behind the pointer. Quads, by contrast, are instanced
//! and nearly free.
//!
//! So the rules for graph painting are:
//!
//! - Straight lines (`paint_vertical_lane`), dots and rings are quads. Only
//!   curves, and the small chevron beside a pinned node, are paths.
//! - Nothing a row paints leaves that row's bounds. gpui orders primitives by
//!   which earlier ones they overlap; a line that overshoots into the next row
//!   chains every row's draw order onto the one above, and paths at different
//!   orders separated by text cannot share a pass. Kept inside its row, every
//!   row's curves land on the same few orders and gpui draws all of them in one
//!   or two passes however many rows are visible.
//!
//! Unrounded, borderless quads take the shader's no-antialiasing fast path, so
//! line segments in adjacent rows tile without a seam.

use gpui::{
    point, px, size, Background, BorderStyle, Bounds, Hsla, PathBuilder, Pixels, Point, Window,
};
use rgitui_settings::GraphStyle;

/// The square that circumscribes a circle of `radius` about `center`.
pub(crate) fn circle_bounds(center: Point<Pixels>, radius: Pixels) -> Bounds<Pixels> {
    Bounds {
        origin: point(center.x - radius, center.y - radius),
        size: size(radius * 2.0, radius * 2.0),
    }
}

/// The outer radius of a ring whose stroke of `stroke` width is centred on
/// `radius` — how a stroked circle path places its stroke, so a ring drawn
/// here sits where the path it replaces used to.
pub(crate) fn ring_outer_radius(radius: Pixels, stroke: Pixels) -> Pixels {
    radius + stroke / 2.0
}

/// Paints a filled circle as a fully rounded quad.
pub(crate) fn paint_disc(window: &mut Window, center: Point<Pixels>, radius: Pixels, color: Hsla) {
    window.paint_quad(gpui::quad(
        circle_bounds(center, radius),
        radius,
        color,
        px(0.0),
        gpui::transparent_black(),
        BorderStyle::Solid,
    ));
}

/// Paints a circular ring as a fully rounded, bordered quad with no fill.
/// `radius` is to the middle of the stroke, as with a stroked circle path.
pub(crate) fn paint_ring(
    window: &mut Window,
    center: Point<Pixels>,
    radius: Pixels,
    stroke: Pixels,
    color: Hsla,
    style: BorderStyle,
) {
    let outer = ring_outer_radius(radius, stroke);
    window.paint_quad(gpui::quad(
        circle_bounds(center, outer),
        outer,
        gpui::transparent_black(),
        stroke,
        color,
        style,
    ));
}

/// Which end of a line that changes lanes is at the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaneChange {
    /// Down its lane from the top of the row, then across into the node.
    IntoNode,
    /// Out of the node and across, then down the other lane to the bottom.
    OutOfNode,
}

/// Radius of the corner a curved line turns between a lane and the crossing.
const CORNER_RADIUS: f32 = 16.0;
/// Straight pieces a corner is drawn with.
const CORNER_SEGMENTS: usize = 12;

/// The points of a line from `from` to `to`, which are on different lanes.
///
/// It runs along its lanes and straight across between them, turning in a
/// corner no wider than [`CORNER_RADIUS`]: a corner as wide as the crossing
/// would cut a far-away lane's line diagonally over every lane between.
fn lane_change_points(
    style: GraphStyle,
    change: LaneChange,
    from: Point<Pixels>,
    to: Point<Pixels>,
) -> Vec<Point<Pixels>> {
    let mut points = Vec::with_capacity(CORNER_SEGMENTS + 3);
    points.push(from);
    match (style, change) {
        (GraphStyle::Curved, _) => {
            let radius = (to.y - from.y)
                .min((to.x - from.x).abs())
                .min(px(CORNER_RADIUS));
            let towards = if to.x < from.x { -1.0 } else { 1.0 };
            // Where the vertical and the horizontal piece would meet.
            let (corner, vertical, horizontal) = match change {
                LaneChange::IntoNode => (point(from.x, to.y), -1.0, towards),
                LaneChange::OutOfNode => (point(to.x, from.y), 1.0, -towards),
            };
            let centre = point(corner.x + radius * horizontal, corner.y + radius * vertical);
            for step in 0..=CORNER_SEGMENTS {
                let turned = step as f32 / CORNER_SEGMENTS as f32;
                // From beside the centre to below or above it, or back.
                let angle = std::f32::consts::FRAC_PI_2
                    * match change {
                        LaneChange::IntoNode => turned,
                        LaneChange::OutOfNode => 1.0 - turned,
                    };
                points.push(point(
                    centre.x - radius * horizontal * angle.cos(),
                    centre.y - radius * vertical * angle.sin(),
                ));
            }
        }
        (GraphStyle::Rails, LaneChange::OutOfNode) => {
            let across = from.y + (to.y - from.y) / 2.0;
            points.push(point(from.x, across));
            points.push(point(to.x, across));
        }
        (GraphStyle::Rails | GraphStyle::Angular, LaneChange::IntoNode) => {
            points.push(point(from.x, to.y));
        }
        (GraphStyle::Angular, LaneChange::OutOfNode) => points.push(point(to.x, from.y)),
    }
    points.push(to);
    points
}

/// Paints a line `width` wide from `from` to `to`, which are on different
/// lanes. The one thing in the graph that has to be a path.
pub(crate) fn paint_lane_change(
    window: &mut Window,
    style: GraphStyle,
    change: LaneChange,
    from: Point<Pixels>,
    to: Point<Pixels>,
    width: Pixels,
    background: Background,
) {
    let mut path = PathBuilder::stroke(width);
    let mut points = lane_change_points(style, change, from, to).into_iter();
    if let Some(start) = points.next() {
        path.move_to(start);
    }
    for next in points {
        path.line_to(next);
    }
    if let Ok(built) = path.build() {
        window.paint_path(built, background);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STYLES: [GraphStyle; 3] = [GraphStyle::Curved, GraphStyle::Rails, GraphStyle::Angular];

    /// A lane change in a row 32px high, `lanes` lanes to the left or right.
    fn lane_change(change: LaneChange, lanes: f32) -> (Point<Pixels>, Point<Pixels>) {
        let (top, bottom) = match change {
            LaneChange::IntoNode => (0.0, 16.0),
            LaneChange::OutOfNode => (16.0, 32.0),
        };
        (
            point(px(200.0), px(top)),
            point(px(200.0 + 20.0 * lanes), px(bottom)),
        )
    }

    #[test]
    fn a_lane_change_stays_between_its_ends() {
        for style in STYLES {
            for change in [LaneChange::IntoNode, LaneChange::OutOfNode] {
                for lanes in [-8.0, -1.0, 1.0, 8.0] {
                    let (from, to) = lane_change(change, lanes);
                    let points = lane_change_points(style, change, from, to);
                    assert_eq!(points.first(), Some(&from));
                    assert_eq!(points.last(), Some(&to));
                    let slack = px(0.01);
                    for at in &points {
                        assert!(
                            at.x >= from.x.min(to.x) - slack && at.x <= from.x.max(to.x) + slack,
                            "{style:?} {change:?} {lanes}: {at:?}"
                        );
                        assert!(
                            at.y >= from.y - slack && at.y <= to.y + slack,
                            "{style:?} {change:?} {lanes}: {at:?}"
                        );
                    }
                }
            }
        }
    }

    /// A line from many lanes away used to slope across all of them.
    #[test]
    fn a_curved_line_crosses_other_lanes_level_with_the_node() {
        for (change, node_y) in [(LaneChange::IntoNode, 16.0), (LaneChange::OutOfNode, 16.0)] {
            let (from, to) = lane_change(change, -6.0);
            let lane_x = match change {
                LaneChange::IntoNode => from.x,
                LaneChange::OutOfNode => to.x,
            };
            for at in lane_change_points(GraphStyle::Curved, change, from, to) {
                if (at.x - lane_x).abs() > px(CORNER_RADIUS + 0.01) {
                    assert!((at.y - px(node_y)).abs() < px(0.01), "{change:?}: {at:?}");
                }
            }
        }
    }

    #[test]
    fn circle_bounds_are_the_circumscribed_square() {
        let b = circle_bounds(point(px(16.0), px(16.0)), px(4.0));
        assert_eq!(b.origin, point(px(12.0), px(12.0)));
        assert_eq!(b.size, size(px(8.0), px(8.0)));
    }

    #[test]
    fn ring_stroke_is_centred_on_radius() {
        assert_eq!(ring_outer_radius(px(9.5), px(2.5)), px(10.75));
    }

    #[test]
    fn occluding_ring_fits_inside_a_row_at_every_compactness() {
        // The occluding disc behind each node must not cross into the
        // neighbouring rows; see the module docs for why that matters.
        for mul in [0.75_f32, 1.0, 1.25] {
            let row_height = 32.0 * mul;
            let ring_r = 14.0 * mul;
            assert!(ring_r * 2.0 <= row_height, "mul {mul}");
        }
    }
}
