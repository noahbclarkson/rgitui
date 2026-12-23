//! Which presentation of the selected file the pane shows — its changes, the
//! whole file, a rendered document or an image — and the content behind the
//! ones that need more than the diff.

use std::path::Path;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{AnyElement, ClickEvent, Context, ScrollStrategy, SharedString, Window};
use rgitui_git::{FileVersion, FileVersions};
use rgitui_i18n::t;
use rgitui_ui::{Button, ButtonSize, ButtonStyle, EmptyState, Spinner};

use crate::content::{format_bytes, shows_old_side, ContentRequest, FileKind, ImageKind};
use crate::file_view::{FileRows, FileRowsBuilder};
use crate::{
    error_message, DiffDisplayMode, DiffViewer, DiffViewerEvent, DisplayRow, NothingToActOn,
    SideBySideRow, LOADING_INDICATOR_DELAY,
};

/// Lines coloured before a file is first shown. Most files are done within
/// this; a longer one appears with its top coloured and the rest following.
const FIRST_HIGHLIGHT_LINES: usize = 1_000;

/// Lines coloured between one update of a long file's rows and the next.
const HIGHLIGHT_BATCH_LINES: usize = 4_000;

/// What the pane shows of the selected file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContentView {
    /// The lines that changed, unified or side by side.
    #[default]
    Changes,
    /// The whole file at the revision on screen.
    File,
}

/// How the pane is drawn, derived from the view, the file's kind and the
/// rendering toggles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presentation {
    /// Diff rows, including the conflict resolver.
    Changes,
    /// The file's lines.
    File,
    /// Rendered Markdown, of the change or of the whole file per the view.
    Markdown,
    /// The picture, before and after where both exist.
    Image,
}

/// The rows the cursor, the selection and the scroll position refer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowSet {
    Unified,
    Split,
    ThreeWay,
    File,
    Markdown,
    /// The presentation has no rows: an image.
    None,
}

impl RowSet {
    /// Rows that carry hunks and lines an operation can act on.
    pub fn is_diff(self) -> bool {
        matches!(self, RowSet::Unified | RowSet::Split | RowSet::ThreeWay)
    }
}

/// The displayed file's bytes, as far as they have been asked for.
#[derive(Clone, Default)]
pub(crate) enum ContentState {
    /// No presentation has needed them yet.
    #[default]
    Unloaded,
    Loaded(Arc<FileVersions>),
    /// The repository could not be read; the message is git's.
    Failed(SharedString),
    /// The source names revisions the viewer cannot read from.
    Unavailable,
}

/// Why a version of a file cannot be shown as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextIssue {
    Missing,
    NotAFile,
    TooLarge { size: u64 },
    Binary { size: u64 },
    Empty,
}

/// The text of `version`, or why it has none to show.
pub(crate) fn text_of(version: &FileVersion) -> Result<&[u8], TextIssue> {
    match version {
        FileVersion::Missing => Err(TextIssue::Missing),
        FileVersion::NotAFile => Err(TextIssue::NotAFile),
        FileVersion::TooLarge { size } => Err(TextIssue::TooLarge { size: *size }),
        FileVersion::Loaded {
            bytes,
            binary: true,
        } => Err(TextIssue::Binary {
            size: bytes.len() as u64,
        }),
        FileVersion::Loaded { bytes, .. } if bytes.is_empty() => Err(TextIssue::Empty),
        FileVersion::Loaded { bytes, .. } => Ok(bytes),
    }
}

/// A new-side line to keep in view across a change of presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewAnchor {
    /// 1-based line number in the new version of the file.
    pub line: usize,
    /// Whether the line carried the cursor, rather than just being at the top.
    pub cursor: bool,
}

/// The unified row to show for new-side `line`: the row of that line, or of
/// the closest line the diff includes.
pub(crate) fn unified_row_for_line(rows: &[DisplayRow], line: usize) -> Option<usize> {
    crate::nearest_new_line_row(rows, line)
}

/// The side-by-side row to show for new-side `line`.
pub(crate) fn split_row_for_line(rows: &[SideBySideRow], line: usize) -> Option<usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(ix, row)| match row {
            SideBySideRow::Pair {
                right_num: Some(number),
                ..
            } => Some((ix, number.abs_diff(line))),
            _ => None,
        })
        .min_by_key(|(_, distance)| *distance)
        .map(|(ix, _)| ix)
}

/// The new-side line a unified row stands for: its own, or for a row without
/// one (a hunk header, a deleted line) the next row's that has.
pub(crate) fn line_of_unified_row(rows: &[DisplayRow], row: usize) -> Option<usize> {
    rows.get(row..)?.iter().find_map(|row| match row {
        DisplayRow::Line { new_num, .. } => *new_num,
        DisplayRow::HunkHeader { .. }
        | DisplayRow::Continuation { .. }
        | DisplayRow::NoNewline { .. } => None,
    })
}

