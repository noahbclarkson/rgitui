//! The text selection in the diff's code, beside the row selection in its
//! gutter: where a copy reads the text from, what the selection spans for the
//! stage and apply keys, the keys that grow it, and the context menu's copy
//! commands.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    anchored, deferred, div, px, AnyElement, App, ClickEvent, ClipboardItem, Context, MouseButton,
    MouseDownEvent, Pixels, Point, ScrollStrategy, SharedString, Window,
};
use rgitui_git::FileDiff;
use rgitui_i18n::t;
use rgitui_ui::selectable_text::{
    next_char_boundary, next_word_boundary, previous_char_boundary, previous_word_boundary,
    text_between,
};
use rgitui_ui::{
    ContextMenu, ContextMenuItem, Separator, SourceText, TextKey, TextPoint, TextSource,
};

use crate::copy::{self, Side};
use crate::file_view::FileRow;
use crate::row_view::{INCOMING_SCOPE, NEW_SCOPE, OLD_SCOPE, RESULT_SCOPE, UNIFIED_SCOPE};
use crate::styled::StyledLine;
use crate::views::RowSet;
use crate::{DiffViewer, DisplayRow, SideBySideLineKind, SideBySideRow, ThreeWayRow};

/// The rows of the presentation on screen, which a selection's keys index.
#[derive(Clone)]
pub(crate) enum SourceRows {
    Unified(Arc<Vec<DisplayRow>>),
    Split(Arc<Vec<SideBySideRow>>),
    ThreeWay(Arc<Vec<ThreeWayRow>>),
    File(Arc<Vec<FileRow>>),
}

impl SourceRows {
    fn len(&self) -> usize {
        match self {
            SourceRows::Unified(rows) => rows.len(),
            SourceRows::Split(rows) => rows.len(),
            SourceRows::ThreeWay(rows) => rows.len(),
            SourceRows::File(rows) => rows.len(),
        }
    }

    /// The line row `row` draws in `scope`, when it draws a line of its own.
    fn drawn(&self, scope: u64, row: usize) -> Option<&StyledLine> {
        match self {
            SourceRows::Unified(rows) => match (scope, rows.get(row)?) {
                (UNIFIED_SCOPE, DisplayRow::Line { styled, .. }) => Some(styled),
                _ => None,
            },
            SourceRows::Split(rows) => match rows.get(row)? {
                SideBySideRow::Pair {
                    left_styled,
                    left_kind,
                    right_styled,
                    right_kind,
                    ..
                } => match scope {
                    OLD_SCOPE if *left_kind != SideBySideLineKind::Empty => Some(left_styled),
                    NEW_SCOPE if *right_kind != SideBySideLineKind::Empty => Some(right_styled),
                    _ => None,
                },
                _ => None,
            },
            SourceRows::ThreeWay(rows) => match rows.get(row)? {
                ThreeWayRow::Triple {
                    left_styled,
                    mid_styled,
                    right_styled,
                    ..
                } => match scope {
                    OLD_SCOPE => Some(left_styled),
                    RESULT_SCOPE => Some(mid_styled),
                    INCOMING_SCOPE => Some(right_styled),
                    _ => None,
                },
                _ => None,
            },
            SourceRows::File(rows) => match scope {
                UNIFIED_SCOPE => rows.get(row).map(|row| &row.styled),
                _ => None,
            },
        }
    }

    /// The piece of a line shown whole that row `row` draws in `scope`, and
    /// how many rows above its line is.
    fn piece(&self, scope: u64, row: usize) -> Option<(SharedString, u32)> {
        match self {
            SourceRows::Unified(rows) => match (scope, rows.get(row)?) {
                (UNIFIED_SCOPE, DisplayRow::Continuation { text, chunk, .. }) => {
                    Some((text.clone(), *chunk))
                }
                _ => None,
            },
            SourceRows::Split(rows) => match rows.get(row)? {
                SideBySideRow::Continuation {
                    left,
                    left_kind,
                    right,
                    right_kind,
                    chunk,
                } => match scope {
                    OLD_SCOPE if *left_kind != SideBySideLineKind::Empty => {
                        Some((left.clone(), *chunk))
                    }
                    NEW_SCOPE if *right_kind != SideBySideLineKind::Empty => {
                        Some((right.clone(), *chunk))
                    }
                    _ => None,
                },
                _ => None,
            },
            SourceRows::ThreeWay(rows) => match rows.get(row)? {
                ThreeWayRow::Continuation { texts, chunk, .. } => scope
                    .checked_sub(1)
                    .and_then(|column| texts.get(column as usize))
                    .map(|text| (text.clone(), *chunk)),
                _ => None,
            },
            SourceRows::File(_) => None,
        }
    }

