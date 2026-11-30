//! Selecting and copying rendered, read-only text.
//!
//! gpui at the pinned rev has no selectable-text element, so this is a small
//! one. Every run of rendered text (a paragraph, a heading, a table cell, a
//! code block) is wrapped in a [`SelectableText`] element. During prepaint each
//! one records where it was laid out in a registry shared through a
//! [`MarkdownSelection`] handle; a selection is a pair of positions — which run,
//! which byte — so it spans runs, blocks, and separate Markdown bodies rendered
//! under the same handle (a PR description and its comments).
//!
//! Painting the highlight happens in the text element's own paint, under the
//! glyphs, from the laid-out line positions. Changing the selection therefore
//! repaints without reshaping any text.
//!
//! The handle's [`MarkdownSelection::container`] is the element that owns
//! keyboard focus (copy, select all, Escape) and the drag that continues
//! outside any one run of text.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    canvas, div, fill, point, px, size, AnyElement, App, Bounds, ClipboardItem, CursorStyle, Div,
    Element, ElementId, EntityId, FocusHandle, GlobalElementId, Hitbox, HitboxBehavior, Hsla,
    InspectorElementId, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, SharedString, Stateful, TextLayout, Window,
};

use crate::keymap::actions;

/// Where a run of text sits in reading order: the body it belongs to (`scope`,
/// chosen by the caller — 0 for a PR description, 1.. for its comments) and
/// its index within that body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TextKey {
    pub scope: u64,
    pub index: u32,
}

/// A position in rendered text: a run and a byte offset into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct TextPoint {
    pub key: TextKey,
    pub offset: usize,
}

impl TextPoint {
    /// Before any text there could be.
    const START: Self = Self {
        key: TextKey { scope: 0, index: 0 },
        offset: 0,
    };
    /// After any text there could be.
    const END: Self = Self {
        key: TextKey {
            scope: u64::MAX,
            index: u32::MAX,
        },
        offset: usize::MAX,
    };
}

/// Gives the whole text of a document only part of which is drawn.
pub type DocumentText = Rc<dyn Fn() -> String>;

/// What separates a run from the one before it when a selection spanning both
/// is copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Separator {
    /// A new paragraph, heading or code block.
    Block,
    /// A new list item or table row.
    Line,
    /// The next cell of a table row.
    Cell,
}

