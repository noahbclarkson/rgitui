//! Markdown read as prose: a rendered document, and a diff of two versions
//! shown as rendered blocks rather than source lines.
//!
//! The document is cut into its top-level blocks — a heading, a paragraph, a
//! list item, a code block, a table — and each block is one row of a
//! virtualised list, so a long README scrolls like a long file. Two versions
//! are compared block by block: a block that changed is shown as it was and as
//! it is, whole, which is the granularity a reviewer reads prose at.
//!
//! The rendering itself is not done here. This crate sits below the workspace,
//! where the Markdown renderer lives, so the workspace hands the viewer a
//! [`MarkdownRenderer`] and the viewer calls it once per visible block.

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, list, px, rems, AnyElement, App, ClickEvent, Context, ElementId, ImageSource,
    ListSizingBehavior, RenderImage, SharedString,
};
use pulldown_cmark::{Event, Options, Parser, RefDefs, Tag};
use rgitui_git::{FileVersion, FileVersions};
use rgitui_i18n::{t, tp};
use rgitui_theme::{ActiveTheme, StyledExt};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, EmptyState, EstimatedListScroll, Scrollbar, Spinner,
};
use similar::{capture_diff_slices, Algorithm, DiffOp};

use crate::content::{format_bytes, ContentRequest, FileKind};
use crate::image_view::{decode_image, release_renders};
use crate::views::{text_of, ContentState, ContentView, RowSet, TextIssue};
use crate::{error_message, DiffDisplayMode, DiffViewer, DiffViewerEvent};

/// The largest Markdown source rendered, per side. A longer document stays
/// readable as source.
pub const MAX_MARKDOWN_BYTES: u64 = 1024 * 1024;

/// The most images embedded in one document the preview loads.
pub const MAX_EMBEDDED_IMAGES: usize = 24;

/// The largest encoded image the preview loads for a document.
pub const MAX_EMBEDDED_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

/// The longest comfortable line of prose, in rems.
const MEASURE_REMS: f32 = 48.0;

/// A guess at a rendered block's height, for sizing the scrollbar before the
/// blocks have been measured.
const ESTIMATED_BLOCK_HEIGHT: f32 = 44.0;

/// How far one press of the row keys scrolls a rendered document.
const SCROLL_STEP: f32 = 60.0;

/// One block of Markdown handed to the renderer.
pub struct MarkdownBlock<'a> {
    /// The block's source. Link reference definitions from elsewhere in the
    /// document are appended when the block uses any, so it renders alone as
    /// it would in place.
    pub source: &'a str,
    /// Identifies the block among those on screen, for selections that span
    /// several.
    pub scope: u64,
    /// The images the viewer has loaded for the document.
    pub images: ImageLookup,
}

/// Resolves an image destination, as written in the source, to a decoded
/// image from the repository. `None` for one that is remote, missing or not
/// loaded yet.
pub type ImageLookup = Rc<dyn Fn(&str) -> Option<ImageSource>>;

/// Gives the Markdown source of everything the rendered view shows. The view
/// draws only the blocks on screen, so this is what Select All copies.
pub type DocumentText = Rc<dyn Fn() -> String>;

/// Renders Markdown for the viewer's preview and prose diff.
///
/// Implemented by the workspace over its Markdown renderer.
pub trait MarkdownRenderer {
    /// One block, rendered at reading size, with no margin of its own.
    fn render_block(&self, block: MarkdownBlock<'_>, cx: &App) -> AnyElement;
    /// The element the rendered blocks sit in, which is what lets a text
    /// selection run from one block into the next. `document_text` stands in
    /// for the blocks that are not drawn when everything is selected.
    fn container(&self, id: ElementId, document_text: DocumentText) -> gpui::Stateful<gpui::Div>;
    /// Copy the selected text. Returns false when nothing is selected.
    fn copy_selection(&self, cx: &mut App) -> bool;
    /// Select the whole document, drawn or not.
    fn select_all(&self);
    /// Drop the selection, when the document it was made in goes away.
    fn clear_selection(&self);
}

/// What a top-level block is, as far as spacing cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockKind {
    Heading,
    ListItem,
    Other,
}

/// One top-level block of a Markdown document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Block {
    /// The block's own source: what two versions are compared by.
    pub source: SharedString,
    /// What the renderer is given: `source`, plus the document's link
    /// reference definitions when the block refers to any.
    pub render_source: SharedString,
    pub kind: BlockKind,
    /// The 1-based line the block starts on in its document.
    pub line: usize,
}

/// A document cut into blocks.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct BlockDocument {
    pub blocks: Vec<Block>,
    /// Image destinations as written, in order, without repeats.
    pub images: Vec<String>,
}