    /// The text row `row` draws in `scope`, as it is drawn.
    pub(crate) fn display_text(&self, scope: u64, row: usize) -> Option<SharedString> {
        self.drawn(scope, row)
            .map(|line| line.drawn().clone())
            .or_else(|| self.piece(scope, row).map(|(text, _)| text))
    }
}

/// The diff's text as a selection copies it: a line from the rows' model, a
/// cut-short line whole from the diff.
pub(crate) struct DiffText {
    pub rows: SourceRows,
    pub diff: Option<Arc<FileDiff>>,
}

impl DiffText {
    /// `point`, a place in what is drawn, as the place in the text a copy
    /// reads: a line drawn with its tabs expanded or its whitespace marked
    /// copies its own characters.
    pub(crate) fn text_point(&self, point: TextPoint) -> TextPoint {
        match self.rows.drawn(point.key.scope, point.key.index as usize) {
            Some(line) => TextPoint::new(point.key, line.text_offset(point.offset)),
            None => point,
        }
    }

    /// The text from `start` to `end`, places in what is drawn.
    pub(crate) fn between(&self, start: TextPoint, end: TextPoint) -> Option<String> {
        text_between(self, self.text_point(start), self.text_point(end))
    }
}

impl TextSource for DiffText {
    fn text(&self, key: TextKey) -> Option<SourceText> {
        let row = key.index as usize;
        if let Some(line) = self.rows.drawn(key.scope, row) {
            let text = copy::whole(line, self.diff.as_deref());
            return Some(SourceText {
                text: SharedString::from(text.to_string()),
                separator: Separator::Line,
                whole: line.clip.is_some(),
            });
        }
        self.rows.piece(key.scope, row).map(|(text, _)| SourceText {
            text,
            separator: Separator::Continue,
            whole: false,
        })
    }

    fn keys_between(&self, start: TextKey, end: TextKey) -> Vec<TextKey> {
        let Some(last) = self.rows.len().checked_sub(1) else {
            return Vec::new();
        };
        let first = start.index as usize;
        let last = (end.index as usize).min(last);
        (first..=last)
            .filter(|&row| {
                // A piece of a line whose own row is selected is copied with
                // that line, which is copied whole.
                match self.rows.piece(start.scope, row) {
                    Some((_, chunk)) => row
                        .checked_sub(chunk as usize + 1)
                        .is_none_or(|line_row| line_row < first),
                    None => true,
                }
            })
            .map(|row| TextKey::new(start.scope, row as u32))
            .collect()
    }
}

/// Which way a key grows the text selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionStep {
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
}

/// Where the head of a selection goes for `step`, with the text of the rows
/// it can move through: `text(row)` is the row's text in the selection's
/// scope, `None` for a row with none, and `rows` how many rows there are.
pub(crate) fn step_head(
    head: TextPoint,
    step: SelectionStep,
    rows: usize,
    text: impl Fn(usize) -> Option<SharedString>,
) -> TextPoint {
    let row = head.key.index as usize;
    let scope = head.key.scope;
    let at = |row: usize, offset: usize| TextPoint::new(TextKey::new(scope, row as u32), offset);
    let line = text(row).unwrap_or_default();
    let offset = head.offset.min(line.len());
    // The nearest row with text above or below `row`.
    let above = |row: usize| (0..row).rev().find_map(|r| text(r).map(|t| (r, t)));
    let below = |row: usize| (row + 1..rows).find_map(|r| text(r).map(|t| (r, t)));
    match step {
        SelectionStep::Right | SelectionStep::WordRight if offset >= line.len() => {
            below(row).map_or(at(row, offset), |(next, _)| at(next, 0))
        }
        SelectionStep::Left | SelectionStep::WordLeft if offset == 0 => {
            above(row).map_or(at(row, 0), |(previous, text)| at(previous, text.len()))
        }
        SelectionStep::Right => at(row, next_char_boundary(&line, offset)),
        SelectionStep::Left => at(row, previous_char_boundary(&line, offset)),
        SelectionStep::WordRight => at(row, next_word_boundary(&line, offset)),
        SelectionStep::WordLeft => at(row, previous_word_boundary(&line, offset)),
        SelectionStep::Down => below(row).map_or(at(row, line.len()), |(next, text)| {
            at(next, floor_boundary(&text, offset))
        }),
        SelectionStep::Up => above(row).map_or(at(row, 0), |(previous, text)| {
            at(previous, floor_boundary(&text, offset))
        }),
    }
}