/// The new-side line a side-by-side row stands for, as [`line_of_unified_row`].
pub(crate) fn line_of_split_row(rows: &[SideBySideRow], row: usize) -> Option<usize> {
    rows.get(row..)?.iter().find_map(|row| match row {
        SideBySideRow::Pair { right_num, .. } => *right_num,
        SideBySideRow::HunkHeader { .. }
        | SideBySideRow::Continuation { .. }
        | SideBySideRow::NoNewline { .. } => None,
    })
}

impl DiffViewer {
    /// Whether the pane shows the change or the whole file.
    pub fn view(&self) -> ContentView {
        self.view
    }

    /// How the displayed file is presented, by its name.
    pub fn file_kind(&self) -> Option<FileKind> {
        self.file_path.as_deref().map(FileKind::of)
    }

    /// Whether the displayed file is being shown rendered rather than as
    /// source: Markdown when the user asked for it, an SVG unless they asked
    /// for its source.
    pub fn is_rendered(&self) -> bool {
        match self.file_kind() {
            Some(FileKind::Markdown) => self.render_markdown && !self.reveal_as_source,
            Some(FileKind::Image(ImageKind::Svg)) => !self.svg_as_source && !self.reveal_as_source,
            Some(FileKind::Image(_)) => true,
            Some(FileKind::Text) | None => false,
        }
    }

    pub(crate) fn presentation(&self) -> Presentation {
        if self.three_way_diff.is_some() || self.display_mode == DiffDisplayMode::ThreeWay {
            return Presentation::Changes;
        }
        match self.file_kind() {
            Some(FileKind::Image(_)) if self.is_rendered() => Presentation::Image,
            Some(FileKind::Markdown) if self.is_rendered() => Presentation::Markdown,
            _ => match self.view {
                ContentView::Changes => Presentation::Changes,
                ContentView::File => Presentation::File,
            },
        }
    }

    pub(crate) fn row_set(&self) -> RowSet {
        match self.presentation() {
            Presentation::Image => RowSet::None,
            Presentation::Markdown => RowSet::Markdown,
            Presentation::File => RowSet::File,
            Presentation::Changes => match self.display_mode {
                DiffDisplayMode::Unified => RowSet::Unified,
                DiffDisplayMode::SideBySide => RowSet::Split,
                DiffDisplayMode::ThreeWay => RowSet::ThreeWay,
            },
        }
    }

    /// Switch between the change and the whole file.
    pub fn toggle_file_view(&mut self, cx: &mut Context<Self>) {
        self.set_view(
            match self.view {
                ContentView::Changes => ContentView::File,
                ContentView::File => ContentView::Changes,
            },
            cx,
        );
    }

    /// Show the change or the whole file, keeping the line the reader was on.
    pub fn set_view(&mut self, view: ContentView, cx: &mut Context<Self>) {
        // A conflict is resolved in the three-way view; it has no other.
        if self.three_way_diff.is_some() || self.display_mode == DiffDisplayMode::ThreeWay {
            return;
        }
        self.preferred_view = view;
        if self.view == view {
            return;
        }
        self.change_presentation(cx, |this| this.view = view);
    }

    /// Show Markdown rendered or as source; show an SVG as a picture or as
    /// its source.
    pub fn toggle_rendered(&mut self, cx: &mut Context<Self>) {
        if self.three_way_diff.is_some() {
            return;
        }
        let rendered = !self.is_rendered();
        match self.file_kind() {
            Some(FileKind::Markdown) => self.change_presentation(cx, |this| {
                this.reveal_as_source = false;
                this.render_markdown = rendered;
            }),
            Some(FileKind::Image(ImageKind::Svg)) => self.change_presentation(cx, |this| {
                this.reveal_as_source = false;
                this.svg_as_source = !rendered;
            }),
            _ => cx.emit(DiffViewerEvent::NothingToActOn(
                NothingToActOn::NotRenderable,
            )),
        }
    }