/// Cut `text` into its top-level blocks. A list contributes one block per
/// item, so a changelog that is one long list is still many rows.
pub(crate) fn split_blocks(text: &str) -> BlockDocument {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM;
    let mut parser = Parser::new_ext(text, options).into_offset_iter();
    let mut ranges: Vec<(Range<usize>, BlockKind)> = Vec::new();
    let mut images: Vec<String> = Vec::new();
    let mut depth = 0usize;
    let mut in_top_level_list = false;
    for (event, range) in parser.by_ref() {
        match event {
            Event::Start(tag) => {
                if let Tag::Image { dest_url, .. } = &tag {
                    let destination = dest_url.to_string();
                    if !images.contains(&destination) {
                        images.push(destination);
                    }
                }
                match (depth, &tag) {
                    (0, Tag::List(_)) => in_top_level_list = true,
                    (0, Tag::Heading { .. }) => ranges.push((range, BlockKind::Heading)),
                    (0, _) => ranges.push((range, BlockKind::Other)),
                    (1, Tag::Item) if in_top_level_list => {
                        ranges.push((range, BlockKind::ListItem));
                    }
                    _ => {}
                }
                depth += 1;
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    in_top_level_list = false;
                }
            }
            // A thematic break is a block with no start and end of its own.
            Event::Rule if depth == 0 => ranges.push((range, BlockKind::Other)),
            _ => {}
        }
    }

    // Reference definitions produce no block, but a block that links through
    // one needs it to render alone.
    let definitions = parser.reference_definitions();
    let has_definitions = definitions.iter().next().is_some();
    // Blocks come in document order, so their lines are counted in one pass.
    let (mut counted_to, mut line) = (0usize, 1usize);

    let blocks = ranges
        .into_iter()
        .filter_map(|(range, kind)| {
            // From the start of its line: a list item's continuation lines
            // are indented relative to the marker's column.
            let start = text[..range.start].rfind('\n').map_or(0, |ix| ix + 1);
            match text.get(counted_to..start) {
                Some(between) => line += between.matches('\n').count(),
                None => line = text[..start].matches('\n').count() + 1,
            }
            counted_to = start;
            let source = text.get(start..range.end)?.trim_end();
            if source.trim().is_empty() {
                return None;
            }
            let used = if has_definitions {
                definitions_used(source, definitions, text)
            } else {
                String::new()
            };
            let source: SharedString = source.to_string().into();
            let render_source = if used.is_empty() {
                source.clone()
            } else {
                format!("{source}\n\n{used}").into()
            };
            Some(Block {
                line,
                source,
                render_source,
                kind,
            })
        })
        .collect();
    BlockDocument { blocks, images }
}

/// The definitions of the references `block` links through, as written in
/// `text` and in its order.
///
/// Only those: a changelog can hold hundreds of definitions and thousands of
/// items that each use one, and a copy of every definition in every item is
/// most of the document again per item.
fn definitions_used(block: &str, definitions: &RefDefs<'_>, text: &str) -> String {
    let mut spans: Vec<Range<usize>> = Vec::new();
    for (open, _) in block.match_indices('[') {
        let rest = &block[open + 1..];
        // A label holds no bracket of its own, so it ends at the first one.
        let Some(end) = rest.find(['[', ']']) else {
            break;
        };
        if !rest[end..].starts_with(']') {
            continue;
        }
        // Labels match whatever the spacing and line breaks inside them.
        let label = rest[..end].split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(definition) = definitions.get(&label) {
            if !spans.contains(&definition.span) {
                spans.push(definition.span.clone());
            }
        }
    }
    spans.sort_by_key(|span| span.start);
    spans
        .iter()
        .filter_map(|span| text.get(span.clone()))
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n")
}

/// How a row of the prose diff differs between the two versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowChange {
    Unchanged,
    Added,
    Removed,
    /// The block was replaced: both versions are in the row.
    Modified,
}

/// One row: a block as it was, as it is, or both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProseRow {
    pub old: Option<Block>,
    pub new: Option<Block>,
}

impl ProseRow {
    pub fn change(&self) -> RowChange {
        match (&self.old, &self.new) {
            (Some(old), Some(new)) if old.source == new.source => RowChange::Unchanged,
            (Some(_), Some(_)) => RowChange::Modified,
            (None, Some(_)) => RowChange::Added,
            (Some(_), None) | (None, None) => RowChange::Removed,
        }
    }
}

/// Line the blocks of two versions up: equal blocks share a row, a replaced
/// block sits beside its replacement, and the rest stand alone.
pub(crate) fn pair_blocks(old: Vec<Block>, new: Vec<Block>) -> Vec<ProseRow> {
    let old_keys: Vec<&str> = old.iter().map(|block| block.source.as_ref()).collect();
    let new_keys: Vec<&str> = new.iter().map(|block| block.source.as_ref()).collect();
    let operations = capture_diff_slices(Algorithm::Myers, &old_keys, &new_keys);
    let mut rows = Vec::with_capacity(old.len().max(new.len()));
    for operation in operations {
        let (old_range, new_range) = match operation {
            DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => (old_index..old_index + len, new_index..new_index + len),
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => (old_index..old_index + old_len, new_index..new_index),
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => (old_index..old_index, new_index..new_index + new_len),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => (
                old_index..old_index + old_len,
                new_index..new_index + new_len,
            ),
        };
        for offset in 0..old_range.len().max(new_range.len()) {
            rows.push(ProseRow {
                old: old
                    .get(old_range.start + offset)
                    .filter(|_| offset < old_range.len())
                    .cloned(),
                new: new
                    .get(new_range.start + offset)
                    .filter(|_| offset < new_range.len())
                    .cloned(),
            });
        }
    }
    rows
}

/// A row of the whole-document preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DocumentRow {
    /// Index into [`ProseDocument::rows`].
    pub row: usize,
    /// Blocks were removed between this one and the one above.
    pub removed_above: bool,
}

/// Two versions of a Markdown document, paired for display.
#[derive(Clone, Default)]
pub(crate) struct ProseDocument {
    pub rows: Arc<Vec<ProseRow>>,
    /// The rows the whole-document preview shows: those with a block on the
    /// side it reads.
    pub document_rows: Arc<Vec<DocumentRow>>,
    /// The first row of each run of changed rows, as indices into `rows`.
    pub diff_changes: Arc<Vec<usize>>,
    /// The same for the preview, as indices into `document_rows`.
    pub document_changes: Arc<Vec<usize>>,
    /// Image destinations as written in either version.
    pub images: Arc<Vec<String>>,
    /// The preview reads the old side: the change deleted the document.
    pub old_side: bool,
}

