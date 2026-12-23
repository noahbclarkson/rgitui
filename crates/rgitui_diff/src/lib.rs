mod content;
mod copy;
mod expand;
mod file_view;
#[cfg(feature = "perf")]
mod heap_size;
mod highlight;
mod image_view;
mod look;
mod options;
#[cfg(test)]
mod presentation_tests;
mod prose;
mod row_view;
mod styled;
mod text_select;
mod views;

pub use content::{
    format_bytes, ContentRequest, FileKind, ImageKind, MAX_IMAGE_BYTES, MAX_TEXT_BYTES,
};
pub use highlight::{
    highlight_code_block, load_syntax_assets, syntax_theme_names, BlockHighlights, CodeColors,
    LineHighlights,
};
pub use image_view::{ImageZoom, MAX_DECODE_PIXELS, MAX_DISPLAY_EDGE, MAX_DISPLAY_PIXELS};
pub use prose::{
    DocumentText, ImageLookup, MarkdownBlock, MarkdownRenderer, MAX_EMBEDDED_IMAGES,
    MAX_EMBEDDED_IMAGE_BYTES, MAX_MARKDOWN_BYTES,
};
pub use text_select::{CopyKind, SelectionStep};
pub use views::ContentView;

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use similar::{capture_diff_slices, Algorithm};

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, App, ClickEvent, ClipboardItem, Context, ElementId, EventEmitter,
    FocusHandle, FontStyle, FontWeight, HighlightStyle, ListAlignment, ListState, MouseButton,
    MouseDownEvent, MouseUpEvent, Render, ScrollStrategy, SharedString, UniformListScrollHandle,
    WeakEntity, Window,
};
use rgitui_git::{
    ConflictSide, ConflictSnapshot, DiffLine, DiffSelection, FileChangeKind, FileDiff, LineEnding,
    MergeSection, PartialAction, PartialChange, ThreeWayFileDiff, WorktreePatchDirection,
    WorktreePatchScope, WorktreePatchSource,
};
use rgitui_i18n::{t, tp};
use rgitui_settings::{DiffContentOptions, SettingsState, WordDiff};
use rgitui_theme::{rems_from_px, ActiveTheme, Color, StyledExt, ThemeState};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, DiffStat, EmptyState, EstimatedListScroll, Icon, IconButton,
    IconName, IconSize, Label, LabelSize, Scrollbar, Spinner, TextSelection,
};
use syntect::highlighting::{
    FontStyle as SyntectFontStyle, HighlightIterator, HighlightState, Highlighter,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

use options::RowStyle;
use styled::{Clipped, DraftLine, FullLine, LineKey, Palette, PaletteBuilder, StyledLine};

/// Line numbers for a single selected line: (old_file_line, new_file_line).
/// old_file_line is None for additions (new lines), new_file_line is None for deletions.
pub type LineSelection = Vec<(Option<usize>, Option<usize>)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffViewerEvent {
    /// The displayed file changed. Workspace listeners use this to start
    /// blame/history prefetching for every path into the diff viewer.
    DiffChanged {
        path: String,
        commit_id: Option<String>,
        generation: u64,
        /// New content for the file and source already on screen — a refresh
        /// after staging or an edit on disk — rather than a new selection.
        refresh: bool,
    },
    /// Request to stage, unstage or discard hunks or lines of the diff on
    /// screen. It carries that diff, so the git layer acts on what was drawn
    /// even when the file or the index has moved on since.
    PartialChangeRequested(PartialChange),
    /// Request to write the displayed source's content into the working tree
    /// (`Apply`) or take it back out (`Revert`), over `scope`.
    ///
    /// `scope` carries all three granularities — hunk, line selection, whole
    /// file — because the handler treats them alike: resolve the source to a
    /// tree pair and hand the scope to the git layer.
    WorktreePatchRequested {
        /// Always [`DiffOperation::Apply`] or [`DiffOperation::Revert`].
        operation: DiffOperation,
        scope: WorktreePatchScope,
    },
    /// A conflict resolver action. Unlike ordinary staging requests, each
    /// variant carries the exact path and/or repository snapshot it was built
    /// from so the git layer can reject stale work.
    ConflictResolutionRequested(ConflictResolution),
    /// The conflict on screen is to be read again from the repository.
    ConflictReloadRequested { path: String },
    /// A hunk or line operation was asked for with nothing for it to act on.
    /// The workspace says why, so the key press is not silently lost.
    NothingToActOn(NothingToActOn),
    /// The viewer needs the displayed file's bytes, for the whole-file view,
    /// a rendered document or an image. The workspace reads them off the UI
    /// thread and answers with [`DiffViewer::set_content`].
    ContentRequested(ContentRequest),
    /// The options a diff is computed under changed. The workspace reads the
    /// diff of `path` from `source` again under the options in the settings
    /// and hands it back with [`DiffViewer::set_diff`] while the viewer's
    /// generation is still `generation`.
    ReloadRequested {
        path: String,
        source: DiffSource,
        generation: u64,
    },
}

/// What was finished when the last file of a list left the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NothingLeft {
    AllStaged,
    AllConflictsResolved,
}

/// Why a key press in the viewer did nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NothingToActOn {
    /// No cursor and no selection. The viewer has just put the cursor on the
    /// first hunk in view.
    NoCursor,
    /// Line mode is on and the selected lines are all unchanged context.
    NoChangedLines,
    /// A hunk or line operation was asked for while the pane shows the whole
    /// file, a rendered document or an image, none of which has hunks.
    NotInDiff,
    /// The rendered view was asked for on a file that has none.
    NotRenderable,
    /// A hunk or line operation was asked for while whitespace changes are
    /// left out of the diff, whose hunks are then not the ones a patch is
    /// built from.
    WhitespaceIgnored,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictResolution {
    SaveMerged {
        path: String,
        content: Vec<u8>,
        mode: u32,
        snapshot: ConflictSnapshot,
    },
    UseOurs {
        path: String,
        snapshot: ConflictSnapshot,
    },
    UseTheirs {
        path: String,
        snapshot: ConflictSnapshot,
    },
    StageWorkingTree {
        path: String,
        snapshot: ConflictSnapshot,
    },
    OpenInEditor {
        path: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffDisplayMode {
    #[default]
    Unified,
    SideBySide,
    ThreeWay,
}

/// An operation the diff viewer can offer over the content it is showing.
///
/// Which of these are available is a property of the content's provenance
/// alone, and [`DiffSource::operations`] is the single place that decides it.
/// A mutable working-tree source can be staged, unstaged or discarded; content from
/// anywhere else — a commit, a stash, a comparison of two revisions — cannot,
/// but its changes can be applied to or reverted in the working tree, which are
/// the hunk-level equivalents of a cherry-pick and a revert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffOperation {
    /// Move working-tree content into the index.
    Stage,
    /// Move index content back out to the working tree.
    Unstage,
    /// Take a working-tree change out of the file, back to what is staged.
    Discard,
    /// Write this source's version of the content into the working tree.
    Apply,
    /// Take this source's change back out of the working tree.
    Revert,
}

impl DiffOperation {
    /// Full name of the per-hunk operation, for the hunk header button's tooltip.
    pub fn hunk_button_label(self) -> SharedString {
        match self {
            DiffOperation::Stage => t!("diff.op.stage_hunk"),
            DiffOperation::Unstage => t!("diff.op.unstage_hunk"),
            DiffOperation::Discard => t!("diff.op.discard_hunk"),
            DiffOperation::Apply => t!("diff.op.apply_hunk"),
            DiffOperation::Revert => t!("diff.op.revert_hunk"),
        }
    }

    /// Short label used inside the already-scoped hunk header.
    pub fn compact_hunk_button_label(self) -> SharedString {
        match self {
            DiffOperation::Stage => t!("diff.op.stage"),
            DiffOperation::Unstage => t!("diff.op.unstage"),
            DiffOperation::Discard => t!("diff.op.discard"),
            DiffOperation::Apply => t!("diff.op.apply"),
            DiffOperation::Revert => t!("diff.op.revert"),
        }
    }

    /// What the operation does to `selection`, for buttons and menu entries
    /// that act on a selection rather than on a given hunk.
    pub fn selection_label(self, selection: &DiffSelection) -> SharedString {
        match selection {
            DiffSelection::Hunks(hunks) if hunks.len() == 1 => self.hunk_button_label(),
            DiffSelection::Hunks(hunks) => match self {
                DiffOperation::Stage => tp!("diff.op.stage_hunks", hunks.len()),
                DiffOperation::Unstage => tp!("diff.op.unstage_hunks", hunks.len()),
                DiffOperation::Discard => tp!("diff.op.discard_hunks", hunks.len()),
                DiffOperation::Apply => tp!("diff.op.apply_hunks", hunks.len()),
                DiffOperation::Revert => tp!("diff.op.revert_hunks", hunks.len()),
            },
            DiffSelection::Lines(lines) => match self {
                DiffOperation::Stage => tp!("diff.op.stage_lines", lines.len()),
                DiffOperation::Unstage => tp!("diff.op.unstage_lines", lines.len()),
                DiffOperation::Discard => tp!("diff.op.discard_lines", lines.len()),
                DiffOperation::Apply => tp!("diff.op.apply_lines", lines.len()),
                DiffOperation::Revert => tp!("diff.op.revert_lines", lines.len()),
            },
        }
    }

    /// Label for the whole-file entry in the diff viewer's file menu.
    pub fn file_menu_label(self) -> SharedString {
        match self {
            DiffOperation::Stage => t!("diff.op.stage_file"),
            DiffOperation::Unstage => t!("diff.op.unstage_file"),
            DiffOperation::Discard => t!("diff.op.discard_file"),
            DiffOperation::Apply => t!("diff.op.apply_file"),
            DiffOperation::Revert => t!("diff.op.revert_file"),
        }
    }

    /// The *default* key that invokes this operation while the diff viewer has
    /// focus, for hints and element ids.
    ///
    /// A hint rather than a lookup: the binding lives in the `commands!` registry
    /// in `rgitui_workspace`, which sits above this crate and so cannot be named
    /// from here, and the user may have rebound it.
    pub fn key(self) -> &'static str {
        match self {
            DiffOperation::Stage => "s",
            DiffOperation::Unstage => "u",
            DiffOperation::Discard => "x",
            DiffOperation::Apply => "a",
            DiffOperation::Revert => "r",
        }
    }

    /// True for the two operations that move content between the working tree
    /// and the index without editing any file.
    pub fn is_staging(self) -> bool {
        matches!(self, DiffOperation::Stage | DiffOperation::Unstage)
    }

    /// True for the operations that rewrite files on disk. Callers must put
    /// these on the undo stack, since nothing else records the previous contents.
    pub fn writes_files(self) -> bool {
        matches!(
            self,
            DiffOperation::Discard | DiffOperation::Apply | DiffOperation::Revert
        )
    }

    /// True for the operations that take a change out of a file on disk.
    pub fn removes_changes(self) -> bool {
        matches!(self, DiffOperation::Discard | DiffOperation::Revert)
    }

    /// The git-layer action on a working-tree or index diff, or `None` for the
    /// two operations on content from elsewhere.
    pub fn partial_action(self) -> Option<PartialAction> {
        match self {
            DiffOperation::Stage => Some(PartialAction::Stage),
            DiffOperation::Unstage => Some(PartialAction::Unstage),
            DiffOperation::Discard => Some(PartialAction::Discard),
            DiffOperation::Apply | DiffOperation::Revert => None,
        }
    }

    /// The git-layer direction this operation runs in, or `None` for those on a
    /// working-tree or index diff, which have no revisions to patch from.
    pub fn patch_direction(self) -> Option<WorktreePatchDirection> {
        match self {
            DiffOperation::Stage | DiffOperation::Unstage | DiffOperation::Discard => None,
            DiffOperation::Apply => Some(WorktreePatchDirection::Apply),
            DiffOperation::Revert => Some(WorktreePatchDirection::Revert),
        }
    }
}

/// Where the content currently shown in the diff viewer came from.
///
/// Staged versus unstaged is a property of the two mutable sources only. A
/// commit, stash or revision pair has no such distinction — its content is
/// already recorded — so it carries the revision it came from instead, and
/// offers no staging.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DiffSource {
    /// Unstaged working-tree changes (index → workdir). Can be staged.
    Worktree,
    /// Staged changes (HEAD → index). Can be unstaged.
    Index,
    /// A file inside a commit, identified by its hex OID.
    Commit(String),
    /// A file inside a stash entry, identified by the stash commit's hex OID.
    Stash(String),
    /// The difference between two arbitrary revisions, `from` → `to`, as any
    /// branch-comparison view would produce. Applying brings `to`'s content
    /// into the working tree; reverting restores `from`'s.
    ///
    /// A commit diff carries [`Self::Commit`] rather than this, so that it can be
    /// identified by OID for caching and blame; both resolve to a tree pair in
    /// [`Self::patch_source`], so apply and revert treat them identically.
    Compare { from: String, to: String },
    /// What the checkout at `checkout` holds that `base` does not, the
    /// uncommitted work in its working tree included: `base` → the files on
    /// disk there.
    ///
    /// One end is a working tree, which no revision names, so there is no
    /// tree pair to generate a patch from. A patch made from `base` and the
    /// checkout's `HEAD` would be of other content than the rows on screen,
    /// and a hunk picked from those rows would land on the wrong lines of it:
    /// this content is read, not applied or reverted.
    Checkout { base: String, checkout: PathBuf },
}

impl DiffSource {
    /// Build the matching mutable source from the sidebar's `staged` flag.
    pub fn working_tree(staged: bool) -> Self {
        if staged {
            DiffSource::Index
        } else {
            DiffSource::Worktree
        }
    }

    /// Every operation this content supports, in the order the UI offers them.
    pub fn operations(&self) -> &'static [DiffOperation] {
        match self {
            DiffSource::Worktree => &[DiffOperation::Stage, DiffOperation::Discard],
            DiffSource::Index => &[DiffOperation::Unstage],
            DiffSource::Commit(_) | DiffSource::Stash(_) | DiffSource::Compare { .. } => {
                &[DiffOperation::Apply, DiffOperation::Revert]
            }
            DiffSource::Checkout { .. } => &[],
        }
    }

    /// Whether `operation` is available for this content.
    pub fn offers(&self, operation: DiffOperation) -> bool {
        self.operations().contains(&operation)
    }

    /// The staging operation this content supports, or `None` when it is not
    /// mutable working-tree content.
    pub fn staging_action(&self) -> Option<DiffOperation> {
        self.operations()
            .iter()
            .copied()
            .find(|operation| operation.is_staging())
    }

    /// True when the content is a snapshot from outside the working tree, so it
    /// has no staged/unstaged distinction and cannot be staged or unstaged.
    pub fn is_historical(&self) -> bool {
        self.staging_action().is_none()
    }

    /// The commit-like OID backing this content, if any. Used for the display
    /// cache key, the `DiffChanged` payload, and blame/history view caching.
    ///
    /// A comparison has no single commit to attribute lines to — its endpoints
    /// may be branch names rather than OIDs — so it reports `None` and is
    /// treated like working-tree content by the blame/history prefetch.
    pub fn commit_id(&self) -> Option<&str> {
        match self {
            DiffSource::Worktree
            | DiffSource::Index
            | DiffSource::Compare { .. }
            | DiffSource::Checkout { .. } => None,
            DiffSource::Commit(oid) | DiffSource::Stash(oid) => Some(oid),
        }
    }

    /// Short label naming the revision (or pair) this content came from, for
    /// menu entries and tooltips. `None` for working-tree content, which has no
    /// revision to name.
    pub fn revision_label(&self) -> Option<String> {
        match self {
            DiffSource::Worktree | DiffSource::Index => None,
            DiffSource::Commit(oid) | DiffSource::Stash(oid) => {
                Some(oid[..7.min(oid.len())].to_string())
            }
            DiffSource::Compare { from, to } => Some(format!("{from}...{to}")),
            DiffSource::Checkout { base, checkout } => Some(format!(
                "{}...{}",
                &base[..7.min(base.len())],
                checkout_name(checkout)
            )),
        }
    }

    /// The tree pair an apply or revert should be generated from, or `None` for
    /// content with a working tree at one end: the mutable sources, which
    /// support staging instead, and a checkout's uncommitted work.
    pub fn patch_source(&self) -> Option<WorktreePatchSource> {
        match self {
            DiffSource::Worktree | DiffSource::Index | DiffSource::Checkout { .. } => None,
            DiffSource::Commit(oid) | DiffSource::Stash(oid) => git2::Oid::from_str(oid)
                .ok()
                .map(WorktreePatchSource::Commit),
            DiffSource::Compare { from, to } => Some(WorktreePatchSource::Compare {
                from: from.clone(),
                to: to.clone(),
            }),
        }
    }

    /// Why `requested` cannot be performed on this content, as an actionable
    /// sentence, or `None` when the request is valid.
    ///
    /// The viewer already hides the affordances that would produce an invalid
    /// request, so this is a backstop for the case where the displayed content
    /// changes between a click being painted and being delivered.
    pub fn reject_operation(&self, requested: DiffOperation) -> Option<String> {
        if self.offers(requested) {
            return None;
        }
        match (self, requested) {
            (DiffSource::Worktree, DiffOperation::Unstage) => {
                Some("These changes are not staged yet — press s to stage them first.".to_string())
            }
            (DiffSource::Index, DiffOperation::Stage) => {
                Some("These changes are already staged — press u to unstage them.".to_string())
            }
            (DiffSource::Index, DiffOperation::Discard) => Some(
                "These changes are staged — press u to unstage them before discarding them."
                    .to_string(),
            ),
            // A mutable source asked to apply or revert: that content is
            // already in the working tree, so there is nothing to bring in.
            (DiffSource::Worktree | DiffSource::Index, _) => Some(
                "These changes are already in your working tree — use s or u to move them \
                 between the index and the working tree."
                    .to_string(),
            ),
            (DiffSource::Commit(oid), _) => Some(format!(
                "Commit {} is already committed and cannot be staged — press a to apply its \
                 changes to your working tree, or select the file under Staged or Unstaged in \
                 the sidebar.",
                &oid[..7.min(oid.len())]
            )),
            (DiffSource::Stash(_), _) => Some(
                "Stashed changes cannot be staged directly — press a to apply them to your \
                 working tree, or pop the stash and stage it from the sidebar."
                    .to_string(),
            ),
            (DiffSource::Compare { from, to }, _) => Some(format!(
                "{from}...{to} is a comparison of two revisions and cannot be staged — press a \
                 to apply its changes to your working tree instead."
            )),
            (DiffSource::Checkout { checkout, .. }, _) => Some(format!(
                "This review includes uncommitted changes in {}, which can be read here but \
                 not staged, applied or reverted — commit them there, then review it again.",
                checkout_name(checkout)
            )),
        }
    }

    /// Badge shown in the diff viewer header. Content from outside the working
    /// tree is labelled by its origin rather than by a staged/unstaged state it
    /// does not have.
    pub fn badge(&self) -> (SharedString, Color) {
        match self {
            DiffSource::Worktree => (t!("diff.badge.unstaged"), Color::Modified),
            DiffSource::Index => (t!("diff.badge.staged"), Color::Added),
            DiffSource::Commit(oid) => (
                t!("diff.badge.committed_in", commit = short_oid(oid)),
                Color::Muted,
            ),
            DiffSource::Stash(_) => (t!("diff.badge.stashed"), Color::Muted),
            DiffSource::Compare { .. } | DiffSource::Checkout { .. } => {
                (t!("diff.badge.compared"), Color::Muted)
            }
        }
    }
}

/// The first characters of a commit id, as many as the rest of the app shows.
fn short_oid(oid: &str) -> &str {
    oid.get(..7).unwrap_or(oid)
}

/// A checkout as a message names it: its directory, or the whole path when
/// it has no last component.
fn checkout_name(checkout: &Path) -> String {
    checkout.file_name().map_or_else(
        || checkout.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[derive(Clone)]
enum DisplayRow {
    HunkHeader {
        header: String,
        context_name: String,
        hunk_index: usize,
    },
    Line {
        old_num: Option<usize>,
        new_num: Option<usize>,
        styled: StyledLine,
        kind: DisplayLineKind,
    },
    /// Piece `chunk` of the rest of the cut-short line above, shown because
    /// the reader asked for the whole line.
    Continuation {
        text: SharedString,
        kind: DisplayLineKind,
        chunk: u32,
    },
    /// git's "\ No newline at end of file" about the line above, a line of
    /// the kind given.
    NoNewline { kind: DisplayLineKind },
}

#[derive(Clone)]
enum SideBySideRow {
    HunkHeader {
        header: String,
        context_name: String,
        hunk_index: usize,
    },
    Pair {
        left_num: Option<usize>,
        left_styled: StyledLine,
        left_kind: SideBySideLineKind,
        right_num: Option<usize>,
        right_styled: StyledLine,
        right_kind: SideBySideLineKind,
    },
    /// Piece `chunk` of the rest of a cut-short line in the pair above. A
    /// side with nothing more to show has empty text.
    Continuation {
        left: SharedString,
        left_kind: SideBySideLineKind,
        right: SharedString,
        right_kind: SideBySideLineKind,
        chunk: u32,
    },
    /// git's "\ No newline at end of file" about the last line of the old
    /// side (`left`), the new side (`right`), or both, in the rows above.
    NoNewline { left: bool, right: bool },
}

#[derive(Clone, Copy, PartialEq)]
enum SideBySideLineKind {
    Context,
    Addition,
    Deletion,
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ThreeWayLineKind {
    Unchanged,
    Conflict,
    Resolved,
    /// Words in place of content: a side that is deleted or binary, or a
    /// result not chosen yet.
    Placeholder,
    /// Room beside another column's longer text.
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConflictChoice {
    Ours,
    Theirs,
    BothOursFirst,
    BothTheirsFirst,
}

fn assemble_text_resolution(
    diff: &ThreeWayFileDiff,
    choices: &[Option<ConflictChoice>],
) -> Option<Vec<u8>> {
    if !diff.supports_text_resolution() || choices.len() != diff.conflict_count() {
        return None;
    }

    let mut content = Vec::new();
    let mut conflict_index = 0;
    for section in &diff.sections {
        match section {
            MergeSection::Resolved(bytes) => content.extend_from_slice(bytes),
            MergeSection::Conflict { ours, theirs, .. } => {
                match choices.get(conflict_index).copied().flatten()? {
                    ConflictChoice::Ours => content.extend_from_slice(ours),
                    ConflictChoice::Theirs => content.extend_from_slice(theirs),
                    ConflictChoice::BothOursFirst => {
                        content.extend_from_slice(ours);
                        content.extend_from_slice(theirs);
                    }
                    ConflictChoice::BothTheirsFirst => {
                        content.extend_from_slice(theirs);
                        content.extend_from_slice(ours);
                    }
                }
                conflict_index += 1;
            }
        }
    }
    Some(content)
}

/// Choices made in a conflict that has not been saved, kept while another file
/// is on screen. They are given back only to the very same conflict.
struct ConflictDraft {
    path: PathBuf,
    snapshot: ConflictSnapshot,
    choices: Vec<Option<ConflictChoice>>,
}

/// The most files whose unsaved choices are kept; each holds a copy of its
/// file as it was on disk.
const MAX_CONFLICT_DRAFTS: usize = 32;

fn conflict_progress_label(unresolved: usize, total: usize) -> SharedString {
    match (unresolved, total) {
        (0, total) => t!("diff.conflict.progress.done", total = total),
        (unresolved, total) if unresolved == total => {
            t!("diff.conflict.progress.none", total = total)
        }
        (unresolved, total) => t!(
            "diff.conflict.progress.some",
            resolved = total - unresolved,
            remaining = unresolved
        ),
    }
}

/// A key as the rest of the app spells it in hints: a single letter in capitals.
fn key_hint(key: &str) -> SharedString {
    key.to_uppercase().into()
}

/// The save-and-stage shortcut, spelled for this platform.
const CONFLICT_SAVE_KEY: &str = if cfg!(target_os = "macos") {
    "Cmd+Enter"
} else {
    "Ctrl+Enter"
};

fn next_line_number(counter: &mut usize, present: bool) -> Option<usize> {
    present.then(|| {
        let number = *counter;
        *counter += 1;
        number
    })
}

/// What a conflict's header row says about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConflictDetail {
    Binary,
    SpecialFile,
    ModifyDelete,
    Resolved,
    Unresolved,
}

impl ConflictDetail {
    fn label(self) -> SharedString {
        match self {
            ConflictDetail::Binary => t!("diff.conflict.detail.binary"),
            ConflictDetail::SpecialFile => t!("diff.conflict.detail.special"),
            ConflictDetail::ModifyDelete => t!("diff.conflict.detail.modify_delete"),
            ConflictDetail::Resolved => t!("diff.conflict.detail.resolved"),
            ConflictDetail::Unresolved => t!("diff.conflict.detail.unresolved"),
        }
    }
}

#[derive(Clone)]
enum ThreeWayRow {
    HunkHeader {
        conflict_index: usize,
        conflict_count: usize,
        detail: ConflictDetail,
        choice: Option<ConflictChoice>,
        allow_both: bool,
        /// Whether taking the current or the incoming side deletes the file.
        deletes: (bool, bool),
    },
    Triple {
        left_num: Option<usize>,
        left_styled: StyledLine,
        left_kind: ThreeWayLineKind,
        mid_num: Option<usize>,
        mid_styled: StyledLine,
        mid_kind: ThreeWayLineKind,
        right_num: Option<usize>,
        right_styled: StyledLine,
        right_kind: ThreeWayLineKind,
    },
    /// Piece `chunk` of the rest of a cut-short line in the triple above, one
    /// text per column.
    Continuation {
        texts: [SharedString; 3],
        kinds: [ThreeWayLineKind; 3],
        chunk: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayLineKind {
    Context,
    Addition,
    Deletion,
}

/// A deleted or added line waiting for the rest of its block, so the block's
/// deletions and additions can be paired for the word diff.
struct PendingLine {
    /// Its number on its own side.
    number: usize,
    draft: DraftLine,
    ending: LineEnding,
    /// git noted that the line has no newline after it.
    no_newline: bool,
}

/// Note the line endings of a deleted line and the added line paired with
/// it when they differ between CRLF and LF, so a change of line ending alone
/// says what changed. A missing final newline has a row of its own.
fn mark_line_endings(deleted: &mut PendingLine, added: &mut PendingLine) {
    let differs = deleted.ending != added.ending
        && deleted.ending != LineEnding::None
        && added.ending != LineEnding::None;
    if differs {
        deleted.draft.eol = Some(deleted.ending);
        added.draft.eol = Some(added.ending);
    }
}

struct SyntaxAssets {
    syntax_set: SyntaxSet,
}

static SYNTAX_ASSETS: OnceLock<SyntaxAssets> = OnceLock::new();

enum SyntaxLineHighlighter<'h> {
    Plain,
    Syntect {
        syntax_set: &'static SyntaxSet,
        syntax: &'static SyntaxReference,
        /// Built once per diff rather than per line.
        ///
        /// `HighlightLines::new` looks cheap and is not: it constructs a
        /// `Highlighter`, which walks every scope selector in the theme into two
        /// vectors and sorts one of them. Doing that per diff line put a
        /// 100-200 element sort in front of every line of every diff. The
        /// `Highlighter` is a pure function of the theme, so it is shared; only
        /// the parse and highlight state have to be per line.
        highlighter: &'h Highlighter<'h>,
    },
}

/// Cache key for pre-computed display rows. The `source` distinguishes the two
/// mutable working-tree variants from each other and from any commit or stash.
/// `style` is the [`RowStyle::key`] the rows were prepared under, and
/// `options` the options the diff was computed under, so rows of another
/// theme, look or diff are never shown.
/// Content is not part of the key: a cached entry keeps the `FileDiff` it was
/// prepared from, and [`DisplayCache::get`] checks it against the diff asked
/// for wherever the source alone does not settle what the content is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DisplayCacheKey {
    file_path: String,
    style: u64,
    options: DiffContentOptions,
    source: DiffSource,
}

impl DisplayCacheKey {
    fn new(file_path: String, style: u64, options: DiffContentOptions, source: DiffSource) -> Self {
        Self {
            file_path,
            style,
            options,
            source,
        }
    }
}

/// Whether a file's diff from `source` is fixed by the source alone. A commit
/// or stash is named by its object id, so the same path in it always has the
/// same diff; the working tree, the index and a comparison of branch names can
/// change under the same name.
fn source_fixes_content(source: &DiffSource) -> bool {
    matches!(source, DiffSource::Commit(_) | DiffSource::Stash(_))
}

/// Pre-computed display rows cached to avoid redundant syntax highlighting.
struct CachedDisplayRows {
    rows: PreparedDisplayRows,
    source_diff: Arc<FileDiff>,
}

#[derive(Clone)]
struct PreparedDisplayRows {
    display_rows: Arc<Vec<DisplayRow>>,
    sbs_rows: Arc<Vec<SideBySideRow>>,
    /// The styles the rows' colour runs index.
    palette: Palette,
    display_longest_row_ix: usize,
    /// What the rows and the diff they came from hold on the heap, worked out
    /// with the rows rather than on the UI thread when they are cached.
    heap_bytes: usize,
}

const DISPLAY_CACHE_MAX_ENTRIES: usize = 50;

/// The most one viewer's cache of prepared rows may hold, in bytes.
///
/// A prepared line costs its text (cut to [`styled::MAX_LINE_BYTES`]), a dozen bytes
/// per colour run, and its share of the row structs; a diff of a few thousand
/// lines comes to a few megabytes with its source diff. 64 MiB keeps every
/// file of a typical commit and the dozen or so commits around it warm, while
/// one viewer per open tab — inactive tabs release theirs — keeps the total
/// well short of what a laptop notices.
const DISPLAY_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct DisplayCache {
    entries: HashMap<DisplayCacheKey, CachedDisplayRows>,
    recency: VecDeque<DisplayCacheKey>,
    total_bytes: usize,
}

impl DisplayCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.recency.clear();
        self.total_bytes = 0;
    }

    /// The rows prepared for `diff` under `key`. The same `Arc` is the cheap
    /// proof; otherwise a source that fixes its content is trusted, and any
    /// other is compared with the diff the rows came from, so changed content
    /// is a miss rather than stale rows.
    fn get(&mut self, key: &DisplayCacheKey, diff: &Arc<FileDiff>) -> Option<PreparedDisplayRows> {
        let matches = self.entries.get(key).is_some_and(|cached| {
            Arc::ptr_eq(&cached.source_diff, diff)
                || source_fixes_content(&key.source)
                || cached.source_diff.as_ref() == diff.as_ref()
        });
        if !matches {
            // Rows for other content under the same key are no use again.
            self.remove(key);
            return None;
        }

        let result = self.entries.get(key)?.rows.clone();
        self.touch(key);
        Some(result)
    }

    fn insert(&mut self, key: DisplayCacheKey, value: CachedDisplayRows) {
        let cost = value.rows.heap_bytes;
        self.remove(&key);

        // An entry over half the budget is still displayed by the viewer, but
        // retaining it would evict most of the useful cache for one file.
        if cost > DISPLAY_CACHE_MAX_BYTES / 2 {
            return;
        }

        while self.entries.len() >= DISPLAY_CACHE_MAX_ENTRIES
            || self.total_bytes.saturating_add(cost) > DISPLAY_CACHE_MAX_BYTES
        {
            let Some(oldest) = self.recency.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.rows.heap_bytes);
            }
        }

        self.total_bytes += cost;
        self.recency.push_back(key.clone());
        self.entries.insert(key, value);
    }

    fn remove(&mut self, key: &DisplayCacheKey) {
        if let Some(removed) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.rows.heap_bytes);
        }
        self.recency.retain(|existing| existing != key);
    }

    fn touch(&mut self, key: &DisplayCacheKey) {
        self.recency.retain(|existing| existing != key);
        self.recency.push_back(key.clone());
    }
}

/// What a set of prepared rows and the diff behind them hold on the heap.
///
/// Side-by-side rows share their lines' text and runs with the unified rows,
/// so only their own structs and header strings are added for them.
fn prepared_heap_bytes(
    display_rows: &[DisplayRow],
    sbs_rows: &[SideBySideRow],
    palette: &[HighlightStyle],
    diff: &FileDiff,
) -> usize {
    let header_bytes =
        |header: &String, context_name: &String| header.capacity() + context_name.capacity();
    let unified: usize = display_rows
        .iter()
        .map(|row| match row {
            DisplayRow::HunkHeader {
                header,
                context_name,
                ..
            } => header_bytes(header, context_name),
            DisplayRow::Line { styled, .. } => styled.heap_bytes(),
            DisplayRow::Continuation { text, .. } => text.len(),
            DisplayRow::NoNewline { .. } => 0,
        })
        .sum();
    let split: usize = sbs_rows
        .iter()
        .map(|row| match row {
            SideBySideRow::HunkHeader {
                header,
                context_name,
                ..
            } => header_bytes(header, context_name),
            SideBySideRow::Pair { .. }
            | SideBySideRow::Continuation { .. }
            | SideBySideRow::NoNewline { .. } => 0,
        })
        .sum();
    unified
        + split
        + std::mem::size_of_val(display_rows)
        + std::mem::size_of_val(sbs_rows)
        + std::mem::size_of_val(palette)
        + diff.approx_heap_bytes()
}

/// A diff viewer panel that displays file diffs with syntax coloring.
pub struct DiffViewer {
    diff: Option<Arc<FileDiff>>,
    display_mode: DiffDisplayMode,
    file_path: Option<String>,
    /// Provenance of the displayed content. Gates every staging affordance.
    source: DiffSource,
    /// The rows on screen: the prepared rows below, with the pieces of any
    /// line the reader asked to see whole inserted after it.
    display_rows: Arc<Vec<DisplayRow>>,
    sbs_rows: Arc<Vec<SideBySideRow>>,
    three_way_rows: Arc<Vec<ThreeWayRow>>,
    /// The rows as prepared, one per line.
    base_display_rows: Arc<Vec<DisplayRow>>,
    base_sbs_rows: Arc<Vec<SideBySideRow>>,
    base_three_way_rows: Arc<Vec<ThreeWayRow>>,
    /// The styles the diff rows' colour runs index.
    palette: Palette,
    /// The styles the conflict rows' colour runs index: their whitespace
    /// marks, as conflict lines have no syntax colours.
    three_way_palette: Palette,
    /// Cut-short lines the reader asked to see whole.
    expanded_lines: Arc<HashSet<LineKey>>,
    display_longest_row_ix: usize,
    three_way_diff: Option<Arc<ThreeWayFileDiff>>,
    conflict_choices: Vec<Option<ConflictChoice>>,
    /// The choices of conflicts left unsaved, oldest first.
    conflict_drafts: VecDeque<ConflictDraft>,
    /// Said in place of the usual invitation while nothing is shown.
    nothing_left: Option<NothingLeft>,
    /// What [`Self::content_stamped`] was last told.
    content_stamp: Option<u64>,
    /// The conflict to put the cursor on once its rows are ready, and whether
    /// to scroll to it.
    pending_conflict: Option<(usize, bool)>,
    scroll_handle: UniformListScrollHandle,
    /// Variable-height virtualized list state used by wrap-mode rendering.
    /// `gpui::list` caches per-row measurements in a SumTree so only the
    /// visible (plus overdraw) rows render per frame.
    wrap_list_state: ListState,
    focus_handle: FocusHandle,
    highlighted_row: Option<usize>,
    selected_lines: Option<Range<usize>>,
    /// When true, selection tracks individual lines for partial hunk staging.
    /// Kept from file to file, so lines can be staged across several.
    partial_mode: bool,
    selection_anchor: Option<usize>,
    mouse_selecting: bool,
    /// The characters selected in the code, apart from the rows selected in
    /// the gutter: starting either clears the other.
    text_selection: TextSelection,
    /// Where the context menu was opened, while it is open.
    context_menu: Option<gpui::Point<gpui::Pixels>>,
    /// The horizontal scroll both sides of the side-by-side view share when
    /// lines are not wrapped.
    split_scroll: gpui::ScrollHandle,
    /// What rows are prepared with now: the code colours from the theme and
    /// the `syntax_theme` setting, and how lines are drawn.
    row_style: RowStyle,
    /// The diff options as last seen in the settings. The diff on screen was
    /// asked for under them, or a reload under them has been asked for.
    content_options: DiffContentOptions,
    /// The options changed while no diff was on screen to reload: the next
    /// one to arrive was asked for under the old ones and is asked for again.
    reload_pending: bool,
    /// The diff on screen is being read again under new options. Hunk and
    /// line operations wait for it, as they do for refreshed rows.
    reload_in_flight: bool,
    /// Whether the header's View popover is open.
    view_menu_open: bool,
    /// Top item index to restore after a display mode switch.
    pending_scroll_top: Option<usize>,
    /// True while a diff is being fetched in the background. Drives the loading
    /// spinner in place of the content/placeholder states.
    loading: bool,
    /// Whether the loading spinner is on screen. A load that finishes within
    /// [`LOADING_INDICATOR_DELAY`] never shows one, so moving between files does
    /// not flash a spinner for a frame or two.
    loading_indicator_visible: bool,
    /// Identifies the current loading period, so the delayed reveal scheduled by
    /// an earlier one cannot show the spinner for a load that has just begun.
    loading_epoch: u64,
    /// True while the rows on screen belong to the previous version of the
    /// displayed file and its new rows are being prepared.
    rows_stale: bool,
    /// While [`Self::rows_stale`], the diff those rows were made from. Hunk and
    /// line operations are asked for against it, since it is what the user sees.
    drawn_diff: Option<Arc<FileDiff>>,
    /// True for a moment after the header's copy-path button is pressed, so
    /// the button can confirm the copy.
    path_copied: bool,
    /// Set when a diff fetch fails so the viewer can surface the error instead of
    /// silently falling back to the empty placeholder.
    error: Option<String>,
    /// Bounded LRU cache for computed display rows.
    display_cache: DisplayCache,
    /// Whether the header's file-level operations menu is open. It is the mouse
    /// route to whole-file apply/revert, the granularity neither the hunk headers
    /// nor a line selection can express.
    file_menu_open: bool,
    /// Bumped when the selected diff content changes. Workspace-level diff
    /// refreshes use this to reject stale repository results.
    generation: u64,
    /// Independently guards background row preparation. Theme changes and
    /// loading/error states invalidate presentation work without pretending the
    /// selected repository diff changed.
    preparation_generation: u64,
    /// Unified or side by side, kept while a conflict borrows `display_mode`
    /// for the three-way view so the next ordinary diff opens as the last did.
    preferred_layout: DiffDisplayMode,
    /// The `diff.view_mode` setting as last seen, so a change to it in the
    /// settings window is applied and anything else in the settings is not
    /// mistaken for one.
    settings_view_mode: rgitui_settings::DiffViewMode,
    /// Whether the pane shows the change or the whole file.
    view: ContentView,
    /// The view a newly opened file starts in. `view` leaves it for one file
    /// when a search result is revealed in the whole-file view.
    preferred_view: ContentView,
    /// Show Markdown files rendered rather than as source.
    render_markdown: bool,
    /// Show SVG files as their source rather than as a picture.
    svg_as_source: bool,
    /// The file on screen is shown as source whatever the two toggles above
    /// say, because a search result in its text was revealed.
    reveal_as_source: bool,
    /// The displayed file's bytes, as far as they have been asked for.
    content: views::ContentState,
    /// Identifies the content request whose answer is still wanted.
    content_request: u64,
    /// A content request has gone out and not been answered.
    content_in_flight: bool,
    /// Bumped whenever `content` changes, so what is built from it can tell
    /// whether it is still current.
    content_version: u64,
    /// The presentation is being built from `content` on a background thread.
    content_preparing: bool,
    /// Content is being read or prepared. Like `loading`, it only shows a
    /// spinner once it has lasted [`LOADING_INDICATOR_DELAY`].
    content_working: bool,
    content_indicator_visible: bool,
    content_epoch: u64,
    /// The whole-file view's rows.
    file: file_view::FileRows,
    /// The content version and [`RowStyle::key`] `file` was built from.
    file_built_from: Option<(u64, u64)>,
    /// The content version and style rows are being built from now, so a
    /// second request for the same rows does not restart the work.
    file_building: Option<(u64, u64)>,
    /// Why the whole-file view has no rows, when the content is loaded and
    /// that is the reason.
    file_issue: Option<views::TextIssue>,
    /// `file` shows the version a deletion removed.
    file_shows_old_side: bool,
    /// Guards background preparation of `file`.
    file_generation: u64,
    /// Scroll state of the whole-file view, apart from the diff's so each
    /// keeps its place while the other is on screen.
    file_scroll_handle: UniformListScrollHandle,
    file_list_state: ListState,
    /// A line to bring into view once the whole-file rows exist.
    pending_file_anchor: Option<views::ViewAnchor>,
    /// The decoded image, or pair of images, of the file on screen.
    images: image_view::ImagePair,
    /// The content version `images` was decoded from.
    images_built_from: Option<u64>,
    /// Guards background decoding of `images`.
    image_generation: u64,
    /// Fit or actual size; kept from one image to the next.
    image_zoom: ImageZoom,
    /// Scroll state of the before and after panes at actual size.
    image_scroll: [gpui::ScrollHandle; 2],
    /// Where each pane was left after the last sync, so a scroll in either
    /// can be told from the two already agreeing.
    image_scroll_seen: [gpui::Point<gpui::Pixels>; 2],
    /// A drag panning an image: where the pointer went down, and the pane's
    /// scroll offset at that moment.
    image_pan: Option<(gpui::Point<gpui::Pixels>, gpui::Point<gpui::Pixels>)>,
    /// The id given to the most recent content request of any kind.
    last_request_id: u64,
    /// Renders Markdown blocks; installed by the workspace, which owns the
    /// renderer.
    markdown_renderer: Option<std::rc::Rc<dyn MarkdownRenderer>>,
    /// The displayed Markdown file as paired, renderable blocks.
    prose: prose::ProseDocument,
    /// The content version `prose` was built from, and the one being built.
    prose_built_from: Option<u64>,
    prose_building: Option<u64>,
    /// Guards background preparation of `prose` and of its images.
    prose_generation: u64,
    /// Why the file has no rendered form, when that is the reason.
    prose_issue: Option<views::TextIssue>,
    /// Scroll state of the rendered blocks, whose heights vary.
    prose_list_state: ListState,
    /// Images the rendered document embeds from the repository.
    prose_images: prose::EmbeddedImages,
    /// Requests for those images still out, by request id.
    embedded_requests: HashMap<u64, String>,
    /// A source line to bring to the top once the rendered rows exist.
    pending_prose_line: Option<usize>,
}

