use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    div, img, px, uniform_list, App, ClickEvent, ClipboardItem, Context, ElementId, Entity,
    EventEmitter, FocusHandle, ListSizingBehavior, ObjectFit, Render, ScrollStrategy, SharedString,
    UniformListScrollHandle, WeakEntity, Window,
};
use rgitui_diff::DiffSource;
use rgitui_git::{
    BranchInfo, ChangeSummary, CommitDiff, CommitInfo, FileChangeKind, FileDiff, FileStatus,
    RefLabel, Signature, WorkingTreeStatus,
};
use rgitui_i18n::{key, t, tp};
use rgitui_settings::SettingsState;
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    resize_handle, scrollable, AvatarCache, Button, ButtonSize, ButtonStyle, DiffStat, EmptyState,
    Icon, IconButton, IconName, IconSize, Label, LabelSize, Scrollbar, TextInput, TextInputEvent,
    Tooltip,
};

use crate::keymap;
use crate::markdown_view::{
    render_markdown_with, render_plain_text, GithubRepoRef, MarkdownFlavor, MarkdownOptions,
    MarkdownSelection,
};
use crate::CommandId;

/// Rows the changed-files list keeps when the header and commit message leave it
/// little room. Once it is this short the commit's details give way instead.
const FILE_LIST_MIN_VISIBLE_ROWS: f32 = 4.0;
const FILE_LIST_BOTTOM_PADDING: f32 = 8.0;
const FILE_LIST_SCROLLBAR_THRESHOLD: usize = FILE_LIST_MIN_VISIBLE_ROWS as usize;

/// Height the changed-files list would like: every row plus the bottom padding.
///
/// It is the most the list grows to. A longer list takes whatever is left
/// below the commit's details and ends exactly at the bottom of the panel,
/// virtualizing and scrolling internally.
fn file_list_content_height(row_count: usize, row_height: f32) -> f32 {
    row_count as f32 * row_height + FILE_LIST_BOTTOM_PADDING
}

/// Height below which the list stops shrinking. Lists with only a few rows never
/// grow a scrollbar, since their content height is already smaller.
fn file_list_min_height(row_count: usize, row_height: f32) -> f32 {
    file_list_content_height(row_count, row_height).min(FILE_LIST_MIN_VISIBLE_ROWS * row_height)
}

/// Height the commit's details keep on the shortest panel.
const METADATA_MIN_HEIGHT_REMS: f32 = 5.5;

/// The share of the panel the commit's details may take before they scroll.
///
/// Most of it when the commit changes no more files than the list keeps rows,
/// so a long message is not squeezed above a list of two files. Less when the
/// list has more to show than that, so neither crowds the other out.
fn metadata_max_share(file_count: usize) -> f32 {
    if file_count > FILE_LIST_SCROLLBAR_THRESHOLD {
        0.6
    } else {
        0.8
    }
}

/// The box the commit's details sit in: as tall as they need, up to their
/// share of the panel, or as tall as they were dragged to (`dragged`), and
/// never shorter than the author's name and date, which every commit fills,
/// however short the panel.
///
/// A dragged height still gives way when the panel is too short for it: the
/// file list keeps its rows as it does under the automatic split.
fn metadata_frame(file_count: usize, dragged: Option<gpui::Pixels>) -> gpui::Div {
    let frame = div()
        .v_flex()
        .w_full()
        .min_h(gpui::rems(METADATA_MIN_HEIGHT_REMS))
        .flex_shrink(1.);
    match dragged {
        Some(height) => frame.h(height),
        None => frame.max_h(gpui::relative(metadata_max_share(file_count))),
    }
}

/// The height the details may be dragged to in a column `column` tall: no
/// shorter than `floor`, their own minimum, and no taller than leaves
/// `below` under them for the files header and the rows the list keeps. The
/// floor wins in a column too short for both.
fn clamp_metadata_height(requested: f32, column: f32, floor: f32, below: f32) -> f32 {
    requested.min(column - below).max(floor)
}

/// Height of the changed-files header, at the default font size. Its floor is
/// `min_h_8`, and the drag keeps it in view.
const FILES_HEADER_HEIGHT_REMS: f32 = 2.0;

/// Drag payload of the handle between the commit's details and the
/// changed-files list; draws nothing.
#[derive(Clone)]
struct DetailSplitResize;

impl Render for DetailSplitResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The box the changed-files list sits in.
///
/// It starts from nothing and grows into the room left under the commit's
/// details, up to the height of its rows. Sized from its rows instead, a long
/// list would be by far the largest thing in the panel, and flex, which
/// shrinks children in proportion to their size, would take nearly all the
/// overflow out of the details: they would sit at their floor under any
/// commit that touches many files.
fn file_list_frame(row_count: usize, row_height: f32) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .w_full()
        .flex_grow(1.)
        .flex_shrink(1.)
        .flex_basis(px(0.))
        .min_h(px(file_list_min_height(row_count, row_height)))
        .max_h(px(file_list_content_height(row_count, row_height)))
}

/// Largest font size for the initials drawn in an avatar with no image.
const AVATAR_INITIALS_MAX_SIZE: f32 = 12.0;

/// Font size for the fallback initials in an avatar circle of `avatar_size`.
///
/// Scales with the circle so two bold capitals fit inside a small co-author
/// avatar, and caps at the old fixed size so larger avatars look unchanged.
fn avatar_initials_size(avatar_size: f32) -> f32 {
    (avatar_size * 0.6).min(AVATAR_INITIALS_MAX_SIZE)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum FileViewMode {
    #[default]
    Flat,
    Tree,
}

impl FileViewMode {
    fn toggled(self) -> Self {
        match self {
            Self::Flat => Self::Tree,
            Self::Tree => Self::Flat,
        }
    }

    fn toggle_icon(self) -> IconName {
        match self {
            Self::Flat => IconName::Folder,
            Self::Tree => IconName::File,
        }
    }

    fn toggle_tooltip(self) -> SharedString {
        match self {
            Self::Flat => t!("detail.switch_to_tree.tooltip"),
            Self::Tree => t!("detail.switch_to_flat.tooltip"),
        }
    }

    fn list_element_id(self) -> &'static str {
        match self {
            Self::Flat => "detail-files-filtered",
            Self::Tree => "detail-files-filtered-tree",
        }
    }
}

fn is_file_searching(file_search_active: bool, file_search_query: &Option<String>) -> bool {
    file_search_active || file_search_query.is_some()
}

fn can_toggle_file_view(file_count: usize, is_searching: bool) -> bool {
    file_count > 0 && !is_searching
}

fn file_view_toggle_tooltip(
    file_count: usize,
    is_searching: bool,
    file_view_mode: FileViewMode,
) -> SharedString {
    if file_count == 0 {
        t!("detail.no_files.tooltip")
    } else if is_searching {
        t!("detail.clear_search_to_switch.tooltip")
    } else {
        file_view_mode.toggle_tooltip()
    }
}

fn file_view_mode_after_toggle_request(
    file_view_mode: FileViewMode,
    file_count: usize,
    is_searching: bool,
) -> FileViewMode {
    if can_toggle_file_view(file_count, is_searching) {
        file_view_mode.toggled()
    } else {
        file_view_mode
    }
}

/// Refs shown on a commit before the rest are folded into a "+N more": about
/// two lines of chips, so a much-tagged commit still shows its message.
const MAX_REF_CHIPS: usize = 6;

/// How a row of a changed-files list looks: its size and its state colours,
/// copied into the closure that draws the rows in view.
#[derive(Clone, Copy)]
struct FileRowLook {
    height: gpui::Pixels,
    /// Between the panel's edge and what the row shows.
    inset: gpui::Pixels,
    selected: gpui::Hsla,
    hover: gpui::Hsla,
    active: gpui::Hsla,
    /// Zed's list model: a fill marks the selection, the focus ring says the
    /// keys go here, and a pressed row darkens — no accent bar.
    focus_ring: gpui::Hsla,
}

impl FileRowLook {
    /// The row itself, filled when `selected`.
    fn row(self, id: ElementId, selected: bool) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .h_flex()
            .w_full()
            .h(self.height)
            .px(self.inset)
            .gap_1p5()
            .flex_shrink_0()
            .border_1()
            .border_color(gpui::transparent_black())
            .when(selected, |el| {
                el.bg(self.selected).border_color(self.focus_ring)
            })
            .when(!selected, |el| el.hover(move |s| s.bg(self.hover)))
            .active(move |s| s.bg(self.active))
            .cursor_pointer()
    }

    /// A changed file: its icon, `label`, the directory it is in where the
    /// list does not say it otherwise, and its line counts.
    fn file(
        self,
        id: ElementId,
        file: &CachedFlatRow,
        label: SharedString,
        dir: Option<SharedString>,
        selected: bool,
    ) -> gpui::Stateful<gpui::Div> {
        self.row(id, selected)
            .tooltip(Tooltip::text(file.full_path.clone()))
            .child(
                Icon::new(file.icon_name)
                    .size(IconSize::XSmall)
                    .color(file.icon_color),
            )
            // The name comes first and is cut only once it alone is too long,
            // in the middle, since names that start alike differ at the end.
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .max_w_full()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_middle()
                            .text_xs()
                            .child(label),
                    )
                    .when_some(dir.filter(|dir| !dir.is_empty()), |el, dir| {
                        el.child(
                            div().flex_1().min_w_0().child(
                                Label::new(dir)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                        )
                    }),
            )
            // None are known for a pending change unless the setting asks for
            // them, and a binary file has none.
            .when(file.additions + file.deletions > 0, |el| {
                el.child(line_counts(file.additions, file.deletions))
            })
    }
}

/// A file's added and removed line counts. The proportion bar is drawn once,
/// in the list's header, rather than on every row.
fn line_counts(additions: usize, deletions: usize) -> gpui::Div {
    div()
        .h_flex()
        .flex_none()
        .gap_1()
        .child(
            Label::new(SharedString::from(format!("+{additions}")))
                .size(LabelSize::XSmall)
                .color(Color::Added),
        )
        .child(
            Label::new(SharedString::from(format!("-{deletions}")))
                .size(LabelSize::XSmall)
                .color(Color::Deleted),
        )
}

/// How far the selected commit's changed files have got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FilesState {
    /// The files are shown, or there is no commit.
    Ready,
    /// The commit's details are shown and its diff is still being computed.
    Loading,
    /// Computing the diff failed, with git's error.
    Failed(SharedString),
}

/// Placeholder rows drawn where the changed files will appear.
const SKELETON_ROWS: usize = 4;

/// A commit's date and time in the user's own time zone, or `None` for a
/// timestamp chrono cannot represent.
fn format_absolute_date(timestamp: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(timestamp, 0).map(|dt| {
        dt.with_timezone(&chrono::Local)
            .format("%b %-d, %Y %H:%M")
            .to_string()
    })
}

#[derive(Debug, Clone)]
pub enum DetailPanelEvent {
    /// A file in the changed-files list was picked. Carries the provenance of
    /// the content so the diff viewer never has to infer it — the panel only
    /// lists a commit's or a stash's files here; those of the working tree go
    /// through [`Self::WorkingFileSelected`].
    FileSelected(Arc<FileDiff>, String, DiffSource),
    CherryPick(String),
    /// A changed file of the checkout whose pending changes are shown was
    /// picked.
    WorkingFileSelected {
        path: String,
        staged: bool,
    },
    /// Go to another commit: a parent of the one shown.
    ShowCommit(git2::Oid),
    NavigatePrevCommit,
    NavigateNextCommit,
    /// Loading this commit's changed files failed and the user asked to try
    /// again.
    RetryLoad(git2::Oid),
    /// The split between the commit's details and the changed-files list was
    /// dragged to this height, or put back to the automatic split (`None`).
    MetadataHeightChanged(Option<f32>),
}

fn file_change_icon(kind: FileChangeKind) -> IconName {
    match kind {
        FileChangeKind::Added => IconName::FileAdded,
        FileChangeKind::Modified => IconName::FileModified,
        FileChangeKind::Deleted => IconName::FileDeleted,
        FileChangeKind::Renamed => IconName::FileRenamed,
        FileChangeKind::Copied => IconName::FileRenamed,
        FileChangeKind::TypeChange => IconName::FileModified,
        FileChangeKind::Untracked => IconName::FileAdded,
        FileChangeKind::Conflicted => IconName::FileConflict,
    }
}

fn file_change_color(kind: FileChangeKind) -> Color {
    match kind {
        FileChangeKind::Added => Color::Added,
        FileChangeKind::Modified => Color::Modified,
        FileChangeKind::Deleted => Color::Deleted,
        FileChangeKind::Renamed => Color::Renamed,
        FileChangeKind::Copied => Color::Info,
        FileChangeKind::TypeChange => Color::Warning,
        FileChangeKind::Untracked => Color::Untracked,
        FileChangeKind::Conflicted => Color::Conflict,
    }
}

struct CachedFileDiffTree {
    /// Rows for flat view: one per file, in diff order (the search-relevance
    /// ordering is applied later by `filtered_files`). Held behind an `Arc` so
    /// the virtualized list closure can take a cheap `'static` handle and clone
    /// only the rows in the visible window.
    flat_rows: Arc<Vec<CachedFlatRow>>,
    /// Rows for tree view: directory and file nodes flattened depth-first, with
    /// single-child directory chains compacted (e.g. `crates/foo/src`). Shared
    /// via `Arc` for the same reason as `flat_rows`.
    tree_rows: Arc<Vec<CachedTreeRow>>,
}

#[derive(Clone)]
struct CachedFlatRow {
    file_index: usize,
    file_name: SharedString,
    dir_path: SharedString,
    /// The whole path, for the row's tooltip.
    full_path: SharedString,
    additions: usize,
    deletions: usize,
    icon_name: IconName,
    icon_color: Color,
}

impl CachedFlatRow {
    /// The row for the file at `path`, moved there from `old_path` if it was
    /// renamed or copied: it then reads "old → new" in whichever part of its
    /// path changed.
    fn new(
        file_index: usize,
        path: &Path,
        old_path: Option<&Path>,
        kind: FileChangeKind,
        (additions, deletions): (usize, usize),
    ) -> Self {
        let name = |path: &Path| match path.file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            None => path.display().to_string(),
        };
        let dir = |path: &Path| {
            path.parent()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default()
        };
        let moved = |part: &dyn Fn(&Path) -> String| -> SharedString {
            let new = part(path);
            match old_path.map(part) {
                Some(old) if old != new => {
                    // The repository root reads as `.`.
                    let shown = |part: String| if part.is_empty() { ".".into() } else { part };
                    format!("{} → {}", shown(old), shown(new)).into()
                }
                _ => new.into(),
            }
        };
        Self {
            file_index,
            file_name: moved(&name),
            dir_path: moved(&dir),
            full_path: moved(&|path| path.display().to_string()),
            additions,
            deletions,
            icon_name: file_change_icon(kind),
            icon_color: file_change_color(kind),
        }
    }
}