impl ProseDocument {
    /// The Markdown source of every block `layout` shows, in reading order,
    /// a blank line between blocks.
    fn layout_source(&self, layout: ProseLayout) -> String {
        let mut blocks: Vec<&Block> = Vec::new();
        match layout {
            ProseLayout::Document => {
                for document_row in self.document_rows.iter() {
                    let row = &self.rows[document_row.row];
                    let side = if self.old_side { &row.old } else { &row.new };
                    blocks.extend(side);
                }
            }
            ProseLayout::Unified | ProseLayout::Split => {
                for row in self.rows.iter() {
                    if row.change() != RowChange::Unchanged {
                        blocks.extend(&row.old);
                    }
                    blocks.extend(&row.new);
                }
            }
        }
        let mut source = String::new();
        for block in blocks {
            if !source.is_empty() {
                source.push_str("\n\n");
            }
            source.push_str(block.source.trim_end_matches('\n'));
        }
        source
    }
}

/// Starts of runs of `changed` rows.
fn run_starts(changed: impl Iterator<Item = bool>) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut in_run = false;
    for (ix, changed) in changed.enumerate() {
        if changed && !in_run {
            starts.push(ix);
        }
        in_run = changed;
    }
    starts
}

/// Pair the two versions of a document. `old_side` makes the preview read the
/// old version, for a document the change deleted.
pub(crate) fn build_document(
    old: Option<&str>,
    new: Option<&str>,
    old_side: bool,
) -> ProseDocument {
    let old_document = old.map(split_blocks).unwrap_or_default();
    let new_document = new.map(split_blocks).unwrap_or_default();
    let mut images = new_document.images;
    for destination in old_document.images {
        if !images.contains(&destination) {
            images.push(destination);
        }
    }
    let rows = pair_blocks(old_document.blocks, new_document.blocks);

    let mut document_rows = Vec::new();
    let mut removed_pending = false;
    for (ix, row) in rows.iter().enumerate() {
        let shown = if old_side { &row.old } else { &row.new };
        if shown.is_some() {
            document_rows.push(DocumentRow {
                row: ix,
                removed_above: removed_pending,
            });
            removed_pending = false;
        } else {
            removed_pending = true;
        }
    }
    let diff_changes = run_starts(rows.iter().map(|row| row.change() != RowChange::Unchanged));
    let document_changes = run_starts(document_rows.iter().map(|document_row| {
        document_row.removed_above || rows[document_row.row].change() != RowChange::Unchanged
    }));
    ProseDocument {
        rows: Arc::new(rows),
        document_rows: Arc::new(document_rows),
        diff_changes: Arc::new(diff_changes),
        document_changes: Arc::new(document_changes),
        images: Arc::new(images),
        old_side,
    }
}

/// The repository path an image `destination` in the document at
/// `document_path` refers to, or `None` for one that is not a file in the
/// repository: a URL, a data URI, a path that climbs out of the root.
pub(crate) fn resolve_repository_path(document_path: &str, destination: &str) -> Option<String> {
    let destination = destination
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim();
    if destination.is_empty()
        || destination.contains("://")
        || destination.starts_with("//")
        || destination.starts_with("data:")
        || destination.starts_with("mailto:")
    {
        return None;
    }
    let destination = destination.replace("%20", " ").replace('\\', "/");
    // A leading slash is the repository root, as hosting sites read it.
    let mut parts: Vec<&str> = match destination.strip_prefix('/') {
        Some(_) => Vec::new(),
        None => {
            let directory = document_path.rsplit_once('/').map_or("", |(dir, _)| dir);
            directory
                .split('/')
                .filter(|part| !part.is_empty())
                .collect()
        }
    };
    for part in destination.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// How the rendered rows are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProseLayout {
    /// The whole document, changed blocks marked in the margin.
    Document,
    /// The change in one column: removed blocks, then what replaced them.
    Unified,
    /// The old version beside the new.
    Split,
}

/// Colours the rendered rows use, read once per render.
#[derive(Clone, Copy)]
struct ProseColors {
    added: gpui::Hsla,
    removed: gpui::Hsla,
    modified: gpui::Hsla,
    added_background: gpui::Hsla,
    removed_background: gpui::Hsla,
    cursor_background: gpui::Hsla,
    absent_background: gpui::Hsla,
    border: gpui::Hsla,
}

impl DiffViewer {
    /// Give the viewer the renderer for its Markdown preview. Without one a
    /// Markdown file is still readable as source.
    pub fn set_markdown_renderer(&mut self, renderer: Rc<dyn MarkdownRenderer>) {
        self.markdown_renderer = Some(renderer);
    }

    /// Rows in the rendered list for the current layout.
    pub(crate) fn prose_row_count(&self) -> usize {
        match self.view {
            ContentView::File => self.prose.document_rows.len(),
            ContentView::Changes => self.prose.rows.len(),
        }
    }

    /// Whether rendered row `index` begins a run of changed blocks.
    pub(crate) fn is_prose_change_start(&self, index: usize) -> bool {
        self.prose_changes().binary_search(&index).is_ok()
    }

    fn prose_changes(&self) -> &Arc<Vec<usize>> {
        match self.view {
            ContentView::File => &self.prose.document_changes,
            ContentView::Changes => &self.prose.diff_changes,
        }
    }