fn floor_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// The rows a text selection from `start` to `end` spans, among `row_count`
/// rows.
pub(crate) fn rows_spanned(start: TextPoint, end: TextPoint, row_count: usize) -> Range<usize> {
    let first = (start.key.index as usize).min(row_count);
    let last = (end.key.index as usize).saturating_add(1).min(row_count);
    first..last.max(first)
}

/// The side of a side-by-side row a selection in `scope` is on.
pub(crate) fn side_of_scope(row_set: RowSet, scope: u64) -> Option<Side> {
    match (row_set, scope) {
        (RowSet::Split, OLD_SCOPE) => Some(Side::Old),
        (RowSet::Split, NEW_SCOPE) => Some(Side::New),
        _ => None,
    }
}

/// A copy command of the context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyKind {
    /// The selected text, or the selected rows.
    Selection,
    /// The selected changes as a patch `git apply` takes.
    Patch,
    /// The selected lines as they read in the new version.
    NewLines,
    /// The selected lines as they read in the old version.
    OldLines,
    /// The selected lines with their line numbers.
    WithLineNumbers,
}

impl DiffViewer {
    /// The rows the selection is drawn from, for the presentation on screen.
    fn source_rows(&self) -> Option<SourceRows> {
        Some(match self.row_set() {
            RowSet::Unified => SourceRows::Unified(Arc::clone(&self.display_rows)),
            RowSet::Split => SourceRows::Split(Arc::clone(&self.sbs_rows)),
            RowSet::ThreeWay => SourceRows::ThreeWay(Arc::clone(&self.three_way_rows)),
            RowSet::File => SourceRows::File(Arc::clone(&self.file.rows)),
            RowSet::Markdown | RowSet::None => return None,
        })
    }

    /// Point the selection's copy at the rows on screen.
    pub(crate) fn sync_text_source(&self) {
        let source = self
            .diff_text()
            .map(|text| Rc::new(text) as Rc<dyn TextSource>);
        self.text_selection.set_source(source);
    }

    /// The text of the rows on screen as a copy reads it.
    fn diff_text(&self) -> Option<DiffText> {
        self.source_rows().map(|rows| DiffText {
            rows,
            diff: self.diff.clone(),
        })
    }

    /// The selected code as the lines hold it, or `None` with nothing
    /// selected. The selection is made on what is drawn; a line drawn with
    /// its tabs expanded or its whitespace marked gives its own characters.
    pub(crate) fn selected_code_text(&self) -> Option<String> {
        if !self.text_selection.has_selection() {
            return None;
        }
        self.sync_text_source();
        let (start, end) = self.text_selection.range()?;
        if start == end {
            return None;
        }
        self.diff_text()?.between(start, end)
    }

    /// Hook the selection up to this viewer for the frame being drawn: where
    /// copies read from, what a press on text does to the rows, and how a
    /// drag past the top or bottom scrolls.
    pub(crate) fn prepare_text_selection(&self, cx: &mut Context<Self>) {
        self.sync_text_source();
        let view = cx.weak_entity();
        self.text_selection.set_press_handler(Some(Rc::new(
            move |key: TextKey, _window, cx: &mut App| {
                view.update(cx, |this, cx| this.text_pressed(key, cx)).ok();
            },
        )));
        let view = cx.weak_entity();
        self.text_selection.set_autoscroll(Some(Rc::new(
            move |overshoot: Pixels, cx: &mut App| {
                view.update(cx, |this, cx| this.autoscroll_by(overshoot, cx))
                    .ok();
            },
        )));
    }

    /// A press on the code of row `key.index` started a text selection: the
    /// cursor goes to the row, and the rows selected in the gutter are let
    /// go.
    pub(crate) fn text_pressed(&mut self, key: TextKey, cx: &mut Context<Self>) {
        self.highlighted_row = Some(key.index as usize);
        self.selected_lines = None;
        self.selection_anchor = None;
        self.mouse_selecting = false;
        self.context_menu = None;
        cx.notify();
    }

