use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    canvas, div, point, px, App, Bounds, Context, Hsla, PathBuilder, Pixels, Render, Window,
};
use rgitui_i18n::t;
use rgitui_theme::{ActiveTheme, StyledExt};

// ─── Pre-computed trig ──────────────────────────────────────────────

fn circle_offsets() -> &'static [(f32, f32)] {
    static OFFSETS: OnceLock<Vec<(f32, f32)>> = OnceLock::new();
    OFFSETS.get_or_init(|| {
        (0..36)
            .map(|i| {
                let a = (i as f32) * std::f32::consts::TAU / 36.0;
                (a.cos(), a.sin())
            })
            .collect()
    })
}

fn build_dot(cx_x: Pixels, cy_y: Pixels, radius: f32) -> Option<gpui::Path<Pixels>> {
    let offsets = circle_offsets();
    let mut path = PathBuilder::fill();
    for (i, &(cos, sin)) in offsets.iter().enumerate() {
        let x = cx_x + px(radius * cos);
        let y = cy_y + px(radius * sin);
        if i == 0 {
            path.move_to(point(x, y));
        } else {
            path.line_to(point(x, y));
        }
    }
    path.close();
    path.build().ok()
}

// ─── Graph constants ────────────────────────────────────────────────

const CANVAS_W: f32 = 100.0;
const CANVAS_H: f32 = 220.0;
const LANE_SPACING: f32 = 22.0;
const ROW_HEIGHT: f32 = 28.0;
const DOT_RADIUS: f32 = 3.2;
const STROKE_W: f32 = 1.5;
const GLOW_W: f32 = 6.0;
const GLOW_ALPHA: f32 = 0.15;
const SEGMENTS: usize = 20;

// ─── Bezier helpers ─────────────────────────────────────────────────

fn bezier_pt(x0: f32, y0: f32, x1: f32, y1: f32, t: f32) -> (f32, f32) {
    let mid_y = y0 + (y1 - y0) * 0.5;
    let u = 1.0 - t;
    let bx = u * u * u * x0 + 3.0 * u * u * t * x0 + 3.0 * u * t * t * x1 + t * t * t * x1;
    let by = u * u * u * y0 + 3.0 * u * u * t * mid_y + 3.0 * u * t * t * mid_y + t * t * t * y1;
    (bx, by)
}

/// Draw a path from a set of points with both glow and main stroke.
fn paint_line(window: &mut Window, pts: &[(f32, f32)], color: gpui::Hsla) {
    if pts.len() < 2 {
        return;
    }
    // Glow pass
    let glow_color = gpui::Hsla {
        a: GLOW_ALPHA,
        ..color
    };
    let mut glow = PathBuilder::stroke(px(GLOW_W));
    glow.move_to(point(px(pts[0].0), px(pts[0].1)));
    for &(x, y) in &pts[1..] {
        glow.line_to(point(px(x), px(y)));
    }
    if let Ok(built) = glow.build() {
        window.paint_path(built, glow_color);
    }
    // Main stroke
    let mut path = PathBuilder::stroke(px(STROKE_W));
    path.move_to(point(px(pts[0].0), px(pts[0].1)));
    for &(x, y) in &pts[1..] {
        path.line_to(point(px(x), px(y)));
    }
    if let Ok(built) = path.build() {
        window.paint_path(built, color);
    }
}

