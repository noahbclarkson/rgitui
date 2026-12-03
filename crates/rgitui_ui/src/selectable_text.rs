//! Selecting and copying read-only text by the character.
//!
//! gpui at the pinned rev has no selectable-text element, so this is a small
//! one. Every run of text that takes part — a paragraph of a rendered
//! document, one side of a diff row — is drawn by a [`SelectableText`]. During
//! prepaint each one records where it was laid out in a registry shared
//! through a [`TextSelection`] handle; a selection is a pair of positions —
//! which run, which byte — so it spans runs and blocks.
//!
//! A run is named by a [`TextKey`]: a `scope`, chosen by the host, and the
//! run's index within it. A host whose scopes are columns side by side keeps
//! a selection in the scope it started in
//! ([`TextSelection::confine_to_scope`]), so one column is selected on its
//! own; otherwise a selection runs on from one scope into the next.
//!
//! The highlight is painted between the runs' backgrounds and their glyphs.
//! Changing the selection therefore repaints without reshaping any text.
//!
//! A host that draws only part of its text (a virtualised list) gives the
//! selection a [`TextSource`], from which a copy reads the runs that were
//! never laid out. The host also places [`TextSelection::tracker`] over the
//! area it draws, which follows a drag that leaves the run it started in.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    canvas, fill, point, px, relative, size, AnyElement, App, Bounds, ClipboardItem, CursorStyle,
    Element, ElementId, EntityId, FocusHandle, GlobalElementId, Hitbox, HitboxBehavior, Hsla,
    InspectorElementId, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, SharedString, Style, StyledText, TextLayout, Window,
};

/// Where a run of text sits in reading order: the body or column it belongs
/// to (`scope`, chosen by the host) and its index within it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextKey {
    pub scope: u64,
    pub index: u32,
}

impl TextKey {
    pub const fn new(scope: u64, index: u32) -> Self {
        Self { scope, index }
    }
}

/// A position in the text: a run and a byte offset into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextPoint {
    pub key: TextKey,
    pub offset: usize,
}

impl TextPoint {
    /// Before any text there could be.
    pub const START: Self = Self {
        key: TextKey { scope: 0, index: 0 },
        offset: 0,
    };
    /// After any text there could be.
    pub const END: Self = Self {
        key: TextKey {
            scope: u64::MAX,
            index: u32::MAX,
        },
        offset: usize::MAX,
    };

    pub const fn new(key: TextKey, offset: usize) -> Self {
        Self { key, offset }
    }
}

/// Gives the whole text of a document only part of which is drawn, for a
/// selection of everything.
pub type DocumentText = Rc<dyn Fn() -> String>;

/// What separates a run from the one before it when a selection spanning both
/// is copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Separator {
    /// A new paragraph, heading or code block.
    Block,
    /// A new line: a list item, a table row, a line of code.
    Line,
    /// The next cell of a table row.
    Cell,
    /// More of the same line, drawn as a run of its own.
    Continue,
}

impl Separator {
    fn as_str(self) -> &'static str {
        match self {
            Separator::Block => "\n\n",
            Separator::Line => "\n",
            Separator::Cell => "\t",
            Separator::Continue => "",
        }
    }
}

/// One run's text as its host keeps it.
#[derive(Debug, Clone)]
pub struct SourceText {
    pub text: SharedString,
    pub separator: Separator,
    /// Copy the whole of `text` whenever any of the run is selected: the run
    /// draws only the start of a line too long to draw, and a copy of part of
    /// it would cut the line where the drawing happens to stop.
    pub whole: bool,
}

/// Where a selection reads text from when it copies, for a host that draws
/// only part of it.
pub trait TextSource {
    /// The text of the run `key`, or `None` for a key with no text (a header
    /// row between lines).
    fn text(&self, key: TextKey) -> Option<SourceText>;

    /// The keys from `start` to `end`, both included, in reading order.
    fn keys_between(&self, start: TextKey, end: TextKey) -> Vec<TextKey>;
}

/// Called when a press lands on the run `key`, after the selection has
/// started there.
pub type PressHandler = Rc<dyn Fn(TextKey, &mut Window, &mut App)>;