    /// Scroll toward a drag held `overshoot` past the top (negative) or bottom
    /// of the rows.
    fn autoscroll_by(&mut self, overshoot: Pixels, cx: &mut Context<Self>) {
        // Faster the further out the pointer is, up to a few rows a frame.
        let step = (overshoot / 2.).clamp(px(-40.), px(40.));
        if self.wrap_active(cx) {
            self.active_list_state().scroll_by(step);
        } else {
            let handle = self.active_scroll_handle().0.borrow().base_handle.clone();
            let mut offset = handle.offset();
            let max = handle.max_offset();
            offset.y = (offset.y - step).clamp(-max.y, px(0.));
            handle.set_offset(offset);
        }
        cx.notify();
    }

    /// The text scope the keys act in: the one the selection is in, or the
    /// one a reader reads first — the new side, or a conflict's result.
    pub(crate) fn current_text_scope(&self) -> u64 {
        if let Some((start, _)) = self.text_selection.range() {
            if start != TextPoint::START {
                return start.key.scope;
            }
        }
        match self.row_set() {
            RowSet::Split => NEW_SCOPE,
            RowSet::ThreeWay => RESULT_SCOPE,
            _ => UNIFIED_SCOPE,
        }
    }

    /// Whether text is selected, or a press on the code is being dragged.
    /// Rows show no cursor or hover tint then, so the selection is the one
    /// shade on screen.
    pub(crate) fn selecting_text(&self) -> bool {
        self.text_selection.has_selection() || self.text_selection.is_dragging()
    }

    /// The rows the selected text spans, and the side it is on in the
    /// side-by-side view. `None` with no text selected.
    pub(crate) fn text_selection_rows(&self) -> Option<(Range<usize>, Option<Side>)> {
        if !self.text_selection.has_selection() {
            return None;
        }
        let (start, end) = self.text_selection.range()?;
        let rows = rows_spanned(start, end, self.row_count());
        (!rows.is_empty()).then(|| (rows, side_of_scope(self.row_set(), start.key.scope)))
    }