#[derive(Clone)]
enum CachedTreeRowKind {
    /// A directory node. `key` is its full path, used as the collapse identity.
    Dir {
        key: SharedString,
    },
    File(CachedFlatRow),
}

#[derive(Clone)]
struct CachedTreeRow {
    depth: usize,
    /// Directory name (possibly compacted, e.g. `foo/bar`) or file basename.
    label: SharedString,
    kind: CachedTreeRowKind,
}

/// Intermediate nested structure used to build [`CachedTreeRow`]s. `BTreeMap`
/// keeps directories in stable alphabetical order.
#[derive(Default)]
struct TreeBuilder {
    dirs: std::collections::BTreeMap<String, TreeBuilder>,
    file_indices: Vec<usize>,
}

/// Flatten the nested builder depth-first into ordered rows: directories first
/// (alphabetical), then files (alphabetical), at each level. Single-child
/// directory chains are compacted into one node so deep crate layouts read as
/// `crates/foo/src` rather than three nested rows. The root builder is virtual —
/// its children are emitted at `depth`, no row is emitted for the root itself.
fn flatten_tree(
    builder: &TreeBuilder,
    path_prefix: &str,
    depth: usize,
    files: &[Arc<FileDiff>],
    flat_rows: &[CachedFlatRow],
    out: &mut Vec<CachedTreeRow>,
) {
    for (name, child) in &builder.dirs {
        let mut label = name.clone();
        let mut full = if path_prefix.is_empty() {
            name.clone()
        } else {
            format!("{path_prefix}/{name}")
        };
        // Compact single-child directory chains: keep descending while a dir has
        // no files of its own and exactly one subdirectory.
        let mut node = child;
        while node.file_indices.is_empty() && node.dirs.len() == 1 {
            let (child_name, grandchild) = node.dirs.iter().next().unwrap();
            label = format!("{label}/{child_name}");
            full = format!("{full}/{child_name}");
            node = grandchild;
        }
        out.push(CachedTreeRow {
            depth,
            label: label.into(),
            kind: CachedTreeRowKind::Dir {
                key: full.clone().into(),
            },
        });
        flatten_tree(node, &full, depth + 1, files, flat_rows, out);
    }

    let mut file_indices = builder.file_indices.clone();
    file_indices.sort_by(|&a, &b| files[a].path.file_name().cmp(&files[b].path.file_name()));
    for fi in file_indices {
        let fr = &flat_rows[fi];
        out.push(CachedTreeRow {
            depth,
            label: fr.file_name.clone(),
            kind: CachedTreeRowKind::File(fr.clone()),
        });
    }
}

/// Indices of `rows` visible given the set of collapsed directory keys. A
/// collapsed directory hides every row deeper than it until the next row at or
/// above its depth; a single threshold suffices because an outer collapse
/// already hides any nested collapses.
fn visible_tree_row_indices(rows: &[CachedTreeRow], collapsed: &HashSet<String>) -> Vec<usize> {
    let mut out = Vec::new();
    let mut hide_below: Option<usize> = None;
    for (i, row) in rows.iter().enumerate() {
        if let Some(d) = hide_below {
            if row.depth > d {
                continue;
            }
            hide_below = None;
        }
        out.push(i);
        if let CachedTreeRowKind::Dir { key } = &row.kind {
            if collapsed.contains(key.as_ref()) {
                hide_below = Some(row.depth);
            }
        }
    }
    out
}

/// Indices of `rows` to show when filtering by search: every file whose index is
/// in `matches`, plus the ancestor directories on the path to it. Collapse state
/// is ignored so matches are always revealed.
fn searched_tree_row_indices(rows: &[CachedTreeRow], matches: &HashSet<usize>) -> Vec<usize> {
    let mut keep = vec![false; rows.len()];
    let mut ancestors: Vec<usize> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        while let Some(&a) = ancestors.last() {
            if rows[a].depth >= row.depth {
                ancestors.pop();
            } else {
                break;
            }
        }
        match &row.kind {
            CachedTreeRowKind::Dir { .. } => ancestors.push(i),
            CachedTreeRowKind::File(f) => {
                if matches.contains(&f.file_index) {
                    keep[i] = true;
                    for &a in &ancestors {
                        keep[a] = true;
                    }
                }
            }
        }
    }
    (0..rows.len()).filter(|&i| keep[i]).collect()
}

fn build_cached_file_tree(files: &[Arc<FileDiff>]) -> CachedFileDiffTree {
    let flat_rows: Vec<CachedFlatRow> = files
        .iter()
        .enumerate()
        .map(|(i, file)| {
            CachedFlatRow::new(
                i,
                &file.path,
                file.old_path.as_deref(),
                file.kind,
                (file.additions, file.deletions),
            )
        })
        .collect();

    // Build the directory tree from file paths. Git diff paths are always
    // '/'-separated, so split on '/' rather than the platform separator.
    let mut root = TreeBuilder::default();
    for (i, file) in files.iter().enumerate() {
        let path_str = file.path.display().to_string();
        let segments: Vec<&str> = path_str.split('/').filter(|s| !s.is_empty()).collect();
        let Some((_file_name, dirs)) = segments.split_last() else {
            continue;
        };
        let mut node = &mut root;
        for dir in dirs {
            node = node.dirs.entry((*dir).to_string()).or_default();
        }
        node.file_indices.push(i);
    }
    let mut tree_rows = Vec::new();
    flatten_tree(&root, "", 0, files, &flat_rows, &mut tree_rows);

    CachedFileDiffTree {
        flat_rows: Arc::new(flat_rows),
        tree_rows: Arc::new(tree_rows),
    }
}

/// Result of applying the file-search filter to a commit's changed files.
///
/// The no-query case is represented without allocating a per-frame mapping: it is
/// the identity over `0..count` in diff order. Only an active query materialises a
/// relevance-ordered list of matching file indices.
enum FilteredFiles {
    /// No active query — all `count` files, in diff order.
    All { count: usize },
    /// Search results: matching file indices ordered by relevance (best first).
    Matched(Vec<usize>),
}

impl FilteredFiles {
    fn len(&self) -> usize {
        match self {
            Self::All { count } => *count,
            Self::Matched(indices) => indices.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The set of matching file indices, used to filter the tree view.
    fn matched_set(&self) -> HashSet<usize> {
        match self {
            Self::All { count } => (0..*count).collect(),
            Self::Matched(indices) => indices.iter().copied().collect(),
        }
    }
}

/// The groups a checkout's changed files are listed in, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangeGroup {
    Conflicts,
    Staged,
    Unstaged,
}

impl ChangeGroup {
    fn label(self) -> SharedString {
        match self {
            Self::Conflicts => t!("detail.working_tree.conflicts"),
            Self::Staged => t!("sidebar.staged"),
            Self::Unstaged => t!("sidebar.unstaged"),
        }
    }
}

/// A row of the pending changes: the name of a group, or a file in it.
#[derive(Clone)]
enum WorkingRow {
    Group(ChangeGroup, usize),
    File {
        path: String,
        staged: bool,
        file: CachedFlatRow,
    },
}

/// The pending changes of a checkout, which the panel shows while its row is
/// selected in the graph or the diff shows one of its files.
struct WorkingTree {
    path: PathBuf,
    /// What `rows` was built from.
    status: Arc<WorkingTreeStatus>,
    rows: Arc<Vec<WorkingRow>>,
    summary: ChangeSummary,
    /// The file the diff shows, by path and side.
    selected: Option<(String, bool)>,
}

impl WorkingTree {
    fn new(path: &Path, status: Arc<WorkingTreeStatus>, selected: Option<(String, bool)>) -> Self {
        Self {
            path: path.to_path_buf(),
            rows: Arc::new(working_rows(&status)),
            summary: status.summary(),
            status,
            selected,
        }
    }

    /// The row of the file the diff shows.
    fn selected_row(&self) -> Option<usize> {
        self.rows.iter().position(|row| match row {
            WorkingRow::File { path, staged, .. } => self.is_selected(path, *staged),
            WorkingRow::Group(..) => false,
        })
    }

    /// The files in display order.
    fn files(&self) -> impl Iterator<Item = (&String, bool)> {
        self.rows.iter().filter_map(|row| match row {
            WorkingRow::File { path, staged, .. } => Some((path, *staged)),
            WorkingRow::Group(..) => None,
        })
    }

    fn is_selected(&self, path: &str, staged: bool) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|selected| selected.0 == path && selected.1 == staged)
    }
}

/// The rows for `status`: conflicts first, since nothing can be committed
/// until they are gone.
fn working_rows(status: &WorkingTreeStatus) -> Vec<WorkingRow> {
    let (conflicts, unstaged): (Vec<&FileStatus>, Vec<&FileStatus>) = status
        .unstaged
        .iter()
        .partition(|file| file.kind == FileChangeKind::Conflicted);
    let mut rows = Vec::new();
    for (group, files) in [
        (ChangeGroup::Conflicts, conflicts),
        (ChangeGroup::Staged, status.staged.iter().collect()),
        (ChangeGroup::Unstaged, unstaged),
    ] {
        if files.is_empty() {
            continue;
        }
        rows.push(WorkingRow::Group(group, files.len()));
        rows.extend(files.into_iter().map(|file| WorkingRow::File {
            path: file.path.display().to_string(),
            staged: group == ChangeGroup::Staged,
            file: CachedFlatRow::new(
                0,
                &file.path,
                file.old_path.as_deref(),
                file.kind,
                (file.additions, file.deletions),
            ),
        }));
    }
    rows
}

pub struct DetailPanel {
    commit: Option<CommitInfo>,
    working_tree: Option<WorkingTree>,
    working_scroll: UniformListScrollHandle,
    /// The GitHub repository `#123` in a message belongs to.
    github: Option<GithubRepoRef>,
    /// The lists of refs, by the id of their chips, whose chips past
    /// [`MAX_REF_CHIPS`] are shown too.
    unfolded_refs: HashSet<&'static str>,
    commit_diff: Option<Arc<CommitDiff>>,
    files_state: FilesState,
    /// Provenance of `commit_diff`'s files — a commit or a stash. Set alongside
    /// the diff so file selections can report it without guessing.
    diff_source: Option<DiffSource>,
    cached_file_tree: Option<CachedFileDiffTree>,
    /// Collapse-filtered tree indices for the common no-search render path.
    /// Recomputed only when the commit or collapse state changes.
    visible_tree_rows: Arc<Vec<usize>>,
    selected_file_index: Option<usize>,
    focus_handle: FocusHandle,
    copied_field: Option<(&'static str, Instant)>,
    /// The changed-files filter field. Owns the text, the cursor and the
    /// selection, so the panel's own key handling never has to ask whether the
    /// user is typing.
    file_search_editor: Entity<TextInput>,
    /// Mirror of the filter field's text, kept in sync by its `Changed` event so
    /// the pure filtering helpers can stay `cx`-free.
    file_search_query: Option<String>,
    file_search_active: bool,
    file_view_mode: FileViewMode,
    collapsed_dirs: HashSet<String>,
    file_scroll: UniformListScrollHandle,
    contained_in: Vec<BranchInfo>,
    contained_in_loading: bool,
    /// Selection over the commit's subject and body.
    message_selection: MarkdownSelection,
    /// The panel itself has keyboard focus this frame, so the selected file
    /// row shows the focus ring.
    list_focused: bool,
    /// The height the commit's details were dragged to above the file list,
    /// in logical pixels; `None` for the automatic split.
    metadata_height: Option<f32>,
    /// What the details must leave below them when dragged, from the last
    /// frame: the files header and the rows the list keeps.
    split_reserve_below: f32,
}

impl EventEmitter<DetailPanelEvent> for DetailPanel {}

impl DetailPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let file_search_editor = cx.new(|cx| {
            let mut input = TextInput::new(cx);
            input.set_placeholder_message(key!("detail.filter_files.placeholder"));
            input.set_compact(true);
            input
        });
        cx.subscribe(
            &file_search_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| {
                if let TextInputEvent::Changed(text) = event {
                    this.file_search_query = (!text.is_empty()).then(|| text.clone());
                    cx.notify();
                }
            },
        )
        .detach();