/// Whether two file diffs would render identically. Used to skip a refresh that
/// would only churn viewer state (cleared selection / reset scroll) with no
/// visible change. Compares the actual hunk content — not just hunk/line counts —
/// so an in-place edit that preserves counts is still detected as a change.
fn file_diffs_render_equal(a: &FileDiff, b: &FileDiff) -> bool {
    a.kind == b.kind
        && a.additions == b.additions
        && a.deletions == b.deletions
        && a.hunks == b.hunks
}

/// How long a load may run before the viewer shows a spinner for it.
const LOADING_INDICATOR_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

/// What the control after a cut-short line acts on: the line `key`, whose row
/// is `row` in `view`'s rows on screen.
struct LineToggle {
    view: WeakEntity<DiffViewer>,
    key: LineKey,
    row: usize,
}

/// Word-level changes are marked only between lines of at most this many
/// tokens a side: the comparison is quadratic in them.
const WORD_DIFF_MAX_TOKENS: usize = 100;

/// Character-level changes are found only between lines of at most this many
/// characters a side, for the same reason.
const CHAR_DIFF_MAX_CHARS: usize = 400;

/// The byte ranges that changed in an old line and in the new line paired
/// with it.
type WordSpans = (Vec<Range<usize>>, Vec<Range<usize>>);

/// The stretch of each line between the start and the end the two share,
/// which is what changed when no word did.
fn differing_middle(old: &str, new: &str) -> WordSpans {
    let prefix = old
        .char_indices()
        .zip(new.chars())
        .find(|((_, a), b)| a != b)
        .map_or(old.len().min(new.len()), |((ix, _), _)| ix);
    // Only on character boundaries, and never into the shared start.
    let suffix = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>();
    let span = |text: &str| {
        let range = prefix..text.len() - suffix;
        if range.is_empty() {
            Vec::new()
        } else {
            vec![range]
        }
    };
    (span(old), span(new))
}

/// `row` kept inside a list that now has `row_count` rows.
fn clamp_row(row: Option<usize>, row_count: usize) -> Option<usize> {
    match row {
        Some(_) if row_count == 0 => None,
        Some(row) => Some(row.min(row_count - 1)),
        None => None,
    }
}

/// The unified row showing new-side line `line`, or else the row whose
/// new-side line is closest to it.
fn nearest_new_line_row(rows: &[DisplayRow], line: usize) -> Option<usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(ix, row)| match row {
            DisplayRow::Line {
                new_num: Some(number),
                ..
            } => Some((ix, number.abs_diff(line))),
            _ => None,
        })
        .min_by_key(|(_, distance)| *distance)
        .map(|(ix, _)| ix)
}

/// A row's background with the selection or cursor tint laid over its own
/// colour, so a selected or cursor-highlighted deletion still reads as one.
fn row_background(
    base: gpui::Hsla,
    selected: bool,
    cursor: bool,
    selection: gpui::Hsla,
    cursor_tint: gpui::Hsla,
) -> gpui::Hsla {
    if selected {
        base.blend(selection)
    } else if cursor {
        base.blend(cursor_tint)
    } else {
        base
    }
}

/// The changed lines picked in line mode, and the hunks they are in.
#[derive(Clone)]
pub(crate) struct PickedLines {
    hunks: Vec<usize>,
    lines: LineSelection,
}

/// Colours for [`hunk_action_group`], read once per render.
#[derive(Clone, Copy)]
struct HunkActionColors {
    border: gpui::Hsla,
    background: gpui::Hsla,
    /// Laid under a file-rewriting action while the pointer is on it.
    destructive_hover: gpui::Hsla,
}

/// The buttons at the right of a hunk header, one per operation the content
/// offers, in a small bordered group so they read as controls rather than as
/// more of the header's text (after Zed's hunk controls). They fit the header
/// row at the smallest button size and carry their key in the tooltip.
/// Discard and Revert take the change back out of files on disk, so they turn
/// the error colour under the pointer — the warning arrives before the click, not after.
///
/// While whitespace is ignored the buttons are disabled and say why: the
/// hunks on screen are not the ones a patch is built from.
///
/// With lines `picked` in the hunk the buttons act on those, and say so.
fn hunk_action_group(
    view: &WeakEntity<DiffViewer>,
    operations: &'static [DiffOperation],
    hunk_index: usize,
    picked: Option<&DiffSelection>,
    id_prefix: &'static str,
    colors: HunkActionColors,
    blocked: bool,
) -> gpui::Div {
    let pressed = view.clone();
    let mut group = div()
        .h_flex()
        // A press on the header row selects it, which would drop the picked
        // lines before the button acts on them.
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            pressed.update(cx, |this, cx| this.focus(window, cx)).ok();
        })
        .flex_shrink_0()
        .items_center()
        .gap_0p5()
        .p_px()
        .rounded_small()
        .border_1()
        .border_color(colors.border)
        .bg(colors.background);
    for &operation in operations {
        let view = view.clone();
        let destructive_hover = colors.destructive_hover;
        let (label, description) = match picked {
            Some(picked) => {
                let label = operation.selection_label(picked);
                (label.clone(), label)
            }
            None => (
                operation.compact_hunk_button_label(),
                operation.hunk_button_label(),
            ),
        };
        let button = Button::new(
            SharedString::from(format!("{id_prefix}-{}-{hunk_index}", operation.key())),
            label,
        )
        .size(ButtonSize::None)
        .style(ButtonStyle::Subtle)
        .color(Color::Muted)
        .disabled(blocked);
        let button = if blocked {
            button.tooltip(t!("diff.ignore_whitespace.blocked"))
        } else {
            button
                .tooltip_fn(rgitui_ui::Tooltip::with_shortcut(
                    description,
                    key_hint(operation.key()),
                ))
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    view.update(cx, |this, cx| {
                        this.request_hunk_operation(operation, hunk_index, cx);
                    })
                    .ok();
                })
        };
        group = group.child(
            div()
                .rounded_small()
                .when(!blocked && operation.removes_changes(), |wrapper| {
                    wrapper.hover(move |style| style.bg(destructive_hover))
                })
                .child(button),
        );
    }
    group
}

/// Whether what `handle` scrolls was wider than its viewport when last drawn.
pub(crate) fn overflows_sideways(handle: &gpui::ScrollHandle) -> bool {
    handle.max_offset().x > px(0.)
}

/// A gutter line number, or nothing for the side a line does not exist on.
fn line_number_label(number: Option<usize>) -> SharedString {
    number.map(|n| n.to_string().into()).unwrap_or_default()
}

/// A failure message in the quiet centred form of [`EmptyState`], with its
/// icon in the error colour, which `EmptyState` keeps muted.
fn error_message(title: SharedString, detail: SharedString) -> gpui::Div {
    // Sized to its text but never wider than the column: without `min_w_0` a
    // flex item will not shrink below its unwrapped text, and a narrow column
    // would push the message out over the neighbouring panels.
    div()
        .v_flex()
        .min_w_0()
        .max_w_full()
        .gap_1()
        .items_center()
        .text_center()
        .child(
            div().pb_1().child(
                Icon::new(IconName::AlertTriangle)
                    .size(IconSize::Medium)
                    .color(Color::Error),
            ),
        )
        .child(Label::new(title).size(LabelSize::Small).color(Color::Muted))
        .child(
            Label::new(detail)
                .size(LabelSize::XSmall)
                .color(Color::Placeholder),
        )
}

/// Names the header's line counts as one file's from one source, so they
/// count when that file changes under the reader and appear as they are when
/// another file, or the same path in another commit, is opened.
fn line_count_id(source: &DiffSource, path: Option<&str>) -> ElementId {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    path.hash(&mut hasher);
    ElementId::NamedInteger("diff-line-count".into(), hasher.finish())
}

/// `path` split into its file name and the directory holding it (empty for a
/// file at the repository root).
fn split_file_path(path: &str) -> (&str, &str) {
    match path.rfind(['/', '\\']) {
        Some(ix) => (&path[ix + 1..], &path[..ix]),
        None => (path, ""),
    }
}

/// The icon and colour the sidebar and the commit file list use for a change
/// of this kind, so the diff header names the file the same way.
fn file_change_icon(kind: FileChangeKind) -> (IconName, Color) {
    match kind {
        FileChangeKind::Added | FileChangeKind::Untracked => (IconName::FileAdded, Color::Added),
        FileChangeKind::Modified => (IconName::FileModified, Color::Modified),
        FileChangeKind::Deleted => (IconName::FileDeleted, Color::Deleted),
        FileChangeKind::Renamed => (IconName::FileRenamed, Color::Renamed),
        FileChangeKind::Copied => (IconName::FileRenamed, Color::Info),
        FileChangeKind::TypeChange => (IconName::FileModified, Color::Warning),
        FileChangeKind::Conflicted => (IconName::FileConflict, Color::Conflict),
    }
}

/// The diff layout the `diff_view_mode` setting asks for.
fn layout_for_setting(mode: rgitui_settings::DiffViewMode) -> DiffDisplayMode {
    match mode {
        rgitui_settings::DiffViewMode::Unified => DiffDisplayMode::Unified,
        rgitui_settings::DiffViewMode::SideBySide => DiffDisplayMode::SideBySide,
    }
}

fn should_apply_prepared(current_generation: u64, prepared_generation: u64) -> bool {
    current_generation == prepared_generation
}

/// Index of the row at the top edge of a uniform list whose rows total
/// `content_height`, scrolled by `scroll_offset_y` (negative once scrolled down).
fn uniform_first_visible_row(scroll_offset_y: f32, content_height: f32, row_count: usize) -> usize {
    if row_count == 0 || content_height <= 0.0 {
        return 0;
    }
    let row_height = content_height / row_count as f32;
    let row = (-scroll_offset_y / row_height).floor().max(0.0) as usize;
    row.min(row_count - 1)
}

impl EventEmitter<DiffViewerEvent> for DiffViewer {}

impl DiffViewer {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // Rendered Markdown colours code blocks while drawing, on the UI
        // thread, so the grammars it needs are loaded ahead of it.
        highlight::preload_syntax_assets(cx);
        // The theme and accent colour code through the derived syntax colours,
        // so a change to either prepares the rows again.
        cx.observe_global::<ThemeState>(|this: &mut Self, cx| {
            this.restyle(cx);
        })
        .detach();
        cx.observe_global::<SettingsState>(|this: &mut Self, cx| {
            this.apply_settings(cx);
        })
        .detach();
        // A conflict's placeholder rows (a deleted side, an unresolved result)
        // are words built with the rows, so a new language rebuilds them.
        cx.observe_global::<rgitui_i18n::ActiveLanguage>(|this: &mut Self, cx| {
            this.rebuild_three_way_rows(cx);
        })
        .detach();
        // A closed tab must not leave its image's texture in the window's atlas.
        cx.on_release(|this: &mut Self, cx| {
            image_view::release_textures(std::mem::take(&mut this.images), cx);
            let embedded = std::mem::take(&mut this.prose_images);
            image_view::release_renders(embedded.values().cloned().collect(), cx);
        })
        .detach();
        let diff_settings = &cx.global::<SettingsState>().settings().diff;
        let settings_view_mode = diff_settings.view_mode;
        let content_options = diff_settings.content_options();
        let layout = layout_for_setting(settings_view_mode);
        let row_style = RowStyle::current(cx);
        highlight::set_active_style(Arc::clone(&row_style.syntax));
        let focus_handle = cx.focus_handle();
        // A side-by-side row holds two versions of a line; a selection takes
        // its text from one of them.
        let text_selection = TextSelection::new(focus_handle.clone());
        text_selection.confine_to_scope(true);