    /// Apply `change` to the state that decides the presentation, carrying the
    /// reader's place over to whatever rows the new presentation has.
    fn change_presentation(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Self)) {
        let anchor = self.view_anchor(cx);
        change(self);
        self.selected_lines = None;
        self.selection_anchor = None;
        self.mouse_selecting = false;
        self.file_menu_open = false;
        self.text_selection.clear();
        self.context_menu = None;
        self.highlighted_row = None;
        self.pending_scroll_top = None;
        self.pending_file_anchor = None;
        self.pending_prose_line = None;
        // The list now on screen may have been left at another row count: the
        // diff's is not resized while the whole file is up, and the rendered
        // one serves three layouts with different rows.
        self.sync_wrap_list_state();
        if self.row_set() == RowSet::Markdown {
            self.prose_list_state.scroll_to(gpui::ListOffset::default());
        }
        if let Some(anchor) = anchor {
            self.restore_anchor(anchor, cx);
        }
        self.ensure_content(cx);
        cx.notify();
    }

    /// The line to keep in view when the presentation changes: the cursor's,
    /// or without a cursor the one at the top of the pane.
    fn view_anchor(&self, cx: &Context<Self>) -> Option<ViewAnchor> {
        if self.row_count() == 0 {
            return None;
        }
        // A rendered document has no line cursor; its highlight only marks the
        // change last jumped to.
        let cursor = self.highlighted_row.is_some() && self.row_set() != RowSet::Markdown;
        let row = self
            .highlighted_row
            .filter(|_| cursor)
            .unwrap_or_else(|| self.first_visible_row(cx));
        // Nothing has been scrolled and nothing is under a cursor: the new
        // presentation starts at its own top rather than at a mapped line.
        if !cursor && row == 0 {
            return None;
        }
        let line = match self.row_set() {
            RowSet::Unified => line_of_unified_row(&self.display_rows, row),
            RowSet::Split => line_of_split_row(&self.sbs_rows, row),
            RowSet::File => Some(row + 1),
            RowSet::Markdown => self.prose_row_line(row),
            RowSet::ThreeWay | RowSet::None => None,
        }?;
        Some(ViewAnchor { line, cursor })
    }

    fn restore_anchor(&mut self, anchor: ViewAnchor, cx: &mut Context<Self>) {
        let row = match self.row_set() {
            RowSet::Unified => unified_row_for_line(&self.display_rows, anchor.line),
            RowSet::Split => split_row_for_line(&self.sbs_rows, anchor.line),
            RowSet::File => {
                // The file's rows may not exist yet; the anchor waits for them.
                self.pending_file_anchor = Some(anchor);
                self.apply_pending_file_anchor(cx);
                return;
            }
            RowSet::Markdown => {
                // Likewise for the rendered blocks.
                self.pending_prose_line = Some(anchor.line);
                self.apply_pending_prose_line();
                return;
            }
            RowSet::ThreeWay | RowSet::None => None,
        };
        let Some(row) = row else {
            return;
        };
        if anchor.cursor {
            self.highlighted_row = Some(row);
            self.scroll_row_into_view(row, ScrollStrategy::Center, cx);
        } else {
            self.pending_scroll_top = Some(row);
        }
    }

    /// Put the cursor or the top of the pane on the line a view switch or a
    /// search result asked for, once the file's rows are there.
    pub(crate) fn apply_pending_file_anchor(&mut self, cx: &mut Context<Self>) {
        if self.row_set() != RowSet::File || self.file.rows.is_empty() {
            return;
        }
        let Some(anchor) = self.pending_file_anchor.take() else {
            return;
        };
        let row = anchor.line.saturating_sub(1).min(self.file.rows.len() - 1);
        if anchor.cursor {
            self.highlighted_row = Some(row);
            self.scroll_row_into_view(row, ScrollStrategy::Center, cx);
        } else {
            self.pending_scroll_top = Some(row);
        }
        cx.notify();
    }

    /// Show the whole file with the cursor on `line` (1-based), as global
    /// search does for a match: the line may be nowhere near a change, so the
    /// diff cannot be relied on to contain it.
    ///
    /// The switch lasts for this file only; the next file opens in the view
    /// the user last chose.
    pub fn reveal_file_line(&mut self, line: usize, cx: &mut Context<Self>) {
        if self.three_way_diff.is_some() || self.file_path.is_none() {
            return;
        }
        self.view = ContentView::File;
        // A match is in the source, whatever the file's rendered form shows.
        self.reveal_as_source = true;
        // Rows built while another view was up left the file's list unsized.
        self.sync_wrap_list_state();
        self.selected_lines = None;
        self.selection_anchor = None;
        self.highlighted_row = None;
        self.pending_file_anchor = Some(ViewAnchor {
            line: line.max(1),
            cursor: true,
        });
        self.ensure_content(cx);
        self.apply_pending_file_anchor(cx);
        cx.notify();
    }

    /// Whether the current presentation needs the file's bytes.
    pub(crate) fn content_wanted(&self) -> bool {
        let Some(diff) = &self.diff else {
            return false;
        };
        if self.three_way_diff.is_some() {
            return false;
        }
        match self.presentation() {
            Presentation::File | Presentation::Markdown | Presentation::Image => true,
            // A diff with no lines is explained by what the file is.
            Presentation::Changes => diff.hunks.is_empty(),
        }
    }

    /// Ask for the file's content if the presentation needs it and it has not
    /// been asked for, then build whatever the presentation shows from it.
    pub(crate) fn ensure_content(&mut self, cx: &mut Context<Self>) {
        if !self.content_wanted() {
            return;
        }
        if matches!(self.content, ContentState::Unloaded) && !self.content_in_flight {
            self.request_content(cx);
        }
        self.prepare_presentation(cx);
    }

    fn request_content(&mut self, cx: &mut Context<Self>) {
        let (Some(path), Some(kind)) = (self.file_path.clone(), self.file_kind()) else {
            return;
        };
        let Some((old, new)) = self.source.content_revisions() else {
            self.content = ContentState::Unavailable;
            self.content_version = self.content_version.wrapping_add(1);
            return;
        };
        self.content_request = self.next_request_id();
        self.content_in_flight = true;
        self.begin_content_work(cx);
        cx.emit(DiffViewerEvent::ContentRequested(ContentRequest {
            id: self.content_request,
            path,
            old,
            new,
            max_bytes: kind.max_bytes(),
            checkout: self.source.content_checkout().map(Path::to_path_buf),
        }));
    }

    /// An id for a new content request. Never zero, which stands for "no
    /// request is wanted".
    pub(crate) fn next_request_id(&mut self) -> u64 {
        self.last_request_id = self.last_request_id.wrapping_add(1).max(1);
        self.last_request_id
    }

    /// The answer to a [`ContentRequest`]. One for a request the viewer has
    /// since moved on from is dropped.
    pub fn set_content(
        &mut self,
        request_id: u64,
        result: Result<FileVersions, String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(destination) = self.embedded_requests.remove(&request_id) {
            self.embedded_image_arrived(destination, result, cx);
            return;
        }
        if request_id != self.content_request || !self.content_in_flight {
            return;
        }
        self.content_in_flight = false;
        self.content = match result {
            Ok(versions) => ContentState::Loaded(Arc::new(versions)),
            Err(message) => ContentState::Failed(message.into()),
        };
        self.content_version = self.content_version.wrapping_add(1);
        self.prepare_presentation(cx);
        self.end_content_work_if_idle();
        cx.notify();
    }

    /// The displayed file changed: forget the old one's content, or for new
    /// content of the same file keep it on screen until its replacement is
    /// ready.
    pub(crate) fn content_source_changed(&mut self, is_refresh: bool, cx: &mut Context<Self>) {
        if is_refresh {
            // Invalidate without discarding: the rows built from the previous
            // content stay until the new content's rows replace them.
            self.content_in_flight = false;
            if self.content_wanted() {
                self.request_content(cx);
            } else {
                self.release_content(cx);
            }
            return;
        }
        self.reset_presentation(cx);
        self.ensure_content(cx);
    }

    /// The content the diff on screen was read from is the one `stamp` stands
    /// for. A file shown by its bytes is read again when that is not the one
    /// it was last known by, since its diff can be the same without them being
    /// so.
    pub fn content_stamped(&mut self, stamp: u64, cx: &mut Context<Self>) {
        let known = self.content_stamp.replace(stamp);
        if known.is_some_and(|known| known != stamp)
            && self.content_wanted()
            && !self.content_in_flight
        {
            self.request_content(cx);
        }
    }

    /// Start a newly selected file from the user's own choice of view, with
    /// nothing left over from the previous file.
    pub(crate) fn reset_presentation(&mut self, cx: &mut Context<Self>) {
        self.release_content(cx);
        self.content_stamp = None;
        self.view = self.preferred_view;
        self.reveal_as_source = false;
    }

    /// Drop everything read or built from the displayed file's content.
    pub(crate) fn release_content(&mut self, cx: &mut Context<Self>) {
        self.release_images(cx);
        self.release_prose(cx);
        // Any answer or preparation still on its way belongs to the old file.
        self.content_request = 0;
        self.content_in_flight = false;
        self.content_version = self.content_version.wrapping_add(1);
        self.content = ContentState::Unloaded;
        self.content_working = false;
        self.content_indicator_visible = false;
        self.content_preparing = false;
        self.file_generation = self.file_generation.wrapping_add(1);
        self.file = FileRows::default();
        self.file_built_from = None;
        self.file_building = None;
        self.file_issue = None;
        self.pending_file_anchor = None;
        self.file_list_state.reset(0);
    }

    /// Mark content work as under way. Its spinner appears only if the work
    /// outlasts [`LOADING_INDICATOR_DELAY`], as for a diff.
    pub(crate) fn begin_content_work(&mut self, cx: &mut Context<Self>) {
        if self.content_working {
            return;
        }
        self.content_working = true;
        self.content_indicator_visible = false;
        self.content_epoch = self.content_epoch.wrapping_add(1);
        let epoch = self.content_epoch;
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            cx.background_executor()
                .timer(LOADING_INDICATOR_DELAY)
                .await;
            this.update(cx, |this, cx| {
                if this.content_working && this.content_epoch == epoch {
                    this.content_indicator_visible = true;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn end_content_work_if_idle(&mut self) {
        if !self.content_in_flight && !self.content_preparing {
            self.content_working = false;
            self.content_indicator_visible = false;
        }
    }

    /// Build what the current presentation shows from the loaded content,
    /// unless it is already built from this content.
    pub(crate) fn prepare_presentation(&mut self, cx: &mut Context<Self>) {
        match self.presentation() {
            Presentation::File => self.prepare_file_rows(cx),
            Presentation::Image => self.prepare_images(cx),
            Presentation::Markdown => self.prepare_prose(cx),
            Presentation::Changes => {}
        }
    }

    fn prepare_file_rows(&mut self, cx: &mut Context<Self>) {
        let ContentState::Loaded(versions) = &self.content else {
            return;
        };
        let versions = Arc::clone(versions);
        let syntax = Arc::clone(&self.row_style.syntax);
        let look = self.row_style.look;
        let built_from = (self.content_version, self.row_style.key());
        if self.file_built_from == Some(built_from) || self.file_building == Some(built_from) {
            return;
        }
        let (Some(diff), Some(path)) = (self.diff.clone(), self.file_path.clone()) else {
            return;
        };
        let old_side = shows_old_side(diff.kind) || matches!(versions.new, FileVersion::Missing);
        let version = if old_side {
            &versions.old
        } else {
            &versions.new
        };
        // Bump first: rows still being built from the previous content must
        // not land on top of what is decided here.
        self.file_generation = self.file_generation.wrapping_add(1);
        let generation = self.file_generation;
        if let Err(issue) = text_of(version) {
            self.file = FileRows::default();
            self.file_issue = Some(issue);
            self.file_built_from = Some(built_from);
            self.file_building = None;
            self.file_shows_old_side = old_side;
            self.content_preparing = false;
            self.sync_wrap_list_state();
            self.end_content_work_if_idle();
            return;
        }

        self.file_building = Some(built_from);
        self.content_preparing = true;
        self.begin_content_work(cx);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            // Every line is in the first batch, with the top of the file
            // already coloured; later batches only add colour further down.
            let mut step = executor.spawn(async move {
                let version = if old_side {
                    &versions.old
                } else {
                    &versions.new
                };
                let mut builder = FileRowsBuilder::new(
                    version.bytes().unwrap_or_default(),
                    &diff,
                    &path,
                    syntax,
                    look,
                    old_side,
                );
                builder.advance(FIRST_HIGHLIGHT_LINES);
                let rows = builder.snapshot();
                (builder, rows)
            });
            let mut first_batch = true;
            loop {
                let (mut builder, rows) = step.await;
                let done = builder.is_done();
                let current = this
                    .update(cx, |this, cx| {
                        if this.file_generation != generation {
                            return false;
                        }
                        this.install_file_rows(rows, old_side, first_batch, cx);
                        if done {
                            this.file_built_from = Some(built_from);
                            this.file_building = None;
                            this.content_preparing = false;
                            this.end_content_work_if_idle();
                        }
                        true
                    })
                    .unwrap_or(false);
                if done || !current {
                    break;
                }
                first_batch = false;
                step = executor.spawn(async move {
                    builder.advance(HIGHLIGHT_BATCH_LINES);
                    let rows = builder.snapshot();
                    (builder, rows)
                });
            }
        })
        .detach();
    }

    /// Installs the rows of a build. Its first batch lists every line; the
    /// batches after it only add colour to the same lines, so they leave the
    /// list, the cursor and a selection made in the meantime as they are.
    fn install_file_rows(
        &mut self,
        rows: FileRows,
        old_side: bool,
        first_batch: bool,
        cx: &mut Context<Self>,
    ) {
        self.file = rows;
        self.file_issue = None;
        self.file_shows_old_side = old_side;
        if self.row_set() == RowSet::File {
            if first_batch {
                self.sync_wrap_list_state();
                self.highlighted_row = crate::clamp_row(self.highlighted_row, self.file.rows.len());
                self.selected_lines = None;
                self.selection_anchor = None;
            }
            self.apply_pending_file_anchor(cx);
        }
        cx.notify();
    }

    /// The whole-file view: the header, then the rows or the reason there are
    /// none.
    pub(crate) fn render_file_view(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = self.file_status(cx);
        let mut container = self.render_container(cx);
        if let Some(header) = self.render_file_header(status.is_none(), cx) {
            container = container.child(header);
        }
        let body = match status {
            Some(status) => status,
            None => self.render_file_rows(window, cx),
        };
        container = container.child(body);
        if let Some(backdrop) = self.render_header_menu_backdrop(cx) {
            container = container.child(backdrop);
        }
        if let Some(menu) = self.render_header_menu(cx) {
            container = container.child(menu);
        }
        if let Some(menu) = self.render_context_menu(cx) {
            container = container.child(menu);
        }
        container.into_any_element()
    }

    /// What the whole-file view shows in place of rows, or `None` when it has
    /// rows.
    fn file_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let back_to_changes = |cx: &mut Context<Self>| {
            Button::new("file-view-show-changes", t!("diff.file_view.show_changes"))
                .size(ButtonSize::Compact)
                .style(ButtonStyle::Outlined)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.set_view(ContentView::Changes, cx);
                }))
        };
        let content: AnyElement = match &self.content {
            ContentState::Failed(message) => {
                error_message(t!("diff.file_view.error_title"), message.clone()).into_any_element()
            }
            ContentState::Unavailable => EmptyState::new(t!("diff.file_view.unavailable.title"))
                .description(t!("diff.file_view.unavailable.description"))
                .action(back_to_changes(cx))
                .into_any_element(),
            _ if !self.file.rows.is_empty() => return None,
            _ => match self.file_issue {
                Some(issue) => {
                    let (title, description) = text_issue_message(issue, self.file_shows_old_side);
                    EmptyState::new(title)
                        .description(description)
                        .action(back_to_changes(cx))
                        .into_any_element()
                }
                None if self.content_indicator_visible => Spinner::new()
                    .label(t!("diff.file_view.loading"))
                    .into_any_element(),
                None => gpui::div().into_any_element(),
            },
        };
        Some(self.render_centered_status(content))
    }

    /// What the diff shows when the change has no lines: what the file is,
    /// once its content has said, in place of a guess at why.
    pub(crate) fn render_no_changes(&self, cx: &mut Context<Self>) -> AnyElement {
        let (title, description) = match &self.content {
            ContentState::Loaded(versions) => {
                no_lines_message(no_lines_reason(versions), versions.mode_change)
            }
            // Still being read: say nothing yet rather than something the
            // answer is about to replace.
            ContentState::Unloaded if self.content_in_flight => {
                return if self.content_indicator_visible {
                    Spinner::new().label(t!("diff.loading")).into_any_element()
                } else {
                    gpui::div().into_any_element()
                };
            }
            ContentState::Unloaded | ContentState::Failed(_) | ContentState::Unavailable => (
                t!("diff.no_changes.title"),
                t!("diff.no_changes.description"),
            ),
        };
        let empty = EmptyState::new(title).description(description);
        // Only working-tree content is the file on disk; opening it from a
        // commit would show something other than what the diff is about.
        if self.source.is_historical() {
            empty.into_any_element()
        } else {
            empty
                .action(
                    Button::new("diff-no-changes-open", t!("diff.open_file"))
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Outlined)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.open_conflict_in_editor(cx);
                        })),
                )
                .into_any_element()
        }
    }

    /// Whether the content read so far says that nothing about the file
    /// changed.
    pub(crate) fn content_is_unchanged(&self) -> bool {
        matches!(&self.content, ContentState::Loaded(versions)
            if versions.mode_change.is_none()
                && no_lines_reason(versions) == NoLinesReason::SameContent)
    }

    /// Whether the Unified / Split / File choice means anything for the file
    /// on screen. A binary file has no lines to lay out either way.
    pub(crate) fn offers_text_views(&self) -> bool {
        if self.view == ContentView::File {
            // Always the way back.
            return true;
        }
        let no_hunks = self.diff.as_ref().is_some_and(|diff| diff.hunks.is_empty());
        match &self.content {
            ContentState::Loaded(versions) if no_hunks => {
                !matches!(no_lines_reason(versions), NoLinesReason::Binary { .. })
            }
            _ => true,
        }
    }

    /// The header control that tells the reader where they are among the
    /// file's changes.
    pub(crate) fn file_change_position(&self) -> Option<SharedString> {
        let total = self.file.change_starts.len();
        if total == 0 {
            return None;
        }
        let current = self
            .highlighted_row
            .and_then(|row| self.file.change_index_at(row));
        Some(match current {
            Some(index) => t!("diff.change_position", current = index + 1, total = total),
            None => rgitui_i18n::tp!("diff.changes", total),
        })
    }
}