    /// Clear the text selection, or else the row selection. Returns whether
    /// there was one to clear, so Escape can go on to close something else.
    pub fn clear_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if self.context_menu.take().is_some() {
            cx.notify();
            return true;
        }
        if self.text_selection.has_selection() {
            self.text_selection.clear();
            cx.notify();
            return true;
        }
        if self.selected_lines.is_some() {
            self.selected_lines = None;
            self.selection_anchor = None;
            cx.notify();
            return true;
        }
        false
    }

    /// Grow the text selection by `step` from where it ends, or start one at
    /// the cursor's row.
    pub fn extend_text_selection(&mut self, step: SelectionStep, cx: &mut Context<Self>) {
        let Some(rows) = self.source_rows() else {
            return;
        };
        let row_count = rows.len();
        if row_count == 0 {
            return;
        }
        let scope = self.current_text_scope();
        let text = |row: usize| rows.display_text(scope, row);
        let (anchor, head) = match self.text_selection.anchor_and_head() {
            Some((anchor, head)) if anchor != TextPoint::START && anchor != TextPoint::END => {
                let clamp = |point: TextPoint| {
                    let row = (point.key.index as usize).min(row_count - 1);
                    let len = text(row).map_or(0, |text| text.len());
                    TextPoint::new(TextKey::new(scope, row as u32), point.offset.min(len))
                };
                (clamp(anchor), clamp(head))
            }
            _ => {
                let row = self
                    .highlighted_row
                    .unwrap_or_else(|| self.first_visible_row(cx))
                    .min(row_count - 1);
                // From the start of the cursor's line going forward, from its
                // end going back.
                let offset = match step {
                    SelectionStep::Left | SelectionStep::Up | SelectionStep::WordLeft => {
                        text(row).map_or(0, |text| text.len())
                    }
                    _ => 0,
                };
                let point = TextPoint::new(TextKey::new(scope, row as u32), offset);
                (point, point)
            }
        };
        let head = step_head(head, step, row_count, text);
        self.selected_lines = None;
        self.selection_anchor = None;
        self.text_selection.set(anchor, head);
        let row = head.key.index as usize;
        self.highlighted_row = Some(row);
        self.scroll_row_into_view(row, ScrollStrategy::Nearest, cx);
        self.sync_text_source();
        cx.notify();
    }

    /// The rows the copy commands act on: the selection, or else the
    /// cursor's hunk.
    fn copy_rows(&self) -> Option<(Range<usize>, Option<Side>)> {
        if let Some(rows) = self.action_rows() {
            return Some(rows);
        }
        let hunk = self.current_hunk_index()?;
        let start = (0..self.row_count()).find(|&row| self.hunk_of_header(row) == Some(hunk))?;
        let end = (start + 1..self.row_count())
            .find(|&row| self.hunk_of_header(row).is_some())
            .unwrap_or(self.row_count());
        Some((start..end, None))
    }

    /// The hunk whose header is row `row`, in the diff layouts.
    pub(crate) fn hunk_of_header(&self, row: usize) -> Option<usize> {
        match self.row_set() {
            RowSet::Unified => match self.display_rows.get(row)? {
                DisplayRow::HunkHeader { hunk_index, .. } => Some(*hunk_index),
                _ => None,
            },
            RowSet::Split => match self.sbs_rows.get(row)? {
                SideBySideRow::HunkHeader { hunk_index, .. } => Some(*hunk_index),
                _ => None,
            },
            _ => None,
        }
    }

    /// The text `kind` copies, or `None` when there is nothing for it.
    pub(crate) fn text_to_copy(&self, kind: CopyKind) -> Option<String> {
        if kind == CopyKind::Selection {
            return self.selected_code_text();
        }
        let (rows, side) = self.copy_rows()?;
        if self.row_set() == RowSet::File {
            return (kind == CopyKind::WithLineNumbers)
                .then(|| copy::file_rows_numbered(&self.file.rows, rows));
        }
        let diff = self.diff.as_deref()?;
        let picked = match self.row_set() {
            RowSet::Unified => copy::picked_unified(&self.display_rows, rows),
            RowSet::Split => copy::picked_split(&self.sbs_rows, rows, side),
            _ => return None,
        };
        if picked.is_empty() {
            return None;
        }
        let text = match kind {
            CopyKind::Patch => copy::patch(diff, &picked),
            CopyKind::NewLines => copy::one_side(diff, &picked, Side::New),
            CopyKind::OldLines => copy::one_side(diff, &picked, Side::Old),
            CopyKind::WithLineNumbers => copy::numbered(diff, &picked),
            CopyKind::Selection => return None,
        };
        (!text.is_empty()).then_some(text)
    }

    /// Copy what `kind` names to the clipboard. The plain copy is the same
    /// as the copy key: the selected text, or else the selected rows.
    pub fn copy_as(&mut self, kind: CopyKind, cx: &mut Context<Self>) {
        self.context_menu = None;
        if kind == CopyKind::Selection {
            self.copy_selection(cx);
        } else if let Some(text) = self.text_to_copy(kind) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    /// Open the context menu at `position`. A press outside the selection
    /// ends it and moves the cursor to the row pressed first, so the menu acts
    /// on that.
    pub(crate) fn deploy_context_menu(
        &mut self,
        position: Point<Pixels>,
        row: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = row {
            let inside = self
                .action_rows()
                .is_some_and(|(rows, _)| rows.contains(&row));
            if !inside {
                self.selected_lines = None;
                self.selection_anchor = None;
                self.text_selection.clear();
                self.highlighted_row = Some(row);
            }
        }
        self.context_menu = Some(position);
        cx.notify();
    }

    /// The open context menu, at the point it was opened.
    pub(crate) fn render_context_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let position = self.context_menu?;
        let in_diff = matches!(self.row_set(), RowSet::Unified | RowSet::Split);
        let has_rows = self.copy_rows().is_some();
        let item = |label: SharedString, kind: CopyKind, enabled: bool, cx: &mut Context<Self>| {
            let view = cx.weak_entity();
            ContextMenuItem::new(label).disabled(!enabled).on_click(
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    view.update(cx, |this, cx| this.copy_as(kind, cx)).ok();
                },
            )
        };
        let can_copy = self.text_selection.has_selection() || self.selected_lines.is_some();
        let mut menu = ContextMenu::new();
        if in_diff && !self.operations().is_empty() {
            // First what the hunk's own buttons do, over all that is selected.
            let target = self.selection_to_act_on();
            let blocked = target.is_none() || self.content_options.ignores_whitespace();
            for &operation in self.operations() {
                let label = match &target {
                    Some(selection) => operation.selection_label(selection),
                    None => operation.hunk_button_label(),
                };
                let view = cx.weak_entity();
                menu = menu.item(
                    ContextMenuItem::new(label)
                        .shortcut(operation.key())
                        .destructive(operation.removes_changes())
                        .disabled(blocked)
                        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            view.update(cx, |this, cx| {
                                this.context_menu = None;
                                this.request_on_selection(operation, cx);
                                cx.notify();
                            })
                            .ok();
                        }),
                );
            }
            menu = menu.separator();
        }
        let menu = menu
            .item(
                item(t!("diff.menu.copy"), CopyKind::Selection, can_copy, cx).shortcut(
                    if cfg!(target_os = "macos") {
                        "cmd-c"
                    } else {
                        "ctrl-c"
                    },
                ),
            )
            .separator()
            .item(item(
                t!("diff.menu.copy_patch"),
                CopyKind::Patch,
                in_diff && has_rows,
                cx,
            ))
            .item(item(
                t!("diff.menu.copy_new"),
                CopyKind::NewLines,
                in_diff && has_rows,
                cx,
            ))
            .item(item(
                t!("diff.menu.copy_old"),
                CopyKind::OldLines,
                in_diff && has_rows,
                cx,
            ))
            .item(item(
                t!("diff.menu.copy_numbered"),
                CopyKind::WithLineNumbers,
                has_rows,
                cx,
            ));
        let view = cx.weak_entity();
        Some(
            deferred(
                anchored()
                    .position(position)
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        div()
                            .on_mouse_down_out(
                                move |_: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                                    view.update(cx, |this, cx| {
                                        this.context_menu = None;
                                        cx.notify();
                                    })
                                    .ok();
                                },
                            )
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(menu),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines<'a>(texts: &'a [&'static str]) -> impl Fn(usize) -> Option<SharedString> + 'a {
        move |row| texts.get(row).map(|text| SharedString::from(*text))
    }

    fn at(row: u32, offset: usize) -> TextPoint {
        TextPoint::new(TextKey::new(0, row), offset)
    }

    #[test]
    fn stepping_right_crosses_into_the_next_line() {
        let text = ["ab", "cd"];
        assert_eq!(
            step_head(at(0, 1), SelectionStep::Right, 2, lines(&text)),
            at(0, 2)
        );
        assert_eq!(
            step_head(at(0, 2), SelectionStep::Right, 2, lines(&text)),
            at(1, 0)
        );
        assert_eq!(
            step_head(at(1, 2), SelectionStep::Right, 2, lines(&text)),
            at(1, 2)
        );
        assert_eq!(
            step_head(at(1, 0), SelectionStep::Left, 2, lines(&text)),
            at(0, 2)
        );
    }

    #[test]
    fn stepping_up_and_down_skips_rows_without_text() {
        // Row 1 is a hunk header, which has no text.
        let text = |row: usize| match row {
            0 => Some(SharedString::from("first line")),
            2 => Some(SharedString::from("next")),
            _ => None,
        };
        assert_eq!(step_head(at(0, 6), SelectionStep::Down, 3, text), at(2, 4));
        assert_eq!(step_head(at(2, 3), SelectionStep::Up, 3, text), at(0, 3));
        assert_eq!(step_head(at(2, 3), SelectionStep::Down, 3, text), at(2, 4));
    }

    #[test]
    fn stepping_by_word() {
        let text = ["let value = 1;"];
        assert_eq!(
            step_head(at(0, 0), SelectionStep::WordRight, 1, lines(&text)),
            at(0, 3)
        );
        assert_eq!(
            step_head(at(0, 9), SelectionStep::WordLeft, 1, lines(&text)),
            at(0, 4)
        );
    }

    #[test]
    fn a_selection_spans_the_rows_between_its_ends() {
        assert_eq!(rows_spanned(at(2, 0), at(5, 3), 10), 2..6);
        // Select All runs past the last row.
        assert_eq!(
            rows_spanned(
                at(0, 0),
                TextPoint::new(TextKey::new(0, u32::MAX), usize::MAX),
                10
            ),
            0..10
        );
    }

    #[test]
    fn a_split_selection_is_on_the_side_of_its_scope() {
        assert_eq!(side_of_scope(RowSet::Split, OLD_SCOPE), Some(Side::Old));
        assert_eq!(side_of_scope(RowSet::Split, NEW_SCOPE), Some(Side::New));
        assert_eq!(side_of_scope(RowSet::Unified, UNIFIED_SCOPE), None);
    }

    fn unified_rows(texts: &[&str]) -> SourceRows {
        SourceRows::Unified(Arc::new(
            texts
                .iter()
                .enumerate()
                .map(|(ix, text)| DisplayRow::Line {
                    old_num: None,
                    new_num: Some(ix + 1),
                    styled: StyledLine::plain(text.to_string()),
                    kind: crate::DisplayLineKind::Addition,
                })
                .collect(),
        ))
    }

    fn copied(source: &DiffText, start: TextPoint, end: TextPoint) -> Option<String> {
        rgitui_ui::selectable_text::text_between(source, start, end)
    }

    fn whole_scope(scope: u64) -> (TextPoint, TextPoint) {
        (
            TextPoint::new(TextKey::new(scope, 0), 0),
            TextPoint::new(TextKey::new(scope, u32::MAX), usize::MAX),
        )
    }

    #[test]
    fn a_copy_takes_lines_that_were_never_drawn() {
        let source = DiffText {
            rows: unified_rows(&["one", "two", "three", "four"]),
            diff: None,
        };
        assert_eq!(
            copied(&source, at(0, 1), at(3, 2)).as_deref(),
            Some("ne\ntwo\nthree\nfo")
        );
    }

    #[test]
    fn a_cut_short_line_is_copied_whole_from_the_diff() {
        let long = "x".repeat(crate::styled::MAX_LINE_BYTES * 2);
        let diff = FileDiff {
            path: "min.js".into(),
            old_path: None,
            hunks: vec![rgitui_git::DiffHunk {
                old_start: 1,
                old_lines: 0,
                new_start: 1,
                new_lines: 1,
                header: "@@ -0,0 +1 @@".to_string(),
                lines: vec![rgitui_git::DiffLine::Addition(format!("{long}\n"))],
            }],
            additions: 1,
            deletions: 0,
            kind: rgitui_git::FileChangeKind::Added,
            against_first_parent: false,
        };
        let styled =
            StyledLine::plain_clipped(&long, || crate::styled::FullLine::Diff { hunk: 0, line: 0 });
        let source = DiffText {
            rows: SourceRows::Unified(Arc::new(vec![DisplayRow::Line {
                old_num: None,
                new_num: Some(1),
                styled,
                kind: crate::DisplayLineKind::Addition,
            }])),
            diff: Some(Arc::new(diff)),
        };
        // Two characters of the drawn part are selected.
        assert_eq!(copied(&source, at(0, 3), at(0, 5)), Some(long));
    }

    #[test]
    fn pieces_of_a_line_shown_whole_join_it_without_a_break() {
        let rows = SourceRows::Unified(Arc::new(vec![
            DisplayRow::Line {
                old_num: None,
                new_num: Some(1),
                styled: StyledLine::plain("abc"),
                kind: crate::DisplayLineKind::Addition,
            },
            DisplayRow::Continuation {
                text: "def".into(),
                kind: crate::DisplayLineKind::Addition,
                chunk: 0,
            },
        ]));
        let source = DiffText { rows, diff: None };
        // From inside the piece alone, the piece is the text.
        assert_eq!(copied(&source, at(1, 1), at(1, 3)).as_deref(), Some("ef"));
        // With its line selected, the line stands for itself and its pieces.
        assert_eq!(copied(&source, at(0, 0), at(1, 3)).as_deref(), Some("abc"));
    }

    #[test]
    fn a_split_selection_copies_one_side_only() {
        let rows = SourceRows::Split(Arc::new(vec![
            SideBySideRow::Pair {
                left_num: Some(1),
                left_styled: StyledLine::plain("old"),
                left_kind: SideBySideLineKind::Deletion,
                right_num: Some(1),
                right_styled: StyledLine::plain("new"),
                right_kind: SideBySideLineKind::Addition,
            },
            SideBySideRow::Pair {
                left_num: None,
                left_styled: StyledLine::plain(""),
                left_kind: SideBySideLineKind::Empty,
                right_num: Some(2),
                right_styled: StyledLine::plain("added"),
                right_kind: SideBySideLineKind::Addition,
            },
        ]));
        let source = DiffText { rows, diff: None };
        let (start, end) = whole_scope(OLD_SCOPE);
        assert_eq!(copied(&source, start, end).as_deref(), Some("old"));
        let (start, end) = whole_scope(NEW_SCOPE);
        assert_eq!(copied(&source, start, end).as_deref(), Some("new\nadded"));
    }
}