/// Called while a drag is held above (negative) or below (positive) the
/// tracked area, with how far past its edge the pointer is.
pub type AutoscrollHandler = Rc<dyn Fn(Pixels, &mut App)>;

/// The unit a selection grows in: what a single, double and triple click
/// select.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granularity {
    Character,
    Word,
    /// The whole run: a paragraph, or one line of code.
    Run,
}

impl Granularity {
    pub fn for_click_count(click_count: usize) -> Self {
        match click_count {
            0 | 1 => Granularity::Character,
            2 => Granularity::Word,
            _ => Granularity::Run,
        }
    }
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
    /// Where the pointer is while a drag is held.
    drag_position: Option<Point<Pixels>>,
    /// Set when a press landed on text, so the tracker's own handler, which
    /// runs after it, knows not to clear the selection.
    press_on_text: bool,
    /// Runs laid out in the last frame, in paint order.
    frame: Vec<Registered>,
    /// The view to repaint when the selection changes.
    view: Option<EntityId>,
    /// The text to copy when everything is selected, for a host that draws
    /// only the part of its document on screen.
    document_text: Option<DocumentText>,
    /// Where a copy reads text from, for a host that supplies it.
    source: Option<Rc<dyn TextSource>>,
    on_press: Option<PressHandler>,
    autoscroll: Option<AutoscrollHandler>,
    /// Keep a selection in the scope it started in: one column of a
    /// side-by-side view. Off, a selection runs on across scopes, as from a
    /// description into the comments below it.
    confined: bool,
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
        if let Some(source) = &self.source {
            return text_between(source.as_ref(), start, end);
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

    /// The text position under `position`, or the nearest one, among the runs
    /// of `scope` (or every run): the end of the run above when the pointer
    /// is between runs, the start of the first run when it is above them all.
    fn point_at(&self, position: Point<Pixels>, scope: Option<u64>) -> Option<TextPoint> {
        let entries: Vec<&Registered> = self
            .sorted_frame()
            .into_iter()
            .filter(|entry| scope.is_none_or(|scope| entry.key.scope == scope))
            .collect();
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

    /// Start a selection at byte `offset` of the run `key`, whose text is
    /// `text`, as a press with `click_count` clicks does; with `shift`, carry
    /// the selection there instead.
    fn press(&mut self, key: TextKey, offset: usize, text: &str, click_count: usize, shift: bool) {
        let point = TextPoint { key, offset };
        let can_extend = self.anchor.is_some_and(|anchor| {
            !self.confined
                || anchor.key.scope == key.scope
                || anchor == TextPoint::START
                || anchor == TextPoint::END
        });
        if shift && can_extend {
            // Everything was selected: the selection now ends here, and
            // starts at the first text there is to copy.
            if self.covers_everything() {
                self.anchor = self.sorted_frame().first().map(|first| TextPoint {
                    key: first.key,
                    offset: 0,
                });
            }
            self.granularity = None;
            self.head = Some(point);
            return;
        }
        let granularity = Granularity::for_click_count(click_count);
        let (start, end) = unit_around(text, offset, granularity);
        let start = TextPoint { key, offset: start };
        let end = TextPoint { key, offset: end };
        self.anchor = Some(start);
        self.head = Some(end);
        self.granularity = Some((granularity, start, end));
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

    /// Carry a held drag to `position`; whether the selection changed.
    fn drag_to(&mut self, position: Point<Pixels>) -> bool {
        self.drag_position = Some(position);
        let scope = self
            .anchor
            .filter(|_| self.confined)
            .map(|anchor| anchor.key.scope);
        let Some(point) = self.point_at(position, scope) else {
            return false;
        };
        let before = (self.anchor, self.head);
        self.extend_to(point);
        before != (self.anchor, self.head)
    }
}

/// The selected text from `start` to `end`, read from `source`. Every run
/// between the ends is included, an empty one too, so a blank line in the
/// selection is a blank line in the copy.
pub fn text_between(source: &dyn TextSource, start: TextPoint, end: TextPoint) -> Option<String> {
    let mut out = String::new();
    let mut first = true;
    for key in source.keys_between(start.key, end.key) {
        let Some(run) = source.text(key) else {
            continue;
        };
        let range = clamped_range(start, end, key, run.text.len());
        let range = if run.whole && !range.is_empty() {
            0..run.text.len()
        } else {
            range
        };
        if !first {
            out.push_str(run.separator.as_str());
        }
        first = false;
        out.push_str(run.text.get(range).unwrap_or_default());
    }
    (!out.is_empty()).then_some(out)
}

/// The part of the run `key` (of length `len`) between `start` and `end`,
/// possibly empty.
fn clamped_range(start: TextPoint, end: TextPoint, key: TextKey, len: usize) -> Range<usize> {
    let from = if key == start.key { start.offset } else { 0 };
    let to = if key == end.key { end.offset } else { len };
    let (from, to) = (from.min(len), to.min(len));
    from.min(to)..to
}

/// The part of the run `key` (of length `len`) between `start` and `end`, or
/// `None` when the run is outside them or none of it is selected.
pub fn selected_range(
    start: TextPoint,
    end: TextPoint,
    key: TextKey,
    len: usize,
) -> Option<Range<usize>> {
    if key < start.key || key > end.key {
        return None;
    }
    let range = clamped_range(start, end, key, len);
    (!range.is_empty()).then_some(range)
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

/// The word (or whole run, for [`Granularity::Run`]) around byte `offset`.
pub fn unit_around(text: &str, offset: usize, granularity: Granularity) -> (usize, usize) {
    let offset = floor_char_boundary(text, offset.min(text.len()));
    match granularity {
        Granularity::Run => (0, text.len()),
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
    let class = |c: char| char_class(c);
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

fn char_class(c: char) -> u8 {
    if is_word_char(c) {
        0
    } else if c.is_whitespace() {
        1
    } else {
        2
    }
}

/// The offset one word after `offset` in `text`, as Ctrl+Shift+Right moves:
/// past any spaces, then to the end of the word or run of punctuation.
pub fn next_word_boundary(text: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(text, offset.min(text.len()));
    let mut chars = text[offset..].char_indices().peekable();
    while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
    let Some(&(_, first)) = chars.peek() else {
        return text.len();
    };
    let class = char_class(first);
    let mut end = text.len();
    for (ix, c) in chars {
        if char_class(c) != class {
            end = offset + ix;
            break;
        }
    }
    end
}

/// The offset one word before `offset` in `text`, as Ctrl+Shift+Left moves.
pub fn previous_word_boundary(text: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(text, offset.min(text.len()));
    let mut chars = text[..offset].char_indices().rev().peekable();
    while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
    let Some(&(_, last)) = chars.peek() else {
        return 0;
    };
    let class = char_class(last);
    let mut start = 0;
    for (ix, c) in chars {
        if char_class(c) != class {
            start = ix + c.len_utf8();
            break;
        }
    }
    start
}

/// The offset of the character after `offset`, or the end.
pub fn next_char_boundary(text: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(text, offset.min(text.len()));
    text[offset..]
        .chars()
        .next()
        .map_or(text.len(), |c| offset + c.len_utf8())
}

/// The offset of the character before `offset`, or the start.
pub fn previous_char_boundary(text: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(text, offset.min(text.len()));
    text[..offset]
        .chars()
        .next_back()
        .map_or(0, |c| offset - c.len_utf8())
}

/// A text selection shared by every run drawn with it, plus the focus handle
/// that receives copy and select-all while one of them was clicked last.
#[derive(Clone)]
pub struct TextSelection {
    state: Rc<RefCell<SelectionState>>,
    focus_handle: FocusHandle,
}

impl TextSelection {
    /// A selection whose runs take `focus_handle`'s focus when pressed.
    pub fn new(focus_handle: FocusHandle) -> Self {
        Self {
            state: Rc::new(RefCell::new(SelectionState::default())),
            focus_handle,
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

    /// The selection's ends in reading order.
    pub fn range(&self) -> Option<(TextPoint, TextPoint)> {
        self.state.borrow().ordered()
    }

    /// Where the selection started and where it was carried to.
    pub fn anchor_and_head(&self) -> Option<(TextPoint, TextPoint)> {
        let state = self.state.borrow();
        Some((state.anchor?, state.head?))
    }

    /// Select from `anchor` to `head`.
    pub fn set(&self, anchor: TextPoint, head: TextPoint) {
        let mut state = self.state.borrow_mut();
        state.anchor = Some(anchor);
        state.head = Some(head);
        state.granularity = None;
    }

    /// Whether a press started a drag that is still held.
    pub fn is_dragging(&self) -> bool {
        self.state.borrow().dragging
    }

    /// The selected text as it reads: from the host's [`TextSource`] when it
    /// gave one, otherwise from the runs laid out in the last frame, with
    /// paragraphs separated by a blank line, lines and table rows by a new
    /// line and cells by a tab.
    ///
    /// With everything selected in a document that is only partly drawn and
    /// supplies no source, this is the document's own text instead: the runs
    /// that were never laid out have no rendered text to give.
    pub fn selected_text(&self) -> Option<String> {
        let document_text = {
            let state = self.state.borrow();
            (state.source.is_none() && state.covers_everything())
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
        state.drag_position = None;
    }

    /// Selects everything under this handle, including text a scrolling host
    /// has not drawn yet: the selection is not tied to the runs in the last
    /// frame, so what scrolls into view is selected too.
    pub fn select_all(&self) {
        let mut state = self.state.borrow_mut();
        if state.frame.is_empty() && state.source.is_none() {
            return;
        }
        state.anchor = Some(TextPoint::START);
        state.head = Some(TextPoint::END);
        state.granularity = None;
    }

    /// Selects every run of `scope`, drawn or not.
    pub fn select_scope(&self, scope: u64) {
        self.set(
            TextPoint::new(TextKey::new(scope, 0), 0),
            TextPoint::new(TextKey::new(scope, u32::MAX), usize::MAX),
        );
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

    /// Repaint the view the selection was last drawn in.
    pub fn notify(&self, cx: &mut App) {
        if let Some(view) = self.state.borrow().view {
            cx.notify(view);
        }
    }

    /// What Select All copies, for a host that draws only the part of its
    /// document on screen and has no [`TextSource`]; `None` for one that
    /// draws all of it.
    pub fn set_document_text(&self, document_text: Option<DocumentText>) {
        self.state.borrow_mut().document_text = document_text;
    }

    /// Where a copy reads the runs' text from.
    pub fn set_source(&self, source: Option<Rc<dyn TextSource>>) {
        self.state.borrow_mut().source = source;
    }

    /// Run `handler` after a press on text starts a selection.
    pub fn set_press_handler(&self, handler: Option<PressHandler>) {
        self.state.borrow_mut().on_press = handler;
    }

    /// Keep every selection in the scope it started in, for a host whose
    /// scopes are columns side by side rather than one text read in order.
    pub fn confine_to_scope(&self, confined: bool) {
        self.state.borrow_mut().confined = confined;
    }

    /// Scroll the host with `handler` while a drag is held past the top or
    /// bottom of the tracked area.
    pub fn set_autoscroll(&self, handler: Option<AutoscrollHandler>) {
        self.state.borrow_mut().autoscroll = handler;
    }

    /// An empty element to place over the whole area the selectable runs are
    /// drawn in, before them (`absolute().size_full()` is applied). It
    /// rebuilds the registry of runs every frame, follows a drag that leaves
    /// the run it started in, scrolls the host while the drag is held past
    /// its top or bottom, and clears the selection when a press inside it
    /// lands on no text.
    pub fn tracker(&self) -> AnyElement {
        let state = self.state.clone();
        let tracker = self.clone();
        canvas(
            // Prepaint runs before the runs placed after this prepaint, so
            // the registry is rebuilt every frame.
            move |bounds, _window, _cx| {
                state.borrow_mut().frame.clear();
                bounds
            },
            move |_, bounds, window, cx| tracker.paint_tracker(bounds, window, cx),
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    fn paint_tracker(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        self.state.borrow_mut().view = Some(window.current_view());
        self.autoscroll(bounds, window, cx);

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
                state.drag_to(event.position)
            };
            if changed || selection.state.borrow().autoscroll.is_some() {
                selection.notify(cx);
            }
        });

        let selection = self.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, _cx| {
            if phase.bubble() && event.button == MouseButton::Left {
                let mut state = selection.state.borrow_mut();
                state.dragging = false;
                state.drag_position = None;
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

    /// While a drag is held past the top or bottom of `bounds`, scroll the
    /// host toward it and keep frames coming, carrying the selection to the
    /// runs that scroll in.
    fn autoscroll(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let (handler, position) = {
            let state = self.state.borrow();
            match (&state.autoscroll, state.dragging, state.drag_position) {
                (Some(handler), true, Some(position)) => (handler.clone(), position),
                _ => return,
            }
        };
        let overshoot = if position.y < bounds.top() {
            position.y - bounds.top()
        } else if position.y > bounds.bottom() {
            position.y - bounds.bottom()
        } else {
            return;
        };
        self.state.borrow_mut().drag_to(position);
        cx.defer(move |cx| handler(overshoot, cx));
        window.request_animation_frame();
    }

    /// Start a selection in the run `key` at `offset`, as a press does.
    fn press(&self, key: TextKey, offset: usize, text: &str, click_count: usize, shift: bool) {
        let mut state = self.state.borrow_mut();
        state.press_on_text = true;
        state.dragging = true;
        state.press(key, offset, text, click_count, shift);
    }
}

/// The colours a selection is painted in.
#[derive(Debug, Clone, Copy)]
pub struct SelectionColors {
    pub focused: Hsla,
    pub unfocused: Hsla,
}

enum Content {
    /// Any element showing the text, laid out as `layout`. The highlight is
    /// painted under all of it.
    Element {
        layout: TextLayout,
        inner: AnyElement,
    },
    /// Plain styled text, whose run backgrounds are painted under the
    /// highlight and its glyphs over it.
    Styled(StyledText),
}

impl Content {
    fn layout(&self) -> TextLayout {
        match self {
            Content::Element { layout, .. } => layout.clone(),
            Content::Styled(styled) => styled.layout().clone(),
        }
    }
}

/// How a run fills the space around its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fill {
    /// As large as its text.
    Text,
    /// As wide as its container, so a press anywhere on the line selects and
    /// a fully selected line is highlighted to its end. `wraps` says whether
    /// the text wraps at that width or runs on past it.
    Width { wraps: bool },
}

/// One run of text that takes part in selection.
pub struct SelectableText {
    key: TextKey,
    selection: TextSelection,
    text: SharedString,
    separator: Separator,
    content: Content,
    colors: SelectionColors,
    fill: Fill,
}

impl SelectableText {
    /// `inner`, an element showing `text` laid out as `layout`, made
    /// selectable as the run `key`.
    pub fn new(
        key: TextKey,
        selection: TextSelection,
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
            content: Content::Element { layout, inner },
            colors,
            fill: Fill::Text,
        }
    }

    /// `styled`, showing `text`, made selectable as the run `key`.
    pub fn styled(
        key: TextKey,
        selection: TextSelection,
        text: SharedString,
        styled: StyledText,
        separator: Separator,
        colors: SelectionColors,
    ) -> Self {
        Self {
            key,
            selection,
            text,
            separator,
            content: Content::Styled(styled),
            colors,
            fill: Fill::Text,
        }
    }

    /// Take the whole width of the container rather than the text's; `wraps`
    /// says whether the text wraps at that width.
    pub fn fill_width(mut self, wraps: bool) -> Self {
        self.fill = Fill::Width { wraps };
        self
    }

    fn paint_selection(&self, bounds: Bounds<Pixels>, window: &mut Window, focused: bool) {
        let (range, continues) = {
            let state = self.selection.state.borrow();
            let Some((start, end)) = state.ordered() else {
                return;
            };
            let Some(range) = selected_range(start, end, self.key, self.text.len()).or_else(|| {
                // An empty run inside the selection still shows its line
                // break.
                (self.key > start.key && self.key < end.key).then_some(0..0)
            }) else {
                return;
            };
            (range, end.key > self.key)
        };
        let color = if focused {
            self.colors.focused
        } else {
            self.colors.unfocused
        };
        let layout = self.content.layout();
        let text_bounds = layout.bounds();
        let line_height = layout.line_height();
        let mut rects = selection_rects(
            &layout,
            &self.text,
            range.clone(),
            text_bounds,
            line_height,
            continues,
        );
        // A line selected through its end is highlighted to the edge of the
        // space it fills, so a selection of whole lines reads as a block.
        if matches!(self.fill, Fill::Width { .. }) && continues && range.end == self.text.len() {
            if let Some(last) = rects.last_mut() {
                last.size.width = (bounds.right() - last.left()).max(last.size.width);
            }
        }
        for rect in rects {
            window.paint_quad(fill(rect, color));
        }
    }
}

/// Rectangles covering `range` of a laid-out run: from the start to the end
/// of its first line, whole lines between, and the start of the last line to
/// the end of the range. A selected line break (a range ending in `\n`, or
/// one that `continues` into the next run) shows as a short block, so an
/// empty line in a selection is visible.
fn selection_rects(
    layout: &TextLayout,
    text: &str,
    range: Range<usize>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    continues: bool,
) -> Vec<Bounds<Pixels>> {
    let (Some(start), Some(end)) = (
        layout.position_for_index(range.start),
        layout.position_for_index(range.end),
    ) else {
        return Vec::new();
    };
    let newline_width = line_height / 3.;
    let ends_line = text[range.clone()].ends_with('\n') || (continues && range.end == text.len());
    let mut rects = Vec::new();
    if (start.y - end.y).abs() < px(0.5) {
        let right = if ends_line {
            end.x + newline_width
        } else {
            end.x
        };
        if right > start.x {
            rects.push(Bounds::from_corners(
                start,
                point(right, start.y + line_height),
            ));
        }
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
    let last_right = if ends_line {
        end.x + newline_width
    } else {
        end.x
    };
    if last_right > bounds.left() {
        rects.push(Bounds::from_corners(
            point(bounds.left(), end.y),
            point(last_right, end.y + line_height),
        ));
    }
    rects
}

/// The layout node of the text inside a run that fills its container.
pub struct SelectableTextLayout {
    text: Option<LayoutId>,
}

impl Element for SelectableText {
    type RequestLayoutState = SelectableTextLayout;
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
        let text = match &mut self.content {
            Content::Element { inner, .. } => inner.request_layout(window, cx),
            Content::Styled(styled) => styled.request_layout(None, None, window, cx).0,
        };
        match self.fill {
            Fill::Text => (text, SelectableTextLayout { text: None }),
            Fill::Width { wraps } => {
                let mut style = Style {
                    flex_grow: 1.,
                    ..Style::default()
                };
                if wraps {
                    // Shrinks with its container, so the text wraps there.
                    style.flex_shrink = 1.;
                    style.min_size.width = px(0.).into();
                    style.size.width = relative(1.).into();
                } else {
                    // At least as wide as its text, so a list sized by its
                    // widest row still scrolls to the end of the line.
                    style.flex_shrink = 0.;
                }
                let container = window.request_layout(style, [text], cx);
                (container, SelectableTextLayout { text: Some(text) })
            }
        }
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        let text_bounds = request_layout
            .text
            .map_or(bounds, |text| window.layout_bounds(text));
        match &mut self.content {
            Content::Element { inner, .. } => {
                inner.prepaint(window, cx);
            }
            Content::Styled(styled) => {
                styled.prepaint(None, None, text_bounds, &mut (), window, cx);
            }
        }
        self.selection.state.borrow_mut().frame.push(Registered {
            key: self.key,
            layout: self.content.layout(),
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
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focused = self.selection.focus_handle.is_focused(window);
        // Set before the text paints, so a link inside it can claim the
        // pointing hand over its own range.
        window.set_cursor_style(CursorStyle::IBeam, hitbox);

        let selection = self.selection.clone();
        let layout = self.content.layout();
        let text = self.text.clone();
        let key = self.key;
        let hitbox_for_press = hitbox.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if !phase.bubble()
                || event.button != MouseButton::Left
                || !hitbox_for_press.is_hovered(window)
            {
                return;
            }
            let offset = match layout.index_for_position(event.position) {
                Ok(offset) | Err(offset) => offset.min(text.len()),
            };
            selection.press(key, offset, &text, event.click_count, event.modifiers.shift);
            selection.state.borrow_mut().drag_position = Some(event.position);
            window.focus(&selection.focus_handle, cx);
            let on_press = selection.state.borrow().on_press.clone();
            if let Some(on_press) = on_press {
                on_press(key, window, cx);
            }
            selection.notify(cx);
        });

        let layout = self.content.layout();
        if matches!(self.content, Content::Styled(_)) {
            layout.paint_background(window, cx).ok();
        }
        self.paint_selection(bounds, window, focused);
        match &mut self.content {
            Content::Element { inner, .. } => inner.paint(window, cx),
            Content::Styled(_) => {
                layout.paint_foreground(window, cx).ok();
            }
        }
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

    #[test]
    fn a_triple_click_takes_the_whole_run() {
        assert_eq!(Granularity::for_click_count(3), Granularity::Run);
        assert_eq!(unit_around("let x = 1;", 4, Granularity::Run), (0, 10));
    }

    #[test]
    fn word_steps_skip_spaces_then_one_word() {
        let text = "let value = compute(x);";
        assert_eq!(next_word_boundary(text, 0), 3);
        assert_eq!(next_word_boundary(text, 3), 9);
        assert_eq!(next_word_boundary(text, 9), 11);
        assert_eq!(next_word_boundary(text, text.len()), text.len());
        assert_eq!(previous_word_boundary(text, 9), 4);
        assert_eq!(previous_word_boundary(text, 4), 0);
        assert_eq!(previous_word_boundary(text, 0), 0);
    }

    #[test]
    fn character_steps_respect_multibyte_characters() {
        let text = "aé";
        assert_eq!(next_char_boundary(text, 1), 3);
        assert_eq!(previous_char_boundary(text, 3), 1);
        assert_eq!(next_char_boundary(text, 3), 3);
        assert_eq!(previous_char_boundary(text, 0), 0);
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
        state.head = Some(at(0, 0, 2));
        assert!(!state.covers_everything());
    }

    fn registered(scope: u64, index: u32, text: &str, separator: Separator) -> Registered {
        Registered {
            key: key(scope, index),
            layout: TextLayout::default(),
            bounds: Bounds::default(),
            text: SharedString::from(text.to_string()),
            separator,
        }
    }

    #[test]
    fn copying_joins_runs_by_their_separators() {
        let mut state = SelectionState {
            frame: vec![
                registered(0, 0, "Title", Separator::Block),
                // A list after a heading starts a new block; its later items are lines.
                registered(0, 1, "first item", Separator::Block),
                registered(0, 2, "second item", Separator::Line),
                registered(0, 3, "a", Separator::Line),
                registered(0, 4, "b", Separator::Cell),
                registered(0, 5, "After", Separator::Block),
            ],
            anchor: Some(at(0, 0, 2)),
            head: Some(at(0, 5, 3)),
            ..SelectionState::default()
        };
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

    /// A model of lines, as a virtualised list keeps them: scope 0 holds the
    /// lines, and line 2 is drawn cut short.
    struct Lines(Vec<&'static str>);

    impl TextSource for Lines {
        fn text(&self, key: TextKey) -> Option<SourceText> {
            if key.scope != 0 {
                return None;
            }
            let text = *self.0.get(key.index as usize)?;
            Some(SourceText {
                text: text.into(),
                separator: Separator::Line,
                whole: key.index == 2,
            })
        }

        fn keys_between(&self, start: TextKey, end: TextKey) -> Vec<TextKey> {
            let last = (self.0.len() as u32).saturating_sub(1);
            (start.index..=end.index.min(last))
                .map(|index| TextKey::new(start.scope, index))
                .collect()
        }
    }

    #[test]
    fn a_copy_reads_lines_that_were_never_drawn_from_the_source() {
        let source: Rc<dyn TextSource> =
            Rc::new(Lines(vec!["alpha", "", "a very long line", "omega"]));
        let state = SelectionState {
            source: Some(source),
            // Only the first line was on screen.
            frame: vec![registered(0, 0, "alpha", Separator::Line)],
            anchor: Some(at(0, 0, 2)),
            head: Some(at(0, 3, 3)),
            ..SelectionState::default()
        };
        assert_eq!(
            state.selected_text().as_deref(),
            Some("pha\n\na very long line\nome"),
            "the blank line and the cut-short line come from the model, whole"
        );
    }

    #[test]
    fn a_cut_short_line_touched_at_all_is_copied_whole() {
        let source: Rc<dyn TextSource> = Rc::new(Lines(vec!["a", "b", "a very long line"]));
        let state = SelectionState {
            source: Some(source),
            anchor: Some(at(0, 2, 2)),
            head: Some(at(0, 2, 6)),
            ..SelectionState::default()
        };
        assert_eq!(state.selected_text().as_deref(), Some("a very long line"));
    }

    #[test]
    fn select_scope_selects_only_that_scope() {
        let selection_state = || SelectionState {
            source: Some(Rc::new(Lines(vec!["one", "two"])) as Rc<dyn TextSource>),
            ..SelectionState::default()
        };
        let mut state = selection_state();
        state.anchor = Some(TextPoint::new(key(0, 0), 0));
        state.head = Some(TextPoint::new(key(0, u32::MAX), usize::MAX));
        assert_eq!(state.selected_text().as_deref(), Some("one\ntwo"));
        // The source has no text in another scope.
        let mut other = selection_state();
        other.anchor = Some(TextPoint::new(key(1, 0), 0));
        other.head = Some(TextPoint::new(key(1, u32::MAX), usize::MAX));
        assert_eq!(other.selected_text(), None);
    }

    #[test]
    fn a_drag_stays_in_the_scope_it_started_in() {
        // Two columns of one row, side by side; the pointer moves onto the
        // right one while the drag started on the left.
        let mut state = SelectionState {
            frame: vec![
                Registered {
                    bounds: bounds(0., 0., 100., 20.),
                    ..registered(1, 0, "left", Separator::Line)
                },
                Registered {
                    bounds: bounds(110., 0., 100., 20.),
                    ..registered(2, 0, "right", Separator::Line)
                },
            ],
            confined: true,
            ..SelectionState::default()
        };
        state.press(key(1, 0), 1, "left", 1, false);
        // Below both runs, under the right one: the end of the run above.
        let below_right = point(px(150.), px(500.));
        assert_eq!(
            state.point_at(below_right, Some(1)),
            Some(at(1, 0, 4)),
            "the right column is not a candidate"
        );
        assert_eq!(
            state.point_at(below_right, None).map(|p| p.key),
            Some(key(2, 0))
        );
        assert!(state.drag_to(below_right));
        assert_eq!(state.ordered(), Some((at(1, 0, 1), at(1, 0, 4))));
    }

    #[test]
    fn shift_press_in_another_scope_starts_a_new_selection() {
        let mut state = SelectionState {
            confined: true,
            ..SelectionState::default()
        };
        state.press(key(1, 0), 0, "left", 1, false);
        state.press(key(1, 3), 2, "more", 1, true);
        assert_eq!(state.ordered(), Some((at(1, 0, 0), at(1, 3, 2))));
        state.press(key(2, 3), 2, "right", 1, true);
        assert_eq!(
            state.ordered(),
            Some((at(2, 3, 2), at(2, 3, 2))),
            "a shift-press in the other column starts there"
        );
        // Unconfined, the same press carries the selection on.
        state.confined = false;
        state.press(key(3, 0), 1, "next", 1, true);
        assert_eq!(state.ordered(), Some((at(2, 3, 2), at(3, 0, 1))));
    }
}