impl Separator {
    fn as_str(self) -> &'static str {
        match self {
            Separator::Block => "\n\n",
            Separator::Line => "\n",
            Separator::Cell => "\t",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Granularity {
    Character,
    Word,
    Block,
}

struct Registered {
    key: TextKey,
    layout: TextLayout,
    bounds: Bounds<Pixels>,
    text: SharedString,
    separator: Separator,
}

#[derive(Default)]
struct SelectionState {
    anchor: Option<TextPoint>,
    head: Option<TextPoint>,
    /// The unit the selection grows in while dragging, and the range the
    /// double or triple click started from.
    granularity: Option<(Granularity, TextPoint, TextPoint)>,
    dragging: bool,
    /// Set when a press landed on text, so the container's own handler, which
    /// runs after it, knows not to clear the selection.
    press_on_text: bool,
    /// Runs laid out in the last frame, in paint order.
    frame: Vec<Registered>,
    /// The view to repaint when the selection changes.
    view: Option<EntityId>,
    /// The text to copy when everything is selected, for a host that draws
    /// only the part of its document on screen.
    document_text: Option<DocumentText>,
}

impl SelectionState {
    fn ordered(&self) -> Option<(TextPoint, TextPoint)> {
        let (anchor, head) = (self.anchor?, self.head?);
        Some(if anchor <= head {
            (anchor, head)
        } else {
            (head, anchor)
        })
    }

    /// Whether the selection is the one Select All makes, which runs past
    /// both ends of whatever is drawn.
    fn covers_everything(&self) -> bool {
        self.ordered() == Some((TextPoint::START, TextPoint::END))
    }

    fn range_for(&self, key: TextKey, len: usize) -> Option<Range<usize>> {
        let (start, end) = self.ordered()?;
        selected_range(start, end, key, len)
    }

    fn sorted_frame(&self) -> Vec<&Registered> {
        let mut entries: Vec<&Registered> = self.frame.iter().collect();
        entries.sort_by_key(|entry| entry.key);
        entries.dedup_by_key(|entry| entry.key);
        entries
    }

    fn selected_text(&self) -> Option<String> {
        let (start, end) = self.ordered()?;
        if start == end {
            return None;
        }
        let mut out = String::new();
        let mut first = true;
        for entry in self.sorted_frame() {
            let Some(range) = selected_range(start, end, entry.key, entry.text.len()) else {
                continue;
            };
            if !first {
                out.push_str(entry.separator.as_str());
            }
            first = false;
            out.push_str(entry.text.get(range).unwrap_or_default());
        }
        (!out.is_empty()).then_some(out)
    }

    fn entry_text(&self, key: TextKey) -> Option<&str> {
        self.frame
            .iter()
            .find(|entry| entry.key == key)
            .map(|entry| entry.text.as_ref())
    }

    /// The text position under `position`, or the nearest one: the end of the
    /// run above when the pointer is between runs, the start of the first run
    /// when it is above everything.
    fn point_at(&self, position: Point<Pixels>) -> Option<TextPoint> {
        let entries = self.sorted_frame();
        let boxes: Vec<Bounds<Pixels>> = entries.iter().map(|entry| entry.bounds).collect();
        let (index, side) = pick_box(&boxes, position)?;
        let entry = entries[index];
        let offset = match side {
            BoxSide::Before => 0,
            BoxSide::After => entry.text.len(),
            BoxSide::Inside => match entry.layout.index_for_position(position) {
                Ok(offset) | Err(offset) => offset.min(entry.text.len()),
            },
        };
        Some(TextPoint {
            key: entry.key,
            offset,
        })
    }

    fn extend_to(&mut self, point: TextPoint) {
        match self.granularity {
            Some((granularity, origin_start, origin_end))
                if granularity != Granularity::Character =>
            {
                let text = self.entry_text(point.key).unwrap_or_default();
                let (unit_start, unit_end) = unit_around(text, point.offset, granularity);
                if point < origin_start {
                    self.anchor = Some(origin_end);
                    self.head = Some(TextPoint {
                        key: point.key,
                        offset: unit_start,
                    });
                } else {
                    self.anchor = Some(origin_start);
                    self.head = Some(TextPoint {
                        key: point.key,
                        offset: unit_end.max(point.offset),
                    });
                }
            }
            _ => self.head = Some(point),
        }
    }
}

/// The part of the run `key` (of length `len`) between `start` and `end`.
fn selected_range(
    start: TextPoint,
    end: TextPoint,
    key: TextKey,
    len: usize,
) -> Option<Range<usize>> {
    if key < start.key || key > end.key {
        return None;
    }
    let from = if key == start.key { start.offset } else { 0 };
    let to = if key == end.key { end.offset } else { len };
    let (from, to) = (from.min(len), to.min(len));
    (from < to).then_some(from..to)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoxSide {
    Before,
    Inside,
    After,
}

/// Which of `boxes` (in reading order) a pointer at `position` belongs to.
///
/// A box whose rows the pointer is level with wins, the nearest horizontally
/// when several share the row (table cells); otherwise the last box above the
/// pointer, at its end, or the first box, at its start.
fn pick_box(boxes: &[Bounds<Pixels>], position: Point<Pixels>) -> Option<(usize, BoxSide)> {
    if boxes.is_empty() {
        return None;
    }
    let level: Vec<usize> = (0..boxes.len())
        .filter(|&ix| position.y >= boxes[ix].top() && position.y <= boxes[ix].bottom())
        .collect();
    if !level.is_empty() {
        let distance = |ix: usize| {
            let b = boxes[ix];
            if position.x < b.left() {
                b.left() - position.x
            } else if position.x > b.right() {
                position.x - b.right()
            } else {
                px(0.)
            }
        };
        let best = level
            .iter()
            .copied()
            .min_by(|a, b| cmp_px(distance(*a), distance(*b)))
            .unwrap_or(level[0]);
        let b = boxes[best];
        let side = if position.x < b.left() && level.len() > 1 {
            BoxSide::Before
        } else if position.x > b.right() && level.len() > 1 {
            BoxSide::After
        } else {
            BoxSide::Inside
        };
        return Some((best, side));
    }
    match (0..boxes.len())
        .filter(|&ix| boxes[ix].bottom() < position.y)
        .max_by(|a, b| cmp_px(boxes[*a].bottom(), boxes[*b].bottom()).then(a.cmp(b)))
    {
        Some(above) => Some((above, BoxSide::After)),
        None => Some((0, BoxSide::Before)),
    }
}

fn cmp_px(a: Pixels, b: Pixels) -> std::cmp::Ordering {
    a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The word (or whole run, for [`Granularity::Block`]) around byte `offset`.
fn unit_around(text: &str, offset: usize, granularity: Granularity) -> (usize, usize) {
    let offset = floor_char_boundary(text, offset.min(text.len()));
    match granularity {
        Granularity::Block => (0, text.len()),
        Granularity::Character => (offset, offset),
        Granularity::Word => word_around(text, offset),
    }
}

fn floor_char_boundary(text: &str, mut offset: usize) -> usize {
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// The word containing or touching byte `offset`; a run of punctuation or
/// whitespace counts as one unit, as in most editors.
fn word_around(text: &str, offset: usize) -> (usize, usize) {
    let class = |c: char| {
        if is_word_char(c) {
            0
        } else if c.is_whitespace() {
            1
        } else {
            2
        }
    };
    let target = text[offset..]
        .chars()
        .next()
        .or_else(|| text[..offset].chars().next_back());
    let Some(target) = target else {
        return (offset, offset);
    };
    let target_class = class(target);
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|(_, c)| class(*c) == target_class)
        .last()
        .map_or(offset, |(ix, _)| ix);
    let end = text[offset..]
        .char_indices()
        .take_while(|(_, c)| class(*c) == target_class)
        .last()
        .map_or(offset, |(ix, c)| offset + ix + c.len_utf8());
    (start, end)
}

/// A selection shared by every Markdown body rendered with it, plus the focus
/// handle that receives copy and select-all while one of them was clicked last.
#[derive(Clone)]
pub struct MarkdownSelection {
    state: Rc<RefCell<SelectionState>>,
    focus_handle: FocusHandle,
}

impl MarkdownSelection {
    pub fn new(cx: &mut App) -> Self {
        Self {
            state: Rc::new(RefCell::new(SelectionState::default())),
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Whether any text is selected.
    pub fn has_selection(&self) -> bool {
        self.state
            .borrow()
            .ordered()
            .is_some_and(|(start, end)| start != end)
    }

    /// The selected text as it reads, with paragraphs separated by a blank
    /// line, list items and table rows by a new line and cells by a tab.
    ///
    /// With everything selected in a document that is only partly drawn, this
    /// is the document's own text instead: the runs that were never laid out
    /// have no rendered text to give.
    pub fn selected_text(&self) -> Option<String> {
        let document_text = {
            let state = self.state.borrow();
            state
                .covers_everything()
                .then(|| state.document_text.clone())
                .flatten()
        };
        if let Some(text) = document_text.map(|text| text()) {
            if !text.is_empty() {
                return Some(text);
            }
        }
        self.state.borrow().selected_text()
    }

    pub fn clear(&self) {
        let mut state = self.state.borrow_mut();
        state.anchor = None;
        state.head = None;
        state.granularity = None;
        state.dragging = false;
    }

    /// Selects everything under this handle, including text a scrolling host
    /// has not drawn yet: the selection is not tied to the runs in the last
    /// frame, so what scrolls into view is selected too.
    pub fn select_all(&self) {
        let mut state = self.state.borrow_mut();
        if state.frame.is_empty() {
            return;
        }
        state.anchor = Some(TextPoint::START);
        state.head = Some(TextPoint::END);
        state.granularity = None;
    }

    /// Copies the selection; returns whether there was anything to copy.
    pub fn copy(&self, cx: &mut App) -> bool {
        match self.selected_text() {
            Some(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                true
            }
            None => false,
        }
    }

    pub(crate) fn scope(&self, scope: u64) -> SelectionScope {
        SelectionScope {
            selection: self.clone(),
            scope,
        }
    }

    pub(crate) fn notify(&self, cx: &mut App) {
        if let Some(view) = self.state.borrow().view {
            cx.notify(view);
        }
    }

    /// The element every Markdown body using this selection should sit in.
    ///
    /// It takes keyboard focus when text inside it is clicked, so
    /// `secondary-c` copies and `secondary-a` selects all of it, and Escape
    /// clears a selection before it closes anything. It also follows a drag
    /// that leaves the text it started in, and clears the selection when a
    /// press inside it lands on no text.
    pub fn container(&self, id: impl Into<ElementId>) -> Stateful<Div> {
        self.state.borrow_mut().document_text = None;
        self.container_element(id)
    }

    /// [`Self::container`] for a host that draws only the part of its
    /// document on screen. `document_text` is what Select All then copies.
    pub fn container_for_document(
        &self,
        id: impl Into<ElementId>,
        document_text: DocumentText,
    ) -> Stateful<Div> {
        self.state.borrow_mut().document_text = Some(document_text);
        self.container_element(id)
    }

    fn container_element(&self, id: impl Into<ElementId>) -> Stateful<Div> {
        let copy = self.clone();
        let select_all = self.clone();
        let cancel = self.clone();
        let tracker = self.clone();
        div()
            .id(id)
            .key_context("MarkdownText")
            .track_focus(&self.focus_handle)
            .relative()
            .on_action(move |_: &actions::CopyText, _window, cx| {
                if !copy.copy(cx) {
                    cx.propagate();
                }
            })
            .on_action(move |_: &actions::SelectAllText, _window, cx| {
                select_all.select_all();
                select_all.notify(cx);
            })
            .on_action(move |_: &actions::Cancel, _window, cx| {
                if cancel.has_selection() {
                    cancel.clear();
                    cancel.notify(cx);
                } else {
                    cx.propagate();
                }
            })
            .child(
                canvas(
                    {
                        let state = self.state.clone();
                        // Prepaint runs before the text inside the container
                        // prepaints, so the registry is rebuilt every frame.
                        move |bounds, _window, _cx| {
                            state.borrow_mut().frame.clear();
                            bounds
                        }
                    },
                    move |_, bounds, window, _cx| tracker.paint_listeners(bounds, window),
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
    }

    fn paint_listeners(&self, bounds: Bounds<Pixels>, window: &mut Window) {
        self.state.borrow_mut().view = Some(window.current_view());

        let selection = self.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
            if !phase.bubble() || event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            let changed = {
                let mut state = selection.state.borrow_mut();
                if !state.dragging {
                    return;
                }
                let Some(point) = state.point_at(event.position) else {
                    return;
                };
                let before = (state.anchor, state.head);
                state.extend_to(point);
                before != (state.anchor, state.head)
            };
            if changed {
                selection.notify(cx);
            }
        });

        let selection = self.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, _cx| {
            if phase.bubble() && event.button == MouseButton::Left {
                selection.state.borrow_mut().dragging = false;
            }
        });

        // Runs after the text's own press handler (bubble order is the reverse
        // of registration, and this was registered before any text inside).
        let selection = self.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, _window, cx| {
            if !phase.bubble() || event.button != MouseButton::Left {
                return;
            }
            let pressed_text = std::mem::take(&mut selection.state.borrow_mut().press_on_text);
            if !pressed_text && bounds.contains(&event.position) && selection.has_selection() {
                selection.clear();
                selection.notify(cx);
            }
        });
    }
}

/// A selection handle and the body (`scope`) a render call belongs to.
#[derive(Clone)]
pub struct SelectionScope {
    pub(crate) selection: MarkdownSelection,
    pub(crate) scope: u64,
}

/// One run of rendered text that takes part in selection.
pub(crate) struct SelectableText {
    key: TextKey,
    selection: MarkdownSelection,
    text: SharedString,
    separator: Separator,
    layout: TextLayout,
    inner: AnyElement,
    colors: SelectionColors,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SelectionColors {
    pub focused: Hsla,
    pub unfocused: Hsla,
}

impl SelectableText {
    pub(crate) fn new(
        key: TextKey,
        selection: MarkdownSelection,
        text: SharedString,
        separator: Separator,
        layout: TextLayout,
        inner: AnyElement,
        colors: SelectionColors,
    ) -> Self {
        Self {
            key,
            selection,
            text,
            separator,
            layout,
            inner,
            colors,
        }
    }

    fn paint_selection(&self, window: &mut Window, focused: bool) {
        let Some(range) = self
            .selection
            .state
            .borrow()
            .range_for(self.key, self.text.len())
        else {
            return;
        };
        let color = if focused {
            self.colors.focused
        } else {
            self.colors.unfocused
        };
        let bounds = self.layout.bounds();
        let line_height = self.layout.line_height();
        for rect in selection_rects(&self.layout, &self.text, range, bounds, line_height) {
            window.paint_quad(fill(rect, color));
        }
    }
}

/// Rectangles covering `range` of a laid-out run: from the start to the end
/// of its first line, whole lines between, and the start of the last line to
/// the end of the range. A selected line break shows as a short block, so an
/// empty line in a selection is visible.
fn selection_rects(
    layout: &TextLayout,
    text: &str,
    range: Range<usize>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> Vec<Bounds<Pixels>> {
    let (Some(start), Some(end)) = (
        layout.position_for_index(range.start),
        layout.position_for_index(range.end),
    ) else {
        return Vec::new();
    };
    let newline_width = line_height / 3.;
    let ends_line = text[range.clone()].ends_with('\n');
    let mut rects = Vec::new();
    if (start.y - end.y).abs() < px(0.5) {
        let right = if ends_line {
            end.x + newline_width
        } else {
            end.x
        };
        rects.push(Bounds::from_corners(
            start,
            point(right, start.y + line_height),
        ));
        return rects;
    }
    rects.push(Bounds::from_corners(
        start,
        point(
            bounds.right().max(start.x + newline_width),
            start.y + line_height,
        ),
    ));
    let mut y = start.y + line_height;
    while y + px(0.5) < end.y {
        rects.push(Bounds::new(
            point(bounds.left(), y),
            size(bounds.size.width, line_height),
        ));
        y += line_height;
    }
    if end.x > bounds.left() {
        rects.push(Bounds::from_corners(
            point(bounds.left(), end.y),
            point(end.x, end.y + line_height),
        ));
    }
    rects
}

impl Element for SelectableText {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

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
        (self.inner.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        self.inner.prepaint(window, cx);
        self.selection.state.borrow_mut().frame.push(Registered {
            key: self.key,
            layout: self.layout.clone(),
            bounds,
            text: self.text.clone(),
            separator: self.separator,
        });
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focused = self.selection.focus_handle.is_focused(window);
        self.paint_selection(window, focused);
        // Set before the text paints, so a link inside it can claim the
        // pointing hand over its own range.
        window.set_cursor_style(CursorStyle::IBeam, hitbox);

        let selection = self.selection.clone();
        let layout = self.layout.clone();
        let text = self.text.clone();
        let key = self.key;
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if !phase.bubble() || event.button != MouseButton::Left || !hitbox.is_hovered(window) {
                return;
            }
            let offset = match layout.index_for_position(event.position) {
                Ok(offset) | Err(offset) => offset.min(text.len()),
            };
            {
                let mut state = selection.state.borrow_mut();
                let point = TextPoint { key, offset };
                state.press_on_text = true;
                state.dragging = true;
                if event.modifiers.shift && state.anchor.is_some() {
                    // Everything was selected: the selection now ends here,
                    // and starts at the first text there is to copy.
                    if state.covers_everything() {
                        state.anchor = state.sorted_frame().first().map(|first| TextPoint {
                            key: first.key,
                            offset: 0,
                        });
                    }
                    state.granularity = None;
                    state.head = Some(point);
                } else {
                    let granularity = match event.click_count {
                        0 | 1 => Granularity::Character,
                        2 => Granularity::Word,
                        _ => Granularity::Block,
                    };
                    let (start, end) = unit_around(&text, offset, granularity);
                    let start = TextPoint { key, offset: start };
                    let end = TextPoint { key, offset: end };
                    state.anchor = Some(start);
                    state.head = Some(end);
                    state.granularity = Some((granularity, start, end));
                }
            }
            window.focus(&selection.focus_handle, cx);
            selection.notify(cx);
        });

        self.inner.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(scope: u64, index: u32) -> TextKey {
        TextKey { scope, index }
    }

    fn at(scope: u64, index: u32, offset: usize) -> TextPoint {
        TextPoint {
            key: key(scope, index),
            offset,
        }
    }

    #[test]
    fn a_range_covers_the_runs_between_its_ends() {
        let (start, end) = (at(0, 1, 3), at(0, 3, 2));
        assert_eq!(selected_range(start, end, key(0, 0), 10), None);
        assert_eq!(selected_range(start, end, key(0, 1), 10), Some(3..10));
        assert_eq!(selected_range(start, end, key(0, 2), 10), Some(0..10));
        assert_eq!(selected_range(start, end, key(0, 3), 10), Some(0..2));
        assert_eq!(selected_range(start, end, key(0, 4), 10), None);
        // Bodies order before their indices: a comment comes after the body.
        assert_eq!(selected_range(start, end, key(1, 0), 10), None);
    }

    #[test]
    fn an_empty_range_selects_nothing() {
        let point = at(0, 0, 4);
        assert_eq!(selected_range(point, point, key(0, 0), 10), None);
    }

    #[test]
    fn words_are_found_around_an_offset() {
        let text = "fn run_all(--workspace) ok";
        assert_eq!(&text[word_around_range(text, 4)], "run_all");
        assert_eq!(&text[word_around_range(text, 3)], "run_all");
        assert_eq!(&text[word_around_range(text, 13)], "workspace");
        assert_eq!(&text[word_around_range(text, 11)], "(--");
        assert_eq!(&text[word_around_range(text, text.len())], "ok");
        assert_eq!(word_around("", 0), (0, 0));
    }

    fn word_around_range(text: &str, offset: usize) -> Range<usize> {
        let (start, end) = word_around(text, offset);
        start..end
    }

    #[test]
    fn words_respect_multibyte_characters() {
        let text = "naïve café";
        let (start, end) = unit_around(text, 3, Granularity::Word);
        assert_eq!(&text[start..end], "naïve");
    }

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn the_pointer_picks_the_run_it_is_level_with() {
        let boxes = [bounds(0., 0., 100., 20.), bounds(0., 30., 100., 40.)];
        assert_eq!(
            pick_box(&boxes, point(px(50.), px(10.))),
            Some((0, BoxSide::Inside))
        );
        assert_eq!(
            pick_box(&boxes, point(px(500.), px(50.))),
            Some((1, BoxSide::Inside)),
            "beyond the right edge still selects within the line"
        );
    }

    #[test]
    fn between_runs_the_pointer_means_the_end_of_the_run_above() {
        let boxes = [bounds(0., 0., 100., 20.), bounds(0., 30., 100., 40.)];
        assert_eq!(
            pick_box(&boxes, point(px(50.), px(25.))),
            Some((0, BoxSide::After))
        );
        assert_eq!(
            pick_box(&boxes, point(px(50.), px(500.))),
            Some((1, BoxSide::After))
        );
        assert_eq!(
            pick_box(&boxes, point(px(50.), px(-5.))),
            Some((0, BoxSide::Before))
        );
        assert_eq!(pick_box(&[], point(px(0.), px(0.))), None);
    }

    #[test]
    fn table_cells_on_one_row_are_told_apart_by_x() {
        let boxes = [bounds(0., 0., 50., 20.), bounds(60., 0., 50., 20.)];
        assert_eq!(
            pick_box(&boxes, point(px(80.), px(10.))),
            Some((1, BoxSide::Inside))
        );
        assert_eq!(
            pick_box(&boxes, point(px(55.), px(10.))),
            Some((0, BoxSide::After))
        );
    }

    #[test]
    fn select_all_reaches_past_the_runs_that_are_drawn() {
        let key = |scope, index| TextKey { scope, index };
        assert_eq!(
            selected_range(TextPoint::START, TextPoint::END, key(0, 0), 5),
            Some(0..5)
        );
        assert_eq!(
            selected_range(TextPoint::START, TextPoint::END, key(9_000, 3), 7),
            Some(0..7),
            "a run that scrolls into view later is selected too"
        );

        let mut state = SelectionState {
            anchor: Some(TextPoint::END),
            head: Some(TextPoint::START),
            ..SelectionState::default()
        };
        assert!(state.covers_everything());
        state.head = Some(TextPoint {
            key: key(0, 0),
            offset: 2,
        });
        assert!(!state.covers_everything());
    }

    #[test]
    fn copying_joins_runs_by_their_separators() {
        let mut state = SelectionState::default();
        let registered = |index: u32, text: &str, separator| Registered {
            key: key(0, index),
            layout: TextLayout::default(),
            bounds: Bounds::default(),
            text: SharedString::from(text.to_string()),
            separator,
        };
        state.frame = vec![
            registered(0, "Title", Separator::Block),
            // A list after a heading starts a new block; its later items are lines.
            registered(1, "first item", Separator::Block),
            registered(2, "second item", Separator::Line),
            registered(3, "a", Separator::Line),
            registered(4, "b", Separator::Cell),
            registered(5, "After", Separator::Block),
        ];
        state.anchor = Some(at(0, 0, 2));
        state.head = Some(at(0, 5, 3));
        assert_eq!(
            state.selected_text().as_deref(),
            Some("tle\n\nfirst item\nsecond item\na\tb\n\nAft")
        );
        // Dragging backwards selects the same text.
        std::mem::swap(&mut state.anchor, &mut state.head);
        assert_eq!(
            state.selected_text().as_deref(),
            Some("tle\n\nfirst item\nsecond item\na\tb\n\nAft")
        );
    }
}