        Self {
            commit: None,
            working_tree: None,
            working_scroll: UniformListScrollHandle::new(),
            github: None,
            unfolded_refs: HashSet::new(),
            commit_diff: None,
            files_state: FilesState::Ready,
            diff_source: None,
            cached_file_tree: None,
            visible_tree_rows: Arc::new(Vec::new()),
            selected_file_index: None,
            focus_handle: cx.focus_handle(),
            copied_field: None,
            file_search_editor,
            file_search_query: None,
            file_search_active: false,
            file_view_mode: FileViewMode::default(),
            collapsed_dirs: HashSet::new(),
            file_scroll: UniformListScrollHandle::new(),
            contained_in: Vec::new(),
            contained_in_loading: false,
            message_selection: MarkdownSelection::new(cx),
            list_focused: false,
            metadata_height: None,
            split_reserve_below: 0.0,
        }
    }

    /// Show the commit's details at `height` above the file list, or split
    /// them automatically with `None`. The workspace keeps every tab's panel
    /// at the same split.
    pub fn set_metadata_height(&mut self, height: Option<f32>, cx: &mut Context<Self>) {
        if self.metadata_height != height {
            self.metadata_height = height;
            cx.notify();
        }
    }

    fn drag_metadata_height(&mut self, height: Option<f32>, cx: &mut Context<Self>) {
        if self.metadata_height != height {
            self.metadata_height = height;
            cx.emit(DetailPanelEvent::MetadataHeightChanged(height));
            cx.notify();
        }
    }

    fn mark_copied(&mut self, field: &'static str, cx: &mut Context<Self>) {
        self.copied_field = Some((field, Instant::now()));
        cx.notify();
        cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                this.update(cx, |this, cx| {
                    if let Some((f, t)) = this.copied_field {
                        if f == field && t.elapsed() >= Duration::from_millis(1400) {
                            this.copied_field = None;
                            cx.notify();
                        }
                    }
                })
                .ok();
            },
        )
        .detach();
    }

    fn is_copied(&self, field: &'static str) -> bool {
        self.copied_field
            .is_some_and(|(f, t)| f == field && t.elapsed() < Duration::from_millis(1500))
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    pub fn commit(&self) -> Option<&CommitInfo> {
        self.commit.as_ref()
    }

    fn file_count(&self) -> usize {
        self.commit_diff
            .as_ref()
            .map(|d| d.files.len())
            .unwrap_or(0)
    }

    /// Runs a keyboard command scoped to `DetailPanel` or to the shared `List`
    /// group.
    ///
    /// There is no "am I typing?" branch: the filter field is a real
    /// [`TextInput`], so the `!TextInput` half of the bare-letter contexts keeps
    /// `v`, `[`, `]` and `/` out of the way while it has focus, and the arrow
    /// keys keep working because they are not scoped that way.
    fn dispatch_command(&mut self, cmd: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        let file_count = self.file_count();

        match cmd {
            // Commit navigation works regardless of file count.
            CommandId::PrevCommitDetails => {
                if self.commit.is_some() {
                    cx.emit(DetailPanelEvent::NavigatePrevCommit);
                }
            }
            CommandId::NextCommitDetails => {
                if self.commit.is_some() {
                    cx.emit(DetailPanelEvent::NavigateNextCommit);
                }
            }
            CommandId::FileSearch => {
                self.file_search_active = true;
                self.file_search_editor
                    .update(cx, |editor, cx| editor.focus(window, cx));
                cx.notify();
            }
            CommandId::Cancel => self.clear_file_search(cx),
            CommandId::SelectNext
            | CommandId::SelectPrev
            | CommandId::SelectFirst
            | CommandId::SelectLast
                if self.working_tree.is_some() =>
            {
                self.select_working_file(cmd, cx)
            }
            _ if file_count == 0 => {}
            CommandId::SelectNext => self.select_file(
                match self.selected_file_index {
                    Some(i) if i + 1 < file_count => Some(i + 1),
                    None => Some(0),
                    other => other,
                },
                cx,
            ),
            CommandId::SelectPrev => self.select_file(
                match self.selected_file_index {
                    Some(i) if i > 0 => Some(i - 1),
                    None => Some(0),
                    other => other,
                },
                cx,
            ),
            CommandId::SelectFirst => self.select_file(Some(0), cx),
            CommandId::SelectLast => self.select_file(Some(file_count - 1), cx),
            CommandId::ToggleFileTree => self.request_file_view_mode_toggle(cx),
            // A command this view does not own falls through to the next handler
            // out, and finally to the focused text field.
            _ => cx.propagate(),
        }
    }

    /// Moves the selection through the pending changes.
    fn select_working_file(&mut self, cmd: CommandId, cx: &mut Context<Self>) {
        let Some(tree) = &self.working_tree else {
            return;
        };
        let files: Vec<(&String, bool)> = tree.files().collect();
        let Some(last) = files.len().checked_sub(1) else {
            return;
        };
        let current = files
            .iter()
            .position(|(path, staged)| tree.is_selected(path, *staged));
        let next = match (cmd, current) {
            (CommandId::SelectLast, _) => last,
            (CommandId::SelectNext, Some(current)) => (current + 1).min(last),
            (CommandId::SelectPrev, Some(current)) => current.saturating_sub(1),
            _ => 0,
        };
        if current == Some(next) {
            return;
        }
        let (path, staged) = (files[next].0.clone(), files[next].1);
        cx.emit(DetailPanelEvent::WorkingFileSelected { path, staged });
    }

    /// Moves the changed-files selection, emitting only on an actual change.
    fn select_file(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        if index == self.selected_file_index {
            return;
        }
        self.selected_file_index = index;
        self.emit_file_selected(cx);
        cx.notify();
    }

    /// Mark file `index` as the one open in the diff pane, which shows it
    /// already.
    pub(crate) fn mark_file(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected_file_index = Some(index);
        cx.notify();
    }

    /// Closes the changed-files filter and clears its query.
    fn clear_file_search(&mut self, cx: &mut Context<Self>) {
        if self.file_search_query.is_none() && !self.file_search_active {
            return;
        }
        self.file_search_query = None;
        self.file_search_active = false;
        self.file_search_editor
            .update(cx, |editor, cx| editor.clear(cx));
        cx.notify();
    }

    fn request_file_view_mode_toggle(&mut self, cx: &mut Context<Self>) {
        let is_searching = is_file_searching(self.file_search_active, &self.file_search_query);
        let next_mode = file_view_mode_after_toggle_request(
            self.file_view_mode,
            self.file_count(),
            is_searching,
        );
        if next_mode != self.file_view_mode {
            self.file_view_mode = next_mode;
            cx.notify();
        }
    }

    /// Toggle a directory node's collapsed state in the tree view.
    fn toggle_dir_collapsed(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.collapsed_dirs.remove(&key) {
            self.collapsed_dirs.insert(key);
        }
        self.rebuild_visible_tree_rows();
        cx.notify();
    }

    fn rebuild_visible_tree_rows(&mut self) {
        self.visible_tree_rows = Arc::new(
            self.cached_file_tree
                .as_ref()
                .map(|cached| visible_tree_row_indices(&cached.tree_rows, &self.collapsed_dirs))
                .unwrap_or_default(),
        );
    }

    fn emit_file_selected(&self, cx: &mut Context<Self>) {
        if let (Some(idx), Some(diff), Some(source)) = (
            self.selected_file_index,
            &self.commit_diff,
            &self.diff_source,
        ) {
            if let Some(file) = diff.files.get(idx) {
                cx.emit(DetailPanelEvent::FileSelected(
                    file.clone(),
                    file.path.to_string_lossy().to_string(),
                    source.clone(),
                ));
            }
        }
    }

    pub fn set_commit(&mut self, commit: CommitInfo, diff: CommitDiff, cx: &mut Context<Self>) {
        self.set_commit_arc(commit, Arc::new(diff), cx);
    }

    /// Show a stash entry's file list. Identical to [`Self::set_commit`] except
    /// that selected files report `Stash` provenance, so the diff viewer labels
    /// them "Stashed" rather than "Committed".
    pub fn set_stash(&mut self, stash: CommitInfo, diff: CommitDiff, cx: &mut Context<Self>) {
        let source = DiffSource::Stash(stash.oid.to_string());
        self.set_history_arc(stash, Arc::new(diff), source, cx);
    }

    /// Show a review's file list: what a worktree or branch changed since it
    /// forked from its base. `title` carries the sentence saying what is
    /// compared, as its summary; selected files report `source`.
    pub(crate) fn set_review(
        &mut self,
        title: CommitInfo,
        diff: CommitDiff,
        source: DiffSource,
        cx: &mut Context<Self>,
    ) {
        self.set_history_arc(title, Arc::new(diff), source, cx);
    }

    /// Swap in `diff` — the same change read again under other diff options —
    /// for the file list of `oid`, keeping the selection and the scroll. Does
    /// nothing when the panel shows another commit.
    pub(crate) fn replace_diff(
        &mut self,
        oid: git2::Oid,
        diff: Arc<CommitDiff>,
        cx: &mut Context<Self>,
    ) {
        if self.commit.as_ref().map(|commit| commit.oid) != Some(oid) {
            return;
        }
        self.swap_diff(diff, cx);
    }

    /// Swap in `diff` — the same review read again under other diff options —
    /// for the file list of the review `source` names. Does nothing when the
    /// panel has moved on to something else.
    pub(crate) fn replace_review_diff(
        &mut self,
        source: &DiffSource,
        diff: Arc<CommitDiff>,
        cx: &mut Context<Self>,
    ) {
        if self.diff_source.as_ref() != Some(source) {
            return;
        }
        self.swap_diff(diff, cx);
    }

    /// Show `diff` in place of the file list on screen, keeping the selection
    /// and the scroll.
    fn swap_diff(&mut self, diff: Arc<CommitDiff>, cx: &mut Context<Self>) {
        if self
            .selected_file_index
            .is_some_and(|index| index >= diff.files.len())
        {
            self.selected_file_index = None;
        }
        self.cached_file_tree = Some(build_cached_file_tree(&diff.files));
        self.commit_diff = Some(diff);
        self.rebuild_visible_tree_rows();
        cx.notify();
    }

    pub(crate) fn set_commit_arc(
        &mut self,
        commit: CommitInfo,
        diff: Arc<CommitDiff>,
        cx: &mut Context<Self>,
    ) {
        let source = DiffSource::Commit(commit.oid.to_string());
        self.set_history_arc(commit, diff, source, cx);
    }

    fn set_history_arc(
        &mut self,
        commit: CommitInfo,
        diff: Arc<CommitDiff>,
        source: DiffSource,
        cx: &mut Context<Self>,
    ) {
        log::debug!(
            "DetailPanel::set_commit: oid={} files={}",
            commit.short_id,
            diff.files.len()
        );
        let tree_started = Instant::now();
        let cached_file_tree = build_cached_file_tree(&diff.files);
        let tree_elapsed = tree_started.elapsed();
        if tree_elapsed >= Duration::from_millis(8) {
            log::debug!(
                "DetailPanel file-tree preparation took {:?} for {} files ({} tree rows)",
                tree_elapsed,
                diff.files.len(),
                cached_file_tree.tree_rows.len()
            );
        }
        self.cached_file_tree = Some(cached_file_tree);
        if self.commit.as_ref().map(|current| current.oid) != Some(commit.oid) {
            self.message_selection.clear();
            self.unfolded_refs.clear();
        }
        self.commit = Some(commit);
        self.working_tree = None;
        // The diff opens on the first file.
        self.selected_file_index = (!diff.files.is_empty()).then_some(0);
        self.commit_diff = Some(diff);
        self.files_state = FilesState::Ready;
        self.diff_source = Some(source);
        self.file_search_query = None;
        self.file_search_active = false;
        self.collapsed_dirs.clear();
        self.file_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.rebuild_visible_tree_rows();
        self.contained_in.clear();
        self.contained_in_loading = false;
        cx.notify();
    }

    /// Shows `commit`'s author, date and message straight away, with
    /// placeholder rows where its changed files will go once its diff is
    /// computed.
    pub(crate) fn show_commit_loading(&mut self, commit: CommitInfo, cx: &mut Context<Self>) {
        if self.commit.as_ref().map(|current| current.oid) != Some(commit.oid) {
            self.message_selection.clear();
            self.unfolded_refs.clear();
        }
        self.diff_source = Some(DiffSource::Commit(commit.oid.to_string()));
        self.commit = Some(commit);
        self.working_tree = None;
        self.commit_diff = None;
        self.files_state = FilesState::Loading;
        self.cached_file_tree = None;
        self.visible_tree_rows = Arc::new(Vec::new());
        self.selected_file_index = None;
        self.file_search_query = None;
        self.file_search_active = false;
        self.collapsed_dirs.clear();
        self.contained_in.clear();
        self.contained_in_loading = false;
        cx.notify();
    }

    /// Reports that the changed files of commit `oid` could not be loaded,
    /// if that commit is still the one shown.
    pub(crate) fn show_commit_failed(
        &mut self,
        oid: git2::Oid,
        error: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        if self.commit.as_ref().map(|commit| commit.oid) == Some(oid) && self.commit_diff.is_none()
        {
            self.files_state = FilesState::Failed(error.into());
            cx.notify();
        }
    }

    /// Adds what is only known once the commit has been read in full: whether
    /// it is signed, and who co-authored it.
    pub(crate) fn update_commit_details(
        &mut self,
        oid: git2::Oid,
        is_signed: bool,
        co_authors: Vec<Signature>,
        cx: &mut Context<Self>,
    ) {
        if let Some(commit) = self.commit.as_mut().filter(|commit| commit.oid == oid) {
            commit.is_signed = is_signed;
            commit.co_authors = co_authors;
            cx.notify();
        }
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        log::debug!("DetailPanel::clear");
        self.message_selection.clear();
        self.commit = None;
        self.working_tree = None;
        self.commit_diff = None;
        self.files_state = FilesState::Ready;
        self.diff_source = None;
        self.cached_file_tree = None;
        self.visible_tree_rows = Arc::new(Vec::new());
        self.selected_file_index = None;
        self.file_search_query = None;
        self.file_search_active = false;
        self.collapsed_dirs.clear();
        self.contained_in.clear();
        self.contained_in_loading = false;
        cx.notify();
    }

    /// Shows the pending changes of the worktree at `path`, marking the file
    /// the diff shows (`selected`, by path and whether its staged side). An
    /// unknown status leaves the panel empty.
    pub fn show_working_tree(
        &mut self,
        path: &Path,
        worktrees: &[rgitui_git::WorktreeInfo],
        selected: Option<(String, bool)>,
        cx: &mut Context<Self>,
    ) {
        let status = worktrees
            .iter()
            .find(|worktree| worktree.path == path)
            .and_then(|worktree| worktree.status.as_ref());
        let (same_tree, same_file) = match &self.working_tree {
            Some(tree) if tree.path == path => (true, tree.selected == selected),
            _ => (false, false),
        };
        match (&mut self.working_tree, status) {
            // The rows of a large change set are not built again per file
            // looked at.
            (Some(tree), Some(status)) if same_tree && Arc::ptr_eq(status, &tree.status) => {
                tree.selected = selected;
            }
            _ => {
                self.clear(cx);
                self.working_tree =
                    status.map(|status| WorkingTree::new(path, status.clone(), selected));
            }
        }
        if !same_tree {
            self.working_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        if !same_file {
            if let Some(row) = self
                .working_tree
                .as_ref()
                .and_then(WorkingTree::selected_row)
            {
                self.working_scroll
                    .scroll_to_item(row, ScrollStrategy::Nearest);
            }
        }
        cx.notify();
    }

    /// Keeps the pending changes shown in step with a refresh.
    pub fn refresh_working_tree(
        &mut self,
        worktrees: &[rgitui_git::WorktreeInfo],
        cx: &mut Context<Self>,
    ) {
        if let Some(tree) = &self.working_tree {
            let (path, selected) = (tree.path.clone(), tree.selected.clone());
            self.show_working_tree(&path, worktrees, selected, cx);
        }
    }

    /// Unmarks the file of the pending changes the diff no longer shows.
    pub fn clear_working_file(&mut self, cx: &mut Context<Self>) {
        if let Some(tree) = &mut self.working_tree {
            tree.selected = None;
            cx.notify();
        }
    }

    /// The first file of the pending changes shown, by path and whether it is
    /// its staged side.
    pub fn first_working_file(&self) -> Option<(String, bool)> {
        let (path, staged) = self.working_tree.as_ref()?.files().next()?;
        Some((path.clone(), staged))
    }

    /// Takes the refs of the commit shown from a refreshed history: a
    /// checkout, a commit or a fetch moves them.
    pub fn refresh_refs(&mut self, commits: &[CommitInfo], cx: &mut Context<Self>) {
        // A review is headed by the commit it ends at, not about it.
        if !matches!(self.diff_source, Some(DiffSource::Commit(_))) {
            return;
        }
        let Some(shown) = &mut self.commit else {
            return;
        };
        let current = commits.iter().find(|commit| commit.oid == shown.oid);
        if let Some(current) = current.filter(|current| current.refs != shown.refs) {
            shown.refs = current.refs.clone();
            cx.notify();
        }
    }

    /// Names the GitHub repository that `#123` in a commit message links to.
    pub fn set_github_repo(&mut self, github: Option<GithubRepoRef>, cx: &mut Context<Self>) {
        if self.github != github {
            self.github = github;
            cx.notify();
        }
    }

    pub fn set_contained_in(&mut self, branches: Vec<BranchInfo>, cx: &mut Context<Self>) {
        self.contained_in = branches;
        self.contained_in_loading = false;
        cx.notify();
    }

    pub fn set_contained_in_loading(&mut self, cx: &mut Context<Self>) {
        self.contained_in_loading = true;
        cx.notify();
    }

    /// File indices to display, after applying the search filter.
    ///
    /// With no active query this is the identity over all files (in diff order)
    /// and allocates nothing. With a query, matching files are scored with
    /// `fuzzy_score` and returned ordered by relevance (best match first).
    fn filtered_files(&self) -> FilteredFiles {
        let query = match &self.file_search_query {
            Some(q) if !q.is_empty() => q,
            _ => {
                return FilteredFiles::All {
                    count: self.file_count(),
                }
            }
        };
        let Some(diff) = &self.commit_diff else {
            return FilteredFiles::Matched(Vec::new());
        };
        let mut scored: Vec<(usize, usize)> = diff
            .files
            .iter()
            .enumerate()
            .filter_map(|(i, file)| {
                let path = file.path.to_string_lossy();
                rgitui_ui::fuzzy_score(query, &path).map(|score| (score, i))
            })
            .collect();
        // Sort by score descending — higher score = better (earlier char match)
        scored.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        FilteredFiles::Matched(scored.into_iter().map(|(_, i)| i).collect())
    }

    fn render_section_header(&self, label: SharedString) -> impl IntoElement {
        Label::new(label)
            .size(LabelSize::XSmall)
            .color(Color::Muted)
    }

    fn render_co_authors(
        &self,
        co_authors: &[Signature],
        colors: &rgitui_theme::ThemeColors,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let avatar_bg = colors.element_background;
        let avatar_text_color = colors.text_muted;

        let mut section = div()
            .v_flex()
            .gap_1()
            .child(self.render_section_header(t!("detail.co_authors")));

        let mut seen = HashSet::new();
        for co_author in co_authors.iter().filter(|co_author| {
            seen.insert((
                co_author.name.trim().to_lowercase(),
                co_author.email.trim().to_lowercase(),
            ))
        }) {
            let initials: SharedString = co_author
                .name
                .split_whitespace()
                .take(2)
                .filter_map(|w| w.chars().next())
                .collect::<String>()
                .to_uppercase()
                .into();

            let co_name: SharedString = co_author.name.clone().into();
            let co_email: SharedString = format!("<{}>", co_author.email).into();

            let avatar_url = cx
                .try_global::<AvatarCache>()
                .and_then(|cache| cache.avatar_url(&co_author.email))
                .map(|s| s.to_string());

            let avatar_circle =
                self.render_avatar(avatar_url, initials, avatar_bg, avatar_text_color, px(16.));

            section = section.child(
                div()
                    .h_flex()
                    .gap(px(6.))
                    .items_center()
                    .child(avatar_circle)
                    .child(Label::new(co_name).size(LabelSize::XSmall))
                    .child(
                        Label::new(co_email)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    ),
            );
        }

        section.into_any_element()
    }

    fn render_avatar(
        &self,
        avatar_url: Option<String>,
        initials: SharedString,
        avatar_bg: gpui::Hsla,
        avatar_text_color: gpui::Hsla,
        size: gpui::Pixels,
    ) -> gpui::Div {
        let initials_size = px(avatar_initials_size(f32::from(size)));
        let mut avatar_circle = div()
            .w(size)
            .h(size)
            .rounded_full()
            .bg(avatar_bg)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center();

        if let Some(url) = avatar_url {
            let fb_initials = initials.clone();
            avatar_circle = avatar_circle.child(
                img(url)
                    .rounded_full()
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .with_fallback(move || {
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .text_color(avatar_text_color)
                                    .text_size(initials_size)
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(fb_initials.clone()),
                            )
                            .into_any_element()
                    }),
            );
        } else {
            avatar_circle = avatar_circle.child(
                div()
                    .text_color(avatar_text_color)
                    .text_size(initials_size)
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(initials),
            );
        }

        avatar_circle
    }

    /// The changed-files area while the commit's diff is not there: a header
    /// over placeholder rows while it loads, or what went wrong and a way to
    /// try again.
    fn render_pending_files(
        &self,
        oid: git2::Oid,
        pad_h: gpui::Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = cx.colors().clone();
        let row_h = self.row_look(window, cx).height;
        let header = |label: SharedString| {
            div()
                .h_flex()
                .w_full()
                .flex_shrink_0()
                .min_h_8()
                .pl(pad_h)
                .pr_1()
                .border_y_1()
                .border_color(colors.border_variant)
                .child(
                    Label::new(label)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                )
        };
        match &self.files_state {
            FilesState::Failed(error) => div()
                .v_flex()
                .w_full()
                .child(header(t!("detail.files_failed")))
                .child(
                    div()
                        .h_flex()
                        .w_full()
                        .items_start()
                        .gap_2()
                        .px(pad_h)
                        .py_2()
                        .child(
                            Icon::new(IconName::XCircle)
                                .size(IconSize::XSmall)
                                .color(Color::Error),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(error.clone())
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                        )
                        .child(
                            Button::new("detail-retry-files", t!("common.retry"))
                                .size(ButtonSize::Compact)
                                .style(ButtonStyle::Outlined)
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    cx.emit(DetailPanelEvent::RetryLoad(oid));
                                })),
                        ),
                )
                .into_any_element(),
            FilesState::Loading | FilesState::Ready => div()
                .v_flex()
                .w_full()
                .child(header(t!("detail.files_loading")))
                .children((0..SKELETON_ROWS).map(|index| {
                    // Staggered widths, so the placeholders read as rows of
                    // differing file names rather than one solid block.
                    let width = [0.62, 0.48, 0.71, 0.4][index % 4];
                    div()
                        .h_flex()
                        .w_full()
                        .h(row_h)
                        .px(pad_h)
                        .gap(px(6.))
                        .child(
                            div()
                                .size(px(10.))
                                .rounded_small()
                                .bg(colors.element_background),
                        )
                        .child(
                            div()
                                .h(px(8.))
                                .w(gpui::relative(width))
                                .rounded_small()
                                .bg(colors.element_background),
                        )
                }))
                .into_any_element(),
        }
    }

    fn row_look(&self, window: &Window, cx: &App) -> FileRowLook {
        let colors = cx.colors();
        let compactness = cx.global::<SettingsState>().settings().compactness;
        FileRowLook {
            height: rgitui_theme::scaled_px(compactness.spacing(26.0), window.rem_size()),
            inset: px(compactness.spacing(12.0)),
            selected: colors.ghost_element_selected,
            hover: colors.ghost_element_hover,
            active: colors.ghost_element_active,
            focus_ring: if self.list_focused {
                colors.border_focused
            } else {
                gpui::transparent_black()
            },
        }
    }

    /// A checkout's pending changes: what they add up to, then its files
    /// under Conflicts, Staged and Unstaged.
    fn render_working_tree(
        &self,
        tree: &WorkingTree,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let look = self.row_look(window, cx);
        let summary = tree.summary;
        let header = div()
            .h_flex()
            .w_full()
            .flex_shrink_0()
            .px(look.inset)
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.colors().border_variant)
            .child(Label::new(t!("detail.working_tree.title")).title())
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(tp!("detail.files_changed", summary.files))
                        .caption()
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            // Zero unless line counts are being worked out.
            .when(summary.additions + summary.deletions > 0, |el| {
                el.child(DiffStat::new(summary.additions, summary.deletions))
            });

        let rows = tree.rows.clone();
        let selected = tree.selected.clone();
        let weak = cx.weak_entity();
        let list = uniform_list(
            "detail-working-files",
            rows.len(),
            move |range: std::ops::Range<usize>, _: &mut Window, _: &mut App| {
                range
                    .map(|ix| match &rows[ix] {
                        WorkingRow::Group(group, count) => div()
                            .h_flex()
                            .w_full()
                            .h(look.height)
                            .px(look.inset)
                            .gap_1p5()
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .child(
                                Label::new(group.label())
                                    .caption()
                                    .weight(gpui::FontWeight::SEMIBOLD)
                                    .color(match group {
                                        ChangeGroup::Conflicts => Color::Conflict,
                                        _ => Color::Muted,
                                    }),
                            )
                            .child(
                                Label::new(SharedString::from(count.to_string()))
                                    .caption()
                                    .color(Color::Muted),
                            )
                            .into_any_element(),
                        WorkingRow::File { path, staged, file } => {
                            let is_selected = selected
                                .as_ref()
                                .is_some_and(|(p, s)| p == path && s == staged);
                            let (path, staged) = (path.clone(), *staged);
                            let weak = weak.clone();
                            look.file(
                                ElementId::NamedInteger("detail-working-file".into(), ix as u64),
                                file,
                                file.file_name.clone(),
                                Some(file.dir_path.clone()),
                                is_selected,
                            )
                            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                weak.update(cx, |_, cx| {
                                    cx.emit(DetailPanelEvent::WorkingFileSelected {
                                        path: path.clone(),
                                        staged,
                                    });
                                })
                                .ok();
                            })
                            .into_any_element()
                        }
                    })
                    .collect()
            },
        )
        .pt_1()
        .pb_2()
        .size_full()
        .track_scroll(&self.working_scroll);

        div()
            .v_flex()
            .size_full()
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(list)
                    .child(
                        Scrollbar::vertical(
                            "detail-working-files-scrollbar",
                            self.working_scroll.clone(),
                        )
                        .overlay(),
                    ),
            )
            .into_any_element()
    }

    /// The chips for `refs`, at most [`MAX_REF_CHIPS`] of them until the rest
    /// are asked for.
    fn render_refs(
        &self,
        id: &'static str,
        lane: gpui::Hsla,
        refs: &[RefLabel],
        head_detached: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut chips = rgitui_graph::ref_chips(
            id,
            refs,
            None,
            head_detached,
            lane,
            cx.status().warning,
            t!("graph.head_detached"),
        );
        // One more takes no more room than the button to show it.
        let hidden = chips.len().saturating_sub(MAX_REF_CHIPS);
        let folds = hidden > 1;
        let unfolded = self.unfolded_refs.contains(id);
        if folds && !unfolded {
            chips.truncate(MAX_REF_CHIPS);
        }
        div()
            .h_flex()
            .flex_wrap()
            .gap_1()
            .children(chips)
            .when(folds, |el| {
                let label = if unfolded {
                    t!("detail.refs.fewer")
                } else {
                    t!("detail.refs.more", count = hidden)
                };
                el.child(
                    Button::new(SharedString::from(format!("{id}-fold")), label)
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Subtle)
                        .color(Color::Muted)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if !this.unfolded_refs.remove(id) {
                                this.unfolded_refs.insert(id);
                            }
                            cx.notify();
                        })),
                )
            })
    }

    /// The commits this one was made from, each a way to go there.
    fn render_parents(&self, parents: &[git2::Oid], cx: &mut Context<Self>) -> gpui::Div {
        let colors = cx.colors();
        let (accent, hover, active, focus) = (
            colors.text_accent,
            colors.ghost_element_hover,
            colors.ghost_element_active,
            colors.border_focused,
        );
        let mut row = div()
            .h_flex()
            .flex_wrap()
            .gap_1()
            .child(self.render_section_header(tp!("detail.parents", parents.len())));
        for (index, parent) in parents.iter().copied().enumerate() {
            row = row.child(
                div()
                    .id(ElementId::NamedInteger(
                        "detail-parent".into(),
                        index as u64,
                    ))
                    .px_1()
                    .rounded_small()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .cursor_pointer()
                    .tab_index(0)
                    .hover(move |s| s.bg(hover))
                    .active(move |s| s.bg(active))
                    .focus_visible(move |s| s.border_color(focus))
                    .tooltip(Tooltip::text(t!("detail.parent.tooltip")))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(DetailPanelEvent::ShowCommit(parent));
                    }))
                    .child(
                        div()
                            .code_font_family(cx)
                            .text_xs()
                            .text_color(accent)
                            .child(format!("{parent:.7}")),
                    ),
            );
        }
        row
    }

    fn render_flat_file_list_filtered(
        &self,
        cached: &CachedFileDiffTree,
        filtered: &FilteredFiles,
        look: FileRowLook,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let selected_file_index = self.selected_file_index;
        let weak = cx.weak_entity();
        let row_count = filtered.len();
        // Cheap `'static` handles for the virtualized closure: the shared row
        // store and, when searching, the display->file-index mapping (`None`
        // means identity, i.e. unfiltered diff order). Only the visible window is
        // cloned, inside the closure.
        let flat_rows = cached.flat_rows.clone();
        let display_order: Option<Arc<Vec<usize>>> = match filtered {
            FilteredFiles::All { .. } => None,
            FilteredFiles::Matched(indices) => Some(Arc::new(indices.clone())),
        };

        let list = uniform_list(
            self.file_view_mode.list_element_id(),
            row_count,
            move |range: std::ops::Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|ix| {
                        let file_index = match &display_order {
                            Some(order) => order[ix],
                            None => ix,
                        };
                        let row = &flat_rows[file_index];
                        let actual_file_index = row.file_index;
                        let selected = selected_file_index == Some(actual_file_index);
                        let weak = weak.clone();
                        look.file(
                            ElementId::NamedInteger("detail-file".into(), ix as u64),
                            row,
                            row.file_name.clone(),
                            Some(row.dir_path.clone()),
                            selected,
                        )
                        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            weak.update(cx, |this, cx| {
                                this.selected_file_index = Some(actual_file_index);
                                this.emit_file_selected(cx);
                                cx.notify();
                            })
                            .ok();
                        })
                        .into_any_element()
                    })
                    .collect()
            },
        )
        .pb_2()
        .h_full()
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(&self.file_scroll);

        file_list_frame(row_count, f32::from(look.height))
            .child(div().flex_1().min_w_0().h_full().child(list))
            .when(row_count > FILE_LIST_SCROLLBAR_THRESHOLD, |el| {
                el.child(Scrollbar::vertical(
                    "detail-files-scrollbar",
                    self.file_scroll.clone(),
                ))
            })
            .into_any_element()
    }

    /// Renders the directory tree: collapsible directory nodes and file leaves
    /// (basename only), indented by depth. `tree_rows` is the full row store and
    /// `visible` the indices into it to display (collapse-filtered when browsing,
    /// match-filtered when searching), in display order. Both are passed by shared
    /// handle so the virtualized closure clones only the visible window.
    fn render_tree_file_list(
        &self,
        tree_rows: &Arc<Vec<CachedTreeRow>>,
        visible: Arc<Vec<usize>>,
        look: FileRowLook,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let selected_file_index = self.selected_file_index;
        let collapsed = self.collapsed_dirs.clone();
        let weak = cx.weak_entity();
        let row_count = visible.len();
        let tree_rows = tree_rows.clone();

        let list = uniform_list(
            self.file_view_mode.list_element_id(),
            row_count,
            move |range: std::ops::Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|ix| {
                        let row = &tree_rows[visible[ix]];
                        // Directory rows lead with a chevron; file rows with
                        // room for one, so their icon sits under the folder's.
                        let indent = look.inset + px(row.depth as f32 * 14.0);
                        let weak = weak.clone();
                        match &row.kind {
                            CachedTreeRowKind::Dir { key } => {
                                let is_collapsed = collapsed.contains(key.as_ref());
                                let key_str = key.to_string();
                                look.row(
                                    ElementId::NamedInteger("detail-tree-dir".into(), ix as u64),
                                    false,
                                )
                                .pl(indent)
                                .gap_1()
                                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    let key_str = key_str.clone();
                                    weak.update(cx, |this, cx| {
                                        this.toggle_dir_collapsed(key_str, cx);
                                    })
                                    .ok();
                                })
                                .child(
                                    Icon::new(if is_collapsed {
                                        IconName::ChevronRight
                                    } else {
                                        IconName::ChevronDown
                                    })
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                                )
                                .child(
                                    Icon::new(IconName::Folder)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Label::new(row.label.clone())
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted)
                                        .truncate(),
                                )
                                .into_any_element()
                            }
                            CachedTreeRowKind::File(file) => {
                                let actual_file_index = file.file_index;
                                let selected = selected_file_index == Some(actual_file_index);
                                look.file(
                                    ElementId::NamedInteger("detail-file".into(), ix as u64),
                                    file,
                                    row.label.clone(),
                                    None,
                                    selected,
                                )
                                .pl(indent + px(16.))
                                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    weak.update(cx, |this, cx| {
                                        this.selected_file_index = Some(actual_file_index);
                                        this.emit_file_selected(cx);
                                        cx.notify();
                                    })
                                    .ok();
                                })
                                .into_any_element()
                            }
                        }
                    })
                    .collect()
            },
        )
        .pb_2()
        .h_full()
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(&self.file_scroll);

        file_list_frame(row_count, f32::from(look.height))
            .child(div().flex_1().min_w_0().h_full().child(list))
            .when(row_count > FILE_LIST_SCROLLBAR_THRESHOLD, |el| {
                el.child(Scrollbar::vertical(
                    "detail-files-tree-scrollbar",
                    self.file_scroll.clone(),
                ))
            })
            .into_any_element()
    }
}

