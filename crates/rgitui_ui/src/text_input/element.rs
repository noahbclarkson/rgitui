//! The element that lays out, paints and hit-tests a [`TextInput`]'s text.
//!
//! It shapes the text with the window's text system, so every position comes
//! from the real glyph advances of the font in use (a proportional UI font,
//! CJK, emoji) rather than from character counts. The geometry of the last
//! paint is handed back to the input as a [`TextLayout`], which is what turns
//! clicks into offsets, moves the caret between wrapped rows and tells the
//! platform where the IME candidate window belongs.
//!
//! Offsets here are into the *display* text, which differs from the edited
//! text only in a masked field. The input converts at its boundary.

use std::ops::Range;

use gpui::{
    fill, point, px, relative, size, App, Bounds, ContentMask, DispatchPhase, Element, ElementId,
    ElementInputHandler, Entity, GlobalElementId, Hsla, InspectorElementId, LayoutId, MouseButton,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, SharedString, Style, TextAlign,
    TextRun, UnderlineStyle, Window, WrappedLine,
};

use super::{editing, TextInput};

/// Width of the caret. Two pixels reads as a caret at every scale factor; one
/// and a half blurred into an anti-aliased smear at 125%.
pub(super) const CARET_WIDTH: Pixels = px(2.);

/// Room kept at the right of a multi-line field for its scrollbar, always, so
/// text does not reflow when the content starts to overflow.
const SCROLLBAR_GUTTER: Pixels = px(8.);
const SCROLLBAR_WIDTH: Pixels = px(4.);
const SCROLLBAR_MIN_THUMB: Pixels = px(16.);

/// One visual row: a whole logical line, or the part of one between soft
/// wraps.
#[derive(Debug, Clone)]
pub(super) struct Row {
    /// Index into [`TextLayout::lines`].
    line: usize,
    /// Display offsets of the row's first and one-past-last byte.
    start: usize,
    end: usize,
    /// X of the row's first glyph within its unwrapped line.
    start_x: Pixels,
}

/// A logical line as shaped, and where it starts in the display text.
pub(super) struct Line {
    start: usize,
    shaped: WrappedLine,
}

/// The geometry of the last paint.
pub(super) struct TextLayout {
    /// The text area, in window coordinates.
    pub bounds: Bounds<Pixels>,
    pub line_height: Pixels,
    /// How far the content is scrolled within `bounds`.
    pub scroll: Point<Pixels>,
    lines: Vec<Line>,
    rows: Vec<Row>,
}

impl TextLayout {
    /// The number of visual rows.
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Rows that fit in the visible area, at least one.
    pub fn visible_rows(&self) -> usize {
        ((self.bounds.size.height / self.line_height).floor() as usize).max(1)
    }

    /// The row holding `offset`. At a soft wrap the offset is both the end of
    /// one row and the start of the next; `upstream` picks the former.
    pub fn row_for(&self, offset: usize, upstream: bool) -> usize {
        let mut found = 0;
        for (index, row) in self.rows.iter().enumerate() {
            if offset < row.start {
                break;
            }
            found = index;
            if offset < row.end || (offset == row.end && upstream) {
                break;
            }
        }
        found
    }

    /// Where the caret for `offset` stands, relative to the content's top-left.
    pub fn position_for(&self, offset: usize, upstream: bool) -> Point<Pixels> {
        let row_index = self.row_for(offset, upstream);
        let Some(row) = self.rows.get(row_index) else {
            return Point::default();
        };
        let line = &self.lines[row.line];
        let x = line
            .shaped
            .unwrapped_layout
            .x_for_index(offset.saturating_sub(line.start))
            - row.start_x;
        point(x, self.line_height * row_index as f32)
    }

    /// The display range of a row.
    pub fn row_range(&self, row: usize) -> Range<usize> {
        self.rows.get(row).map_or(0..0, |row| row.start..row.end)
    }

    /// Whether `row` ends at a soft wrap rather than at a line break or the
    /// end of the text.
    pub fn row_wraps(&self, row: usize) -> bool {
        match (self.rows.get(row), self.rows.get(row + 1)) {
            (Some(row), Some(next)) => row.line == next.line,
            _ => false,
        }
    }