/// Draw an edge clipped so only the portion with Y >= min_y is visible.
/// (Bottom-to-top reveal: the reveal line sweeps upward.)
fn draw_edge_clipped(
    window: &mut Window,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    min_y: f32,
    color: gpui::Hsla,
) {
    // Edge goes from (x0,y0) at top to (x1,y1) at bottom.
    // We only draw the portion where y >= min_y.
    if y1 < min_y {
        return; // entirely above reveal line
    }

    let mut pts: Vec<(f32, f32)> = Vec::with_capacity(SEGMENTS + 1);

    if (x0 - x1).abs() < 0.1 {
        // Straight vertical
        let start_y = y0.max(min_y);
        pts.push((x0, start_y));
        pts.push((x1, y1));
    } else {
        // Collect bezier points, clipping to min_y
        let mut all: Vec<(f32, f32)> = Vec::with_capacity(SEGMENTS + 1);
        all.push((x0, y0));
        for i in 1..=SEGMENTS {
            let t = i as f32 / SEGMENTS as f32;
            all.push(bezier_pt(x0, y0, x1, y1, t));
        }

        for i in 0..all.len() {
            let (ax, ay) = all[i];
            if ay >= min_y {
                if pts.is_empty() && i > 0 {
                    // Interpolate entry point from previous segment
                    let (px_val, py) = all[i - 1];
                    if py < min_y {
                        let frac = (min_y - py) / (ay - py);
                        let clip_x = px_val + (ax - px_val) * frac;
                        pts.push((clip_x, min_y));
                    }
                }
                pts.push((ax, ay));
            }
        }
    }

    paint_line(window, &pts, color);
}

// ─── Graph layout ───────────────────────────────────────────────────

struct Row {
    lane: usize,
    color_idx: usize,
}

const ROWS: &[Row] = &[
    Row {
        lane: 0,
        color_idx: 0,
    },
    Row {
        lane: 0,
        color_idx: 0,
    },
    Row {
        lane: 1,
        color_idx: 1,
    },
    Row {
        lane: 0,
        color_idx: 0,
    },
    Row {
        lane: 1,
        color_idx: 1,
    },
    Row {
        lane: 0,
        color_idx: 0,
    },
    Row {
        lane: 2,
        color_idx: 2,
    },
    Row {
        lane: 0,
        color_idx: 0,
    },
];

struct Edge {
    from: usize,
    to: usize,
    color_idx: usize,
}

const EDGES: &[Edge] = &[
    Edge {
        from: 0,
        to: 1,
        color_idx: 0,
    },
    Edge {
        from: 1,
        to: 3,
        color_idx: 0,
    },
    Edge {
        from: 3,
        to: 5,
        color_idx: 0,
    },
    Edge {
        from: 5,
        to: 7,
        color_idx: 0,
    },
    Edge {
        from: 1,
        to: 2,
        color_idx: 1,
    },
    Edge {
        from: 2,
        to: 4,
        color_idx: 1,
    },
    Edge {
        from: 4,
        to: 5,
        color_idx: 1,
    },
    Edge {
        from: 5,
        to: 6,
        color_idx: 2,
    },
    Edge {
        from: 6,
        to: 7,
        color_idx: 2,
    },
];

/// Draws the splash graph revealed up to `progress`, its lanes in the
/// theme's lane colours `lanes`.
fn paint_graph(bounds: &Bounds<Pixels>, window: &mut Window, progress: f32, lanes: &[Hsla]) {
    let lane_color = |index: usize| lanes[index % lanes.len()];
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let center_x = CANVAS_W / 2.0;

    let lane_x = |lane: usize| -> f32 {
        let offset = match lane {
            0 => 0.0,
            1 => LANE_SPACING,
            2 => -LANE_SPACING,
            _ => 0.0,
        };
        ox + center_x + offset
    };
    let row_y = |row: usize| -> f32 { oy + ROW_HEIGHT * (row as f32 + 0.5) };

    // Reveal line sweeps from bottom to top.
    // At progress=0 min_y is at the very bottom (nothing visible).
    // At progress=1 min_y is at the very top (everything visible).
    let min_y = oy + CANVAS_H * (1.0 - progress);

    // Edges
    for edge in EDGES {
        let from = &ROWS[edge.from];
        let to = &ROWS[edge.to];
        draw_edge_clipped(
            window,
            lane_x(from.lane),
            row_y(edge.from),
            lane_x(to.lane),
            row_y(edge.to),
            min_y,
            lane_color(edge.color_idx),
        );
    }

    // Dots — appear with scale-in when the reveal reaches them
    for (i, row) in ROWS.iter().enumerate() {
        let dy = row_y(i);
        if dy < min_y {
            continue;
        }
        let color = lane_color(row.color_idx);
        let dx = lane_x(row.lane);

        let appear_frac = ((dy - min_y) / 14.0).min(1.0);
        let r = DOT_RADIUS * appear_frac;
        if r < 0.3 {
            continue;
        }

        // Glow
        let glow_color = gpui::Hsla {
            a: GLOW_ALPHA * appear_frac,
            ..color
        };
        if let Some(g) = build_dot(px(dx), px(dy), r + 3.0) {
            window.paint_path(g, glow_color);
        }
        // Fill
        if let Some(d) = build_dot(px(dx), px(dy), r) {
            window.paint_path(d, color);
        }
    }
}