impl Render for DetailPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.list_focused = self.focus_handle.is_focused(window);
        let colors = cx.colors().clone();
        let compact = &cx.global::<SettingsState>().settings().compactness;

        // Compactness-scaled spacing for the metadata block.
        let section_pad_h = px(compact.spacing(12.0));
        let section_pad_v = px(compact.spacing(10.0));
        let section_gap = px(compact.spacing(8.0));
        let look = self.row_look(window, cx);

        let mut panel = div()
            .id("detail-panel")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "DetailPanel List",
                    &["Menu", "DetailPanel"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(colors.panel_background);

        // The tab above this panel already says "Details", so the empty state
        // is a single quiet line where the content would start, not a header
        // plus a card.
        let Some(commit) = &self.commit else {
            return panel
                .child(match &self.working_tree {
                    Some(tree) if tree.rows.is_empty() => {
                        EmptyState::new(t!("detail.working_tree.clean")).into_any_element()
                    }
                    Some(tree) => self.render_working_tree(tree, window, cx),
                    None => EmptyState::new(t!("detail.empty.title"))
                        .description(t!("detail.empty.description"))
                        .into_any_element(),
                })
                .into_any_element();
        };

        let full_sha: SharedString = format!("{}", commit.oid).into();
        let short_sha: SharedString = format!("{:.7}", commit.oid).into();
        let sha_for_copy = full_sha.clone();
        let sha_for_cherry = full_sha.clone();
        let author_name: SharedString = commit.author.name.clone().into();
        let author_identity: SharedString =
            format!("{} <{}>", commit.author.name, commit.author.email).into();
        let relative_time = crate::time::format_relative_time_full(commit.time.timestamp());
        let absolute_time = format_absolute_date(commit.time.timestamp());

        let (summary, description) = crate::commit_panel::split_message(&commit.message);
        let summary: SharedString = summary.into();

        let initials: SharedString = commit
            .author
            .name
            .split_whitespace()
            .take(2)
            .filter_map(|w| w.chars().next())
            .collect::<String>()
            .to_uppercase()
            .into();

        let mut content = div()
            .id("detail-content")
            .v_flex()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .on_drag_move::<DetailSplitResize>(cx.listener(
                |this, e: &gpui::DragMoveEvent<DetailSplitResize>, window, cx| {
                    let floor = f32::from(
                        gpui::rems(METADATA_MIN_HEIGHT_REMS).to_pixels(window.rem_size()),
                    );
                    let height = clamp_metadata_height(
                        f32::from(e.event.position.y - e.bounds.top()),
                        f32::from(e.bounds.size.height),
                        floor,
                        this.split_reserve_below,
                    );
                    this.drag_metadata_height(Some(height), cx);
                },
            ));

        // Metadata has its own bounded scroll region. This prevents wheel input
        // over the changed-files list from also moving the commit details above.
        // It takes the height its message needs, up to a share of the panel,
        // and the file list takes what is left. Only when that would leave
        // the list fewer rows than it keeps does the metadata give way, down
        // to a floor, so a short panel still shows who wrote the commit.
        // What the commit is comes first, then who and when, then the rest of
        // the message; the subject and body are selectable text.
        let mut metadata = self
            .message_selection
            .container("commit-message")
            .v_flex()
            .w_full()
            .flex_none()
            .px(section_pad_h)
            .py(section_pad_v)
            .gap(section_gap);

        // The subject wraps rather than truncating: it is what this panel is
        // for. The copy button takes the whole message.
        let full_message: SharedString = if description.is_empty() {
            summary.clone()
        } else {
            format!("{summary}\n\n{description}").into()
        };
        let message_copied = self.is_copied("message");
        let subject_options = MarkdownOptions {
            github: self.github.clone(),
            selection: Some(self.message_selection.scope(0)),
            ..MarkdownOptions::default()
        };
        metadata = metadata.child(
            div()
                .flex()
                .flex_row()
                .w_full()
                .items_start()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(rgitui_ui::LabelRole::Title.size())
                        .font_weight(rgitui_ui::LabelRole::Title.weight())
                        .child(render_plain_text(&summary, &subject_options, cx)),
                )
                .child(
                    IconButton::new(
                        "copy-message-btn",
                        if message_copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        },
                    )
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Transparent)
                    .color(if message_copied {
                        Color::Success
                    } else {
                        Color::Muted
                    })
                    .tooltip_fn(keymap::command_tooltip(
                        t!("detail.copy_message.tooltip"),
                        CommandId::CopyCommitMessage,
                    ))
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                full_message.to_string(),
                            ));
                            this.mark_copied("message", cx);
                        },
                    )),
                )
                .child(
                    IconButton::new("cherry-pick-btn", IconName::CherryPick)
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Transparent)
                        .color(Color::Muted)
                        .tooltip(t!("detail.cherry_pick.tooltip"))
                        .on_click(cx.listener(move |_this, _: &ClickEvent, _, cx| {
                            cx.emit(DetailPanelEvent::CherryPick(sha_for_cherry.to_string()));
                        })),
                ),
        );

        // -- Who, when and which --
        let avatar_url = cx
            .try_global::<AvatarCache>()
            .and_then(|cache| cache.avatar_url(&commit.author.email))
            .map(|s| s.to_string());
        let avatar_circle = self.render_avatar(
            avatar_url,
            initials,
            colors.element_background,
            colors.text_muted,
            rgitui_theme::scaled_px(20., window.rem_size()),
        );

        // The short SHA is itself the copy button: one target, the icon
        // confirming the copy in place.
        let sha_copied = self.is_copied("sha");
        let sha_button = div()
            .id("copy-sha-btn")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap_1()
            .h_6()
            .px_1p5()
            .rounded_medium()
            .cursor_pointer()
            .hover(|s| s.bg(colors.ghost_element_hover))
            .active(|s| s.bg(colors.ghost_element_active))
            .tooltip(keymap::command_tooltip(
                t!("detail.copy_sha.tooltip"),
                CommandId::CopyCommitSha,
            ))
            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(sha_for_copy.to_string()));
                this.mark_copied("sha", cx);
            }))
            .child(
                div()
                    .code_font_family(cx)
                    .text_xs()
                    .text_color(colors.text_muted)
                    .child(short_sha),
            )
            .child(
                Icon::new(if sha_copied {
                    IconName::Check
                } else {
                    IconName::Copy
                })
                .size(IconSize::XSmall)
                .color(if sha_copied {
                    Color::Success
                } else {
                    Color::Muted
                }),
            );

        metadata = metadata.child(
            div()
                .h_flex()
                .w_full()
                .gap_1p5()
                .child(avatar_circle)
                .child(
                    div()
                        .id("commit-author")
                        .min_w_0()
                        .tooltip(Tooltip::text(author_identity))
                        .child(Label::new(author_name).size(LabelSize::Small).truncate()),
                )
                .child(
                    div()
                        .id("commit-date")
                        .flex_none()
                        .when_some(absolute_time, |el, time| el.tooltip(Tooltip::text(time)))
                        .child(Label::new(relative_time).caption().color(Color::Muted)),
                )
                .when(commit.is_signed, |el| {
                    el.child(
                        div()
                            .id("signed-commit")
                            .flex_none()
                            .tooltip(Tooltip::text(t!("detail.gpg.tooltip")))
                            .child(
                                Icon::new(IconName::Lock)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                })
                .child(div().flex_1())
                // The icon lines up with the edge of the sections below.
                .child(div().flex_none().mr(px(-6.)).child(sha_button)),
        );

        // -- Refs: the graph's chips --
        if !commit.refs.is_empty() {
            // An attached HEAD always shares its commit with the branch it is
            // on, so HEAD with no local branch beside it is a detached HEAD.
            let head_detached = commit.refs.contains(&RefLabel::Head)
                && !commit
                    .refs
                    .iter()
                    .any(|r| matches!(r, RefLabel::LocalBranch(_)));
            metadata = metadata.child(self.render_refs(
                "detail-ref",
                colors.text_accent,
                &commit.refs,
                head_detached,
                cx,
            ));
        }

        // -- The rest of the message --
        if !description.is_empty() {
            let body_options = MarkdownOptions {
                flavor: MarkdownFlavor::CommitMessage,
                github: self.github.clone(),
                selection: Some(self.message_selection.scope(1)),
                ..MarkdownOptions::default()
            };
            metadata = metadata.child(div().w_full().min_w_0().child(render_markdown_with(
                &description,
                &body_options,
                cx,
            )));
        }

        if !commit.parent_oids.is_empty() {
            metadata = metadata.child(self.render_parents(&commit.parent_oids, cx));
        }

        // Co-authors
        if !commit.co_authors.is_empty() {
            metadata = metadata.child(self.render_co_authors(&commit.co_authors, &colors, cx));
        }

        // Contained in — branches that have this commit as an ancestor (i.e. "merged into").
        // Exclude branches already shown as direct refs to avoid redundancy.
        let refs_names: HashSet<&str> = commit
            .refs
            .iter()
            .filter_map(|r| match r {
                RefLabel::LocalBranch(name) => Some(name.as_str()),
                _ => None,
            })
            .collect();
        let contained_labels: Vec<RefLabel> = self
            .contained_in
            .iter()
            .filter(|b| !refs_names.contains(b.name.as_str()))
            .map(|b| RefLabel::LocalBranch(b.name.clone()))
            .collect();

        if self.contained_in_loading {
            metadata = metadata.child(
                Label::new(t!("detail.finding_branches"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        } else if !contained_labels.is_empty() {
            metadata = metadata.child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(self.render_section_header(t!("detail.contained_in")))
                    .child(self.render_refs(
                        "detail-contained-in",
                        colors.text_muted,
                        &contained_labels,
                        false,
                        cx,
                    )),
            );
        }

        // Named after the commit, so the next one opens at its top.
        content = content.child(scrollable(
            SharedString::from(format!("detail-metadata-{full_sha}")),
            metadata_frame(self.file_count(), self.metadata_height.map(px))
                .id("detail-metadata")
                .child(metadata),
        ));

        // -- Changed Files Section --
        if let (Some(diff), Some(cached)) = (&self.commit_diff, &self.cached_file_tree) {
            let total_file_count = diff.files.len();
            let filtered = self.filtered_files();
            let is_searching = is_file_searching(self.file_search_active, &self.file_search_query);
            let query_str = self.file_search_query.clone().unwrap_or_default();

            let file_count_text: SharedString = if is_searching && !query_str.is_empty() {
                t!(
                    "detail.files_matching",
                    shown = filtered.len(),
                    total = total_file_count
                )
            } else {
                tp!("detail.files_changed", total_file_count)
            };

            let toggle_disabled = !can_toggle_file_view(total_file_count, is_searching);
            let toggle_tooltip =
                file_view_toggle_tooltip(total_file_count, is_searching, self.file_view_mode);
            let view_toggle =
                IconButton::new("view-mode-toggle", self.file_view_mode.toggle_icon())
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .disabled(toggle_disabled)
                    .tooltip(toggle_tooltip)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.request_file_view_mode_toggle(cx);
                    }));

            let mut header = div()
                .relative()
                .h_flex()
                .w_full()
                .flex_shrink_0()
                // A floor, not a fixed height: the filter field is as tall as
                // its text and border make it, and a fixed box cut its bottom
                // edge off.
                .min_h_8()
                .pl(section_pad_h)
                // The last icon, inside its button, ends where the counts do.
                .pr(section_pad_h - px(6.))
                .gap_1()
                .border_y_1()
                .border_color(colors.border_variant);

            if is_searching {
                header = header
                    .child(
                        Icon::new(IconName::Search)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.file_search_editor.clone()),
                    )
                    .child(
                        Label::new(file_count_text)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        IconButton::new("clear-search", IconName::X)
                            .size(ButtonSize::Compact)
                            .color(Color::Muted)
                            .tooltip(t!("detail.clear_search.tooltip"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.clear_file_search(cx);
                            })),
                    );
            } else {
                header = header
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(file_count_text)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                    )
                    .when(diff.total_additions + diff.total_deletions > 0, |el| {
                        el.child(DiffStat::new(diff.total_additions, diff.total_deletions))
                    })
                    .child(div().w_1())
                    .child(
                        IconButton::new("filter-files", IconName::Search)
                            .size(ButtonSize::Compact)
                            .color(Color::Muted)
                            .disabled(total_file_count == 0)
                            .tooltip_fn(keymap::command_tooltip(
                                t!("detail.filter_files.tooltip"),
                                CommandId::FileSearch,
                            ))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.dispatch_command(CommandId::FileSearch, window, cx);
                            })),
                    );
            }
            // Room the drag leaves under the details: this header and the
            // rows the list keeps however short the panel gets.
            let row_h = f32::from(look.height);
            self.split_reserve_below =
                f32::from(gpui::rems(FILES_HEADER_HEIGHT_REMS).to_pixels(window.rem_size()))
                    + file_list_min_height(filtered.len(), row_h);
            // Dragging the header's top edge moves the split between the
            // details and the list; a double click puts it back to automatic.
            let split_handle = resize_handle(
                "detail-split-handle",
                gpui::Axis::Vertical,
                6.,
                None,
                colors.border_focused,
            )
            .absolute()
            .top(px(-3.))
            .left_0()
            .on_drag(DetailSplitResize, |val, _, _, cx| {
                cx.stop_propagation();
                cx.new(|_| val.clone())
            })
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.click_count == 2 {
                        this.drag_metadata_height(None, cx);
                    }
                }),
            );
            content = content.child(header.child(view_toggle).child(split_handle));

            // Show "no results" when search has no matches
            if is_searching && !query_str.is_empty() && filtered.is_empty() {
                content = content.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .px(section_pad_h)
                        .py_3()
                        .child(
                            Label::new(t!("detail.no_files_match", query = query_str.clone()))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                );
            }

            if total_file_count == 0 {
                // A merge is compared with the branch it was merged into.
                let note = if commit.parent_oids.len() > 1 {
                    t!("detail.no_changes_first_parent")
                } else {
                    t!("detail.no_changes")
                };
                content = content.child(
                    div()
                        .px(section_pad_h)
                        .py_3()
                        .child(Label::new(note).caption().color(Color::Muted)),
                );
            }

            // Render file list with search filter applied
            if !filtered.is_empty() {
                let searching = is_searching && !query_str.is_empty();
                let file_list: gpui::AnyElement = match self.file_view_mode {
                    FileViewMode::Flat => {
                        self.render_flat_file_list_filtered(cached, &filtered, look, cx)
                    }
                    FileViewMode::Tree => {
                        // While searching, show a match-filtered tree (matching files
                        // plus their ancestor directories, fully expanded); otherwise
                        // apply the collapsed-directory state.
                        let visible = if searching {
                            let matches = filtered.matched_set();
                            Arc::new(searched_tree_row_indices(&cached.tree_rows, &matches))
                        } else {
                            self.visible_tree_rows.clone()
                        };
                        self.render_tree_file_list(&cached.tree_rows, visible, look, cx)
                    }
                };
                content = content.child(file_list);
            }
        } else {
            content =
                content.child(self.render_pending_files(commit.oid, section_pad_h, window, cx));
        }

        panel = panel.child(content);
        panel.into_any_element()
    }
}