/// Why a change to a file has no lines to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoLinesReason {
    /// Binary content, with the size of each side that exists.
    Binary { old: Option<u64>, new: Option<u64> },
    /// The file exists with nothing in it.
    Empty,
    /// Both sides hold the same bytes: the change is to the file's mode.
    SameContent,
    /// Nothing the content explains.
    Unknown,
}

/// What the two versions of a file say about a diff of them having no lines.
pub(crate) fn no_lines_reason(versions: &FileVersions) -> NoLinesReason {
    let is_binary = |version: &FileVersion| {
        matches!(
            version,
            FileVersion::Loaded { binary: true, .. } | FileVersion::TooLarge { .. }
        )
    };
    if is_binary(&versions.old) || is_binary(&versions.new) {
        return NoLinesReason::Binary {
            old: versions.old.size(),
            new: versions.new.size(),
        };
    }
    let nothing_in = |bytes: Option<&[u8]>| bytes.is_none_or(<[u8]>::is_empty);
    match (versions.old.bytes(), versions.new.bytes()) {
        (None, None) => NoLinesReason::Unknown,
        (Some(old), Some(new)) if old == new && !new.is_empty() => NoLinesReason::SameContent,
        (old, new) if nothing_in(old) && nothing_in(new) => NoLinesReason::Empty,
        _ => NoLinesReason::Unknown,
    }
}