// ─── Easing ─────────────────────────────────────────────────────────

fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

// ─── SplashScreen ───────────────────────────────────────────────────

impl SplashScreen {
    /// How long the opening animation runs for.
    ///
    /// Published so that whatever decides when to hand over to the workspace
    /// can wait for the animation the splash actually plays, rather than
    /// carrying its own copy of the number and drifting from it.
    pub const ANIMATION: Duration = ANIM_DURATION;
}

pub struct SplashScreen {
    /// When the splash was first drawn, `None` until then.
    ///
    /// The animation is timed from its first frame rather than from
    /// construction, so whatever runs between the two cannot eat into it.
    first_drawn: Option<Instant>,
}

/// How often the splash asks to be redrawn.
///
/// 60fps. Halving it was measured against the delay between a finished
/// repository snapshot and its arrival on the UI thread and made almost no
/// difference — 528/514/454ms against 534/594ms — so the animation keeps the
/// frame rate it was designed at.
const ANIM_TICK: Duration = Duration::from_millis(16);

const ANIM_DURATION: Duration = Duration::from_millis(1400);
const FADE_DURATION: Duration = Duration::from_millis(1000);

impl SplashScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // With "Reduce motion" on, the splash is drawn once at its final
        // frame and nothing ticks.
        if !cx.reduce_motion() {
            cx.spawn(async move |this, cx: &mut gpui::AsyncApp| loop {
                cx.background_executor().timer(ANIM_TICK).await;
                let done = this
                    .update(cx, |this: &mut SplashScreen, cx| {
                        cx.notify();
                        this.elapsed() >= ANIM_DURATION
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            })
            .detach();
        }

        Self { first_drawn: None }
    }

    /// How long the splash has been on screen; zero until its first frame.
    pub fn elapsed(&self) -> Duration {
        self.first_drawn
            .map_or(Duration::ZERO, |first_drawn| first_drawn.elapsed())
    }
}

/// Where each part of the opening animation is at a point in it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct AnimationFrame {
    /// How much of the graph is revealed, eased.
    graph: f32,
    /// Opacity of the splash's contents, eased. The background behind them is
    /// always opaque.
    contents_opacity: f32,
    title: f32,
    subtitle: f32,
    loading: f32,
}

impl AnimationFrame {
    fn at(elapsed: Duration) -> Self {
        let secs = elapsed.as_secs_f32();
        // A typewriter that starts `delay` seconds in and types for `length`.
        let typed = |delay: f32, length: f32| ((secs - delay).max(0.0) / length).min(1.0);
        Self {
            graph: ease_out_cubic((secs / ANIM_DURATION.as_secs_f32()).min(1.0)),
            contents_opacity: ease_out_cubic((secs / FADE_DURATION.as_secs_f32()).min(1.0)),
            title: typed(0.0, 0.6),
            subtitle: typed(0.3, 0.5),
            loading: typed(0.5, 0.4),
        }
    }
}