/// The detail panel's share of the heap census.
///
/// The panel holds the whole `CommitDiff` for the selected commit — every hunk
/// of every file — and a render-ready row set derived from it. The diff itself
/// is the same `Arc` the per-tab diff cache holds, so it reports zero here and
/// its cost shows up under the cache; the derived rows are the panel's own, and
/// they are what this walk exists to name.
#[cfg(feature = "perf")]
mod census {
    use rgitui_perf::{Census, HeapSize};

    use super::{CachedFileDiffTree, CachedFlatRow, CachedTreeRow, CachedTreeRowKind, DetailPanel};

    /// A flat row's numbers and colours are inline; its three shared strings
    /// are not, and a file path is exactly the length that stops being inline.
    impl HeapSize for CachedFlatRow {
        fn heap_size(&self, census: &mut Census) -> usize {
            self.file_name.heap_size(census)
                + self.dir_path.heap_size(census)
                + self.full_path.heap_size(census)
        }
    }

    impl HeapSize for CachedTreeRowKind {
        fn heap_size(&self, census: &mut Census) -> usize {
            match self {
                CachedTreeRowKind::Dir { key } => key.heap_size(census),
                CachedTreeRowKind::File(file) => file.heap_size(census),
            }
        }
    }

    impl HeapSize for CachedTreeRow {
        fn heap_size(&self, census: &mut Census) -> usize {
            self.label.heap_size(census) + self.kind.heap_size(census)
        }
    }