        Self {
            text_selection,
            context_menu: None,
            split_scroll: gpui::ScrollHandle::new(),
            diff: None,
            display_mode: layout,
            preferred_layout: layout,
            settings_view_mode,
            view: ContentView::Changes,
            preferred_view: ContentView::Changes,
            render_markdown: false,
            svg_as_source: false,
            reveal_as_source: false,
            content: views::ContentState::Unloaded,
            content_request: 0,
            content_in_flight: false,
            content_version: 0,
            content_preparing: false,
            content_working: false,
            content_indicator_visible: false,
            content_epoch: 0,
            file: file_view::FileRows::default(),
            file_built_from: None,
            file_building: None,
            file_issue: None,
            file_shows_old_side: false,
            file_generation: 0,
            file_scroll_handle: UniformListScrollHandle::new(),
            file_list_state: ListState::new(0, ListAlignment::Top, px(200.)),
            pending_file_anchor: None,
            images: image_view::ImagePair::default(),
            images_built_from: None,
            image_generation: 0,
            image_zoom: ImageZoom::Fit,
            image_scroll: image_view::image_scroll_handles(),
            image_scroll_seen: Default::default(),
            image_pan: None,
            last_request_id: 0,
            markdown_renderer: None,
            prose: prose::ProseDocument::default(),
            prose_built_from: None,
            prose_building: None,
            prose_generation: 0,
            prose_issue: None,
            prose_list_state: ListState::new(0, ListAlignment::Top, px(600.)),
            prose_images: prose::EmbeddedImages::default(),
            embedded_requests: HashMap::new(),
            pending_prose_line: None,
            file_path: None,
            source: DiffSource::Worktree,
            display_rows: Arc::new(Vec::new()),
            sbs_rows: Arc::new(Vec::new()),
            three_way_rows: Arc::new(Vec::new()),
            base_display_rows: Arc::new(Vec::new()),
            base_sbs_rows: Arc::new(Vec::new()),
            base_three_way_rows: Arc::new(Vec::new()),
            palette: Palette::default(),
            three_way_palette: Palette::default(),
            expanded_lines: Arc::default(),
            display_longest_row_ix: 0,
            three_way_diff: None,
            conflict_choices: Vec::new(),
            conflict_drafts: VecDeque::new(),
            nothing_left: None,
            content_stamp: None,
            pending_conflict: None,
            scroll_handle: UniformListScrollHandle::new(),
            wrap_list_state: ListState::new(0, ListAlignment::Top, px(200.)),
            focus_handle,
            highlighted_row: None,
            selected_lines: None,
            partial_mode: false,
            selection_anchor: None,
            mouse_selecting: false,
            row_style,
            content_options,
            reload_pending: false,
            reload_in_flight: false,
            view_menu_open: false,
            pending_scroll_top: None,
            loading: false,
            loading_indicator_visible: false,
            loading_epoch: 0,
            rows_stale: false,
            drawn_diff: None,
            path_copied: false,
            error: None,
            display_cache: DisplayCache::default(),
            file_menu_open: false,
            generation: 0,
            preparation_generation: 0,
        }
    }

    /// Follow the diff settings when they change, in this viewer and every
    /// other: the layout when `diff.view_mode` changes (a layout the user
    /// picked in the viewer stands until then), the rows when the colours or
    /// how lines are drawn change, and the diff itself when the options it is
    /// computed under change.
    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        let diff = &cx.global::<SettingsState>().settings().diff;
        let mode = diff.view_mode;
        let options = diff.content_options();
        if mode != self.settings_view_mode {
            self.settings_view_mode = mode;
            self.set_layout(layout_for_setting(mode), cx);
        }
        if options != self.content_options {
            self.content_options = options;
            self.request_reload(cx);
        }
        self.restyle(cx);
        // Wrapping and line numbers are read as the rows are drawn.
        cx.notify();
    }

    /// Ask for the diff on screen again under the current options. A diff on
    /// its way now was asked for under the old ones, so it is asked for again
    /// once it arrives.
    fn request_reload(&mut self, cx: &mut Context<Self>) {
        // A conflict's regions come from git's merge, which these options do
        // not apply to: its result is what gets written.
        if self.three_way_diff.is_some() || self.display_mode == DiffDisplayMode::ThreeWay {
            return;
        }
        let (Some(path), Some(_)) = (self.file_path.clone(), self.diff.as_ref()) else {
            self.reload_pending = self.loading;
            return;
        };
        self.reload_pending = false;
        // An answer to a request made under the old options is dropped, and
        // hunk operations wait for the rows of the new diff: an index into
        // the old rows can name another hunk under the new options.
        self.generation = self.generation.wrapping_add(1);
        self.reload_in_flight = true;
        cx.emit(DiffViewerEvent::ReloadRequested {
            path,
            source: self.source.clone(),
            generation: self.generation,
        });
        cx.notify();
    }

    /// The options the diff on screen was computed under.
    pub fn content_options(&self) -> DiffContentOptions {
        self.content_options
    }

    /// Lay the diff out unified or side by side, keeping the row at the top
    /// of the pane in view.
    fn set_layout(&mut self, layout: DiffDisplayMode, cx: &mut Context<Self>) {
        self.preferred_layout = layout;
        if self.display_mode == layout || self.display_mode == DiffDisplayMode::ThreeWay {
            return;
        }
        let showing_diff = self.row_set().is_diff();
        if showing_diff {
            self.pending_scroll_top = Some(self.first_visible_row(cx));
        }
        self.display_mode = layout;
        if showing_diff {
            self.sync_wrap_list_state();
            // A unified modification pair is one side-by-side row, so the
            // cursor's index may be past the end of the new rows.
            self.highlighted_row = clamp_row(self.highlighted_row, self.row_count());
            self.selected_lines = None;
            self.selection_anchor = None;
            self.text_selection.clear();
        }
        cx.notify();
    }

    /// Prepare every row again when what rows are prepared with changes: the
    /// UI theme or accent, the `syntax_theme` setting, the word diff or how
    /// lines are drawn. Rows already in the cache under the old style stay
    /// there, ready for a switch back.
    fn restyle(&mut self, cx: &mut Context<Self>) {
        let style = RowStyle::current(cx);
        if style.key() == self.row_style.key() {
            return;
        }
        log::debug!("DiffViewer::restyle");
        highlight::set_active_style(Arc::clone(&style.syntax));
        self.row_style = style;
        // The whole-file rows carry syntax colours too.
        self.prepare_presentation(cx);
        if self.three_way_diff.is_some() {
            self.rebuild_three_way_rows(cx);
            return;
        }
        self.preparation_generation = self.preparation_generation.wrapping_add(1);
        if let (Some(diff), Some(path)) = (self.diff.clone(), self.file_path.clone()) {
            let cache_key = self.cache_key(&path);
            match self.display_cache.get(&cache_key, &diff) {
                Some(cached) => self.apply_prepared_rows(cached, cx),
                None => {
                    self.rows_stale = true;
                    self.spawn_display_preparation(diff, path, cache_key, cx);
                }
            }
        }
        cx.notify();
    }

    /// The key the rows of `path` from the source on screen are cached under
    /// with the current style and options.
    fn cache_key(&self, path: &str) -> DisplayCacheKey {
        DisplayCacheKey::new(
            path.to_string(),
            self.row_style.key(),
            self.content_options,
            self.source.clone(),
        )
    }

    fn spawn_display_preparation(
        &mut self,
        diff: Arc<FileDiff>,
        path: String,
        cache_key: DisplayCacheKey,
        cx: &mut Context<Self>,
    ) {
        let generation = self.preparation_generation;
        let style = self.row_style.clone();
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let diff_for_prepare = Arc::clone(&diff);
            let path_for_prepare = path.clone();
            let prepared = cx
                .background_executor()
                .spawn(async move {
                    Self::prepare_display_rows(&diff_for_prepare, &path_for_prepare, &style)
                })
                .await;

            this.update(cx, |this, cx| {
                if !should_apply_prepared(this.preparation_generation, generation) {
                    return;
                }

                this.display_cache.insert(
                    cache_key,
                    CachedDisplayRows {
                        rows: prepared.clone(),
                        source_diff: Arc::clone(&diff),
                    },
                );
                this.apply_prepared_rows(prepared, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Install freshly prepared rows for the displayed diff, carrying the cursor
    /// over and revealing any line a caller asked for while they were prepared.
    fn apply_prepared_rows(&mut self, prepared: PreparedDisplayRows, cx: &mut Context<Self>) {
        self.base_display_rows = prepared.display_rows;
        self.base_sbs_rows = prepared.sbs_rows;
        self.palette = prepared.palette;
        // A line is known by its place in the diff, which new content can
        // give to a different line.
        self.expanded_lines = Arc::default();
        self.display_rows = Arc::clone(&self.base_display_rows);
        self.sbs_rows = Arc::clone(&self.base_sbs_rows);
        self.display_longest_row_ix = prepared.display_longest_row_ix;
        // A selection names rows by their place, which new rows give to
        // other lines.
        self.text_selection.clear();
        self.loading = false;
        self.loading_indicator_visible = false;
        self.rows_stale = false;
        self.drawn_diff = None;
        self.sync_wrap_list_state();
        self.highlighted_row = clamp_row(self.highlighted_row, self.row_count());
        cx.notify();
    }

    /// Enter the loading state. The spinner itself appears only once the load
    /// has taken longer than [`LOADING_INDICATOR_DELAY`].
    fn begin_loading(&mut self, cx: &mut Context<Self>) {
        self.rows_stale = false;
        self.drawn_diff = None;
        if self.loading {
            return;
        }
        self.loading = true;
        self.loading_indicator_visible = false;
        self.loading_epoch = self.loading_epoch.wrapping_add(1);
        let epoch = self.loading_epoch;
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            cx.background_executor()
                .timer(LOADING_INDICATOR_DELAY)
                .await;
            this.update(cx, |this, cx| {
                if this.loading && this.loading_epoch == epoch {
                    this.loading_indicator_visible = true;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Whether hunk and line operations may act on the rows on screen: they
    /// are diff rows, and the diff they show is known.
    fn rows_are_current(&self) -> bool {
        !self.loading
            && (!self.rows_stale || self.drawn_diff.is_some())
            && !self.reload_in_flight
            && self.row_set().is_diff()
    }

    /// Say why a hunk or line operation cannot run when the pane is not
    /// showing a diff. Returns whether it said so.
    fn report_not_in_diff(&mut self, cx: &mut Context<Self>) -> bool {
        if self.row_set().is_diff() || self.diff.is_none() {
            return false;
        }
        cx.emit(DiffViewerEvent::NothingToActOn(NothingToActOn::NotInDiff));
        true
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    /// Show `diff` of the file at `path`. Passing the `Arc` a commit's diff
    /// already holds shares it rather than copying the file's lines.
    pub fn set_diff(
        &mut self,
        diff: impl Into<Arc<FileDiff>>,
        path: String,
        source: DiffSource,
        cx: &mut Context<Self>,
    ) {
        let diff: Arc<FileDiff> = diff.into();
        log::debug!("DiffViewer::set_diff: path={} source={:?}", path, source);
        // New content for the file already on screen, from the same source: a
        // refresh after staging a hunk or an edit on disk rather than a new
        // selection.
        let is_refresh = self.three_way_diff.is_none()
            && self.display_mode != DiffDisplayMode::ThreeWay
            && self.diff.is_some()
            && self.file_path.as_deref() == Some(path.as_str())
            && self.source == source;
        self.generation = self.generation.wrapping_add(1);
        self.preparation_generation = self.preparation_generation.wrapping_add(1);
        self.error = None;
        // Rows drawn under other options are not ones to act on.
        let read_again = std::mem::take(&mut self.reload_in_flight);
        if !is_refresh || read_again {
            self.drawn_diff = None;
        } else if !self.rows_stale {
            self.drawn_diff = self.diff.clone();
        }
        // Asked for before the options last changed.
        let asked_under_old_options = std::mem::take(&mut self.reload_pending);
        // Showing a standard diff supersedes any active conflict view. Clearing
        // the three-way state here (before the cache-hit early-return) prevents the
        // render match from routing to the stale ThreeWay arm after switching from a
        // conflict file to a normal one.
        if self.three_way_diff.is_some() {
            self.three_way_diff = None;
            self.clear_three_way_rows();
            self.conflict_choices.clear();
        }
        if self.display_mode == DiffDisplayMode::ThreeWay {
            self.display_mode = self.preferred_layout;
        }
        self.diff = Some(Arc::clone(&diff));
        self.file_path = Some(path.clone());
        self.source = source;
        let cache_key = self.cache_key(&path);
        // A refresh keeps the cursor so the next keystroke acts where the user
        // was — pressing `s` again stages the hunk that moved up
        // into the cursor's place. The selection is dropped either way: its rows
        // no longer describe the same lines.
        if !is_refresh {
            self.highlighted_row = None;
        }
        self.selected_lines = None;
        self.selection_anchor = None;
        self.mouse_selecting = false;
        self.file_menu_open = false;
        self.text_selection.clear();
        self.context_menu = None;

        cx.emit(DiffViewerEvent::DiffChanged {
            path: path.clone(),
            commit_id: self.source.commit_id().map(str::to_string),
            generation: self.generation,
            refresh: is_refresh,
        });
        self.content_source_changed(is_refresh, cx);
        if asked_under_old_options {
            self.request_reload(cx);
        }

        if let Some(cached) = self.display_cache.get(&cache_key, &diff) {
            log::debug!("DiffViewer: display_cache hit for path={}", path);
            self.apply_prepared_rows(cached, cx);
            return;
        }

        log::debug!("DiffViewer: display_cache miss for path={}", path);
        if is_refresh {
            // Keep the previous rows on screen until the new ones are ready,
            // instead of blanking the pane between two near-identical frames.
            self.rows_stale = true;
        } else {
            self.begin_loading(cx);
            self.clear_diff_rows();
            self.sync_wrap_list_state();
        }
        cx.notify();
        self.spawn_display_preparation(diff, path, cache_key, cx);
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        log::debug!("DiffViewer::clear");
        self.nothing_left = None;
        self.generation = self.generation.wrapping_add(1);
        self.preparation_generation = self.preparation_generation.wrapping_add(1);
        self.loading = false;
        self.rows_stale = false;
        self.drawn_diff = None;
        self.error = None;
        // Nothing is on its way to be shown any more.
        self.reload_pending = false;
        self.reload_in_flight = false;
        self.diff = None;
        self.file_path = None;
        self.source = DiffSource::Worktree;
        self.display_mode = self.preferred_layout;
        self.clear_diff_rows();
        self.clear_three_way_rows();
        self.three_way_diff = None;
        self.conflict_choices.clear();
        self.highlighted_row = None;
        self.selected_lines = None;
        self.selection_anchor = None;
        self.mouse_selecting = false;
        self.file_menu_open = false;
        self.text_selection.clear();
        self.context_menu = None;
        self.reset_presentation(cx);
        self.sync_wrap_list_state();
        cx.notify();
    }

    /// Clear the viewer after its last file is dealt with, saying so.
    pub fn clear_after(&mut self, finished: NothingLeft, cx: &mut Context<Self>) {
        self.clear(cx);
        self.nothing_left = Some(finished);
    }

    /// Let go of what this viewer keeps only to be quick when it is looked at
    /// again, for a viewer whose tab is not on screen: the rows prepared for
    /// files other than the one shown, and the content read for a whole-file,
    /// rendered or image presentation that is not up. Everything dropped is
    /// rebuilt on demand; the rows of the file shown stay, so the tab comes
    /// back as it was left.
    pub fn release_background_memory(&mut self, cx: &mut Context<Self>) {
        self.display_cache.clear();
        if self.presentation() == views::Presentation::Changes && !self.content_wanted() {
            self.release_content(cx);
        }
    }

    /// Drop the unified and side-by-side rows, prepared and shown.
    fn clear_diff_rows(&mut self) {
        self.display_rows = Arc::default();
        self.sbs_rows = Arc::default();
        self.base_display_rows = Arc::default();
        self.base_sbs_rows = Arc::default();
        self.palette = Palette::default();
        self.expanded_lines = Arc::default();
        self.display_longest_row_ix = 0;
    }

    /// Drop the conflict rows, prepared and shown.
    fn clear_three_way_rows(&mut self) {
        self.three_way_rows = Arc::default();
        self.base_three_way_rows = Arc::default();
        self.expanded_lines = Arc::default();
    }

    /// Install freshly prepared conflict rows. Their lines are numbered as
    /// they are built, so a line shown whole in the old rows is not known in
    /// the new ones.
    fn install_three_way_rows(&mut self, (rows, palette): (Vec<ThreeWayRow>, Palette)) {
        self.base_three_way_rows = Arc::new(rows);
        self.three_way_palette = palette;
        self.three_way_rows = Arc::clone(&self.base_three_way_rows);
        self.expanded_lines = Arc::default();
        self.text_selection.clear();
    }

    /// Show or stop showing the whole of the cut-short line `key`, whose row
    /// is `row` in the rows on screen. The row keeps the cursor.
    fn toggle_line_expansion(&mut self, key: LineKey, row: usize, cx: &mut Context<Self>) {
        let expanded = Arc::make_mut(&mut self.expanded_lines);
        if !expanded.remove(&key) {
            expanded.insert(key);
        }
        self.rebuild_expanded_rows();
        self.selected_lines = None;
        self.selection_anchor = None;
        self.text_selection.clear();
        self.highlighted_row = Some(row.min(self.row_count().saturating_sub(1)));
        self.sync_wrap_list_state();
        cx.notify();
    }

    /// Rebuild the rows on screen from the prepared rows and the lines shown
    /// whole. With none shown whole they are the prepared rows themselves.
    fn rebuild_expanded_rows(&mut self) {
        if self.expanded_lines.is_empty() {
            self.display_rows = Arc::clone(&self.base_display_rows);
            self.sbs_rows = Arc::clone(&self.base_sbs_rows);
            self.three_way_rows = Arc::clone(&self.base_three_way_rows);
        } else {
            let diff = self.diff.as_deref();
            self.display_rows = Arc::new(expand::unified(
                &self.base_display_rows,
                &self.expanded_lines,
                diff,
            ));
            self.sbs_rows = Arc::new(expand::split(
                &self.base_sbs_rows,
                &self.expanded_lines,
                diff,
            ));
            self.three_way_rows = Arc::new(expand::three_way(
                &self.base_three_way_rows,
                &self.expanded_lines,
                diff,
            ));
        }
        self.display_longest_row_ix =
            Self::longest_row_ix(DiffDisplayMode::Unified, &self.display_rows, &[], &[]);
    }

    /// Set a 3-way conflict diff to display.
    pub fn set_three_way_diff(&mut self, diff: ThreeWayFileDiff, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        self.begin_loading(cx);
        self.error = None;
        // Asked for under the options as they are now.
        self.reload_pending = false;
        self.reload_in_flight = false;
        self.diff = None; // No standard FileDiff when showing 3-way
        self.file_path = Some(diff.path.display().to_string());
        // A conflicted file lives in the working tree; the three-way renderer
        // has no per-hunk staging of its own, but the source must not claim
        // the content is historical.
        self.source = DiffSource::Worktree;
        let diff = Arc::new(diff);
        self.conflict_choices = self
            .conflict_drafts
            .iter()
            .find(|draft| draft.path == diff.path && draft.snapshot == diff.snapshot)
            .map(|draft| draft.choices.clone())
            .filter(|choices| choices.len() == diff.conflict_count())
            .unwrap_or_else(|| vec![None; diff.conflict_count()]);
        // The file opens on its first question, not on its first line.
        let first_open = self.conflict_choices.iter().position(Option::is_none);
        self.pending_conflict = Some((first_open.unwrap_or(0), true));
        self.three_way_diff = Some(Arc::clone(&diff));
        self.clear_three_way_rows();
        // Switch to the three-way renderer. This must precede `sync_wrap_list_state`,
        // which sizes the wrap list off `row_count()` for the active `display_mode`.
        self.display_mode = DiffDisplayMode::ThreeWay;
        self.highlighted_row = None;
        self.selected_lines = None;
        self.selection_anchor = None;
        self.mouse_selecting = false;
        self.file_menu_open = false;
        self.text_selection.clear();
        self.context_menu = None;
        self.reset_presentation(cx);
        cx.emit(DiffViewerEvent::DiffChanged {
            path: self.file_path.clone().unwrap_or_default(),
            commit_id: None,
            generation: self.generation,
            refresh: false,
        });
        self.sync_wrap_list_state();
        cx.notify();

        let choices = self.conflict_choices.clone();
        self.prepare_three_way_rows(diff, choices, cx);
    }

    fn prepare_three_way_rows(
        &mut self,
        diff: Arc<ThreeWayFileDiff>,
        choices: Vec<Option<ConflictChoice>>,
        cx: &mut Context<Self>,
    ) {
        self.preparation_generation = self.preparation_generation.wrapping_add(1);
        let generation = self.preparation_generation;
        let style = self.row_style.clone();
        let changed_word_bg = HighlightStyle {
            background_color: Some(Color::Conflict.color(cx).opacity(0.25)),
            ..HighlightStyle::default()
        };
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let rows = cx
                .background_executor()
                .spawn(async move {
                    Self::compute_three_way_rows(&diff, &choices, &style, changed_word_bg)
                })
                .await;
            this.update(cx, |this, cx| {
                if !should_apply_prepared(this.preparation_generation, generation) {
                    return;
                }
                this.install_three_way_rows(rows);
                this.loading = false;
                this.sync_wrap_list_state();
                if let Some((conflict, scroll)) = this.pending_conflict.take() {
                    this.put_cursor_on_conflict(conflict, scroll);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Begin loading a conflict and return the generation that owns the request.
    /// Callers compare it again before applying the background result.
    pub fn set_conflict_loading(&mut self, path: String, cx: &mut Context<Self>) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.preparation_generation = self.preparation_generation.wrapping_add(1);
        self.begin_loading(cx);
        self.error = None;
        // Asked for under the options as they are now.
        self.reload_pending = false;
        self.reload_in_flight = false;
        self.diff = None;
        self.file_path = Some(path.clone());
        self.source = DiffSource::Worktree;
        self.display_mode = DiffDisplayMode::ThreeWay;
        self.three_way_diff = None;
        self.clear_three_way_rows();
        self.conflict_choices.clear();
        self.highlighted_row = None;
        self.selected_lines = None;
        self.selection_anchor = None;
        self.mouse_selecting = false;
        self.file_menu_open = false;
        self.text_selection.clear();
        self.context_menu = None;
        self.reset_presentation(cx);
        self.sync_wrap_list_state();
        cx.emit(DiffViewerEvent::DiffChanged {
            path,
            commit_id: None,
            generation: self.generation,
            refresh: false,
        });
        cx.notify();
        self.generation
    }

    /// Begin loading an ordinary file diff and return the generation that owns
    /// the request. A later file or conflict selection invalidates this token,
    /// preventing an older background result from replacing the newer view.
    pub fn set_diff_loading(
        &mut self,
        path: String,
        source: DiffSource,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.preparation_generation = self.preparation_generation.wrapping_add(1);
        self.begin_loading(cx);
        self.error = None;
        // Asked for under the options as they are now.
        self.reload_pending = false;
        self.reload_in_flight = false;
        self.diff = None;
        self.file_path = Some(path.clone());
        self.source = source;
        self.display_mode = self.preferred_layout;
        self.three_way_diff = None;
        self.clear_three_way_rows();
        self.conflict_choices.clear();
        self.clear_diff_rows();
        self.highlighted_row = None;
        self.selected_lines = None;
        self.selection_anchor = None;
        self.mouse_selecting = false;
        self.file_menu_open = false;
        self.text_selection.clear();
        self.context_menu = None;
        self.reset_presentation(cx);
        self.sync_wrap_list_state();
        cx.emit(DiffViewerEvent::DiffChanged {
            path,
            commit_id: self.source.commit_id().map(str::to_string),
            generation: self.generation,
            refresh: false,
        });
        cx.notify();
        self.generation
    }

    /// Claim ownership of a diff request whose file path is not known until
    /// its repository query completes (for example a commit or stash diff).
    /// Every later selection invalidates the returned generation.
    pub fn begin_diff_request(&mut self, cx: &mut Context<Self>) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.preparation_generation = self.preparation_generation.wrapping_add(1);
        self.begin_loading(cx);
        self.error = None;
        // Asked for under the options as they are now.
        self.reload_pending = false;
        self.reload_in_flight = false;
        self.diff = None;
        self.file_path = None;
        self.source = DiffSource::Worktree;
        self.display_mode = self.preferred_layout;
        self.clear_diff_rows();
        self.three_way_diff = None;
        self.clear_three_way_rows();
        self.conflict_choices.clear();
        self.highlighted_row = None;
        self.selected_lines = None;
        self.selection_anchor = None;
        self.mouse_selecting = false;
        self.file_menu_open = false;
        self.text_selection.clear();
        self.context_menu = None;
        self.reset_presentation(cx);
        self.sync_wrap_list_state();
        cx.notify();
        self.generation
    }

    /// Surface a diff-fetch failure in the viewer instead of silently leaving
    /// the previous file's content (or the generic placeholder) on screen.
    pub fn set_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.preparation_generation = self.preparation_generation.wrapping_add(1);
        self.loading = false;
        self.rows_stale = false;
        self.drawn_diff = None;
        self.reload_in_flight = false;
        self.error = Some(message.into());
        cx.notify();
    }

    fn range_from_anchor(anchor: usize, row_ix: usize) -> Range<usize> {
        anchor.min(row_ix)..anchor.max(row_ix) + 1
    }

    fn handle_line_click(&mut self, row_ix: usize, shift: bool, cx: &mut Context<Self>) {
        // The rows selected in the gutter and the characters selected in the
        // code are two selections; starting one ends the other.
        self.text_selection.clear();
        // The keyboard cursor follows the pointer, so arrow keys carry on from
        // the clicked line rather than from wherever the cursor was left.
        self.highlighted_row = Some(row_ix);
        if shift {
            if let Some(anchor) = self.selection_anchor {
                self.selected_lines = Some(Self::range_from_anchor(anchor, row_ix));
            } else {
                self.selection_anchor = Some(row_ix);
                self.selected_lines = Some(row_ix..row_ix + 1);
            }
        } else {
            self.selection_anchor = Some(row_ix);
            self.selected_lines = Some(row_ix..row_ix + 1);
        }
        cx.notify();
    }

    fn begin_mouse_selection(&mut self, row_ix: usize, shift: bool, cx: &mut Context<Self>) {
        self.mouse_selecting = true;
        self.handle_line_click(row_ix, shift, cx);
    }

    fn extend_mouse_selection(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        if !self.mouse_selecting {
            return;
        }
        let anchor = self.selection_anchor.unwrap_or(row_ix);
        self.selection_anchor = Some(anchor);
        let range = Self::range_from_anchor(anchor, row_ix);
        if self.selected_lines.as_ref() != Some(&range) {
            self.selected_lines = Some(range);
            cx.notify();
        }
    }

    fn end_mouse_selection(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mouse_selecting {
            self.mouse_selecting = false;
            cx.notify();
        }
    }

    fn copy_selected_lines(&self, cx: &mut Context<Self>) {
        let range = match &self.selected_lines {
            Some(r) => r.clone(),
            None => return,
        };

        let diff = self.diff.as_deref();
        let text = match self.row_set() {
            views::RowSet::File => copy::file_rows(&self.file.rows, range),
            views::RowSet::Markdown | views::RowSet::None => String::new(),
            views::RowSet::Unified => copy::unified(&self.display_rows, range, diff),
            views::RowSet::Split => copy::split(&self.sbs_rows, range, diff),
            views::RowSet::ThreeWay => copy::three_way(&self.three_way_rows, range, diff),
        };

        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn row_count(&self) -> usize {
        match self.row_set() {
            views::RowSet::Unified => self.display_rows.len(),
            views::RowSet::Split => self.sbs_rows.len(),
            views::RowSet::ThreeWay => self.three_way_rows.len(),
            views::RowSet::File => self.file.rows.len(),
            views::RowSet::Markdown => self.prose_row_count(),
            views::RowSet::None => 0,
        }
    }

    /// Resize the virtualized wrap-mode list so its SumTree matches the current
    /// row set. Call this after any mutation that changes the number or
    /// identity of rows for the active `display_mode`.
    ///
    /// `ListState::reset` discards `logical_scroll_top`, which would snap the wrap
    /// view back to the top on every refresh (e.g. after staging a hunk or a theme
    /// re-highlight). The no-wrap path keeps its position because its
    /// `UniformListScrollHandle` is untouched here; to stay consistent we capture
    /// the logical scroll offset and restore it (clamped to the new row count) so a
    /// content refresh preserves the user's place. Callers that want a specific
    /// position (a layout switch, a revealed line) set it afterward.
    ///
    /// The whole-file view has a list of its own; whichever presentation is
    /// active is the one resized.
    fn sync_wrap_list_state(&self) {
        let row_count = self.row_count();
        let list_state = self.active_list_state();
        let prev = list_state.logical_scroll_top();
        list_state.reset(row_count);
        if row_count == 0 {
            return;
        }
        let mut restored = prev;
        if restored.item_ix >= row_count {
            restored.item_ix = row_count - 1;
            restored.offset_in_item = px(0.);
        }
        list_state.scroll_to(restored);
    }

    /// The wrap-mode list of the presentation on screen.
    fn active_list_state(&self) -> &ListState {
        match self.row_set() {
            views::RowSet::File => &self.file_list_state,
            views::RowSet::Markdown => &self.prose_list_state,
            _ => &self.wrap_list_state,
        }
    }

    /// The no-wrap list's scroll handle for the presentation on screen.
    fn active_scroll_handle(&self) -> &UniformListScrollHandle {
        match self.row_set() {
            views::RowSet::File => &self.file_scroll_handle,
            _ => &self.scroll_handle,
        }
    }

    /// Whether the active layout renders through the wrap-mode `gpui::list`
    /// (backed by `wrap_list_state`) rather than the uniform list. Unified and
    /// the whole file follow the `wrap_lines` setting and side by side, whose
    /// halves are too narrow for most lines, `wrap_lines_in_split`;
    /// the three columns of a conflict always wrap so they stay aligned, and a
    /// rendered document is prose.
    fn wrap_active(&self, cx: &App) -> bool {
        let diff = &cx.global::<SettingsState>().settings().diff;
        match self.row_set() {
            views::RowSet::ThreeWay | views::RowSet::Markdown => true,
            views::RowSet::Split => diff.wrap_lines_in_split,
            views::RowSet::Unified | views::RowSet::File | views::RowSet::None => diff.wrap_lines,
        }
    }

    /// Reveal row `ix` in whichever scrollable container is currently active.
    /// The uniform list scroll handle is used for no-wrap rendering, while
    /// wrap mode lives inside a `gpui::list` backed by `wrap_list_state`.
    ///
    /// `strategy` places the row in the no-wrap list: `Nearest` scrolls only as
    /// far as needed, for a cursor stepping one row at a time; `Top` brings the
    /// row to the top, for jumps. The wrap list always scrolls the least needed.
    ///
    /// A jump positions its row even when the row is already on screen: a hunk
    /// header found near the bottom edge would otherwise leave its lines below
    /// the fold.
    fn scroll_row_into_view(&self, ix: usize, strategy: ScrollStrategy, cx: &App) {
        if self.row_set() == views::RowSet::Markdown {
            // Blocks are tall: a jump puts its block at the top of the pane,
            // where reading starts, rather than merely on screen.
            self.prose_list_state.scroll_to(gpui::ListOffset {
                item_ix: ix,
                offset_in_item: px(0.),
            });
        } else if self.wrap_active(cx) {
            self.active_list_state().scroll_to_reveal_item(ix);
        } else if strategy == ScrollStrategy::Nearest {
            self.active_scroll_handle().scroll_to_item(ix, strategy);
        } else {
            self.active_scroll_handle()
                .scroll_to_item_strict(ix, strategy);
        }
    }

    /// The row at the top of the viewport in whichever scrollable container is
    /// currently active.
    fn first_visible_row(&self, cx: &App) -> usize {
        if self.wrap_active(cx) {
            return self.active_list_state().logical_scroll_top().item_ix;
        }
        // The uniform list never registers its rows with the base handle, so
        // `ScrollHandle::top_item` is always 0; derive the row from the offset.
        let state = self.active_scroll_handle().0.borrow();
        let content_height = state
            .last_item_size
            .map_or(0.0, |size| f32::from(size.contents.height));
        uniform_first_visible_row(
            f32::from(state.base_handle.offset().y),
            content_height,
            self.row_count(),
        )
    }

    /// Moves the diff cursor down one row, scrolling it into view.
    ///
    /// The workspace drives this and the methods below from the `diff::*`
    /// actions: this crate sits below `rgitui_workspace` in the dependency graph
    /// and so cannot name them.
    pub fn select_next_row(&mut self, cx: &mut Context<Self>) {
        // A rendered document is read, not stepped through line by line: the
        // row keys scroll it.
        if self.row_set() == views::RowSet::Markdown {
            self.scroll_prose(1.0, cx);
            return;
        }
        let row_count = self.row_count();
        if row_count == 0 {
            return;
        }
        let next = match self.highlighted_row {
            Some(i) if i + 1 < row_count => i + 1,
            Some(i) => i,
            None => self.first_visible_row(cx),
        };
        self.step_cursor_to(next, cx);
    }

    /// Moves the diff cursor up one row, scrolling it into view.
    pub fn select_prev_row(&mut self, cx: &mut Context<Self>) {
        if self.row_set() == views::RowSet::Markdown {
            self.scroll_prose(-1.0, cx);
            return;
        }
        if self.row_count() == 0 {
            return;
        }
        let next = match self.highlighted_row {
            Some(i) if i > 0 => i - 1,
            Some(i) => i,
            None => self.first_visible_row(cx),
        };
        self.step_cursor_to(next, cx);
    }

    /// Moves the diff cursor to the first row.
    pub fn select_first_row(&mut self, cx: &mut Context<Self>) {
        if self.row_set() == views::RowSet::Markdown {
            self.highlighted_row = None;
            self.prose_list_state.scroll_to(gpui::ListOffset::default());
            cx.notify();
        } else if self.row_count() > 0 {
            self.highlight_row(0, cx);
        }
    }

    /// Moves the diff cursor to the last row.
    pub fn select_last_row(&mut self, cx: &mut Context<Self>) {
        if self.row_set() == views::RowSet::Markdown {
            self.highlighted_row = None;
            self.prose_list_state.scroll_to_end();
            cx.notify();
            return;
        }
        let row_count = self.row_count();
        if row_count > 0 {
            self.highlight_row(row_count - 1, cx);
        }
    }

    /// Moves the cursor to `row`, scrolling only as far as needed to keep it on
    /// screen.
    fn step_cursor_to(&mut self, row: usize, cx: &mut Context<Self>) {
        self.highlighted_row = Some(row);
        self.scroll_row_into_view(row, ScrollStrategy::Nearest, cx);
        cx.notify();
    }

    /// Moves the cursor to `row`, bringing it to the top of the viewport.
    fn highlight_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.highlighted_row = Some(row);
        self.scroll_row_into_view(row, ScrollStrategy::Top, cx);
        cx.notify();
    }

    /// Whether the row at `index` is one the next/previous-hunk keys stop on:
    /// a hunk header in a diff, the first line of a change in the whole file.
    fn is_hunk_header(&self, index: usize) -> bool {
        match self.row_set() {
            views::RowSet::Unified => {
                matches!(self.display_rows[index], DisplayRow::HunkHeader { .. })
            }
            views::RowSet::Split => {
                matches!(self.sbs_rows[index], SideBySideRow::HunkHeader { .. })
            }
            views::RowSet::ThreeWay => {
                matches!(self.three_way_rows[index], ThreeWayRow::HunkHeader { .. })
            }
            views::RowSet::File => self.file.change_starts.binary_search(&index).is_ok(),
            views::RowSet::Markdown => self.is_prose_change_start(index),
            views::RowSet::None => false,
        }
    }

    /// Moves the cursor to the next hunk header, wrapping at the end.
    pub fn select_next_hunk(&mut self, cx: &mut Context<Self>) {
        let row_count = self.row_count();
        if row_count == 0 {
            return;
        }
        let start = self.highlighted_row.map(|r| r + 1).unwrap_or(0);
        let next = (start..row_count)
            .find(|&i| self.is_hunk_header(i))
            .or_else(|| (0..start).find(|&i| self.is_hunk_header(i)));
        if let Some(pos) = next {
            self.highlight_row(pos, cx);
        }
    }

    /// Moves the cursor to the previous hunk header, wrapping at the start.
    pub fn select_prev_hunk(&mut self, cx: &mut Context<Self>) {
        let row_count = self.row_count();
        if row_count == 0 {
            return;
        }
        let end = self.highlighted_row.unwrap_or(row_count);
        let prev = (0..end)
            .rev()
            .find(|&i| self.is_hunk_header(i))
            .or_else(|| (end..row_count).rev().find(|&i| self.is_hunk_header(i)));
        if let Some(pos) = prev {
            self.highlight_row(pos, cx);
        }
    }

    /// Toggles line-level selection, clearing any selection when leaving it.
    pub fn toggle_partial_mode(&mut self, cx: &mut Context<Self>) {
        // Partial mode exists to scope the source's line-level operation —
        // staging for the working tree, apply/revert for anything else. The
        // three-way conflict view has no line-level operation, so there is
        // nothing for a line selection to act on.
        if self.display_mode == DiffDisplayMode::ThreeWay || self.report_not_in_diff(cx) {
            return;
        }
        self.partial_mode = !self.partial_mode;
        if !self.partial_mode {
            self.selected_lines = None;
            self.selection_anchor = None;
        }
        cx.notify();
    }

    /// Selects all the text of the side being read: the whole diff, or one
    /// column of a side-by-side or conflict view. What it spans is also what
    /// the stage and apply keys then act on.
    pub fn select_all_lines(&mut self, cx: &mut Context<Self>) {
        if self.row_set() == views::RowSet::Markdown {
            if let Some(renderer) = &self.markdown_renderer {
                renderer.select_all();
                cx.notify();
            }
            return;
        }
        if self.row_count() == 0 {
            return;
        }
        self.selected_lines = None;
        self.selection_anchor = None;
        self.text_selection.select_scope(self.current_text_scope());
        self.sync_text_source();
        cx.notify();
    }

    /// Copies the selected text to the clipboard, or, with none, the selected
    /// rows.
    pub fn copy_selection(&self, cx: &mut Context<Self>) {
        if self.row_set() == views::RowSet::Markdown {
            // The selection is in the rendered text, which the renderer owns.
            if let Some(renderer) = &self.markdown_renderer {
                renderer.copy_selection(cx);
            }
            return;
        }
        if let Some(text) = self.selected_code_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            return;
        }
        self.copy_selected_lines(cx);
    }

    /// Requests staging of the hunks — or, in partial mode, the individual
    /// lines — under the current selection, falling back to the cursor's hunk.
    pub fn stage_selection(&mut self, cx: &mut Context<Self>) {
        self.request_on_selection(DiffOperation::Stage, cx);
    }

    /// Requests unstaging of the hunks — or lines — under the current selection.
    pub fn unstage_selection(&mut self, cx: &mut Context<Self>) {
        self.request_on_selection(DiffOperation::Unstage, cx);
    }

    /// Requests that the hunks — or lines — under the current selection be taken
    /// out of the file, back to what is staged.
    pub fn discard_selection(&mut self, cx: &mut Context<Self>) {
        self.request_on_selection(DiffOperation::Discard, cx);
    }

    /// Every operation the displayed diff supports. A file git does not track
    /// has nothing to discard a part of it to; the sidebar discards it whole.
    pub(crate) fn operations(&self) -> &'static [DiffOperation] {
        let untracked = self.source == DiffSource::Worktree
            && self
                .diff
                .as_ref()
                .is_some_and(|diff| diff.kind == FileChangeKind::Added);
        if untracked {
            &[DiffOperation::Stage]
        } else {
            self.source.operations()
        }
    }

    /// Ask for `operation` on what the selection covers: its change lines in
    /// line mode, otherwise the hunks it touches, falling back to the cursor's
    /// hunk. Does nothing when the displayed content does not support the
    /// operation, so its key is inert rather than wrong.
    pub(crate) fn request_on_selection(
        &mut self,
        operation: DiffOperation,
        cx: &mut Context<Self>,
    ) {
        if self.can_request(operation, cx) {
            match self.selection_to_act_on() {
                Some(selection) => self.request(operation, selection, cx),
                None => self.report_nothing_to_act_on(cx),
            }
        }
    }

    /// Whether `operation` can run on the rows on screen, having said why when
    /// the user can do something about it.
    fn can_request(&mut self, operation: DiffOperation, cx: &mut Context<Self>) -> bool {
        self.operations().contains(&operation)
            && !self.report_not_in_diff(cx)
            && self.rows_are_current()
            && !self.refuse_while_whitespace_ignored(cx)
    }

    /// Ask the workspace to run `operation` on `selection` of the displayed
    /// diff, in one request whatever it spans: requests in flight over the same
    /// file or index would race.
    fn request(
        &mut self,
        operation: DiffOperation,
        selection: DiffSelection,
        cx: &mut Context<Self>,
    ) {
        let Some(action) = operation.partial_action() else {
            let scope = match selection {
                DiffSelection::Lines(lines) => WorktreePatchScope::Lines(lines),
                DiffSelection::Hunks(hunks) => match hunks.as_slice() {
                    [only] => WorktreePatchScope::Hunk(*only),
                    several => WorktreePatchScope::Lines(self.changes_in_hunks(several)),
                },
            };
            cx.emit(DiffViewerEvent::WorktreePatchRequested { operation, scope });
            return;
        };
        if let Some(displayed) = self.drawn_diff.clone().or_else(|| self.diff.clone()) {
            cx.emit(DiffViewerEvent::PartialChangeRequested(PartialChange {
                action,
                displayed,
                options: self.content_options,
                selection,
            }));
        }
    }

    /// Say that nothing can be staged, applied or reverted while whitespace
    /// is ignored, when it is. Returns whether it is.
    fn refuse_while_whitespace_ignored(&mut self, cx: &mut Context<Self>) -> bool {
        let ignored = self.content_options.ignores_whitespace();
        if ignored {
            cx.emit(DiffViewerEvent::NothingToActOn(
                NothingToActOn::WhitespaceIgnored,
            ));
        }
        ignored
    }

    /// Requests staging of just the hunk under the cursor.
    pub fn stage_current_hunk(&mut self, cx: &mut Context<Self>) {
        self.request_current_hunk(DiffOperation::Stage, cx);
    }

    /// Requests unstaging of just the hunk under the cursor.
    pub fn unstage_current_hunk(&mut self, cx: &mut Context<Self>) {
        self.request_current_hunk(DiffOperation::Unstage, cx);
    }

    fn request_current_hunk(&mut self, operation: DiffOperation, cx: &mut Context<Self>) {
        if self.can_request(operation, cx) {
            match self.current_hunk_index() {
                Some(index) => self.request(operation, DiffSelection::Hunks(vec![index]), cx),
                None => self.report_nothing_to_act_on(cx),
            }
        }
    }

    /// Run `operation` from the header button of hunk `index`: on the hunk,
    /// which takes the cursor, or on the picked lines when it holds some of
    /// them, as its label says.
    fn request_hunk_operation(
        &mut self,
        operation: DiffOperation,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if self.can_request(operation, cx) {
            let selection = match self.picked_lines() {
                Some(picked) if picked.hunks.contains(&index) => DiffSelection::Lines(picked.lines),
                _ => {
                    let header =
                        (0..self.row_count()).find(|&row| self.hunk_of_header(row) == Some(index));
                    self.highlighted_row = header.or(self.highlighted_row);
                    self.selected_lines = None;
                    self.selection_anchor = None;
                    self.text_selection.clear();
                    cx.notify();
                    DiffSelection::Hunks(vec![index])
                }
            };
            self.request(operation, selection, cx);
        }
    }

    /// The changed lines picked in line mode, or `None` when none are.
    pub(crate) fn picked_lines(&self) -> Option<PickedLines> {
        if !self.partial_mode {
            return None;
        }
        let (rows, side) = self.action_rows()?;
        let mut lines = self.lines_under_selection(rows.clone(), side);
        lines.retain(Self::is_change_line);
        (!lines.is_empty()).then(|| PickedLines {
            hunks: self.hunks_under_selection(rows),
            lines,
        })
    }

    /// What an operation without a hunk of its own acts on.
    pub(crate) fn selection_to_act_on(&self) -> Option<DiffSelection> {
        if self.partial_mode {
            let lines = self.change_lines_under_selection();
            return (!lines.is_empty()).then_some(DiffSelection::Lines(lines));
        }
        let hunks = self.hunks_to_act_on();
        (!hunks.is_empty()).then_some(DiffSelection::Hunks(hunks))
    }

    /// Tell the user why a hunk or line operation did nothing.
    ///
    /// Without a cursor the cursor is also put on the first hunk in view, so
    /// the same key acts the second time and the user can see on what.
    fn report_nothing_to_act_on(&mut self, cx: &mut Context<Self>) {
        let reason = if self.partial_mode && self.action_rows().is_some() {
            NothingToActOn::NoChangedLines
        } else {
            let row_count = self.row_count();
            if self.highlighted_row.is_none() && row_count > 0 {
                let top = self.first_visible_row(cx).min(row_count - 1);
                let header = (0..=top)
                    .rev()
                    .chain(top + 1..row_count)
                    .find(|&row| self.is_hunk_header(row));
                if let Some(row) = header {
                    self.step_cursor_to(row, cx);
                }
            }
            NothingToActOn::NoCursor
        };
        cx.emit(DiffViewerEvent::NothingToActOn(reason));
    }

    /// Requests that the displayed source's version of the hunks — or, in partial
    /// mode, the lines — under the current selection be written into the working
    /// tree.
    ///
    /// The counterpart of [`Self::stage_selection`] for content that has no
    /// staging route: a commit, a stash entry, or a comparison of two revisions.
    pub fn apply_selection(&mut self, cx: &mut Context<Self>) {
        self.request_on_selection(DiffOperation::Apply, cx);
    }

    /// Requests that the displayed source's change be taken back out of the
    /// working tree, over the same granularity [`Self::apply_selection`] uses.
    pub fn revert_selection(&mut self, cx: &mut Context<Self>) {
        self.request_on_selection(DiffOperation::Revert, cx);
    }

    /// Requests that the whole file be brought to the displayed source's version,
    /// ignoring the current selection.
    pub fn apply_file(&mut self, cx: &mut Context<Self>) {
        self.request_whole_file_patch(DiffOperation::Apply, cx);
    }

    /// Requests that the displayed source's change be taken out of the whole
    /// file, ignoring the current selection.
    pub fn revert_file(&mut self, cx: &mut Context<Self>) {
        self.request_whole_file_patch(DiffOperation::Revert, cx);
    }

    /// The rows an operation acts on: the rows selected in the gutter, or
    /// else the rows the selected text spans, with the side of a
    /// side-by-side row it was selected on.
    fn action_rows(&self) -> Option<(Range<usize>, Option<copy::Side>)> {
        match &self.selected_lines {
            Some(rows) => Some((rows.clone(), None)),
            None => self.text_selection_rows(),
        }
    }

    /// The change lines under the selection, or the cursor hunk's if there is none.
    fn change_lines_under_selection(&self) -> Vec<(Option<usize>, Option<usize>)> {
        match self.action_rows() {
            Some((rows, side)) => self
                .lines_under_selection(rows, side)
                .into_iter()
                .filter(Self::is_change_line)
                .collect(),
            None => self.current_hunk_changes(),
        }
    }

    /// The hunks under the selection, or the cursor's hunk if there is none.
    fn hunks_to_act_on(&self) -> Vec<usize> {
        match self.action_rows() {
            Some((rows, _)) => self.hunks_under_selection(rows),
            None => self
                .current_hunk_index()
                .map(|i| vec![i])
                .unwrap_or_default(),
        }
    }

    /// The operations the file-level menu offers: the ones that act on the whole
    /// file rather than on a hunk or a line selection.
    ///
    /// Whole-file staging is reached from the sidebar's Staged/Unstaged lists, so
    /// the menu carries apply/revert only.
    fn file_menu_operations(&self) -> Vec<DiffOperation> {
        if self.display_mode == DiffDisplayMode::ThreeWay {
            return Vec::new();
        }
        self.source
            .operations()
            .iter()
            .copied()
            .filter(|operation| operation.patch_direction().is_some())
            .collect()
    }

    /// Ask the workspace to apply or revert `operation` over the whole file.
    fn request_whole_file_patch(&mut self, operation: DiffOperation, cx: &mut Context<Self>) {
        self.file_menu_open = false;
        if !self.source.offers(operation) {
            cx.notify();
            return;
        }
        cx.emit(DiffViewerEvent::WorktreePatchRequested {
            operation,
            scope: WorktreePatchScope::File,
        });
        cx.notify();
    }

    /// Returns the hunk index at or before the currently highlighted row.
    /// If the highlighted row itself is a hunk header, returns its index.
    /// Otherwise searches backwards to find the nearest preceding hunk.
    fn current_hunk_index(&self) -> Option<usize> {
        let pos = self.highlighted_row?;
        match self.display_mode {
            DiffDisplayMode::Unified => {
                // Check current position first. `.get` guards against a stale
                // `highlighted_row` left over from a different mode's longer row set.
                if let Some(DisplayRow::HunkHeader { hunk_index, .. }) = self.display_rows.get(pos)
                {
                    return Some(*hunk_index);
                }
                // Search backwards for nearest hunk header
                (0..pos.min(self.display_rows.len())).rev().find_map(|i| {
                    if let DisplayRow::HunkHeader { hunk_index, .. } = &self.display_rows[i] {
                        Some(*hunk_index)
                    } else {
                        None
                    }
                })
            }
            DiffDisplayMode::SideBySide => {
                if let Some(SideBySideRow::HunkHeader { hunk_index, .. }) = self.sbs_rows.get(pos) {
                    return Some(*hunk_index);
                }
                (0..pos.min(self.sbs_rows.len())).rev().find_map(|i| {
                    if let SideBySideRow::HunkHeader { hunk_index, .. } = &self.sbs_rows[i] {
                        Some(*hunk_index)
                    } else {
                        None
                    }
                })
            }
            DiffDisplayMode::ThreeWay => {
                // Check current position first
                if let Some(ThreeWayRow::HunkHeader { .. }) = self.three_way_rows.get(pos) {
                    return Some(pos); // In 3-way mode, row index = hunk index
                }
                (0..pos.min(self.three_way_rows.len()))
                    .rev()
                    .find(|&i| matches!(self.three_way_rows[i], ThreeWayRow::HunkHeader { .. }))
            }
        }
    }

    /// Returns all unique hunk indices that have at least one row within `range`.
    /// Works by tracking the current hunk as we iterate through display rows,
    /// starting from the hunk the first row belongs to, so a selection that
    /// begins below its hunk's header still names that hunk.
    fn hunks_under_selection(&self, range: Range<usize>) -> Vec<usize> {
        let mut hunks = Vec::new();
        let mut seen = HashSet::new();
        let start = range.start;
        let end = range.end.min(self.row_count());

        match &self.display_mode {
            DiffDisplayMode::Unified => {
                let rows = &self.display_rows;
                let mut current_hunk: Option<usize> = rows[..start.min(rows.len())]
                    .iter()
                    .rev()
                    .find_map(|row| match row {
                        DisplayRow::HunkHeader { hunk_index, .. } => Some(*hunk_index),
                        _ => None,
                    });
                for i in start..end {
                    if let DisplayRow::HunkHeader { hunk_index, .. } = &rows[i] {
                        current_hunk = Some(*hunk_index);
                    } else if let Some(h) = current_hunk {
                        if seen.insert(h) {
                            hunks.push(h);
                        }
                    }
                }
            }
            DiffDisplayMode::SideBySide => {
                let rows = &self.sbs_rows;
                let mut current_hunk: Option<usize> = rows[..start.min(rows.len())]
                    .iter()
                    .rev()
                    .find_map(|row| match row {
                        SideBySideRow::HunkHeader { hunk_index, .. } => Some(*hunk_index),
                        _ => None,
                    });
                for i in start..end {
                    if let SideBySideRow::HunkHeader { hunk_index, .. } = &rows[i] {
                        current_hunk = Some(*hunk_index);
                    } else if let Some(h) = current_hunk {
                        if seen.insert(h) {
                            hunks.push(h);
                        }
                    }
                }
            }
            DiffDisplayMode::ThreeWay => {
                let rows = &self.three_way_rows;
                let mut current_hunk: Option<usize> = (0..start.min(rows.len()))
                    .rev()
                    .find(|&i| matches!(rows[i], ThreeWayRow::HunkHeader { .. }));
                for i in start..end {
                    if let ThreeWayRow::HunkHeader { .. } = &rows[i] {
                        current_hunk = Some(i);
                    } else if let Some(h) = current_hunk {
                        if seen.insert(h) {
                            hunks.push(h);
                        }
                    }
                }
            }
        }
        hunks
    }

    /// Returns the (old_file_line, new_file_line) pairs for all rows in the given range.
    /// Used for line-level partial staging. `side` confines a side-by-side
    /// selection to the deletions (old) or additions (new) it was made on.
    fn lines_under_selection(
        &self,
        range: Range<usize>,
        side: Option<copy::Side>,
    ) -> Vec<(Option<usize>, Option<usize>)> {
        let start = range.start;
        let end = range.end.min(self.row_count());
        let mut lines = Vec::new();

        match &self.display_mode {
            DiffDisplayMode::Unified => {
                let rows = &self.display_rows;
                for i in start..end {
                    if let DisplayRow::Line {
                        old_num, new_num, ..
                    } = &rows[i]
                    {
                        lines.push((*old_num, *new_num));
                    }
                }
            }
            DiffDisplayMode::SideBySide => {
                let rows = &self.sbs_rows;
                for i in start..end {
                    if let SideBySideRow::Pair {
                        left_num,
                        left_kind,
                        right_num,
                        right_kind,
                        ..
                    } = &rows[i]
                    {
                        // A pair can carry a deletion on the left and an addition on
                        // the right (a modification row). Split it into its constituent
                        // change lines — keyed on the side's kind — so each side is
                        // staged against the correct (old / new) target set. Context
                        // pairs contribute nothing.
                        if side != Some(copy::Side::New)
                            && *left_kind == SideBySideLineKind::Deletion
                        {
                            lines.push((*left_num, None));
                        }
                        if side != Some(copy::Side::Old)
                            && *right_kind == SideBySideLineKind::Addition
                        {
                            lines.push((None, *right_num));
                        }
                    }
                }
            }
            DiffDisplayMode::ThreeWay => {
                // ThreeWay doesn't support partial line staging yet
            }
        }
        lines
    }

    /// True for an addition `(None, Some)` or deletion `(Some, None)` line; false
    /// for context `(Some, Some)` and empty `(None, None)` rows. Used to keep
    /// non-change rows out of a partial-staging selection.
    fn is_change_line(pair: &(Option<usize>, Option<usize>)) -> bool {
        pair.0.is_some() ^ pair.1.is_some()
    }

    /// Returns the change lines (additions and deletions) in the current hunk as
    /// (old_num, new_num) pairs. Deletions are emitted as (Some, None) and
    /// additions as (None, Some) so the git layer can stage either side.
    fn current_hunk_changes(&self) -> Vec<(Option<usize>, Option<usize>)> {
        match self.current_hunk_index() {
            Some(index) => self.changes_in_hunks(&[index]),
            None => Vec::new(),
        }
    }

    /// The change lines of every hunk in `hunks`, as (old_num, new_num) pairs in
    /// file order. Used to express a multi-hunk selection as a single line-scoped
    /// request.
    fn changes_in_hunks(&self, hunks: &[usize]) -> Vec<(Option<usize>, Option<usize>)> {
        // Line numbers only come off the unified rows; the side-by-side rows
        // split a modification across two columns.
        if self.display_mode == DiffDisplayMode::ThreeWay {
            return Vec::new();
        }
        let wanted: HashSet<usize> = hunks.iter().copied().collect();
        let mut lines = Vec::new();
        let mut current_hunk: Option<usize> = None;
        for row in self.display_rows.iter() {
            match row {
                DisplayRow::HunkHeader { hunk_index, .. } => current_hunk = Some(*hunk_index),
                DisplayRow::Line {
                    old_num,
                    new_num,
                    kind,
                    ..
                } => {
                    let in_wanted_hunk = current_hunk.is_some_and(|hunk| wanted.contains(&hunk));
                    if in_wanted_hunk
                        && matches!(kind, DisplayLineKind::Addition | DisplayLineKind::Deletion)
                    {
                        lines.push((*old_num, *new_num));
                    }
                }
                // The rest of a line shown whole is part of its line, and the
                // no-newline note is about the line above.
                DisplayRow::Continuation { .. } | DisplayRow::NoNewline { .. } => {}
            }
        }
        lines
    }

    /// Switch the diff between unified and side by side. From the whole-file
    /// view it goes back to the diff instead, in the layout last used, so the
    /// key always lands on changes.
    pub fn toggle_display_mode(&mut self, cx: &mut Context<Self>) {
        // A three-way conflict has no unified/side-by-side representation, so the
        // toggle is inert while one is shown — flipping to Unified would render an
        // empty diff.
        if self.three_way_diff.is_some() {
            return;
        }
        if self.view == ContentView::File {
            self.set_view(ContentView::Changes, cx);
            return;
        }
        self.set_layout(
            match self.preferred_layout {
                DiffDisplayMode::Unified => DiffDisplayMode::SideBySide,
                DiffDisplayMode::SideBySide | DiffDisplayMode::ThreeWay => DiffDisplayMode::Unified,
            },
            cx,
        );
    }

    /// Show the diff in `layout`, leaving the whole-file view if it is up.
    pub fn show_changes(&mut self, layout: DiffDisplayMode, cx: &mut Context<Self>) {
        if self.three_way_diff.is_some() || layout == DiffDisplayMode::ThreeWay {
            return;
        }
        self.set_layout(layout, cx);
        self.set_view(ContentView::Changes, cx);
    }

    pub fn diff(&self) -> Option<&FileDiff> {
        self.diff.as_deref()
    }

    pub fn file_path(&self) -> Option<&str> {
        self.file_path.as_deref()
    }

    /// Provenance of the displayed content. Callers use this to decide whether
    /// staging is meaningful and to recover the backing commit/stash OID.
    pub fn source(&self) -> &DiffSource {
        &self.source
    }

    /// `None` for working-tree and index diffs; the hex OID for commit and
    /// stash diffs.
    pub fn commit_id(&self) -> Option<&str> {
        self.source.commit_id()
    }

    /// Monotonic counter bumped whenever the displayed content changes
    /// A workspace diff refresh captures this before computing and re-checks it
    /// before applying, so stale repository results cannot clobber a newer diff.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn has_three_way_diff(&self) -> bool {
        self.three_way_diff.is_some()
    }

    /// True from the moment a conflict is selected until its three-way view is
    /// explicitly replaced or cleared. Unlike `has_three_way_diff`, this also
    /// covers the background-load window before the conflict model arrives.
    pub fn is_conflict_view_active(&self) -> bool {
        self.display_mode == DiffDisplayMode::ThreeWay
    }

    pub fn unresolved_conflict_count(&self) -> usize {
        self.conflict_choices
            .iter()
            .filter(|choice| choice.is_none())
            .count()
    }

    fn selected_conflict_index(&self) -> Option<usize> {
        let row_index = self.highlighted_row?;
        match self.three_way_rows.get(row_index) {
            Some(ThreeWayRow::HunkHeader { conflict_index, .. }) => Some(*conflict_index),
            Some(ThreeWayRow::Triple { .. } | ThreeWayRow::Continuation { .. }) => self
                .three_way_rows[..row_index]
                .iter()
                .rev()
                .find_map(|row| match row {
                    ThreeWayRow::HunkHeader { conflict_index, .. } => Some(*conflict_index),
                    ThreeWayRow::Triple { .. } | ThreeWayRow::Continuation { .. } => None,
                }),
            None => None,
        }
    }

    /// Moves the cursor to conflict `index`'s header, with a little of what
    /// comes before it in view when it is scrolled to.
    fn put_cursor_on_conflict(&mut self, index: usize, scroll: bool) {
        /// Rows shown above the header.
        const LEAD: usize = 2;
        let row = self.three_way_rows.iter().position(|row| {
            matches!(row, ThreeWayRow::HunkHeader { conflict_index, .. } if *conflict_index == index)
        });
        let Some(row) = row else {
            return;
        };
        self.highlighted_row = Some(row);
        if scroll {
            self.wrap_list_state.scroll_to(gpui::ListOffset {
                item_ix: row.saturating_sub(LEAD),
                offset_in_item: px(0.),
            });
        }
    }

    /// Keep the choices made so far, for when the reader comes back to this
    /// file from another one.
    fn keep_conflict_draft(&mut self) {
        let Some(diff) = self.three_way_diff.as_ref() else {
            return;
        };
        self.conflict_drafts.retain(|draft| draft.path != diff.path);
        if self.conflict_choices.iter().any(Option::is_some) {
            self.conflict_drafts.push_back(ConflictDraft {
                path: diff.path.clone(),
                snapshot: diff.snapshot.clone(),
                choices: self.conflict_choices.clone(),
            });
            if self.conflict_drafts.len() > MAX_CONFLICT_DRAFTS {
                self.conflict_drafts.pop_front();
            }
        }
    }

    /// Forget the choices kept for conflicts that are over: the merge was
    /// finished or aborted.
    pub fn forget_conflict_drafts(&mut self) {
        self.conflict_drafts.clear();
    }

    fn target_conflict_index(&self) -> Option<usize> {
        // Rows on their way will move the cursor there: a second key pressed
        // before they arrive is meant for that conflict already.
        self.pending_conflict
            .map(|(index, _)| index)
            .or_else(|| self.selected_conflict_index())
            .or_else(|| self.conflict_choices.iter().position(Option::is_none))
            .or_else(|| (!self.conflict_choices.is_empty()).then_some(0))
    }

    fn set_conflict_choice(
        &mut self,
        conflict_index: usize,
        choice: Option<ConflictChoice>,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.conflict_choices.get_mut(conflict_index) else {
            return;
        };
        *slot = choice;
        // A choice leads to the next conflict without one, below and then
        // from the top; the last one leaves the reader where they are.
        let count = self.conflict_choices.len();
        let next = choice.and_then(|_| {
            (1..count)
                .map(|step| (conflict_index + step) % count)
                .find(|index| self.conflict_choices[*index].is_none())
        });
        self.pending_conflict = Some(match next {
            Some(next) => (next, true),
            None => (conflict_index, false),
        });
        self.keep_conflict_draft();
        self.rebuild_three_way_rows(cx);
    }

    fn rebuild_three_way_rows(&mut self, cx: &mut Context<Self>) {
        let Some(diff) = self.three_way_diff.as_ref().map(Arc::clone) else {
            return;
        };
        // Styling and laying out a large conflict is expensive. Keep the last
        // complete rows visible while this choice is prepared off the UI
        // thread; the generation guard coalesces rapid choices and prevents an
        // older preparation from replacing the newest state.
        let choices = self.conflict_choices.clone();
        self.prepare_three_way_rows(diff, choices, cx);
        cx.notify();
    }

    pub fn use_current_for_conflict(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.target_conflict_index() {
            self.set_conflict_choice(index, Some(ConflictChoice::Ours), cx);
        }
    }

    pub fn use_incoming_for_conflict(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.target_conflict_index() {
            self.set_conflict_choice(index, Some(ConflictChoice::Theirs), cx);
        }
    }

    pub fn use_both_for_conflict(&mut self, incoming_first: bool, cx: &mut Context<Self>) {
        let Some(diff) = self.three_way_diff.as_ref() else {
            return;
        };
        if !diff.supports_text_resolution() {
            return;
        }
        if let Some(index) = self.target_conflict_index() {
            let choice = if incoming_first {
                ConflictChoice::BothTheirsFirst
            } else {
                ConflictChoice::BothOursFirst
            };
            self.set_conflict_choice(index, Some(choice), cx);
        }
    }

    pub fn reset_conflict_choice(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.target_conflict_index() {
            self.set_conflict_choice(index, None, cx);
        }
    }

    pub fn use_current_for_all_conflicts(&mut self, cx: &mut Context<Self>) {
        for choice in &mut self.conflict_choices {
            choice.get_or_insert(ConflictChoice::Ours);
        }
        self.keep_conflict_draft();
        self.rebuild_three_way_rows(cx);
    }

    pub fn use_incoming_for_all_conflicts(&mut self, cx: &mut Context<Self>) {
        for choice in &mut self.conflict_choices {
            choice.get_or_insert(ConflictChoice::Theirs);
        }
        self.keep_conflict_draft();
        self.rebuild_three_way_rows(cx);
    }

    pub fn save_conflict_result(&mut self, cx: &mut Context<Self>) {
        let Some(diff) = self.three_way_diff.as_ref() else {
            return;
        };
        if self.unresolved_conflict_count() > 0 {
            return;
        }
        let path = diff.path.display().to_string();
        if !diff.supports_text_resolution() {
            match self.conflict_choices.first().copied().flatten() {
                Some(ConflictChoice::Ours) => cx.emit(
                    DiffViewerEvent::ConflictResolutionRequested(ConflictResolution::UseOurs {
                        path,
                        snapshot: diff.snapshot.clone(),
                    }),
                ),
                Some(ConflictChoice::Theirs) => cx.emit(
                    DiffViewerEvent::ConflictResolutionRequested(ConflictResolution::UseTheirs {
                        path,
                        snapshot: diff.snapshot.clone(),
                    }),
                ),
                _ => {}
            }
            return;
        }

        let Some(content) = assemble_text_resolution(diff, &self.conflict_choices) else {
            return;
        };
        cx.emit(DiffViewerEvent::ConflictResolutionRequested(
            ConflictResolution::SaveMerged {
                path,
                content,
                mode: diff.result_mode,
                snapshot: diff.snapshot.clone(),
            },
        ));
    }

    pub fn stage_conflict_working_copy(&mut self, cx: &mut Context<Self>) {
        if let Some(diff) = self.three_way_diff.as_ref() {
            cx.emit(DiffViewerEvent::ConflictResolutionRequested(
                ConflictResolution::StageWorkingTree {
                    path: diff.path.display().to_string(),
                    snapshot: diff.snapshot.clone(),
                },
            ));
        }
    }

    /// Read the conflict again, after the file or the index changed under it.
    fn reload_conflict(&mut self, cx: &mut Context<Self>) {
        if let Some(diff) = self.three_way_diff.as_ref() {
            cx.emit(DiffViewerEvent::ConflictReloadRequested {
                path: diff.path.display().to_string(),
            });
        }
    }

    pub fn open_conflict_in_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self
            .three_way_diff
            .as_ref()
            .map(|diff| diff.path.display().to_string())
            .or_else(|| self.file_path.clone())
        {
            cx.emit(DiffViewerEvent::ConflictResolutionRequested(
                ConflictResolution::OpenInEditor { path },
            ));
        }
    }

    /// True iff `set_diff` with these inputs would produce identical content to
    /// what's already shown. Lets callers skip a refresh that would only churn
    /// state (cleared selection / scroll reset) without visible benefit.
    pub fn matches_current_diff(&self, path: &str, source: &DiffSource, diff: &FileDiff) -> bool {
        if self.has_three_way_diff() {
            return false;
        }
        let Some(existing_path) = self.file_path.as_deref() else {
            return false;
        };
        if existing_path != path || &self.source != source {
            return false;
        }
        let Some(existing) = self.diff.as_deref() else {
            return false;
        };
        file_diffs_render_equal(existing, diff)
    }

    /// Extract the function/context name from a hunk header.
    /// Hunk headers look like `@@ -10,5 +10,7 @@ fn some_function(...)`
    /// This returns the part after the closing `@@`.
    fn extract_context_name(header: &str) -> String {
        if let Some(pos) = header.find("@@") {
            let after_first = &header[pos + 2..];
            if let Some(pos2) = after_first.find("@@") {
                let context = after_first[pos2 + 2..].trim();
                if !context.is_empty() {
                    return context.to_string();
                }
            }
        }
        String::new()
    }

    /// Extract the line range portion from a hunk header (the `@@ -x,y +x,y @@` part).
    fn extract_line_range(header: &str) -> String {
        if let Some(start) = header.find("@@") {
            let after_first = &header[start..];
            if let Some(end) = after_first[2..].find("@@") {
                return after_first[..end + 4].to_string();
            }
        }
        header.to_string()
    }

    /// The bundled grammars and themes, loaded on first use. Loading takes
    /// tens of milliseconds, so code that runs on the UI thread does not call
    /// this; it uses the assets once a background load has finished.
    fn syntax_assets() -> &'static SyntaxAssets {
        SYNTAX_ASSETS.get_or_init(|| {
            log::info!("DiffViewer: initializing SyntaxAssets (one-time cost)");
            SyntaxAssets {
                // bat's grammars: syntect's defaults plus TypeScript, TOML,
                // Kotlin, Swift, Dockerfile, Vue and many more.
                syntax_set: two_face::syntax::extra_newlines(),
            }
        })
    }

    fn syntax_for_path(path: &str) -> Option<&'static SyntaxReference> {
        let assets = Self::syntax_assets();
        // Extensions the grammars claim for a language a repository is less
        // likely to hold: `.fs` is F# far more often than GLSL.
        let preferred = match Path::new(path).extension().and_then(|ext| ext.to_str()) {
            Some("fs") => assets.syntax_set.find_syntax_by_name("F#"),
            _ => None,
        };
        preferred
            .or_else(|| {
                assets
                    .syntax_set
                    .find_syntax_for_file(Path::new(path))
                    .ok()
                    .flatten()
            })
            .or_else(|| {
                Path::new(path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| assets.syntax_set.find_syntax_by_token(name))
            })
            .or_else(|| {
                // Variants of a language the grammars know under another
                // name. PowerShell has no grammar here: bat's is left out of
                // the fancy-regex build, so its scripts read as shell.
                let ext = Path::new(path).extension()?.to_str()?;
                let fallback_name = match ext {
                    "jsx" => "TypeScriptReact",
                    "mjs" | "cjs" => "JavaScript",
                    "astro" | "hbs" | "ejs" | "njk" | "liquid" | "eex" | "heex" | "leex" => "HTML",
                    "pcss" | "postcss" => "CSS",
                    "jsonc" | "json5" | "geojson" | "webmanifest" | "eslintrc" | "prettierrc"
                    | "babelrc" => "JSON",
                    "editorconfig" => "INI",
                    "ps1" | "psm1" | "psd1" | "nu" => "Bourne Again Shell (bash)",
                    "rei" => "OCaml",
                    "rmd" => "Markdown",
                    "pgsql" | "mysql" | "tsql" => "SQL",
                    _ => return None,
                };
                assets.syntax_set.find_syntax_by_name(fallback_name)
            })
            .or_else(|| {
                let filename = Path::new(path).file_name()?.to_str()?;
                let fallback_name = match filename {
                    "Containerfile" => "Dockerfile",
                    "Justfile" => "Makefile",
                    ".dockerignore" | ".prettierignore" | ".eslintignore" => "Git Ignore",
                    ".swcrc" => "JSON",
                    _ => return None,
                };
                assets.syntax_set.find_syntax_by_name(fallback_name)
            })
    }

    fn syntax_line_highlighter<'h>(
        path: &str,
        highlighter: &'h Highlighter<'h>,
    ) -> SyntaxLineHighlighter<'h> {
        let assets = Self::syntax_assets();
        let Some(syntax) = Self::syntax_for_path(path) else {
            return SyntaxLineHighlighter::Plain;
        };

        SyntaxLineHighlighter::Syntect {
            syntax_set: &assets.syntax_set,
            syntax,
            highlighter,
        }
    }

    fn syntect_style_to_highlight(style: syntect::highlighting::Style) -> HighlightStyle {
        let foreground = style.foreground;
        let mut highlight = HighlightStyle {
            color: Some(rgitui_theme::rgba_u8_to_hsla(
                foreground.r,
                foreground.g,
                foreground.b,
                foreground.a,
            )),
            ..Default::default()
        };

        if style.font_style.contains(SyntectFontStyle::BOLD) {
            highlight.font_weight = Some(FontWeight::BOLD);
        }
        if style.font_style.contains(SyntectFontStyle::ITALIC) {
            highlight.font_style = Some(FontStyle::Italic);
        }

        highlight
    }

    /// `text` without its line terminator — trailing whitespace is part of
    /// the line, and a change to it is a change — cut short if too long to
    /// draw, and coloured as far as it is drawn. `full` says where the whole
    /// line is kept, and is asked only when the line was cut.
    fn highlight_text(
        text: &str,
        highlighter: &mut SyntaxLineHighlighter,
        full: impl FnOnce() -> FullLine,
    ) -> DraftLine {
        let (content, _) = rgitui_git::split_line_ending(text);
        let (trimmed, hidden_bytes) = styled::clip(content);
        let draft = |highlights| DraftLine {
            text: SharedString::from(trimmed),
            highlights,
            clip: (hidden_bytes > 0).then(|| {
                Arc::new(Clipped {
                    hidden_bytes,
                    full: full(),
                })
            }),
            eol: None,
        };
        if trimmed.is_empty() {
            return draft(Vec::new());
        }

        match highlighter {
            SyntaxLineHighlighter::Plain => draft(Vec::new()),
            SyntaxLineHighlighter::Syntect {
                syntax_set,
                syntax,
                highlighter,
            } => {
                // Highlight each line with a fresh parse state to prevent
                // block-comment / multi-line string state from bleeding across
                // diff lines (additions, deletions, context are interleaved
                // from different file versions so stateful highlighting
                // produces incorrect results -- e.g. a `/*` in a deleted line
                // would color all subsequent additions as comments).
                //
                // The state is what has to be fresh; the highlighter behind it
                // does not, so it is shared rather than rebuilt here.
                let mut parse_state = ParseState::new(syntax);
                let mut highlight_state = HighlightState::new(highlighter, ScopeStack::new());
                let Ok(operations) = parse_state.parse_line(trimmed, syntax_set) else {
                    return draft(Vec::new());
                };
                let ranges: Vec<(syntect::highlighting::Style, &str)> =
                    HighlightIterator::new(&mut highlight_state, &operations, trimmed, highlighter)
                        .collect();

                let text_len = trimmed.len();
                let mut highlights = Vec::new();
                let mut cursor = 0usize;
                for (style, segment) in ranges.into_iter() {
                    let segment: &str = segment;
                    let len = segment.len();
                    if len == 0 {
                        continue;
                    }
                    // Clip to text bounds. GPUI panics if StyledText runs exceed
                    // text length — syntect can return spans extending into
                    // trailing whitespace that trim_end() removed.
                    let start = cursor.min(text_len);
                    let end = (cursor + len).min(text_len);
                    if start < end {
                        highlights.push((start..end, Self::syntect_style_to_highlight(style)));
                    }
                    cursor += len;
                }

                draft(highlights)
            }
        }
    }

    /// Returns the row index of the longest line for the given mode, used to
    /// seed `UniformList::with_width_from_item` so horizontal scroll range
    /// covers the widest line in the diff. Byte length is a good-enough proxy
    /// for code diffs, which are overwhelmingly ASCII.
    ///
    /// gpui lays this row out on every frame, scrolled into view or not, so
    /// it is measured by what the row draws — a cut-short line counts only
    /// its drawn part, plus room for the note after it — which keeps that
    /// cost bounded whatever the longest line in the file is.
    fn longest_row_ix(
        mode: DiffDisplayMode,
        display_rows: &[DisplayRow],
        sbs_rows: &[SideBySideRow],
        three_way_rows: &[ThreeWayRow],
    ) -> usize {
        /// Roughly the width the long-line note adds, in characters.
        const NOTE_WIDTH: usize = 40;
        let drawn =
            |line: &StyledLine| line.text.len() + if line.clip.is_some() { NOTE_WIDTH } else { 0 };
        match mode {
            DiffDisplayMode::Unified => display_rows
                .iter()
                .enumerate()
                .map(|(i, row)| {
                    let len = match row {
                        DisplayRow::Line { styled, .. } => drawn(styled),
                        DisplayRow::HunkHeader { header, .. } => header.len(),
                        DisplayRow::Continuation { text, .. } => text.len(),
                        DisplayRow::NoNewline { .. } => NOTE_WIDTH,
                    };
                    (i, len)
                })
                .max_by_key(|(_, len)| *len)
                .map(|(i, _)| i)
                .unwrap_or(0),
            DiffDisplayMode::SideBySide => sbs_rows
                .iter()
                .enumerate()
                .map(|(i, row)| {
                    let len = match row {
                        SideBySideRow::Pair {
                            left_styled,
                            right_styled,
                            ..
                        } => drawn(left_styled).max(drawn(right_styled)),
                        SideBySideRow::HunkHeader { header, .. } => header.len(),
                        SideBySideRow::Continuation { left, right, .. } => {
                            left.len().max(right.len())
                        }
                        SideBySideRow::NoNewline { .. } => NOTE_WIDTH,
                    };
                    (i, len)
                })
                .max_by_key(|(_, len)| *len)
                .map(|(i, _)| i)
                .unwrap_or(0),
            DiffDisplayMode::ThreeWay => three_way_rows
                .iter()
                .enumerate()
                .map(|(i, row)| {
                    let len = match row {
                        ThreeWayRow::Triple {
                            left_styled,
                            mid_styled,
                            right_styled,
                            ..
                        } => drawn(left_styled)
                            .max(drawn(mid_styled))
                            .max(drawn(right_styled)),
                        ThreeWayRow::HunkHeader { .. } => 0,
                        ThreeWayRow::Continuation { texts, .. } => {
                            texts.iter().map(|text| text.len()).max().unwrap_or(0)
                        }
                    };
                    (i, len)
                })
                .max_by_key(|(_, len)| *len)
                .map(|(i, _)| i)
                .unwrap_or(0),
        }
    }

    /// The note at the end of a cut-short line: how much of it is not drawn,
    /// and, where the view can show it whole, the control that does.
    /// `toggle` is `None` in a view that cannot; `expanded` says which way the
    /// control goes.
    fn render_long_line_note(
        id: ElementId,
        line: &StyledLine,
        expanded: bool,
        toggle: Option<LineToggle>,
    ) -> Option<AnyElement> {
        let hidden = line.hidden_bytes();
        if hidden == 0 {
            return None;
        }
        let mut note = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .gap(px(6.))
            // The row under the note starts a selection on mouse down; a
            // press on the note is for the note.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if !expanded {
            note = note.child(
                Label::new(t!(
                    "diff.long_line.hidden",
                    size = format_bytes(hidden as u64)
                ))
                .size(LabelSize::XSmall)
                .color(Color::Muted),
            );
        }
        if let Some(toggle) = toggle {
            let label = if expanded {
                t!("diff.long_line.show_less")
            } else {
                t!("diff.long_line.show_full")
            };
            note = note.child(
                Button::new(id, label)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .on_click(move |_: &ClickEvent, _, cx| {
                        toggle
                            .view
                            .update(cx, |this, cx| {
                                this.toggle_line_expansion(toggle.key, toggle.row, cx)
                            })
                            .ok();
                    }),
            );
        }
        Some(note.into_any_element())
    }

    /// The note for a cut-short diff or conflict line in row `row`, with the
    /// control that shows it whole.
    fn line_note(
        view: &WeakEntity<DiffViewer>,
        expanded_lines: &HashSet<LineKey>,
        side: &'static str,
        row: usize,
        line: &StyledLine,
    ) -> Option<AnyElement> {
        let key = line.clip.as_ref()?.key();
        Self::render_long_line_note(
            ElementId::NamedInteger(side.into(), row as u64),
            line,
            expanded_lines.contains(&key),
            Some(LineToggle {
                view: view.clone(),
                key,
                row,
            }),
        )
    }

    fn prepare_display_rows(diff: &FileDiff, path: &str, style: &RowStyle) -> PreparedDisplayRows {
        // Syntax highlighting and word-level LCS are computed once for the
        // unified representation. Side-by-side rows share those lines' text
        // and colour runs instead of running a second pass or copying them.
        let (display_rows, palette) = Self::compute_display_rows(diff, path, style);
        let sbs_rows = Self::compute_sbs_rows(&display_rows);
        let display_longest_row_ix =
            Self::longest_row_ix(DiffDisplayMode::Unified, &display_rows, &[], &[]);
        let heap_bytes = prepared_heap_bytes(&display_rows, &sbs_rows, &palette, diff);

        PreparedDisplayRows {
            display_rows: Arc::new(display_rows),
            sbs_rows: Arc::new(sbs_rows),
            palette,
            display_longest_row_ix,
            heap_bytes,
        }
    }

    fn compute_sbs_rows(display_rows: &[DisplayRow]) -> Vec<SideBySideRow> {
        let mut rows = Vec::new();
        let mut pending_dels: Vec<(usize, StyledLine)> = Vec::new();
        let mut pending_adds: Vec<(usize, StyledLine)> = Vec::new();
        // The no-newline notes of the block being gathered, by side: they are
        // shown under the block, whose two sides end at different rows.
        let mut pending_marks = (false, false);

        let flush = |rows: &mut Vec<SideBySideRow>,
                     dels: &mut Vec<(usize, StyledLine)>,
                     adds: &mut Vec<(usize, StyledLine)>,
                     marks: &mut (bool, bool)| {
            let max_len = dels.len().max(adds.len());
            for i in 0..max_len {
                let (left_num, left_styled, left_kind) = dels.get(i).map_or_else(
                    || (None, StyledLine::plain(""), SideBySideLineKind::Empty),
                    |(num, styled)| (Some(*num), styled.clone(), SideBySideLineKind::Deletion),
                );
                let (right_num, right_styled, right_kind) = adds.get(i).map_or_else(
                    || (None, StyledLine::plain(""), SideBySideLineKind::Empty),
                    |(num, styled)| (Some(*num), styled.clone(), SideBySideLineKind::Addition),
                );
                rows.push(SideBySideRow::Pair {
                    left_num,
                    left_styled,
                    left_kind,
                    right_num,
                    right_styled,
                    right_kind,
                });
            }
            dels.clear();
            adds.clear();
            let (left, right) = std::mem::take(marks);
            if left || right {
                rows.push(SideBySideRow::NoNewline { left, right });
            }
        };

        for row in display_rows {
            match row {
                DisplayRow::HunkHeader {
                    header,
                    context_name,
                    hunk_index,
                } => {
                    flush(
                        &mut rows,
                        &mut pending_dels,
                        &mut pending_adds,
                        &mut pending_marks,
                    );
                    rows.push(SideBySideRow::HunkHeader {
                        header: header.clone(),
                        context_name: context_name.clone(),
                        hunk_index: *hunk_index,
                    });
                }
                DisplayRow::NoNewline { kind } => match kind {
                    DisplayLineKind::Deletion => pending_marks.0 = true,
                    DisplayLineKind::Addition => pending_marks.1 = true,
                    DisplayLineKind::Context => rows.push(SideBySideRow::NoNewline {
                        left: true,
                        right: true,
                    }),
                },
                DisplayRow::Line {
                    old_num,
                    new_num,
                    styled,
                    kind: DisplayLineKind::Context,
                } => {
                    flush(
                        &mut rows,
                        &mut pending_dels,
                        &mut pending_adds,
                        &mut pending_marks,
                    );
                    rows.push(SideBySideRow::Pair {
                        left_num: *old_num,
                        left_styled: styled.clone(),
                        left_kind: SideBySideLineKind::Context,
                        right_num: *new_num,
                        right_styled: styled.clone(),
                        right_kind: SideBySideLineKind::Context,
                    });
                }
                DisplayRow::Line {
                    old_num: Some(old_num),
                    styled,
                    kind: DisplayLineKind::Deletion,
                    ..
                } => pending_dels.push((*old_num, styled.clone())),
                DisplayRow::Line {
                    new_num: Some(new_num),
                    styled,
                    kind: DisplayLineKind::Addition,
                    ..
                } => pending_adds.push((*new_num, styled.clone())),
                DisplayRow::Line { .. } | DisplayRow::Continuation { .. } => {}
            }
        }
        flush(
            &mut rows,
            &mut pending_dels,
            &mut pending_adds,
            &mut pending_marks,
        );
        rows
    }

    /// The rows of a conflict and the palette their colours index. Lines the
    /// two sides have in the same places have the words that differ marked
    /// with `changed_word_bg`.
    fn compute_three_way_rows(
        diff: &ThreeWayFileDiff,
        choices: &[Option<ConflictChoice>],
        style: &RowStyle,
        changed_word_bg: HighlightStyle,
    ) -> (Vec<ThreeWayRow>, Palette) {
        /// A column's line in the making.
        type Cell = (Option<usize>, StyledLine, ThreeWayLineKind);

        let mut rows = Vec::new();
        let mut conflict_index = 0;
        let mut left_line = 1;
        let mut mid_line = 1;
        let mut right_line = 1;
        let mut next_id = 0;
        let mut palette = PaletteBuilder::default();
        let conflict_count = diff.conflict_count();
        let syntax_highlighter = style.syntax.highlighter();
        let path = diff.path.display().to_string();
        let mut highlighter = Self::syntax_line_highlighter(&path, &syntax_highlighter);
        // A cut line keeps its whole text, under an id of its own: a conflict
        // view has no diff to read it back from.
        let mut code = |text: &str, changed: Vec<Range<usize>>, palette: &mut PaletteBuilder| {
            let mut draft = Self::highlight_text(text, &mut highlighter, || {
                let id = next_id;
                next_id += 1;
                FullLine::Text {
                    id,
                    text: SharedString::from(text),
                }
            });
            if !draft.is_clipped() {
                draft.apply_word_highlights(changed, Vec::new(), changed_word_bg, changed_word_bg);
            }
            draft.finish(palette, &style.look)
        };
        let has_lines = |exists: bool| exists && !diff.is_binary && !diff.is_special_file;

        for section in &diff.sections {
            match section {
                MergeSection::Resolved(content) => {
                    for line in Self::display_lines(content, false) {
                        let styled = code(&line, Vec::new(), &mut palette);
                        rows.push(ThreeWayRow::Triple {
                            left_num: next_line_number(&mut left_line, true),
                            left_styled: styled.clone(),
                            left_kind: ThreeWayLineKind::Unchanged,
                            mid_num: next_line_number(&mut mid_line, true),
                            mid_styled: styled.clone(),
                            mid_kind: ThreeWayLineKind::Unchanged,
                            right_num: next_line_number(&mut right_line, true),
                            right_styled: styled,
                            right_kind: ThreeWayLineKind::Unchanged,
                        });
                    }
                }
                MergeSection::Conflict {
                    ancestor: _,
                    ours,
                    theirs,
                } => {
                    let choice = choices.get(conflict_index).copied().flatten();
                    let allow_both = diff.supports_text_resolution();
                    let detail = if diff.is_binary {
                        ConflictDetail::Binary
                    } else if diff.is_special_file {
                        ConflictDetail::SpecialFile
                    } else if !diff.ours_exists || !diff.theirs_exists {
                        ConflictDetail::ModifyDelete
                    } else if choice.is_some() {
                        ConflictDetail::Resolved
                    } else {
                        ConflictDetail::Unresolved
                    };
                    rows.push(ThreeWayRow::HunkHeader {
                        conflict_index,
                        conflict_count,
                        detail,
                        choice,
                        allow_both,
                        deletes: (!diff.ours_exists, !diff.theirs_exists),
                    });

                    let ours_lines = Self::display_lines(ours, diff.is_binary);
                    let theirs_lines = Self::display_lines(theirs, diff.is_binary);
                    // As in a diff, lines are only compared word by word when
                    // the two sides pair up.
                    let pair_up = allow_both && ours_lines.len() == theirs_lines.len();
                    let changed: Vec<WordSpans> = if pair_up {
                        ours_lines
                            .iter()
                            .zip(&theirs_lines)
                            .map(|(ours, theirs)| {
                                let spans = Self::changed_spans(ours, theirs, style.word_diff);
                                if Self::mostly_replaced(ours, theirs, &spans) {
                                    WordSpans::default()
                                } else {
                                    spans
                                }
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let placeholder = |text: SharedString| StyledLine::plain(text);
                    let mut side = |lines: &[String],
                                    exists: bool,
                                    counter: &mut usize,
                                    spans: fn(&WordSpans) -> &Vec<Range<usize>>|
                     -> Vec<Cell> {
                        if !exists {
                            return vec![(
                                None,
                                placeholder(t!("diff.conflict.deleted")),
                                ThreeWayLineKind::Placeholder,
                            )];
                        }
                        if !has_lines(exists) {
                            return lines
                                .iter()
                                .map(|line| {
                                    (
                                        None,
                                        placeholder(line.clone().into()),
                                        ThreeWayLineKind::Placeholder,
                                    )
                                })
                                .collect();
                        }
                        lines
                            .iter()
                            .enumerate()
                            .map(|(ix, line)| {
                                let marks = changed.get(ix).map(spans).cloned();
                                (
                                    next_line_number(counter, true),
                                    code(line, marks.unwrap_or_default(), &mut palette),
                                    ThreeWayLineKind::Conflict,
                                )
                            })
                            .collect()
                    };
                    let mut left = side(&ours_lines, diff.ours_exists, &mut left_line, |spans| {
                        &spans.0
                    });
                    let mut right = side(
                        &theirs_lines,
                        diff.theirs_exists,
                        &mut right_line,
                        |spans| &spans.1,
                    );
                    let picked: Vec<&Cell> = match choice {
                        None => Vec::new(),
                        Some(ConflictChoice::Ours) => left.iter().collect(),
                        Some(ConflictChoice::Theirs) => right.iter().collect(),
                        Some(ConflictChoice::BothOursFirst) => left.iter().chain(&right).collect(),
                        Some(ConflictChoice::BothTheirsFirst) => {
                            right.iter().chain(&left).collect()
                        }
                    };
                    let result_exists = match choice {
                        Some(ConflictChoice::Ours) => diff.ours_exists,
                        Some(ConflictChoice::Theirs) => diff.theirs_exists,
                        _ => true,
                    };
                    let mut middle: Vec<Cell> = if choice.is_none() {
                        vec![(
                            None,
                            placeholder(t!("diff.conflict.unresolved")),
                            ThreeWayLineKind::Placeholder,
                        )]
                    } else if !result_exists {
                        vec![(
                            None,
                            placeholder(t!("diff.conflict.result_deleted")),
                            ThreeWayLineKind::Resolved,
                        )]
                    } else {
                        picked
                            .into_iter()
                            .map(|(number, line, _)| {
                                (
                                    next_line_number(&mut mid_line, number.is_some()),
                                    line.clone(),
                                    ThreeWayLineKind::Resolved,
                                )
                            })
                            .collect()
                    };
                    // A side with nothing here still gets a row to show it.
                    let row_count = left.len().max(middle.len()).max(right.len()).max(1);
                    for column in [&mut left, &mut middle, &mut right] {
                        column.resize_with(row_count, || {
                            (None, StyledLine::plain(""), ThreeWayLineKind::Empty)
                        });
                    }
                    for ((left, middle), right) in left.into_iter().zip(middle).zip(right) {
                        let (left_num, left_styled, left_kind) = left;
                        let (mid_num, mid_styled, mid_kind) = middle;
                        let (right_num, right_styled, right_kind) = right;
                        rows.push(ThreeWayRow::Triple {
                            left_num,
                            left_styled,
                            left_kind,
                            mid_num,
                            mid_styled,
                            mid_kind,
                            right_num,
                            right_styled,
                            right_kind,
                        });
                    }
                    conflict_index += 1;
                }
            }
        }
        (rows, palette.finish())
    }

    fn display_lines(content: &[u8], binary: bool) -> Vec<String> {
        if binary {
            return vec![t!("diff.conflict.binary_content", bytes = content.len()).to_string()];
        }
        if content.is_empty() {
            return Vec::new();
        }
        String::from_utf8_lossy(content)
            .split_inclusive('\n')
            .map(|line| line.strip_suffix('\n').unwrap_or(line))
            .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
            .collect()
    }

    fn compute_display_rows(
        diff: &FileDiff,
        path: &str,
        style: &RowStyle,
    ) -> (Vec<DisplayRow>, Palette) {
        let mut rows = Vec::new();
        let mut palette = PaletteBuilder::default();
        let look = &style.look;
        let syntax_highlighter = style.syntax.highlighter();
        for (i, hunk) in diff.hunks.iter().enumerate() {
            let header_str = hunk.header.trim().to_string();
            rows.push(DisplayRow::HunkHeader {
                context_name: Self::extract_context_name(&header_str),
                header: header_str,
                hunk_index: i,
            });
            let mut old_line = hunk.old_start as usize;
            let mut new_line = hunk.new_start as usize;
            let mut highlighter = Self::syntax_line_highlighter(path, &syntax_highlighter);

            let mut pending_dels: Vec<PendingLine> = Vec::new();
            let mut pending_adds: Vec<PendingLine> = Vec::new();
            // The kind of the line git's no-newline note would be about.
            let mut last_kind = None;

            let flush = |rows: &mut Vec<DisplayRow>,
                         palette: &mut PaletteBuilder,
                         dels: &mut Vec<PendingLine>,
                         adds: &mut Vec<PendingLine>| {
                // Word-diff pairs rows by index, so applying it when the
                // deletion and addition counts disagree (reformats, insertions
                // that split a line, etc.) produces dense token-coincidence
                // noise instead of useful change markers. The row-level red/
                // green coloring alone is clearer in that case.
                if dels.len() == adds.len() {
                    for (del, add) in dels.iter_mut().zip(adds.iter_mut()) {
                        mark_line_endings(del, add);
                        // A cut-short line's change could lie past the cut,
                        // and tokenising megabytes is what cutting avoids.
                        if del.draft.is_clipped() || add.draft.is_clipped() {
                            continue;
                        }
                        let spans =
                            Self::changed_spans(&del.draft.text, &add.draft.text, style.word_diff);
                        if Self::mostly_replaced(&del.draft.text, &add.draft.text, &spans) {
                            continue;
                        }
                        let (del_spans, add_spans) = spans;
                        del.draft.apply_word_highlights(
                            del_spans,
                            Vec::new(),
                            style.deleted_word_bg,
                            style.added_word_bg,
                        );
                        add.draft.apply_word_highlights(
                            Vec::new(),
                            add_spans,
                            style.deleted_word_bg,
                            style.added_word_bg,
                        );
                    }
                }
                // Every deletion of the block, then every addition, as git
                // prints them: a reader takes in the old lines, then the new.
                for (pending, kind) in dels
                    .drain(..)
                    .map(|line| (line, DisplayLineKind::Deletion))
                    .chain(adds.drain(..).map(|line| (line, DisplayLineKind::Addition)))
                {
                    let (old_num, new_num) = match kind {
                        DisplayLineKind::Deletion => (Some(pending.number), None),
                        _ => (None, Some(pending.number)),
                    };
                    rows.push(DisplayRow::Line {
                        old_num,
                        new_num,
                        styled: pending.draft.finish(palette, look),
                        kind,
                    });
                    if pending.no_newline {
                        rows.push(DisplayRow::NoNewline { kind });
                    }
                }
            };

            for (line_index, line) in hunk.lines.iter().enumerate() {
                let full = || FullLine::Diff {
                    hunk: i as u32,
                    line: line_index as u32,
                };
                match line {
                    DiffLine::Context(text) => {
                        flush(
                            &mut rows,
                            &mut palette,
                            &mut pending_dels,
                            &mut pending_adds,
                        );
                        rows.push(DisplayRow::Line {
                            old_num: Some(old_line),
                            new_num: Some(new_line),
                            styled: Self::highlight_text(text, &mut highlighter, full)
                                .finish(&mut palette, look),
                            kind: DisplayLineKind::Context,
                        });
                        old_line += 1;
                        new_line += 1;
                        last_kind = Some(DisplayLineKind::Context);
                    }
                    DiffLine::Deletion(text) => {
                        pending_dels.push(PendingLine {
                            number: old_line,
                            draft: Self::highlight_text(text, &mut highlighter, full),
                            ending: line.ending(),
                            no_newline: false,
                        });
                        old_line += 1;
                        last_kind = Some(DisplayLineKind::Deletion);
                    }
                    DiffLine::Addition(text) => {
                        pending_adds.push(PendingLine {
                            number: new_line,
                            draft: Self::highlight_text(text, &mut highlighter, full),
                            ending: line.ending(),
                            no_newline: false,
                        });
                        new_line += 1;
                        last_kind = Some(DisplayLineKind::Addition);
                    }
                    DiffLine::NoNewline => match last_kind {
                        Some(DisplayLineKind::Context) => rows.push(DisplayRow::NoNewline {
                            kind: DisplayLineKind::Context,
                        }),
                        Some(DisplayLineKind::Deletion) => {
                            if let Some(last) = pending_dels.last_mut() {
                                last.no_newline = true;
                            }
                        }
                        Some(DisplayLineKind::Addition) => {
                            if let Some(last) = pending_adds.last_mut() {
                                last.no_newline = true;
                            }
                        }
                        None => {}
                    },
                }
            }
            flush(
                &mut rows,
                &mut palette,
                &mut pending_dels,
                &mut pending_adds,
            );
        }
        (rows, palette.finish())
    }

    /// Compute word-level diff highlights between `old_text` and `new_text`.
    /// Returns `(deletion_spans, addition_spans)` as byte-index ranges into
    /// each respective string.
    ///
    /// Uses `Algorithm::Lcs` (Longest Common Subsequence) — the only `similar`
    /// algorithm that is fully iterative with no recursive `DiffHook` callbacks.
    ///
    /// Words are compared without the whitespace between them, so a change
    /// of spacing alone would mark nothing: trailing whitespace that differs
    /// is marked on its own, and two lines whose words all match but which
    /// still differ have the stretch between their common start and common
    /// end marked, so a whitespace-only change is never invisible.
    ///
    /// LCS is O(NM) time/space and entirely iterative. Word-level highlighting
    /// is skipped when either text exceeds 100 words (10,000 entries ≈ 80 KB).
    pub(crate) fn compute_word_diff(old_text: &str, new_text: &str) -> WordSpans {
        // Lines too long to compare word by word are left unmarked.
        let Some((mut del_spans, mut add_spans)) = Self::compute_token_diff(old_text, new_text)
        else {
            return (Vec::new(), Vec::new());
        };
        if old_text == new_text {
            return (del_spans, add_spans);
        }
        if del_spans.is_empty() && add_spans.is_empty() {
            return differing_middle(old_text, new_text);
        }
        let old_tail = old_text.trim_end().len()..old_text.len();
        let new_tail = new_text.trim_end().len()..new_text.len();
        if old_text[old_tail.clone()] != new_text[new_tail.clone()] {
            if !old_tail.is_empty() {
                del_spans.push(old_tail);
            }
            if !new_tail.is_empty() {
                add_spans.push(new_tail);
            }
        }
        (del_spans, add_spans)
    }

    /// The changes inside a pair of changed lines, as finely as `mode` asks:
    /// none, by word, or by character.
    pub(crate) fn changed_spans(old_text: &str, new_text: &str, mode: WordDiff) -> WordSpans {
        match mode {
            WordDiff::Off => (Vec::new(), Vec::new()),
            WordDiff::Words => Self::compute_word_diff(old_text, new_text),
            WordDiff::Characters => Self::compute_char_diff(old_text, new_text),
        }
    }

    /// The characters each of two lines has that the other does not, a run
    /// of neighbouring characters as one span. Lines too long to compare by
    /// character have the stretch between their common start and end marked
    /// instead: the comparison is quadratic in their length.
    pub(crate) fn compute_char_diff(old_text: &str, new_text: &str) -> WordSpans {
        if old_text == new_text {
            return (Vec::new(), Vec::new());
        }
        let old: Vec<(usize, char)> = old_text.char_indices().collect();
        let new: Vec<(usize, char)> = new_text.char_indices().collect();
        if old.len() > CHAR_DIFF_MAX_CHARS || new.len() > CHAR_DIFF_MAX_CHARS {
            return differing_middle(old_text, new_text);
        }
        let old_chars: Vec<char> = old.iter().map(|(_, ch)| *ch).collect();
        let new_chars: Vec<char> = new.iter().map(|(_, ch)| *ch).collect();
        let span = |chars: &[(usize, char)], index: usize| {
            let (start, ch) = chars[index];
            start..start + ch.len_utf8()
        };
        let mut del_spans = Vec::new();
        let mut add_spans = Vec::new();
        for op in capture_diff_slices(Algorithm::Lcs, &old_chars, &new_chars) {
            for change in op.iter_changes(&old_chars, &new_chars) {
                match change.tag() {
                    similar::ChangeTag::Delete => {
                        if let Some(index) = change.old_index() {
                            del_spans.push(span(&old, index));
                        }
                    }
                    similar::ChangeTag::Insert => {
                        if let Some(index) = change.new_index() {
                            add_spans.push(span(&new, index));
                        }
                    }
                    similar::ChangeTag::Equal => {}
                }
            }
        }
        (
            Self::merge_nearby_spans(del_spans, 0),
            Self::merge_nearby_spans(add_spans, 0),
        )
    }

    /// The word-level differences of the two lines without their trailing
    /// whitespace, or `None` when either has too many words to compare.
    fn compute_token_diff(old_text: &str, new_text: &str) -> Option<WordSpans> {
        let old_trimmed = old_text.trim_end();
        let new_trimmed = new_text.trim_end();

        // Cap at 100 words per line: LCS is O(NM) in space. Tokenising stops
        // at the cap, so a long line costs no more than a short one here.
        let old_word_ranges = Self::split_word_ranges(old_trimmed, WORD_DIFF_MAX_TOKENS)?;
        let new_word_ranges = Self::split_word_ranges(new_trimmed, WORD_DIFF_MAX_TOKENS)?;

        if old_word_ranges.is_empty() && new_word_ranges.is_empty() {
            return Some((Vec::new(), Vec::new()));
        }

        let old_wv: Vec<&str> = old_word_ranges
            .iter()
            .map(|r| &old_trimmed[r.clone()])
            .collect();
        let new_wv: Vec<&str> = new_word_ranges
            .iter()
            .map(|r| &new_trimmed[r.clone()])
            .collect();

        let ops = capture_diff_slices(Algorithm::Lcs, &old_wv, &new_wv);

        let mut del_spans: Vec<Range<usize>> = Vec::new();
        let mut add_spans: Vec<Range<usize>> = Vec::new();

        for op in ops {
            for change in op.iter_changes(&old_wv, &new_wv) {
                match change.tag() {
                    similar::ChangeTag::Delete => {
                        if let Some(idx) = change.old_index() {
                            if idx < old_word_ranges.len() {
                                del_spans.push(old_word_ranges[idx].clone());
                            }
                        }
                    }
                    similar::ChangeTag::Insert => {
                        if let Some(idx) = change.new_index() {
                            if idx < new_word_ranges.len() {
                                add_spans.push(new_word_ranges[idx].clone());
                            }
                        }
                    }
                    similar::ChangeTag::Equal => {}
                }
            }
        }

        let del_spans = Self::merge_nearby_spans(del_spans, 1);
        let add_spans = Self::merge_nearby_spans(add_spans, 1);

        let del_spans = Self::extend_spans_to_punctuation(del_spans, old_trimmed);
        let add_spans = Self::extend_spans_to_punctuation(add_spans, new_trimmed);

        Some((del_spans, add_spans))
    }

    /// Split `text` into tokens for word-level diffing.
    ///
    /// Tokens are runs of alphanumeric/underscore characters OR individual
    /// punctuation characters. Whitespace is a separator and not emitted.
    /// This gives much finer granularity than splitting on whitespace alone:
    /// `foo.bar(x)` → `["foo", ".", "bar", "(", "x", ")"]` instead of one
    /// big token.
    ///
    /// `None` once there are more than `max_tokens`, found without reading
    /// the rest of the text.
    pub(crate) fn split_word_ranges(text: &str, max_tokens: usize) -> Option<Vec<Range<usize>>> {
        let mut result = Vec::new();
        let mut word_start: Option<usize> = None;

        for (i, ch) in text.char_indices() {
            if ch.is_whitespace() {
                if let Some(start) = word_start.take() {
                    result.push(start..i);
                }
            } else if ch.is_alphanumeric() || ch == '_' {
                if word_start.is_none() {
                    word_start = Some(i);
                }
            } else {
                // Punctuation: flush current word, emit punct as own token.
                if let Some(start) = word_start.take() {
                    result.push(start..i);
                }
                result.push(i..i + ch.len_utf8());
            }
            if result.len() > max_tokens {
                return None;
            }
        }
        if let Some(start) = word_start {
            result.push(start..text.len());
        }
        (result.len() <= max_tokens).then_some(result)
    }

    /// Merge spans that are close together into contiguous blocks.
    ///
    /// Without this, fine-grained tokenisation produces many small separate
    /// highlights (e.g. `compute`, `x`, `y` each individually highlighted).
    /// Merging with a small gap tolerance produces cleaner visual blocks
    /// (e.g. one highlight covering `compute(x, y)`).
    fn merge_nearby_spans(spans: Vec<Range<usize>>, max_gap: usize) -> Vec<Range<usize>> {
        if spans.is_empty() {
            return spans;
        }
        let mut merged = vec![spans[0].clone()];
        for span in &spans[1..] {
            let last = merged.last_mut().unwrap();
            if span.start <= last.end + max_gap {
                last.end = span.end;
            } else {
                merged.push(span.clone());
            }
        }
        merged
    }

    /// Extend each span over the empty pair of brackets it calls or indexes
    /// with, so `name()`, `name!()` and `name[]` are each marked as one. Any
    /// other punctuation is only marked when it changed itself: a bracket
    /// closing something outside the span is not part of the change.
    fn extend_spans_to_punctuation(spans: Vec<Range<usize>>, text: &str) -> Vec<Range<usize>> {
        spans
            .into_iter()
            .map(|span| {
                let rest = &text[span.end..];
                let pair = ["()", "[]", "!()", "![]"]
                    .into_iter()
                    .find(|pair| rest.starts_with(pair))
                    .map_or(0, str::len);
                span.start..span.end + pair
            })
            .collect()
    }

    /// Whether the two lines have too little in common for marking what
    /// changed to say anything: nearly all of both would be marked.
    fn mostly_replaced(old_text: &str, new_text: &str, spans: &WordSpans) -> bool {
        /// The share of a line, in percent, below which what it kept is
        /// coincidence.
        const MIN_KEPT_PERCENT: usize = 30;
        let kept_too_little = |text: &str, changed: &[Range<usize>]| {
            let mut total = 0;
            let mut kept = 0;
            for (ix, _) in text.char_indices().filter(|(_, ch)| !ch.is_whitespace()) {
                total += 1;
                kept += usize::from(!changed.iter().any(|span| span.contains(&ix)));
            }
            kept * 100 < total * MIN_KEPT_PERCENT
        };
        kept_too_little(old_text, &spans.0) && kept_too_little(new_text, &spans.1)
    }
}

/// Height of one row in the diff viewer's file-operations menu, in pixels at
/// the default UI font size, like the lengths below; they grow with it.
const FILE_MENU_ITEM_HEIGHT: f32 = 26.0;
/// Minimum width of the file-operations menu.
const FILE_MENU_WIDTH: f32 = 220.0;
/// The width of the View popover.
const VIEW_MENU_WIDTH: f32 = 430.0;
/// The width of the names in the View popover, which its choices line up
/// after.
const VIEW_MENU_LABEL_WIDTH: f32 = 116.0;
/// The height of the header's first line.
const HEADER_HEIGHT: f32 = 32.0;
/// Where the header's menus open, from the top of the viewer.
const HEADER_MENU_TOP: f32 = 34.0;
/// The least room the position among the changes takes, so stepping from one
/// to the next, or to another file, leaves the controls after it in place.
const CHANGE_POSITION_WIDTH: f32 = 76.0;
/// Where the menus' dismiss backdrop starts, from the top of the viewer. Must
/// clear the header so the toggle buttons stay clickable.
const HEADER_MENU_BACKDROP_TOP: f32 = HEADER_HEIGHT;

/// A frame for buttons of which exactly one is chosen, so they read as one
/// choice rather than as separate actions.
fn segmented_control(cx: &App) -> gpui::Div {
    let colors = cx.colors();
    div()
        .h_flex()
        .flex_none()
        .p_px()
        .gap_px()
        .rounded_medium()
        .bg(colors.element_background)
}

/// One of the buttons of a [`segmented_control`].
fn segment(id: impl Into<ElementId>, label: SharedString, selected: bool) -> Button {
    Button::new(id, label)
        .size(ButtonSize::Compact)
        .style(ButtonStyle::Subtle)
        .selected(selected)
        .color(if selected {
            Color::Default
        } else {
            Color::Muted
        })
}

/// One option of the View popover: its name and its choices, the current one
/// selected. Choosing one writes it to the diff settings.
fn view_option<T: Copy + PartialEq + 'static>(
    id: &'static str,
    label: SharedString,
    choices: Vec<(T, SharedString)>,
    current: T,
    set: fn(&mut rgitui_settings::DiffSettings, T),
    cx: &App,
) -> gpui::Div {
    let mut row = segmented_control(cx);
    for (ix, (value, text)) in choices.into_iter().enumerate() {
        row = row.child(
            segment(
                ElementId::NamedInteger(id.into(), ix as u64),
                text,
                value == current,
            )
            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                options::update_diff_settings(cx, |diff| set(diff, value));
            }),
        );
    }
    // A pane too narrow for the two side by side stacks them.
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x_2()
        .child(
            div().w(rems_from_px(VIEW_MENU_LABEL_WIDTH)).child(
                Label::new(label)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            ),
        )
        .child(row)
}

