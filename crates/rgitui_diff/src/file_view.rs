//! The whole file at the revision on screen, with the lines the change touched
//! marked in the gutter.
//!
//! The rows are the file's lines, one each, so a row's index is its line
//! number less one. They are virtualised by the same lists the diff uses and
//! share its cursor, selection and copy; only what a row draws differs.

use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, list, px, uniform_list, AnyElement, App, Context, ElementId, ListHorizontalSizingBehavior,
    ListSizingBehavior, SharedString, Window,
};
use rgitui_git::{DiffLine, FileDiff};
use rgitui_theme::{ActiveTheme, StyledExt};
use rgitui_ui::{EstimatedListScroll, Scrollbar, TextKey};

use crate::highlight::{DocumentHighlighter, SyntaxStyle};
use crate::look::TextLook;
use crate::row_view::{row_height, UNIFIED_SCOPE};
use crate::styled::{clip, FullLine, Palette, PaletteBuilder, StyledLine};
use crate::{row_background, DiffViewer};

/// Text past this size is shown without syntax colours: highlighting is
/// sequential from the first line, so its cost has no bound but the file's.
pub(crate) const MAX_HIGHLIGHT_BYTES: usize = 2 * 1024 * 1024;

/// How a line of the file relates to the other side of the change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum LineChange {
    #[default]
    Unchanged,
    /// New in this version.
    Added,
    /// Replaces lines the other version had.
    Modified,
    /// Part of a file the change deleted; the rows are its last version.
    Removed,
}

/// What the gutter says about one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct LineMark {
    pub change: LineChange,
    /// The change removed lines directly above this one.
    pub removed_above: bool,
    /// The change removed lines after this one, at the end of the file.
    pub removed_below: bool,
}

impl LineMark {
    fn is_marked(self) -> bool {
        self.change != LineChange::Unchanged || self.removed_above || self.removed_below
    }
}

/// One line of the file.
#[derive(Clone)]
pub(crate) struct FileRow {
    /// The line number as drawn, built once so a frame allocates nothing for it.
    pub number: SharedString,
    pub styled: StyledLine,
    pub mark: LineMark,
}

/// A file's rows and what the viewer needs to move through them.
#[derive(Clone, Default)]
pub(crate) struct FileRows {
    pub rows: Arc<Vec<FileRow>>,
    /// The styles the rows' colour runs index.
    pub palette: Palette,
    /// The first row of each run of marked lines, ascending: what the
    /// next/previous-change keys step through.
    pub change_starts: Arc<Vec<usize>>,
    /// Seeds the horizontal scroll range, as for the diff.
    pub longest_row_ix: usize,
    /// The file ends without a newline.
    pub missing_final_newline: bool,
}

impl FileRows {
    /// The index into `change_starts` of the run the cursor is in or has just
    /// passed.
    pub fn change_index_at(&self, row: usize) -> Option<usize> {
        match self.change_starts.binary_search(&row) {
            Ok(index) => Some(index),
            Err(0) => None,
            Err(index) => Some(index - 1),
        }
    }
}