    /// The offset nearest to `x` in `row`, and whether it sits at the row's
    /// wrapped end (so the caret belongs on this row, not the next).
    pub fn offset_in_row(&self, row: usize, x: Pixels) -> (usize, bool) {
        let Some(info) = self.rows.get(row) else {
            return (0, false);
        };
        let line = &self.lines[info.line];
        let layout = &line.shaped.unwrapped_layout;
        let text = line.shaped.text.as_ref();
        let target = x + info.start_x;
        let (row_start, row_end) = (info.start - line.start, info.end - line.start);
        // gpui's own lookup answers the line end for any x past the left edge
        // of the last glyph, and can land inside a grapheme; take the nearest
        // grapheme boundary by its actual x instead.
        let guess = editing::floor_grapheme(text, layout.closest_index_for_x(target))
            .clamp(row_start, row_end);
        let candidates = [
            editing::prev_grapheme(text, guess).max(row_start),
            guess,
            editing::next_grapheme(text, guess).min(row_end),
        ];
        let local = candidates
            .into_iter()
            .min_by(|a, b| {
                let da = (layout.x_for_index(*a) - target).abs();
                let db = (layout.x_for_index(*b) - target).abs();
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(guess);
        let offset = line.start + local;
        let upstream = offset == info.end && self.row_wraps(row);
        (offset, upstream)
    }

    /// The offset nearest to a point in window coordinates.
    pub fn offset_for_point(&self, position: Point<Pixels>) -> (usize, bool) {
        if self.rows.is_empty() {
            return (0, false);
        }
        let local = position - self.bounds.origin + self.scroll;
        let row = if local.y < px(0.) {
            0
        } else {
            ((local.y / self.line_height).floor() as usize).min(self.rows.len() - 1)
        };
        self.offset_in_row(row, local.x)
    }

    /// Rectangles covering `range`, one per row, relative to the content.
    /// A selection that runs on past the end of a line also covers a sliver
    /// after it, so a selected line break is visible.
    pub fn range_rects(&self, range: &Range<usize>, newline_width: Pixels) -> Vec<Bounds<Pixels>> {
        let mut rects = Vec::new();
        if range.is_empty() {
            return rects;
        }
        for (index, row) in self.rows.iter().enumerate() {
            if row.end < range.start || row.start > range.end {
                continue;
            }
            let start = range.start.max(row.start);
            let end = range.end.min(row.end);
            let line = &self.lines[row.line];
            let layout = &line.shaped.unwrapped_layout;
            let x0 = layout.x_for_index(start - line.start) - row.start_x;
            let mut x1 = layout.x_for_index(end - line.start) - row.start_x;
            let line_end = line.start + line.shaped.len();
            if range.end > row.end && row.end == line_end {
                x1 += newline_width;
            }
            if x1 > x0 {
                let y = self.line_height * index as f32;
                rects.push(Bounds::from_corners(
                    point(x0, y),
                    point(x1, y + self.line_height),
                ));
            }
        }
        rects
    }

    /// Height of all rows.
    pub fn content_height(&self) -> Pixels {
        self.line_height * self.rows.len() as f32
    }

    /// Width of the widest row.
    pub fn content_width(&self) -> Pixels {
        self.rows
            .iter()
            .map(|row| {
                let line = &self.lines[row.line];
                let layout = &line.shaped.unwrapped_layout;
                layout.x_for_index(row.end - line.start) - row.start_x
            })
            .fold(px(0.), Pixels::max)
    }
}

/// Splits shaped logical lines into visual rows at their wrap boundaries.
fn rows_for(lines: &[Line]) -> Vec<Row> {
    let mut rows = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let layout = &line.shaped.unwrapped_layout;
        let mut start = line.start;
        let mut start_x = px(0.);
        for boundary in line.shaped.wrap_boundaries() {
            let glyph = &layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix];
            let end = line.start + glyph.index;
            rows.push(Row {
                line: index,
                start,
                end,
                start_x,
            });
            start = end;
            start_x = glyph.position.x;
        }
        rows.push(Row {
            line: index,
            start,
            end: line.start + line.shaped.len(),
            start_x,
        });
    }
    rows
}