impl DiffViewer {
    /// The header's file-operations toggle. Renders nothing when the displayed
    /// content has no whole-file operation.
    fn render_file_menu_button(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.file_menu_operations().is_empty() {
            return div().into_any_element();
        }
        let revision = self.source.revision_label().unwrap_or_default();
        // An overflow button rather than a word: "File" is one of the views
        // beside it, and these are the pane's rarely used actions.
        self.header_menu_button(t!("diff.file.tooltip", revision = revision), cx)
            .into_any_element()
    }

    /// The button that opens the header's menu of rarely used actions.
    fn header_menu_button(&self, tooltip: SharedString, cx: &mut Context<Self>) -> IconButton {
        IconButton::new("diff-file-menu", IconName::MoreHorizontal)
            .size(ButtonSize::Compact)
            .style(ButtonStyle::Subtle)
            .selected(self.file_menu_open)
            .color(Color::Muted)
            .tooltip(tooltip)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.file_menu_open = !this.file_menu_open;
                this.view_menu_open = false;
                // Escape closes the menu, and reaches the focused pane.
                this.focus_handle.focus(window, cx);
                cx.notify();
            }))
    }

    /// The header's View button, which opens the popover of diff options.
    fn render_view_menu_button(&self, cx: &mut Context<Self>) -> AnyElement {
        Button::new("diff-view-menu", t!("diff.view"))
            .size(ButtonSize::Compact)
            .style(ButtonStyle::Subtle)
            .selected(self.view_menu_open)
            .color(Color::Muted)
            .icon(IconName::ChevronDown)
            .icon_position(rgitui_ui::IconPosition::End)
            .tooltip(t!("diff.view.tooltip"))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.toggle_view_menu(cx);
                this.focus_handle.focus(window, cx);
            }))
            .into_any_element()
    }

    /// Open or close the View popover of diff options.
    pub fn toggle_view_menu(&mut self, cx: &mut Context<Self>) {
        self.view_menu_open = !self.view_menu_open;
        self.file_menu_open = false;
        cx.notify();
    }

    /// Close the open header menu. Returns whether there was one.
    pub(crate) fn close_header_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.view_menu_open || self.file_menu_visible();
        self.view_menu_open = false;
        self.file_menu_open = false;
        if open {
            cx.notify();
        }
        open
    }

    /// Wrap long lines, or stop wrapping them, in every diff laid out as this
    /// one is: side by side has a setting of its own.
    pub fn toggle_wrap(&mut self, cx: &mut Context<Self>) {
        let split = self.row_set() == views::RowSet::Split;
        options::update_diff_settings(cx, |diff| {
            let wrap = if split {
                &mut diff.wrap_lines_in_split
            } else {
                &mut diff.wrap_lines
            };
            *wrap = !*wrap;
        });
    }

    /// Mark all whitespace, or stop marking any, in every diff.
    pub fn toggle_whitespace(&mut self, cx: &mut Context<Self>) {
        use rgitui_settings::WhitespaceDisplay;
        options::update_diff_settings(cx, |diff| {
            diff.show_whitespace = match diff.show_whitespace {
                WhitespaceDisplay::Off => WhitespaceDisplay::All,
                WhitespaceDisplay::Trailing | WhitespaceDisplay::All => WhitespaceDisplay::Off,
            };
        });
    }

    /// The View popover: every diff option, written to the settings, so every
    /// open diff and the Settings page follow.
    fn render_view_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        use rgitui_settings::{
            ContextLines, DiffAlgorithm, IgnoreWhitespace, TabWidth, WhitespaceDisplay,
        };
        let diff = cx.global::<SettingsState>().settings().diff.clone();
        let check = |on: bool| {
            if on {
                rgitui_ui::CheckState::Checked
            } else {
                rgitui_ui::CheckState::Unchecked
            }
        };
        let digits = |n: usize| SharedString::from(n.to_string());
        let wrap = self.wrap_active(cx);
        let view = cx.weak_entity();
        let card = div()
            .id("diff-view-menu-popover")
            .v_flex()
            .w_full()
            .max_h_full()
            .p_3()
            .gap_1p5()
            .elevation_2(cx)
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                |_: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                },
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_x_4()
                    .child(
                        rgitui_ui::Checkbox::new("diff-view-wrap", check(wrap))
                            .label(t!("diff.view.wrap"))
                            .on_toggle(move |_, cx| {
                                view.update(cx, |this, cx| this.toggle_wrap(cx)).ok();
                            }),
                    )
                    .child(
                        rgitui_ui::Checkbox::new(
                            "diff-view-numbers",
                            check(diff.show_line_numbers),
                        )
                        .label(t!("diff.view.line_numbers"))
                        .on_toggle(|_, cx| {
                            options::update_diff_settings(cx, |diff| {
                                diff.show_line_numbers = !diff.show_line_numbers
                            });
                        }),
                    ),
            )
            .child(view_option(
                "diff-view-whitespace",
                t!("diff.view.whitespace"),
                vec![
                    (WhitespaceDisplay::Off, t!("diff.view.whitespace.off")),
                    (
                        WhitespaceDisplay::Trailing,
                        t!("diff.view.whitespace.trailing"),
                    ),
                    (WhitespaceDisplay::All, t!("diff.view.whitespace.all")),
                ],
                diff.show_whitespace,
                |diff, value| diff.show_whitespace = value,
                cx,
            ))
            .child(view_option(
                "diff-view-ignore-whitespace",
                t!("diff.view.ignore_whitespace"),
                vec![
                    (
                        IgnoreWhitespace::None,
                        t!("diff.view.ignore_whitespace.none"),
                    ),
                    (
                        IgnoreWhitespace::AtEndOfLine,
                        t!("diff.view.ignore_whitespace.at_eol"),
                    ),
                    (
                        IgnoreWhitespace::Amount,
                        t!("diff.view.ignore_whitespace.amount"),
                    ),
                    (IgnoreWhitespace::All, t!("diff.view.ignore_whitespace.all")),
                ],
                diff.ignore_whitespace,
                |diff, value| diff.ignore_whitespace = value,
                cx,
            ))
            .child(view_option(
                "diff-view-context",
                t!("diff.view.context"),
                ContextLines::ALL
                    .into_iter()
                    .map(|lines| {
                        let label = match lines.lines() {
                            Some(count) => digits(count as usize),
                            None => t!("diff.view.context.whole_file"),
                        };
                        (lines, label)
                    })
                    .collect(),
                diff.context_lines,
                |diff, value| diff.context_lines = value,
                cx,
            ))
            .child(view_option(
                "diff-view-word-diff",
                t!("diff.view.word_diff"),
                vec![
                    (WordDiff::Off, t!("diff.view.word_diff.off")),
                    (WordDiff::Words, t!("diff.view.word_diff.words")),
                    (WordDiff::Characters, t!("diff.view.word_diff.characters")),
                ],
                diff.word_diff,
                |diff, value| diff.word_diff = value,
                cx,
            ))
            .child(view_option(
                "diff-view-tab-width",
                t!("diff.view.tab_width"),
                TabWidth::ALL
                    .into_iter()
                    .map(|width| (width, digits(width.columns())))
                    .collect(),
                diff.tab_width,
                |diff, value| diff.tab_width = value,
                cx,
            ))
            .child(view_option(
                "diff-view-algorithm",
                t!("diff.view.algorithm"),
                vec![
                    (DiffAlgorithm::Default, t!("diff.view.algorithm.default")),
                    (DiffAlgorithm::Patience, t!("diff.view.algorithm.patience")),
                    (DiffAlgorithm::Minimal, t!("diff.view.algorithm.minimal")),
                ],
                diff.algorithm,
                |diff, value| diff.algorithm = value,
                cx,
            ));
        // The diff panel can be shorter than the options are tall. The frame
        // spans what is left of the panel under the header and the card
        // scrolls inside it, so no option ends up below the window's edge.
        div()
            .absolute()
            .top(rems_from_px(HEADER_MENU_TOP))
            .right(px(8.))
            .bottom(px(8.))
            .left(px(8.))
            .flex()
            .flex_col()
            .items_end()
            .child(
                div()
                    .w_full()
                    .max_w(rems_from_px(VIEW_MENU_WIDTH))
                    .max_h_full()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(rgitui_ui::scrollable("diff-view-menu-scroll", card)),
            )
            .into_any_element()
    }

    /// True when the file-operations menu is open and has something to show.
    ///
    /// Both the menu and its dismiss backdrop are gated on this, so the backdrop
    /// can never outlive the menu and swallow clicks over the diff body.
    fn file_menu_visible(&self) -> bool {
        self.file_menu_open
            && (self.three_way_diff.is_some() || !self.file_menu_operations().is_empty())
    }

    /// A backdrop over the diff body that dismisses the open header menu: the
    /// file-operations menu or the View popover.
    ///
    /// Starts below the header so the toggle buttons stay uncovered: a backdrop
    /// over a button would eat its mouse-down, and the button would reopen the
    /// menu it had just closed.
    fn render_header_menu_backdrop(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.file_menu_visible() && !self.view_menu_open {
            return None;
        }
        Some(
            div()
                .id("diff-file-menu-backdrop")
                .absolute()
                .top(rems_from_px(HEADER_MENU_BACKDROP_TOP))
                .left_0()
                .right_0()
                .bottom_0()
                // The rows under an open menu do not answer the pointer: a
                // hunk's button lighting up beneath it would look pressable.
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.close_header_menu(cx);
                        cx.stop_propagation();
                    }),
                )
                .into_any_element(),
        )
    }

    /// The open header menu, positioned under its toggle: the View popover or
    /// the file-operations menu.
    fn render_header_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.view_menu_open {
            return Some(self.render_view_menu(cx));
        }
        if !self.file_menu_visible() {
            return None;
        }
        let revision = self.source.revision_label();

        let mut menu = div()
            .id("diff-file-menu-popover")
            .absolute()
            .top(rems_from_px(HEADER_MENU_TOP))
            .right(px(8.))
            .v_flex()
            .min_w(rems_from_px(FILE_MENU_WIDTH))
            .p_1()
            .elevation_2(cx)
            .occlude()
            // Clicking inside the menu must not reach the viewer's own click
            // handler, which would steal focus and re-render underneath.
            .on_mouse_down(
                MouseButton::Left,
                |_: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                },
            );

        if self.three_way_diff.is_some() {
            menu = menu
                .child(self.header_menu_item(
                    "conflict-open-editor",
                    t!("diff.conflict.open_file"),
                    Some("E"),
                    Self::open_conflict_in_editor,
                    cx,
                ))
                .child(self.header_menu_item(
                    "conflict-stage-working",
                    t!("diff.conflict.stage_working_copy"),
                    None,
                    Self::stage_conflict_working_copy,
                    cx,
                ))
                .child(self.header_menu_item(
                    "conflict-reload",
                    t!("diff.conflict.reload"),
                    None,
                    Self::reload_conflict,
                    cx,
                ));
            return Some(menu.into_any_element());
        }

        if let Some(revision) = &revision {
            menu = menu.child(
                div().px_2().pt_0p5().pb_1().child(
                    Label::new(SharedString::from(revision.clone()))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            );
        }

        for operation in self.file_menu_operations() {
            menu = menu.child(self.header_menu_item(
                operation.key(),
                operation.file_menu_label(),
                None,
                move |this, cx| this.request_whole_file_patch(operation, cx),
                cx,
            ));
        }

        Some(menu.into_any_element())
    }

    /// An entry of the header's menu, in the metrics of the app's other menus.
    fn header_menu_item(
        &self,
        key: &'static str,
        label: SharedString,
        shortcut: Option<&'static str>,
        run: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.colors();
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        div()
            .id(SharedString::from(format!("diff-file-menu-{key}")))
            .h_flex()
            .w_full()
            .h(rems_from_px(FILE_MENU_ITEM_HEIGHT))
            .px_2()
            .gap_4()
            .rounded_medium()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.file_menu_open = false;
                run(this, cx);
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .child(Label::new(label).size(LabelSize::Small)),
            )
            .children(shortcut.map(|shortcut| {
                Label::new(shortcut)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
            }))
    }

    /// The pane itself: focus target, key context and the end of a mouse
    /// selection.
    ///
    /// Every state goes through here, the empty, loading and error ones too. A
    /// state drawn without `track_focus` leaves a focused viewer (Alt+4 with no
    /// file open) pointing at an element missing from the frame, and gpui then
    /// drops every command until something else takes focus.
    ///
    /// Keyboard focus is marked by the workspace's focus rail over the panel,
    /// the same for all four panels, so the pane draws no ring of its own.
    fn render_container(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let editor_bg = cx.colors().editor_background;
        div()
            .id("diff-viewer")
            .track_focus(&self.focus_handle)
            // Bindings scoped to `DiffViewer` resolve to `diff::*` actions the
            // workspace root handles; this crate cannot name them itself.
            .key_context(if self.display_mode == DiffDisplayMode::ThreeWay {
                "DiffViewer ConflictResolver"
            } else {
                "DiffViewer"
            })
            .on_mouse_up(MouseButton::Left, cx.listener(Self::end_mouse_selection))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::end_mouse_selection))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.focus_handle.focus(window, cx);
                cx.notify();
            }))
            .v_flex()
            .size_full()
            .overflow_hidden()
            // `relative` so the file-operations menu can be positioned against
            // this container rather than the window.
            .relative()
            .bg(editor_bg)
    }

    /// What the pane shows in place of rows — an error, a load in progress, no
    /// file, or a file whose diff has no lines — or `None` when there are rows.
    fn render_status_body(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let is_conflict = self.display_mode == DiffDisplayMode::ThreeWay;
        let content: AnyElement = if let Some(message) = &self.error {
            error_message(
                if is_conflict {
                    t!("diff.error.conflict_title")
                } else {
                    t!("diff.error.title")
                },
                SharedString::from(message.clone()),
            )
            .when(is_conflict, |element| {
                element.child(
                    Button::new("conflict-error-open", t!("diff.open_file"))
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Outlined)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.open_conflict_in_editor(cx);
                        })),
                )
            })
            .into_any_element()
        } else if self.loading {
            if self.loading_indicator_visible {
                Spinner::new()
                    .label(if is_conflict {
                        t!("diff.loading_conflict")
                    } else {
                        t!("diff.loading")
                    })
                    .into_any_element()
            } else {
                div().into_any_element()
            }
        } else if self.diff.is_none() && self.three_way_diff.is_none() {
            let (title, description) = match self.nothing_left {
                None => (t!("diff.empty.title"), t!("diff.empty.description")),
                Some(NothingLeft::AllStaged) => (
                    t!("diff.empty.all_staged.title"),
                    t!("diff.empty.all_staged.description"),
                ),
                Some(NothingLeft::AllConflictsResolved) => (
                    t!("diff.empty.all_resolved.title"),
                    t!("diff.empty.all_resolved.description"),
                ),
            };
            EmptyState::new(title)
                .description(description)
                .into_any_element()
        } else if !is_conflict && self.row_count() == 0 {
            self.render_no_changes(cx)
        } else {
            return None;
        };
        Some(self.render_centered_status(content))
    }

    /// A status message in the middle of the pane's body.
    fn render_centered_status(&self, content: AnyElement) -> AnyElement {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            // Whatever cannot fit is clipped to the diff column rather
            // than drawn over its neighbours.
            .overflow_hidden()
            .child(content)
            .into_any_element()
    }

    /// The bar naming the file on screen. `show_controls` adds the controls
    /// that act on rows, which are left out while there are none.
    fn render_file_header(
        &self,
        show_controls: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let path = self.file_path.as_deref()?;
        let colors = cx.colors();
        let toolbar_bg = colors.toolbar_background;
        let border_variant = colors.border_variant;
        let is_conflict = self.display_mode == DiffDisplayMode::ThreeWay;
        let (name, directory) = split_file_path(path);
        let (icon, icon_color) = if is_conflict {
            (IconName::FileConflict, Color::Conflict)
        } else {
            match &self.diff {
                Some(diff) => file_change_icon(diff.kind),
                None => (IconName::File, Color::Muted),
            }
        };
        let (state_label, state_color) = self.source_badge();
        let full_path: SharedString = path.to_string().into();

        let title = div()
            .id("diff-file-title")
            .h_flex()
            .h(rems_from_px(HEADER_HEIGHT))
            .flex_1()
            .min_w(px(160.))
            // Clip rather than spill under the controls when a narrow pane
            // leaves the title less room than its shortest form.
            .overflow_hidden()
            .gap_1p5()
            .tooltip(rgitui_ui::Tooltip::text(full_path.clone()))
            .child(Icon::new(icon).size(IconSize::Small).color(icon_color))
            .child(
                div().flex_shrink_0().child(
                    Label::new(SharedString::from(name.to_string()))
                        .size(LabelSize::Small)
                        .weight(FontWeight::MEDIUM),
                ),
            )
            .when(!directory.is_empty(), |element| {
                element.child(
                    div().min_w_0().child(
                        Label::new(SharedString::from(directory.to_string()))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    ),
                )
            })
            // A renamed or copied file names where it came from, so the
            // change reads as one file moved rather than one deleted and
            // another added.
            .when_some(self.moved_from_label(), |title, moved_from| {
                title.child(
                    div().min_w_0().child(
                        Label::new(moved_from)
                            .size(LabelSize::XSmall)
                            .color(Color::Renamed)
                            .truncate(),
                    ),
                )
            })
            // A separator keeps the state from reading as the end of the path.
            // A conflict leaves it out: the icon and the progress count on the
            // right already say it, and the resolver needs the room. So does a
            // file with no changes, such as one opened from a search.
            .when_some(
                state_label.filter(|_| !is_conflict),
                |title, state_label| {
                    title.child(
                        div()
                            .h_flex()
                            .flex_shrink_0()
                            .gap_1p5()
                            .child(
                                Label::new("\u{00B7}")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Placeholder),
                            )
                            .child(
                                Label::new(state_label)
                                    .size(LabelSize::XSmall)
                                    .color(state_color),
                            ),
                    )
                },
            );

        let copied = self.path_copied;
        let copy_button = IconButton::new(
            "diff-copy-path",
            if copied {
                IconName::Check
            } else {
                IconName::Copy
            },
        )
        .size(ButtonSize::Compact)
        .color(if copied { Color::Success } else { Color::Muted })
        .tooltip(if copied {
            t!("diff.copy_path.copied")
        } else {
            t!("diff.copy_path.tooltip")
        })
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.copy_path(cx);
        }));
        // Beside the path it copies, so it stays with it when the controls wrap.
        let title = title.child(div().flex_shrink_0().child(copy_button));

        let mut controls = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_end()
            .min_h(rems_from_px(HEADER_HEIGHT))
            .gap_1();
        if let (false, Some(diff)) = (is_conflict, &self.diff) {
            let presentation = self.presentation();
            // A stash is also a merge commit, but its first parent is exactly
            // what it holds; only a real merge gets the note.
            if diff.against_first_parent && matches!(self.source, DiffSource::Commit(_)) {
                controls = controls.child(
                    div()
                        .id("diff-first-parent")
                        .pr_1()
                        .tooltip(rgitui_ui::Tooltip::text(t!(
                            "diff.header.first_parent.tooltip"
                        )))
                        .child(
                            Label::new(t!("diff.header.first_parent"))
                                .size(LabelSize::XSmall)
                                .color(Color::Warning),
                        ),
                );
            }
            if show_controls {
                if presentation == views::Presentation::File && self.file.missing_final_newline {
                    controls = controls.child(
                        div()
                            .id("file-no-final-newline")
                            .pr_1()
                            .tooltip(rgitui_ui::Tooltip::text(t!(
                                "diff.file_view.no_final_newline.tooltip"
                            )))
                            .child(
                                Label::new(t!("diff.file_view.no_final_newline"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Placeholder),
                            ),
                    );
                }
                if let Some(position) = self.position_label() {
                    controls = controls.child(self.render_change_stepper(
                        position,
                        Color::Muted,
                        (t!("diff.change.previous"), t!("diff.change.next")),
                        cx,
                    ));
                }
            }
            // A change with no lines — a binary file, a mode change — has no
            // count worth a "+0 −0".
            if diff.additions + diff.deletions > 0 {
                controls = controls.child(
                    div().pr_1().child(
                        DiffStat::new(diff.additions, diff.deletions)
                            .count_changes(line_count_id(&self.source, self.file_path.as_deref())),
                    ),
                );
            }
            // What not every file has comes first, and the controls every file
            // has keep one distance from the pane's edge: Split is in the same
            // place on the next file.
            if let Some(toggle) = self.render_rendered_toggle(cx) {
                controls = controls.child(toggle);
            }
            // Picking lines is for acting on them: content that offers no
            // operation has nothing to pick them for.
            if show_controls
                && presentation == views::Presentation::Changes
                && !self.operations().is_empty()
            {
                let line_keys = self
                    .operations()
                    .iter()
                    .map(|operation| key_hint(operation.key()).to_string())
                    .collect::<Vec<_>>()
                    .join(" / ");
                controls = controls.child(
                    Button::new("diff-line-mode", t!("diff.lines"))
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Subtle)
                        .icon(IconName::Menu)
                        .selected(self.partial_mode)
                        .color(Color::Muted)
                        .tooltip_fn(rgitui_ui::Tooltip::with_shortcut(
                            t!("diff.lines.tooltip", keys = line_keys),
                            key_hint("p"),
                        ))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.toggle_partial_mode(cx);
                        })),
                );
            }
            // The view controls stay when there are no rows: a file too large
            // to show whole needs the way back to its diff.
            if presentation == views::Presentation::Image {
                if show_controls {
                    controls = controls.child(self.render_zoom_switch(cx));
                }
            } else if self.offers_text_views() {
                controls = controls.child(self.render_mode_switch(cx));
            }
            if presentation != views::Presentation::Image {
                controls = controls.child(self.render_view_menu_button(cx));
            }
            if !diff.hunks.is_empty() {
                controls = controls.child(self.render_file_menu_button(cx));
            }
        }
        if show_controls && is_conflict {
            controls = controls.children(self.render_conflict_controls(cx));
        }

        // In a narrow pane the controls wrap onto a second line under the
        // title rather than running out of the pane or squeezing the title to
        // nothing.
        Some(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .w_full()
                .min_h(rems_from_px(HEADER_HEIGHT))
                .flex_shrink_0()
                .px_2()
                .gap_x_2()
                .bg(toolbar_bg)
                .border_b_1()
                .border_color(border_variant)
                .child(title)
                .child(controls)
                .into_any_element(),
        )
    }

    /// The badge naming where the content is from. `None` for a file in the
    /// working tree that has no changes there.
    fn source_badge(&self) -> (Option<SharedString>, Color) {
        let unchanged = self.source == DiffSource::Worktree
            && self.diff.as_ref().is_some_and(|diff| {
                diff.hunks.is_empty()
                    && diff.kind == FileChangeKind::Modified
                    && self.content_is_unchanged()
            });
        if unchanged {
            return (None, Color::Muted);
        }
        let (label, color) = self.source.badge();
        (Some(label), color)
    }

    /// The controls of the conflict resolver: how far along it is, a step to
    /// each conflict, one side for all that are left, and the save that
    /// finishes the file.
    fn render_conflict_controls(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let unresolved = self.unresolved_conflict_count();
        let total = self.conflict_choices.len();
        let mut controls = vec![self
            .render_change_stepper(
                conflict_progress_label(unresolved, total),
                if unresolved == 0 {
                    Color::Added
                } else {
                    Color::Conflict
                },
                (
                    t!("diff.conflict.previous.tooltip"),
                    t!("diff.conflict.next.tooltip"),
                ),
                cx,
            )
            .into_any_element()];
        // One conflict has buttons of its own that do the same.
        if total > 1 {
            controls.push(
                segmented_control(cx)
                    .child(
                        segment(
                            "conflict-all-current",
                            t!("diff.conflict.all_current"),
                            false,
                        )
                        .disabled(unresolved == 0)
                        .tooltip(t!("diff.conflict.all_current.tooltip"))
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.use_current_for_all_conflicts(cx);
                            },
                        )),
                    )
                    .child(
                        segment(
                            "conflict-all-incoming",
                            t!("diff.conflict.all_incoming"),
                            false,
                        )
                        .disabled(unresolved == 0)
                        .tooltip(t!("diff.conflict.all_incoming.tooltip"))
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.use_incoming_for_all_conflicts(cx);
                            },
                        )),
                    )
                    .into_any_element(),
            );
        }
        controls.push(
            self.header_menu_button(t!("diff.conflict.menu.tooltip"), cx)
                .into_any_element(),
        );
        controls.push(
            Button::new("conflict-save", t!("diff.conflict.save"))
                .size(ButtonSize::Compact)
                .style(ButtonStyle::Primary)
                .disabled(unresolved > 0)
                .tooltip_fn(rgitui_ui::Tooltip::with_shortcut(
                    if unresolved > 0 {
                        t!("diff.conflict.save.blocked")
                    } else {
                        t!("diff.conflict.save.tooltip")
                    },
                    CONFLICT_SAVE_KEY,
                ))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.save_conflict_result(cx);
                }))
                .into_any_element(),
        );
        controls
    }

    /// Where the cursor is among the changes — `position` — between the
    /// buttons that step to the previous and the next one, which carry the
    /// keys that do the same. `tooltips` name the two, previous first.
    fn render_change_stepper(
        &self,
        position: SharedString,
        color: Color,
        tooltips: (SharedString, SharedString),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (previous, next) = tooltips;
        div()
            .h_flex()
            .gap_0p5()
            .pr_1()
            .child(
                IconButton::new("diff-previous-change", IconName::ChevronUp)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip_fn(rgitui_ui::Tooltip::with_shortcut(previous, "["))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.select_prev_hunk(cx);
                    })),
            )
            .child(
                div()
                    .h_flex()
                    .justify_center()
                    .min_w(rems_from_px(CHANGE_POSITION_WIDTH))
                    .child(Label::new(position).size(LabelSize::XSmall).color(color)),
            )
            .child(
                IconButton::new("diff-next-change", IconName::ChevronDown)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip_fn(rgitui_ui::Tooltip::with_shortcut(next, "]"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.select_next_hunk(cx);
                    })),
            )
            .into_any_element()
    }

    /// Where the cursor is among the stops of the next/previous-hunk keys:
    /// hunks in a diff, changes in the whole file.
    fn position_label(&self) -> Option<SharedString> {
        match self.row_set() {
            views::RowSet::Unified | views::RowSet::Split => {
                let total = self.diff.as_ref()?.hunks.len();
                if total == 0 {
                    return None;
                }
                Some(match self.current_hunk_index() {
                    Some(index) => t!("diff.hunk_position", current = index + 1, total = total),
                    None => tp!("diff.hunks", total),
                })
            }
            views::RowSet::File => self.file_change_position(),
            views::RowSet::Markdown => self.prose_change_position(),
            views::RowSet::ThreeWay | views::RowSet::None => None,
        }
    }

    /// The Unified / Split / File choice, as adjacent buttons with the
    /// current one selected. The first two lay out the change, the third
    /// shows the whole file it was made in.
    fn render_mode_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let in_file_view = self.view == ContentView::File;
        let layout = self.preferred_layout;
        let option = |id: &'static str,
                      label: SharedString,
                      tooltip: SharedString,
                      key: &'static str,
                      selected: bool| {
            segment(id, label, selected)
                .tooltip_fn(rgitui_ui::Tooltip::with_shortcut(tooltip, key_hint(key)))
        };
        segmented_control(cx)
            .child(
                option(
                    "diff-mode-unified",
                    t!("diff.mode.unified"),
                    t!("diff.mode.unified.tooltip"),
                    "d",
                    !in_file_view && layout == DiffDisplayMode::Unified,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.show_changes(DiffDisplayMode::Unified, cx);
                })),
            )
            .child(
                option(
                    "diff-mode-split",
                    t!("diff.mode.split"),
                    t!("diff.mode.split.tooltip"),
                    "d",
                    !in_file_view && layout == DiffDisplayMode::SideBySide,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.show_changes(DiffDisplayMode::SideBySide, cx);
                })),
            )
            .child(
                option(
                    "diff-mode-file",
                    t!("diff.mode.file"),
                    t!("diff.mode.file.tooltip"),
                    "f",
                    in_file_view,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.set_view(ContentView::File, cx);
                })),
            )
            .into_any_element()
    }

    /// The toggle between a file's source and its rendered form, for the
    /// kinds that have one.
    fn render_rendered_toggle(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tooltip = match self.file_kind()? {
            FileKind::Markdown if self.is_rendered() => t!("diff.preview.markdown.on"),
            FileKind::Markdown => t!("diff.preview.markdown.off"),
            FileKind::Image(ImageKind::Svg) if self.is_rendered() => t!("diff.preview.svg.on"),
            FileKind::Image(ImageKind::Svg) => t!("diff.preview.svg.off"),
            FileKind::Text | FileKind::Image(_) => return None,
        };
        let selected = self.is_rendered();
        Some(
            Button::new("diff-preview", t!("diff.preview"))
                .size(ButtonSize::Compact)
                .style(ButtonStyle::Subtle)
                .icon(IconName::Eye)
                .selected(selected)
                .color(Color::Muted)
                .tooltip_fn(rgitui_ui::Tooltip::with_shortcut(tooltip, key_hint("m")))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.toggle_rendered(cx);
                }))
                .into_any_element(),
        )
    }

    /// A column's heading in the conflict view: which side it is and the
    /// branch and commit it came from, or `fallback` where neither is known.
    fn conflict_column_title(
        label: SharedString,
        side: Option<&ConflictSide>,
        fallback: SharedString,
        cx: &App,
    ) -> gpui::Div {
        let name = side.and_then(|side| side.name.clone());
        let commit = side.and_then(|side| side.oid).map(|oid| oid.to_string());
        let detail = match (&name, &commit) {
            (None, None) => Some(fallback),
            (name, _) => name.clone().map(SharedString::from),
        };
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .h_flex()
            .h(rems_from_px(26.))
            .px_2()
            .gap_1p5()
            .child(
                div().flex_shrink_0().child(
                    Label::new(label)
                        .size(LabelSize::XSmall)
                        .weight(FontWeight::SEMIBOLD),
                ),
            )
            // One line high and wrapping, so that a narrow column drops the
            // commit rather than the name.
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .flex_1()
                    .min_w_0()
                    .h(rems_from_px(18.))
                    .line_height(rems_from_px(18.))
                    .overflow_hidden()
                    .gap_x_1p5()
                    .children(detail.map(|detail| {
                        div().max_w_full().child(
                            Label::new(detail)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .truncate(),
                        )
                    }))
                    .children(commit.map(|commit: String| {
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .code_font_family(cx)
                            .text_color(cx.colors().text_placeholder)
                            .child(SharedString::from(short_oid(&commit).to_string()))
                    })),
            )
    }

    /// Where the displayed file was renamed or copied from, as the header
    /// says it.
    fn moved_from_label(&self) -> Option<SharedString> {
        let diff = self.diff.as_ref()?;
        let old_path = diff.old_path.as_ref()?.display().to_string();
        Some(if diff.kind == FileChangeKind::Copied {
            t!("diff.header.copied_from", path = old_path)
        } else {
            t!("diff.header.renamed_from", path = old_path)
        })
    }

    /// Copy the displayed file's repository-relative path, and confirm it on
    /// the button for a moment.
    fn copy_path(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.file_path.clone() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(path));
        self.path_copied = true;
        cx.notify();
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1500))
                .await;
            this.update(cx, |this, cx| {
                this.path_copied = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for DiffViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        log::trace!(
            "DiffViewer::render: path={:?} display_rows={} sbs_rows={}",
            self.file_path,
            self.display_rows.len(),
            self.sbs_rows.len()
        );
        // The diff's own states come first: a failure, a load in progress or
        // no file at all read the same whatever the file would be shown as.
        if self.error.is_none() && !self.loading && self.diff.is_some() {
            match self.presentation() {
                views::Presentation::File => return self.render_file_view(window, cx),
                views::Presentation::Image => return self.render_image_view(cx),
                views::Presentation::Markdown => return self.render_prose_view(cx),
                views::Presentation::Changes => {}
            }
        }
        if let Some(body) = self.render_status_body(cx) {
            let mut container = self.render_container(cx);
            if let Some(header) = self.render_file_header(false, cx) {
                container = container.child(header);
            }
            return container.child(body).into_any_element();
        }

        let colors = cx.colors();
        let toolbar_bg = colors.toolbar_background;
        let border_variant = colors.border_variant;
        let display_mode = self.display_mode;
        // Unified and side by side follow the wrap setting; the conflict view
        // always wraps, so its three columns stay aligned.
        let wrap_enabled = self.wrap_active(cx);
        self.prepare_text_selection(cx);
        let painter = self.row_painter(window, cx);
        let row_height = painter.row_height;
        let display_longest_row_ix = self.display_longest_row_ix;

        // Restore scroll position after a display mode switch. The deferred scroll is
        // applied by GPUI's layout pass before the list content is painted, so the
        // user sees the correct scroll position immediately.
        if let Some(top_ix) = self.pending_scroll_top.take() {
            let target_ix = top_ix.min(self.row_count().saturating_sub(1));
            self.scroll_row_into_view(target_ix, ScrollStrategy::Top, cx);
        }

        log::debug!(
            target: "rgitui::diff",
            "render mode={:?} wrap={} row_height={} rows={}",
            display_mode,
            wrap_enabled,
            row_height,
            self.row_count(),
        );

        let list = match display_mode {
            DiffDisplayMode::Unified => {
                let rows = Arc::clone(&self.display_rows);
                let row_count = rows.len();
                let painter = painter.clone();
                self.rows_list(
                    "diff-lines",
                    row_count,
                    wrap_enabled,
                    Some(display_longest_row_ix),
                    move |range, window, _cx| {
                        range
                            .map(|row| painter.unified_row(row, &rows[row], window))
                            .collect()
                    },
                )
            }
            DiffDisplayMode::SideBySide => {
                let rows = Arc::clone(&self.sbs_rows);
                let row_count = rows.len();
                let painter = painter.clone();
                // Unwrapped, the list is the pane's width and each side
                // scrolls inside its own column, both by one shared offset.
                self.rows_list(
                    "diff-lines-sbs",
                    row_count,
                    wrap_enabled,
                    None,
                    move |range, window, _cx| {
                        range
                            .map(|row| painter.split_row(row, &rows[row], window))
                            .collect()
                    },
                )
            }
            DiffDisplayMode::ThreeWay => {
                let rows = Arc::clone(&self.three_way_rows);
                let row_count = rows.len();
                let painter = painter.clone();
                self.rows_list(
                    "diff-lines-tw",
                    row_count,
                    wrap_enabled,
                    None,
                    move |range, window, _cx| {
                        range
                            .map(|row| painter.three_way_row(row, &rows[row], window))
                            .collect()
                    },
                )
            }
        };

        let mut container = self.render_container(cx);
        if let Some(header) = self.render_file_header(true, cx) {
            container = container.child(header);
        }

        if self.display_mode == DiffDisplayMode::ThreeWay {
            let sides = self.three_way_diff.as_ref().map(|diff| &diff.sides);
            let divided = |column: gpui::Div| column.border_r_1().border_color(border_variant);
            container = container.child(
                div()
                    .w_full()
                    .flex_none()
                    .h_flex()
                    .bg(toolbar_bg)
                    .border_b_1()
                    .border_color(border_variant)
                    .child(divided(Self::conflict_column_title(
                        t!("diff.conflict.column.current"),
                        sides.map(|sides| &sides.current),
                        t!("diff.conflict.column.current_detail"),
                        cx,
                    )))
                    .child(divided(Self::conflict_column_title(
                        t!("diff.conflict.column.result"),
                        None,
                        t!("diff.conflict.column.result_detail"),
                        cx,
                    )))
                    .child(Self::conflict_column_title(
                        t!("diff.conflict.column.incoming"),
                        sides.map(|sides| &sides.incoming),
                        t!("diff.conflict.column.incoming_detail"),
                        cx,
                    )),
            );
        }

        // The vertical scrollbar lies over the rows, whose colours run to the
        // pane's edge; a horizontal one goes below them while unwrapped lines
        // run past it: the unified list scrolls sideways as a whole, the two
        // sides of the side-by-side view by the offset they share. The
        // conflict view always wraps. Wrap mode is backed by `gpui::list`, so
        // the vertical scrollbar drives `ListState`; unwrapped, the uniform
        // list's base `ScrollHandle`.
        let vscroll: AnyElement = if wrap_enabled {
            // Wrap mode is backed by `gpui::list`, whose measured content height
            // grows as rows scroll into view. Drive the scrollbar from a fixed
            // per-row estimate instead so the thumb keeps a constant size.
            Scrollbar::vertical(
                "diff-vscroll",
                EstimatedListScroll::new(
                    self.wrap_list_state.clone(),
                    self.row_count(),
                    px(row_height),
                ),
            )
            .overlay()
            .into_any_element()
        } else {
            Scrollbar::vertical(
                "diff-vscroll",
                self.scroll_handle.0.borrow().base_handle.clone(),
            )
            .overlay()
            .into_any_element()
        };

        // The selection's tracker covers the rows, ahead of them, so it
        // follows a drag across and past them.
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
                    .child(list)
                    .child(vscroll),
            );

        let mut body = div().v_flex().flex_grow(1.0).min_h(px(0.)).child(list_row);
        if !wrap_enabled {
            match display_mode {
                DiffDisplayMode::Unified => {
                    let h_handle = self.scroll_handle.0.borrow().base_handle.clone();
                    if overflows_sideways(&h_handle) {
                        body = body.child(Scrollbar::horizontal("diff-hscroll", h_handle));
                    }
                }
                DiffDisplayMode::SideBySide if overflows_sideways(&self.split_scroll) => {
                    body = body.child(Scrollbar::horizontal(
                        "diff-split-hscroll",
                        self.split_scroll.clone(),
                    ));
                }
                DiffDisplayMode::SideBySide | DiffDisplayMode::ThreeWay => {}
            }
        }
        container = container.child(body);
        // Backdrop first so the menu paints on top of it.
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_conflict_diff(sections: Vec<MergeSection>) -> ThreeWayFileDiff {
        ThreeWayFileDiff {
            path: std::path::PathBuf::from("conflict.txt"),
            sections,
            snapshot: ConflictSnapshot {
                ancestor_oid: None,
                ancestor_mode: None,
                ours_oid: None,
                ours_mode: None,
                theirs_oid: None,
                theirs_mode: None,
                worktree: rgitui_git::ConflictWorktreeSnapshot::Missing,
            },
            ancestor_exists: true,
            ours_exists: true,
            theirs_exists: true,
            is_binary: false,
            is_special_file: false,
            result_mode: 0o100644,
            sides: Default::default(),
        }
    }

    #[test]
    fn assembles_independent_conflict_choices_without_normalizing_bytes() {
        let diff = text_conflict_diff(vec![
            MergeSection::Resolved(b"prefix\r\n".to_vec()),
            MergeSection::Conflict {
                ancestor: b"base-a\r\n".to_vec(),
                ours: b"current-a\r\n".to_vec(),
                theirs: b"incoming-a\r\n".to_vec(),
            },
            MergeSection::Resolved(b"middle\r\n".to_vec()),
            MergeSection::Conflict {
                ancestor: b"base-b".to_vec(),
                ours: b"current-b".to_vec(),
                theirs: b"incoming-b".to_vec(),
            },
        ]);

        let content = assemble_text_resolution(
            &diff,
            &[
                Some(ConflictChoice::Theirs),
                Some(ConflictChoice::BothOursFirst),
            ],
        )
        .unwrap();

        assert_eq!(
            content,
            b"prefix\r\nincoming-a\r\nmiddle\r\ncurrent-bincoming-b"
        );
    }

    #[test]
    fn unresolved_choice_cannot_be_assembled() {
        let diff = text_conflict_diff(vec![MergeSection::Conflict {
            ancestor: b"base\n".to_vec(),
            ours: b"current\n".to_vec(),
            theirs: b"incoming\n".to_vec(),
        }]);
        assert_eq!(assemble_text_resolution(&diff, &[None]), None);
    }

    #[test]
    fn clamp_row_keeps_a_cursor_inside_the_rows() {
        assert_eq!(clamp_row(Some(5), 10), Some(5));
        assert_eq!(clamp_row(Some(12), 10), Some(9));
        assert_eq!(clamp_row(Some(0), 0), None);
        assert_eq!(clamp_row(None, 10), None);
    }

    #[test]
    fn nearest_new_line_row_prefers_the_exact_line() {
        let rows = vec![
            DisplayRow::HunkHeader {
                header: "@@ -10,3 +10,3 @@".into(),
                context_name: String::new(),
                hunk_index: 0,
            },
            DisplayRow::Line {
                old_num: Some(10),
                new_num: Some(10),
                styled: StyledLine::plain("a"),
                kind: DisplayLineKind::Context,
            },
            DisplayRow::Line {
                old_num: Some(11),
                new_num: None,
                styled: StyledLine::plain("b"),
                kind: DisplayLineKind::Deletion,
            },
            DisplayRow::Line {
                old_num: None,
                new_num: Some(11),
                styled: StyledLine::plain("c"),
                kind: DisplayLineKind::Addition,
            },
        ];
        assert_eq!(nearest_new_line_row(&rows, 11), Some(3));
        assert_eq!(nearest_new_line_row(&rows, 2), Some(1));
        assert_eq!(nearest_new_line_row(&rows, 400), Some(3));
        assert_eq!(nearest_new_line_row(&rows[..1], 5), None);
    }

    #[test]
    fn split_file_path_separates_the_name_from_its_directory() {
        assert_eq!(
            split_file_path("crates/rgitui_ui/src/divider.rs"),
            ("divider.rs", "crates/rgitui_ui/src")
        );
        assert_eq!(split_file_path("README.md"), ("README.md", ""));
    }

    #[test]
    fn key_hints_use_the_app_spelling() {
        assert_eq!(key_hint("s"), "S");
        assert_eq!(key_hint("p"), "P");
    }

    #[test]
    fn conflict_progress_copy_reports_state_directly() {
        assert_eq!(conflict_progress_label(2, 2), "2 unresolved");
        assert_eq!(conflict_progress_label(1, 2), "1 resolved, 1 remaining");
        assert_eq!(conflict_progress_label(0, 2), "All 2 resolved");
    }

    #[test]
    fn three_way_line_numbers_continue_across_merge_sections() {
        let diff = text_conflict_diff(vec![
            MergeSection::Resolved(b"header\n".to_vec()),
            MergeSection::Conflict {
                ancestor: b"base\n".to_vec(),
                ours: b"current one\ncurrent two\n".to_vec(),
                theirs: b"incoming\n".to_vec(),
            },
            MergeSection::Resolved(b"footer\n".to_vec()),
        ]);
        let rows = DiffViewer::compute_three_way_rows(
            &diff,
            &[Some(ConflictChoice::Ours)],
            &RowStyle::for_tests(),
            HighlightStyle::default(),
        )
        .0;
        let numbers = rows
            .iter()
            .filter_map(|row| match row {
                ThreeWayRow::Triple {
                    left_num,
                    mid_num,
                    right_num,
                    ..
                } => Some((*left_num, *mid_num, *right_num)),
                ThreeWayRow::HunkHeader { .. } | ThreeWayRow::Continuation { .. } => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(
            numbers,
            vec![
                (Some(1), Some(1), Some(1)),
                (Some(2), Some(2), Some(2)),
                (Some(3), Some(3), None),
                (Some(4), Some(4), Some(3)),
            ]
        );
    }

    #[test]
    fn mouse_selection_range_extends_forward_inclusively() {
        assert_eq!(DiffViewer::range_from_anchor(2, 6), 2..7);
    }

    #[test]
    fn mouse_selection_range_extends_backward_inclusively() {
        assert_eq!(DiffViewer::range_from_anchor(6, 2), 2..7);
    }
    use crate::styled::MAX_LINE_BYTES;
    use rgitui_git::{DiffHunk, FileChangeKind};

    fn test_hunk(line: DiffLine) -> DiffHunk {
        DiffHunk {
            old_start: 1,
            old_lines: 1,
            new_start: 1,
            new_lines: 1,
            header: "@@ -1 +1 @@".to_string(),
            lines: vec![line],
        }
    }

    fn test_file_diff(hunks: Vec<DiffHunk>, additions: usize, deletions: usize) -> FileDiff {
        FileDiff {
            path: std::path::PathBuf::from("foo.txt"),
            old_path: None,
            hunks,
            additions,
            deletions,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        }
    }

    fn test_cache_key(diff: &FileDiff, staged: bool) -> DisplayCacheKey {
        DisplayCacheKey::new(
            diff.path.display().to_string(),
            0,
            DiffContentOptions::default(),
            DiffSource::working_tree(staged),
        )
    }

    fn test_cached_rows(diff: &Arc<FileDiff>) -> CachedDisplayRows {
        CachedDisplayRows {
            rows: PreparedDisplayRows {
                display_rows: Arc::new(Vec::new()),
                sbs_rows: Arc::new(Vec::new()),
                palette: Palette::default(),
                display_longest_row_ix: 0,
                heap_bytes: diff.approx_heap_bytes(),
            },
            source_diff: Arc::clone(diff),
        }
    }

    #[test]
    fn file_diffs_render_equal_treats_identical_diffs_as_equal() {
        let a = test_file_diff(vec![test_hunk(DiffLine::Addition("hello".into()))], 1, 0);
        let b = a.clone();
        assert!(file_diffs_render_equal(&a, &b));
    }

    #[test]
    fn file_diffs_render_equal_detects_in_place_content_change() {
        // Same hunk count and same +/- totals, but different line text. The old
        // count-only heuristic wrongly treated these as equal and skipped the
        // refresh, leaving stale text on screen — this is the regression guard.
        let a = test_file_diff(vec![test_hunk(DiffLine::Addition("hello".into()))], 1, 0);
        let b = test_file_diff(vec![test_hunk(DiffLine::Addition("world".into()))], 1, 0);
        assert_eq!(a.additions, b.additions);
        assert_eq!(a.deletions, b.deletions);
        assert_eq!(a.hunks.len(), b.hunks.len());
        assert!(!file_diffs_render_equal(&a, &b));
    }

    #[test]
    fn prepared_generation_guard_rejects_stale_results() {
        assert!(should_apply_prepared(7, 7));
        assert!(!should_apply_prepared(8, 7));
        assert!(!should_apply_prepared(7, 8));
    }

    #[test]
    fn first_visible_row_follows_the_scroll_offset() {
        // 400 rows of 20px, scrolled down by 1040px: row 52 is at the top.
        assert_eq!(uniform_first_visible_row(-1040.0, 8000.0, 400), 52);
        // Part-way through a row still reports the row showing at the edge.
        assert_eq!(uniform_first_visible_row(-1050.0, 8000.0, 400), 52);
        assert_eq!(uniform_first_visible_row(0.0, 8000.0, 400), 0);
    }

    #[test]
    fn first_visible_row_is_clamped_and_safe_before_first_layout() {
        assert_eq!(uniform_first_visible_row(-99_999.0, 8000.0, 400), 399);
        assert_eq!(uniform_first_visible_row(-100.0, 0.0, 400), 0);
        assert_eq!(uniform_first_visible_row(-100.0, 8000.0, 0), 0);
    }

    // ── DiffSource provenance ─────────────────────────────────────
    //
    // Regression guards for the bug where selecting a past commit showed the
    // diff as unstaged working-tree content. The viewer used a `staged: bool`
    // that every commit call site set to `false`, so a commit diff rendered an
    // "Unstaged" badge, a live "Stage Hunk" button on every hunk, and the
    // "Partial (p)" staging hint — and `s` really did emit a stage request,
    // which the workspace resolved against the *working tree*.

    const OID: &str = "9f2c1ab4d5e6f708192a3b4c5d6e7f8091a2b3c4";

    #[test]
    fn commit_diff_is_never_labelled_staged_or_unstaged() {
        let (label, _) = DiffSource::Commit(OID.to_string()).badge();
        assert_ne!(
            label, "Unstaged",
            "a commit diff must not claim to be unstaged"
        );
        assert_ne!(label, "Staged");
        assert_eq!(label, "Committed in 9f2c1ab");
    }

    #[test]
    fn stash_diff_is_never_labelled_staged_or_unstaged() {
        let (label, _) = DiffSource::Stash(OID.to_string()).badge();
        assert_ne!(label, "Unstaged");
        assert_ne!(label, "Staged");
        assert_eq!(label, "Stashed");
    }

    #[test]
    fn working_tree_badges_keep_their_staged_unstaged_labels() {
        assert_eq!(DiffSource::Worktree.badge().0, "Unstaged");
        assert_eq!(DiffSource::Index.badge().0, "Staged");
    }

    #[test]
    fn historical_sources_offer_no_staging_affordance() {
        for source in [
            DiffSource::Commit(OID.to_string()),
            DiffSource::Stash(OID.to_string()),
            DiffSource::Compare {
                from: "main".to_string(),
                to: "feature".to_string(),
            },
        ] {
            assert!(source.is_historical(), "{source:?} should be historical");
            assert_eq!(
                source.staging_action(),
                None,
                "{source:?} must offer no stage/unstage button or key binding"
            );
            assert!(
                !source.offers(DiffOperation::Stage) && !source.offers(DiffOperation::Unstage),
                "{source:?} must offer neither staging operation"
            );
        }
    }

    /// A review that runs on to a working tree shows content no pair of
    /// commits holds. Offering apply or revert over it would generate the
    /// patch from the commits and pick its hunks by the rows on screen: two
    /// different diffs.
    #[test]
    fn a_checkout_s_uncommitted_work_offers_no_operation() {
        let source = DiffSource::Checkout {
            base: OID.to_string(),
            checkout: PathBuf::from("/work/repo-agent"),
        };
        assert!(source.operations().is_empty());
        assert!(source.patch_source().is_none());
        assert!(source.is_historical());
        assert_eq!(source.commit_id(), None);
        assert_eq!(source.badge().0, "Compared");
        assert_eq!(
            source.revision_label().as_deref(),
            Some("9f2c1ab...repo-agent")
        );
        for operation in [
            DiffOperation::Stage,
            DiffOperation::Unstage,
            DiffOperation::Apply,
            DiffOperation::Revert,
        ] {
            let reason = source
                .reject_operation(operation)
                .expect("every operation is refused");
            assert!(reason.contains("repo-agent"), "{reason}");
        }
    }

    #[test]
    fn historical_sources_offer_apply_and_revert_instead() {
        for source in [
            DiffSource::Commit(OID.to_string()),
            DiffSource::Stash(OID.to_string()),
            DiffSource::Compare {
                from: "main".to_string(),
                to: "feature".to_string(),
            },
        ] {
            assert_eq!(
                source.operations(),
                &[DiffOperation::Apply, DiffOperation::Revert],
                "{source:?} must offer both working-tree operations"
            );
            assert!(
                source.patch_source().is_some(),
                "{source:?} must resolve to a tree pair to generate the patch from"
            );
        }
    }

    #[test]
    fn mutable_sources_offer_exactly_one_staging_action() {
        assert!(!DiffSource::Worktree.is_historical());
        assert!(!DiffSource::Index.is_historical());
        assert_eq!(
            DiffSource::Worktree.staging_action(),
            Some(DiffOperation::Stage)
        );
        assert_eq!(
            DiffSource::Index.staging_action(),
            Some(DiffOperation::Unstage)
        );
    }

    #[test]
    fn working_tree_constructor_maps_the_staged_flag() {
        assert_eq!(DiffSource::working_tree(false), DiffSource::Worktree);
        assert_eq!(DiffSource::working_tree(true), DiffSource::Index);
    }

    #[test]
    fn commit_id_is_carried_only_by_historical_sources() {
        assert_eq!(DiffSource::Commit(OID.to_string()).commit_id(), Some(OID));
        assert_eq!(DiffSource::Stash(OID.to_string()).commit_id(), Some(OID));
        assert_eq!(DiffSource::Worktree.commit_id(), None);
        assert_eq!(DiffSource::Index.commit_id(), None);
    }

    #[test]
    fn hunk_button_labels_match_the_action() {
        assert_eq!(DiffOperation::Stage.hunk_button_label(), "Stage Hunk");
        assert_eq!(DiffOperation::Unstage.hunk_button_label(), "Unstage Hunk");
        assert_eq!(DiffOperation::Discard.hunk_button_label(), "Discard Hunk");
        assert_eq!(DiffOperation::Apply.hunk_button_label(), "Apply Hunk");
        assert_eq!(DiffOperation::Revert.hunk_button_label(), "Revert Hunk");
        assert_eq!(DiffOperation::Stage.compact_hunk_button_label(), "Stage");
        assert_eq!(
            DiffOperation::Unstage.compact_hunk_button_label(),
            "Unstage"
        );
        assert_eq!(DiffOperation::Apply.compact_hunk_button_label(), "Apply");
        assert_eq!(DiffOperation::Revert.compact_hunk_button_label(), "Revert");
    }

    #[test]
    fn staging_a_commit_diff_is_rejected_with_an_actionable_message() {
        // A staging request from a commit diff would act on the working tree,
        // staging unrelated uncommitted edits.
        for action in [DiffOperation::Stage, DiffOperation::Unstage] {
            let message = DiffSource::Commit(OID.to_string())
                .reject_operation(action)
                .expect("staging a commit diff must be rejected");
            assert!(
                message.contains("9f2c1ab"),
                "message names the commit: {message}"
            );
            assert!(
                message.contains("sidebar"),
                "message tells the user where to go instead: {message}"
            );
            assert!(message.ends_with('.'), "message is a sentence: {message}");
        }
    }

    #[test]
    fn staging_a_stash_diff_is_rejected_with_an_actionable_message() {
        for action in [DiffOperation::Stage, DiffOperation::Unstage] {
            let message = DiffSource::Stash(OID.to_string())
                .reject_operation(action)
                .expect("staging a stash diff must be rejected");
            assert!(
                message.contains("pop the stash"),
                "message names the way forward: {message}"
            );
            assert!(message.ends_with('.'));
        }
    }

    #[test]
    fn a_comparison_cannot_be_staged_but_says_what_to_do_instead() {
        let source = DiffSource::Compare {
            from: "main".to_string(),
            to: "feature".to_string(),
        };
        for action in [DiffOperation::Stage, DiffOperation::Unstage] {
            let message = source
                .reject_operation(action)
                .expect("a comparison must not be staged");
            assert!(
                message.contains("main...feature"),
                "message names the comparison: {message}"
            );
            assert!(
                message.contains("press a to apply"),
                "message points at the operation that does work: {message}"
            );
            assert!(message.ends_with('.'));
        }
    }

    #[test]
    fn mutable_sources_cannot_apply_or_revert() {
        // Working-tree content is already in the working tree, so there is
        // nothing to bring in — and `patch_source` has no tree pair for it.
        for source in [DiffSource::Worktree, DiffSource::Index] {
            for action in [DiffOperation::Apply, DiffOperation::Revert] {
                assert!(
                    !source.offers(action),
                    "{source:?} must not offer {action:?}"
                );
                let message = source
                    .reject_operation(action)
                    .expect("the request must be rejected");
                assert!(
                    message.contains("already in your working tree"),
                    "got: {message}"
                );
            }
            assert!(source.patch_source().is_none());
        }
    }

    #[test]
    fn every_source_offers_at_least_one_operation() {
        // No displayable source may be inert: each one has an affordance to render.
        for source in [
            DiffSource::Worktree,
            DiffSource::Index,
            DiffSource::Commit(OID.to_string()),
            DiffSource::Stash(OID.to_string()),
            DiffSource::Compare {
                from: "main".to_string(),
                to: "feature".to_string(),
            },
        ] {
            assert!(
                !source.operations().is_empty(),
                "{source:?} offers nothing at all"
            );
            for operation in source.operations() {
                assert_eq!(
                    source.reject_operation(*operation),
                    None,
                    "{source:?} offers {operation:?} but rejects it"
                );
            }
        }
    }

    #[test]
    fn a_commit_source_resolves_to_its_own_change() {
        let source = DiffSource::Commit(OID.to_string());
        assert_eq!(
            source.patch_source(),
            Some(WorktreePatchSource::Commit(
                git2::Oid::from_str(OID).unwrap()
            ))
        );
    }

    #[test]
    fn a_comparison_resolves_to_both_of_its_endpoints() {
        let source = DiffSource::Compare {
            from: "main".to_string(),
            to: "origin/feature".to_string(),
        };
        assert_eq!(
            source.patch_source(),
            Some(WorktreePatchSource::Compare {
                from: "main".to_string(),
                to: "origin/feature".to_string(),
            }),
            "the endpoints must survive verbatim: their order decides which \
             side an apply pulls in"
        );
    }

    #[test]
    fn revision_labels_name_the_source() {
        assert_eq!(DiffSource::Worktree.revision_label(), None);
        assert_eq!(DiffSource::Index.revision_label(), None);
        assert_eq!(
            DiffSource::Commit(OID.to_string())
                .revision_label()
                .unwrap(),
            "9f2c1ab"
        );
        assert_eq!(
            DiffSource::Compare {
                from: "main".to_string(),
                to: "feature".to_string(),
            }
            .revision_label()
            .unwrap(),
            "main...feature"
        );
    }

    #[test]
    fn operation_labels_and_keys_are_distinct_per_operation() {
        let operations = [
            DiffOperation::Stage,
            DiffOperation::Unstage,
            DiffOperation::Discard,
            DiffOperation::Apply,
            DiffOperation::Revert,
        ];
        let keys: Vec<&str> = operations.iter().map(|o| o.key()).collect();
        let unique: HashSet<&&str> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len(), "keys collide: {keys:?}");
        for operation in operations {
            assert!(!operation.hunk_button_label().is_empty());
            assert!(!operation.file_menu_label().is_empty());
        }
        assert!(DiffOperation::Stage.is_staging());
        assert!(DiffOperation::Unstage.is_staging());
        assert!(!DiffOperation::Apply.is_staging());
        assert!(!DiffOperation::Revert.is_staging());
        assert!(DiffOperation::Apply.writes_files());
        assert!(DiffOperation::Revert.writes_files());
        assert!(!DiffOperation::Stage.writes_files());
        assert!(!DiffOperation::Unstage.writes_files());
    }

    #[test]
    fn valid_staging_requests_are_not_rejected() {
        assert_eq!(
            DiffSource::Worktree.reject_operation(DiffOperation::Stage),
            None
        );
        assert_eq!(
            DiffSource::Index.reject_operation(DiffOperation::Unstage),
            None
        );
    }

    #[test]
    fn mismatched_working_tree_requests_are_rejected() {
        assert!(DiffSource::Worktree
            .reject_operation(DiffOperation::Unstage)
            .is_some());
        assert!(DiffSource::Index
            .reject_operation(DiffOperation::Stage)
            .is_some());
    }

    #[test]
    fn display_cache_distinguishes_a_commit_from_identical_worktree_content() {
        // The same path with byte-identical hunks can legitimately be shown as
        // both a commit diff and a working-tree diff. Provenance is part of the
        // cache key so the two never share prepared rows (and therefore never
        // share a stale badge or button set).
        let commit_key = DisplayCacheKey::new(
            "foo.txt".to_string(),
            0,
            DiffContentOptions::default(),
            DiffSource::Commit(OID.to_string()),
        );
        let worktree_key = DisplayCacheKey::new(
            "foo.txt".to_string(),
            0,
            DiffContentOptions::default(),
            DiffSource::Worktree,
        );
        let index_key = DisplayCacheKey::new(
            "foo.txt".to_string(),
            0,
            DiffContentOptions::default(),
            DiffSource::Index,
        );
        assert_ne!(commit_key, worktree_key);
        assert_ne!(commit_key, index_key);
        assert_ne!(worktree_key, index_key);
    }

    #[test]
    fn side_by_side_rows_reuse_prepared_unified_text() {
        let display_rows = vec![
            DisplayRow::HunkHeader {
                header: "@@ -1 +1 @@".into(),
                context_name: "example".into(),
                hunk_index: 0,
            },
            DisplayRow::Line {
                old_num: Some(1),
                new_num: None,
                styled: StyledLine::plain("old value"),
                kind: DisplayLineKind::Deletion,
            },
            DisplayRow::Line {
                old_num: None,
                new_num: Some(1),
                styled: StyledLine::plain("new value"),
                kind: DisplayLineKind::Addition,
            },
            DisplayRow::Line {
                old_num: Some(2),
                new_num: Some(2),
                styled: StyledLine::plain("context"),
                kind: DisplayLineKind::Context,
            },
        ];

        let rows = DiffViewer::compute_sbs_rows(&display_rows);
        assert_eq!(rows.len(), 3);
        match &rows[1] {
            SideBySideRow::Pair {
                left_num,
                left_styled,
                right_num,
                right_styled,
                ..
            } => {
                assert_eq!(*left_num, Some(1));
                assert_eq!(left_styled.text.as_ref(), "old value");
                assert_eq!(*right_num, Some(1));
                assert_eq!(right_styled.text.as_ref(), "new value");
            }
            _ => panic!("expected paired change row"),
        }
    }

    #[test]
    fn display_cache_distinguishes_staged_and_unstaged_diffs() {
        let diff = Arc::new(test_file_diff(
            vec![test_hunk(DiffLine::Addition("hello".into()))],
            1,
            0,
        ));
        let unstaged_key = test_cache_key(&diff, false);
        let staged_key = test_cache_key(&diff, true);
        assert_ne!(unstaged_key, staged_key);

        let mut cache = DisplayCache::default();
        cache.insert(unstaged_key, test_cached_rows(&diff));
        assert!(cache.get(&staged_key, &diff).is_none());
    }

    #[test]
    fn display_cache_rejects_changed_working_tree_content_under_the_same_key() {
        // Same hunk count and the same totals: only the text tells them apart.
        let before = Arc::new(test_file_diff(
            vec![test_hunk(DiffLine::Addition("hello".into()))],
            1,
            0,
        ));
        let after = Arc::new(test_file_diff(
            vec![test_hunk(DiffLine::Addition("world".into()))],
            1,
            0,
        ));
        let key = test_cache_key(&before, false);
        let mut cache = DisplayCache::default();
        cache.insert(key.clone(), test_cached_rows(&before));

        assert!(cache.get(&key, &after).is_none());
        assert!(
            !cache.entries.contains_key(&key),
            "rows for the old content are dropped"
        );
    }

    #[test]
    fn display_cache_finds_equal_working_tree_content_in_a_new_arc() {
        let diff = test_file_diff(vec![test_hunk(DiffLine::Addition("hello".into()))], 1, 0);
        let first = Arc::new(diff.clone());
        let key = test_cache_key(&first, false);
        let mut cache = DisplayCache::default();
        cache.insert(key.clone(), test_cached_rows(&first));
        assert!(cache.get(&key, &first).is_some(), "the same Arc");
        assert!(cache.get(&key, &Arc::new(diff)).is_some(), "equal content");
    }

    #[test]
    fn display_cache_trusts_a_commit_to_name_its_content() {
        let diff = test_file_diff(vec![test_hunk(DiffLine::Addition("hello".into()))], 1, 0);
        let key = DisplayCacheKey::new(
            "foo.txt".to_string(),
            0,
            DiffContentOptions::default(),
            DiffSource::Commit(OID.into()),
        );
        let mut cache = DisplayCache::default();
        cache.insert(key.clone(), test_cached_rows(&Arc::new(diff.clone())));
        // A commit's diff fetched again is another Arc with the same lines;
        // its object id already says so, so nothing is compared.
        assert!(cache.get(&key, &Arc::new(diff)).is_some());
    }

    /// A modified line of two megabytes on each side of a minified file.
    fn minified_diff() -> FileDiff {
        let line = |seed: &str| format!("{}\n", seed.repeat(2 * 1024 * 1024 / seed.len()));
        FileDiff {
            path: "bundle.js".into(),
            old_path: None,
            hunks: vec![DiffHunk {
                old_start: 1,
                old_lines: 2,
                new_start: 1,
                new_lines: 2,
                header: "@@ -1,2 +1,2 @@".to_string(),
                lines: vec![
                    DiffLine::Deletion(line("var a=1;")),
                    DiffLine::Addition(line("var b=2;")),
                    DiffLine::Context(line("let c=3;")),
                ],
            }],
            additions: 1,
            deletions: 1,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        }
    }

    #[test]
    fn a_two_megabyte_line_prepares_into_bounded_rows() {
        let diff = minified_diff();
        let prepared = DiffViewer::prepare_display_rows(&diff, "bundle.js", &RowStyle::for_tests());
        let lines: Vec<&StyledLine> = prepared
            .display_rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Line { styled, .. } => Some(styled),
                _ => None,
            })
            .collect();
        assert_eq!(lines.len(), 3);
        for line in &lines {
            assert!(line.text.len() <= MAX_LINE_BYTES);
            assert_eq!(line.text.len() + line.hidden_bytes(), 2 * 1024 * 1024);
            // Coloured as far as it is drawn, so at most a run per drawn byte.
            assert!(line.spans.as_slice().len() <= MAX_LINE_BYTES);
            assert!(
                !line.spans.as_slice().is_empty(),
                "the drawn part is still coloured"
            );
            // No word-level marks: the change may lie past the cut.
            let palette = &prepared.palette;
            assert!(line
                .spans
                .runs(palette)
                .all(|(_, style)| style.background_color.is_none()));
        }
        // A row holds at most its drawn text and a run per drawn byte,
        // whatever the line's length; the rest of the cost is the diff. Uncut,
        // these lines' runs alone came to over a hundred megabytes.
        let per_line = MAX_LINE_BYTES * (1 + size_of::<crate::styled::Span>()) + 512;
        let rows_only = prepared.heap_bytes - diff.approx_heap_bytes();
        assert!(
            rows_only <= 3 * per_line + 4096,
            "rows hold {rows_only} bytes"
        );
        assert!(
            DiffViewer::longest_row_ix(DiffDisplayMode::Unified, &prepared.display_rows, &[], &[])
                < prepared.display_rows.len()
        );
    }

    #[test]
    fn split_rows_share_the_unified_rows_colours() {
        let diff = minified_diff();
        let prepared = DiffViewer::prepare_display_rows(&diff, "bundle.js", &RowStyle::for_tests());
        let unified: Vec<*const [crate::styled::Span]> = prepared
            .display_rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Line { styled, .. } => styled.spans.shared().map(Arc::as_ptr),
                _ => None,
            })
            .collect();
        for row in prepared.sbs_rows.iter() {
            if let SideBySideRow::Pair {
                left_styled,
                right_styled,
                ..
            } = row
            {
                for line in [left_styled, right_styled] {
                    if let Some(spans) = line.spans.shared() {
                        assert!(unified.contains(&Arc::as_ptr(spans)));
                    }
                }
            }
        }
    }

    #[test]
    fn display_cache_is_bounded_in_bytes() {
        let mut cache = DisplayCache::default();
        let entry_bytes = DISPLAY_CACHE_MAX_BYTES / 4;
        let rows = |bytes| {
            let diff = Arc::new(test_file_diff(Vec::new(), 0, 0));
            let mut rows = test_cached_rows(&diff);
            rows.rows.heap_bytes = bytes;
            rows
        };
        for i in 0..10 {
            let mut key = test_cache_key(&test_file_diff(Vec::new(), 0, 0), false);
            key.file_path = format!("file-{i}.txt");
            cache.insert(key, rows(entry_bytes));
            assert!(cache.total_bytes <= DISPLAY_CACHE_MAX_BYTES);
        }
        assert_eq!(cache.entries.len(), 4);

        let mut huge = test_cache_key(&test_file_diff(Vec::new(), 0, 0), false);
        huge.file_path = "huge.txt".into();
        cache.insert(huge.clone(), rows(DISPLAY_CACHE_MAX_BYTES));
        assert!(
            !cache.entries.contains_key(&huge),
            "one entry over half the budget is not kept"
        );
        assert_eq!(cache.entries.len(), 4, "and evicts nothing");
    }

    #[test]
    fn display_cache_evicts_least_recently_used_entry() {
        let diff = Arc::new(test_file_diff(
            vec![test_hunk(DiffLine::Addition("hello".into()))],
            1,
            0,
        ));
        let mut cache = DisplayCache::default();
        let mut keys = Vec::new();

        for i in 0..DISPLAY_CACHE_MAX_ENTRIES {
            let mut key = test_cache_key(&diff, false);
            key.file_path = format!("file-{i}.txt");
            cache.insert(key.clone(), test_cached_rows(&diff));
            keys.push(key);
        }

        // Refresh the oldest entry, making the second entry the LRU victim.
        assert!(cache.get(&keys[0], &diff).is_some());
        let mut newest = test_cache_key(&diff, false);
        newest.file_path = "newest.txt".into();
        cache.insert(newest.clone(), test_cached_rows(&diff));

        assert!(cache.entries.contains_key(&keys[0]));
        assert!(!cache.entries.contains_key(&keys[1]));
        assert!(cache.entries.contains_key(&newest));
        assert_eq!(cache.entries.len(), DISPLAY_CACHE_MAX_ENTRIES);
    }

    #[test]
    fn is_change_line_accepts_additions_and_deletions_only() {
        // Addition: (None, Some) — staged on the new side.
        assert!(DiffViewer::is_change_line(&(None, Some(3))));
        // Deletion: (Some, None) — staged on the old side. Filtering on
        // `new_num.is_some()` would drop these.
        assert!(DiffViewer::is_change_line(&(Some(7), None)));
        // Context: (Some, Some) — carried by the git layer, never a change target.
        assert!(!DiffViewer::is_change_line(&(Some(7), Some(7))));
        // Empty / non-line row.
        assert!(!DiffViewer::is_change_line(&(None, None)));
    }

    #[test]
    fn file_diffs_render_equal_detects_count_and_kind_changes() {
        let a = test_file_diff(vec![test_hunk(DiffLine::Addition("hello".into()))], 1, 0);
        let emptied = test_file_diff(vec![], 0, 0);
        assert!(!file_diffs_render_equal(&a, &emptied));

        let mut renamed = a.clone();
        renamed.kind = FileChangeKind::Added;
        assert!(!file_diffs_render_equal(&a, &renamed));
    }

    fn syntax_name(path: &str) -> &'static str {
        DiffViewer::syntax_for_path(path)
            .unwrap_or_else(|| panic!("{path} has no grammar"))
            .name
            .as_str()
    }

    #[test]
    fn languages_have_their_own_grammars() {
        for (path, grammar) in [
            ("src/app.ts", "TypeScript"),
            ("src/app.tsx", "TypeScriptReact"),
            ("Cargo.toml", "TOML"),
            ("build.gradle.kts", "Kotlin"),
            ("App.swift", "Swift"),
            ("main.dart", "Dart"),
            ("build.zig", "Zig"),
            ("api.proto", "Protocol Buffer"),
            ("main.tf", "Terraform"),
            ("config.hcl", "Terraform"),
            ("schema.graphql", "GraphQL"),
            ("Dockerfile", "Dockerfile"),
            ("App.vue", "Vue Component"),
            ("Button.svelte", "Svelte"),
            ("flake.nix", "Nix"),
            ("ci.yml", "YAML"),
            ("style.css", "CSS"),
            ("src/lib.rs", "Rust"),
            // Claimed by GLSL too, but F# in the repositories that hold it.
            ("src/Program.fs", "F#"),
        ] {
            assert_eq!(syntax_name(path), grammar, "{path}");
        }
    }

    /// Each span as its start and end, to compare with literal pairs.
    fn bounds(spans: &[Range<usize>]) -> Vec<(usize, usize)> {
        spans.iter().map(|span| (span.start, span.end)).collect()
    }

    #[test]
    fn a_character_diff_marks_only_the_characters_that_changed() {
        let (old, new) = DiffViewer::compute_char_diff("let colour = 1;", "let color = 12;");
        assert_eq!(bounds(&old), [(8, 9)], "the u");
        assert_eq!(bounds(&new), [(13, 14)], "the 2");

        // Neighbouring changed characters are one span, measured in bytes.
        let (old, new) = DiffViewer::compute_char_diff("café", "cafés!");
        assert!(old.is_empty());
        assert_eq!(bounds(&new), [(5, 7)]);

        assert_eq!(
            DiffViewer::compute_char_diff("same", "same"),
            (Vec::new(), Vec::new())
        );
    }

    #[test]
    fn a_long_line_marks_the_stretch_between_its_common_ends() {
        let old = format!("{}a{}", "x".repeat(300), "y".repeat(300));
        let new = format!("{}b{}", "x".repeat(300), "y".repeat(300));
        let (old_spans, new_spans) = DiffViewer::compute_char_diff(&old, &new);
        assert_eq!(bounds(&old_spans), [(300, 301)]);
        assert_eq!(bounds(&new_spans), [(300, 301)]);
    }

    #[test]
    fn word_diff_off_marks_nothing_inside_a_line() {
        assert_eq!(
            DiffViewer::changed_spans("let a = 1;", "let b = 2;", WordDiff::Off),
            (Vec::new(), Vec::new())
        );
        assert_ne!(
            DiffViewer::changed_spans("let a = 1;", "let b = 2;", WordDiff::Words),
            (Vec::new(), Vec::new())
        );
    }

    #[test]
    fn prepared_rows_are_cached_apart_for_other_diff_options_and_styles() {
        let default = DiffContentOptions::default();
        let ignoring = DiffContentOptions {
            ignore_whitespace: rgitui_settings::IgnoreWhitespace::All,
            ..default
        };
        let key = |style, options| {
            DisplayCacheKey::new(
                "src/main.rs".to_string(),
                style,
                options,
                DiffSource::Worktree,
            )
        };
        assert_eq!(key(1, default), key(1, default));
        assert_ne!(key(1, default), key(1, ignoring));
        assert_ne!(key(1, default), key(2, default));
    }

    #[test]
    fn variants_borrow_the_grammar_of_their_language() {
        for (path, grammar) in [
            ("src/app.jsx", "TypeScriptReact"),
            ("server.mjs", "JavaScript"),
            ("config/biome.jsonc", "JSON"),
            ("page.astro", "HTML"),
            (".editorconfig", "INI"),
            ("Containerfile", "Dockerfile"),
            ("Justfile", "Makefile"),
            (".dockerignore", "Git Ignore"),
            ("queries/migrate.pgsql", "SQL"),
            // No PowerShell grammar builds with fancy-regex.
            ("setup.ps1", "Bourne Again Shell (bash)"),
        ] {
            assert_eq!(syntax_name(path), grammar, "{path}");
        }
    }

    #[test]
    fn extract_context_name_parses_hunk_header() {
        // Normal hunk with function name
        let header = "@@ -1,5 +1,7 @@ fn main()";
        assert_eq!(DiffViewer::extract_context_name(header), "fn main()");

        // Multi-line Rust function signature
        let header = "@@ -10,5 +10,7 @@ pub fn process_items<T>(items: Vec<T>) where T: Clone";
        assert_eq!(
            DiffViewer::extract_context_name(header),
            "pub fn process_items<T>(items: Vec<T>) where T: Clone"
        );

        // Empty context after @@ (no function name)
        let header = "@@ -0,0 +1,4 @@";
        assert_eq!(DiffViewer::extract_context_name(header), "");

        // No second @@
        let header = "@@ -1,3 +1,4";
        assert_eq!(DiffViewer::extract_context_name(header), "");

        // Not a hunk header at all
        let header = "just some text";
        assert_eq!(DiffViewer::extract_context_name(header), "");

        // Class method
        let header = "@@ -5,10 +5,12 @@ impl<T> MyStruct<T> {";
        assert_eq!(
            DiffViewer::extract_context_name(header),
            "impl<T> MyStruct<T> {"
        );
    }

    #[test]
    fn extract_line_range_parses_hunk_header() {
        // Normal multi-line hunk
        let header = "@@ -1,5 +1,7 @@ fn main()";
        assert_eq!(DiffViewer::extract_line_range(header), "@@ -1,5 +1,7 @@");

        // Single-line hunk (deletion only)
        let header = "@@ -3,1 +3,0 @@";
        assert_eq!(DiffViewer::extract_line_range(header), "@@ -3,1 +3,0 @@");

        // Single-line hunk (addition only)
        let header = "@@ -0,0 +1,1 @@";
        assert_eq!(DiffViewer::extract_line_range(header), "@@ -0,0 +1,1 @@");

        // Non-hunk string returns as-is
        let header = "no markers here";
        assert_eq!(DiffViewer::extract_line_range(header), "no markers here");
    }

    // --- Word-level diff tests ---

    /// Every token of `text`, uncapped.
    fn words(text: &str) -> Vec<Range<usize>> {
        DiffViewer::split_word_ranges(text, usize::MAX).expect("no cap to pass")
    }

    #[test]
    fn tokenising_stops_at_the_cap() {
        let line = "a ".repeat(1_000_000);
        assert_eq!(DiffViewer::split_word_ranges(&line, 100), None);
        assert_eq!(
            DiffViewer::split_word_ranges("a b c", 3).map(|tokens| tokens.len()),
            Some(3)
        );
        assert_eq!(DiffViewer::split_word_ranges("a b c d", 3), None);
    }

    #[test]
    fn split_word_ranges_simple() {
        let words = words("hello world");
        assert_eq!(words.len(), 2);
        assert_eq!(words[0], 0..5); // "hello"
        assert_eq!(words[1], 6..11); // "world"
    }

    #[test]
    fn split_word_ranges_single_word() {
        let words = words("hello");
        assert_eq!(words.len(), 1);
        assert_eq!(words[0], 0..5);
    }

    #[test]
    fn split_word_ranges_empty() {
        assert!(words("").is_empty());
    }

    #[test]
    fn split_word_ranges_only_spaces() {
        // All-whitespace input yields no word ranges
        assert!(words("   ").is_empty());
    }

    #[test]
    fn split_word_ranges_leading_trailing_spaces() {
        // Leading/trailing spaces are trimmed; only "foo" is a word
        let words = words("  foo  ");
        assert_eq!(words.len(), 1);
        assert_eq!(words[0], 2..5);
    }

    #[test]
    fn split_word_ranges_multiple_spaces_between_words() {
        // Multiple spaces between words: each gap is a separator
        let words = words("foo  bar");
        assert_eq!(words.len(), 2);
        assert_eq!(words[0], 0..3); // "foo"
        assert_eq!(words[1], 5..8); // "bar" (indices skip the two spaces)
    }

    #[test]
    fn split_word_ranges_mixed_whitespace() {
        let words = words("foo\tbar\nbaz");
        assert_eq!(words.len(), 3);
        assert_eq!(words[0], 0..3); // "foo"
        assert_eq!(words[1], 4..7); // "bar" (\t at index 3)
        assert_eq!(words[2], 8..11); // "baz" (\n at index 7)
    }

    #[test]
    fn split_word_ranges_with_unicode() {
        // Non-ASCII chars treated as word characters
        let words = words("日本語 English");
        assert_eq!(words.len(), 2);
        assert_eq!(words[0], 0..9); // "日本語" = 3 chars × 3 bytes = 9 bytes
        assert_eq!(words[1], 10..17); // " English" — space at 9, then 7 chars
    }

    #[test]
    fn split_word_ranges_punctuation_splits_tokens() {
        // Punctuation should produce separate tokens, not stick to adjacent words.
        let words = words("foo.bar(x, y)");
        // "foo" "." "bar" "(" "x" "," "y" ")"
        assert_eq!(words.len(), 8);
        assert_eq!(words[0], 0..3); // "foo"
        assert_eq!(words[1], 3..4); // "."
        assert_eq!(words[2], 4..7); // "bar"
        assert_eq!(words[3], 7..8); // "("
        assert_eq!(words[4], 8..9); // "x"
        assert_eq!(words[5], 9..10); // ","
        assert_eq!(words[6], 11..12); // "y"
        assert_eq!(words[7], 12..13); // ")"
    }

    #[test]
    fn split_word_ranges_rust_code() {
        let words = words("let x = foo::bar();");
        // "let" "x" "=" "foo" ":" ":" "bar" "(" ")" ";"
        assert_eq!(words.len(), 10);
        assert_eq!(words[0], 0..3); // "let"
        assert_eq!(words[3], 8..11); // "foo"
        assert_eq!(words[6], 13..16); // "bar"
    }

    #[test]
    fn compute_word_diff_function_arg_change() {
        let (del_spans, add_spans) =
            DiffViewer::compute_word_diff("compute(x, y)", "compute(a, b)");
        // Changed tokens: "x" → "a" and "y" → "b" reported as separate spans.
        // The comma and the bracket after them did not change.
        assert_eq!(del_spans, [8..9, 11..12]);
        assert_eq!(add_spans, [8..9, 11..12]);
    }

    #[test]
    fn only_the_number_is_marked_when_an_argument_changes() {
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("f(41);", "f(9);");
        assert_eq!(del_spans, vec![2..4]);
        assert_eq!(add_spans, vec![2..3]);
        // A pair the changed name owns is marked with it.
        let (del_spans, _) = DiffViewer::compute_word_diff("x = old!();", "x = new!();");
        assert_eq!(del_spans, vec![4..10]);
    }

    #[test]
    fn a_line_replaced_whole_is_not_marked_word_by_word() {
        let replaced = |old: &str, new: &str| {
            let spans = DiffViewer::changed_spans(old, new, WordDiff::Words);
            DiffViewer::mostly_replaced(old, new, &spans)
        };
        assert!(replaced("two", "TWO"));
        assert!(!replaced("let two = f(2);", "let two = f(3);"));
        assert!(
            !replaced("a", "a and much more after it"),
            "one side kept everything it had"
        );
        assert!(!replaced("same", "same   "), "only spacing changed");
    }

    #[test]
    fn compute_word_diff_method_name_change() {
        // Changing just the method name in a chain.
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("foo.bar()", "foo.baz()");
        assert_eq!(del_spans.len(), 1);
        assert_eq!(del_spans[0], 4..9); // "bar" extended with trailing ()
        assert_eq!(add_spans.len(), 1);
        assert_eq!(add_spans[0], 4..9); // "baz" extended with trailing ()
    }

    #[test]
    fn compute_word_diff_unchanged() {
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("hello world", "hello world");
        assert!(del_spans.is_empty());
        assert!(add_spans.is_empty());
    }

    #[test]
    fn compute_word_diff_simple_word_change() {
        // "foo" → "bar": both single words, should produce one del + one add
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("foo", "bar");
        assert_eq!(del_spans.len(), 1);
        assert_eq!(del_spans[0].clone(), 0..3); // "foo"
        assert_eq!(add_spans.len(), 1);
        assert_eq!(add_spans[0].clone(), 0..3); // "bar"
    }

    #[test]
    fn compute_word_diff_addition_only() {
        // New text has "bar" added
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("foo", "foo bar");
        assert!(del_spans.is_empty());
        assert_eq!(add_spans.len(), 1);
        assert_eq!(add_spans[0].clone(), 4..7); // "bar"
    }

    #[test]
    fn compute_word_diff_deletion_only() {
        // "bar" deleted from old text
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("foo bar", "foo");
        assert_eq!(del_spans.len(), 1);
        assert_eq!(del_spans[0].clone(), 4..7); // "bar"
        assert!(add_spans.is_empty());
    }

    #[test]
    fn compute_word_diff_both_empty() {
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("", "");
        assert!(del_spans.is_empty());
        assert!(add_spans.is_empty());
    }

    #[test]
    fn compute_word_diff_word_replaced_in_sentence() {
        // "The quick brown fox" → "The slow brown fox"
        let (del_spans, add_spans) =
            DiffViewer::compute_word_diff("The quick brown fox", "The slow brown fox");
        assert_eq!(del_spans.len(), 1);
        assert_eq!(del_spans[0].clone(), 4..9); // "quick"
        assert_eq!(add_spans.len(), 1);
        assert_eq!(add_spans[0].clone(), 4..8); // "slow"
    }

    #[test]
    fn compute_word_diff_empty_old_new_has_content() {
        // Pure addition — all tokens differ, nearby spans merge into one block.
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("", "hello world");
        assert!(del_spans.is_empty());
        assert_eq!(add_spans.len(), 1); // merged into single block
        assert_eq!(add_spans[0], 0..11);
    }

    #[test]
    fn compute_word_diff_old_has_content_new_empty() {
        // Pure deletion — all tokens differ, nearby spans merge into one block.
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("hello world", "");
        assert_eq!(del_spans.len(), 1); // merged into single block
        assert_eq!(del_spans[0], 0..11);
        assert!(add_spans.is_empty());
    }

    #[test]
    fn stripped_trailing_whitespace_is_marked() {
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("let x = 1;   ", "let x = 1;");
        assert_eq!(del_spans, one_span(10..13));
        assert!(add_spans.is_empty());
    }

    #[test]
    fn a_change_of_spacing_inside_a_line_is_marked() {
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("a  b", "a b");
        assert_eq!((del_spans, add_spans), (one_span(2..3), Vec::new()));
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("\tkeep", "    keep");
        assert_eq!((del_spans, add_spans), (one_span(0..1), one_span(0..4)));
    }

    #[test]
    fn trailing_whitespace_beside_a_word_change_is_marked_too() {
        let (del_spans, add_spans) = DiffViewer::compute_word_diff("call(a) ", "call(b)");
        assert!(del_spans.contains(&(7..8)), "{del_spans:?}");
        assert!(!add_spans.is_empty());
    }

    #[test]
    fn identical_lines_mark_nothing() {
        assert_eq!(
            DiffViewer::compute_word_diff("same  ", "same  "),
            (Vec::new(), Vec::new())
        );
    }

    fn rows_of(lines: Vec<DiffLine>) -> Vec<DisplayRow> {
        let diff = FileDiff {
            path: "notes.txt".into(),
            old_path: None,
            hunks: vec![DiffHunk {
                old_start: 1,
                old_lines: 1,
                new_start: 1,
                new_lines: 1,
                header: "@@ -1 +1 @@".to_string(),
                lines,
            }],
            additions: 1,
            deletions: 1,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        };
        DiffViewer::compute_display_rows(&diff, "notes.txt", &RowStyle::for_tests()).0
    }

    #[test]
    fn a_missing_final_newline_is_a_row_after_its_line() {
        let rows = rows_of(vec![
            DiffLine::Deletion("end\n".to_string()),
            DiffLine::Addition("end".to_string()),
            DiffLine::NoNewline,
        ]);
        let shapes: Vec<&str> = rows
            .iter()
            .map(|row| match row {
                DisplayRow::HunkHeader { .. } => "header",
                DisplayRow::Line {
                    kind: DisplayLineKind::Deletion,
                    ..
                } => "-",
                DisplayRow::Line {
                    kind: DisplayLineKind::Addition,
                    ..
                } => "+",
                DisplayRow::NoNewline {
                    kind: DisplayLineKind::Addition,
                } => "no newline after +",
                _ => "other",
            })
            .collect();
        assert_eq!(shapes, vec!["header", "-", "+", "no newline after +"]);
        let split = DiffViewer::compute_sbs_rows(&rows);
        assert!(matches!(
            split.last(),
            Some(SideBySideRow::NoNewline {
                left: false,
                right: true
            })
        ));
    }

    #[test]
    fn a_line_ending_change_is_noted_on_both_lines() {
        let rows = rows_of(vec![
            DiffLine::Deletion("same\r\n".to_string()),
            DiffLine::Addition("same\n".to_string()),
        ]);
        let endings: Vec<Option<LineEnding>> = rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Line { styled, .. } => Some(styled.eol),
                _ => None,
            })
            .collect();
        assert_eq!(endings, vec![Some(LineEnding::CrLf), Some(LineEnding::Lf)]);
        // The text drawn keeps everything but the terminator.
        let rows = rows_of(vec![
            DiffLine::Deletion("pad  \n".to_string()),
            DiffLine::Addition("pad\n".to_string()),
        ]);
        let texts: Vec<String> = rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Line { styled, .. } => Some(styled.text.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["pad  ", "pad"]);
    }

    // --- apply_word_highlights tests ---

    /// A span list holding just `range`.
    fn one_span(range: Range<usize>) -> Vec<Range<usize>> {
        vec![range]
    }

    #[test]
    fn apply_word_highlights_skips_when_text_empty() {
        let mut line = DraftLine::plain("");
        let bg = HighlightStyle::default();
        line.apply_word_highlights(one_span(0..5), vec![], bg, bg);
        assert!(line.highlights.is_empty());
    }

    #[test]
    fn apply_word_highlights_clips_deletion_spans_to_text_length() {
        let mut line = DraftLine::plain("hi"); // len = 2
        let bg = HighlightStyle::default();
        line.apply_word_highlights(one_span(0..10), vec![], bg, bg);
        assert_eq!(line.highlights.len(), 1);
        assert_eq!(line.highlights[0].0.start, 0);
        assert_eq!(line.highlights[0].0.end, 2);
    }

    #[test]
    fn apply_word_highlights_clips_addition_spans_to_text_length() {
        let mut line = DraftLine::plain("hi"); // len = 2
        let bg = HighlightStyle::default();
        line.apply_word_highlights(vec![], one_span(0..100), bg, bg);
        assert_eq!(line.highlights.len(), 1);
        assert_eq!(line.highlights[0].0.end, 2);
    }

    #[test]
    fn apply_word_highlights_drops_spans_clipped_to_empty() {
        let mut line = DraftLine::plain("hi"); // len = 2
        let bg = HighlightStyle::default();
        line.apply_word_highlights(one_span(5..6), vec![], bg, bg);
        assert!(line.highlights.is_empty());
    }

    #[test]
    fn apply_word_highlights_preserves_valid_spans() {
        let mut line = DraftLine::plain("hello");
        let bg = HighlightStyle::default();
        line.apply_word_highlights(vec![0..2, 3..5], vec![], bg, bg);
        assert_eq!(line.highlights.len(), 2);
        assert_eq!(line.highlights[0].0, 0..2);
        assert_eq!(line.highlights[1].0, 3..5);
    }

    #[test]
    fn apply_word_highlights_both_deletion_and_addition_spans() {
        let mut line = DraftLine::plain("hello");
        let bg = HighlightStyle::default();
        line.apply_word_highlights(one_span(0..1), one_span(0..1), bg, bg);
        // Both del and add produce word spans at 0..1 (sorted stably).
        assert_eq!(line.highlights.len(), 2);
        assert_eq!(line.highlights[0].0, 0..1);
        assert_eq!(line.highlights[1].0, 0..1);
    }

    #[test]
    fn apply_word_highlights_merges_with_syntect_spans() {
        // Simulate syntect covering the full text with two spans.
        let syn_style_a = HighlightStyle {
            color: Some(gpui::hsla(0.0, 1.0, 0.5, 1.0)),
            ..Default::default()
        };
        let syn_style_b = HighlightStyle {
            color: Some(gpui::hsla(0.5, 1.0, 0.5, 1.0)),
            ..Default::default()
        };
        let word_bg = HighlightStyle {
            background_color: Some(gpui::hsla(0.0, 0.5, 0.5, 0.25)),
            ..Default::default()
        };

        // Text: "hello world" (11 bytes)
        // Syntect: [0..5, syn_a], [5..11, syn_b]
        // Word del: [0..5] ("hello" changed)
        let mut line = DraftLine {
            clip: None,
            text: "hello world".into(),
            highlights: vec![(0..5, syn_style_a), (5..11, syn_style_b)],
            eol: None,
        };
        line.apply_word_highlights(one_span(0..5), vec![], word_bg, word_bg);

        // Should produce 3 spans: [0..5 combined], [5..11 syntect-only]
        // The combined span has syntect colour + word background.
        assert_eq!(line.highlights.len(), 2);
        assert_eq!(line.highlights[0].0, 0..5);
        assert_eq!(line.highlights[0].1.color, syn_style_a.color);
        assert_eq!(
            line.highlights[0].1.background_color,
            word_bg.background_color
        );
        assert_eq!(line.highlights[1].0, 5..11);
        assert_eq!(line.highlights[1].1.color, syn_style_b.color);
        assert_eq!(line.highlights[1].1.background_color, None);
    }

    #[test]
    fn apply_word_highlights_splits_syntect_span_at_word_boundaries() {
        let syn = HighlightStyle {
            color: Some(gpui::hsla(0.0, 1.0, 0.5, 1.0)),
            ..Default::default()
        };
        let word_bg = HighlightStyle {
            background_color: Some(gpui::hsla(0.0, 0.5, 0.5, 0.25)),
            ..Default::default()
        };

        // Text: "hello world!" (12 bytes)
        // Syntect: single span covering everything [0..12]
        // Word highlight: [6..11] ("world")
        let mut line = DraftLine {
            clip: None,
            text: "hello world!".into(),
            highlights: vec![(0..12, syn)],
            eol: None,
        };
        line.apply_word_highlights(one_span(6..11), vec![], word_bg, word_bg);

        // Should split into: [0..6 syn], [6..11 syn+word], [11..12 syn]
        assert_eq!(line.highlights.len(), 3);
        assert_eq!(line.highlights[0].0, 0..6);
        assert_eq!(line.highlights[0].1.background_color, None);
        assert_eq!(line.highlights[1].0, 6..11);
        assert_eq!(
            line.highlights[1].1.background_color,
            word_bg.background_color
        );
        assert_eq!(line.highlights[1].1.color, syn.color);
        assert_eq!(line.highlights[2].0, 11..12);
        assert_eq!(line.highlights[2].1.background_color, None);
    }

    #[test]
    fn apply_word_highlights_word_span_crosses_syntect_boundary() {
        let syn_a = HighlightStyle {
            color: Some(gpui::hsla(0.0, 1.0, 0.5, 1.0)),
            ..Default::default()
        };
        let syn_b = HighlightStyle {
            color: Some(gpui::hsla(0.5, 1.0, 0.5, 1.0)),
            ..Default::default()
        };
        let word_bg = HighlightStyle {
            background_color: Some(gpui::hsla(0.0, 0.5, 0.5, 0.25)),
            ..Default::default()
        };

        // Text: "hello world!" (12 bytes)
        // Syntect: [0..5, syn_a], [5..12, syn_b]
        // Word: [3..7] — crosses the syn_a/syn_b boundary
        let mut line = DraftLine {
            clip: None,
            text: "hello world!".into(),
            highlights: vec![(0..5, syn_a), (5..12, syn_b)],
            eol: None,
        };
        line.apply_word_highlights(one_span(3..7), vec![], word_bg, word_bg);

        // Expected: [0..3 syn_a], [3..5 syn_a+word], [5..7 syn_b+word], [7..12 syn_b]
        assert_eq!(line.highlights.len(), 4);
        assert_eq!(line.highlights[0].0, 0..3);
        assert_eq!(line.highlights[0].1.background_color, None);
        assert_eq!(line.highlights[1].0, 3..5);
        assert_eq!(line.highlights[1].1.color, syn_a.color);
        assert_eq!(
            line.highlights[1].1.background_color,
            word_bg.background_color
        );
        assert_eq!(line.highlights[2].0, 5..7);
        assert_eq!(line.highlights[2].1.color, syn_b.color);
        assert_eq!(
            line.highlights[2].1.background_color,
            word_bg.background_color
        );
        assert_eq!(line.highlights[3].0, 7..12);
        assert_eq!(line.highlights[3].1.background_color, None);
    }
}