fn no_lines_message(
    reason: NoLinesReason,
    mode_change: Option<(u32, u32)>,
) -> (SharedString, SharedString) {
    match reason {
        NoLinesReason::Binary {
            old: Some(old),
            new: Some(new),
        } => (
            t!("diff.no_changes.binary.title"),
            t!(
                "diff.no_changes.binary.changed",
                old = format_bytes(old),
                new = format_bytes(new)
            ),
        ),
        NoLinesReason::Binary {
            old: None,
            new: Some(size),
        } => (
            t!("diff.no_changes.binary.title"),
            t!("diff.no_changes.binary.added", size = format_bytes(size)),
        ),
        NoLinesReason::Binary {
            old: Some(size),
            new: None,
        } => (
            t!("diff.no_changes.binary.title"),
            t!("diff.no_changes.binary.deleted", size = format_bytes(size)),
        ),
        NoLinesReason::Binary {
            old: None,
            new: None,
        }
        | NoLinesReason::Unknown => (
            t!("diff.no_changes.title"),
            t!("diff.no_changes.description"),
        ),
        NoLinesReason::Empty => (
            t!("diff.no_changes.empty.title"),
            t!("diff.no_changes.empty.description"),
        ),
        NoLinesReason::SameContent => match mode_change {
            Some((old, new)) => (
                t!("diff.no_changes.mode.title"),
                t!(
                    "diff.no_changes.mode.description",
                    old = format!("{old:o}"),
                    new = format!("{new:o}")
                ),
            ),
            None => (
                t!("diff.no_changes.same.title"),
                t!("diff.no_changes.same.description"),
            ),
        },
    }
}