    /// "Change 2 of 5" for the rendered views.
    pub(crate) fn prose_change_position(&self) -> Option<SharedString> {
        let changes = self.prose_changes();
        let total = changes.len();
        if total == 0 {
            return None;
        }
        let current = self
            .highlighted_row
            .and_then(|row| match changes.binary_search(&row) {
                Ok(index) => Some(index),
                Err(0) => None,
                Err(index) => Some(index - 1),
            });
        Some(match current {
            Some(index) => t!("diff.change_position", current = index + 1, total = total),
            None => tp!("diff.changes", total),
        })
    }

    /// Scroll the rendered document by `steps` presses of a row key.
    pub(crate) fn scroll_prose(&mut self, steps: f32, cx: &mut Context<Self>) {
        self.prose_list_state.scroll_by(px(SCROLL_STEP * steps));
        cx.notify();
    }

    /// The 1-based source line of rendered row `index`, on the new side where
    /// the row has one.
    pub(crate) fn prose_row_line(&self, index: usize) -> Option<usize> {
        let row = match self.view {
            ContentView::File => self
                .prose
                .rows
                .get(self.prose.document_rows.get(index)?.row)?,
            ContentView::Changes => self.prose.rows.get(index)?,
        };
        row.new
            .as_ref()
            .or(row.old.as_ref())
            .map(|block| block.line)
    }

    /// The rendered row to show for new-side source `line`: the last block
    /// starting at or before it.
    pub(crate) fn prose_row_for_line(&self, line: usize) -> Option<usize> {
        let line_of = |row: &ProseRow| row.new.as_ref().map(|block| block.line);
        let position = |lines: &mut dyn Iterator<Item = Option<usize>>| {
            let mut best = None;
            for (ix, block_line) in lines.enumerate() {
                match block_line {
                    Some(block_line) if block_line <= line => best = Some(ix),
                    Some(_) => break,
                    None => {}
                }
            }
            best
        };
        match self.view {
            ContentView::File => position(
                &mut self
                    .prose
                    .document_rows
                    .iter()
                    .map(|document_row| line_of(&self.prose.rows[document_row.row])),
            ),
            ContentView::Changes => position(&mut self.prose.rows.iter().map(line_of)),
        }
    }