/// View-level regression tests for diff provenance.
///
/// The pure tests above prove `DiffSource` classifies content correctly. These
/// drive a real `DiffViewer` in a headless GPUI window and press the actual
/// staging keys, which is the only way to show that no staging request escapes
/// a source that cannot be staged. A request that did would act on the
/// working tree — staging unrelated uncommitted edits.
#[cfg(test)]
mod view_tests {
    use std::path::PathBuf;

    use gpui::prelude::*;
    use gpui::{div, Context, Entity, Render, Window};
    use rgitui_git::{
        ConflictSnapshot, DiffHunk, DiffLine, DiffSelection, FileChangeKind, FileDiff,
        MergeSection, ThreeWayFileDiff,
    };
    use rgitui_test_support::ViewTest;

    use rgitui_ui::{TextKey, TextPoint};

    use super::{
        ConflictChoice, ConflictResolution, CopyKind, DiffDisplayMode, DiffOperation, DiffSource,
        DiffViewer, DiffViewerEvent, NothingToActOn, SelectionStep, WorktreePatchScope,
    };

    const OID: &str = "9f2c1ab4d5e6f708192a3b4c5d6e7f8091a2b3c4";
    const PATH: &str = "src/main.rs";

    /// Hosts a real `DiffViewer` and records everything it emits, so a test can
    /// assert that a keystroke produced no staging request at all.
    struct StagingProbe {
        viewer: Entity<DiffViewer>,
        events: Vec<DiffViewerEvent>,
        /// How many [`WorkspaceCommand`]s reached the probe, which stands in for
        /// the workspace root that handles every command above the viewer.
        workspace_commands: usize,
    }