/// The gutter marks for a file of `line_count` lines whose change from the
/// other side is `diff`, read on the new side.
///
/// A run of removed and added lines together marks its added lines as
/// modified; added lines alone are added; removed lines alone leave a mark on
/// the line they sat above (or under the last line, at the end of the file).
pub(crate) fn line_marks(diff: &FileDiff, line_count: usize) -> Vec<LineMark> {
    let mut marks = vec![LineMark::default(); line_count];
    for hunk in &diff.hunks {
        // A hunk that leaves nothing on the new side starts *after* the line
        // it names, by the unified format's convention.
        let mut line = if hunk.new_lines == 0 {
            hunk.new_start as usize + 1
        } else {
            hunk.new_start as usize
        };
        let mut removed = 0usize;
        let mut added: Range<usize> = line..line;
        let mut flush = |removed: &mut usize, added: &mut Range<usize>, next: usize| {
            if added.start == added.end {
                if *removed > 0 {
                    // 1-based `next` is the line the removed ones sat above.
                    if next >= 1 && next <= line_count {
                        marks[next - 1].removed_above = true;
                    } else if let Some(last) = marks.last_mut() {
                        last.removed_below = true;
                    }
                }
            } else {
                let change = if *removed > 0 {
                    LineChange::Modified
                } else {
                    LineChange::Added
                };
                for number in added.clone() {
                    if let Some(mark) = number.checked_sub(1).and_then(|ix| marks.get_mut(ix)) {
                        mark.change = change;
                    }
                }
            }
            *removed = 0;
            *added = next..next;
        };
        for diff_line in &hunk.lines {
            match diff_line {
                DiffLine::Context(_) => {
                    flush(&mut removed, &mut added, line);
                    line += 1;
                    added = line..line;
                }
                DiffLine::Deletion(_) => removed += 1,
                DiffLine::Addition(_) => {
                    if added.start == added.end {
                        added = line..line;
                    }
                    line += 1;
                    added.end = line;
                }
                DiffLine::NoNewline => {}
            }
        }
        flush(&mut removed, &mut added, line);
    }
    marks
}

/// The first row of each run of marked rows.
pub(crate) fn change_starts(marks: &[LineMark]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut in_run = false;
    for (row, mark) in marks.iter().enumerate() {
        let changed = mark.change != LineChange::Unchanged;
        // A removal mark above a line begins a run of its own even when the
        // line before was changed too: it is a different edit.
        if mark.is_marked() && (!in_run || (mark.removed_above && !changed)) {
            starts.push(row);
        }
        in_run = changed;
    }
    starts
}

/// Where each display line of `text` lies in it: split on `\n`, with a
/// trailing `\r` left out.
pub(crate) fn display_line_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (newline, _) in text.match_indices('\n') {
        let end = if text[start..newline].ends_with('\r') {
            newline - 1
        } else {
            newline
        };
        ranges.push(start..end);
        start = newline + 1;
    }
    // The piece after a final newline is not a line.
    if start < text.len() {
        let end = if text.ends_with('\r') {
            text.len() - 1
        } else {
            text.len()
        };
        ranges.push(start..end);
    }
    ranges
}

/// Builds a file's rows in steps, so a long file is on screen at once and its
/// colours follow.
///
/// The rows start as plain text, complete from the first step. Each
/// [`Self::advance`] colours the next stretch of lines, in order, because the
/// parser's state at a line depends on every line above it. The work is meant
/// for a background thread; [`Self::snapshot`] is what goes to the view.
pub(crate) struct FileRowsBuilder {
    text: String,
    /// Where each line lies in `text`, found once rather than on every step.
    lines: Vec<Range<usize>>,
    /// `None` when the file has no grammar or is too large to colour.
    document: Option<DocumentHighlighter>,
    /// The colours `document` colours in.
    syntax: Arc<SyntaxStyle>,
    look: TextLook,
    palette: PaletteBuilder,
    rows: Vec<FileRow>,
    /// The next line to colour.
    next: usize,
    change_starts: Arc<Vec<usize>>,
    longest_row_ix: usize,
}