/// Build the typewriter text: returns `visible` characters in accent color
/// followed by the remaining characters in a dim muted color.
fn typewriter_text(
    full: &str,
    progress: f32,
    visible_color: gpui::Hsla,
    hidden_color: gpui::Hsla,
) -> gpui::AnyElement {
    let total = full.chars().count();
    let visible = ((total as f32) * progress).ceil() as usize;
    let shown: String = full.chars().take(visible).collect();
    let rest: String = full.chars().skip(visible).collect();

    div()
        .h_flex()
        .child(div().text_color(visible_color).child(shown))
        .child(div().text_color(hidden_color).child(rest))
        .into_any_element()
}

impl Render for SplashScreen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.first_drawn.get_or_insert_with(Instant::now);
        let frame = AnimationFrame::at(if cx.reduce_motion() {
            ANIM_DURATION
        } else {
            self.elapsed()
        });
        let graph_progress = frame.graph;

        let colors = cx.colors();
        let text_color = colors.text;
        let muted = colors.text_muted;
        let accent = colors.text_accent;
        let surface = colors.elevated_surface_background;
        let border = colors.border;
        let lanes = colors.lanes;

        // Very dim version of muted for not-yet-typed characters
        let hidden = gpui::Hsla { a: 0.08, ..muted };

        let title = div()
            .text_size(px(22.))
            .font_weight(gpui::FontWeight::BOLD)
            .child(typewriter_text("rgitui", frame.title, text_color, hidden))
            .into_any_element();

        let subtitle = div()
            .text_size(px(11.))
            .child(typewriter_text(
                &t!("splash.subtitle"),
                frame.subtitle,
                muted,
                hidden,
            ))
            .into_any_element();

        let graph = div()
            .id("splash-graph")
            .w(px(CANVAS_W))
            .h(px(CANVAS_H))
            .mt(px(20.))
            .mb(px(12.))
            .child(canvas(
                |_bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {},
                move |bounds: Bounds<Pixels>, _: (), window: &mut Window, _cx: &mut App| {
                    paint_graph(&bounds, window, graph_progress, &lanes);
                },
            ))
            .into_any_element();

        let loading = div()
            .text_size(px(10.))
            .child(typewriter_text(
                &t!("splash.loading"),
                frame.loading,
                accent,
                hidden,
            ))
            .into_any_element();

        // The background is drawn at full opacity from the first frame and
        // only the contents fade in. The renderer clears to white and the
        // window has no pixels of its own before its first present, so a
        // background that faded in would show as a white or see-through flash.
        div()
            .id("splash-screen")
            .size_full()
            .bg(surface)
            .border_1()
            .border_color(border)
            .child(
                div()
                    .size_full()
                    .v_flex()
                    .items_center()
                    .justify_center()
                    .gap(px(4.))
                    .opacity(frame.contents_opacity)
                    .child(title)
                    .child(subtitle)
                    .child(graph)
                    .child(loading),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animation_starts_with_nothing_revealed() {
        let frame = AnimationFrame::at(Duration::ZERO);
        assert_eq!(frame.graph, 0.0);
        assert_eq!(frame.contents_opacity, 0.0);
        assert_eq!(frame.title, 0.0);
        assert_eq!(frame.subtitle, 0.0);
        assert_eq!(frame.loading, 0.0);
    }

    #[test]
    fn animation_is_complete_at_its_duration() {
        let frame = AnimationFrame::at(SplashScreen::ANIMATION);
        assert_eq!(frame.graph, 1.0);
        assert_eq!(frame.contents_opacity, 1.0);
        assert_eq!(frame.title, 1.0);
        assert_eq!(frame.subtitle, 1.0);
        assert_eq!(frame.loading, 1.0);
    }

    #[test]
    fn typewriters_wait_for_their_delay() {
        let frame = AnimationFrame::at(Duration::from_millis(300));
        assert!(frame.title > 0.0);
        assert_eq!(frame.subtitle, 0.0);
        assert_eq!(frame.loading, 0.0);
    }

    #[test]
    fn animation_holds_its_last_frame_after_finishing() {
        assert_eq!(
            AnimationFrame::at(Duration::from_secs(10)),
            AnimationFrame::at(SplashScreen::ANIMATION)
        );
    }
}