    gpui::actions!(diff_view_test, [WorkspaceCommand]);

    impl StagingProbe {
        fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
            // The viewer reads settings while rendering; install defaults
            // without touching the user's config file or the OS keychain.
            rgitui_settings::init_test(cx);
            let viewer = cx.new(DiffViewer::new);
            cx.subscribe(
                &viewer,
                |probe: &mut Self, _viewer, event: &DiffViewerEvent, _cx| {
                    probe.events.push(event.clone());
                },
            )
            .detach();
            viewer.update(cx, |viewer, cx| viewer.focus(window, cx));
            Self {
                viewer,
                events: Vec::new(),
                workspace_commands: 0,
            }
        }

        /// Emitted requests, ignoring the `DiffChanged` notification that every
        /// `set_diff` produces.
        fn request_events(&self) -> Vec<DiffViewerEvent> {
            self.events
                .iter()
                .filter(|event| !matches!(event, DiffViewerEvent::DiffChanged { .. }))
                .cloned()
                .collect()
        }

        /// [`Self::request_events`] as debug strings, for assertions that only
        /// care that nothing (or one named thing) came out. A request on part of
        /// the diff leaves that diff out.
        fn requests(&self) -> Vec<String> {
            self.request_events()
                .iter()
                .map(|event| match event {
                    DiffViewerEvent::PartialChangeRequested(change) => {
                        format!("{:?} {:?}", change.action, change.selection)
                    }
                    event => format!("{event:?}"),
                })
                .collect()
        }
    }

    /// Shows `diff` from `source` in the probe's viewer and focuses it.
    fn show(probe: &mut ViewTest<StagingProbe>, diff: FileDiff, source: DiffSource) {
        probe.update(|probe, window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.set_diff(diff, PATH.to_string(), source, cx);
                viewer.focus(window, cx);
            });
        });
    }

    impl Render for StagingProbe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .on_action(cx.listener(|probe, _: &WorkspaceCommand, _, _| {
                    probe.workspace_commands += 1;
                }))
                .child(self.viewer.clone())
        }
    }

    fn one_hunk_diff() -> FileDiff {
        FileDiff {
            path: std::path::PathBuf::from(PATH),
            old_path: None,
            hunks: vec![DiffHunk {
                old_start: 1,
                old_lines: 2,
                new_start: 1,
                new_lines: 3,
                header: "@@ -1,2 +1,3 @@ fn main()".to_string(),
                lines: vec![
                    DiffLine::Context("fn main() {".to_string()),
                    DiffLine::Addition("    println!(\"hello\");".to_string()),
                    DiffLine::Context("}".to_string()),
                ],
            }],
            additions: 1,
            deletions: 0,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        }
    }

    /// Shows `source` in a focused viewer, selects every row so a staging
    /// request would have a target, invokes stage-then-unstage, and returns
    /// whatever staging requests came back.
    ///
    /// These go through the methods rather than simulated keystrokes because the
    /// `s`/`u` bindings are gpui actions declared in `rgitui_workspace`, which
    /// sits above this crate and so cannot be reached from here. The keystrokes
    /// are covered by the keymap registry's own tests; what matters here is that
    /// the entry points the actions call refuse on historical content.
    fn staging_requests_after_stage_then_unstage(source: DiffSource) -> Vec<String> {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, one_hunk_diff(), source);

        // Guard against a vacuous test: the rows must actually exist, or the
        // selection would find no hunk regardless of provenance.
        probe.read(|probe, cx| {
            let viewer = probe.viewer.read(cx);
            assert!(
                viewer.row_count() > 0,
                "display rows should be prepared before staging is attempted"
            );
        });

        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                // Select every row, so the request resolves to the whole hunk.
                viewer.select_all_lines(cx);
                viewer.stage_selection(cx);
                viewer.unstage_selection(cx);
            });
        });

        probe.read(|probe, _| probe.requests())
    }

    #[test]
    fn pressing_s_or_u_on_a_commit_diff_requests_no_staging() {
        let requests =
            staging_requests_after_stage_then_unstage(DiffSource::Commit(OID.to_string()));
        assert!(
            requests.is_empty(),
            "a committed diff must not be stageable, but the viewer emitted {requests:?}"
        );
    }

    #[test]
    fn pressing_s_or_u_on_a_stash_diff_requests_no_staging() {
        let requests =
            staging_requests_after_stage_then_unstage(DiffSource::Stash(OID.to_string()));
        assert!(
            requests.is_empty(),
            "a stashed diff must not be stageable, but the viewer emitted {requests:?}"
        );
    }

    /// A line too long to draw whole is staged as the line it is: the requests
    /// name the hunk and the line numbers, never the text a row draws, and the
    /// rows that show the rest of the line whole add no lines of their own.
    #[test]
    fn a_very_long_changed_line_stages_by_its_line_numbers() {
        let long = "x".repeat(super::styled::MAX_LINE_BYTES * 4);
        let diff = FileDiff {
            path: std::path::PathBuf::from(PATH),
            old_path: None,
            hunks: vec![DiffHunk {
                old_start: 1,
                old_lines: 1,
                new_start: 1,
                new_lines: 1,
                header: "@@ -1 +1 @@".to_string(),
                lines: vec![
                    DiffLine::Deletion("short\n".to_string()),
                    DiffLine::Addition(format!("{long}\n")),
                ],
            }],
            additions: 1,
            deletions: 1,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        };
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, diff, DiffSource::Worktree);

        let stage_all = |probe: &mut ViewTest<StagingProbe>| {
            probe.update(|probe, _window, cx| {
                probe.events.clear();
                probe.viewer.update(cx, |viewer, cx| {
                    viewer.select_all_lines(cx);
                    viewer.stage_selection(cx);
                });
            });
            probe.read(|probe, _| probe.requests())
        };
        assert_eq!(stage_all(&mut probe), vec!["Stage Hunks([0])"]);

        let rows_before = probe.read(|probe, cx| probe.viewer.read(cx).row_count());
        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.toggle_line_expansion(
                    super::styled::LineKey::Diff { hunk: 0, line: 1 },
                    2,
                    cx,
                );
                viewer.toggle_partial_mode(cx);
            });
        });
        let rows_after = probe.read(|probe, cx| probe.viewer.read(cx).row_count());
        assert!(rows_after > rows_before, "the line is shown whole");
        assert_eq!(
            stage_all(&mut probe),
            vec!["Stage Lines([(Some(1), None), (None, Some(1))])"]
        );
    }

    /// The control case. Without it the two tests above would still pass if the
    /// keys had simply stopped working everywhere.
    #[test]
    fn pressing_s_on_a_worktree_diff_still_requests_staging() {
        let requests = staging_requests_after_stage_then_unstage(DiffSource::Worktree);
        assert_eq!(
            requests,
            vec!["Stage Hunks([0])".to_string()],
            "an unstaged working-tree diff must still stage on `s` (and ignore `u`)"
        );
    }

    /// The mirror control case: the index unstages on `u` and ignores `s`.
    #[test]
    fn pressing_u_on_an_index_diff_still_requests_unstaging() {
        let requests = staging_requests_after_stage_then_unstage(DiffSource::Index);
        assert_eq!(
            requests,
            vec!["Unstage Hunks([0])".to_string()],
            "a staged diff must still unstage on `u` (and ignore `s`)"
        );
    }

    /// Partial mode is available on committed content, whose line-level operation
    /// is applying or reverting those lines in the working tree. Staging is not,
    /// in partial mode either.
    #[test]
    fn partial_mode_on_a_commit_diff_still_refuses_to_stage() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(
            &mut probe,
            one_hunk_diff(),
            DiffSource::Commit(OID.to_string()),
        );

        probe.update(|probe, _window, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.toggle_partial_mode(cx));
        });
        probe.read(|probe, cx| {
            assert!(
                probe.viewer.read(cx).partial_mode,
                "line-level apply/revert needs partial mode, so `p` must work here"
            );
        });

        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.select_all_lines(cx);
                viewer.stage_selection(cx);
                viewer.unstage_selection(cx);
            });
        });
        probe.read(|probe, _| {
            assert!(
                probe.requests().is_empty(),
                "partial mode must not open a staging route for committed content: {:?}",
                probe.requests()
            );
        });
    }

    #[test]
    fn partial_staging_mode_still_toggles_on_a_worktree_diff() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, one_hunk_diff(), DiffSource::Worktree);

        probe.update(|probe, _window, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.toggle_partial_mode(cx));
        });
        probe.read(|probe, cx| assert!(probe.viewer.read(cx).partial_mode));
        probe.update(|probe, _window, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.toggle_partial_mode(cx));
        });
        probe.read(|probe, cx| assert!(!probe.viewer.read(cx).partial_mode));
    }

    // ── apply / revert affordances ────────────────────────────────

    /// Shows `source` in a focused viewer, selects every row, then runs `act`
    /// against the viewer and returns the requests that came back.
    ///
    /// `act` calls the same public methods the `diff::*` actions dispatch to
    /// rather than simulating keystrokes: those bindings are gpui actions declared
    /// in `rgitui_workspace`, which sits above this crate, so a keystroke pressed
    /// here reaches no handler. The keystrokes are pinned by the keymap registry's
    /// own tests.
    fn requests_after(
        source: DiffSource,
        act: impl FnOnce(&mut DiffViewer, &mut Context<DiffViewer>),
    ) -> Vec<DiffViewerEvent> {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, one_hunk_diff(), source);
        probe.read(|probe, cx| {
            assert!(
                probe.viewer.read(cx).row_count() > 0,
                "display rows should be prepared before the command is invoked"
            );
        });
        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.select_all_lines(cx);
                act(viewer, cx);
            });
        });
        probe.read(|probe, _| probe.request_events())
    }

    fn historical_sources() -> Vec<DiffSource> {
        vec![
            DiffSource::Commit(OID.to_string()),
            DiffSource::Stash(OID.to_string()),
            DiffSource::Compare {
                from: "main".to_string(),
                to: "feature".to_string(),
            },
        ]
    }

    #[test]
    fn applying_content_from_outside_the_working_tree_requests_an_apply() {
        for source in historical_sources() {
            let requests = requests_after(source.clone(), |viewer, cx| viewer.apply_selection(cx));
            assert_eq!(
                requests,
                vec![DiffViewerEvent::WorktreePatchRequested {
                    operation: DiffOperation::Apply,
                    scope: WorktreePatchScope::Hunk(0),
                }],
                "{source:?} should offer to apply its hunk"
            );
        }
    }

    #[test]
    fn reverting_content_from_outside_the_working_tree_requests_a_revert() {
        for source in historical_sources() {
            let requests = requests_after(source.clone(), |viewer, cx| viewer.revert_selection(cx));
            assert_eq!(
                requests,
                vec![DiffViewerEvent::WorktreePatchRequested {
                    operation: DiffOperation::Revert,
                    scope: WorktreePatchScope::Hunk(0),
                }],
                "{source:?} should offer to revert its hunk"
            );
        }
    }

    /// Working-tree content must not offer to apply or revert itself: it is
    /// already in the working tree, and the git layer has no tree pair to
    /// generate a patch from.
    #[test]
    fn applying_or_reverting_a_working_tree_diff_requests_nothing() {
        for source in [DiffSource::Worktree, DiffSource::Index] {
            let requests = requests_after(source.clone(), |viewer, cx| {
                viewer.apply_selection(cx);
                viewer.revert_selection(cx);
                viewer.apply_file(cx);
                viewer.revert_file(cx);
            });
            assert!(
                requests.is_empty(),
                "{source:?} must not emit a working-tree patch request, got {requests:?}"
            );
        }
    }

    #[test]
    fn a_line_selection_scopes_the_apply_to_those_lines() {
        // Partial mode plus a whole-diff row selection; the one change line in
        // the fixture is the addition at new line 2.
        let requests = requests_after(DiffSource::Commit(OID.to_string()), |viewer, cx| {
            viewer.toggle_partial_mode(cx);
            viewer.select_all_lines(cx);
            viewer.apply_selection(cx);
        });
        assert_eq!(
            requests,
            vec![DiffViewerEvent::WorktreePatchRequested {
                operation: DiffOperation::Apply,
                scope: WorktreePatchScope::Lines(vec![(None, Some(2))]),
            }],
            "a manual line selection must narrow the scope to those lines"
        );
    }

    #[test]
    fn the_file_menu_carries_apply_and_revert_only_for_content_from_elsewhere() {
        for source in historical_sources() {
            let mut probe = ViewTest::open(StagingProbe::new);
            show(&mut probe, one_hunk_diff(), source.clone());
            probe.read(|probe, cx| {
                assert_eq!(
                    probe.viewer.read(cx).file_menu_operations(),
                    vec![DiffOperation::Apply, DiffOperation::Revert],
                    "{source:?} needs a whole-file route; the hunk headers cannot express one"
                );
            });
        }

        for source in [DiffSource::Worktree, DiffSource::Index] {
            let mut probe = ViewTest::open(StagingProbe::new);
            show(&mut probe, one_hunk_diff(), source.clone());
            probe.read(|probe, cx| {
                assert!(
                    probe.viewer.read(cx).file_menu_operations().is_empty(),
                    "{source:?} stages whole files from the sidebar, so it gets no menu"
                );
            });
        }
    }

    #[test]
    fn the_dismiss_backdrop_only_exists_while_the_menu_does() {
        // The backdrop covers the diff body to catch outside clicks, so it must
        // never outlive the menu — otherwise it silently swallows clicks on the
        // diff itself. `file_menu_open` alone is not enough: a source with no
        // whole-file operations renders no menu even when the flag is set.
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, one_hunk_diff(), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, _| viewer.file_menu_open = true);
        });
        probe.read(|probe, cx| {
            assert!(
                !probe.viewer.read(cx).file_menu_visible(),
                "the worktree has no menu to dismiss, so it must have no backdrop"
            );
        });

        let mut probe = ViewTest::open(StagingProbe::new);
        show(
            &mut probe,
            one_hunk_diff(),
            DiffSource::Commit(OID.to_string()),
        );
        probe.read(|probe, cx| {
            assert!(
                !probe.viewer.read(cx).file_menu_visible(),
                "the menu starts closed"
            );
        });
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, _| viewer.file_menu_open = true);
        });
        probe.read(|probe, cx| {
            assert!(probe.viewer.read(cx).file_menu_visible());
        });
    }

    #[test]
    fn choosing_apply_from_the_file_menu_requests_the_whole_file() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(
            &mut probe,
            one_hunk_diff(),
            DiffSource::Commit(OID.to_string()),
        );

        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.file_menu_open = true;
                viewer.request_whole_file_patch(DiffOperation::Apply, cx);
            });
        });

        probe.read(|probe, cx| {
            assert_eq!(
                probe.request_events(),
                vec![DiffViewerEvent::WorktreePatchRequested {
                    operation: DiffOperation::Apply,
                    scope: WorktreePatchScope::File,
                }]
            );
            assert!(
                !probe.viewer.read(cx).file_menu_open,
                "choosing an entry should dismiss the menu"
            );
        });
    }

    /// The whole-file commands ignore the row selection entirely, so the menu and
    /// the keystroke reach the same scope from opposite starting states.
    #[test]
    fn the_whole_file_commands_request_file_scope_whatever_is_selected() {
        for (operation, act) in [
            (
                DiffOperation::Apply,
                &DiffViewer::apply_file as &dyn Fn(&mut DiffViewer, &mut Context<DiffViewer>),
            ),
            (DiffOperation::Revert, &DiffViewer::revert_file),
        ] {
            let requests = requests_after(DiffSource::Commit(OID.to_string()), |viewer, cx| {
                act(viewer, cx)
            });
            assert_eq!(
                requests,
                vec![DiffViewerEvent::WorktreePatchRequested {
                    operation,
                    scope: WorktreePatchScope::File,
                }],
                "{operation:?} over the whole file must not be narrowed by the selection"
            );
        }
    }

    #[test]
    fn a_hunk_header_button_and_the_key_raise_the_same_request() {
        for (source, operation) in [
            (DiffSource::Worktree, DiffOperation::Stage),
            (DiffSource::Worktree, DiffOperation::Discard),
            (DiffSource::Index, DiffOperation::Unstage),
            (DiffSource::Commit(OID.to_string()), DiffOperation::Apply),
            (DiffSource::Commit(OID.to_string()), DiffOperation::Revert),
        ] {
            let button = requests_after(source.clone(), |viewer, cx| {
                viewer.request_hunk_operation(operation, 0, cx)
            });
            let key = requests_after(source, |viewer, cx| {
                viewer.request_on_selection(operation, cx)
            });
            assert_eq!(button.len(), 1, "{operation:?}");
            assert_eq!(button, key);
        }
    }

    #[test]
    fn a_request_carries_the_diff_on_screen_and_every_hunk_selected() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, many_hunk_diff(3), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.select_all_lines(cx);
                viewer.stage_selection(cx);
            });
        });
        probe.read(|probe, _| {
            let events = probe.request_events();
            let [DiffViewerEvent::PartialChangeRequested(change)] = events.as_slice() else {
                panic!("one request for the whole selection, got {events:?}");
            };
            assert_eq!(change.selection, DiffSelection::Hunks(vec![0, 1, 2]));
            assert_eq!(*change.displayed, many_hunk_diff(3));
        });
    }

    #[test]
    fn only_a_tracked_file_s_unstaged_changes_can_be_discarded() {
        let requests = requests_after(DiffSource::Worktree, |viewer, cx| {
            viewer.discard_selection(cx)
        });
        assert_eq!(requests.len(), 1);
        assert!(requests_after(DiffSource::Index, |viewer, cx| {
            viewer.discard_selection(cx)
        })
        .is_empty());

        let mut probe = ViewTest::open(StagingProbe::new);
        let untracked = FileDiff {
            kind: FileChangeKind::Added,
            ..one_hunk_diff()
        };
        show(&mut probe, untracked, DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                assert_eq!(viewer.operations(), &[DiffOperation::Stage]);
                viewer.select_all_lines(cx);
                viewer.discard_selection(cx);
            });
        });
        probe.read(|probe, _| assert!(probe.request_events().is_empty()));
    }

    #[test]
    fn picked_lines_are_what_a_hunks_buttons_act_on() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                // Rows picked outside line mode stand for their hunk.
                viewer.begin_mouse_selection(3, false, cx);
                assert!(viewer.picked_lines().is_none());
                viewer.toggle_partial_mode(cx);
                viewer.begin_mouse_selection(3, false, cx);
                viewer.extend_mouse_selection(4, cx);
                let selection = viewer.selection_to_act_on().unwrap();
                assert_eq!(
                    DiffOperation::Stage.selection_label(&selection),
                    "Stage 2 Lines"
                );
                viewer.request_hunk_operation(DiffOperation::Stage, 0, cx);
            });
        });
        assert_eq!(
            probe.read(|probe, _| probe.requests()),
            ["Stage Lines([(Some(3), None), (None, Some(2))])"]
        );
    }

    /// The press of a click on the button used to land on the header row below
    /// it as well, and replaced the picked lines with that row.
    #[test]
    fn clicking_a_hunk_button_keeps_the_lines_picked() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        let width = probe.update(|_, window, _| f32::from(window.viewport_size().width));
        let mut requests = Vec::new();
        // From below the header, whose own buttons are not the ones meant.
        for y in (36..100).step_by(6) {
            for from_right in (10..200).step_by(12) {
                probe.update(|probe, _, cx| {
                    probe.events.clear();
                    probe.viewer.update(cx, |viewer, cx| {
                        viewer.partial_mode = true;
                        viewer.selection_anchor = Some(3);
                        viewer.selected_lines = Some(3..5);
                        cx.notify();
                    });
                });
                probe.draw();
                probe.simulate_click(
                    gpui::point(gpui::px(width - from_right as f32), gpui::px(y as f32)),
                    gpui::MouseButton::Left,
                );
                requests.extend(probe.read(|probe, _| probe.requests()));
            }
        }
        let lines = "Lines([(Some(3), None), (None, Some(2))])";
        requests.sort();
        requests.dedup();
        assert_eq!(
            requests,
            [format!("Discard {lines}"), format!("Stage {lines}")]
        );
    }

    #[test]
    fn a_right_click_outside_the_selection_moves_to_the_row_clicked() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, many_hunk_diff(2), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.begin_mouse_selection(1, false, cx);
                viewer.deploy_context_menu(Default::default(), Some(1), cx);
                assert_eq!(viewer.selected_lines, Some(1..2));
                let last = viewer.row_count() - 1;
                viewer.deploy_context_menu(Default::default(), Some(last), cx);
                assert_eq!(
                    viewer.selection_to_act_on(),
                    Some(DiffSelection::Hunks(vec![1]))
                );
            });
        });
    }

    #[test]
    fn independent_conflict_choices_emit_one_complete_staged_result() {
        let mut probe = ViewTest::open(StagingProbe::new);
        let snapshot = ConflictSnapshot {
            ancestor_oid: None,
            ancestor_mode: None,
            ours_oid: None,
            ours_mode: None,
            theirs_oid: None,
            theirs_mode: None,
            worktree: rgitui_git::ConflictWorktreeSnapshot::Regular {
                bytes: b"markers\n".to_vec(),
                executable: None,
                readonly: false,
            },
        };
        let diff = ThreeWayFileDiff {
            path: PATH.into(),
            sections: vec![
                MergeSection::Conflict {
                    ancestor: b"base-a\n".to_vec(),
                    ours: b"current-a\n".to_vec(),
                    theirs: b"incoming-a\n".to_vec(),
                },
                MergeSection::Resolved(b"middle\n".to_vec()),
                MergeSection::Conflict {
                    ancestor: b"base-b\n".to_vec(),
                    ours: b"current-b\n".to_vec(),
                    theirs: b"incoming-b\n".to_vec(),
                },
            ],
            snapshot: snapshot.clone(),
            ancestor_exists: true,
            ours_exists: true,
            theirs_exists: true,
            is_binary: false,
            is_special_file: false,
            result_mode: 0o100644,
            sides: Default::default(),
        };

        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.set_three_way_diff(diff, cx);
            });
        });
        probe.read(|probe, cx| {
            assert_eq!(probe.viewer.read(cx).unresolved_conflict_count(), 2);
        });
        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.use_current_for_conflict(cx);
                viewer.use_incoming_for_conflict(cx);
                viewer.save_conflict_result(cx);
            });
        });

        probe.read(|probe, _| {
            assert_eq!(
                probe.request_events(),
                vec![DiffViewerEvent::ConflictResolutionRequested(
                    ConflictResolution::SaveMerged {
                        path: PATH.to_string(),
                        content: b"current-a\nmiddle\nincoming-b\n".to_vec(),
                        mode: 0o100644,
                        snapshot,
                    }
                )]
            );
        });
    }

    fn two_conflicts() -> ThreeWayFileDiff {
        let conflict = |name: &str| MergeSection::Conflict {
            ancestor: b"base\n".to_vec(),
            ours: format!("current {name}\n").into_bytes(),
            theirs: format!("incoming {name}\n").into_bytes(),
        };
        ThreeWayFileDiff {
            path: PATH.into(),
            sections: vec![
                MergeSection::Resolved(b"line\n".repeat(60)),
                conflict("a"),
                MergeSection::Resolved(b"line\n".repeat(60)),
                conflict("b"),
            ],
            snapshot: ConflictSnapshot {
                ancestor_oid: None,
                ancestor_mode: None,
                ours_oid: None,
                ours_mode: None,
                theirs_oid: None,
                theirs_mode: None,
                worktree: rgitui_git::ConflictWorktreeSnapshot::Missing,
            },
            ancestor_exists: true,
            ours_exists: true,
            theirs_exists: true,
            is_binary: false,
            is_special_file: false,
            result_mode: 0o100644,
            sides: Default::default(),
        }
    }

    fn show_conflict(probe: &mut ViewTest<StagingProbe>, diff: ThreeWayFileDiff) {
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.set_three_way_diff(diff, cx));
        });
        probe.draw();
        probe.draw();
    }

    #[test]
    fn a_conflict_opens_on_its_first_question_and_moves_on_once_answered() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show_conflict(&mut probe, two_conflicts());
        probe.read(|probe, cx| {
            let viewer = probe.viewer.read(cx);
            assert_eq!(viewer.selected_conflict_index(), Some(0));
            assert!(viewer.wrap_list_state.logical_scroll_top().item_ix > 0);
        });
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.use_current_for_conflict(cx));
        });
        probe.draw();
        probe.read(|probe, cx| {
            assert_eq!(probe.viewer.read(cx).selected_conflict_index(), Some(1));
        });
    }

    #[test]
    fn choices_survive_a_look_at_another_file() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show_conflict(&mut probe, two_conflicts());
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.use_current_for_conflict(cx));
        });
        show(&mut probe, one_hunk_diff(), DiffSource::Worktree);
        show_conflict(&mut probe, two_conflicts());
        let choices = |probe: &mut ViewTest<StagingProbe>| {
            probe.read(|probe, cx| probe.viewer.read(cx).conflict_choices.clone())
        };
        assert_eq!(choices(&mut probe), [Some(ConflictChoice::Ours), None]);

        // The same path in another conflict is another question.
        let mut changed = two_conflicts();
        changed.snapshot.ours_mode = Some(0o100755);
        show_conflict(&mut probe, changed);
        assert_eq!(choices(&mut probe), [None, None]);

        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, _| viewer.forget_conflict_drafts());
        });
        show_conflict(&mut probe, two_conflicts());
        assert_eq!(choices(&mut probe), [None, None]);
    }

    #[test]
    fn escape_closes_an_open_menu_before_it_clears_the_selection() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, one_hunk_diff(), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.begin_mouse_selection(1, false, cx);
                viewer.toggle_view_menu(cx);
                assert!(viewer.clear_selection(cx));
                assert!(!viewer.view_menu_open);
                assert!(viewer.selected_lines.is_some(), "the selection is kept");
                assert!(viewer.clear_selection(cx));
                assert!(viewer.selected_lines.is_none());
            });
        });
    }

    #[test]
    fn line_mode_stays_on_from_one_file_to_the_next() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, one_hunk_diff(), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.toggle_partial_mode(cx));
        });
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.set_diff(one_hunk_diff(), "other.rs".into(), DiffSource::Worktree, cx)
            });
        });
        probe.read(|probe, cx| assert!(probe.viewer.read(cx).partial_mode));
    }

    #[test]
    fn conflict_view_is_active_while_its_model_is_loading() {
        let mut probe = ViewTest::open(StagingProbe::new);

        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.set_conflict_loading(PATH.to_string(), cx);
            });
        });
        probe.read(|probe, cx| {
            let viewer = probe.viewer.read(cx);
            assert!(viewer.is_conflict_view_active());
            assert!(!viewer.has_three_way_diff());
            assert_eq!(viewer.file_path(), Some(PATH));
        });

        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| viewer.clear(cx));
        });
        probe.read(|probe, cx| {
            assert!(!probe.viewer.read(cx).is_conflict_view_active());
        });
    }

    #[test]
    fn conflict_selection_invalidates_an_older_ordinary_diff_load() {
        let mut probe = ViewTest::open(StagingProbe::new);
        let ordinary_generation = probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.set_diff_loading("ordinary.txt".to_string(), DiffSource::Worktree, cx)
            })
        });

        let conflict_generation = probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.set_conflict_loading(PATH.to_string(), cx)
            })
        });

        probe.read(|probe, cx| {
            let viewer = probe.viewer.read(cx);
            assert_ne!(ordinary_generation, conflict_generation);
            assert_ne!(viewer.generation(), ordinary_generation);
            assert_eq!(viewer.file_path(), Some(PATH));
            assert!(viewer.is_conflict_view_active());
        });
    }

    #[test]
    fn conflict_selection_invalidates_an_older_pathless_diff_request() {
        let mut probe = ViewTest::open(StagingProbe::new);
        let historical_generation = probe.update(|probe, _window, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.begin_diff_request(cx))
        });

        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.set_conflict_loading(PATH.to_string(), cx);
            });
        });

        probe.read(|probe, cx| {
            let viewer = probe.viewer.read(cx);
            assert_ne!(viewer.generation(), historical_generation);
            assert_eq!(viewer.file_path(), Some(PATH));
            assert!(viewer.is_conflict_view_active());
        });
    }

    #[test]
    fn choosing_a_conflict_side_invalidates_initial_row_preparation() {
        let mut probe = ViewTest::open(StagingProbe::new);
        let diff = ThreeWayFileDiff {
            path: PATH.into(),
            sections: vec![MergeSection::Conflict {
                ancestor: b"base\n".to_vec(),
                ours: b"current\n".to_vec(),
                theirs: b"incoming\n".to_vec(),
            }],
            snapshot: ConflictSnapshot {
                ancestor_oid: None,
                ancestor_mode: None,
                ours_oid: None,
                ours_mode: None,
                theirs_oid: None,
                theirs_mode: None,
                worktree: rgitui_git::ConflictWorktreeSnapshot::Missing,
            },
            ancestor_exists: true,
            ours_exists: true,
            theirs_exists: true,
            is_binary: false,
            is_special_file: false,
            result_mode: 0o100644,
            sides: Default::default(),
        };

        let (initial_generation, chosen_generation, rebuilt_inline) =
            probe.update(|probe, _window, cx| {
                probe.viewer.update(cx, |viewer, cx| {
                    viewer.set_three_way_diff(diff, cx);
                    let initial_generation = viewer.preparation_generation;
                    let rows_before = std::sync::Arc::clone(&viewer.three_way_rows);
                    viewer.use_current_for_conflict(cx);
                    (
                        initial_generation,
                        viewer.preparation_generation,
                        !std::sync::Arc::ptr_eq(&rows_before, &viewer.three_way_rows),
                    )
                })
            });

        assert_ne!(initial_generation, chosen_generation);
        assert!(
            !rebuilt_inline,
            "row preparation must not run on the UI thread"
        );
        assert!(!super::should_apply_prepared(
            chosen_generation,
            initial_generation
        ));
        probe.read(|probe, cx| {
            assert_eq!(probe.viewer.read(cx).unresolved_conflict_count(), 0);
        });
    }

    #[test]
    fn filling_remaining_conflicts_preserves_existing_choices() {
        let mut probe = ViewTest::open(StagingProbe::new);
        let diff = ThreeWayFileDiff {
            path: PATH.into(),
            sections: vec![
                MergeSection::Conflict {
                    ancestor: b"base-a\n".to_vec(),
                    ours: b"current-a\n".to_vec(),
                    theirs: b"incoming-a\n".to_vec(),
                },
                MergeSection::Conflict {
                    ancestor: b"base-b\n".to_vec(),
                    ours: b"current-b\n".to_vec(),
                    theirs: b"incoming-b\n".to_vec(),
                },
            ],
            snapshot: ConflictSnapshot {
                ancestor_oid: None,
                ancestor_mode: None,
                ours_oid: None,
                ours_mode: None,
                theirs_oid: None,
                theirs_mode: None,
                worktree: rgitui_git::ConflictWorktreeSnapshot::Missing,
            },
            ancestor_exists: true,
            ours_exists: true,
            theirs_exists: true,
            is_binary: false,
            is_special_file: false,
            result_mode: 0o100644,
            sides: Default::default(),
        };

        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.set_three_way_diff(diff, cx);
                viewer.use_current_for_conflict(cx);
                viewer.use_incoming_for_all_conflicts(cx);
            });
        });

        probe.read(|probe, cx| {
            let viewer = probe.viewer.read(cx);
            assert_eq!(
                viewer.conflict_choices,
                vec![Some(ConflictChoice::Ours), Some(ConflictChoice::Theirs)]
            );
            assert_eq!(viewer.unresolved_conflict_count(), 0);
        });
    }

    #[test]
    fn whole_side_resolution_event_carries_the_loaded_snapshot() {
        let mut probe = ViewTest::open(StagingProbe::new);
        let snapshot = ConflictSnapshot {
            ancestor_oid: None,
            ancestor_mode: None,
            ours_oid: None,
            ours_mode: None,
            theirs_oid: None,
            theirs_mode: None,
            worktree: rgitui_git::ConflictWorktreeSnapshot::Regular {
                bytes: b"binary markers\0".to_vec(),
                executable: None,
                readonly: false,
            },
        };
        let diff = ThreeWayFileDiff {
            path: PATH.into(),
            sections: vec![MergeSection::Conflict {
                ancestor: b"base\0".to_vec(),
                ours: b"current\0".to_vec(),
                theirs: b"incoming\0".to_vec(),
            }],
            snapshot: snapshot.clone(),
            ancestor_exists: true,
            ours_exists: true,
            theirs_exists: true,
            is_binary: true,
            is_special_file: false,
            result_mode: 0o100644,
            sides: Default::default(),
        };

        probe.update(|probe, _window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.set_three_way_diff(diff, cx);
                viewer.use_current_for_conflict(cx);
                viewer.save_conflict_result(cx);
            });
        });

        probe.read(|probe, _| {
            assert_eq!(
                probe.request_events(),
                vec![DiffViewerEvent::ConflictResolutionRequested(
                    ConflictResolution::UseOurs {
                        path: PATH.to_string(),
                        snapshot,
                    }
                )]
            );
        });
    }

    /// One hunk of `lines` context rows, long enough to scroll in the test window.
    fn tall_diff(lines: usize) -> FileDiff {
        FileDiff {
            path: std::path::PathBuf::from(PATH),
            old_path: None,
            hunks: vec![DiffHunk {
                old_start: 1,
                old_lines: lines as u32,
                new_start: 1,
                new_lines: lines as u32,
                header: format!("@@ -1,{lines} +1,{lines} @@"),
                lines: (0..lines)
                    .map(|i| DiffLine::Context(format!("line {i}")))
                    .collect(),
            }],
            additions: 0,
            deletions: 0,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        }
    }

    fn cursor_and_top_row(probe: &ViewTest<StagingProbe>) -> (Option<usize>, usize) {
        probe.read(|probe, cx| {
            let viewer = probe.viewer.read(cx);
            (viewer.highlighted_row, viewer.first_visible_row(cx))
        })
    }

    /// Stepping past the bottom edge used to bring the cursor to the top of the
    /// viewport, skipping a whole page; it should scroll one row at a time.
    #[test]
    fn stepping_down_past_the_bottom_scrolls_one_row_at_a_time() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(
            &mut probe,
            tall_diff(400),
            DiffSource::Commit(OID.to_string()),
        );
        probe.draw();

        let mut previous_top = 0;
        for _ in 0..120 {
            probe.update(|probe, _, cx| {
                probe
                    .viewer
                    .update(cx, |viewer, cx| viewer.select_next_row(cx));
            });
            probe.draw();
            let (_, top) = cursor_and_top_row(&probe);
            assert!(
                top <= previous_top + 1,
                "the view jumped from row {previous_top} to row {top} on one step"
            );
            previous_top = top;
        }

        let (cursor, top) = cursor_and_top_row(&probe);
        assert_eq!(cursor, Some(119));
        assert!(top > 0, "the view never followed the cursor down");
        assert!(
            cursor.unwrap() - top > 10,
            "the cursor should sit at the bottom edge, not the top (top row {top})"
        );
    }

    /// With no cursor yet, the first arrow press after scrolling must start from
    /// what is on screen instead of jumping back to the top of the file.
    #[test]
    fn first_arrow_after_scrolling_starts_from_the_visible_rows() {
        for step_up in [true, false] {
            let mut probe = ViewTest::open(StagingProbe::new);
            show(
                &mut probe,
                tall_diff(400),
                DiffSource::Commit(OID.to_string()),
            );
            probe.draw();
            probe.simulate_scroll(
                gpui::point(gpui::px(400.), gpui::px(400.)),
                gpui::point(gpui::px(0.), gpui::px(-2000.)),
            );
            probe.draw();

            let (cursor, top_before) = cursor_and_top_row(&probe);
            assert_eq!(cursor, None);
            assert!(top_before > 0, "the wheel should have scrolled the diff");

            probe.update(|probe, _, cx| {
                probe.viewer.update(cx, |viewer, cx| {
                    if step_up {
                        viewer.select_prev_row(cx);
                    } else {
                        viewer.select_next_row(cx);
                    }
                });
            });
            probe.draw();

            assert_eq!(cursor_and_top_row(&probe), (Some(top_before), top_before));
        }
    }

    #[test]
    fn clicking_a_line_moves_the_keyboard_cursor_there() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(
            &mut probe,
            tall_diff(40),
            DiffSource::Commit(OID.to_string()),
        );
        probe.draw();

        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.begin_mouse_selection(12, false, cx);
                viewer.select_prev_row(cx);
            });
        });

        probe.read(|probe, cx| {
            assert_eq!(probe.viewer.read(cx).highlighted_row, Some(11));
        });
    }

    /// A diff of `hunks` one-line modifications, ten lines apart.
    fn many_hunk_diff(hunks: usize) -> FileDiff {
        FileDiff {
            path: std::path::PathBuf::from(PATH),
            old_path: None,
            hunks: (0..hunks)
                .map(|i| {
                    let line = (i * 10 + 1) as u32;
                    DiffHunk {
                        old_start: line,
                        old_lines: 1,
                        new_start: line,
                        new_lines: 1,
                        header: format!("@@ -{line},1 +{line},1 @@"),
                        lines: vec![
                            DiffLine::Deletion(format!("old {i}")),
                            DiffLine::Addition(format!("new {i}")),
                        ],
                    }
                })
                .collect(),
            additions: hunks,
            deletions: hunks,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        }
    }

    fn set_diff_from(probe: &mut ViewTest<StagingProbe>, diff: FileDiff, path: &str) {
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.set_diff(diff, path.to_string(), DiffSource::Worktree, cx);
            });
        });
    }

    /// After staging the hunk under the cursor, the refreshed diff must keep the
    /// cursor where it was, so pressing `s` again stages the next hunk.
    #[test]
    fn a_refresh_of_the_same_file_keeps_the_cursor() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, many_hunk_diff(3), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.select_next_hunk(cx);
                viewer.select_next_hunk(cx);
            });
        });
        probe.read(|probe, cx| assert_eq!(probe.viewer.read(cx).highlighted_row, Some(3)));

        set_diff_from(&mut probe, many_hunk_diff(2), PATH);
        probe.read(|probe, cx| {
            let viewer = probe.viewer.read(cx);
            assert_eq!(viewer.highlighted_row, Some(3));
            assert_eq!(viewer.current_hunk_index(), Some(1));
        });

        // A different file starts without a cursor.
        set_diff_from(&mut probe, many_hunk_diff(2), "src/other.rs");
        probe.read(|probe, cx| assert_eq!(probe.viewer.read(cx).highlighted_row, None));
    }

    /// A refresh that shrinks the diff pulls the cursor back inside it.
    #[test]
    fn a_refresh_clamps_the_cursor_into_the_new_rows() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, many_hunk_diff(4), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.select_last_row(cx));
        });
        set_diff_from(&mut probe, many_hunk_diff(1), PATH);
        probe.read(|probe, cx| {
            let viewer = probe.viewer.read(cx);
            assert_eq!(viewer.highlighted_row, Some(viewer.row_count() - 1));
        });
    }

    /// Staging with no cursor used to do nothing at all. It now says why, and
    /// puts the cursor on a hunk so the same key works the second time.
    #[test]
    fn staging_without_a_cursor_explains_and_places_the_cursor() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, many_hunk_diff(2), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.stage_selection(cx));
        });
        probe.read(|probe, cx| {
            assert_eq!(
                probe.request_events(),
                vec![DiffViewerEvent::NothingToActOn(NothingToActOn::NoCursor)]
            );
            assert_eq!(probe.viewer.read(cx).highlighted_row, Some(0));
        });
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.stage_selection(cx));
        });
        probe.read(|probe, _| {
            assert_eq!(
                probe.requests().last().map(String::as_str),
                Some("Stage Hunks([0])")
            );
        });
    }

    /// While a refreshed diff's rows are prepared, the old rows stay on screen,
    /// and what is asked for on them is asked for against the diff they show: a
    /// hunk index into it can name a different hunk of the one that follows.
    #[test]
    fn hunk_operations_on_old_rows_name_the_diff_they_show() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, many_hunk_diff(3), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.select_next_hunk(cx);
                viewer.set_diff(
                    many_hunk_diff(2),
                    PATH.to_string(),
                    DiffSource::Worktree,
                    cx,
                );
                assert!(viewer.rows_stale, "the old rows should still be showing");
                viewer.stage_selection(cx);
            });
        });
        probe.read(|probe, cx| {
            let events = probe.request_events();
            let [DiffViewerEvent::PartialChangeRequested(change)] = events.as_slice() else {
                panic!("one request, got {events:?}");
            };
            assert_eq!(*change.displayed, many_hunk_diff(3));
            let viewer = probe.viewer.read(cx);
            assert!(!viewer.rows_stale && viewer.drawn_diff.is_none());
        });
    }

    /// The empty, loading and error states used to be drawn without the
    /// viewer's focus handle. Focusing the empty viewer (Alt+4 with no file
    /// open) then left focus on an element missing from the frame, and every
    /// workspace command after it was dropped instead of dispatched.
    #[test]
    fn commands_still_reach_the_workspace_from_a_focused_viewer_with_no_rows() {
        let mut probe = ViewTest::open(StagingProbe::new);
        let states: [fn(&mut DiffViewer, &mut gpui::Context<DiffViewer>); 3] = [
            |_, _| {},
            |viewer, cx| viewer.set_error("could not read the file", cx),
            |viewer, cx| {
                viewer.set_diff_loading(PATH.to_string(), DiffSource::Worktree, cx);
            },
        ];
        for (ix, state) in states.into_iter().enumerate() {
            probe.update(|probe, window, cx| {
                probe.viewer.update(cx, |viewer, cx| {
                    state(viewer, cx);
                    viewer.focus(window, cx);
                });
            });
            probe.draw();
            probe.update(|_, window, cx| window.dispatch_action(Box::new(WorkspaceCommand), cx));
            probe.read(|probe, cx| {
                assert!(
                    probe.viewer.read(cx).row_count() == 0,
                    "state {ix} has no rows"
                );
                assert_eq!(
                    probe.workspace_commands,
                    ix + 1,
                    "state {ix} dropped the command"
                );
            });
        }
    }

    /// One hunk that keeps a line and replaces the two after it. Its unified
    /// rows: 0 the header, 1 "keep", 2-3 the old lines, 4-5 the new ones.
    fn substitution_diff() -> FileDiff {
        FileDiff {
            path: std::path::PathBuf::from(PATH),
            old_path: None,
            hunks: vec![DiffHunk {
                old_start: 1,
                old_lines: 3,
                new_start: 1,
                new_lines: 3,
                header: "@@ -1,3 +1,3 @@".to_string(),
                lines: vec![
                    DiffLine::Context("keep\n".to_string()),
                    DiffLine::Deletion("old one\n".to_string()),
                    DiffLine::Deletion("old two\n".to_string()),
                    DiffLine::Addition("new one\n".to_string()),
                    DiffLine::Addition("new two\n".to_string()),
                ],
            }],
            additions: 2,
            deletions: 2,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        }
    }

    fn at(scope: u64, row: u32, offset: usize) -> TextPoint {
        TextPoint::new(TextKey::new(scope, row), offset)
    }

    fn select_text(probe: &mut ViewTest<StagingProbe>, from: TextPoint, to: TextPoint) {
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, _| viewer.text_selection.set(from, to));
        });
    }

    fn stage_and_collect(probe: &mut ViewTest<StagingProbe>) -> Vec<String> {
        probe.update(|probe, _, cx| {
            probe.events.clear();
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.stage_selection(cx));
        });
        probe.read(|probe, _| probe.requests())
    }

    #[test]
    fn a_changed_block_lists_every_deletion_before_its_additions() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        let kinds = probe.read(|probe, cx| {
            probe
                .viewer
                .read(cx)
                .display_rows
                .iter()
                .filter_map(|row| match row {
                    super::DisplayRow::Line { kind, .. } => Some(*kind),
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
        use super::DisplayLineKind::*;
        assert_eq!(kinds, vec![Context, Deletion, Deletion, Addition, Addition]);
    }

    #[test]
    fn selected_text_is_what_the_stage_key_acts_on() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        // From inside "old two" to inside "new one".
        select_text(&mut probe, at(0, 3, 2), at(0, 4, 1));
        assert_eq!(stage_and_collect(&mut probe), vec!["Stage Hunks([0])"]);

        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.toggle_partial_mode(cx));
        });
        select_text(&mut probe, at(0, 3, 2), at(0, 4, 1));
        assert_eq!(
            stage_and_collect(&mut probe),
            vec!["Stage Lines([(Some(3), None), (None, Some(2))])"]
        );
    }

    #[test]
    fn text_selected_on_one_side_stages_only_that_sides_lines() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.show_changes(DiffDisplayMode::SideBySide, cx);
                viewer.toggle_partial_mode(cx);
            });
        });
        // Split rows: 0 the header, 1 "keep", 2 and 3 the two pairs.
        select_text(&mut probe, at(1, 2, 0), at(1, 3, 3));
        assert_eq!(
            stage_and_collect(&mut probe),
            vec!["Stage Lines([(Some(2), None), (Some(3), None)])"],
            "the old side's selection stages its deletions alone"
        );
        select_text(&mut probe, at(2, 3, 0), at(2, 3, 3));
        assert_eq!(
            stage_and_collect(&mut probe),
            vec!["Stage Lines([(None, Some(3))])"]
        );
    }

    #[test]
    fn the_gutter_and_the_code_each_end_the_others_selection() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        select_text(&mut probe, at(0, 2, 0), at(0, 2, 3));
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                // A press in the gutter selects the row.
                viewer.begin_mouse_selection(4, false, cx);
                assert!(!viewer.text_selection.has_selection());
                assert_eq!(viewer.selected_lines, Some(4..5));
                // A press on the code starts a text selection there.
                viewer.text_selection.set(at(0, 2, 0), at(0, 2, 2));
                viewer.text_pressed(TextKey::new(0, 2), cx);
                assert_eq!(viewer.selected_lines, None);
                assert_eq!(viewer.highlighted_row, Some(2));
                assert!(viewer.text_selection.has_selection());
            });
        });
    }

    #[test]
    fn selected_text_is_the_only_tint_on_the_rows() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        probe.update(|probe, window, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.text_selection.set(at(0, 2, 0), at(0, 2, 3));
                viewer.text_pressed(TextKey::new(0, 2), cx);
                let painter = viewer.row_painter(window, cx);
                assert!(painter.selecting_text);
                // The press put the cursor on the row, but it is not tinted
                // while the text on it is selected.
                assert_eq!(viewer.highlighted_row, Some(2));
                let base = painter.colors.added_line_bg;
                assert_eq!(painter.background(base, 2), base);

                viewer.text_selection.clear();
                let painter = viewer.row_painter(window, cx);
                assert!(!painter.selecting_text);
                assert_ne!(painter.background(base, 2), base);
            });
        });
    }

    #[test]
    fn escape_clears_the_text_selection_then_the_rows_then_nothing() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.begin_mouse_selection(2, false, cx);
                viewer.text_selection.set(at(0, 4, 0), at(0, 4, 3));
                assert!(viewer.clear_selection(cx));
                assert!(!viewer.text_selection.has_selection());
                assert!(viewer.selected_lines.is_some());
                assert!(viewer.clear_selection(cx));
                assert!(viewer.selected_lines.is_none());
                assert!(!viewer.clear_selection(cx));
            });
        });
    }

    fn clipboard(probe: &ViewTest<StagingProbe>) -> Option<String> {
        probe.read(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }

    #[test]
    fn copy_takes_the_selected_text_and_select_all_takes_every_line() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        select_text(&mut probe, at(0, 2, 4), at(0, 4, 3));
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.copy_selection(cx));
        });
        assert_eq!(clipboard(&probe).as_deref(), Some("one\nold two\nnew"));

        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.select_all_lines(cx);
                viewer.copy_selection(cx);
            });
        });
        assert_eq!(
            clipboard(&probe).as_deref(),
            Some("keep\nold one\nold two\nnew one\nnew two"),
            "the hunk header is not text of the file"
        );
    }

    /// Change the diff settings as the View popover does.
    fn set_diff_settings(
        probe: &mut ViewTest<StagingProbe>,
        change: impl FnOnce(&mut rgitui_settings::DiffSettings),
    ) {
        probe.update(|_, _, cx| {
            cx.update_global::<rgitui_settings::SettingsState, _>(|state, _| {
                change(&mut state.settings_mut().diff)
            });
        });
    }

    fn tabbed_diff() -> FileDiff {
        FileDiff {
            path: std::path::PathBuf::from(PATH),
            old_path: None,
            hunks: vec![DiffHunk {
                old_start: 1,
                old_lines: 2,
                new_start: 1,
                new_lines: 2,
                header: "@@ -1,2 +1,2 @@".to_string(),
                lines: vec![
                    DiffLine::Context("\tlet é = 1; \n".to_string()),
                    DiffLine::Deletion("a  b\n".to_string()),
                    DiffLine::Addition("a\tb\n".to_string()),
                ],
            }],
            additions: 1,
            deletions: 1,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        }
    }

    /// The text drawn for row `row` of the unified rows.
    fn drawn(probe: &ViewTest<StagingProbe>, row: usize) -> String {
        probe.read(|probe, cx| match &probe.viewer.read(cx).display_rows[row] {
            super::DisplayRow::Line { styled, .. } => styled.drawn().to_string(),
            _ => panic!("row {row} is not a line"),
        })
    }

    fn copy(probe: &mut ViewTest<StagingProbe>) -> Option<String> {
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.copy_selection(cx));
        });
        clipboard(probe)
    }

    #[test]
    fn whitespace_marks_and_expanded_tabs_copy_as_the_lines_own_characters() {
        let mut probe = ViewTest::open(StagingProbe::new);
        set_diff_settings(&mut probe, |diff| {
            diff.show_whitespace = rgitui_settings::WhitespaceDisplay::All;
        });
        show(&mut probe, tabbed_diff(), DiffSource::Worktree);
        let context = drawn(&probe, 1);
        assert_eq!(
            context, "→   let·é·=·1;·",
            "drawn with its tab and spaces marked"
        );

        // The whole of what is drawn copies the line itself.
        select_text(&mut probe, at(0, 1, 0), at(0, 1, context.len()));
        assert_eq!(copy(&mut probe).as_deref(), Some("\tlet é = 1; "));

        // A selection from inside the drawn text maps its ends back.
        let start = context.find("let").expect("drawn");
        let end = context.find('1').expect("drawn") + 1;
        select_text(&mut probe, at(0, 1, start), at(0, 1, end));
        assert_eq!(copy(&mut probe).as_deref(), Some("let é = 1"));

        // Across lines, each copies its own text.
        let added = drawn(&probe, 3);
        assert_eq!(added, "a→  b");
        select_text(&mut probe, at(0, 2, 0), at(0, 3, added.len()));
        assert_eq!(copy(&mut probe).as_deref(), Some("a  b\na\tb"));
    }

    #[test]
    fn a_new_tab_width_redraws_the_rows_without_asking_for_the_diff_again() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, tabbed_diff(), DiffSource::Worktree);
        assert_eq!(drawn(&probe, 3), "a   b");
        set_diff_settings(&mut probe, |diff| {
            diff.tab_width = rgitui_settings::TabWidth::Eight;
        });
        assert_eq!(drawn(&probe, 3), "a       b");
        let reloads = probe.read(|probe, _| {
            probe
                .events
                .iter()
                .filter(|event| matches!(event, DiffViewerEvent::ReloadRequested { .. }))
                .count()
        });
        assert_eq!(reloads, 0, "drawing alone does not change the diff");
    }

    #[test]
    fn new_diff_options_ask_for_the_diff_again_and_hold_staging_until_it_comes() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        set_diff_settings(&mut probe, |diff| {
            diff.context_lines = rgitui_settings::ContextLines::Ten;
        });
        let reload = probe.read(|probe, _| {
            probe.events.iter().find_map(|event| match event {
                DiffViewerEvent::ReloadRequested {
                    path,
                    source,
                    generation,
                } => Some((path.clone(), source.clone(), *generation)),
                _ => None,
            })
        });
        let (path, source, generation) = reload.expect("a reload is asked for");
        assert_eq!((path.as_str(), &source), (PATH, &DiffSource::Worktree));
        assert_eq!(
            probe.read(|probe, cx| probe.viewer.read(cx).generation()),
            generation
        );
        // Until the diff under the new options arrives, nothing is staged
        // from rows that may name other hunks.
        probe.update(|probe, _, cx| {
            probe.events.clear();
            probe.viewer.update(cx, |viewer, cx| {
                viewer.highlighted_row = Some(0);
                viewer.stage_current_hunk(cx);
            });
        });
        assert!(probe.read(|probe, _| probe.requests()).is_empty());

        // The diff arrives, and the request says what it was computed under.
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.events.clear();
            probe.viewer.update(cx, |viewer, cx| {
                viewer.highlighted_row = Some(0);
                viewer.stage_current_hunk(cx);
            });
        });
        let requests = probe.read(|probe, _| probe.request_events());
        let [DiffViewerEvent::PartialChangeRequested(change)] = requests.as_slice() else {
            panic!("one request, got {requests:?}");
        };
        assert_eq!(change.selection, DiffSelection::Hunks(vec![0]));
        assert_eq!(
            change.options.context_lines,
            rgitui_settings::ContextLines::Ten
        );
    }

    /// A review is a diff like any other: the options on its menu are the
    /// ones it is shown under, so changing one asks for it again.
    #[test]
    fn new_diff_options_ask_for_a_review_again() {
        for source in [
            DiffSource::Compare {
                from: OID.to_string(),
                to: OID.to_string(),
            },
            DiffSource::Checkout {
                base: OID.to_string(),
                checkout: PathBuf::from("/work/repo-agent"),
            },
        ] {
            let mut probe = ViewTest::open(StagingProbe::new);
            show(&mut probe, substitution_diff(), source.clone());
            set_diff_settings(&mut probe, |diff| {
                diff.context_lines = rgitui_settings::ContextLines::Ten;
            });
            let asked = probe.read(|probe, _| {
                probe.events.iter().find_map(|event| match event {
                    DiffViewerEvent::ReloadRequested { source, .. } => Some(source.clone()),
                    _ => None,
                })
            });
            assert_eq!(asked, Some(source));
        }
    }

    #[test]
    fn staging_is_refused_while_whitespace_is_ignored() {
        let mut probe = ViewTest::open(StagingProbe::new);
        set_diff_settings(&mut probe, |diff| {
            diff.ignore_whitespace = rgitui_settings::IgnoreWhitespace::Amount;
        });
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.events.clear();
            probe.viewer.update(cx, |viewer, cx| {
                viewer.highlighted_row = Some(0);
                viewer.stage_current_hunk(cx);
                viewer.toggle_partial_mode(cx);
                viewer.select_all_lines(cx);
                viewer.stage_selection(cx);
            });
        });
        let requests = probe.read(|probe, _| probe.request_events());
        assert!(!requests.is_empty());
        assert!(
            requests.iter().all(|event| matches!(
                event,
                DiffViewerEvent::NothingToActOn(NothingToActOn::WhitespaceIgnored)
            )),
            "{requests:?}"
        );
    }

    #[test]
    fn shift_arrows_grow_a_selection_from_the_cursor() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                viewer.highlighted_row = Some(2);
                for _ in 0..3 {
                    viewer.extend_text_selection(SelectionStep::Right, cx);
                }
                assert_eq!(
                    viewer.text_selection.range(),
                    Some((at(0, 2, 0), at(0, 2, 3)))
                );
                viewer.extend_text_selection(SelectionStep::Down, cx);
                assert_eq!(
                    viewer.text_selection.range(),
                    Some((at(0, 2, 0), at(0, 3, 3)))
                );
                viewer.extend_text_selection(SelectionStep::WordRight, cx);
                assert_eq!(
                    viewer.text_selection.range(),
                    Some((at(0, 2, 0), at(0, 3, 7)))
                );
                assert_eq!(
                    viewer.highlighted_row,
                    Some(3),
                    "the cursor follows the head"
                );
            });
        });
    }

    #[test]
    fn the_context_menu_copies_the_selected_rows_as_a_patch() {
        let mut probe = ViewTest::open(StagingProbe::new);
        show(&mut probe, substitution_diff(), DiffSource::Worktree);
        probe.update(|probe, _, cx| {
            probe.viewer.update(cx, |viewer, cx| {
                // The second deletion and the first addition.
                viewer.begin_mouse_selection(3, false, cx);
                viewer.extend_mouse_selection(4, cx);
                viewer.copy_as(CopyKind::Patch, cx);
            });
        });
        assert_eq!(
            clipboard(&probe).as_deref(),
            Some(
                "diff --git a/src/main.rs b/src/main.rs\n--- a/src/main.rs\n+++ b/src/main.rs\n\
                 @@ -1,3 +1,3 @@\n keep\n old one\n-old two\n+new one\n"
            )
        );
        probe.update(|probe, _, cx| {
            probe
                .viewer
                .update(cx, |viewer, cx| viewer.copy_as(CopyKind::NewLines, cx));
        });
        assert_eq!(clipboard(&probe).as_deref(), Some("new one\n"));
    }
}