impl FileRowsBuilder {
    /// Plain rows for one version of a file. `old_side` is the version a
    /// deletion removed, every line of which is marked removed.
    pub fn new(
        bytes: &[u8],
        diff: &FileDiff,
        path: &str,
        syntax: Arc<SyntaxStyle>,
        look: TextLook,
        old_side: bool,
    ) -> Self {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let lines = display_line_ranges(&text);
        let marks = if old_side {
            removed_marks(lines.len())
        } else {
            line_marks(diff, lines.len())
        };
        // Measured as drawn, so a cut-short line counts only its drawn part.
        let longest_row_ix = lines
            .iter()
            .enumerate()
            .max_by_key(|(_, line)| line.len().min(crate::styled::MAX_LINE_BYTES))
            .map(|(ix, _)| ix)
            .unwrap_or(0);
        let mut palette = PaletteBuilder::default();
        let rows = lines
            .iter()
            .zip(&marks)
            .enumerate()
            .map(|(ix, (range, mark))| {
                let line = &text[range.clone()];
                FileRow {
                    number: (ix + 1).to_string().into(),
                    styled: StyledLine::plain_clipped(line, || FullLine::Text {
                        id: ix as u32,
                        text: line.into(),
                    })
                    .with_look(&look, &mut palette),
                    mark: *mark,
                }
            })
            .collect();
        let document = if text.len() > MAX_HIGHLIGHT_BYTES {
            None
        } else {
            DocumentHighlighter::for_path(path, &syntax.highlighter())
        };
        Self {
            change_starts: Arc::new(change_starts(&marks)),
            document,
            syntax,
            look,
            palette,
            rows,
            lines,
            next: 0,
            longest_row_ix,
            text,
        }
    }

    /// Whether every line that will be coloured has been.
    pub fn is_done(&self) -> bool {
        self.document.is_none() || self.next >= self.rows.len()
    }

    /// Colour up to `lines` more lines.
    pub fn advance(&mut self, lines: usize) {
        let Some(document) = self.document.as_mut() else {
            return;
        };
        // Made once a step: building one sorts the theme's selectors.
        let highlighter = self.syntax.highlighter();
        let end = self.next.saturating_add(lines).min(self.rows.len());
        for ix in self.next..end {
            let line = &self.text[self.lines[ix].clone()];
            let (shown, hidden) = clip(line);
            if hidden > 0 {
                // Too long to shape, so too long to parse.
                document.skip_line(&highlighter);
            } else {
                let highlights = document.line(shown, &highlighter);
                self.rows[ix]
                    .styled
                    .set_highlights(&highlights, &self.look, &mut self.palette);
            }
        }
        self.next = end;
    }

    /// The rows as they stand. Rows share their text and colours with the
    /// builder, so a snapshot copies handles rather than lines.
    pub fn snapshot(&self) -> FileRows {
        FileRows {
            rows: Arc::new(self.rows.clone()),
            palette: self.palette.finish(),
            change_starts: Arc::clone(&self.change_starts),
            longest_row_ix: self.longest_row_ix,
            missing_final_newline: !self.text.is_empty() && !self.text.ends_with('\n'),
        }
    }
}

/// Marks for a file shown from its old side because the change deleted it.
pub(crate) fn removed_marks(line_count: usize) -> Vec<LineMark> {
    vec![
        LineMark {
            change: LineChange::Removed,
            ..LineMark::default()
        };
        line_count
    ]
}

/// The width of a line-number column whose largest number is `largest`: four
/// digits at least, so most files share one width, and more when needed.
/// `code_scale` is the code font size over the default, which the digits
/// grow by.
pub(crate) fn number_column_width(code_scale: f32, largest: usize) -> f32 {
    let digits = largest.max(1).to_string().len().max(4);
    // Lilex at 12px advances 7.2px a digit.
    (digits as f32 * 7.2 + 15.0) * code_scale
}