    /// Build the rendered rows from the loaded content, unless they are
    /// already built from it.
    pub(crate) fn prepare_prose(&mut self, cx: &mut Context<Self>) {
        let ContentState::Loaded(versions) = &self.content else {
            return;
        };
        let versions: Arc<FileVersions> = Arc::clone(versions);
        let built_from = self.content_version;
        if self.prose_built_from == Some(built_from) || self.prose_building == Some(built_from) {
            return;
        }
        self.prose_generation = self.prose_generation.wrapping_add(1);
        let generation = self.prose_generation;

        let old_side = matches!(versions.new, FileVersion::Missing);
        let shown = if old_side {
            &versions.old
        } else {
            &versions.new
        };
        let issue = match text_of(shown) {
            Err(TextIssue::Empty) | Ok(_) => None,
            Err(issue) => Some(issue),
        }
        .or_else(|| {
            [&versions.old, &versions.new]
                .into_iter()
                .filter_map(|version| version.size())
                .find(|size| *size > MAX_MARKDOWN_BYTES)
                .map(|size| TextIssue::TooLarge { size })
        });
        if let Some(issue) = issue {
            self.prose = ProseDocument::default();
            self.prose_issue = Some(issue);
            self.prose_built_from = Some(built_from);
            self.prose_building = None;
            self.content_preparing = false;
            self.sync_wrap_list_state();
            self.end_content_work_if_idle();
            return;
        }

        self.prose_building = Some(built_from);
        self.content_preparing = true;
        self.begin_content_work(cx);
        let build = cx.background_executor().spawn(async move {
            let text = |version: &FileVersion| {
                text_of(version)
                    .ok()
                    .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            };
            let (old, new) = (text(&versions.old), text(&versions.new));
            build_document(old.as_deref(), new.as_deref(), old_side)
        });
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let document = build.await;
            this.update(cx, |this, cx| {
                if this.prose_generation != generation {
                    return;
                }
                this.prose = document;
                this.prose_issue = None;
                this.prose_built_from = Some(built_from);
                this.prose_building = None;
                this.content_preparing = false;
                this.end_content_work_if_idle();
                if this.row_set() == RowSet::Markdown {
                    this.sync_wrap_list_state();
                    this.highlighted_row = None;
                    this.apply_pending_prose_line();
                }
                this.request_embedded_images(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Bring the line a view switch asked for to the top of the rendered
    /// document, once its rows exist.
    pub(crate) fn apply_pending_prose_line(&mut self) {
        if self.row_set() != RowSet::Markdown || self.prose_row_count() == 0 {
            return;
        }
        let Some(line) = self.pending_prose_line.take() else {
            return;
        };
        if let Some(row) = self.prose_row_for_line(line) {
            self.prose_list_state.scroll_to(gpui::ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            });
        }
    }

    /// Ask for the images the document embeds from the repository.
    fn request_embedded_images(&mut self, cx: &mut Context<Self>) {
        let (Some(document_path), Some((_, revision))) =
            (self.file_path.clone(), self.source.content_revisions())
        else {
            return;
        };
        // Only images in the repository are asked for, and only they count
        // against the limit: badges and other remote pictures listed first
        // must not use it up.
        let requests: Vec<(String, String)> = self
            .prose
            .images
            .iter()
            .filter(|destination| {
                !self.prose_images.contains_key(*destination)
                    && !self
                        .embedded_requests
                        .values()
                        .any(|pending| pending == *destination)
            })
            .filter_map(|destination| {
                let path = resolve_repository_path(&document_path, destination)?;
                FileKind::of(&path)
                    .is_image()
                    .then(|| (destination.clone(), path))
            })
            .take(MAX_EMBEDDED_IMAGES.saturating_sub(self.prose_images.len()))
            .collect();
        for (destination, path) in requests {
            let id = self.next_request_id();
            self.embedded_requests.insert(id, destination);
            cx.emit(DiffViewerEvent::ContentRequested(ContentRequest {
                id,
                path,
                old: None,
                new: revision.clone(),
                max_bytes: MAX_EMBEDDED_IMAGE_BYTES,
                checkout: self.source.content_checkout().map(Path::to_path_buf),
            }));
        }
    }

    /// The bytes of an image a document embeds have arrived: decode them and
    /// show the image in place.
    pub(crate) fn embedded_image_arrived(
        &mut self,
        destination: String,
        result: Result<FileVersions, String>,
        cx: &mut Context<Self>,
    ) {
        let (Ok(versions), Some(document_path)) = (result, self.file_path.clone()) else {
            return;
        };
        let Some(FileKind::Image(kind)) =
            resolve_repository_path(&document_path, &destination).map(|path| FileKind::of(&path))
        else {
            return;
        };
        let generation = self.prose_generation;
        let svg_renderer = cx.svg_renderer();
        let decode = cx.background_executor().spawn(async move {
            let bytes = versions.new.bytes()?;
            decode_image(bytes, kind, &svg_renderer).ok()
        });
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let Some(image) = decode.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.prose_generation != generation {
                    return;
                }
                Rc::make_mut(&mut this.prose_images).insert(destination, image.render);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Drop the rendered rows, the images loaded for them and the textures
    /// uploaded for those.
    pub(crate) fn release_prose(&mut self, cx: &mut Context<Self>) {
        self.prose_generation = self.prose_generation.wrapping_add(1);
        self.prose = ProseDocument::default();
        self.prose_built_from = None;
        self.prose_building = None;
        self.prose_issue = None;
        self.pending_prose_line = None;
        self.embedded_requests.clear();
        self.prose_list_state.reset(0);
        if let Some(renderer) = &self.markdown_renderer {
            renderer.clear_selection();
        }
        let images = std::mem::take(&mut self.prose_images);
        release_renders(images.values().cloned().collect(), cx);
    }

    /// The rendered Markdown view: the header, then the blocks or the reason
    /// there are none.
    pub(crate) fn render_prose_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let status = self.prose_status(cx);
        let mut container = self.render_container(cx);
        if let Some(header) = self.render_file_header(status.is_none(), cx) {
            container = container.child(header);
        }
        let body = match status {
            Some(status) => status,
            None => self.render_prose_rows(cx),
        };
        container = container.child(body);
        if let Some(backdrop) = self.render_header_menu_backdrop(cx) {
            container = container.child(backdrop);
        }
        if let Some(menu) = self.render_header_menu(cx) {
            container = container.child(menu);
        }
        container.into_any_element()
    }

    fn prose_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let show_source = |cx: &mut Context<Self>| {
            Button::new("prose-show-source", t!("diff.prose.show_source"))
                .size(ButtonSize::Compact)
                .style(ButtonStyle::Outlined)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.toggle_rendered(cx);
                }))
        };
        let content: AnyElement = match &self.content {
            ContentState::Failed(message) => {
                error_message(t!("diff.file_view.error_title"), message.clone()).into_any_element()
            }
            ContentState::Unavailable => EmptyState::new(t!("diff.file_view.unavailable.title"))
                .description(t!("diff.file_view.unavailable.description"))
                .action(show_source(cx))
                .into_any_element(),
            _ if self.prose_row_count() > 0 => return None,
            _ => match self.prose_issue {
                Some(TextIssue::TooLarge { size }) => {
                    EmptyState::new(t!("diff.prose.too_large.title"))
                        .description(t!(
                            "diff.prose.too_large.description",
                            size = format_bytes(size),
                            limit = format_bytes(MAX_MARKDOWN_BYTES)
                        ))
                        .action(show_source(cx))
                        .into_any_element()
                }
                Some(issue) => {
                    let (title, description) =
                        crate::views::text_issue_message(issue, self.prose.old_side);
                    EmptyState::new(title)
                        .description(description)
                        .action(show_source(cx))
                        .into_any_element()
                }
                None if self.prose_built_from.is_some() => {
                    EmptyState::new(t!("diff.prose.empty.title"))
                        .description(t!("diff.prose.empty.description"))
                        .into_any_element()
                }
                None if self.content_indicator_visible => Spinner::new()
                    .label(t!("diff.prose.loading"))
                    .into_any_element(),
                None => div().into_any_element(),
            },
        };
        Some(self.render_centered_status(content))
    }

    fn render_prose_rows(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors();
        let editor_bg = colors.editor_background;
        let tint =
            |color: gpui::Hsla, alpha: f32| editor_bg.blend(gpui::Hsla { a: alpha, ..color });
        let prose_colors = ProseColors {
            added: colors.vc_added,
            removed: colors.vc_deleted,
            modified: colors.vc_modified,
            added_background: tint(colors.vc_added, 0.10),
            removed_background: tint(colors.vc_deleted, 0.10),
            cursor_background: tint(colors.text_accent, 0.08),
            absent_background: tint(colors.text, 0.03),
            border: colors.border_variant,
        };
        let text_color = colors.text;
        let layout = match (self.view, self.preferred_layout) {
            (ContentView::File, _) => ProseLayout::Document,
            (ContentView::Changes, DiffDisplayMode::SideBySide) => ProseLayout::Split,
            (ContentView::Changes, _) => ProseLayout::Unified,
        };
        let document = self.prose.clone();
        let row_count = self.prose_row_count();
        let highlighted_row = self.highlighted_row;
        let renderer = self.markdown_renderer.clone();
        let images = Rc::clone(&self.prose_images);
        let resolver: ImageLookup = Rc::new(move |destination| {
            images
                .get(destination)
                .map(|image| ImageSource::Render(Arc::clone(image)))
        });

        let render_block = {
            let renderer = renderer.clone();
            move |block: &Block, scope: u64, cx: &App| -> AnyElement {
                match &renderer {
                    Some(renderer) => renderer.render_block(
                        MarkdownBlock {
                            source: block.render_source.as_ref(),
                            scope,
                            images: Rc::clone(&resolver),
                        },
                        cx,
                    ),
                    // No renderer was installed: the source is still the text.
                    None => div()
                        .text_sm()
                        .child(block.source.clone())
                        .into_any_element(),
                }
            }
        };

        let rows_list = list(self.prose_list_state.clone(), move |ix, _window, cx| {
            let (row_ix, removed_above) = match layout {
                ProseLayout::Document => {
                    let document_row = document.document_rows[ix];
                    (document_row.row, document_row.removed_above)
                }
                ProseLayout::Unified | ProseLayout::Split => (ix, false),
            };
            let row = &document.rows[row_ix];
            let previous = row_ix
                .checked_sub(1)
                .map(|previous| &document.rows[previous]);
            let kind_of = |row: &ProseRow| {
                row.new
                    .as_ref()
                    .or(row.old.as_ref())
                    .map(|block| block.kind)
            };
            // Space above a block: a heading opens a section, list items sit
            // close together, everything else is a paragraph apart.
            let gap = match (previous.and_then(kind_of), kind_of(row)) {
                (None, _) => rems(1.0),
                (Some(BlockKind::ListItem), Some(BlockKind::ListItem)) => rems(0.125),
                (_, Some(BlockKind::Heading)) => rems(1.5),
                _ => rems(0.75),
            };
            let is_last = ix + 1 == row_count;
            let is_cursor = highlighted_row == Some(ix);
            let scope = |side: u64| (ix as u64) * 2 + side;

            // One block with its change bar and tint, in a column of prose
            // width.
            let cell = |block: &Block,
                        bar: Option<gpui::Hsla>,
                        background: Option<gpui::Hsla>,
                        side: u64,
                        cx: &App| {
                div()
                    .flex()
                    .flex_row()
                    .items_stretch()
                    .w_full()
                    .min_w_0()
                    .when_some(background, |cell, background| cell.bg(background))
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(3.))
                            .when_some(bar, |bar_element, bar| bar_element.bg(bar)),
                    )
                    .child(
                        div().flex_1().min_w_0().px_5().py_0p5().child(
                            div()
                                .max_w(rems(MEASURE_REMS))
                                .text_color(text_color)
                                .child(render_block(block, scope(side), cx)),
                        ),
                    )
            };
            let absent = || div().flex_1().min_w_0().bg(prose_colors.absent_background);

            let body: AnyElement = match layout {
                ProseLayout::Document => {
                    let block = if document.old_side {
                        &row.old
                    } else {
                        &row.new
                    };
                    let bar = match row.change() {
                        RowChange::Unchanged => None,
                        RowChange::Added => Some(prose_colors.added),
                        RowChange::Modified => Some(prose_colors.modified),
                        RowChange::Removed => Some(prose_colors.removed),
                    };
                    let background = is_cursor.then_some(prose_colors.cursor_background);
                    div()
                        .relative()
                        .w_full()
                        .when(removed_above, |element| {
                            // Something was cut here: a short red rule in the
                            // margin, as the whole-file view marks removed lines.
                            element.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .w(px(12.))
                                    .h(px(2.))
                                    .bg(prose_colors.removed),
                            )
                        })
                        .when_some(block.as_ref(), |element, block| {
                            element.child(cell(block, bar, background, 0, cx))
                        })
                        .into_any_element()
                }
                ProseLayout::Unified => {
                    let cursor = is_cursor.then_some(prose_colors.cursor_background);
                    let mut column = div().v_flex().w_full();
                    match row.change() {
                        RowChange::Unchanged => {
                            if let Some(block) = &row.new {
                                column = column.child(cell(block, None, cursor, 0, cx));
                            }
                        }
                        _ => {
                            if let Some(block) = &row.old {
                                column = column.child(cell(
                                    block,
                                    Some(prose_colors.removed),
                                    Some(prose_colors.removed_background),
                                    0,
                                    cx,
                                ));
                            }
                            if let Some(block) = &row.new {
                                column = column.child(cell(
                                    block,
                                    Some(prose_colors.added),
                                    Some(prose_colors.added_background),
                                    1,
                                    cx,
                                ));
                            }
                        }
                    }
                    column.into_any_element()
                }
                ProseLayout::Split => {
                    let changed = row.change() != RowChange::Unchanged;
                    let side =
                        |block: &Option<Block>,
                         bar: gpui::Hsla,
                         background: gpui::Hsla,
                         side: u64,
                         cx: &App| match block {
                            // A column, so the tinted cell grows to the height of
                            // the taller version beside it.
                            Some(block) if changed => {
                                div().flex_1().min_w_0().pt(gap).flex().flex_col().child(
                                    cell(block, Some(bar), Some(background), side, cx).flex_1(),
                                )
                            }
                            Some(block) => div()
                                .flex_1()
                                .min_w_0()
                                .pt(gap)
                                .child(cell(block, None, None, side, cx)),
                            None => absent(),
                        };
                    div()
                        .flex()
                        .flex_row()
                        .items_stretch()
                        .w_full()
                        .child(
                            side(
                                &row.old,
                                prose_colors.removed,
                                prose_colors.removed_background,
                                0,
                                cx,
                            )
                            .border_r_1()
                            .border_color(prose_colors.border),
                        )
                        .child(side(
                            &row.new,
                            prose_colors.added,
                            prose_colors.added_background,
                            1,
                            cx,
                        ))
                        .into_any_element()
                }
            };

            // In the split layout the space above a block belongs to each
            // side, so the rule between the two versions runs unbroken.
            div()
                .w_full()
                .when(layout != ProseLayout::Split, |row| row.pt(gap))
                .when(is_last, |row| row.pb_6())
                .child(body)
                .into_any_element()
        })
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .flex_grow(1.0);

        let scroll_area = match &renderer {
            Some(renderer) => {
                let document = self.prose.clone();
                renderer.container(
                    ElementId::Name("prose-text".into()),
                    Rc::new(move || document.layout_source(layout)),
                )
            }
            None => div().id("prose-text"),
        }
        .v_flex()
        .flex_grow(1.0)
        .min_h(px(0.))
        .min_w_0()
        .overflow_x_hidden()
        .child(rows_list);

        div()
            .flex_grow(1.0)
            .h_flex()
            .items_stretch()
            .min_h(px(0.))
            .child(scroll_area)
            .child(Scrollbar::vertical(
                "prose-vscroll",
                EstimatedListScroll::new(
                    self.prose_list_state.clone(),
                    row_count,
                    px(ESTIMATED_BLOCK_HEIGHT),
                ),
            ))
            .into_any_element()
    }
}