/// What the element needs from the input for one frame.
pub(super) struct Snapshot {
    pub display_text: SharedString,
    pub selection: Range<usize>,
    pub caret: usize,
    pub upstream: bool,
    pub marked: Option<Range<usize>>,
    pub focused: bool,
    pub caret_visible: bool,
    pub multiline: bool,
    pub min_lines: usize,
    pub max_lines: usize,
    pub font_size: Pixels,
    pub line_height: Pixels,
    pub text_color: Hsla,
    pub caret_color: Hsla,
    pub selection_color: Hsla,
    pub scrollbar_color: Hsla,
    pub scroll: Point<Pixels>,
    pub autoscroll: bool,
    pub dragging: bool,
}

pub(super) struct TextElement {
    pub input: Entity<TextInput>,
}

pub(super) struct Prepaint {
    layout: TextLayout,
    selection: Vec<PaintQuad>,
    caret: Option<PaintQuad>,
    scrollbar: Option<PaintQuad>,
    snapshot: Snapshot,
}

fn runs_for(snapshot: &Snapshot, window: &Window) -> Vec<TextRun> {
    let run = TextRun {
        len: snapshot.display_text.len(),
        font: window.text_style().font(),
        color: snapshot.text_color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let Some(marked) = snapshot.marked.clone() else {
        return vec![run];
    };
    // The composing text is underlined in the text colour, as every platform
    // draws IME marked text.
    let len = snapshot.display_text.len();
    let marked = marked.start.min(len)..marked.end.min(len);
    [
        TextRun {
            len: marked.start,
            ..run.clone()
        },
        TextRun {
            len: marked.end - marked.start,
            underline: Some(UnderlineStyle {
                color: Some(run.color),
                thickness: px(1.),
                wavy: false,
            }),
            ..run.clone()
        },
        TextRun {
            len: len - marked.end,
            ..run
        },
    ]
    .into_iter()
    .filter(|run| run.len > 0)
    .collect()
}

fn shape(snapshot: &Snapshot, wrap_width: Option<Pixels>, window: &mut Window) -> Vec<Line> {
    let runs = runs_for(snapshot, window);
    let shaped = window
        .text_system()
        .shape_text(
            snapshot.display_text.clone(),
            snapshot.font_size,
            &runs,
            wrap_width,
            None,
        )
        .map(|lines| lines.into_vec())
        .unwrap_or_default();
    let mut start = 0;
    shaped
        .into_iter()
        .map(|shaped| {
            let line = Line { start, shaped };
            start += line.shaped.len() + 1;
            line
        })
        .collect()
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let snapshot = self
            .input
            .update(cx, |input, cx| input.snapshot(window, cx));
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        if !snapshot.multiline {
            style.size.height = snapshot.line_height.into();
            return (window.request_layout(style, [], cx), ());
        }

        // A multi-line field is as tall as its wrapped text, between its
        // minimum and maximum number of rows; past the maximum it scrolls.
        let layout_id =
            window.request_measured_layout(style, move |known, available, window, _| {
                let width = known.width.or(match available.width {
                    gpui::AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let wrap = width.map(|width| (width - SCROLLBAR_GUTTER).max(px(1.)));
                let lines = shape(&snapshot, wrap, window);
                let rows = rows_for(&lines)
                    .len()
                    .clamp(snapshot.min_lines.max(1), snapshot.max_lines.max(1));
                size(
                    width.unwrap_or_default(),
                    snapshot.line_height * rows as f32,
                )
            });
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let snapshot = self
            .input
            .update(cx, |input, cx| input.snapshot(window, cx));
        let wrap = snapshot
            .multiline
            .then(|| (bounds.size.width - SCROLLBAR_GUTTER).max(px(1.)));
        let lines = shape(&snapshot, wrap, window);
        let rows = rows_for(&lines);
        let mut layout = TextLayout {
            bounds,
            line_height: snapshot.line_height,
            scroll: snapshot.scroll,
            lines,
            rows,
        };

        let caret = layout.position_for(snapshot.caret, snapshot.upstream);
        layout.scroll = scroll_to_show(&layout, &snapshot, caret);

        let origin = bounds.origin - layout.scroll;
        let selection = if snapshot.focused {
            let newline_width = snapshot.font_size * 0.4;
            layout
                .range_rects(&snapshot.selection, newline_width)
                .into_iter()
                .map(|rect| fill(rect + origin, snapshot.selection_color))
                .collect()
        } else {
            Vec::new()
        };
        let caret = (snapshot.focused && snapshot.caret_visible).then(|| {
            fill(
                Bounds::new(
                    point(origin.x + caret.x, origin.y + caret.y),
                    size(CARET_WIDTH, snapshot.line_height),
                ),
                snapshot.caret_color,
            )
        });
        let scrollbar = scrollbar_thumb(&layout, &snapshot);

        Prepaint {
            layout,
            selection,
            caret,
            scrollbar,
            snapshot,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        let layout = &prepaint.layout;
        let line_height = layout.line_height;
        let origin = bounds.origin - layout.scroll;
        // Rows outside the field are not painted; a pasted log thousands of
        // lines long costs only what is on screen.
        let first_visible = (layout.scroll.y / line_height).floor().max(0.) as usize;
        let last_visible = first_visible + layout.visible_rows() + 1;

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for quad in prepaint.selection.drain(..) {
                window.paint_quad(quad);
            }
            let mut row_index = 0;
            for line in &layout.lines {
                let rows = 1 + line.shaped.wrap_boundaries().len();
                let visible = row_index + rows > first_visible && row_index <= last_visible;
                if visible {
                    let line_origin = point(origin.x, origin.y + line_height * row_index as f32);
                    line.shaped
                        .paint(line_origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
                row_index += rows;
            }
            if let Some(caret) = prepaint.caret.take() {
                window.paint_quad(caret);
            }
        });
        if let Some(thumb) = prepaint.scrollbar.take() {
            window.paint_quad(thumb);
        }

        if prepaint.snapshot.dragging {
            let input = self.input.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                input.update(cx, |input, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        input.drag_to(event.position, window, cx);
                    } else {
                        input.end_drag(cx);
                    }
                });
            });
            let input = self.input.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                    input.update(cx, |input, cx| input.end_drag(cx));
                }
            });
        }

        let layout = std::mem::replace(
            &mut prepaint.layout,
            TextLayout {
                bounds,
                line_height,
                scroll: Point::default(),
                lines: Vec::new(),
                rows: Vec::new(),
            },
        );
        self.input.update(cx, |input, _| input.store_layout(layout));
    }
}