impl DiffViewer {
    /// The virtualised list of the file's rows with its scrollbars: the body
    /// of the pane in the whole-file view.
    pub(crate) fn render_file_rows(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.colors();
        let editor_bg = colors.editor_background;
        let text_color = colors.text;
        let border_variant = colors.border_variant;
        let line_number_color = colors.text_placeholder;
        let tint =
            |color: gpui::Hsla, alpha: f32| editor_bg.blend(gpui::Hsla { a: alpha, ..color });
        let gutter_bg = tint(text_color, 0.04);
        let added_bar = colors.vc_added;
        let modified_bar = colors.vc_modified;
        let removed_bar = colors.vc_deleted;
        let added_bg = tint(colors.vc_added, 0.07);
        let modified_bg = tint(colors.vc_modified, 0.07);
        let removed_bg = tint(colors.vc_deleted, 0.07);
        let highlight_bg = gpui::Hsla {
            a: 0.10,
            ..colors.text_accent
        };
        let selection_bg = gpui::Hsla {
            a: 0.15,
            ..colors.text_accent
        };
        let row_hover_bg = gpui::Hsla {
            a: 0.04,
            ..text_color
        };

        let settings = cx.global::<rgitui_settings::SettingsState>().settings();
        let wrap_enabled = settings.diff.wrap_lines;
        let show_numbers = settings.diff.show_line_numbers;
        let code_scale = cx.typography().code_scale();
        let row_height = row_height(code_scale, window.rem_size(), settings.compactness);

        let rows = Arc::clone(&self.file.rows);
        let palette = Arc::clone(&self.file.palette);
        let row_count = rows.len();
        let longest_row_ix = self.file.longest_row_ix;
        // Without numbers the gutter keeps room for the change bar and for a
        // press that selects the row.
        let number_width = if show_numbers {
            number_column_width(code_scale, row_count)
        } else {
            16. * code_scale
        };
        let highlighted_row = self.highlighted_row;
        let selected_lines = self.selected_lines.clone();
        let selecting_text = self.selecting_text();
        self.prepare_text_selection(cx);
        let painter = self.row_painter(window, cx);

        if let Some(top) = self.pending_scroll_top.take() {
            let target = top.min(row_count.saturating_sub(1));
            self.scroll_row_into_view(target, gpui::ScrollStrategy::Top, cx);
        }

        let build_rows = move |range: Range<usize>,
                               window: &mut Window,
                               _cx: &mut App|
              -> Vec<AnyElement> {
            range
                .map(|i| {
                    let row = &rows[i];
                    let (line_bg, bar) = match row.mark.change {
                        LineChange::Unchanged => (editor_bg, None),
                        LineChange::Added => (added_bg, Some(added_bar)),
                        LineChange::Modified => (modified_bg, Some(modified_bar)),
                        LineChange::Removed => (removed_bg, Some(removed_bar)),
                    };
                    // While text is selected the selection is the only tint.
                    let is_cursor = highlighted_row == Some(i) && !selecting_text;
                    let is_selected = selected_lines
                        .as_ref()
                        .is_some_and(|selection| selection.contains(&i));
                    let background =
                        row_background(line_bg, is_selected, is_cursor, selection_bg, highlight_bg);
                    let hover_bg = background.blend(row_hover_bg);

                    // The gutter selects whole rows; the code selects text.
                    let gutter = div()
                        .relative()
                        .flex_shrink_0()
                        .w(px(number_width))
                        .bg(gutter_bg)
                        .border_r_1()
                        .border_color(border_variant)
                        .text_size(painter.code_font_size)
                        .font(painter.code_font.clone())
                        .text_color(if is_cursor {
                            text_color
                        } else {
                            line_number_color
                        })
                        .child(
                            div()
                                .h(px(row_height))
                                .flex()
                                .items_center()
                                .justify_end()
                                .pr(px(8.))
                                .when(show_numbers, |cell| cell.child(row.number.clone())),
                        )
                        // The change bar sits on the gutter's inner edge, where
                        // an editor puts it.
                        .when_some(bar, |gutter, bar| {
                            gutter.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .right_0()
                                    .w(px(3.))
                                    .bg(bar),
                            )
                        })
                        .when(row.mark.removed_above, |gutter| {
                            gutter.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .right_0()
                                    .w(px(10.))
                                    .h(px(2.))
                                    .bg(removed_bar),
                            )
                        })
                        .when(row.mark.removed_below, |gutter| {
                            gutter.child(
                                div()
                                    .absolute()
                                    .bottom_0()
                                    .right_0()
                                    .w(px(10.))
                                    .h(px(2.))
                                    .bg(removed_bar),
                            )
                        });

                    // The file's rows are its lines, one each, so a cut-short
                    // line says how much is not drawn but is not expanded in
                    // place; a copy of the row still takes the whole line.
                    let note = Self::render_long_line_note(
                        ElementId::NamedInteger("file-long-line".into(), i as u64),
                        &row.styled,
                        false,
                        None,
                    );
                    let code = painter.code(
                        TextKey::new(UNIFIED_SCOPE, i as u32),
                        &row.styled,
                        &palette,
                        text_color,
                        window,
                    );
                    let content = div()
                        .flex_1()
                        .min_w_0()
                        .pl(px(10.))
                        .text_size(painter.code_font_size)
                        .font(painter.code_font.clone())
                        .text_color(text_color);
                    let content = if wrap_enabled {
                        content
                            .child(code)
                            .children(note.map(|note| div().flex().ml(px(8.)).child(note)))
                    } else {
                        content
                            .h_flex()
                            .h_full()
                            .pr(px(12.))
                            .child(code)
                            .children(note.map(|note| painter.pinned_note(note)))
                    };

                    let row_div = painter.with_context_menu(
                        div()
                            .id(ElementId::NamedInteger("file-line".into(), i as u64))
                            .relative()
                            .w_full()
                            .flex()
                            .flex_row()
                            .bg(background)
                            .when(!selecting_text, |row| {
                                row.hover(move |style| style.bg(hover_bg))
                            }),
                        i,
                    );
                    let row_div = if wrap_enabled {
                        row_div.flex_shrink_0().min_h(px(row_height))
                    } else {
                        row_div.h(px(row_height))
                    };
                    row_div
                        .child(painter.gutter(gutter, i))
                        .child(content)
                        .into_any_element()
                })
                .collect()
        };

        let rows_list: AnyElement = if wrap_enabled {
            let list_body = list(self.file_list_state.clone(), move |ix, window, cx| {
                build_rows(ix..ix + 1, window, cx)
                    .into_iter()
                    .next()
                    .expect("build_rows returns exactly one row")
            })
            .with_sizing_behavior(ListSizingBehavior::Auto)
            .flex_grow(1.0);
            div()
                .id("file-lines-wrap")
                .v_flex()
                .flex_grow(1.0)
                .min_h(px(0.))
                .min_w_0()
                .overflow_x_hidden()
                .child(list_body)
                .into_any_element()
        } else {
            uniform_list("file-lines", row_count, build_rows)
                .with_sizing_behavior(ListSizingBehavior::Auto)
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .with_width_from_item(Some(longest_row_ix))
                .flex_grow(1.0)
                .track_scroll(&self.file_scroll_handle)
                .into_any_element()
        };

        let vscroll: AnyElement = if wrap_enabled {
            Scrollbar::vertical(
                "file-vscroll",
                EstimatedListScroll::new(self.file_list_state.clone(), row_count, px(row_height)),
            )
            .overlay()
            .into_any_element()
        } else {
            Scrollbar::vertical(
                "file-vscroll",
                self.file_scroll_handle.0.borrow().base_handle.clone(),
            )
            .overlay()
            .into_any_element()
        };

        let list_row = div()
            .flex_grow(1.0)
            .h_flex()
            .items_stretch()
            .min_h(px(0.))
            .child(
                div()
                    .relative()
                    .flex_grow(1.0)
                    .min_w_0()
                    .v_flex()
                    .child(self.text_selection.tracker())
                    .child(rows_list)
                    .child(vscroll),
            );
        let mut body = div().v_flex().flex_grow(1.0).min_h(px(0.)).child(list_row);
        if !wrap_enabled {
            let handle = self.file_scroll_handle.0.borrow().base_handle.clone();
            if crate::overflows_sideways(&handle) {
                body = body.child(Scrollbar::horizontal("file-hscroll", handle));
            }
        }
        body.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::styled::MAX_LINE_BYTES;
    use rgitui_git::{DiffHunk, FileChangeKind};
    use std::path::PathBuf;

    fn hunk(new_start: u32, new_lines: u32, lines: Vec<DiffLine>) -> DiffHunk {
        DiffHunk {
            old_start: new_start,
            old_lines: 0,
            new_start,
            new_lines,
            header: String::new(),
            lines,
        }
    }

    fn diff(hunks: Vec<DiffHunk>) -> FileDiff {
        FileDiff {
            path: PathBuf::from("a.rs"),
            old_path: None,
            hunks,
            additions: 0,
            deletions: 0,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        }
    }

    fn context() -> DiffLine {
        DiffLine::Context(String::new())
    }
    fn added() -> DiffLine {
        DiffLine::Addition(String::new())
    }
    fn removed() -> DiffLine {
        DiffLine::Deletion(String::new())
    }

    /// The finished rows of `text` as the file at `path`, with no changes.
    fn rows_of(text: &str, path: &str) -> FileRows {
        let mut builder = FileRowsBuilder::new(
            text.as_bytes(),
            &diff(Vec::new()),
            path,
            crate::options::RowStyle::for_tests().syntax,
            TextLook::default(),
            false,
        );
        builder.advance(usize::MAX);
        builder.snapshot()
    }

    fn changes(marks: &[LineMark]) -> Vec<LineChange> {
        marks.iter().map(|mark| mark.change).collect()
    }

    #[test]
    fn added_lines_alone_are_marked_added() {
        // Lines 2..=3 of a five-line file are new.
        let marks = line_marks(
            &diff(vec![hunk(
                1,
                5,
                vec![context(), added(), added(), context(), context()],
            )]),
            5,
        );
        use LineChange::*;
        assert_eq!(
            changes(&marks),
            vec![Unchanged, Added, Added, Unchanged, Unchanged]
        );
        assert!(marks
            .iter()
            .all(|mark| !mark.removed_above && !mark.removed_below));
    }

    #[test]
    fn lines_that_replace_others_are_marked_modified() {
        let marks = line_marks(
            &diff(vec![hunk(
                10,
                4,
                vec![
                    context(),
                    removed(),
                    removed(),
                    added(),
                    context(),
                    context(),
                ],
            )]),
            20,
        );
        assert_eq!(marks[9].change, LineChange::Unchanged);
        assert_eq!(marks[10].change, LineChange::Modified);
        assert_eq!(marks[11].change, LineChange::Unchanged);
        assert!(
            !marks[11].removed_above,
            "the removal is shown by the modified line"
        );
    }

    #[test]
    fn a_pure_removal_marks_the_line_it_sat_above() {
        let marks = line_marks(
            &diff(vec![hunk(
                4,
                2,
                vec![context(), removed(), removed(), context()],
            )]),
            10,
        );
        // Line 4 is context, the removed lines sat between 4 and 5.
        assert!(marks[4].removed_above);
        assert_eq!(marks[4].change, LineChange::Unchanged);
        assert_eq!(marks.iter().filter(|mark| mark.removed_above).count(), 1);
    }

    #[test]
    fn a_removal_at_the_end_of_the_file_marks_under_the_last_line() {
        let marks = line_marks(
            &diff(vec![hunk(
                2,
                2,
                vec![context(), context(), removed(), removed()],
            )]),
            3,
        );
        assert!(marks[2].removed_below);
        assert!(!marks[2].removed_above);
    }

    #[test]
    fn a_hunk_with_no_new_lines_starts_after_the_line_it_names() {
        // `@@ -3,2 +2,0 @@`: two lines removed after line 2, no context.
        let marks = line_marks(&diff(vec![hunk(2, 0, vec![removed(), removed()])]), 5);
        assert!(marks[2].removed_above, "the mark is above line 3");
        assert_eq!(marks.iter().filter(|mark| mark.is_marked()).count(), 1);
    }

    #[test]
    fn separate_runs_in_one_hunk_are_marked_separately() {
        let marks = line_marks(
            &diff(vec![hunk(
                1,
                5,
                vec![added(), context(), removed(), added(), context(), added()],
            )]),
            5,
        );
        use LineChange::*;
        assert_eq!(
            changes(&marks),
            vec![Added, Unchanged, Modified, Unchanged, Added]
        );
    }

    #[test]
    fn marks_outside_the_file_are_ignored() {
        // A stale diff naming lines the content no longer has must not panic.
        let marks = line_marks(&diff(vec![hunk(40, 2, vec![added(), added()])]), 3);
        assert_eq!(marks.len(), 3);
        assert!(marks.iter().all(|mark| !mark.is_marked()));
        assert!(line_marks(&diff(vec![hunk(1, 0, vec![removed()])]), 0).is_empty());
    }

    #[test]
    fn each_run_of_marked_rows_is_one_change() {
        use LineChange::*;
        let mark = |change| LineMark {
            change,
            ..LineMark::default()
        };
        let removal = LineMark {
            removed_above: true,
            ..LineMark::default()
        };
        let marks = vec![
            mark(Unchanged),
            mark(Added),
            mark(Added),
            mark(Unchanged),
            removal,
            mark(Unchanged),
            mark(Modified),
            removal,
        ];
        assert_eq!(change_starts(&marks), vec![1, 4, 6, 7]);
        assert!(change_starts(&[mark(Unchanged); 4]).is_empty());
        assert_eq!(change_starts(&removed_marks(3)), vec![0]);
    }

    #[test]
    fn the_cursor_belongs_to_the_change_at_or_before_it() {
        let rows = FileRows {
            change_starts: Arc::new(vec![3, 10, 40]),
            ..FileRows::default()
        };
        assert_eq!(rows.change_index_at(0), None);
        assert_eq!(rows.change_index_at(3), Some(0));
        assert_eq!(rows.change_index_at(9), Some(0));
        assert_eq!(rows.change_index_at(10), Some(1));
        assert_eq!(rows.change_index_at(500), Some(2));
    }

    #[test]
    fn the_number_column_grows_with_the_largest_line_number() {
        assert_eq!(number_column_width(1.0, 1), number_column_width(1.0, 9_999));
        assert!(number_column_width(1.0, 10_000) > number_column_width(1.0, 9_999));
        assert!(number_column_width(1.0, 1_000_000) > number_column_width(1.0, 10_000));
    }

    #[test]
    fn text_splits_into_lines_without_their_terminators() {
        assert_eq!(display_lines("a\nb\n"), vec!["a", "b"]);
        assert_eq!(display_lines("a\r\nb"), vec!["a", "b"]);
        assert_eq!(display_lines("a\n\nb\n"), vec!["a", "", "b"]);
        assert_eq!(display_lines("\n"), vec![""]);
        assert!(display_lines("").is_empty());
    }

    #[test]
    fn rows_number_their_lines_and_note_a_missing_final_newline() {
        let rows = rows_of("one\ntwo\nthree", "a.txt");
        let numbers: Vec<&str> = rows.rows.iter().map(|row| row.number.as_ref()).collect();
        assert_eq!(numbers, vec!["1", "2", "3"]);
        assert_eq!(rows.longest_row_ix, 2);
        assert!(rows.missing_final_newline);
        assert!(!rows_of("one\n", "a.txt").missing_final_newline);
        assert!(!rows_of("", "a.txt").missing_final_newline);
    }

    #[test]
    fn an_overlong_line_is_cut_at_a_character_boundary() {
        let long = "é".repeat(MAX_LINE_BYTES);
        let rows = rows_of(&long, "a.rs");
        let styled = &rows.rows[0].styled;
        assert!(styled.text.len() <= MAX_LINE_BYTES);
        assert!(long.is_char_boundary(styled.text.len()));
        assert_eq!(styled.text.len() + styled.hidden_bytes(), long.len());
        assert!(
            styled.spans.as_slice().is_empty(),
            "a line too long to draw is not parsed"
        );
    }

    #[test]
    fn a_minified_file_draws_a_bounded_row_and_copies_its_whole_line() {
        let long = "a=1;".repeat(512 * 1024);
        let rows = rows_of(&long, "bundle.min.js");
        assert_eq!(rows.rows.len(), 1);
        assert!(rows.rows[0].styled.text.len() <= MAX_LINE_BYTES);
        assert_eq!(
            crate::copy::file_rows(&rows.rows, 0..1),
            format!("{long}\n")
        );
    }

    /// `text` as the display lines the rows are made of.
    fn display_lines(text: &str) -> Vec<&str> {
        display_line_ranges(text)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn line_ranges_skip_terminators_without_copying_the_text() {
        assert_eq!(
            display_lines("one\r\ntwo\n\nlast\r"),
            vec!["one", "two", "", "last"]
        );
    }

    #[test]
    fn highlighting_carries_state_across_lines() {
        let text = "/* open\nstill a comment */\nlet x = 1;\n";
        let rows = rows_of(text, "main.rs");
        assert_eq!(rows.rows.len(), 3);
        let colour_at_start = |row: usize| {
            rows.rows[row]
                .styled
                .spans
                .runs(&rows.palette)
                .next()
                .and_then(|(_, style)| style.color)
        };
        // The second line is only a comment because the first opened one.
        assert_eq!(colour_at_start(0), colour_at_start(1));
        assert_ne!(colour_at_start(1), colour_at_start(2));
        for row in rows.rows.iter() {
            for span in row.styled.spans.as_slice() {
                assert!(span.range().end <= row.styled.text.len());
                assert!((span.style as usize) < rows.palette.len());
            }
        }
    }

    #[test]
    fn a_path_with_no_grammar_gets_plain_rows() {
        let rows = rows_of("just text\n", "notes.unknown-ext");
        assert_eq!(rows.rows.len(), 1);
        assert!(rows.rows[0].styled.spans.as_slice().is_empty());
    }

    #[test]
    fn rows_are_complete_before_any_are_coloured_and_colour_in_order() {
        let text = "let a = 1;\n".repeat(10);
        let mut builder = FileRowsBuilder::new(
            text.as_bytes(),
            &diff(Vec::new()),
            "a.rs",
            crate::options::RowStyle::for_tests().syntax,
            TextLook::default(),
            false,
        );
        let coloured = |builder: &FileRowsBuilder| {
            builder
                .snapshot()
                .rows
                .iter()
                .filter(|row| !row.styled.spans.as_slice().is_empty())
                .count()
        };
        assert_eq!(
            builder.snapshot().rows.len(),
            10,
            "every line is there at once"
        );
        assert_eq!(coloured(&builder), 0);
        assert!(!builder.is_done());

        builder.advance(4);
        assert_eq!(coloured(&builder), 4);
        builder.advance(100);
        assert_eq!(coloured(&builder), 10);
        assert!(builder.is_done());
    }

    #[test]
    fn the_old_side_of_a_deletion_is_all_removed_lines() {
        let builder = FileRowsBuilder::new(
            b"a\nb\n",
            &diff(Vec::new()),
            "a.txt",
            crate::options::RowStyle::for_tests().syntax,
            TextLook::default(),
            true,
        );
        let rows = builder.snapshot();
        assert!(rows
            .rows
            .iter()
            .all(|row| row.mark.change == LineChange::Removed));
        assert_eq!(rows.change_starts.as_slice(), &[0]);
    }
}