/// The decoded images a rendered document embeds, by destination as written.
pub(crate) type EmbeddedImages = Rc<HashMap<String, Arc<RenderImage>>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(document: &BlockDocument) -> Vec<&str> {
        document
            .blocks
            .iter()
            .map(|block| block.source.as_ref())
            .collect()
    }

    #[test]
    fn a_document_is_cut_at_its_top_level_blocks() {
        let text = "# Title\n\nA paragraph\nover two lines.\n\n> quoted\n\n```rust\nfn a() {}\n```\n\n---\n\n| a | b |\n|---|---|\n| 1 | 2 |\n";
        let document = split_blocks(text);
        assert_eq!(
            sources(&document),
            vec![
                "# Title",
                "A paragraph\nover two lines.",
                "> quoted",
                "```rust\nfn a() {}\n```",
                "---",
                "| a | b |\n|---|---|\n| 1 | 2 |",
            ]
        );
        assert_eq!(document.blocks[0].kind, BlockKind::Heading);
        assert_eq!(document.blocks[1].kind, BlockKind::Other);
        let lines: Vec<usize> = document.blocks.iter().map(|block| block.line).collect();
        assert_eq!(lines, vec![1, 3, 6, 8, 12, 14]);
    }

    #[test]
    fn a_list_is_one_block_per_item_with_nested_content_kept() {
        let text = "- one\n- two\n  - nested\n  - also nested\n- three\n\n3. third\n4. fourth\n";
        let document = split_blocks(text);
        assert_eq!(
            sources(&document),
            vec![
                "- one",
                "- two\n  - nested\n  - also nested",
                "- three",
                "3. third",
                "4. fourth",
            ]
        );
        assert!(document
            .blocks
            .iter()
            .all(|block| block.kind == BlockKind::ListItem));
    }

    #[test]
    fn an_indented_list_item_keeps_its_indentation() {
        let document = split_blocks("  - item\n    continued\n");
        assert_eq!(sources(&document), vec!["  - item\n    continued"]);
    }

    #[test]
    fn reference_definitions_travel_with_the_blocks_that_use_them() {
        let text = "See [the guide][guide] first.\n\nNo links here.\n\n[guide]: https://example.com/guide\n";
        let document = split_blocks(text);
        assert_eq!(document.blocks.len(), 2);
        assert!(document.blocks[0]
            .render_source
            .contains("[guide]: https://example.com/guide"));
        assert_eq!(
            document.blocks[0].source.as_ref(),
            "See [the guide][guide] first."
        );
        assert_eq!(document.blocks[1].render_source, document.blocks[1].source);
    }

    #[test]
    fn a_block_carries_only_the_definitions_it_links_through() {
        let text = "- Fixed [#1] and [the\n  Guide].\n- Fixed [#2][].\n- A [plain] bracket and an ![image][shot].\n\n[#1]: https://example.com/1\n[#2]: https://example.com/2\n[the guide]: https://example.com/guide\n[shot]: img/shot.png\n";
        let document = split_blocks(text);
        let definitions_of = |index: usize| -> Vec<&str> {
            let block = &document.blocks[index];
            block.render_source[block.source.len()..]
                .lines()
                .filter(|line| !line.is_empty())
                .collect()
        };
        assert_eq!(document.blocks.len(), 3);
        assert_eq!(
            definitions_of(0),
            vec![
                "[#1]: https://example.com/1",
                "[the guide]: https://example.com/guide"
            ]
        );
        assert_eq!(definitions_of(1), vec!["[#2]: https://example.com/2"]);
        assert_eq!(definitions_of(2), vec!["[shot]: img/shot.png"]);
        assert_eq!(
            document
                .blocks
                .iter()
                .map(|block| block.line)
                .collect::<Vec<_>>(),
            vec![1, 3, 4]
        );
    }

    #[test]
    fn image_destinations_are_collected_once_each() {
        let text =
            "![a](img/a.png) and ![b](https://example.com/b.png)\n\n- ![a again](img/a.png)\n";
        let document = split_blocks(text);
        assert_eq!(
            document.images,
            vec!["img/a.png", "https://example.com/b.png"]
        );
    }

    #[test]
    fn an_empty_document_has_no_blocks() {
        assert!(split_blocks("").blocks.is_empty());
        assert!(split_blocks("\n\n   \n").blocks.is_empty());
    }

    fn changes(document: &ProseDocument) -> Vec<RowChange> {
        document.rows.iter().map(ProseRow::change).collect()
    }

    #[test]
    fn changed_blocks_pair_up_and_unchanged_ones_share_a_row() {
        let old = "# Title\n\nFirst.\n\nSecond.\n\nGone.\n";
        let new = "# Title\n\nFirst, reworded.\n\nSecond.\n\nNew at the end.\n\nAnd another.\n";
        let document = build_document(Some(old), Some(new), false);
        use RowChange::*;
        assert_eq!(
            changes(&document),
            vec![Unchanged, Modified, Unchanged, Modified, Added]
        );
        assert_eq!(document.diff_changes.as_slice(), &[1, 3]);
        let modified = &document.rows[1];
        assert_eq!(
            modified.old.as_ref().map(|block| block.source.as_ref()),
            Some("First.")
        );
        assert_eq!(
            modified.new.as_ref().map(|block| block.source.as_ref()),
            Some("First, reworded.")
        );
    }

    #[test]
    fn the_preview_skips_removed_blocks_and_marks_where_they_were() {
        let old = "Keep.\n\nRemoved one.\n\nRemoved two.\n\nAlso keep.\n";
        let new = "Keep.\n\nAlso keep.\n\nAdded.\n";
        let document = build_document(Some(old), Some(new), false);
        assert_eq!(document.rows.len(), 5);
        let shown: Vec<(usize, bool)> = document
            .document_rows
            .iter()
            .map(|row| (row.row, row.removed_above))
            .collect();
        assert_eq!(shown, vec![(0, false), (3, true), (4, false)]);
        // The removal mark and the added block are one run of change.
        assert_eq!(document.document_changes.as_slice(), &[1]);
    }

    #[test]
    fn a_new_document_is_all_added_and_a_deleted_one_reads_from_its_old_side() {
        let added = build_document(None, Some("One.\n\nTwo.\n"), false);
        assert_eq!(changes(&added), vec![RowChange::Added, RowChange::Added]);
        assert_eq!(added.document_rows.len(), 2);

        let deleted = build_document(Some("One.\n\nTwo.\n"), None, true);
        assert_eq!(
            changes(&deleted),
            vec![RowChange::Removed, RowChange::Removed]
        );
        assert!(deleted.old_side);
        assert_eq!(deleted.document_rows.len(), 2);
    }

    #[test]
    fn the_source_of_a_layout_is_every_block_it_shows() {
        let document = build_document(
            Some("# Title\n\nOld words.\n\nGone.\n"),
            Some("# Title\n\nNew words.\n\nAdded.\n"),
            false,
        );
        assert_eq!(
            document.layout_source(ProseLayout::Document),
            "# Title\n\nNew words.\n\nAdded."
        );
        let change = document.layout_source(ProseLayout::Unified);
        assert_eq!(change, document.layout_source(ProseLayout::Split));
        assert!(change.starts_with("# Title\n\n"), "{change}");
        for block in ["Old words.", "New words.", "Gone.", "Added."] {
            assert_eq!(change.matches(block).count(), 1, "{block} in {change}");
        }
        assert_eq!(change.matches("# Title").count(), 1, "{change}");

        let deleted = build_document(Some("One.\n\nTwo.\n"), None, true);
        assert_eq!(deleted.layout_source(ProseLayout::Document), "One.\n\nTwo.");
    }

    #[test]
    fn images_from_both_versions_are_listed() {
        let document = build_document(Some("![old](old.png)\n"), Some("![new](new.png)\n"), false);
        assert_eq!(document.images.as_slice(), &["new.png", "old.png"]);
    }

    #[test]
    fn relative_image_paths_resolve_against_the_document() {
        let resolve = |destination| resolve_repository_path("docs/viewer/GUIDE.md", destination);
        assert_eq!(
            resolve("img/logo.png").as_deref(),
            Some("docs/viewer/img/logo.png")
        );
        assert_eq!(
            resolve("./img/logo.png").as_deref(),
            Some("docs/viewer/img/logo.png")
        );
        assert_eq!(
            resolve("../shared/a.png").as_deref(),
            Some("docs/shared/a.png")
        );
        assert_eq!(resolve("/assets/a.png").as_deref(), Some("assets/a.png"));
        assert_eq!(
            resolve("img/a%20b.png?raw=true#frag").as_deref(),
            Some("docs/viewer/img/a b.png")
        );
        assert_eq!(
            resolve_repository_path("README.md", "shot.png").as_deref(),
            Some("shot.png")
        );
    }

    #[test]
    fn destinations_outside_the_repository_are_not_paths() {
        let resolve = |destination| resolve_repository_path("docs/GUIDE.md", destination);
        assert_eq!(resolve("https://example.com/a.png"), None);
        assert_eq!(resolve("//cdn.example.com/a.png"), None);
        assert_eq!(resolve("data:image/png;base64,AAAA"), None);
        assert_eq!(resolve("../../outside.png"), None);
        assert_eq!(resolve(""), None);
        assert_eq!(resolve("#anchor"), None);
    }
}