/// The scroll offset that keeps the caret in view (when the input asked for
/// it) and never scrolls past the content.
fn scroll_to_show(layout: &TextLayout, snapshot: &Snapshot, caret: Point<Pixels>) -> Point<Pixels> {
    let mut scroll = layout.scroll;
    let size = layout.bounds.size;
    if snapshot.multiline {
        if snapshot.autoscroll {
            if caret.y < scroll.y {
                scroll.y = caret.y;
            } else if caret.y + layout.line_height > scroll.y + size.height {
                scroll.y = caret.y + layout.line_height - size.height;
            }
        }
        let max = (layout.content_height() - size.height).max(px(0.));
        scroll.y = scroll.y.clamp(px(0.), max);
        scroll.x = px(0.);
    } else {
        if snapshot.autoscroll {
            if caret.x < scroll.x {
                scroll.x = caret.x;
            } else if caret.x + CARET_WIDTH > scroll.x + size.width {
                scroll.x = caret.x + CARET_WIDTH - size.width;
            }
        }
        let max = (layout.content_width() + CARET_WIDTH - size.width).max(px(0.));
        scroll.x = scroll.x.clamp(px(0.), max);
        scroll.y = px(0.);
    }
    scroll
}

/// A thin thumb at the right edge of a multi-line field whose text is taller
/// than the field. Drawn only while there is something to scroll to.
fn scrollbar_thumb(layout: &TextLayout, snapshot: &Snapshot) -> Option<PaintQuad> {
    if !snapshot.multiline {
        return None;
    }
    let visible = layout.bounds.size.height;
    let content = layout.content_height();
    if content <= visible + px(0.5) {
        return None;
    }
    let thumb = (visible * (visible / content)).max(SCROLLBAR_MIN_THUMB);
    let travel = visible - thumb;
    let progress = layout.scroll.y / (content - visible);
    let top = layout.bounds.origin.y + travel * progress;
    let left = layout.bounds.right() - SCROLLBAR_WIDTH;
    Some(
        fill(
            Bounds::new(point(left, top), size(SCROLLBAR_WIDTH, thumb)),
            snapshot.scrollbar_color,
        )
        .corner_radii(SCROLLBAR_WIDTH / 2.),
    )
}