    impl HeapSize for CachedFileDiffTree {
        fn heap_size(&self, census: &mut Census) -> usize {
            self.flat_rows.heap_size(census) + self.tree_rows.heap_size(census)
        }

        fn heap_count(&self) -> Option<usize> {
            Some(self.flat_rows.len() + self.tree_rows.len())
        }
    }

    impl DetailPanel {
        /// Records the panel's retained commit, diff and derived rows under the
        /// current census path.
        pub(crate) fn census(&self, census: &mut Census) -> usize {
            census.enter("commit_diff", &self.commit_diff)
                + census.enter("commit", &self.commit)
                + census.enter("file_rows", &self.cached_file_tree)
                + census.enter("visible_rows", &self.visible_tree_rows)
                + census.enter("contained_in", &self.contained_in)
                + census.enter("collapsed_dirs", &self.collapsed_dirs)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::format_relative_time_full;

    #[test]
    fn file_list_asks_for_every_row_plus_padding() {
        assert_eq!(file_list_content_height(3, 26.0), 86.0);
        assert_eq!(file_list_content_height(100, 26.0), 2608.0);
    }

    #[test]
    fn long_file_lists_shrink_no_further_than_four_rows() {
        assert_eq!(file_list_min_height(100, 26.0), 104.0);
    }

    #[test]
    fn short_file_lists_never_reserve_more_than_their_content() {
        assert_eq!(file_list_min_height(2, 26.0), 60.0);
    }

    #[test]
    fn the_details_keep_a_smaller_share_beside_a_long_file_list() {
        assert_eq!(metadata_max_share(0), 0.8);
        assert_eq!(metadata_max_share(FILE_LIST_SCROLLBAR_THRESHOLD), 0.8);
        assert_eq!(metadata_max_share(FILE_LIST_SCROLLBAR_THRESHOLD + 1), 0.6);
        assert_eq!(metadata_max_share(120), 0.6);
    }

    // ── how the details and the file list share the panel ───────────

    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use gpui::canvas;
    use rgitui_test_support::ViewTest;

    const PANEL_HEIGHT: f32 = 500.0;
    const HEADER_HEIGHT: f32 = 32.0;
    const ROW_HEIGHT: f32 = 26.0;

    /// The panel's column with stand-ins for what fills the two frames: a
    /// block as tall as the details would be, and a probe where the list goes.
    struct PanelColumn {
        panel_height: f32,
        details_height: f32,
        file_count: usize,
        /// The height the split was dragged to, or `None` for automatic.
        dragged: Option<f32>,
        details: Rc<Cell<f32>>,
        list: Rc<Cell<f32>>,
        list_inner: Rc<Cell<f32>>,
    }

    fn height_probe(into: &Rc<Cell<f32>>) -> impl IntoElement {
        let into = into.clone();
        canvas(
            move |bounds, _, _| into.set(f32::from(bounds.size.height)),
            |_, _, _, _| {},
        )
        .size_full()
    }

    impl Render for PanelColumn {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .v_flex()
                .w(px(400.))
                .h(px(self.panel_height))
                .overflow_hidden()
                .child(
                    metadata_frame(self.file_count, self.dragged.map(px))
                        .relative()
                        .overflow_hidden()
                        .child(div().flex_none().h(px(self.details_height)))
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .child(height_probe(&self.details)),
                        ),
                )
                .child(div().w_full().flex_shrink_0().h(px(HEADER_HEIGHT)))
                .child(
                    file_list_frame(self.file_count, ROW_HEIGHT)
                        .relative()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .child(height_probe(&self.list_inner)),
                        )
                        .child(div().absolute().inset_0().child(height_probe(&self.list))),
                )
        }
    }

    /// Lays the column out and returns the heights of the details, of the
    /// list's frame and of the list inside it.
    fn split(panel_height: f32, details_height: f32, file_count: usize) -> (f32, f32, f32) {
        split_dragged(panel_height, details_height, file_count, None)
    }

    /// [`split`] with the details dragged to `dragged`.
    fn split_dragged(
        panel_height: f32,
        details_height: f32,
        file_count: usize,
        dragged: Option<f32>,
    ) -> (f32, f32, f32) {
        let details = Rc::new(Cell::new(-1.0));
        let list = Rc::new(Cell::new(-1.0));
        let list_inner = Rc::new(Cell::new(-1.0));
        let mut view = ViewTest::open({
            let (details, list, list_inner) = (details.clone(), list.clone(), list_inner.clone());
            move |_, _| PanelColumn {
                panel_height,
                details_height,
                file_count,
                dragged,
                details,
                list,
                list_inner,
            }
        });
        view.draw();
        (details.get(), list.get(), list_inner.get())
    }

    fn rem() -> f32 {
        let rem = Rc::new(Cell::new(0.0));
        let _view = ViewTest::open({
            let rem = rem.clone();
            move |window: &mut Window, _| {
                rem.set(f32::from(window.rem_size()));
                PanelColumn {
                    panel_height: PANEL_HEIGHT,
                    details_height: 0.0,
                    file_count: 0,
                    dragged: None,
                    details: Rc::default(),
                    list: Rc::default(),
                    list_inner: Rc::default(),
                }
            }
        });
        rem.get()
    }

    fn commit(seed: u8, summary: &str) -> CommitInfo {
        let signature = Signature {
            name: "Ada".into(),
            email: "ada@example.com".into(),
        };
        CommitInfo {
            oid: git2::Oid::from_bytes(&[seed; 20]).expect("20 bytes"),
            short_id: format!("{seed:07}"),
            summary: summary.into(),
            message: summary.into(),
            author: signature.clone(),
            committer: signature,
            co_authors: Vec::new(),
            time: chrono::Utc::now(),
            parent_oids: Vec::new(),
            refs: Vec::new(),
            is_signed: false,
        }
    }

    fn empty_diff() -> Arc<CommitDiff> {
        Arc::new(CommitDiff {
            files: Vec::new(),
            total_additions: 0,
            total_deletions: 0,
        })
    }

    fn open_panel() -> ViewTest<DetailPanel> {
        ViewTest::open(|_, cx: &mut Context<DetailPanel>| {
            rgitui_settings::init_test(cx);
            DetailPanel::new(cx)
        })
    }

    /// The panel used to keep the previous commit up until the new one's diff
    /// had loaded, and to keep it for good when loading failed.
    #[test]
    fn a_selected_commit_shows_at_once_and_a_failed_load_says_so() {
        let mut view = open_panel();
        let first = commit(1, "first");
        let second = commit(2, "second");
        view.update(|panel, _, cx| {
            panel.set_commit_arc(first.clone(), empty_diff(), cx);
            panel.show_commit_loading(second.clone(), cx);
        });
        view.draw();
        view.read(|panel, _| {
            assert_eq!(panel.commit().map(|c| c.oid), Some(second.oid));
            assert_eq!(panel.files_state, FilesState::Loading);
            assert!(panel.commit_diff.is_none(), "no files from the old commit");
        });

        // A failure for a commit no longer shown changes nothing.
        view.update(|panel, _, cx| panel.show_commit_failed(first.oid, "stale", cx));
        view.read(|panel, _| assert_eq!(panel.files_state, FilesState::Loading));

        view.update(|panel, _, cx| panel.show_commit_failed(second.oid, "bad object", cx));
        view.draw();
        view.read(|panel, _| {
            assert_eq!(panel.files_state, FilesState::Failed("bad object".into()));
        });

        view.update(|panel, _, cx| panel.set_commit_arc(second.clone(), empty_diff(), cx));
        view.read(|panel, _| assert_eq!(panel.files_state, FilesState::Ready));
    }

    #[test]
    fn the_signature_and_co_authors_arrive_for_the_commit_shown() {
        let mut view = open_panel();
        let shown = commit(3, "shown");
        let co_author = Signature {
            name: "Grace".into(),
            email: "grace@example.com".into(),
        };
        view.update(|panel, _, cx| {
            panel.set_commit_arc(shown.clone(), empty_diff(), cx);
            panel.update_commit_details(commit(4, "other").oid, true, Vec::new(), cx);
        });
        view.read(|panel, _| assert!(!panel.commit().is_some_and(|c| c.is_signed)));
        view.update(|panel, _, cx| {
            panel.update_commit_details(shown.oid, true, vec![co_author.clone()], cx)
        });
        view.read(|panel, _| {
            let commit = panel.commit().expect("shown");
            assert!(commit.is_signed);
            let names: Vec<&str> = commit.co_authors.iter().map(|a| a.email.as_str()).collect();
            assert_eq!(names, [co_author.email.as_str()]);
        });
    }

    fn file(path: &str, kind: FileChangeKind) -> FileStatus {
        FileStatus {
            path: path.into(),
            kind,
            old_path: None,
            additions: 1,
            deletions: 0,
        }
    }

    fn worktree(staged: Vec<FileStatus>, unstaged: Vec<FileStatus>) -> rgitui_git::WorktreeInfo {
        rgitui_git::WorktreeInfo {
            name: "repo".into(),
            path: "/repo".into(),
            is_locked: false,
            is_current: true,
            branch: Some("main".into()),
            head_detached: false,
            head_oid: None,
            status: Some(Arc::new(WorkingTreeStatus {
                staged,
                unstaged,
                last_modified: None,
            })),
            state: rgitui_git::RepoState::Clean,
            last_modified: None,
            is_missing: false,
        }
    }

    #[test]
    fn the_pending_changes_list_conflicts_first_and_mark_the_file_shown() {
        let mut view = open_panel();
        let picked = Rc::new(RefCell::new(Vec::new()));
        let worktrees = [worktree(
            vec![file("src/a.rs", FileChangeKind::Modified)],
            vec![
                file("src/a.rs", FileChangeKind::Modified),
                file("both.rs", FileChangeKind::Conflicted),
            ],
        )];
        view.update(|panel, window, cx| {
            let picked = picked.clone();
            cx.subscribe_self(move |panel: &mut DetailPanel, event, cx| {
                if let DetailPanelEvent::WorkingFileSelected { path, staged } = event {
                    picked.borrow_mut().push((path.clone(), *staged));
                    // What the workspace does with it.
                    let tree = panel.working_tree.as_mut().expect("shown");
                    tree.selected = Some((path.clone(), *staged));
                    cx.notify();
                }
            })
            .detach();
            panel.show_working_tree(Path::new("/repo"), &worktrees, None, cx);
            panel.focus(window, cx);
        });
        view.app().update(|cx| {
            let bindings = keymap::loader::load_from_content("", cx).bindings;
            cx.bind_keys(bindings);
        });
        view.read(|panel, _| {
            assert_eq!(panel.first_working_file(), Some(("both.rs".into(), false)));
        });
        view.draw();
        for key in ["down", "down", "down", "down", "up"] {
            view.simulate_keystroke(key);
        }
        assert_eq!(
            *picked.borrow(),
            [
                ("both.rs".to_string(), false),
                ("src/a.rs".to_string(), true),
                ("src/a.rs".to_string(), false),
                ("src/a.rs".to_string(), true),
            ]
        );

        // The mark survives a refresh and goes when the file leaves the diff.
        let staged = [worktree(
            vec![file("src/a.rs", FileChangeKind::Modified)],
            Vec::new(),
        )];
        view.update(|panel, _, cx| panel.refresh_working_tree(&staged, cx));
        view.read(|panel, _| {
            let tree = panel.working_tree.as_ref().expect("still shown");
            assert_eq!(tree.files().count(), 1);
            assert!(tree.is_selected("src/a.rs", true));
        });
        view.update(|panel, _, cx| panel.clear_working_file(cx));
        view.read(|panel, _| {
            let tree = panel.working_tree.as_ref().expect("still shown");
            assert_eq!(tree.selected, None);
        });
    }

    #[test]
    fn a_refresh_moves_the_refs_of_the_commit_shown() {
        let mut view = open_panel();
        let mut shown = commit(5, "shown");
        shown.refs = vec![RefLabel::Head, RefLabel::LocalBranch("main".into())];
        view.update(|panel, _, cx| panel.set_commit_arc(shown.clone(), empty_diff(), cx));
        shown.refs = vec![RefLabel::LocalBranch("main".into())];
        view.update(|panel, _, cx| {
            panel.refresh_refs(std::slice::from_ref(&shown), cx);
        });
        view.read(|panel, _| {
            assert_eq!(
                panel.commit().map(|c| c.refs.clone()),
                Some(shown.refs.clone())
            );
        });

        // A review of the branch is headed by its tip, but is not that commit.
        let review = CommitInfo {
            refs: Vec::new(),
            ..shown.clone()
        };
        let source = DiffSource::Compare {
            from: "a".into(),
            to: "b".into(),
        };
        view.update(|panel, _, cx| {
            panel.set_review(review, CommitDiff::clone(&empty_diff()), source, cx);
            panel.refresh_refs(std::slice::from_ref(&shown), cx);
        });
        view.read(|panel, _| assert_eq!(panel.commit().map(|c| c.refs.len()), Some(0)));
    }

    #[test]
    fn a_renamed_file_says_what_changed_in_its_path() {
        let row = |old: &str, new: &str| {
            let row = CachedFlatRow::new(
                0,
                Path::new(new),
                Some(Path::new(old)),
                FileChangeKind::Renamed,
                (0, 0),
            );
            (row.file_name.to_string(), row.dir_path.to_string())
        };
        let dir = |parts: &[&str]| parts.iter().collect::<PathBuf>().display().to_string();
        assert_eq!(
            row("src/a.rs", "src/b.rs"),
            ("a.rs → b.rs".into(), "src".into())
        );
        assert_eq!(row("a.rs", "src/a.rs"), ("a.rs".into(), ". → src".into()));
        assert_eq!(
            row("lib/x/a.rs", "src/a.rs"),
            ("a.rs".into(), format!("{} → src", dir(&["lib", "x"])))
        );
    }

    #[test]
    fn a_long_file_list_leaves_the_details_their_full_height() {
        let (details, list, list_inner) = split(PANEL_HEIGHT, 200.0, 120);
        assert_eq!(details, 200.0, "the details are not squeezed");
        assert_eq!(list, PANEL_HEIGHT - 200.0 - HEADER_HEIGHT);
        assert_eq!(list_inner, list, "the list fills its frame");
    }

    #[test]
    fn long_details_and_a_long_list_split_the_panel() {
        let (details, list, _) = split(PANEL_HEIGHT, 900.0, 120);
        assert_eq!(details, PANEL_HEIGHT * 0.6);
        assert_eq!(list, PANEL_HEIGHT * 0.4 - HEADER_HEIGHT);
    }

    #[test]
    fn a_short_file_list_is_as_tall_as_its_rows() {
        let rows = file_list_content_height(2, ROW_HEIGHT);
        let (details, list, _) = split(PANEL_HEIGHT, 200.0, 2);
        assert_eq!((details, list), (200.0, rows));

        // Long details take the room a short list has no use for.
        let (details, list, _) = split(PANEL_HEIGHT, 900.0, 2);
        assert_eq!((details, list), (PANEL_HEIGHT * 0.8, rows));
    }

    #[test]
    fn on_a_short_panel_the_details_give_way_before_the_list_loses_its_rows() {
        let kept = file_list_min_height(120, ROW_HEIGHT);
        let (details, list, _) = split(300.0, 400.0, 120);
        assert_eq!(list, kept);
        assert_eq!(details, 300.0 - HEADER_HEIGHT - kept);

        // And they stop at their floor on a panel too short for both.
        let (details, list, _) = split(150.0, 400.0, 120);
        assert_eq!(list, kept);
        assert_eq!(details, METADATA_MIN_HEIGHT_REMS * rem());
    }

    #[test]
    fn dragged_details_take_the_height_they_were_dragged_to() {
        // Shorter than they need, and taller than their automatic share.
        let (details, list, _) = split_dragged(PANEL_HEIGHT, 300.0, 120, Some(120.0));
        assert_eq!(details, 120.0);
        assert_eq!(list, PANEL_HEIGHT - 120.0 - HEADER_HEIGHT);

        let (details, _, _) = split_dragged(PANEL_HEIGHT, 900.0, 120, Some(340.0));
        assert_eq!(details, 340.0, "past the automatic 60%");
    }

    #[test]
    fn a_dragged_split_still_leaves_the_list_its_rows_on_a_short_panel() {
        let kept = file_list_min_height(120, ROW_HEIGHT);
        let (details, list, _) = split_dragged(300.0, 400.0, 120, Some(280.0));
        assert_eq!(list, kept);
        assert_eq!(details, 300.0 - HEADER_HEIGHT - kept);
    }

    #[test]
    fn the_drag_stops_short_of_hiding_either_side() {
        let floor = 88.0;
        let below = HEADER_HEIGHT + file_list_min_height(120, ROW_HEIGHT);
        // Dragged up past the details' floor, and down past the list's rows.
        assert_eq!(
            clamp_metadata_height(10.0, PANEL_HEIGHT, floor, below),
            floor
        );
        assert_eq!(
            clamp_metadata_height(490.0, PANEL_HEIGHT, floor, below),
            PANEL_HEIGHT - below
        );
        assert_eq!(
            clamp_metadata_height(200.0, PANEL_HEIGHT, floor, below),
            200.0
        );
        // A column too short for both keeps the details' floor.
        assert_eq!(clamp_metadata_height(200.0, 100.0, floor, below), floor);
    }

    #[test]
    fn co_author_initials_shrink_to_fit_the_small_avatar() {
        assert!((avatar_initials_size(16.0) - 9.6).abs() < f32::EPSILON);
    }

    #[test]
    fn large_avatar_initials_keep_the_original_size() {
        assert_eq!(avatar_initials_size(24.0), AVATAR_INITIALS_MAX_SIZE);
        assert_eq!(avatar_initials_size(40.0), AVATAR_INITIALS_MAX_SIZE);
    }

    // --- format_relative_time tests ---

    #[test]
    fn test_format_relative_time_just_now() {
        let now = chrono::Utc::now().timestamp();
        assert_eq!(format_relative_time_full(now), "just now");
    }

    #[test]
    fn test_format_relative_time_minutes() {
        let five_mins_ago = chrono::Utc::now().timestamp() - 300;
        assert_eq!(format_relative_time_full(five_mins_ago), "5 mins ago");
    }

    #[test]
    fn test_format_relative_time_one_minute() {
        let one_min_ago = chrono::Utc::now().timestamp() - 60;
        assert_eq!(format_relative_time_full(one_min_ago), "1 min ago");
    }

    #[test]
    fn test_format_relative_time_hours() {
        let two_hours_ago = chrono::Utc::now().timestamp() - 7200;
        assert_eq!(format_relative_time_full(two_hours_ago), "2 hours ago");
    }

    #[test]
    fn test_format_relative_time_one_hour() {
        let one_hour_ago = chrono::Utc::now().timestamp() - 3600;
        assert_eq!(format_relative_time_full(one_hour_ago), "1 hour ago");
    }

    #[test]
    fn test_format_relative_time_days() {
        let three_days_ago = chrono::Utc::now().timestamp() - 259200;
        assert_eq!(format_relative_time_full(three_days_ago), "3 days ago");
    }

    #[test]
    fn test_format_relative_time_one_day() {
        let one_day_ago = chrono::Utc::now().timestamp() - 86400;
        assert_eq!(format_relative_time_full(one_day_ago), "1 day ago");
    }

    #[test]
    fn test_format_relative_time_months() {
        let two_months_ago = chrono::Utc::now().timestamp() - 5184000;
        assert_eq!(format_relative_time_full(two_months_ago), "2 months ago");
    }

    #[test]
    fn test_format_relative_time_one_month() {
        let one_month_ago = chrono::Utc::now().timestamp() - 2592000;
        assert_eq!(format_relative_time_full(one_month_ago), "1 month ago");
    }

    #[test]
    fn test_format_relative_time_years() {
        let two_years_ago = chrono::Utc::now().timestamp() - 63072000;
        assert_eq!(format_relative_time_full(two_years_ago), "2 years ago");
    }

    #[test]
    fn test_format_relative_time_one_year() {
        let one_year_ago = chrono::Utc::now().timestamp() - 31536000;
        assert_eq!(format_relative_time_full(one_year_ago), "1 year ago");
    }

    #[test]
    fn test_format_relative_time_future() {
        let future = chrono::Utc::now().timestamp() + 1000;
        assert_eq!(format_relative_time_full(future), "in the future");
    }

    // --- format_absolute_date tests ---

    // Dates are shown in the local time zone, so these sit mid-year, where no
    // time zone can move them into another year.

    #[test]
    fn test_format_absolute_date_valid() {
        let ts = 1719835200; // 2024-07-01 12:00:00 UTC
        let result = format_absolute_date(ts).unwrap();
        assert!(result.contains("2024"));
        assert!(result.contains("Jul"));
    }

    #[test]
    fn test_format_absolute_date_zero_offset_epoch_year() {
        let result = format_absolute_date(15_638_400).unwrap(); // 1970-07-01
        assert!(result.contains("1970"));
    }

    #[test]
    fn test_format_absolute_date_before_epoch() {
        // negative timestamps before epoch 0 are valid in chrono
        let result = format_absolute_date(-15_811_200).unwrap(); // 1969-07-01
        assert!(result.contains("1969"));
    }

    #[test]
    fn test_format_absolute_date_out_of_range_is_none() {
        assert!(format_absolute_date(i64::MAX).is_none());
    }

    // --- file_change_icon tests ---

    #[test]
    fn test_file_change_icon_added() {
        assert_eq!(file_change_icon(FileChangeKind::Added), IconName::FileAdded);
    }

    #[test]
    fn test_file_change_icon_modified() {
        assert_eq!(
            file_change_icon(FileChangeKind::Modified),
            IconName::FileModified
        );
    }

    #[test]
    fn test_file_change_icon_deleted() {
        assert_eq!(
            file_change_icon(FileChangeKind::Deleted),
            IconName::FileDeleted
        );
    }

    #[test]
    fn test_file_change_icon_renamed() {
        assert_eq!(
            file_change_icon(FileChangeKind::Renamed),
            IconName::FileRenamed
        );
    }

    #[test]
    fn test_file_change_icon_copied() {
        // Copied maps to FileRenamed (same icon)
        assert_eq!(
            file_change_icon(FileChangeKind::Copied),
            IconName::FileRenamed
        );
    }

    #[test]
    fn test_file_change_icon_type_change() {
        assert_eq!(
            file_change_icon(FileChangeKind::TypeChange),
            IconName::FileModified
        );
    }

    #[test]
    fn test_file_change_icon_untracked() {
        assert_eq!(
            file_change_icon(FileChangeKind::Untracked),
            IconName::FileAdded
        );
    }

    #[test]
    fn test_file_change_icon_conflicted() {
        assert_eq!(
            file_change_icon(FileChangeKind::Conflicted),
            IconName::FileConflict
        );
    }

    // --- file_change_color tests ---

    #[test]
    fn test_file_change_color_added() {
        assert_eq!(file_change_color(FileChangeKind::Added), Color::Added);
    }

    #[test]
    fn test_file_change_color_modified() {
        assert_eq!(file_change_color(FileChangeKind::Modified), Color::Modified);
    }

    #[test]
    fn test_file_change_color_deleted() {
        assert_eq!(file_change_color(FileChangeKind::Deleted), Color::Deleted);
    }

    #[test]
    fn test_file_change_color_renamed() {
        assert_eq!(file_change_color(FileChangeKind::Renamed), Color::Renamed);
    }

    #[test]
    fn test_file_change_color_copied() {
        assert_eq!(file_change_color(FileChangeKind::Copied), Color::Info);
    }

    #[test]
    fn test_file_change_color_type_change() {
        assert_eq!(
            file_change_color(FileChangeKind::TypeChange),
            Color::Warning
        );
    }

    #[test]
    fn test_file_change_color_untracked() {
        assert_eq!(
            file_change_color(FileChangeKind::Untracked),
            Color::Untracked
        );
    }

    #[test]
    fn test_file_change_color_conflicted() {
        assert_eq!(
            file_change_color(FileChangeKind::Conflicted),
            Color::Conflict
        );
    }

    // --- build_cached_file_tree tests ---

    fn make_file_diff(path: &str, kind: FileChangeKind) -> Arc<FileDiff> {
        Arc::new(FileDiff {
            path: std::path::PathBuf::from(path),
            old_path: None,
            hunks: vec![],
            additions: 10,
            deletions: 5,
            kind,
            against_first_parent: false,
        })
    }

    /// (depth, label, is_dir) for each tree row, in display order.
    fn tree_summary(cached: &CachedFileDiffTree) -> Vec<(usize, String, bool)> {
        cached
            .tree_rows
            .iter()
            .map(|r| {
                (
                    r.depth,
                    r.label.to_string(),
                    matches!(r.kind, CachedTreeRowKind::Dir { .. }),
                )
            })
            .collect()
    }

    fn tree_labels(cached: &CachedFileDiffTree, indices: &[usize]) -> Vec<String> {
        indices
            .iter()
            .map(|&i| cached.tree_rows[i].label.to_string())
            .collect()
    }

    #[test]
    fn tree_renders_root_files_at_depth_zero() {
        let files = vec![make_file_diff("README.md", FileChangeKind::Modified)];
        let cached = build_cached_file_tree(&files);
        assert_eq!(cached.tree_rows.len(), 1);
        assert_eq!(cached.tree_rows[0].depth, 0);
        assert_eq!(cached.tree_rows[0].label.as_str(), "README.md");
        assert!(matches!(
            cached.tree_rows[0].kind,
            CachedTreeRowKind::File(_)
        ));
    }

    #[test]
    fn tree_compaction_stops_at_a_file() {
        // `src` has a file, so it is not compacted; dirs render before files.
        let files = vec![
            make_file_diff("Cargo.toml", FileChangeKind::Modified),
            make_file_diff("src/main.rs", FileChangeKind::Added),
        ];
        let cached = build_cached_file_tree(&files);
        assert_eq!(
            tree_summary(&cached),
            vec![
                (0, "src".to_string(), true),
                (1, "main.rs".to_string(), false),
                (0, "Cargo.toml".to_string(), false),
            ]
        );
    }

    #[test]
    fn tree_compacts_single_child_dir_chains() {
        let files = vec![make_file_diff(
            "crates/foo/src/lib.rs",
            FileChangeKind::Modified,
        )];
        let cached = build_cached_file_tree(&files);
        assert_eq!(
            tree_summary(&cached),
            vec![
                (0, "crates/foo/src".to_string(), true),
                (1, "lib.rs".to_string(), false),
            ]
        );
        match &cached.tree_rows[0].kind {
            CachedTreeRowKind::Dir { key } => assert_eq!(key.as_str(), "crates/foo/src"),
            _ => panic!("expected a directory node"),
        }
    }

    #[test]
    fn collapsed_dir_hides_its_descendants() {
        let files = vec![
            make_file_diff("src/a.rs", FileChangeKind::Modified),
            make_file_diff("src/b.rs", FileChangeKind::Modified),
            make_file_diff("README.md", FileChangeKind::Modified),
        ];
        let cached = build_cached_file_tree(&files);
        let mut collapsed = HashSet::new();
        collapsed.insert("src".to_string());
        let visible = visible_tree_row_indices(&cached.tree_rows, &collapsed);
        assert_eq!(tree_labels(&cached, &visible), vec!["src", "README.md"]);
    }

    #[test]
    fn search_filter_keeps_matches_and_ancestors() {
        let files = vec![
            make_file_diff("src/foo/a.rs", FileChangeKind::Modified), // index 0
            make_file_diff("src/bar/b.rs", FileChangeKind::Modified), // index 1
            make_file_diff("README.md", FileChangeKind::Modified),    // index 2
        ];
        let cached = build_cached_file_tree(&files);
        let matches: HashSet<usize> = [0usize].into_iter().collect();
        let visible = searched_tree_row_indices(&cached.tree_rows, &matches);
        // Keeps the path src > foo > a.rs; excludes the bar subtree and README.md.
        assert_eq!(tree_labels(&cached, &visible), vec!["src", "foo", "a.rs"]);
    }

    #[test]
    fn test_build_cached_file_tree_empty() {
        let files: &[Arc<FileDiff>] = &[];
        let cached = build_cached_file_tree(files);
        assert!(cached.flat_rows.is_empty());
    }

    #[test]
    fn test_build_cached_file_tree_single_file() {
        let files = vec![make_file_diff("src/main.rs", FileChangeKind::Modified)];
        let cached = build_cached_file_tree(&files);
        assert_eq!(cached.flat_rows.len(), 1);
        let row = &cached.flat_rows[0];
        assert_eq!(row.file_index, 0);
        assert_eq!(row.file_name.as_str(), "main.rs");
        assert_eq!(row.dir_path.as_str(), "src");
        assert_eq!(row.additions, 10);
        assert_eq!(row.deletions, 5);
    }

    #[test]
    fn test_build_cached_file_tree_file_at_root() {
        let files = vec![make_file_diff("Cargo.toml", FileChangeKind::Added)];
        let cached = build_cached_file_tree(&files);
        assert_eq!(cached.flat_rows.len(), 1);
        let row = &cached.flat_rows[0];
        assert_eq!(row.file_name.as_str(), "Cargo.toml");
        assert!(row.dir_path.is_empty());
    }

    #[test]
    fn test_build_cached_file_tree_nested_path() {
        let files = vec![make_file_diff(
            "crates/rgitui_workspace/src/panel.rs",
            FileChangeKind::Modified,
        )];
        let cached = build_cached_file_tree(&files);
        let row = &cached.flat_rows[0];
        assert_eq!(row.file_name.as_str(), "panel.rs");
        assert_eq!(row.dir_path.as_str(), "crates/rgitui_workspace/src");
    }

    #[test]
    fn test_build_cached_file_tree_multiple_files_order_preserved() {
        let files = vec![
            make_file_diff("a.rs", FileChangeKind::Added),
            make_file_diff("b.rs", FileChangeKind::Modified),
            make_file_diff("c.rs", FileChangeKind::Deleted),
        ];
        let cached = build_cached_file_tree(&files);
        assert_eq!(cached.flat_rows.len(), 3);
        assert_eq!(cached.flat_rows[0].file_index, 0);
        assert_eq!(cached.flat_rows[1].file_index, 1);
        assert_eq!(cached.flat_rows[2].file_index, 2);
    }

    #[test]
    fn test_build_cached_file_tree_file_change_kinds() {
        let files = vec![
            make_file_diff("added.rs", FileChangeKind::Added),
            make_file_diff("modified.rs", FileChangeKind::Modified),
            make_file_diff("deleted.rs", FileChangeKind::Deleted),
            make_file_diff("renamed.rs", FileChangeKind::Renamed),
            make_file_diff("copied.rs", FileChangeKind::Copied),
            make_file_diff("type_change.rs", FileChangeKind::TypeChange),
            make_file_diff("untracked.rs", FileChangeKind::Untracked),
            make_file_diff("conflicted.rs", FileChangeKind::Conflicted),
        ];
        let cached = build_cached_file_tree(&files);
        assert_eq!(cached.flat_rows.len(), 8);
        // Verify each kind gets the correct short code
        assert_eq!(
            cached.flat_rows[0].icon_color,
            file_change_color(FileChangeKind::Added)
        );
        assert_eq!(
            cached.flat_rows[1].icon_color,
            file_change_color(FileChangeKind::Modified)
        );
        assert_eq!(
            cached.flat_rows[2].icon_color,
            file_change_color(FileChangeKind::Deleted)
        );
        assert_eq!(
            cached.flat_rows[3].icon_color,
            file_change_color(FileChangeKind::Renamed)
        );
        assert_eq!(
            cached.flat_rows[4].icon_color,
            file_change_color(FileChangeKind::Copied)
        );
        assert_eq!(
            cached.flat_rows[5].icon_color,
            file_change_color(FileChangeKind::TypeChange)
        );
        assert_eq!(
            cached.flat_rows[6].icon_color,
            file_change_color(FileChangeKind::Untracked)
        );
        assert_eq!(
            cached.flat_rows[7].icon_color,
            file_change_color(FileChangeKind::Conflicted)
        );
    }

    #[test]
    fn test_build_cached_file_tree_deeply_nested() {
        let files = vec![make_file_diff(
            "very/deeply/nested/directory/structure/file.rs",
            FileChangeKind::Modified,
        )];
        let cached = build_cached_file_tree(&files);
        let row = &cached.flat_rows[0];
        assert_eq!(row.file_name.as_str(), "file.rs");
        assert_eq!(
            row.dir_path.as_str(),
            "very/deeply/nested/directory/structure"
        );
    }

    // --- FileViewMode tests ---

    #[test]
    fn test_file_view_mode_default_is_flat() {
        assert_eq!(FileViewMode::default(), FileViewMode::Flat);
    }

    #[test]
    fn test_file_view_mode_toggles_between_flat_and_tree() {
        assert_eq!(FileViewMode::Flat.toggled(), FileViewMode::Tree);
        assert_eq!(FileViewMode::Tree.toggled(), FileViewMode::Flat);
    }

    #[test]
    fn test_file_view_mode_icons_describe_next_action() {
        assert_eq!(FileViewMode::Flat.toggle_icon(), IconName::Folder);
        assert_eq!(FileViewMode::Tree.toggle_icon(), IconName::File);
    }

    #[test]
    fn test_file_view_mode_tooltips_describe_next_action() {
        assert_eq!(
            FileViewMode::Flat.toggle_tooltip().as_ref(),
            "Switch to Tree view (v)"
        );
        assert_eq!(
            FileViewMode::Tree.toggle_tooltip().as_ref(),
            "Switch to Flat view (v)"
        );
    }

    #[test]
    fn test_file_view_toggle_tooltip_describes_disabled_state() {
        assert_eq!(
            file_view_toggle_tooltip(0, false, FileViewMode::Flat).as_ref(),
            "No changed files to display"
        );
        assert_eq!(
            file_view_toggle_tooltip(2, true, FileViewMode::Flat).as_ref(),
            "Clear file search to switch views"
        );
        assert_eq!(
            file_view_toggle_tooltip(2, false, FileViewMode::Flat).as_ref(),
            "Switch to Tree view (v)"
        );
    }

    #[test]
    fn test_file_view_mode_list_ids_select_distinct_renderers() {
        assert_eq!(
            FileViewMode::Flat.list_element_id(),
            "detail-files-filtered"
        );
        assert_eq!(
            FileViewMode::Tree.list_element_id(),
            "detail-files-filtered-tree"
        );
    }

    #[test]
    fn test_file_view_toggle_requires_files_and_no_search() {
        assert!(can_toggle_file_view(1, false));
        assert!(!can_toggle_file_view(0, false));
        assert!(!can_toggle_file_view(1, true));
    }

    #[test]
    fn test_file_view_toggle_request_preserves_mode_when_disabled() {
        assert_eq!(
            file_view_mode_after_toggle_request(FileViewMode::Flat, 2, false),
            FileViewMode::Tree
        );
        assert_eq!(
            file_view_mode_after_toggle_request(FileViewMode::Flat, 0, false),
            FileViewMode::Flat
        );
        assert_eq!(
            file_view_mode_after_toggle_request(FileViewMode::Tree, 3, true),
            FileViewMode::Tree
        );
    }

    #[test]
    fn test_file_search_state_blocks_view_toggle_shortcut() {
        assert!(is_file_searching(true, &None));
        assert!(is_file_searching(false, &Some("view".to_string())));
        assert!(!is_file_searching(false, &None));

        assert!(!can_toggle_file_view(
            3,
            is_file_searching(true, &Some("view".to_string()))
        ));
    }

    // --- filtered_files tests ---

    // Tests for fuzzy file search sort-by-relevance (PR #28).
    // The query path of `filtered_files` uses CommandPalette::fuzzy_score, the
    // same scoring used by the command palette.

    #[test]
    fn test_filtered_files_relevance_sort_is_descending() {
        // The query path scores matches then sorts by score descending so the
        // best (highest-scoring) match comes first.
        let scored: Vec<(usize, usize)> = vec![(3, 0), (10, 1), (7, 2)];
        let mut sorted = scored.clone();
        sorted.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        let order: Vec<usize> = sorted.into_iter().map(|(_, i)| i).collect();
        assert_eq!(order, vec![1, 2, 0]);
    }

    #[test]
    fn test_filtered_files_relevance_order() {
        // "sh" matches "Show" (pos 0) higher than "Fish" (pos 1)
        let score_show = rgitui_ui::fuzzy_score("sh", "Show").unwrap();
        let score_fish = rgitui_ui::fuzzy_score("sh", "Fish").unwrap();
        assert!(
            score_show > score_fish,
            "earlier match should score higher: {score_show} vs {score_fish}"
        );
    }
}