/// The title and detail explaining why a file has no text to show.
pub(crate) fn text_issue_message(issue: TextIssue, old_side: bool) -> (SharedString, SharedString) {
    match issue {
        TextIssue::Missing => (
            t!("diff.file_view.missing.title"),
            t!("diff.file_view.missing.description"),
        ),
        TextIssue::NotAFile => (
            t!("diff.file_view.not_a_file.title"),
            t!("diff.file_view.not_a_file.description"),
        ),
        TextIssue::TooLarge { size } => (
            t!("diff.file_view.too_large.title"),
            t!(
                "diff.file_view.too_large.description",
                size = format_bytes(size),
                limit = format_bytes(crate::content::MAX_TEXT_BYTES)
            ),
        ),
        TextIssue::Binary { size } => (
            t!("diff.file_view.binary.title"),
            t!(
                "diff.file_view.binary.description",
                size = format_bytes(size)
            ),
        ),
        TextIssue::Empty if old_side => (
            t!("diff.file_view.empty.title"),
            t!("diff.file_view.empty.deleted_description"),
        ),
        TextIssue::Empty => (
            t!("diff.file_view.empty.title"),
            t!("diff.file_view.empty.description"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DisplayLineKind, SideBySideLineKind, StyledLine};

    fn line(old: Option<usize>, new: Option<usize>) -> DisplayRow {
        DisplayRow::Line {
            old_num: old,
            new_num: new,
            styled: StyledLine::default(),
            kind: DisplayLineKind::Context,
        }
    }

    fn header() -> DisplayRow {
        DisplayRow::HunkHeader {
            header: String::new(),
            context_name: String::new(),
            hunk_index: 0,
        }
    }

    fn pair(left: Option<usize>, right: Option<usize>) -> SideBySideRow {
        SideBySideRow::Pair {
            left_num: left,
            left_styled: StyledLine::default(),
            left_kind: SideBySideLineKind::Context,
            right_num: right,
            right_styled: StyledLine::default(),
            right_kind: SideBySideLineKind::Context,
        }
    }

    #[test]
    fn a_row_without_a_new_line_stands_for_the_next_one_that_has() {
        let rows = vec![
            header(),
            line(Some(9), None),
            line(Some(10), Some(10)),
            line(None, Some(11)),
        ];
        assert_eq!(line_of_unified_row(&rows, 0), Some(10));
        assert_eq!(line_of_unified_row(&rows, 1), Some(10));
        assert_eq!(line_of_unified_row(&rows, 3), Some(11));
        assert_eq!(line_of_unified_row(&rows, 4), None);
        // A trailing deletion has no later line to stand for.
        assert_eq!(line_of_unified_row(&[line(Some(3), None)], 0), None);
    }

    #[test]
    fn split_rows_map_to_and_from_new_side_lines() {
        let rows = vec![
            SideBySideRow::HunkHeader {
                header: String::new(),
                context_name: String::new(),
                hunk_index: 0,
            },
            pair(Some(4), Some(4)),
            pair(Some(5), None),
            pair(Some(6), Some(5)),
        ];
        assert_eq!(line_of_split_row(&rows, 0), Some(4));
        assert_eq!(line_of_split_row(&rows, 2), Some(5));
        assert_eq!(split_row_for_line(&rows, 5), Some(3));
        assert_eq!(split_row_for_line(&rows, 400), Some(3));
        assert_eq!(split_row_for_line(&rows[..1], 5), None);
    }

    #[test]
    fn a_version_has_text_only_when_it_is_a_loaded_non_empty_text_file() {
        let loaded = |bytes: &[u8], binary| FileVersion::Loaded {
            bytes: bytes.to_vec(),
            binary,
        };
        assert_eq!(text_of(&loaded(b"hi\n", false)), Ok(&b"hi\n"[..]));
        assert_eq!(text_of(&loaded(b"", false)), Err(TextIssue::Empty));
        assert_eq!(
            text_of(&loaded(&[0, 1, 2], true)),
            Err(TextIssue::Binary { size: 3 })
        );
        assert_eq!(text_of(&FileVersion::Missing), Err(TextIssue::Missing));
        assert_eq!(text_of(&FileVersion::NotAFile), Err(TextIssue::NotAFile));
        assert_eq!(
            text_of(&FileVersion::TooLarge { size: 9 }),
            Err(TextIssue::TooLarge { size: 9 })
        );
    }

    #[test]
    fn a_change_without_lines_is_explained_by_the_content() {
        let loaded = |bytes: &[u8]| FileVersion::Loaded {
            bytes: bytes.to_vec(),
            binary: rgitui_git::is_binary(bytes),
        };
        let versions = |old, new| FileVersions {
            old,
            new,
            mode_change: None,
        };
        assert_eq!(
            no_lines_reason(&versions(loaded(&[0, 1]), loaded(&[0, 1, 2]))),
            NoLinesReason::Binary {
                old: Some(2),
                new: Some(3)
            }
        );
        assert_eq!(
            no_lines_reason(&versions(FileVersion::Missing, loaded(&[0, 9]))),
            NoLinesReason::Binary {
                old: None,
                new: Some(2)
            }
        );
        // Too large to read is treated as binary: git found no lines in it.
        assert_eq!(
            no_lines_reason(&versions(
                FileVersion::TooLarge { size: 99 },
                FileVersion::Missing
            )),
            NoLinesReason::Binary {
                old: Some(99),
                new: None
            }
        );
        assert_eq!(
            no_lines_reason(&versions(loaded(b"same\n"), loaded(b"same\n"))),
            NoLinesReason::SameContent
        );
        assert_eq!(
            no_lines_reason(&versions(FileVersion::Missing, loaded(b""))),
            NoLinesReason::Empty
        );
        assert_eq!(
            no_lines_reason(&versions(loaded(b""), FileVersion::Missing)),
            NoLinesReason::Empty
        );
        assert_eq!(
            no_lines_reason(&versions(loaded(b"a\n"), loaded(b"b\n"))),
            NoLinesReason::Unknown
        );
    }

    #[test]
    fn only_diff_rows_carry_hunks_to_act_on() {
        assert!(RowSet::Unified.is_diff());
        assert!(RowSet::Split.is_diff());
        assert!(RowSet::ThreeWay.is_diff());
        assert!(!RowSet::File.is_diff());
        assert!(!RowSet::Markdown.is_diff());
        assert!(!RowSet::None.is_diff());
    }
}
