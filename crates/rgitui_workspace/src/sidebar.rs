use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use chrono::Utc;
use gpui::prelude::*;
use gpui::{
    anchored, canvas, deferred, div, px, relative, uniform_list, Anchor, App, Bounds, ClickEvent,
    Context, ElementId, Entity, EventEmitter, FocusHandle, Hsla, ListSizingBehavior, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, Render, ScrollHandle, ScrollStrategy,
    SharedString, Size, Subscription, UniformListScrollHandle, WeakEntity, Window,
};
use rgitui_git::{
    BranchInfo, FileChangeKind, FileStatus, RemoteInfo, StashEntry, TagInfo, WorktreeInfo,
};
use rgitui_i18n::{key, t};
use rgitui_settings::SettingsState;
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, CheckState, Checkbox, DiffStat, EnterFrom, IconButton,
    IconName, Label, LabelSize, MotionDuration, MotionExt, Scrollbar, TextInput, TextInputEvent,
    Tooltip,
};

use crate::keymap;
use crate::CommandId;

/// Events from the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarEvent {
    BranchSelected(String),
    BranchCheckout(String),
    BranchCreate,
    BranchDelete(String),
    BranchRename(String),
    BranchCopyName(String),
    MergeBranch(String),
    RemoteFetch(String),
    RemotePull(String),
    RemotePush(String),
    RemoteRemove(String),
    TagSelected(String),
    TagCheckout(String),
    TagDelete(String),
    StashSelected(git2::Oid),
    StashApply(git2::Oid),
    StashDrop(git2::Oid),
    StashPop(git2::Oid),
    StashBranch(git2::Oid),
    WorktreeSelected(usize),
    WorktreeCreate,
    WorktreeRemove(usize),
    /// Remove the worktree and delete the branch it has checked out.
    WorktreeRemoveWithBranch(usize),
    /// Show what the worktree changed since it forked from the trunk.
    WorktreeReview(usize),
    WorktreeOpenTerminal(usize),
    WorktreeOpenEditor(usize),
    WorktreeCreatePr(usize),
    WorktreeSetLocked(usize, bool),
    /// Forget the worktrees whose folders are gone.
    WorktreePrune,
    /// Show what the branch changed since it forked from the trunk.
    BranchReview(String),
    FileSelected {
        path: String,
        staged: bool,
    },
    StageFile(String),
    UnstageFile(String),
    StageAll,
    UnstageAll,
    DiscardFile(String),
    ConflictFileSelected(String),
    /// A section was opened or closed; carries the ids of the open ones.
    SectionsChanged(Vec<String>),
    ToggleDir(String), // dir_key: "staged:path" or "unstaged:path"
    /// Show or hide per-file line counts in the Staged and Unstaged lists.
    SetChangeLineStats(bool),
}

/// Sidebar sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SidebarSection {
    LocalBranches,
    Remotes,
    RemoteBranches,
    Tags,
    Stashes,
    Worktrees,
    StagedChanges,
    UnstagedChanges,
}

impl SidebarSection {
    const ALL: [Self; 8] = [
        Self::LocalBranches,
        Self::Remotes,
        Self::RemoteBranches,
        Self::Tags,
        Self::Stashes,
        Self::Worktrees,
        Self::StagedChanges,
        Self::UnstagedChanges,
    ];

    /// The name a section is saved under in a workspace's layout.
    fn id(self) -> &'static str {
        match self {
            Self::LocalBranches => "branches",
            Self::Remotes => "remotes",
            Self::RemoteBranches => "remote_branches",
            Self::Tags => "tags",
            Self::Stashes => "stashes",
            Self::Worktrees => "worktrees",
            Self::StagedChanges => "staged",
            Self::UnstagedChanges => "unstaged",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|section| section.id() == id)
    }
}

/// The sections a fresh sidebar opens with.
const DEFAULT_EXPANDED_SECTIONS: [SidebarSection; 4] = [
    SidebarSection::LocalBranches,
    SidebarSection::Remotes,
    SidebarSection::StagedChanges,
    SidebarSection::UnstagedChanges,
];

/// The sections saved as `ids`, in the order they were opened; unknown ids,
/// from a newer or older version, are skipped.
fn sections_from_ids(ids: &[String]) -> Vec<SidebarSection> {
    let mut sections = Vec::new();
    for section in ids.iter().filter_map(|id| SidebarSection::from_id(id)) {
        if !sections.contains(&section) {
            sections.push(section);
        }
    }
    sections
}

#[derive(Default, Clone)]
struct FileTreeNode {
    file_indices: Vec<usize>,
    children: BTreeMap<String, FileTreeNode>,
    /// Precomputed total file count (self + all descendants), avoiding
    /// O(n*d) repeated traversal during every render.
    file_count: usize,
}

/// A flattened file tree item for virtualized rendering via `uniform_list`.
/// Avoids O(n) DOM construction every frame by only building visible rows.
#[derive(Debug, Clone)]
pub enum FlatFileItem {
    File {
        /// Index into the staged/unstaged `FileStatus` array.
        file_idx: usize,
        /// Indent in pixels (computed from tree depth).
        indent: gpui::Pixels,
    },
    Dir {
        /// Full key into `collapsed_dirs`, e.g. "staged:src" or "unstaged:src/lib".
        dir_key: String,
        /// Display label for the directory row (always ends with /).
        label: SharedString,
        /// Number of descendant files (for the badge).
        file_count: usize,
        /// Whether this directory is currently collapsed.
        collapsed: bool,
        /// Indent in pixels.
        indent: gpui::Pixels,
    },
}

/// Represents a navigable item in the sidebar's flat list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SidebarItem {
    SectionHeader(SidebarSection),
    LocalBranch(usize),  // index into local branches
    Remote(usize),       // index into remotes
    RemoteBranch(usize), // index into remote branches
    Tag(usize),          // index into tags
    Stash(usize),        // index into stashes
    Worktree(usize),     // index into worktrees
    StagedFile(usize),   // index into staged files
    StagedDir(String),   // collapsed_dirs key for a staged directory row
    UnstagedFile(usize), // index into unstaged files
    UnstagedDir(String), // collapsed_dirs key for an unstaged directory row
}

/// What the keyboard cursor is on, in terms that outlive a refresh. The
/// cursor itself is a position in the flat row list, and every refresh
/// rebuilds that list.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CursorAnchor {
    section: SidebarSection,
    row: AnchorRow,
    /// Rows below the section's header, for staying put once the row is gone.
    offset: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AnchorRow {
    Header,
    /// A branch, remote or tag by name, or a directory by its key.
    Named(String),
    /// A changed file or a worktree.
    Path(PathBuf),
    Stash(git2::Oid),
}

/// Rows an expanded section keeps when several sections compete for the same
/// vertical space. A section whose content is shorter than this keeps its
/// content height instead.
const SIDEBAR_LIST_MIN_VISIBLE_ROWS: f32 = 3.0;
/// Viewport height assumed on the first frame, before the bounds tracker has
/// measured the panel.
const SIDEBAR_UNMEASURED_VIEWPORT_HEIGHT: f32 = 640.0;
/// Height of the "No tags"/"Working tree clean"-style placeholder rows.
const SIDEBAR_EMPTY_ROW_HEIGHT: f32 = 28.0;
/// Height of the rule between the ref sections and the file-change sections:
/// a 1px line plus 4px of margin above and below.
const SIDEBAR_SEPARATOR_HEIGHT: f32 = 9.0;
/// A worktree row holds two lines: 40px against the other rows' 24px.
const WORKTREE_ROW_HEIGHT_RATIO: f32 = 40.0 / 24.0;
const BRANCH_FILTER_POPOVER_WIDTH: f32 = 248.0;
const CHANGE_LIST_POPOVER_WIDTH: f32 = 200.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BranchAgeFilter {
    #[default]
    Any,
    SevenDays,
    ThirtyDays,
    NinetyDays,
    OneYear,
}

impl BranchAgeFilter {
    const OPTIONS: [Self; 5] = [
        Self::Any,
        Self::SevenDays,
        Self::ThirtyDays,
        Self::NinetyDays,
        Self::OneYear,
    ];

    /// The filter's label in the active language.
    fn label(self) -> SharedString {
        match self {
            Self::Any => t!("sidebar.age.any"),
            Self::SevenDays => t!("sidebar.age.seven_days"),
            Self::ThirtyDays => t!("sidebar.age.thirty_days"),
            Self::NinetyDays => t!("sidebar.age.ninety_days"),
            Self::OneYear => t!("sidebar.age.one_year"),
        }
    }

    fn max_age_seconds(self) -> Option<i64> {
        match self {
            Self::Any => None,
            Self::SevenDays => Some(7 * 24 * 60 * 60),
            Self::ThirtyDays => Some(30 * 24 * 60 * 60),
            Self::NinetyDays => Some(90 * 24 * 60 * 60),
            Self::OneYear => Some(365 * 24 * 60 * 60),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BranchFilterTarget {
    Local,
    Remote,
}

/// Which file-change list a control belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangeList {
    Staged,
    Unstaged,
}

/// A popover opened from a section header's options button. At most one is
/// open at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarPopover {
    BranchFilter(BranchFilterTarget),
    ChangeListOptions(ChangeList),
}

/// Whether a mouse press outside the open popover should close it.
///
/// A press on the open popover's own button is left to that button, which
/// toggles the popover closed; closing it here too would have the button's
/// click reopen it straight away.
fn outside_press_closes_popover(
    open: Option<SidebarPopover>,
    hovered_trigger: Option<SidebarPopover>,
) -> bool {
    open.is_some() && open != hovered_trigger
}

/// Heights of the virtualized section lists, in render order.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct SidebarListHeights {
    local_branches: f32,
    remotes: f32,
    remote_branches: f32,
    tags: f32,
    stashes: f32,
    worktrees: f32,
    staged: f32,
    unstaged: f32,
}

/// Splits `available_px` of list space across the expanded sidebar sections.
///
/// `desired_px` holds each list's content height (rows × row height) in render
/// order; a collapsed or empty section contributes `0.0` and stays at zero.
/// When everything fits, every list keeps its content height. Otherwise lists
/// that want less than an equal share keep their content height and release the
/// rest, repeatedly, until the lists still over their share split what is left —
/// never below `min_px`, so a tall section always keeps a usable viewport even
/// when many sections are open at once.
fn distribute_sidebar_list_heights(available_px: f32, desired_px: &[f32], min_px: f32) -> Vec<f32> {
    let mut heights = desired_px.to_vec();
    let total: f32 = desired_px.iter().sum();
    if total <= available_px {
        return heights;
    }

    let available = available_px.max(0.0);
    let mut content_sized = vec![false; desired_px.len()];
    loop {
        let flexible: Vec<usize> = (0..desired_px.len())
            .filter(|i| !content_sized[*i] && desired_px[*i] > 0.0)
            .collect();
        if flexible.is_empty() {
            break;
        }

        let taken: f32 = (0..desired_px.len())
            .filter(|i| content_sized[*i])
            .map(|i| heights[i])
            .sum();
        let share = ((available - taken) / flexible.len() as f32).max(min_px);

        let fitting: Vec<usize> = flexible
            .iter()
            .copied()
            .filter(|i| desired_px[*i] <= share)
            .collect();
        if fitting.is_empty() {
            for i in flexible {
                heights[i] = share;
            }
            break;
        }
        for i in fitting {
            content_sized[i] = true;
        }
    }

    heights
}

/// The left sidebar panel with branches, tags, stashes, and working tree status.
pub struct Sidebar {
    expanded_sections: Vec<SidebarSection>,
    // The lists are reference-counted because every render hands them to the
    // virtualized list closures: a refcount bump rather than a deep copy of
    // every branch per frame on a repository with thousands of refs.
    tags: Rc<Vec<TagInfo>>,
    remotes: Rc<Vec<RemoteInfo>>,
    stashes: Rc<Vec<StashEntry>>,
    worktrees: Rc<Vec<WorktreeInfo>>,
    staged: Rc<Vec<FileStatus>>,
    unstaged: Rc<Vec<FileStatus>>,
    selected_file: Option<(String, bool)>,
    /// Currently selected stash (persists after click for visual highlight).
    selected_stash: Option<git2::Oid>,
    /// Currently selected tag name (persists after click for visual highlight).
    selected_tag: Option<String>,
    /// Currently selected worktree index (persists after click for visual highlight).
    selected_worktree: Option<usize>,
    /// Tracks which directory groups are collapsed in the file change sections.
    /// Key is "staged:<dir>" or "unstaged:<dir>".
    collapsed_dirs: HashSet<String>,
    /// Change kinds hidden from the Staged section. Empty means "show all";
    /// each kind in the set is filtered out of the list. Toggled by clicking the
    /// header chips; ephemeral (per-session) state.
    staged_hidden_kinds: HashSet<FileChangeKind>,
    /// Change kinds hidden from the Unstaged section (e.g. clicking the `?` chip
    /// hides untracked files). Empty means "show all". Ephemeral, toggled via
    /// the header chips.
    unstaged_hidden_kinds: HashSet<FileChangeKind>,
    /// Focus handle for keyboard navigation.
    focus_handle: FocusHandle,
    /// Redraws the sidebar when focus enters or leaves it; made on first draw.
    focus_subscriptions: Vec<Subscription>,
    /// The section whose header the user just toggled, and when. Its chevron
    /// turns to the new state; every other chevron is drawn at rest, so a
    /// header that mounts already open (switching tabs, a refresh) never
    /// animates on its own.
    chevron_turn: Option<(SidebarSection, std::time::Instant)>,
    /// Index into the flat navigable items list for keyboard nav.
    keyboard_index: Option<usize>,
    /// The row that index stood for when it was last set, so a refresh that
    /// moves rows moves the cursor with its row.
    cursor_anchor: Option<CursorAnchor>,
    /// Pre-partitioned local branches (rebuilt in update_branches).
    local_branches: Rc<Vec<BranchInfo>>,
    /// Pre-partitioned remote branches (rebuilt in update_branches).
    remote_branches: Rc<Vec<BranchInfo>>,
    /// Cached file tree for staged changes (rebuilt in update_status).
    cached_staged_tree: FileTreeNode,
    /// Cached file tree for unstaged changes (rebuilt in update_status).
    cached_unstaged_tree: FileTreeNode,
    /// Flattened staged file tree for virtualized `uniform_list` rendering.
    flattened_staged: Rc<Vec<FlatFileItem>>,
    /// Flattened unstaged file tree for virtualized `uniform_list` rendering.
    flattened_unstaged: Rc<Vec<FlatFileItem>>,
    /// Flattened local branches for virtualized `uniform_list` rendering.
    flattened_local_branches: Rc<Vec<usize>>,
    /// Flattened remote branches for virtualized `uniform_list` rendering.
    flattened_remote_branches: Rc<Vec<usize>>,
    /// Flattened tags for virtualized `uniform_list` rendering.
    flattened_tags: Rc<Vec<usize>>,
    /// Flattened stashes for virtualized `uniform_list` rendering.
    flattened_stashes: Rc<Vec<usize>>,
    /// Flattened worktrees for virtualized `uniform_list` rendering.
    flattened_worktrees: Rc<Vec<usize>>,
    /// Flattened remotes for virtualized `uniform_list` rendering.
    flattened_remotes: Rc<Vec<usize>>,
    /// Cached flat list of navigable items for keyboard navigation.
    cached_nav_items: Vec<SidebarItem>,
    /// Current branch filter text (case-insensitive substring).
    branch_filter: String,
    /// Editor entity backing the branch filter input.
    branch_filter_editor: Entity<TextInput>,
    /// Name filter and editor for remote-tracking branches.
    remote_branch_filter: String,
    remote_branch_filter_editor: Entity<TextInput>,
    /// Date ranges use each branch tip's last commit time.
    local_branch_age_filter: BranchAgeFilter,
    remote_branch_age_filter: BranchAgeFilter,
    /// The header popover currently shown, if any.
    open_popover: Option<SidebarPopover>,
    /// The header button under the pointer that opens a popover, if any.
    hovered_popover_trigger: Option<SidebarPopover>,
    /// Whether "My Branches" filter is active (show only branches authored by current user).
    my_branches_active: bool,
    /// Current user email for "My Branches" filtering.
    current_user_email: Option<String>,
    /// The right-click menu of a branch, stash or worktree row, while open.
    row_menu: Option<RowMenuState>,
    /// Worktrees that changed since the user last inspected or reviewed them.
    unseen_worktrees: HashSet<PathBuf>,
    /// Open pull requests by branch name, as `#N`, for the branch rows.
    pull_requests: HashMap<String, u64>,
    /// Cached bounds of the sidebar panel container (updated via on_allocate).
    container_bounds: Bounds<Pixels>,
    /// Scroll position of the whole panel, which scrolls once the sections no
    /// longer fit it even at their smallest.
    panel_scroll: ScrollHandle,
    /// Whether the panel had anything to scroll when it was last drawn. That
    /// is only known once the sections are laid out, so it is measured after
    /// each draw and decides whether the next one shows the panel's scrollbar.
    panel_overflows: bool,
    local_branches_scroll: UniformListScrollHandle,
    remotes_scroll: UniformListScrollHandle,
    remote_branches_scroll: UniformListScrollHandle,
    tags_scroll: UniformListScrollHandle,
    stashes_scroll: UniformListScrollHandle,
    worktrees_scroll: UniformListScrollHandle,
    staged_scroll: UniformListScrollHandle,
    unstaged_scroll: UniformListScrollHandle,
}

/// Pure filtering function: returns indices into `branches` whose names contain
/// `filter` (case-insensitive substring) and, if `current_user_email` is `Some`
/// and `my_branches` is true, also have a matching author email.
#[cfg(test)]
pub(crate) fn filter_local_branch_indices(
    branches: &[BranchInfo],
    filter: &str,
    my_branches: bool,
    current_user_email: Option<&str>,
) -> Vec<usize> {
    filter_branch_indices(
        branches,
        filter,
        BranchAgeFilter::Any,
        my_branches,
        current_user_email,
        Utc::now().timestamp(),
    )
}

fn filter_branch_indices(
    branches: &[BranchInfo],
    filter: &str,
    age_filter: BranchAgeFilter,
    my_branches: bool,
    current_user_email: Option<&str>,
    now: i64,
) -> Vec<usize> {
    let filter_lc = filter.to_lowercase();
    branches
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            let name_match = filter.is_empty() || b.name.to_lowercase().contains(&filter_lc);
            let author_match = if !my_branches {
                true
            } else {
                match (&b.author_email, current_user_email) {
                    (Some(ae), Some(ue)) => ae.eq_ignore_ascii_case(ue),
                    _ => false,
                }
            };
            let age_match = age_filter.max_age_seconds().is_none_or(|max_age| {
                b.last_commit_time
                    .is_some_and(|time| now.saturating_sub(time) <= max_age)
            });
            name_match && author_match && age_match
        })
        .map(|(i, _)| i)
        .collect()
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let expanded_sections = DEFAULT_EXPANDED_SECTIONS.to_vec();
        let cached_nav_items = vec![
            SidebarItem::SectionHeader(SidebarSection::LocalBranches),
            SidebarItem::SectionHeader(SidebarSection::Remotes),
            SidebarItem::SectionHeader(SidebarSection::RemoteBranches),
            SidebarItem::SectionHeader(SidebarSection::Tags),
            SidebarItem::SectionHeader(SidebarSection::Stashes),
            SidebarItem::SectionHeader(SidebarSection::Worktrees),
            SidebarItem::SectionHeader(SidebarSection::StagedChanges),
            SidebarItem::SectionHeader(SidebarSection::UnstagedChanges),
        ];

        let branch_filter_editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("sidebar.filter_branches.placeholder"));
            ti.set_compact(true);
            ti
        });
        let remote_branch_filter_editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("sidebar.filter_remote.placeholder"));
            ti.set_compact(true);
            ti
        });

        cx.subscribe(
            &branch_filter_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| {
                if let TextInputEvent::Changed(text) = event {
                    this.branch_filter = text.to_string();
                    this.rebuild_flattened_branches();
                    this.rebuild_nav_items();
                    cx.notify();
                }
            },
        )
        .detach();

        cx.subscribe(
            &remote_branch_filter_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| {
                if let TextInputEvent::Changed(text) = event {
                    this.remote_branch_filter = text.to_string();
                    this.rebuild_flattened_branches();
                    this.rebuild_nav_items();
                    cx.notify();
                }
            },
        )
        .detach();

        Self {
            expanded_sections,
            tags: Rc::default(),
            remotes: Rc::default(),
            stashes: Rc::default(),
            worktrees: Rc::default(),
            staged: Rc::default(),
            unstaged: Rc::default(),
            selected_file: None,
            selected_stash: None,
            selected_tag: None,
            selected_worktree: None,
            collapsed_dirs: HashSet::new(),
            staged_hidden_kinds: HashSet::new(),
            unstaged_hidden_kinds: HashSet::new(),
            focus_handle: cx.focus_handle(),
            focus_subscriptions: Vec::new(),
            chevron_turn: None,
            keyboard_index: None,
            cursor_anchor: None,
            local_branches: Rc::default(),
            remote_branches: Rc::default(),
            cached_staged_tree: FileTreeNode::default(),
            cached_unstaged_tree: FileTreeNode::default(),
            flattened_staged: Rc::default(),
            flattened_unstaged: Rc::default(),
            flattened_local_branches: Rc::default(),
            flattened_remote_branches: Rc::default(),
            flattened_tags: Rc::default(),
            flattened_stashes: Rc::default(),
            flattened_worktrees: Rc::default(),
            flattened_remotes: Rc::default(),
            cached_nav_items,
            branch_filter: String::new(),
            branch_filter_editor,
            remote_branch_filter: String::new(),
            remote_branch_filter_editor,
            local_branch_age_filter: BranchAgeFilter::Any,
            remote_branch_age_filter: BranchAgeFilter::Any,
            open_popover: None,
            hovered_popover_trigger: None,
            my_branches_active: false,
            current_user_email: None,
            row_menu: None,
            unseen_worktrees: HashSet::new(),
            pull_requests: HashMap::new(),
            container_bounds: Bounds::new(Point::new(px(0.), px(0.)), Size::new(px(0.), px(0.))),
            panel_scroll: ScrollHandle::new(),
            panel_overflows: false,
            local_branches_scroll: UniformListScrollHandle::new(),
            remotes_scroll: UniformListScrollHandle::new(),
            remote_branches_scroll: UniformListScrollHandle::new(),
            tags_scroll: UniformListScrollHandle::new(),
            stashes_scroll: UniformListScrollHandle::new(),
            worktrees_scroll: UniformListScrollHandle::new(),
            staged_scroll: UniformListScrollHandle::new(),
            unstaged_scroll: UniformListScrollHandle::new(),
        }
    }

    /// Returns the branch indices that pass the current branch filter and "My Branches" toggle.
    fn filtered_local_indices(&self, current_user_email: Option<&str>) -> Vec<usize> {
        filter_branch_indices(
            &self.local_branches,
            &self.branch_filter,
            self.local_branch_age_filter,
            self.my_branches_active,
            current_user_email,
            Utc::now().timestamp(),
        )
    }

    fn filtered_remote_indices(&self) -> Vec<usize> {
        filter_branch_indices(
            &self.remote_branches,
            &self.remote_branch_filter,
            self.remote_branch_age_filter,
            false,
            None,
            Utc::now().timestamp(),
        )
    }

    fn toggle_popover(
        &mut self,
        popover: SidebarPopover,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_popover == Some(popover) {
            self.close_popover(window, cx);
        } else {
            self.open_popover = Some(popover);
            if let SidebarPopover::BranchFilter(target) = popover {
                let editor = match target {
                    BranchFilterTarget::Local => &self.branch_filter_editor,
                    BranchFilterTarget::Remote => &self.remote_branch_filter_editor,
                };
                editor.update(cx, |editor, cx| editor.focus(window, cx));
            }
        }
        cx.notify();
    }

    /// Closes the open popover. The filter popover holds focus in its field,
    /// which goes away with it; the list takes focus back so the keys that
    /// opened the filter still reach the sidebar.
    fn close_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(popover) = self.open_popover.take() else {
            return false;
        };
        if matches!(popover, SidebarPopover::BranchFilter(_)) {
            self.focus_handle.focus(window, cx);
        }
        true
    }

    fn dismiss_popover_on_outside_press(&mut self, cx: &mut Context<Self>) {
        if outside_press_closes_popover(self.open_popover, self.hovered_popover_trigger) {
            self.open_popover = None;
            cx.notify();
        }
    }

    fn set_branch_age_filter(
        &mut self,
        target: BranchFilterTarget,
        filter: BranchAgeFilter,
        cx: &mut Context<Self>,
    ) {
        match target {
            BranchFilterTarget::Local => self.local_branch_age_filter = filter,
            BranchFilterTarget::Remote => self.remote_branch_age_filter = filter,
        }
        self.rebuild_flattened_branches();
        self.rebuild_nav_items();
        cx.notify();
    }

    fn clear_branch_filters(&mut self, target: BranchFilterTarget, cx: &mut Context<Self>) {
        match target {
            BranchFilterTarget::Local => {
                self.branch_filter.clear();
                self.local_branch_age_filter = BranchAgeFilter::Any;
                self.my_branches_active = false;
                self.branch_filter_editor
                    .update(cx, |editor, cx| editor.clear(cx));
            }
            BranchFilterTarget::Remote => {
                self.remote_branch_filter.clear();
                self.remote_branch_age_filter = BranchAgeFilter::Any;
                self.remote_branch_filter_editor
                    .update(cx, |editor, cx| editor.clear(cx));
            }
        }
        self.rebuild_flattened_branches();
        self.rebuild_nav_items();
        cx.notify();
    }

    /// Rebuild the cached navigable items list from current state.
    fn rebuild_nav_items(&mut self) {
        let is_expanded =
            |section: SidebarSection, expanded: &[SidebarSection]| expanded.contains(&section);

        let mut items = Vec::new();

        items.push(SidebarItem::SectionHeader(SidebarSection::LocalBranches));
        if is_expanded(SidebarSection::LocalBranches, &self.expanded_sections) {
            for &i in self.flattened_local_branches.iter() {
                items.push(SidebarItem::LocalBranch(i));
            }
        }

        items.push(SidebarItem::SectionHeader(SidebarSection::Remotes));
        if is_expanded(SidebarSection::Remotes, &self.expanded_sections) {
            for i in 0..self.remotes.len() {
                items.push(SidebarItem::Remote(i));
            }
        }

        items.push(SidebarItem::SectionHeader(SidebarSection::RemoteBranches));
        if is_expanded(SidebarSection::RemoteBranches, &self.expanded_sections) {
            for &i in self.flattened_remote_branches.iter() {
                items.push(SidebarItem::RemoteBranch(i));
            }
        }

        items.push(SidebarItem::SectionHeader(SidebarSection::Tags));
        if is_expanded(SidebarSection::Tags, &self.expanded_sections) {
            for i in 0..self.tags.len() {
                items.push(SidebarItem::Tag(i));
            }
        }

        items.push(SidebarItem::SectionHeader(SidebarSection::Stashes));
        if is_expanded(SidebarSection::Stashes, &self.expanded_sections) {
            for i in 0..self.stashes.len() {
                items.push(SidebarItem::Stash(i));
            }
        }

        items.push(SidebarItem::SectionHeader(SidebarSection::Worktrees));
        if is_expanded(SidebarSection::Worktrees, &self.expanded_sections) {
            for i in 0..self.worktrees.len() {
                items.push(SidebarItem::Worktree(i));
            }
        }

        items.push(SidebarItem::SectionHeader(SidebarSection::StagedChanges));
        if is_expanded(SidebarSection::StagedChanges, &self.expanded_sections) {
            for item in self.flattened_staged.iter() {
                match item {
                    FlatFileItem::File { file_idx, .. } => {
                        items.push(SidebarItem::StagedFile(*file_idx));
                    }
                    FlatFileItem::Dir { dir_key, .. } => {
                        items.push(SidebarItem::StagedDir(dir_key.clone()));
                    }
                }
            }
        }

        items.push(SidebarItem::SectionHeader(SidebarSection::UnstagedChanges));
        if is_expanded(SidebarSection::UnstagedChanges, &self.expanded_sections) {
            for item in self.flattened_unstaged.iter() {
                match item {
                    FlatFileItem::File { file_idx, .. } => {
                        items.push(SidebarItem::UnstagedFile(*file_idx));
                    }
                    FlatFileItem::Dir { dir_key, .. } => {
                        items.push(SidebarItem::UnstagedDir(dir_key.clone()));
                    }
                }
            }
        }

        self.cached_nav_items = items;
        self.reanchor_cursor();
    }

    /// Puts the keyboard cursor on row `index`.
    fn set_cursor(&mut self, index: usize) {
        self.keyboard_index = Some(index);
        self.cursor_anchor = self.anchor_at(index);
    }

    fn section_header_index(&self, section: SidebarSection) -> Option<usize> {
        self.cached_nav_items
            .iter()
            .position(|item| *item == SidebarItem::SectionHeader(section))
    }

    fn anchor_at(&self, index: usize) -> Option<CursorAnchor> {
        let (section, row) = match self.cached_nav_items.get(index)? {
            SidebarItem::SectionHeader(section) => (*section, AnchorRow::Header),
            SidebarItem::LocalBranch(i) => (
                SidebarSection::LocalBranches,
                AnchorRow::Named(self.local_branches.get(*i)?.name.clone()),
            ),
            SidebarItem::Remote(i) => (
                SidebarSection::Remotes,
                AnchorRow::Named(self.remotes.get(*i)?.name.clone()),
            ),
            SidebarItem::RemoteBranch(i) => (
                SidebarSection::RemoteBranches,
                AnchorRow::Named(self.remote_branches.get(*i)?.name.clone()),
            ),
            SidebarItem::Tag(i) => (
                SidebarSection::Tags,
                AnchorRow::Named(self.tags.get(*i)?.name.clone()),
            ),
            SidebarItem::Stash(i) => (
                SidebarSection::Stashes,
                AnchorRow::Stash(self.stashes.get(*i)?.oid),
            ),
            SidebarItem::Worktree(i) => (
                SidebarSection::Worktrees,
                AnchorRow::Path(self.worktrees.get(*i)?.path.clone()),
            ),
            SidebarItem::StagedFile(i) => (
                SidebarSection::StagedChanges,
                AnchorRow::Path(self.staged.get(*i)?.path.clone()),
            ),
            SidebarItem::StagedDir(key) => {
                (SidebarSection::StagedChanges, AnchorRow::Named(key.clone()))
            }
            SidebarItem::UnstagedFile(i) => (
                SidebarSection::UnstagedChanges,
                AnchorRow::Path(self.unstaged.get(*i)?.path.clone()),
            ),
            SidebarItem::UnstagedDir(key) => (
                SidebarSection::UnstagedChanges,
                AnchorRow::Named(key.clone()),
            ),
        };
        let header = self.section_header_index(section)?;
        Some(CursorAnchor {
            section,
            row,
            offset: index.saturating_sub(header),
        })
    }

    /// Whether `item` is the row `anchor` was taken from.
    fn is_anchored_row(&self, item: &SidebarItem, anchor: &CursorAnchor) -> bool {
        let named =
            |name: &str| matches!(&anchor.row, AnchorRow::Named(anchored) if anchored == name);
        let at_path =
            |path: &Path| matches!(&anchor.row, AnchorRow::Path(anchored) if anchored == path);
        match item {
            SidebarItem::SectionHeader(section) => {
                *section == anchor.section && anchor.row == AnchorRow::Header
            }
            SidebarItem::LocalBranch(i) => {
                anchor.section == SidebarSection::LocalBranches
                    && self
                        .local_branches
                        .get(*i)
                        .is_some_and(|branch| named(&branch.name))
            }
            SidebarItem::Remote(i) => {
                anchor.section == SidebarSection::Remotes
                    && self
                        .remotes
                        .get(*i)
                        .is_some_and(|remote| named(&remote.name))
            }
            SidebarItem::RemoteBranch(i) => {
                anchor.section == SidebarSection::RemoteBranches
                    && self
                        .remote_branches
                        .get(*i)
                        .is_some_and(|branch| named(&branch.name))
            }
            SidebarItem::Tag(i) => {
                anchor.section == SidebarSection::Tags
                    && self.tags.get(*i).is_some_and(|tag| named(&tag.name))
            }
            SidebarItem::Stash(i) => self
                .stashes
                .get(*i)
                .is_some_and(|stash| anchor.row == AnchorRow::Stash(stash.oid)),
            SidebarItem::Worktree(i) => {
                anchor.section == SidebarSection::Worktrees
                    && self
                        .worktrees
                        .get(*i)
                        .is_some_and(|worktree| at_path(&worktree.path))
            }
            SidebarItem::StagedFile(i) => {
                anchor.section == SidebarSection::StagedChanges
                    && self.staged.get(*i).is_some_and(|file| at_path(&file.path))
            }
            SidebarItem::StagedDir(key) => {
                anchor.section == SidebarSection::StagedChanges && named(key)
            }
            SidebarItem::UnstagedFile(i) => {
                anchor.section == SidebarSection::UnstagedChanges
                    && self
                        .unstaged
                        .get(*i)
                        .is_some_and(|file| at_path(&file.path))
            }
            SidebarItem::UnstagedDir(key) => {
                anchor.section == SidebarSection::UnstagedChanges && named(key)
            }
        }
    }

    /// Moves the cursor to wherever its row went in the rebuilt list. A row
    /// that is gone (staged, deleted, filtered out) leaves the cursor the same
    /// distance below its section's header, on whatever took its place, so
    /// staging one file after another walks down the list.
    fn reanchor_cursor(&mut self) {
        let Some(anchor) = self.cursor_anchor.take() else {
            return;
        };
        let index = self
            .cached_nav_items
            .iter()
            .position(|item| self.is_anchored_row(item, &anchor))
            .or_else(|| {
                let header = self.section_header_index(anchor.section)?;
                let rows = self.cached_nav_items[header + 1..]
                    .iter()
                    .take_while(|item| !matches!(item, SidebarItem::SectionHeader(_)))
                    .count();
                Some(header + anchor.offset.min(rows))
            });
        self.keyboard_index = index;
        self.cursor_anchor = index.and_then(|index| self.anchor_at(index));
    }

    /// Keep keyboard movement useful now that large sections have independent
    /// bounded list viewports. The outer sidebar still owns section-to-section
    /// scrolling, while this brings an off-screen row within its section into view.
    fn scroll_keyboard_row_into_view(&self) {
        let Some(selected_index) = self.keyboard_index else {
            return;
        };
        if selected_index >= self.cached_nav_items.len() {
            return;
        }
        let Some((section, row_index)) = self.cached_nav_items[..=selected_index]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, item)| match item {
                SidebarItem::SectionHeader(section) if index < selected_index => {
                    Some((*section, selected_index - index - 1))
                }
                SidebarItem::SectionHeader(_) => None,
                _ => None,
            })
        else {
            return;
        };

        let handle = match section {
            SidebarSection::LocalBranches => &self.local_branches_scroll,
            SidebarSection::Remotes => &self.remotes_scroll,
            SidebarSection::RemoteBranches => &self.remote_branches_scroll,
            SidebarSection::Tags => &self.tags_scroll,
            SidebarSection::Stashes => &self.stashes_scroll,
            SidebarSection::Worktrees => &self.worktrees_scroll,
            SidebarSection::StagedChanges => &self.staged_scroll,
            SidebarSection::UnstagedChanges => &self.unstaged_scroll,
        };
        handle.scroll_to_item(row_index, ScrollStrategy::Nearest);
    }

    /// Activate the currently selected keyboard item (Enter key).
    fn activate_keyboard_item(&mut self, cx: &mut Context<Self>) {
        let Some(idx) = self.keyboard_index else {
            return;
        };
        let Some(item) = self.cached_nav_items.get(idx).cloned() else {
            return;
        };

        match item {
            SidebarItem::SectionHeader(section) => {
                self.toggle_section(section, cx);
            }
            SidebarItem::LocalBranch(i) => {
                if let Some(branch) = self.local_branches.get(i) {
                    let checkouts = BranchCheckouts::new(&self.worktrees, self.selected_worktree);
                    cx.emit(if checkouts.is_current(branch) {
                        SidebarEvent::BranchSelected(branch.name.clone())
                    } else {
                        SidebarEvent::BranchCheckout(branch.name.clone())
                    });
                }
            }
            SidebarItem::Remote(i) => {
                if let Some(remote) = self.remotes.get(i) {
                    cx.emit(SidebarEvent::RemoteFetch(remote.name.clone()));
                }
            }
            SidebarItem::RemoteBranch(i) => {
                if let Some(branch) = self.remote_branches.get(i) {
                    cx.emit(SidebarEvent::BranchCheckout(branch.name.clone()));
                }
            }
            SidebarItem::Tag(i) => {
                if let Some(tag) = self.tags.get(i) {
                    cx.emit(SidebarEvent::TagSelected(tag.name.clone()));
                }
            }
            SidebarItem::Stash(i) => {
                if let Some(stash) = self.stashes.get(i) {
                    cx.emit(SidebarEvent::StashSelected(stash.oid));
                }
            }
            SidebarItem::Worktree(i) => {
                cx.emit(SidebarEvent::WorktreeSelected(i));
            }
            SidebarItem::StagedFile(i) => {
                if let Some(file) = self.staged.get(i) {
                    let path = file.path.display().to_string();
                    self.selected_file = Some((path.clone(), true));
                    cx.emit(Self::file_selection_event(path, true, file.kind));
                    cx.notify();
                }
            }
            SidebarItem::UnstagedFile(i) => {
                if let Some(file) = self.unstaged.get(i) {
                    let path = file.path.display().to_string();
                    self.selected_file = Some((path.clone(), false));
                    cx.emit(Self::file_selection_event(path, false, file.kind));
                    cx.notify();
                }
            }
            SidebarItem::StagedDir(dir_key) | SidebarItem::UnstagedDir(dir_key) => {
                cx.emit(SidebarEvent::ToggleDir(dir_key));
            }
        }
    }

    /// Handle keyboard events for sidebar navigation.
    /// Runs a keyboard command scoped to `Sidebar` or to the shared `List` group.
    fn dispatch_command(&mut self, cmd: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        if cmd == CommandId::FilterBranches {
            self.toggle_popover(
                SidebarPopover::BranchFilter(BranchFilterTarget::Local),
                window,
                cx,
            );
            return;
        }

        if self.cached_nav_items.is_empty() {
            cx.propagate();
            return;
        }

        let last = self.cached_nav_items.len().saturating_sub(1);
        match cmd {
            CommandId::Cancel => {
                if self.row_menu.take().is_some() || self.close_popover(window, cx) {
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }
            // Bounded section lists follow keyboard selection through their own
            // scroll handles; the outer sidebar still owns movement between
            // section viewports.
            CommandId::SelectPrev => {
                self.select_row(self.keyboard_index.map_or(0, |i| i.saturating_sub(1)), cx)
            }
            CommandId::SelectNext => {
                self.select_row(self.keyboard_index.map_or(0, |i| (i + 1).min(last)), cx)
            }
            CommandId::SelectFirst => self.select_row(0, cx),
            CommandId::SelectLast => self.select_row(last, cx),
            CommandId::Confirm => self.activate_keyboard_item(cx),
            CommandId::ToggleStageRow => self.toggle_stage_selected_row(cx),
            CommandId::DiscardRow => self.discard_selected_row(cx),
            // A command this view does not own falls through to the next handler
            // out, and finally to the focused text field.
            _ => cx.propagate(),
        }
    }

    /// Moves the keyboard selection and scrolls it into view.
    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.set_cursor(row);
        self.scroll_keyboard_row_into_view();
        cx.notify();
    }

    /// Stages the selected unstaged file, or unstages the selected staged one.
    fn toggle_stage_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected_nav_item() else {
            return;
        };
        match item {
            SidebarItem::StagedFile(i) => {
                if let Some(file) = self.staged.get(i) {
                    cx.emit(SidebarEvent::UnstageFile(file.path.display().to_string()));
                }
            }
            SidebarItem::UnstagedFile(i) => {
                if let Some(file) = self.unstaged.get(i) {
                    let path = file.path.display().to_string();
                    if file.kind == FileChangeKind::Conflicted {
                        cx.emit(SidebarEvent::ConflictFileSelected(path));
                    } else {
                        cx.emit(SidebarEvent::StageFile(path));
                    }
                }
            }
            _ => {}
        }
    }

    /// Discards the selected change, or deletes the selected branch, tag or stash.
    fn discard_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected_nav_item() else {
            return;
        };
        match item {
            SidebarItem::Tag(i) => {
                if let Some(tag) = self.tags.get(i) {
                    cx.emit(SidebarEvent::TagDelete(tag.name.clone()));
                }
            }
            SidebarItem::Stash(i) => {
                if let Some(stash) = self.stashes.get(i) {
                    cx.emit(SidebarEvent::StashDrop(stash.oid));
                }
            }
            SidebarItem::LocalBranch(i) => {
                if let Some(branch) = self.local_branches.get(i) {
                    let checkouts = BranchCheckouts::new(&self.worktrees, self.selected_worktree);
                    if !checkouts.is_current(branch) {
                        cx.emit(SidebarEvent::BranchDelete(branch.name.clone()));
                    }
                }
            }
            SidebarItem::UnstagedFile(i) => {
                if let Some(file) = self.unstaged.get(i) {
                    let path = file.path.display().to_string();
                    if file.kind == FileChangeKind::Conflicted {
                        cx.emit(SidebarEvent::ConflictFileSelected(path));
                    } else {
                        cx.emit(SidebarEvent::DiscardFile(path));
                    }
                }
            }
            _ => {}
        }
    }

    /// The nav item the keyboard selection points at, if any.
    fn selected_nav_item(&self) -> Option<SidebarItem> {
        self.cached_nav_items.get(self.keyboard_index?).cloned()
    }

    /// Focus the sidebar for keyboard navigation.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Check if the sidebar is currently focused.
    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    /// Set the current user email for "My Branches" filtering.
    pub fn set_current_user_email(&mut self, email: Option<&str>, cx: &mut Context<Self>) {
        let same = match (&self.current_user_email, email) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        if same {
            return;
        }
        self.current_user_email = email.map(String::from);
        self.rebuild_flattened_branches();
        self.rebuild_nav_items();
        cx.notify();
    }

    /// Rebuild flattened local and remote branches after filter or data changes.
    fn rebuild_flattened_branches(&mut self) {
        self.flattened_local_branches =
            Rc::new(self.filtered_local_indices(self.current_user_email.as_deref()));
        self.flattened_remote_branches = Rc::new(self.filtered_remote_indices());
    }

    pub fn update_branches(&mut self, branches: Vec<BranchInfo>, cx: &mut Context<Self>) {
        // Lowercase once per branch, not twice per comparison. A comparison
        // sort visits O(n log n) pairs, so the old form allocated two strings
        // for every one of them — on the order of a hundred thousand
        // allocations for a repository with a few thousand refs, on the main
        // thread, every time a refresh landed.
        let mut keyed: Vec<(BranchInfo, String)> = branches
            .into_iter()
            .map(|branch| {
                let key = branch.name.to_lowercase();
                (branch, key)
            })
            .collect();
        keyed.sort_by(|(a, a_key), (b, b_key)| {
            if a.is_remote != b.is_remote {
                return a.is_remote.cmp(&b.is_remote);
            }
            if a.is_head != b.is_head {
                return b.is_head.cmp(&a.is_head);
            }
            a_key.cmp(b_key)
        });
        let (local, remote): (Vec<_>, Vec<_>) = keyed
            .into_iter()
            .map(|(branch, _)| branch)
            .partition(|b| !b.is_remote);
        if *self.local_branches == local && *self.remote_branches == remote {
            return;
        }
        self.local_branches = Rc::new(local);
        self.remote_branches = Rc::new(remote);

        self.rebuild_flattened_branches();

        self.rebuild_nav_items();
        cx.notify();
    }

    pub fn update_tags(&mut self, mut tags: Vec<TagInfo>, cx: &mut Context<Self>) {
        tags.sort_by_key(|a| a.name.to_lowercase());
        if *self.tags == tags {
            return;
        }
        self.flattened_tags = Rc::new((0..tags.len()).collect());
        self.tags = Rc::new(tags);
        self.rebuild_nav_items();

        cx.notify();
    }

    pub fn update_remotes(&mut self, remotes: Vec<RemoteInfo>, cx: &mut Context<Self>) {
        if *self.remotes == remotes {
            return;
        }
        self.flattened_remotes = Rc::new((0..remotes.len()).collect());
        self.remotes = Rc::new(remotes);
        self.rebuild_nav_items();

        cx.notify();
    }

    pub fn update_stashes(&mut self, stashes: Vec<StashEntry>, cx: &mut Context<Self>) {
        if *self.stashes == stashes {
            return;
        }
        self.flattened_stashes = Rc::new((0..stashes.len()).collect());
        self.selected_stash = self
            .selected_stash
            .filter(|oid| stashes.iter().any(|stash| stash.oid == *oid));
        self.stashes = Rc::new(stashes);
        // An open stash menu sits beside the row it was opened on, and the rows
        // have just moved.
        if matches!(
            self.row_menu,
            Some(RowMenuState {
                target: RowMenuTarget::Stash(_),
                ..
            })
        ) {
            self.row_menu = None;
        }
        self.rebuild_nav_items();

        cx.notify();
    }

    pub fn update_worktrees(&mut self, worktrees: Vec<WorktreeInfo>, cx: &mut Context<Self>) {
        if *self.worktrees == worktrees {
            return;
        }
        let previously_selected_path = self.selected_worktree.and_then(|index| {
            self.worktrees
                .get(index)
                .map(|worktree| worktree.path.clone())
        });
        self.worktrees = Rc::new(worktrees);
        self.selected_worktree = previously_selected_path.and_then(|path| {
            self.worktrees
                .iter()
                .position(|worktree| worktree.path == path)
        });
        self.flattened_worktrees = Rc::new((0..self.worktrees.len()).collect());
        self.rebuild_nav_items();

        cx.notify();
    }

    /// Marks the worktrees at `paths` as changed since the user last looked.
    pub fn set_unseen_worktrees(&mut self, paths: HashSet<PathBuf>, cx: &mut Context<Self>) {
        if self.unseen_worktrees != paths {
            self.unseen_worktrees = paths;
            cx.notify();
        }
    }

    /// The open pull request of each branch, by branch name, for its `#N`.
    pub fn set_pull_requests(
        &mut self,
        pull_requests: HashMap<String, u64>,
        cx: &mut Context<Self>,
    ) {
        if self.pull_requests != pull_requests {
            self.pull_requests = pull_requests;
            cx.notify();
        }
    }

    pub fn set_selected_worktree_by_path(&mut self, path: Option<&Path>, cx: &mut Context<Self>) {
        let next = path.and_then(|path| {
            self.worktrees
                .iter()
                .position(|worktree| worktree.path == path)
        });
        if self.selected_worktree != next {
            self.selected_worktree = next;
            cx.notify();
        }
    }

    pub fn update_status(
        &mut self,
        staged: Vec<FileStatus>,
        unstaged: Vec<FileStatus>,
        cx: &mut Context<Self>,
    ) {
        log::debug!(
            "Sidebar::update_status: staged={} unstaged={}",
            staged.len(),
            unstaged.len()
        );
        if *self.staged == staged && *self.unstaged == unstaged {
            return;
        }
        self.staged = Rc::new(staged);
        self.unstaged = Rc::new(unstaged);
        self.rebuild_change_trees();

        self.rebuild_flattened_branches();

        self.rebuild_nav_items();
        cx.notify();
    }

    fn is_expanded(&self, section: SidebarSection) -> bool {
        self.expanded_sections.contains(&section)
    }

    fn toggle_section(&mut self, section: SidebarSection, cx: &mut Context<Self>) {
        self.chevron_turn = Some((section, std::time::Instant::now()));
        if let Some(pos) = self.expanded_sections.iter().position(|s| *s == section) {
            self.expanded_sections.remove(pos);
        } else {
            self.expanded_sections.push(section);
        }
        self.rebuild_nav_items();
        cx.emit(SidebarEvent::SectionsChanged(self.expanded_section_ids()));
        cx.notify();
    }

    /// The open sections, by the ids a workspace layout saves them under.
    pub(crate) fn expanded_section_ids(&self) -> Vec<String> {
        self.expanded_sections
            .iter()
            .map(|section| section.id().to_string())
            .collect()
    }

    /// Opens the sections saved as `ids`, or the default ones for `None`.
    pub(crate) fn set_expanded_section_ids(
        &mut self,
        ids: Option<&[String]>,
        cx: &mut Context<Self>,
    ) {
        let sections = match ids {
            Some(ids) => sections_from_ids(ids),
            None => DEFAULT_EXPANDED_SECTIONS.to_vec(),
        };
        if sections != self.expanded_sections {
            self.expanded_sections = sections;
            self.rebuild_nav_items();
            cx.notify();
        }
    }

    pub(crate) fn toggle_dir(&mut self, prefix: &str, dir: &str, cx: &mut Context<Self>) {
        let key = format!("{}:{}", prefix, dir);
        if self.collapsed_dirs.contains(&key) {
            self.collapsed_dirs.remove(&key);
        } else {
            self.collapsed_dirs.insert(key);
        }

        // Re-flatten to reflect the new collapse state. The cached trees are
        // unchanged by a collapse toggle, so only the flattened lists rebuild.
        self.reflatten_change_trees();

        // Keyboard navigation items mirror the flattened file lists, so rebuild
        // them to keep the cursor index aligned with the new collapse state.
        self.rebuild_nav_items();

        cx.notify();
    }

    /// Rebuild the cached staged/unstaged file trees from the current file
    /// lists (honoring the active per-section kind filters) and re-derive their
    /// flattened representations. Call when the underlying file data or a kind
    /// filter changes.
    fn rebuild_change_trees(&mut self) {
        let started = Instant::now();
        self.prune_hidden_kinds();
        self.cached_staged_tree = Self::build_file_tree(&self.staged, &self.staged_hidden_kinds);
        self.cached_unstaged_tree =
            Self::build_file_tree(&self.unstaged, &self.unstaged_hidden_kinds);
        self.reflatten_change_trees();
        let elapsed = started.elapsed();
        if elapsed >= Duration::from_millis(8) {
            log::debug!(
                "Sidebar change-tree preparation took {:?} ({} staged, {} unstaged, {} visible rows)",
                elapsed,
                self.staged.len(),
                self.unstaged.len(),
                self.flattened_staged.len() + self.flattened_unstaged.len()
            );
        }
    }

    /// Drop any hidden kind that no longer has a file in its section. Without
    /// this, hiding a kind and then staging away its last file would leave the
    /// kind pinned as hidden with no chip left to restore it — so if those files
    /// reappear later they would stay invisible with no way to unhide them.
    fn prune_hidden_kinds(&mut self) {
        if !self.staged_hidden_kinds.is_empty() {
            let present: HashSet<FileChangeKind> = self.staged.iter().map(|f| f.kind).collect();
            self.staged_hidden_kinds
                .retain(|kind| present.contains(kind));
        }
        if !self.unstaged_hidden_kinds.is_empty() {
            let present: HashSet<FileChangeKind> = self.unstaged.iter().map(|f| f.kind).collect();
            self.unstaged_hidden_kinds
                .retain(|kind| present.contains(kind));
        }
    }

    /// Re-derive the flattened staged/unstaged lists from the cached trees,
    /// honoring the current directory collapse state. The cached trees are left
    /// untouched, so this is the cheap path for collapse toggles.
    fn reflatten_change_trees(&mut self) {
        let mut staged = Vec::new();
        Self::flatten_tree(
            &self.cached_staged_tree,
            "staged",
            "",
            0,
            &mut staged,
            &self.collapsed_dirs,
        );
        self.flattened_staged = Rc::new(staged);
        let mut unstaged = Vec::new();
        Self::flatten_tree(
            &self.cached_unstaged_tree,
            "unstaged",
            "",
            0,
            &mut unstaged,
            &self.collapsed_dirs,
        );
        self.flattened_unstaged = Rc::new(unstaged);
    }

    /// Toggle the visibility of a change kind in the given changes section.
    /// Every kind is shown by default; clicking its chip hides that kind, and
    /// clicking again restores it. Hidden kinds combine, so e.g. hiding `?`
    /// removes untracked files while leaving everything else visible. State is
    /// per-session only.
    fn toggle_kind_visibility(
        &mut self,
        section: SidebarSection,
        kind: FileChangeKind,
        cx: &mut Context<Self>,
    ) {
        let hidden = match section {
            SidebarSection::StagedChanges => &mut self.staged_hidden_kinds,
            SidebarSection::UnstagedChanges => &mut self.unstaged_hidden_kinds,
            _ => return,
        };
        if !hidden.remove(&kind) {
            hidden.insert(kind);
        }
        self.rebuild_change_trees();
        self.rebuild_nav_items();
        cx.notify();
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

    /// Selects a changed file and shows it, as clicking its row does.
    pub(crate) fn select_file(&mut self, path: &str, staged: bool, cx: &mut Context<Self>) {
        let files = if staged { &self.staged } else { &self.unstaged };
        let Some(kind) = files
            .iter()
            .find(|file| file.path == std::path::Path::new(path))
            .map(|file| file.kind)
        else {
            return;
        };
        self.selected_file = Some((path.to_string(), staged));
        cx.emit(Self::file_selection_event(path.to_string(), staged, kind));
        cx.notify();
    }

    /// Unmarks the changed file, when something else is shown in its place.
    pub(crate) fn clear_selected_file(&mut self, cx: &mut Context<Self>) {
        if self.selected_file.take().is_some() {
            cx.notify();
        }
    }

    fn file_selection_event(path: String, staged: bool, kind: FileChangeKind) -> SidebarEvent {
        if !staged && kind == FileChangeKind::Conflicted {
            SidebarEvent::ConflictFileSelected(path)
        } else {
            SidebarEvent::FileSelected { path, staged }
        }
    }

    /// Color for a file row's name label. Untracked files recede while tracked
    /// changes use the same high-contrast semantic color as their status icon.
    fn file_name_color(kind: FileChangeKind) -> Color {
        match kind {
            FileChangeKind::Untracked => Color::Muted,
            tracked => Self::file_change_color(tracked),
        }
    }

    /// Human-readable name for a change kind, used in tooltips.
    fn kind_display_name(kind: FileChangeKind) -> SharedString {
        match kind {
            FileChangeKind::Added => t!("sidebar.kind.added"),
            FileChangeKind::Modified => t!("sidebar.kind.modified"),
            FileChangeKind::Deleted => t!("sidebar.kind.deleted"),
            FileChangeKind::Renamed => t!("sidebar.kind.renamed"),
            FileChangeKind::Copied => t!("sidebar.kind.copied"),
            FileChangeKind::TypeChange => t!("sidebar.kind.type_changed"),
            FileChangeKind::Untracked => t!("sidebar.kind.untracked"),
            FileChangeKind::Conflicted => t!("sidebar.kind.conflicted"),
        }
    }

    /// Render one interactive change-kind chip for a changes section header.
    /// The chip doubles as a count (`?2`) and a visibility toggle: every kind
    /// is shown by default, and clicking a chip hides that kind from the list.
    /// A hidden chip is dimmed and struck through.
    fn kind_chip(
        &self,
        section: SidebarSection,
        kind: FileChangeKind,
        count: usize,
        hidden: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.colors();
        let border = colors.border_variant;
        let hover_bg = colors.ghost_element_hover;
        let text: SharedString = format!("{}{}", kind.short_code(), count).into();
        let prefix = match section {
            SidebarSection::StagedChanges => "staged",
            _ => "unstaged",
        };
        let id = SharedString::from(format!("{}-kind-chip-{}", prefix, kind.short_code()));
        let name = Self::kind_display_name(kind);
        let tooltip = if hidden {
            t!("sidebar.kind_chip.show.tooltip", kind = name)
        } else {
            t!("sidebar.kind_chip.hide.tooltip", kind = name)
        };

        div()
            .id(id)
            .h_flex()
            .h(px(16.))
            .px(px(4.))
            .rounded_small()
            .border_1()
            .border_color(border)
            .when(hidden, |el| el.opacity(0.45))
            .hover(move |s| s.bg(hover_bg))
            .cursor_pointer()
            .tooltip(Tooltip::text(tooltip))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.toggle_kind_visibility(section, kind, cx);
            }))
            .child({
                let label = Label::new(text).size(LabelSize::XSmall).color(if hidden {
                    Color::Muted
                } else {
                    Self::file_change_color(kind)
                });
                if hidden {
                    label.strikethrough()
                } else {
                    label
                }
            })
    }

    fn file_kind_counts(files: &[FileStatus]) -> HashMap<FileChangeKind, usize> {
        let mut counts: HashMap<FileChangeKind, usize> = HashMap::new();
        for file in files {
            *counts.entry(file.kind).or_insert(0) += 1;
        }
        counts
    }

    /// Build the directory tree for a set of file changes. Files whose kind is
    /// in `hidden` are skipped; the original index into `files` is preserved for
    /// every retained file, so downstream `file_idx` lookups into the unfiltered
    /// `staged`/`unstaged` slices stay valid.
    fn build_file_tree(files: &[FileStatus], hidden: &HashSet<FileChangeKind>) -> FileTreeNode {
        let mut root = FileTreeNode::default();
        for (idx, file) in files.iter().enumerate() {
            if hidden.contains(&file.kind) {
                continue;
            }
            let mut node = &mut root;
            if let Some(parent) = file.path.parent() {
                for component in parent.iter().filter_map(|part| part.to_str()) {
                    if component.is_empty() {
                        continue;
                    }
                    node = node.children.entry(component.to_string()).or_default();
                }
            }
            node.file_indices.push(idx);
        }
        Self::sort_file_tree(&mut root, files);
        Self::compute_file_counts(&mut root);
        root
    }

    /// Flatten a file tree into a list, respecting the current collapsed state.
    /// Directories whose keys are in `collapsed_dirs` have their children skipped.
    /// File items store the original `file_idx`; directory items store the full
    /// `collapsed_dirs` key and the number of descendant files.
    fn flatten_tree(
        node: &FileTreeNode,
        prefix: &str,
        parent_path: &str,
        depth: usize,
        items: &mut Vec<FlatFileItem>,
        collapsed_dirs: &HashSet<String>,
    ) {
        let indent = px(ROW_INSET + depth as f32 * TREE_INDENT_STEP);

        // Emit file rows first.
        for &file_idx in &node.file_indices {
            items.push(FlatFileItem::File { file_idx, indent });
        }

        // Then emit directories (pre-order: dir before its children).
        for (dir_name, child) in &node.children {
            let full_dir = if parent_path.is_empty() {
                dir_name.clone()
            } else {
                format!("{}/{}", parent_path, dir_name)
            };

            // Coalesce single-child directories for a cleaner tree.
            let mut display_label = format!("{}/", dir_name);
            let mut display_node = child;
            let mut display_full_dir = full_dir;
            while display_node.file_indices.is_empty() && display_node.children.len() == 1 {
                let Some((next_name, next_child)) = display_node.children.iter().next() else {
                    break;
                };
                display_full_dir = format!("{}/{}", display_full_dir, next_name);
                display_label = format!("{}/{}/", display_label.trim_end_matches("/"), next_name);
                display_node = next_child;
            }
            let display_key = format!("{}:{}", prefix, display_full_dir);
            let display_collapsed = collapsed_dirs.contains(&display_key);

            items.push(FlatFileItem::Dir {
                dir_key: display_key,
                label: SharedString::from(display_label),
                file_count: display_node.file_count,
                collapsed: display_collapsed,
                indent,
            });

            // Recurse into children only if not collapsed.
            if !display_collapsed {
                Self::flatten_tree(
                    display_node,
                    prefix,
                    &display_full_dir,
                    depth + 1,
                    items,
                    collapsed_dirs,
                );
            }
        }
    }

    /// Recursively compute `file_count` for each node (post-order).
    fn compute_file_counts(node: &mut FileTreeNode) {
        for child in node.children.values_mut() {
            Self::compute_file_counts(child);
        }
        node.file_count =
            node.file_indices.len() + node.children.values().map(|c| c.file_count).sum::<usize>();
    }

    fn sort_file_tree(node: &mut FileTreeNode, files: &[FileStatus]) {
        node.file_indices.sort_by(|&a, &b| {
            let a_name = files[a]
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            let b_name = files[b]
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            a_name.to_lowercase().cmp(&b_name.to_lowercase())
        });
        for child in node.children.values_mut() {
            Self::sort_file_tree(child, files);
        }
    }

    #[cfg(test)]
    fn file_tree_file_count(node: &FileTreeNode) -> usize {
        node.file_indices.len()
            + node
                .children
                .values()
                .map(Self::file_tree_file_count)
                .sum::<usize>()
    }

    /// Height of everything in the sidebar that is not a virtualized list:
    /// the eight section headers, placeholder rows of expanded-but-empty
    /// sections, and the separator. The change lists have no placeholder: an
    /// empty one is just its header.
    fn chrome_height(&self, item_h: f32) -> f32 {
        let mut chrome = 8.0 * item_h + SIDEBAR_SEPARATOR_HEIGHT;

        let placeholders = [
            (
                SidebarSection::LocalBranches,
                self.flattened_local_branches.is_empty(),
            ),
            (SidebarSection::Remotes, self.remotes.is_empty()),
            (
                SidebarSection::RemoteBranches,
                self.flattened_remote_branches.is_empty(),
            ),
            (SidebarSection::Tags, self.tags.is_empty()),
            (SidebarSection::Stashes, self.stashes.is_empty()),
            (SidebarSection::Worktrees, self.worktrees.is_empty()),
        ];
        for (section, is_empty) in placeholders {
            if is_empty && self.is_expanded(section) {
                chrome += SIDEBAR_EMPTY_ROW_HEIGHT;
            }
        }

        chrome
    }

    /// Sizes every expanded section list so the sections together fill the
    /// sidebar viewport. Each list asks for all of its rows: a list that fits
    /// shows them all, and only lists that do not fit share what is left and
    /// scroll. A fixed row count per section left a branch list scrolling
    /// above empty sidebar.
    fn plan_list_heights(&self, item_h: f32) -> SidebarListHeights {
        let rows = |section: SidebarSection, count: usize| -> f32 {
            if !self.is_expanded(section) {
                return 0.0;
            }
            count as f32 * item_h
        };

        let desired = [
            rows(
                SidebarSection::LocalBranches,
                self.flattened_local_branches.len(),
            ),
            rows(SidebarSection::Remotes, self.flattened_remotes.len()),
            rows(
                SidebarSection::RemoteBranches,
                self.flattened_remote_branches.len(),
            ),
            rows(SidebarSection::Tags, self.flattened_tags.len()),
            rows(SidebarSection::Stashes, self.stashes.len()),
            // Worktree rows are two lines tall.
            rows(SidebarSection::Worktrees, self.flattened_worktrees.len())
                * WORKTREE_ROW_HEIGHT_RATIO,
            rows(SidebarSection::StagedChanges, self.flattened_staged.len()),
            rows(
                SidebarSection::UnstagedChanges,
                self.flattened_unstaged.len(),
            ),
        ];

        let viewport = f32::from(self.container_bounds.size.height);
        let viewport = if viewport > 0.0 {
            viewport
        } else {
            SIDEBAR_UNMEASURED_VIEWPORT_HEIGHT
        };
        let available = viewport - self.chrome_height(item_h);
        let heights = distribute_sidebar_list_heights(
            available,
            &desired,
            SIDEBAR_LIST_MIN_VISIBLE_ROWS * item_h,
        );

        SidebarListHeights {
            local_branches: heights[0],
            remotes: heights[1],
            remote_branches: heights[2],
            tags: heights[3],
            stashes: heights[4],
            worktrees: heights[5],
            staged: heights[6],
            unstaged: heights[7],
        }
    }

    /// A section header's options button, with the popover it opens anchored
    /// below it while open.
    fn render_popover_trigger(
        &self,
        popover: SidebarPopover,
        id: &'static str,
        tooltip: SharedString,
        highlighted: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_open = self.open_popover == Some(popover);
        div()
            .id(ElementId::Name(format!("{id}-trigger").into()))
            .relative()
            // Keeps the press from reaching the section header, which would
            // expand or collapse the section.
            .on_mouse_down(
                MouseButton::Left,
                |_: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                },
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, _| {
                if *hovered {
                    this.hovered_popover_trigger = Some(popover);
                } else if this.hovered_popover_trigger == Some(popover) {
                    this.hovered_popover_trigger = None;
                }
            }))
            .child(
                IconButton::new(id, IconName::MoreHorizontal)
                    .size(ButtonSize::Compact)
                    .color(if highlighted {
                        Color::Accent
                    } else {
                        Color::Muted
                    })
                    .tooltip(tooltip)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.toggle_popover(popover, window, cx);
                    })),
            )
            .when(is_open, |el| {
                // Deferred so it paints above the rest of the window and is not
                // clipped by the sidebar's scroll area; pinned to the button's
                // bottom-right corner so it opens beneath whichever header owns it.
                el.child(
                    div().absolute().top(relative(1.)).right_0().child(deferred(
                        anchored()
                            .anchor(Anchor::TopRight)
                            .snap_to_window_with_margin(px(8.))
                            .child(div().pt(px(4.)).child(
                                self.render_popover(popover, cx).enter_from_with(
                                    "sidebar-popover-entrance",
                                    EnterFrom::Above,
                                    MotionDuration::Fast,
                                ),
                            )),
                    )),
                )
            })
    }

    fn render_popover(
        &self,
        popover: SidebarPopover,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        match popover {
            SidebarPopover::BranchFilter(target) => self.render_branch_filter_popover(target, cx),
            SidebarPopover::ChangeListOptions(list) => self.render_change_list_popover(list, cx),
        }
    }

    /// The frame shared by header popovers. A press anywhere outside it closes
    /// it, including in other panels.
    fn popover_frame(
        &self,
        id: &'static str,
        width: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .occlude()
            .w(px(width))
            .v_flex()
            .gap_1p5()
            .p_2()
            .elevation_2(cx)
            .on_mouse_down(
                MouseButton::Left,
                |_: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                },
            )
            .on_mouse_move(|_: &MouseMoveEvent, _: &mut Window, cx: &mut App| {
                cx.stop_propagation();
            })
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.dismiss_popover_on_outside_press(cx);
            }))
    }

    fn render_branch_filter_popover(
        &self,
        target: BranchFilterTarget,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let selected_bg = cx.colors().ghost_element_selected;
        let hover_bg = cx.colors().ghost_element_hover;
        let (title, editor, active_age, filters_active) = match target {
            BranchFilterTarget::Local => (
                t!("sidebar.branch_filters"),
                self.branch_filter_editor.clone(),
                self.local_branch_age_filter,
                !self.branch_filter.is_empty()
                    || self.my_branches_active
                    || self.local_branch_age_filter != BranchAgeFilter::Any,
            ),
            BranchFilterTarget::Remote => (
                t!("sidebar.remote_filters"),
                self.remote_branch_filter_editor.clone(),
                self.remote_branch_age_filter,
                !self.remote_branch_filter.is_empty()
                    || self.remote_branch_age_filter != BranchAgeFilter::Any,
            ),
        };
        let weak = cx.weak_entity();
        let mut popover = self
            .popover_frame("branch-filter-popover", BRANCH_FILTER_POPOVER_WIDTH, cx)
            .child(
                Label::new(title)
                    .size(LabelSize::XSmall)
                    .color(Color::Default),
            )
            .child(
                Label::new(t!("common.name"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(div().w_full().child(editor))
            .child(
                Label::new(t!("sidebar.sort.last_used"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );

        for (index, age_filter) in BranchAgeFilter::OPTIONS.into_iter().enumerate() {
            let selected = age_filter == active_age;
            let weak = weak.clone();
            popover = popover.child(
                div()
                    .id(ElementId::NamedInteger(
                        "branch-age-filter".into(),
                        index as u64,
                    ))
                    .h_flex()
                    .w_full()
                    .h(rgitui_theme::rems_from_px(24.))
                    .px_2()
                    .gap_1()
                    .items_center()
                    .rounded_medium()
                    .when(selected, |el| el.bg(selected_bg))
                    .hover(move |el| el.bg(hover_bg))
                    .cursor_pointer()
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        weak.update(cx, |this, cx| {
                            this.set_branch_age_filter(target, age_filter, cx);
                        })
                        .ok();
                    })
                    .child(div().w(px(14.)).flex_shrink_0().when(selected, |el| {
                        el.child(
                            rgitui_ui::Icon::new(IconName::Check)
                                .size(rgitui_ui::IconSize::XSmall)
                                .color(Color::Accent),
                        )
                    }))
                    .child(
                        Label::new(age_filter.label())
                            .size(LabelSize::XSmall)
                            .color(if selected {
                                Color::Accent
                            } else {
                                Color::Default
                            }),
                    ),
            );
        }

        if target == BranchFilterTarget::Local {
            let weak = weak.clone();
            popover = popover.child(
                div()
                    .id("my-branches-filter")
                    .h_flex()
                    .w_full()
                    .h(rgitui_theme::rems_from_px(26.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .rounded_medium()
                    .when(self.my_branches_active, |el| el.bg(selected_bg))
                    .hover(move |el| el.bg(hover_bg))
                    .cursor_pointer()
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        weak.update(cx, |this, cx| {
                            this.my_branches_active = !this.my_branches_active;
                            this.rebuild_flattened_branches();
                            this.rebuild_nav_items();
                            cx.notify();
                        })
                        .ok();
                    })
                    .child(
                        rgitui_ui::Icon::new(IconName::User)
                            .size(rgitui_ui::IconSize::XSmall)
                            .color(if self.my_branches_active {
                                Color::Accent
                            } else {
                                Color::Muted
                            }),
                    )
                    .child(
                        Label::new(t!("sidebar.only_mine"))
                            .size(LabelSize::XSmall)
                            .color(Color::Default),
                    ),
            );
        }

        let weak = weak.clone();
        popover = popover.child(
            div().w_full().flex().justify_end().child(
                Button::new("clear-branch-filters", t!("common.clear"))
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .disabled(!filters_active)
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        weak.update(cx, |this, cx| {
                            this.clear_branch_filters(target, cx);
                        })
                        .ok();
                    }),
            ),
        );

        popover
    }

    fn render_change_list_popover(
        &self,
        list: ChangeList,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let enabled = cx
            .global::<SettingsState>()
            .settings()
            .show_change_line_stats;
        let title = match list {
            ChangeList::Staged => t!("sidebar.staged_files"),
            ChangeList::Unstaged => t!("sidebar.unstaged_files"),
        };
        let weak = cx.weak_entity();
        self.popover_frame("change-list-popover", CHANGE_LIST_POPOVER_WIDTH, cx)
            .child(
                Label::new(title)
                    .size(LabelSize::XSmall)
                    .color(Color::Default),
            )
            .child(
                Checkbox::new(
                    "show-change-line-stats",
                    if enabled {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    },
                )
                .label(t!("sidebar.show_line_counts"))
                .on_toggle(move |_: &mut Window, cx: &mut App| {
                    weak.update(cx, |_, cx| {
                        cx.emit(SidebarEvent::SetChangeLineStats(!enabled));
                    })
                    .ok();
                }),
            )
            .child(
                Label::new(t!("sidebar.change_list_hint"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
    }
}

/// The order kinds are listed in a change section's header breakdown.
const CHANGE_KIND_ORDER: [FileChangeKind; 8] = [
    FileChangeKind::Conflicted,
    FileChangeKind::Modified,
    FileChangeKind::Added,
    FileChangeKind::Deleted,
    FileChangeKind::Renamed,
    FileChangeKind::Copied,
    FileChangeKind::TypeChange,
    FileChangeKind::Untracked,
];

/// Everything a section header shows besides its keyboard state.
struct SectionHeader {
    section: SidebarSection,
    id: &'static str,
    title: SharedString,
    /// Drawn right after the title, e.g. the change-kind breakdown.
    extra: Option<gpui::AnyElement>,
    /// Buttons drawn before the count.
    actions: Vec<gpui::AnyElement>,
    count: gpui::Div,
}

/// Which worktree has which branch checked out.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BranchCheckouts {
    /// The branch of the checkout in view, `None` while its HEAD is detached.
    /// The outer `None` is before the worktrees are known.
    current: Option<Option<String>>,
    /// The name of the worktree each other checked-out branch is open in.
    elsewhere: HashMap<String, String>,
}

impl BranchCheckouts {
    /// `selected` is the worktree in view: the inspected one, or the
    /// repository's own checkout, which it also is while nothing is selected.
    fn new(worktrees: &[WorktreeInfo], selected: Option<usize>) -> Self {
        let in_view = selected
            .filter(|index| *index < worktrees.len())
            .or_else(|| worktrees.iter().position(|worktree| worktree.is_current));
        Self {
            current: in_view.map(|index| worktrees[index].branch.clone()),
            elsewhere: worktrees
                .iter()
                .enumerate()
                .filter(|(index, _)| Some(*index) != in_view)
                .filter_map(|(_, worktree)| Some((worktree.branch.clone()?, worktree.name.clone())))
                .collect(),
        }
    }

    fn is_current(&self, branch: &BranchInfo) -> bool {
        match &self.current {
            Some(current) => current.as_deref() == Some(branch.name.as_str()),
            None => branch.is_head,
        }
    }

    /// The other worktree `branch` is open in.
    fn elsewhere(&self, branch: &BranchInfo) -> Option<&str> {
        self.elsewhere.get(&branch.name).map(String::as_str)
    }

    /// Whether `is_merged_into_head`, which is about the repository's own
    /// HEAD, is about the checkout in view.
    fn head_is_in_view(&self, branches: &[BranchInfo]) -> bool {
        branches
            .iter()
            .find(|branch| branch.is_head)
            .is_none_or(|head| self.is_current(head))
    }
}

/// The row a right-click menu was opened on.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowMenuTarget {
    Branch {
        name: String,
        is_head: bool,
    },
    Stash(git2::Oid),
    Worktree {
        index: usize,
        is_current: bool,
        has_branch: bool,
        is_locked: bool,
        is_missing: bool,
    },
}

/// What a local branch's row shows beside its name.
struct LocalBranchMarks<'a> {
    /// Checked out in the checkout in view.
    is_current: bool,
    /// The other worktree it is checked out in.
    worktree: Option<&'a str>,
    /// Merged into the current branch.
    merged: bool,
    pull_request: Option<u64>,
}

/// One entry of a row menu.
struct RowMenuItem {
    icon: IconName,
    label: SharedString,
    event: SidebarEvent,
    destructive: bool,
}

impl RowMenuItem {
    fn new(icon: IconName, label: SharedString, event: SidebarEvent) -> Option<Self> {
        Some(Self {
            icon,
            label,
            event,
            destructive: false,
        })
    }

    fn destructive(icon: IconName, label: SharedString, event: SidebarEvent) -> Option<Self> {
        Some(Self {
            icon,
            label,
            event,
            destructive: true,
        })
    }
}

impl RowMenuTarget {
    /// The menu's entries, top to bottom; `None` is a separator. Destructive
    /// entries come last, below a separator, as in the hover actions.
    fn items(&self) -> Vec<Option<RowMenuItem>> {
        match self {
            RowMenuTarget::Branch { name, is_head } => {
                let copy = RowMenuItem::new(
                    IconName::Copy,
                    t!("sidebar.copy_branch.tooltip"),
                    SidebarEvent::BranchCopyName(name.clone()),
                );
                let review = RowMenuItem::new(
                    IconName::GitCompare,
                    t!("sidebar.review_changes"),
                    SidebarEvent::BranchReview(name.clone()),
                );
                if *is_head {
                    return vec![
                        review,
                        RowMenuItem::new(
                            IconName::Edit,
                            t!("sidebar.rename_branch.tooltip"),
                            SidebarEvent::BranchRename(name.clone()),
                        ),
                        copy,
                    ];
                }
                vec![
                    review,
                    RowMenuItem::new(
                        IconName::Check,
                        t!("sidebar.checkout_branch.tooltip"),
                        SidebarEvent::BranchCheckout(name.clone()),
                    ),
                    RowMenuItem::new(
                        IconName::GitMerge,
                        t!("sidebar.merge_branch.tooltip"),
                        SidebarEvent::MergeBranch(name.clone()),
                    ),
                    RowMenuItem::new(
                        IconName::Edit,
                        t!("sidebar.rename_branch.tooltip"),
                        SidebarEvent::BranchRename(name.clone()),
                    ),
                    copy,
                    None,
                    RowMenuItem::destructive(
                        IconName::Trash,
                        t!("sidebar.delete_branch.tooltip"),
                        SidebarEvent::BranchDelete(name.clone()),
                    ),
                ]
            }
            RowMenuTarget::Stash(oid) => vec![
                RowMenuItem::new(
                    IconName::Check,
                    t!("sidebar.apply_stash"),
                    SidebarEvent::StashApply(*oid),
                ),
                RowMenuItem::new(
                    IconName::Undo,
                    t!("sidebar.pop_stash"),
                    SidebarEvent::StashPop(*oid),
                ),
                RowMenuItem::new(
                    IconName::GitBranch,
                    t!("sidebar.stash_menu.create_branch"),
                    SidebarEvent::StashBranch(*oid),
                ),
                None,
                RowMenuItem::destructive(
                    IconName::Trash,
                    t!("common.drop_stash.tooltip"),
                    SidebarEvent::StashDrop(*oid),
                ),
            ],
            RowMenuTarget::Worktree {
                index,
                is_current,
                has_branch,
                is_locked,
                is_missing,
            } => worktree_menu_items(*index, *is_current, *has_branch, *is_locked, *is_missing),
        }
    }
}

/// A worktree row's menu. A missing worktree has nothing to open or review,
/// only to prune; the current one cannot be removed from inside itself.
fn worktree_menu_items(
    index: usize,
    is_current: bool,
    has_branch: bool,
    is_locked: bool,
    is_missing: bool,
) -> Vec<Option<RowMenuItem>> {
    if is_missing {
        return vec![RowMenuItem::new(
            IconName::Trash,
            t!("sidebar.worktree.prune"),
            SidebarEvent::WorktreePrune,
        )];
    }
    let mut items = vec![
        RowMenuItem::new(
            IconName::Eye,
            t!("sidebar.worktree.inspect"),
            SidebarEvent::WorktreeSelected(index),
        ),
        RowMenuItem::new(
            IconName::GitCompare,
            t!("sidebar.review_changes"),
            SidebarEvent::WorktreeReview(index),
        ),
        RowMenuItem::new(
            IconName::Terminal,
            t!("sidebar.worktree.open_terminal"),
            SidebarEvent::WorktreeOpenTerminal(index),
        ),
        RowMenuItem::new(
            IconName::ExternalLink,
            t!("sidebar.worktree.open_editor"),
            SidebarEvent::WorktreeOpenEditor(index),
        ),
    ];
    if has_branch {
        items.push(RowMenuItem::new(
            IconName::GitPullRequest,
            t!("sidebar.worktree.create_pr"),
            SidebarEvent::WorktreeCreatePr(index),
        ));
    }
    if is_current {
        return items;
    }
    items.push(RowMenuItem::new(
        IconName::Lock,
        if is_locked {
            t!("sidebar.worktree.unlock")
        } else {
            t!("sidebar.worktree.lock")
        },
        SidebarEvent::WorktreeSetLocked(index, !is_locked),
    ));
    items.push(None);
    items.push(RowMenuItem::destructive(
        IconName::Trash,
        t!("sidebar.remove_worktree.tooltip"),
        SidebarEvent::WorktreeRemove(index),
    ));
    if has_branch {
        items.push(RowMenuItem::destructive(
            IconName::Trash,
            t!("sidebar.worktree.remove_with_branch"),
            SidebarEvent::WorktreeRemoveWithBranch(index),
        ));
    }
    items
}

/// An open right-click menu.
struct RowMenuState {
    target: RowMenuTarget,
    /// Window position of the press that opened it.
    position: Point<Pixels>,
}

/// Minimum width of a row menu.
const ROW_MENU_WIDTH: f32 = 200.0;
/// Height of one row-menu entry.
const ROW_MENU_ITEM_HEIGHT: f32 = 26.0;
/// Height of a row-menu separator.
const ROW_MENU_SEPARATOR_HEIGHT: f32 = 9.0;
/// Padding inside the menu's border.
const ROW_MENU_VERTICAL_PADDING: f32 = 4.0;

/// Rendered size of a menu with `items`, used to keep it inside the panel.
fn row_menu_size(items: &[Option<RowMenuItem>]) -> Size<Pixels> {
    let height: f32 = items
        .iter()
        .map(|item| {
            if item.is_some() {
                ROW_MENU_ITEM_HEIGHT
            } else {
                ROW_MENU_SEPARATOR_HEIGHT
            }
        })
        .sum();
    // Padding on both sides plus the 1px border on both sides.
    Size::new(
        px(ROW_MENU_WIDTH),
        px(height + 2.0 * ROW_MENU_VERTICAL_PADDING + 2.0),
    )
}

/// How a worktree row is marked.
#[derive(Clone, Copy)]
struct WorktreeRowState {
    selected: bool,
    cursor: bool,
    /// Changed since the user last inspected or reviewed it.
    unseen: bool,
}

/// Group every sidebar row joins, so its hover-only actions can show while the
/// pointer is anywhere on the row.
const ROW_GROUP: &str = "sidebar-row";

/// Left padding of a section header and of a top-level row, inside the row's
/// 1px focus outline. A row's leading glyph sits in the column of its header's chevron and
/// its name in the column of the header's title.
const ROW_INSET: f32 = 6.0;

/// Width of the leading glyph slot every row reserves (status letter, current
/// branch check), equal to the header chevron so names line up with titles.
const ROW_GLYPH_WIDTH: f32 = 12.0;

/// Extra indent per directory level in the change lists: a file sits under
/// its directory's folder icon.
const TREE_INDENT_STEP: f32 = 16.0;

/// The colours and sizes rows are drawn with, gathered once per render so the
/// virtualized list closures can copy them.
#[derive(Clone, Copy)]
struct RowStyle {
    height: f32,
    /// Whether the sidebar holds keyboard focus. The keyboard cursor is only
    /// drawn while it does, as in Zed's panels: a cursor left behind in an
    /// unfocused list reads as a second selection.
    focused: bool,
    hover_bg: Hsla,
    active_bg: Hsla,
    selected_bg: Hsla,
    focus_border: Hsla,
    transparent: Hsla,
    panel_bg: Hsla,
}

impl RowStyle {
    fn new(height: f32, focused: bool, colors: &rgitui_theme::ThemeColors) -> Self {
        Self {
            height,
            focused,
            hover_bg: colors.ghost_element_hover,
            active_bg: colors.ghost_element_active,
            selected_bg: colors.ghost_element_selected,
            focus_border: colors.border_focused,
            transparent: colors.border_transparent,
            panel_bg: colors.panel_background,
        }
    }

    /// A row's frame.
    ///
    /// Selection shows as a background whether or not the sidebar has focus;
    /// the keyboard cursor only while it does, as a 1px outline in the focus
    /// colour, as Zed's panels draw it. Every row carries the outline,
    /// transparent when unused, so moving the cursor never shifts any text.
    fn row(
        self,
        id: impl Into<ElementId>,
        indent: Pixels,
        selected: bool,
        cursor: bool,
    ) -> gpui::Stateful<gpui::Div> {
        let cursor = cursor && self.focused;
        let hover_bg = if selected {
            self.selected_bg
        } else {
            self.hover_bg
        };
        let active_bg = self.active_bg;
        div()
            .id(id)
            .group(ROW_GROUP)
            .relative()
            .h_flex()
            .w_full()
            .h(px(self.height))
            .flex_shrink_0()
            .pl(indent)
            .pr(px(6.))
            .gap(px(4.))
            .border_1()
            .border_color(if cursor {
                self.focus_border
            } else {
                self.transparent
            })
            .when(selected, |el| el.bg(self.selected_bg))
            .when(cursor && !selected, |el| el.bg(self.hover_bg))
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
            .cursor_pointer()
    }

    /// Actions revealed while the pointer is over the row.
    ///
    /// They float over the end of the row rather than taking a column, so a
    /// name keeps the row's full width until the user reaches for an action,
    /// and the row's tooltip carries the full name for when they do. Hidden
    /// actions are not painted, so they cannot be clicked by accident either.
    fn hover_actions(
        self,
        selected: bool,
        actions: impl IntoIterator<Item = gpui::AnyElement>,
    ) -> gpui::Div {
        let tint = if selected {
            self.selected_bg
        } else {
            self.hover_bg
        };
        div()
            .absolute()
            .top_0()
            .right_0()
            .h_full()
            .invisible()
            .group_hover(ROW_GROUP, |s| s.visible())
            .bg(self.panel_bg)
            .child(
                div()
                    .h_full()
                    .h_flex()
                    .pl(px(6.))
                    .pr(px(4.))
                    .gap(px(2.))
                    .bg(tint)
                    .children(actions),
            )
    }
}

/// The leading slot of a row, holding `glyph` or nothing.
fn row_glyph(glyph: Option<gpui::AnyElement>) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .w(px(ROW_GLYPH_WIDTH))
        .children(glyph)
}

/// A row's name: takes the space left over and truncates at the end.
fn row_name(text: SharedString, color: Color, emphasized: bool) -> gpui::Div {
    div().flex_1().min_w_0().child(
        Label::new(text)
            .size(LabelSize::XSmall)
            .color(color)
            .when(emphasized, |label| label.weight(gpui::FontWeight::SEMIBOLD))
            .truncate(),
    )
}

/// A hover action. Stops the click there, so acting on a row does not also
/// select it.
fn row_action(
    id: impl Into<ElementId>,
    icon: IconName,
    tooltip: SharedString,
    color: Color,
    sidebar: &WeakEntity<Sidebar>,
    event: SidebarEvent,
) -> gpui::AnyElement {
    let sidebar = sidebar.clone();
    IconButton::new(id, icon)
        .size(ButtonSize::Compact)
        .color(color)
        .tooltip(tooltip)
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            let event = event.clone();
            sidebar.update(cx, |_, cx| cx.emit(event)).ok();
        })
        .into_any_element()
}

/// Space between a row's ordinary actions and its destructive one, so a
/// slightly-off click on Rename does not land on Delete.
fn destructive_gap() -> gpui::AnyElement {
    div().w(px(6.)).flex_shrink_0().into_any_element()
}

/// `↑ahead ↓behind`, the counts left out when zero.
fn ahead_behind_label(ahead: usize, behind: usize) -> Option<gpui::Div> {
    let text = ahead_behind_text(ahead, behind)?;
    Some(
        div().flex_shrink_0().child(
            Label::new(SharedString::from(text))
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        ),
    )
}

/// How far a branch has drifted from its upstream, as `↑2 ↓1`, the way the
/// status bar and branch health show it; `None` when level.
pub(crate) fn ahead_behind_text(ahead: usize, behind: usize) -> Option<String> {
    let parts: Vec<String> = [(ahead, '↑'), (behind, '↓')]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, arrow)| format!("{arrow}{count}"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// A section header's count: plain, muted, right-aligned in a stable slot.
fn header_count(text: SharedString, highlighted: bool) -> gpui::Div {
    div()
        .flex_shrink_0()
        .min_w(px(16.))
        .flex()
        .justify_end()
        .child(
            Label::new(text)
                .size(LabelSize::XSmall)
                .color(if highlighted {
                    Color::Accent
                } else {
                    Color::Muted
                }),
        )
}

/// The "No tags"-style line shown in an expanded section with nothing in it.
fn empty_row(text: SharedString) -> gpui::Div {
    div()
        .h_flex()
        .w_full()
        .h(px(SIDEBAR_EMPTY_ROW_HEIGHT))
        .pl(px(1. + ROW_INSET + ROW_GLYPH_WIDTH + 4.))
        .child(
            Label::new(text)
                .size(LabelSize::XSmall)
                .color(Color::Placeholder),
        )
}

/// What a remote's row shows for its `url`: the last two segments of the path,
/// which on every common host are the owner and the repository
/// (`owner/repo`), without `.git`. The row's tooltip carries the full URL.
fn remote_short_name(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches(['/', '\\']);
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let segments: Vec<&str> = trimmed
        .split(['/', '\\', ':'])
        .filter(|segment| !segment.is_empty())
        .collect();
    match segments.as_slice() {
        [.., owner, repo] if !owner.contains('@') && !owner.contains('.') => {
            format!("{owner}/{repo}")
        }
        [.., repo] => (*repo).to_string(),
        [] => url.to_string(),
    }
}

/// Whether a panel that can scroll `max_offset` further has anything worth a
/// scrollbar. Layout rounding can leave a fraction of a pixel to scroll.
fn panel_overflows(max_offset: Pixels) -> bool {
    max_offset > px(0.5)
}

/// A list sized to `height`, with a scrollbar beside it while its rows
/// overflow.
fn scrolling_list(
    list: impl IntoElement,
    height: f32,
    overflows: bool,
    scrollbar_id: &'static str,
    scroll: &UniformListScrollHandle,
) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .w_full()
        .h(px(height))
        .child(div().flex_1().min_w_0().h_full().child(list))
        .when(overflows, |el| {
            el.child(Scrollbar::vertical(scrollbar_id, scroll.clone()))
        })
}

impl Sidebar {
    /// Moves the keyboard cursor to the row the user clicked, so the arrow keys
    /// carry on from there instead of from wherever the cursor was left.
    fn place_cursor(sidebar: &WeakEntity<Sidebar>, nav_index: usize, cx: &mut App) {
        sidebar
            .update(cx, |this, cx| {
                if this.keyboard_index != Some(nav_index) {
                    this.set_cursor(nav_index);
                    cx.notify();
                }
            })
            .ok();
    }

    /// A section header: chevron and title, then `extra` beside the title,
    /// then `actions` and the count at the far end.
    fn render_section_header(
        &self,
        header: SectionHeader,
        nav_index: usize,
        style: RowStyle,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let SectionHeader {
            section,
            id,
            title,
            extra,
            actions,
            count,
        } = header;
        let cursor = self.keyboard_index == Some(nav_index);
        // Only a toggle this instant turns its chevron: the turn starts on the
        // render that follows the click, and any later mount draws at rest.
        let just_toggled = self.chevron_turn.is_some_and(|(turned, at)| {
            turned == section && at.elapsed() < MotionDuration::Slow.duration()
        });
        let chevron = rgitui_ui::disclosure_chevron(
            id,
            self.is_expanded(section),
            just_toggled,
            rgitui_ui::IconSize::XSmall,
            Color::Muted,
            cx,
        );
        style
            .row(id, px(ROW_INSET), false, cursor)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_cursor(nav_index);
                this.toggle_section(section, cx);
            }))
            .child(row_glyph(Some(chevron)))
            .child(
                div().flex_shrink_0().child(
                    Label::new(title)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            )
            .children(extra)
            .child(div().flex_1().min_w_0())
            .children(actions)
            .child(count)
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Rows draw the keyboard cursor only while the sidebar has focus, and
        // the sidebar is a cached view, so it has to be told when focus comes
        // and goes. A window exists only here, hence subscribing on first draw.
        if self.focus_subscriptions.is_empty() {
            self.focus_subscriptions = vec![
                cx.on_focus_in(&self.focus_handle, window, |_, _, cx| cx.notify()),
                cx.on_focus_out(&self.focus_handle, window, |_, _, _, cx| cx.notify()),
            ];
        }

        let colors = cx.colors().clone();
        let compactness = cx.global::<SettingsState>().settings().compactness;
        let item_h = f32::from(rgitui_theme::scaled_px(
            compactness.spacing(24.0),
            window.rem_size(),
        ));
        let list_heights = self.plan_list_heights(item_h);
        let style = RowStyle::new(
            item_h,
            self.focus_handle.contains_focused(window, cx),
            &colors,
        );

        // Bounds tracker — updates container_bounds whenever the panel resizes.
        let sidebar_bounds = cx.weak_entity();
        let bounds_tracker = canvas(
            move |bounds: Bounds<Pixels>, _: &mut Window, cx: &mut App| {
                sidebar_bounds
                    .update(cx, |this: &mut Sidebar, cx| {
                        if this.container_bounds != bounds {
                            this.container_bounds = bounds;
                            // Section list heights are derived from the panel
                            // height, so a resize needs another frame.
                            cx.notify();
                        }
                    })
                    .ok();
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        let panel = div()
            .id("sidebar-panel")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "Sidebar List",
                    &["Menu", "Sidebar"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .w_full()
            .h_full()
            .bg(colors.panel_background)
            .border_r_1()
            .border_color(colors.border_variant)
            .child(bounds_tracker);

        let mut content = div()
            .id("sidebar-content")
            .v_flex()
            .w_full()
            .flex_shrink_0();

        // Flat keyboard-navigation index of the next row drawn; it walks the
        // same order `rebuild_nav_items` lists the rows in.
        let mut nav_idx: usize = 0;
        content = self.render_local_branches(content, &mut nav_idx, style, &list_heights, cx);
        content = self.render_remotes(content, &mut nav_idx, style, &list_heights, cx);
        content = self.render_remote_branches(content, &mut nav_idx, style, &list_heights, cx);
        content = self.render_tags(content, &mut nav_idx, style, &list_heights, cx);
        content = self.render_stashes(content, &mut nav_idx, style, &list_heights, cx);
        content = self.render_worktrees(content, &mut nav_idx, style, &list_heights, cx);

        // Separator between refs and file changes
        content = content.child(
            div()
                .w_full()
                .h(px(1.))
                .my(px(4.))
                .bg(colors.border_variant),
        );

        content = self.render_changes(
            ChangeList::Staged,
            content,
            &mut nav_idx,
            style,
            list_heights.staged,
            cx,
        );
        content = self.render_changes(
            ChangeList::Unstaged,
            content,
            &mut nav_idx,
            style,
            list_heights.unstaged,
            cx,
        );

        let scroll_div = div()
            .id("sidebar-scroll")
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.panel_scroll)
            .child(content);

        // Drawn after the sections, so the handle already describes this
        // frame. The panel's scrollbar sits in a track of its own beside the
        // sections' scrollbars, not over them, and a track cannot come and go
        // within a frame: a change is picked up by the next one.
        let overflow_tracker = canvas(
            {
                let sidebar = cx.weak_entity();
                let panel_scroll = self.panel_scroll.clone();
                move |_: Bounds<Pixels>, _: &mut Window, cx: &mut App| {
                    let overflows = panel_overflows(panel_scroll.max_offset().y);
                    sidebar
                        .update(cx, |this: &mut Sidebar, cx| {
                            if this.panel_overflows != overflows {
                                this.panel_overflows = overflows;
                                cx.notify();
                            }
                        })
                        .ok();
                }
            },
            |_, _, _, _| {},
        )
        .absolute();

        panel
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(scroll_div)
                    .when(self.panel_overflows, |el| {
                        el.child(Scrollbar::vertical(
                            "sidebar-scrollbar",
                            self.panel_scroll.clone(),
                        ))
                    }),
            )
            .child(overflow_tracker)
            .children(self.render_row_menu(&colors, cx))
    }
}

impl Sidebar {
    fn render_local_branches(
        &self,
        content: gpui::Stateful<gpui::Div>,
        nav_idx: &mut usize,
        style: RowStyle,
        heights: &SidebarListHeights,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let total = self.local_branches.len();
        let shown = self.flattened_local_branches.len();
        let filters_active = !self.branch_filter.is_empty()
            || self.my_branches_active
            || self.local_branch_age_filter != BranchAgeFilter::Any;
        let count: SharedString = if filters_active {
            format!("{shown}/{total}").into()
        } else {
            total.to_string().into()
        };

        let header_nav = *nav_idx;
        *nav_idx += 1;
        let header = self.render_section_header(
            SectionHeader {
                section: SidebarSection::LocalBranches,
                id: "section-local-branches",
                title: t!("sidebar.branches"),
                extra: None,
                actions: vec![self
                    .render_popover_trigger(
                        SidebarPopover::BranchFilter(BranchFilterTarget::Local),
                        "local-branch-filters",
                        t!("sidebar.filter_local.tooltip"),
                        filters_active,
                        cx,
                    )
                    .into_any_element()],
                count: header_count(count, filters_active),
            },
            header_nav,
            style,
            cx,
        );
        let mut content = content.child(header);

        if !self.is_expanded(SidebarSection::LocalBranches) {
            return content;
        }
        if self.flattened_local_branches.is_empty() {
            content = content.child(empty_row(if filters_active {
                t!("sidebar.no_matching_branches")
            } else {
                t!("sidebar.no_local_branches")
            }));
        }

        let nav_base = *nav_idx;
        *nav_idx += self.flattened_local_branches.len();
        let flattened = self.flattened_local_branches.clone();
        let branches = self.local_branches.clone();
        let keyboard_index = self.keyboard_index;
        let pull_requests = Rc::new(self.pull_requests.clone());
        let checkouts = BranchCheckouts::new(&self.worktrees, self.selected_worktree);
        let head_in_view = checkouts.head_is_in_view(&branches);
        let list_height = heights.local_branches;
        let overflows = flattened.len() as f32 * style.height > list_height + 0.5;
        let sidebar = cx.weak_entity();

        let list = uniform_list(
            "local-branches-list",
            flattened.len(),
            move |range: Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|i| {
                        let branch = &branches[flattened[i]];
                        Self::render_local_branch_row(
                            branch,
                            LocalBranchMarks {
                                is_current: checkouts.is_current(branch),
                                worktree: checkouts.elsewhere(branch),
                                merged: head_in_view && branch.is_merged_into_head == Some(true),
                                pull_request: pull_requests.get(&branch.name).copied(),
                            },
                            i,
                            nav_base + i,
                            keyboard_index == Some(nav_base + i),
                            style,
                            &sidebar,
                        )
                    })
                    .collect()
            },
        )
        .h_full()
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(&self.local_branches_scroll);

        content.child(scrolling_list(
            list,
            list_height,
            overflows,
            "local-branches-scrollbar",
            &self.local_branches_scroll,
        ))
    }

    fn render_local_branch_row(
        branch: &BranchInfo,
        marks: LocalBranchMarks<'_>,
        i: usize,
        nav_index: usize,
        cursor: bool,
        style: RowStyle,
        sidebar: &WeakEntity<Sidebar>,
    ) -> gpui::Stateful<gpui::Div> {
        let name: SharedString = branch.name.clone().into();
        let is_head = marks.is_current;
        let upstream: SharedString = match &branch.upstream {
            Some(upstream) => t!("sidebar.branch.tracks", upstream = upstream),
            None => t!("sidebar.branch.no_upstream"),
        };

        let w_click = sidebar.clone();
        let click_name = name.clone();
        let mut row = style
            .row(
                ElementId::NamedInteger("local-branch".into(), i as u64),
                px(ROW_INSET),
                false,
                cursor,
            )
            .tooltip(Tooltip::with_meta(name.clone(), upstream))
            .on_click(move |event: &ClickEvent, _: &mut Window, cx: &mut App| {
                Self::place_cursor(&w_click, nav_index, cx);
                let event = if event.click_count() >= 2 && !is_head {
                    SidebarEvent::BranchCheckout(click_name.to_string())
                } else {
                    SidebarEvent::BranchSelected(click_name.to_string())
                };
                w_click.update(cx, |_, cx| cx.emit(event)).ok();
            })
            .child(row_glyph(is_head.then(|| {
                rgitui_ui::Icon::new(IconName::Check)
                    .size(rgitui_ui::IconSize::XSmall)
                    .color(Color::Accent)
                    .into_any_element()
            })))
            .child(row_name(name.clone(), Color::Default, is_head));

        if let Some(worktree) = marks.worktree {
            row = row.child(
                div()
                    .id(ElementId::NamedInteger("branch-worktree".into(), i as u64))
                    .flex_shrink_0()
                    .tooltip(Tooltip::text(t!(
                        "sidebar.branch.in_worktree.tooltip",
                        worktree = worktree
                    )))
                    .child(
                        rgitui_ui::Icon::new(IconName::Folder)
                            .size(rgitui_ui::IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            );
        }
        if !is_head && marks.merged {
            row = row.child(
                div()
                    .id(ElementId::NamedInteger("merged-branch".into(), i as u64))
                    .flex_shrink_0()
                    .tooltip(Tooltip::text(t!("sidebar.merged.tooltip")))
                    .child(
                        rgitui_ui::Icon::new(IconName::GitMerge)
                            .size(rgitui_ui::IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            );
        }
        if let Some(number) = marks.pull_request {
            row = row.child(
                div()
                    .id(ElementId::NamedInteger("branch-pr".into(), i as u64))
                    .flex_shrink_0()
                    .tooltip(Tooltip::text(t!(
                        "sidebar.branch.pull_request.tooltip",
                        number = number
                    )))
                    .child(
                        Label::new(t!("sidebar.branch.pull_request", number = number))
                            .size(LabelSize::XSmall)
                            .color(Color::Accent),
                    ),
            );
        }
        row = row.children(ahead_behind_label(
            branch.ahead_count(),
            branch.behind_count(),
        ));

        let mut actions = vec![row_action(
            ElementId::NamedInteger("copy-branch-name".into(), i as u64),
            IconName::Copy,
            t!("sidebar.copy_branch.tooltip"),
            Color::Muted,
            sidebar,
            SidebarEvent::BranchCopyName(name.to_string()),
        )];
        if !is_head {
            actions.extend([
                row_action(
                    ElementId::NamedInteger("merge-branch".into(), i as u64),
                    IconName::GitMerge,
                    t!("sidebar.merge_branch.tooltip"),
                    Color::Muted,
                    sidebar,
                    SidebarEvent::MergeBranch(name.to_string()),
                ),
                row_action(
                    ElementId::NamedInteger("rename-branch".into(), i as u64),
                    IconName::Edit,
                    t!("sidebar.rename_branch.tooltip"),
                    Color::Muted,
                    sidebar,
                    SidebarEvent::BranchRename(name.to_string()),
                ),
                row_action(
                    ElementId::NamedInteger("checkout-branch".into(), i as u64),
                    IconName::Check,
                    t!("sidebar.checkout_branch.tooltip"),
                    Color::Default,
                    sidebar,
                    SidebarEvent::BranchCheckout(name.to_string()),
                ),
                destructive_gap(),
                row_action(
                    ElementId::NamedInteger("delete-branch".into(), i as u64),
                    IconName::Trash,
                    t!("sidebar.delete_branch.tooltip"),
                    Color::Deleted,
                    sidebar,
                    SidebarEvent::BranchDelete(name.to_string()),
                ),
            ]);
        }

        // A right-click opens the same actions as a menu, which is the route to
        // them that does not depend on hovering.
        let w_menu = sidebar.clone();
        let menu_name = name.clone();
        row.on_mouse_down(
            MouseButton::Right,
            move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                Self::place_cursor(&w_menu, nav_index, cx);
                w_menu
                    .update(cx, |this, cx| {
                        this.show_row_menu(
                            RowMenuTarget::Branch {
                                name: menu_name.to_string(),
                                is_head,
                            },
                            event.position,
                            cx,
                        );
                    })
                    .ok();
            },
        )
        .child(style.hover_actions(false, actions))
    }

    fn render_remotes(
        &self,
        content: gpui::Stateful<gpui::Div>,
        nav_idx: &mut usize,
        style: RowStyle,
        heights: &SidebarListHeights,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let header_nav = *nav_idx;
        *nav_idx += 1;
        let header = self.render_section_header(
            SectionHeader {
                section: SidebarSection::Remotes,
                id: "section-remotes",
                title: t!("sidebar.remotes"),
                extra: None,
                actions: Vec::new(),
                count: header_count(self.remotes.len().to_string().into(), false),
            },
            header_nav,
            style,
            cx,
        );
        let content = content.child(header);

        if !self.is_expanded(SidebarSection::Remotes) {
            return content;
        }
        if self.remotes.is_empty() {
            return content.child(empty_row(t!("sidebar.no_remotes")));
        }

        let nav_base = *nav_idx;
        *nav_idx += self.flattened_remotes.len();
        let flattened = self.flattened_remotes.clone();
        let remotes = self.remotes.clone();
        let keyboard_index = self.keyboard_index;
        let sidebar = cx.weak_entity();

        let list = uniform_list(
            "remotes-list",
            flattened.len(),
            move |range: Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|i| {
                        let remote = &remotes[flattened[i]];
                        let nav_index = nav_base + i;
                        let name: SharedString = remote.name.clone().into();
                        let full_url = remote.url.as_deref().or(remote.push_url.as_deref());
                        let url: SharedString = match full_url {
                            Some(url) => rgitui_git::url_without_credentials(url).into(),
                            None => t!("sidebar.remote.no_url"),
                        };
                        let short: SharedString = match full_url {
                            Some(url) => remote_short_name(url).into(),
                            None => url.clone(),
                        };
                        let w_click = sidebar.clone();
                        style
                            .row(
                                ElementId::NamedInteger("remote-item".into(), i as u64),
                                px(ROW_INSET),
                                false,
                                keyboard_index == Some(nav_index),
                            )
                            .tooltip(Tooltip::with_meta(name.clone(), url.clone()))
                            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                Self::place_cursor(&w_click, nav_index, cx);
                            })
                            .child(row_glyph(None))
                            .child(
                                div().flex_shrink_0().max_w(relative(0.6)).child(
                                    Label::new(name.clone()).size(LabelSize::XSmall).truncate(),
                                ),
                            )
                            .child(row_name(short, Color::Muted, false))
                            .child(style.hover_actions(
                                false,
                                [
                                    row_action(
                                        ElementId::NamedInteger("remote-fetch".into(), i as u64),
                                        IconName::Refresh,
                                        t!("common.fetch_remote.tooltip"),
                                        Color::Muted,
                                        &sidebar,
                                        SidebarEvent::RemoteFetch(name.to_string()),
                                    ),
                                    row_action(
                                        ElementId::NamedInteger("remote-pull".into(), i as u64),
                                        IconName::ArrowDown,
                                        t!("common.pull_remote.tooltip"),
                                        Color::Muted,
                                        &sidebar,
                                        SidebarEvent::RemotePull(name.to_string()),
                                    ),
                                    row_action(
                                        ElementId::NamedInteger("remote-push".into(), i as u64),
                                        IconName::ArrowUp,
                                        t!("common.push_remote.tooltip"),
                                        Color::Muted,
                                        &sidebar,
                                        SidebarEvent::RemotePush(name.to_string()),
                                    ),
                                    destructive_gap(),
                                    row_action(
                                        ElementId::NamedInteger("remote-remove".into(), i as u64),
                                        IconName::Trash,
                                        t!("sidebar.remove_remote.tooltip"),
                                        Color::Deleted,
                                        &sidebar,
                                        SidebarEvent::RemoteRemove(name.to_string()),
                                    ),
                                ],
                            ))
                    })
                    .collect()
            },
        )
        .h_full()
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(&self.remotes_scroll);

        let overflows = self.flattened_remotes.len() as f32 * style.height > heights.remotes + 0.5;
        content.child(scrolling_list(
            list,
            heights.remotes,
            overflows,
            "remotes-scrollbar",
            &self.remotes_scroll,
        ))
    }

    fn render_remote_branches(
        &self,
        content: gpui::Stateful<gpui::Div>,
        nav_idx: &mut usize,
        style: RowStyle,
        heights: &SidebarListHeights,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let total = self.remote_branches.len();
        let shown = self.flattened_remote_branches.len();
        let filters_active = !self.remote_branch_filter.is_empty()
            || self.remote_branch_age_filter != BranchAgeFilter::Any;
        let count: SharedString = if filters_active {
            format!("{shown}/{total}").into()
        } else {
            total.to_string().into()
        };

        let header_nav = *nav_idx;
        *nav_idx += 1;
        let header = self.render_section_header(
            SectionHeader {
                section: SidebarSection::RemoteBranches,
                id: "section-remote-branches",
                title: t!("sidebar.remote_branches"),
                extra: None,
                actions: vec![self
                    .render_popover_trigger(
                        SidebarPopover::BranchFilter(BranchFilterTarget::Remote),
                        "remote-branch-filters",
                        t!("sidebar.filter_remote.tooltip"),
                        filters_active,
                        cx,
                    )
                    .into_any_element()],
                count: header_count(count, filters_active),
            },
            header_nav,
            style,
            cx,
        );
        let mut content = content.child(header);

        if !self.is_expanded(SidebarSection::RemoteBranches) {
            return content;
        }
        if self.flattened_remote_branches.is_empty() {
            content = content.child(empty_row(if filters_active {
                t!("sidebar.no_matching_remote_branches")
            } else {
                t!("sidebar.no_remote_branches")
            }));
        }

        let nav_base = *nav_idx;
        *nav_idx += self.flattened_remote_branches.len();
        let flattened = self.flattened_remote_branches.clone();
        let branches = self.remote_branches.clone();
        let keyboard_index = self.keyboard_index;
        let list_height = heights.remote_branches;
        let overflows = flattened.len() as f32 * style.height > list_height + 0.5;
        let sidebar = cx.weak_entity();

        let list = uniform_list(
            "remote-branches-list",
            flattened.len(),
            move |range: Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|i| {
                        let branch = &branches[flattened[i]];
                        let nav_index = nav_base + i;
                        let name: SharedString = branch.name.clone().into();
                        let w_click = sidebar.clone();
                        let click_name = name.clone();
                        style
                            .row(
                                ElementId::NamedInteger("remote-branch".into(), i as u64),
                                px(ROW_INSET),
                                false,
                                keyboard_index == Some(nav_index),
                            )
                            .tooltip(Tooltip::with_meta(
                                name.clone(),
                                t!("sidebar.remote_branch.checkout_hint"),
                            ))
                            .on_click(move |event: &ClickEvent, _: &mut Window, cx: &mut App| {
                                Self::place_cursor(&w_click, nav_index, cx);
                                let event = if event.click_count() >= 2 {
                                    SidebarEvent::BranchCheckout(click_name.to_string())
                                } else {
                                    SidebarEvent::BranchSelected(click_name.to_string())
                                };
                                w_click.update(cx, |_, cx| cx.emit(event)).ok();
                            })
                            .child(row_glyph(None))
                            .child(row_name(name.clone(), Color::Default, false))
                            .child(style.hover_actions(
                                false,
                                [row_action(
                                    ElementId::NamedInteger(
                                        "checkout-remote-branch".into(),
                                        i as u64,
                                    ),
                                    IconName::Check,
                                    t!("sidebar.checkout_branch.tooltip"),
                                    Color::Default,
                                    &sidebar,
                                    SidebarEvent::BranchCheckout(name.to_string()),
                                )],
                            ))
                    })
                    .collect()
            },
        )
        .h_full()
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(&self.remote_branches_scroll);

        content.child(scrolling_list(
            list,
            list_height,
            overflows,
            "remote-branches-scrollbar",
            &self.remote_branches_scroll,
        ))
    }

    fn render_tags(
        &self,
        content: gpui::Stateful<gpui::Div>,
        nav_idx: &mut usize,
        style: RowStyle,
        heights: &SidebarListHeights,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let header_nav = *nav_idx;
        *nav_idx += 1;
        let header = self.render_section_header(
            SectionHeader {
                section: SidebarSection::Tags,
                id: "section-tags",
                title: t!("sidebar.tags"),
                extra: None,
                actions: Vec::new(),
                count: header_count(self.tags.len().to_string().into(), false),
            },
            header_nav,
            style,
            cx,
        );
        let content = content.child(header);

        if !self.is_expanded(SidebarSection::Tags) {
            return content;
        }
        if self.tags.is_empty() {
            return content.child(empty_row(t!("sidebar.no_tags")));
        }

        let nav_base = *nav_idx;
        *nav_idx += self.flattened_tags.len();
        let flattened = self.flattened_tags.clone();
        let tags = self.tags.clone();
        let selected_tag = self.selected_tag.clone();
        let keyboard_index = self.keyboard_index;
        let list_height = heights.tags;
        let overflows = flattened.len() as f32 * style.height > list_height + 0.5;
        let sidebar = cx.weak_entity();

        let list = uniform_list(
            "tags-list",
            flattened.len(),
            move |range: Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|i| {
                        let tag = &tags[flattened[i]];
                        let nav_index = nav_base + i;
                        let selected = selected_tag.as_deref() == Some(tag.name.as_str());
                        let name: SharedString = tag.name.clone().into();
                        let w_click = sidebar.clone();
                        let click_name = name.clone();
                        style
                            .row(
                                ElementId::NamedInteger("tag-item".into(), i as u64),
                                px(ROW_INSET),
                                selected,
                                keyboard_index == Some(nav_index),
                            )
                            .tooltip(Tooltip::text(name.clone()))
                            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                Self::place_cursor(&w_click, nav_index, cx);
                                w_click
                                    .update(cx, |this, cx| {
                                        this.selected_tag = Some(click_name.to_string());
                                        cx.emit(SidebarEvent::TagSelected(click_name.to_string()));
                                    })
                                    .ok();
                            })
                            .child(row_glyph(None))
                            .child(row_name(name.clone(), Color::Default, false))
                            .child(style.hover_actions(
                                selected,
                                [
                                    row_action(
                                        ElementId::NamedInteger("checkout-tag".into(), i as u64),
                                        IconName::Check,
                                        t!("sidebar.checkout_tag.tooltip"),
                                        Color::Default,
                                        &sidebar,
                                        SidebarEvent::TagCheckout(name.to_string()),
                                    ),
                                    destructive_gap(),
                                    row_action(
                                        ElementId::NamedInteger("delete-tag".into(), i as u64),
                                        IconName::Trash,
                                        t!("sidebar.delete_tag.tooltip"),
                                        Color::Deleted,
                                        &sidebar,
                                        SidebarEvent::TagDelete(name.to_string()),
                                    ),
                                ],
                            ))
                    })
                    .collect()
            },
        )
        .h_full()
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(&self.tags_scroll);

        content.child(scrolling_list(
            list,
            list_height,
            overflows,
            "tags-scrollbar",
            &self.tags_scroll,
        ))
    }

    fn render_stashes(
        &self,
        content: gpui::Stateful<gpui::Div>,
        nav_idx: &mut usize,
        style: RowStyle,
        heights: &SidebarListHeights,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let header_nav = *nav_idx;
        *nav_idx += 1;
        let header = self.render_section_header(
            SectionHeader {
                section: SidebarSection::Stashes,
                id: "section-stashes",
                title: t!("common.stashes"),
                extra: None,
                actions: Vec::new(),
                count: header_count(self.stashes.len().to_string().into(), false),
            },
            header_nav,
            style,
            cx,
        );
        let content = content.child(header);

        if !self.is_expanded(SidebarSection::Stashes) {
            return content;
        }
        if self.stashes.is_empty() {
            return content.child(empty_row(t!("common.no_stashes")));
        }

        let nav_base = *nav_idx;
        *nav_idx += self.stashes.len();
        let stashes = self.stashes.clone();
        let selected_stash = self.selected_stash;
        let keyboard_index = self.keyboard_index;
        let sidebar = cx.weak_entity();

        let list = uniform_list(
            "stashes-list",
            stashes.len(),
            move |range: Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|i| {
                        let stash = &stashes[i];
                        let nav_index = nav_base + i;
                        let selected = selected_stash == Some(stash.oid);
                        let message: SharedString = stash.message.clone().into();
                        let oid = stash.oid;
                        let w_click = sidebar.clone();
                        let w_menu = sidebar.clone();
                        style
                            .row(
                                ElementId::NamedInteger("stash-item".into(), i as u64),
                                px(ROW_INSET),
                                selected,
                                keyboard_index == Some(nav_index),
                            )
                            .tooltip(Tooltip::with_meta(
                                message.clone(),
                                SharedString::from(format!("stash@{{{}}}", stash.index)),
                            ))
                            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                Self::place_cursor(&w_click, nav_index, cx);
                                w_click
                                    .update(cx, |this, cx| {
                                        this.selected_stash = Some(oid);
                                        cx.emit(SidebarEvent::StashSelected(oid));
                                    })
                                    .ok();
                            })
                            .on_mouse_down(
                                MouseButton::Right,
                                move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                                    Self::place_cursor(&w_menu, nav_index, cx);
                                    w_menu
                                        .update(cx, |this, cx| {
                                            this.show_row_menu(
                                                RowMenuTarget::Stash(oid),
                                                event.position,
                                                cx,
                                            );
                                        })
                                        .ok();
                                },
                            )
                            .child(row_glyph(None))
                            .child(row_name(message, Color::Default, false))
                            .child(style.hover_actions(
                                selected,
                                [
                                    row_action(
                                        ElementId::NamedInteger("apply-stash".into(), i as u64),
                                        IconName::Check,
                                        t!("sidebar.apply_stash"),
                                        Color::Default,
                                        &sidebar,
                                        SidebarEvent::StashApply(oid),
                                    ),
                                    row_action(
                                        ElementId::NamedInteger("pop-stash".into(), i as u64),
                                        IconName::Undo,
                                        t!("sidebar.pop_stash"),
                                        Color::Muted,
                                        &sidebar,
                                        SidebarEvent::StashPop(oid),
                                    ),
                                    row_action(
                                        ElementId::NamedInteger("branch-stash".into(), i as u64),
                                        IconName::GitBranch,
                                        t!("common.stash_branch.tooltip"),
                                        Color::Muted,
                                        &sidebar,
                                        SidebarEvent::StashBranch(oid),
                                    ),
                                    destructive_gap(),
                                    row_action(
                                        ElementId::NamedInteger("drop-stash".into(), i as u64),
                                        IconName::Trash,
                                        t!("common.drop_stash.tooltip"),
                                        Color::Deleted,
                                        &sidebar,
                                        SidebarEvent::StashDrop(oid),
                                    ),
                                ],
                            ))
                    })
                    .collect()
            },
        )
        .h_full()
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(&self.stashes_scroll);

        let overflows = self.stashes.len() as f32 * style.height > heights.stashes + 0.5;
        content.child(scrolling_list(
            list,
            heights.stashes,
            overflows,
            "stashes-scrollbar",
            &self.stashes_scroll,
        ))
    }

    fn render_worktrees(
        &self,
        content: gpui::Stateful<gpui::Div>,
        nav_idx: &mut usize,
        style: RowStyle,
        heights: &SidebarListHeights,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let header_nav = *nav_idx;
        *nav_idx += 1;
        let mut actions = Vec::new();
        // Offered only when there is something for it to do.
        if self.worktrees.iter().any(|worktree| worktree.is_missing) {
            actions.push(
                IconButton::new("prune-worktrees", IconName::Trash)
                    .size(ButtonSize::Compact)
                    .color(Color::Warning)
                    .tooltip(t!("sidebar.worktree.prune_tooltip"))
                    .on_click(cx.listener(|_this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        cx.emit(SidebarEvent::WorktreePrune);
                    }))
                    .into_any_element(),
            );
        }
        actions.push(
            IconButton::new("new-worktree", IconName::Plus)
                .size(ButtonSize::Compact)
                .color(Color::Muted)
                .tooltip(t!("common.new_worktree"))
                .on_click(cx.listener(|_this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(SidebarEvent::WorktreeCreate);
                }))
                .into_any_element(),
        );
        let any_unseen = !self.unseen_worktrees.is_empty();
        let header = self.render_section_header(
            SectionHeader {
                section: SidebarSection::Worktrees,
                id: "section-worktrees",
                title: t!("sidebar.worktrees"),
                extra: any_unseen.then(|| {
                    div()
                        .id("worktrees-unseen")
                        .flex_shrink_0()
                        .tooltip(Tooltip::text(t!("sidebar.worktree.unseen")))
                        .child(rgitui_ui::Indicator::dot(Color::Accent))
                        .into_any_element()
                }),
                actions,
                count: header_count(self.worktrees.len().to_string().into(), any_unseen),
            },
            header_nav,
            style,
            cx,
        );
        let content = content.child(header);

        if !self.is_expanded(SidebarSection::Worktrees) {
            return content;
        }
        if self.worktrees.is_empty() {
            return content.child(empty_row(t!("sidebar.no_worktrees")));
        }

        let nav_base = *nav_idx;
        *nav_idx += self.flattened_worktrees.len();
        let flattened = self.flattened_worktrees.clone();
        let worktrees = self.worktrees.clone();
        let unseen = Rc::new(self.unseen_worktrees.clone());
        let selected_worktree = self.selected_worktree;
        let keyboard_index = self.keyboard_index;
        let sidebar = cx.weak_entity();
        let row_style = RowStyle {
            height: style.height * WORKTREE_ROW_HEIGHT_RATIO,
            ..style
        };

        let list = uniform_list(
            "worktrees-list",
            flattened.len(),
            move |range: Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|i| {
                        let worktree_index = flattened[i];
                        Self::render_worktree_row(
                            &worktrees[worktree_index],
                            worktree_index,
                            i,
                            nav_base + i,
                            WorktreeRowState {
                                selected: selected_worktree == Some(worktree_index),
                                cursor: keyboard_index == Some(nav_base + i),
                                unseen: unseen.contains(&worktrees[worktree_index].path),
                            },
                            row_style,
                            &sidebar,
                        )
                    })
                    .collect()
            },
        )
        .h_full()
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(&self.worktrees_scroll);

        let overflows =
            self.flattened_worktrees.len() as f32 * row_style.height > heights.worktrees + 0.5;
        content.child(scrolling_list(
            list,
            heights.worktrees,
            overflows,
            "worktrees-scrollbar",
            &self.worktrees_scroll,
        ))
    }

    /// A worktree's two-line row: its name and branch, then what it holds —
    /// changed files and lines, an operation in progress, how long ago it was
    /// last edited — or that its folder is gone.
    fn render_worktree_row(
        worktree: &WorktreeInfo,
        worktree_index: usize,
        i: usize,
        nav_index: usize,
        state: WorktreeRowState,
        style: RowStyle,
        sidebar: &WeakEntity<Sidebar>,
    ) -> gpui::Stateful<gpui::Div> {
        let name: SharedString = worktree.name.clone().into();
        let path: SharedString = worktree.path.display().to_string().into();
        let branch: SharedString = match (&worktree.branch, worktree.head_detached) {
            (Some(branch), _) => branch.clone().into(),
            (None, true) => t!("sidebar.worktree.detached"),
            (None, false) => SharedString::default(),
        };

        let first_line = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .child(
                div().flex_shrink_0().max_w(relative(0.6)).child(
                    Label::new(name.clone())
                        .size(LabelSize::XSmall)
                        .when(worktree.is_current, |label| {
                            label.weight(gpui::FontWeight::SEMIBOLD)
                        })
                        .truncate(),
                ),
            )
            .child(row_name(branch, Color::Muted, false))
            .when(worktree.is_locked, |el| {
                el.child(
                    rgitui_ui::Icon::new(IconName::Lock)
                        .size(rgitui_ui::IconSize::XSmall)
                        .color(Color::Warning),
                )
            });

        let mut second_line = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .overflow_hidden();
        if worktree.is_missing {
            second_line = second_line.child(
                Label::new(t!("sidebar.worktree.missing"))
                    .size(LabelSize::XSmall)
                    .color(Color::Warning)
                    .truncate(),
            );
        } else {
            let summary = worktree
                .status
                .as_ref()
                .map(|status| status.summary())
                .unwrap_or_default();
            second_line = second_line.child(
                div().flex_shrink_0().child(
                    Label::new(if summary.files == 0 {
                        t!("sidebar.worktree.clean")
                    } else {
                        rgitui_i18n::tp!("sidebar.worktree.files", summary.files)
                    })
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
                ),
            );
            if summary.additions + summary.deletions > 0 {
                second_line = second_line.child(
                    DiffStat::new(summary.additions, summary.deletions)
                        .count_changes(ElementId::NamedInteger("worktree-stat".into(), i as u64)),
                );
            }
            if summary.conflicted > 0 {
                second_line = second_line.child(
                    div().flex_shrink_0().child(
                        Label::new(rgitui_i18n::tp!(
                            "sidebar.worktree.conflicts",
                            summary.conflicted
                        ))
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                    ),
                );
            }
            if !worktree.state.is_clean() {
                second_line = second_line.child(
                    div().flex_shrink_0().child(
                        rgitui_ui::Badge::new(worktree.state.label().translated())
                            .color(Color::Warning),
                    ),
                );
            }
            if let Some(edited) = worktree.last_modified {
                second_line = second_line.child(
                    div().flex_shrink_0().child(
                        Label::new(crate::time::format_relative_time_abbreviated(edited))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
                );
            }
        }

        let w_click = sidebar.clone();
        let w_menu = sidebar.clone();
        let menu_target = RowMenuTarget::Worktree {
            index: worktree_index,
            is_current: worktree.is_current,
            has_branch: worktree.branch.is_some(),
            is_locked: worktree.is_locked,
            is_missing: worktree.is_missing,
        };
        let mut actions = vec![row_action(
            ElementId::NamedInteger("review-worktree".into(), i as u64),
            IconName::GitCompare,
            t!("sidebar.review_changes"),
            Color::Muted,
            sidebar,
            SidebarEvent::WorktreeReview(worktree_index),
        )];
        if !worktree.is_current {
            actions.extend([
                destructive_gap(),
                row_action(
                    ElementId::NamedInteger("remove-worktree".into(), i as u64),
                    IconName::Trash,
                    t!("sidebar.remove_worktree.tooltip"),
                    Color::Deleted,
                    sidebar,
                    SidebarEvent::WorktreeRemove(worktree_index),
                ),
            ]);
        }

        style
            .row(
                ElementId::NamedInteger("worktree-item".into(), i as u64),
                px(ROW_INSET),
                state.selected,
                state.cursor,
            )
            .tooltip(Tooltip::with_meta(name, path))
            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                Self::place_cursor(&w_click, nav_index, cx);
                w_click
                    .update(cx, |this, cx| {
                        this.selected_worktree = Some(worktree_index);
                        cx.emit(SidebarEvent::WorktreeSelected(worktree_index));
                    })
                    .ok();
            })
            .on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                    Self::place_cursor(&w_menu, nav_index, cx);
                    let target = menu_target.clone();
                    w_menu
                        .update(cx, |this, cx| {
                            this.show_row_menu(target, event.position, cx)
                        })
                        .ok();
                },
            )
            // The unseen dot sits where other rows put their leading glyph.
            .child(row_glyph(state.unseen.then(|| {
                rgitui_ui::Indicator::dot(Color::Accent).into_any_element()
            })))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(first_line)
                    .child(second_line),
            )
            .when(!worktree.is_missing, |el| {
                el.child(style.hover_actions(state.selected, actions))
            })
    }

    /// The Staged or Unstaged section: header, then the file tree.
    fn render_changes(
        &self,
        list: ChangeList,
        content: gpui::Stateful<gpui::Div>,
        nav_idx: &mut usize,
        style: RowStyle,
        list_height: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let staged = list == ChangeList::Staged;
        let (section, files, flattened, hidden_kinds, scroll) = if staged {
            (
                SidebarSection::StagedChanges,
                &self.staged,
                &self.flattened_staged,
                &self.staged_hidden_kinds,
                &self.staged_scroll,
            )
        } else {
            (
                SidebarSection::UnstagedChanges,
                &self.unstaged,
                &self.flattened_unstaged,
                &self.unstaged_hidden_kinds,
                &self.unstaged_scroll,
            )
        };
        let show_line_stats = cx
            .global::<SettingsState>()
            .settings()
            .show_change_line_stats;

        // The breakdown by kind repeats the count unless there is more than
        // one kind, so it is only drawn then. The untracked chip is a filter
        // rather than a count, and stays whenever there is something to hide.
        let kind_counts = Self::file_kind_counts(files);
        let present: Vec<(FileChangeKind, usize)> = CHANGE_KIND_ORDER
            .iter()
            .filter_map(|kind| kind_counts.get(kind).map(|count| (*kind, *count)))
            .filter(|(_, count)| *count > 0)
            .collect();
        let mut breakdown = div().h_flex().flex_shrink_0().gap(px(6.)).pl(px(4.));
        let mut has_breakdown = false;
        for (kind, count) in &present {
            if !staged && *kind == FileChangeKind::Untracked {
                breakdown = breakdown.child(self.kind_chip(
                    section,
                    *kind,
                    *count,
                    hidden_kinds.contains(kind),
                    cx,
                ));
                has_breakdown = true;
            } else if present.len() > 1 {
                breakdown = breakdown.child(
                    Label::new(SharedString::from(format!(
                        "{}{}",
                        kind.short_code(),
                        count
                    )))
                    .size(LabelSize::XSmall)
                    .color(Self::file_change_color(*kind)),
                );
                has_breakdown = true;
            }
        }

        let mut actions = Vec::new();
        if !files.is_empty() {
            // The same + and − the rows use, so a 276px sidebar has room for
            // the kind breakdown and the count beside them.
            let (id, label, icon, event, command) = if staged {
                (
                    "unstage-all",
                    t!("sidebar.unstage_all"),
                    IconName::Minus,
                    SidebarEvent::UnstageAll,
                    CommandId::UnstageAll,
                )
            } else {
                (
                    "stage-all",
                    t!("sidebar.stage_all"),
                    IconName::Plus,
                    SidebarEvent::StageAll,
                    CommandId::StageAll,
                )
            };
            actions.push(
                IconButton::new(id, icon)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip_fn(keymap::command_tooltip(label, command))
                    .on_click(cx.listener(move |_this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        cx.emit(event.clone());
                    }))
                    .into_any_element(),
            );
        }
        let (options_id, options_tooltip) = if staged {
            ("staged-options", t!("sidebar.staged_options.tooltip"))
        } else {
            ("unstaged-options", t!("sidebar.unstaged_options.tooltip"))
        };
        actions.push(
            self.render_popover_trigger(
                SidebarPopover::ChangeListOptions(list),
                options_id,
                options_tooltip,
                show_line_stats,
                cx,
            )
            .into_any_element(),
        );

        let header_nav = *nav_idx;
        *nav_idx += 1;
        let header = self.render_section_header(
            SectionHeader {
                section,
                id: if staged {
                    "section-staged"
                } else {
                    "section-unstaged"
                },
                title: if staged {
                    t!("sidebar.staged")
                } else {
                    t!("sidebar.unstaged")
                },
                extra: has_breakdown.then(|| breakdown.into_any_element()),
                actions,
                count: header_count(files.len().to_string().into(), false),
            },
            header_nav,
            style,
            cx,
        );
        let content = content.child(header);

        // An empty list is its header and its zero count; a placeholder row
        // would only say the same thing again.
        if !self.is_expanded(section) || files.is_empty() {
            return content;
        }

        let nav_base = *nav_idx;
        *nav_idx += flattened.len();
        let flattened = flattened.clone();
        let files = files.clone();
        let keyboard_index = self.keyboard_index;
        let sidebar = cx.weak_entity();
        let rows = FileRowContext {
            staged,
            show_line_stats,
            style,
            selected_file: self.selected_file.clone(),
            sidebar: sidebar.clone(),
        };
        let list_id = if staged {
            "staged-file-list"
        } else {
            "unstaged-file-list"
        };

        let row_count = flattened.len();
        let list = uniform_list(
            list_id,
            row_count,
            move |range: Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|i| {
                        let nav_index = nav_base + i;
                        let cursor = keyboard_index == Some(nav_index);
                        match &flattened[i] {
                            FlatFileItem::File { file_idx, indent } => {
                                rows.render(&files[*file_idx], i, nav_index, *indent, cursor)
                            }
                            FlatFileItem::Dir {
                                dir_key,
                                label,
                                file_count,
                                collapsed,
                                indent,
                            } => {
                                let key = dir_key.clone();
                                let w_click = sidebar.clone();
                                style
                                    .row(
                                        SharedString::from(format!("dir-{dir_key}")),
                                        *indent,
                                        false,
                                        cursor,
                                    )
                                    .on_click(
                                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                            Self::place_cursor(&w_click, nav_index, cx);
                                            let event = SidebarEvent::ToggleDir(key.clone());
                                            w_click.update(cx, |_, cx| cx.emit(event)).ok();
                                        },
                                    )
                                    .child(row_glyph(Some(
                                        rgitui_ui::Icon::new(if *collapsed {
                                            IconName::ChevronRight
                                        } else {
                                            IconName::ChevronDown
                                        })
                                        .size(rgitui_ui::IconSize::XSmall)
                                        .color(Color::Muted)
                                        .into_any_element(),
                                    )))
                                    .child(
                                        rgitui_ui::Icon::new(IconName::Folder)
                                            .size(rgitui_ui::IconSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                    .child(row_name(label.clone(), Color::Default, false))
                                    .child(header_count(file_count.to_string().into(), false))
                                    .into_any_element()
                            }
                        }
                    })
                    .collect::<Vec<_>>()
            },
        )
        .h_full()
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(scroll);

        let overflows = row_count as f32 * style.height > list_height + 0.5;
        let scrollbar_id = if staged {
            "staged-files-scrollbar"
        } else {
            "unstaged-files-scrollbar"
        };
        content.child(scrolling_list(
            list,
            list_height,
            overflows,
            scrollbar_id,
            scroll,
        ))
    }
}

/// What every file row of one change list shares.
struct FileRowContext {
    staged: bool,
    show_line_stats: bool,
    style: RowStyle,
    selected_file: Option<(String, bool)>,
    sidebar: WeakEntity<Sidebar>,
}

impl FileRowContext {
    fn render(
        &self,
        file: &FileStatus,
        i: usize,
        nav_index: usize,
        indent: Pixels,
        cursor: bool,
    ) -> gpui::AnyElement {
        let Self {
            staged,
            show_line_stats,
            style,
            ref selected_file,
            ref sidebar,
        } = *self;
        let path = file.path.display().to_string();
        let file_name: SharedString = file
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_string()
            .into();
        let selected = selected_file
            .as_ref()
            .is_some_and(|(selected, is_staged)| *is_staged == staged && *selected == path);
        let kind = file.kind;
        let conflicted = !staged && kind == FileChangeKind::Conflicted;
        let id_prefix = if staged {
            "staged-file"
        } else {
            "unstaged-file"
        };

        let w_click = sidebar.clone();
        let click_path = path.clone();
        // The row is named for its file, not its place in the list, so what
        // it remembers between frames (the line counts it last showed) stays
        // with the file when rows above it come and go.
        let mut row = style
            .row(
                ElementId::Name(format!("{id_prefix}:{path}").into()),
                indent,
                selected,
                cursor,
            )
            .tooltip(Tooltip::with_meta(
                SharedString::from(path.clone()),
                Sidebar::kind_display_name(kind),
            ))
            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                Sidebar::place_cursor(&w_click, nav_index, cx);
                w_click
                    .update(cx, |this, cx| {
                        this.selected_file = Some((click_path.clone(), staged));
                        cx.emit(Sidebar::file_selection_event(
                            click_path.clone(),
                            staged,
                            kind,
                        ));
                        cx.notify();
                    })
                    .ok();
            })
            .child(row_glyph(Some(
                Label::new(kind.short_code())
                    .size(LabelSize::XSmall)
                    .color(Sidebar::file_change_color(kind))
                    .into_any_element(),
            )))
            .child(div().flex_1().min_w_0().child({
                let label = Label::new(file_name)
                    .size(LabelSize::XSmall)
                    .color(Sidebar::file_name_color(kind))
                    .truncate();
                if kind == FileChangeKind::Deleted {
                    label.strikethrough()
                } else {
                    label
                }
            }));

        if conflicted {
            // Unresolved conflicts never get generic Stage or Discard
            // controls: both can silently consume conflict-marker text.
            let w_resolve = sidebar.clone();
            let resolve_path = path.clone();
            return row
                .child(
                    Button::new(
                        ElementId::NamedInteger("resolve-conflict-action".into(), i as u64),
                        t!("sidebar.resolve"),
                    )
                    .icon(IconName::FileConflict)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Tinted(rgitui_ui::TintColor::Warning))
                    .tooltip(t!("sidebar.conflict_resolver.tooltip"))
                    .on_click(
                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            cx.stop_propagation();
                            w_resolve
                                .update(cx, |this, cx| {
                                    this.selected_file = Some((resolve_path.clone(), false));
                                    cx.emit(SidebarEvent::ConflictFileSelected(
                                        resolve_path.clone(),
                                    ));
                                })
                                .ok();
                        },
                    ),
                )
                .into_any_element();
        }

        if show_line_stats {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .child(DiffStat::new(file.additions, file.deletions).count_changes("lines")),
            );
        }

        let actions = if staged {
            vec![row_action(
                ElementId::NamedInteger("unstage-action".into(), i as u64),
                IconName::Minus,
                t!("sidebar.unstage_file.tooltip"),
                Color::Default,
                sidebar,
                SidebarEvent::UnstageFile(path),
            )]
        } else {
            let w_discard = sidebar.clone();
            let discard_path = path.clone();
            vec![
                IconButton::new(
                    ElementId::NamedInteger("discard-action".into(), i as u64),
                    IconName::Undo,
                )
                .size(ButtonSize::Compact)
                .color(Color::Muted)
                .tooltip_fn(keymap::command_tooltip(
                    t!("sidebar.discard_changes.tooltip"),
                    CommandId::DiscardRow,
                ))
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    let event = SidebarEvent::DiscardFile(discard_path.clone());
                    w_discard.update(cx, |_, cx| cx.emit(event)).ok();
                })
                .into_any_element(),
                row_action(
                    ElementId::NamedInteger("stage-action".into(), i as u64),
                    IconName::Plus,
                    t!("sidebar.stage_file.tooltip"),
                    Color::Default,
                    sidebar,
                    SidebarEvent::StageFile(path),
                ),
            ]
        };

        row.child(style.hover_actions(selected, actions))
            .into_any_element()
    }
}

impl Sidebar {
    /// Opens the right-click menu for a row at a window position.
    fn show_row_menu(
        &mut self,
        target: RowMenuTarget,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.row_menu = Some(RowMenuState { target, position });
        cx.notify();
    }

    /// Closes the right-click menu if it is open.
    fn dismiss_row_menu(&mut self, cx: &mut Context<Self>) {
        if self.row_menu.take().is_some() {
            cx.notify();
        }
    }

    /// The right-click menu, positioned at the press and kept inside the panel.
    fn render_row_menu(
        &self,
        colors: &rgitui_theme::ThemeColors,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let menu_state = self.row_menu.as_ref()?;
        let items = menu_state.target.items();
        let menu_size = row_menu_size(&items);
        let container_bounds = self.container_bounds;
        let position = menu_state.position;
        let max_x = (container_bounds.size.width - menu_size.width).max(px(0.));
        let max_y = (container_bounds.size.height - menu_size.height).max(px(0.));
        let left = (position.x - container_bounds.origin.x)
            .max(px(0.))
            .min(max_x);
        let top = (position.y - container_bounds.origin.y)
            .max(px(0.))
            .min(max_y);

        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        let weak = cx.weak_entity();

        let mut menu = div()
            .id("sidebar-row-menu")
            .absolute()
            .left(left)
            .top(top)
            .v_flex()
            .min_w(menu_size.width)
            .p(px(ROW_MENU_VERTICAL_PADDING))
            .elevation_2(cx)
            .on_mouse_down(
                MouseButton::Left,
                |_: &MouseDownEvent, _: &mut Window, cx: &mut App| cx.stop_propagation(),
            )
            .on_mouse_down(
                MouseButton::Right,
                |_: &MouseDownEvent, _: &mut Window, cx: &mut App| cx.stop_propagation(),
            )
            .on_mouse_move(|_: &MouseMoveEvent, _: &mut Window, cx: &mut App| {
                cx.stop_propagation();
            })
            // A press anywhere outside the menu closes it, including in other
            // panels. A right-click on another row then opens that row's menu.
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.dismiss_row_menu(cx);
            }));

        for (index, item) in items.into_iter().enumerate() {
            let Some(item) = item else {
                menu = menu.child(
                    div()
                        .h(px(ROW_MENU_SEPARATOR_HEIGHT))
                        .flex()
                        .items_center()
                        .child(div().w_full().h(px(1.)).bg(colors.border_variant)),
                );
                continue;
            };
            let weak = weak.clone();
            let event = item.event;
            menu = menu.child(
                div()
                    .id(ElementId::NamedInteger(
                        "row-menu-item".into(),
                        index as u64,
                    ))
                    .h_flex()
                    .w_full()
                    .h(px(ROW_MENU_ITEM_HEIGHT))
                    .px(px(8.))
                    .gap(px(8.))
                    .rounded_medium()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        let event = event.clone();
                        weak.update(cx, |this, cx| {
                            this.dismiss_row_menu(cx);
                            cx.emit(event);
                        })
                        .ok();
                    })
                    .child(
                        rgitui_ui::Icon::new(item.icon)
                            .size(rgitui_ui::IconSize::XSmall)
                            .color(if item.destructive {
                                Color::Deleted
                            } else {
                                Color::Muted
                            }),
                    )
                    .child(Label::new(item.label).size(LabelSize::XSmall).color(
                        if item.destructive {
                            Color::Deleted
                        } else {
                            Color::Default
                        },
                    )),
            );
        }

        // Placed at the pointer, so it fades in where it stands rather than
        // sliding: the same 100ms as the graph's context menu.
        Some(
            menu.fade_in("sidebar-row-menu-entrance", MotionDuration::Fast)
                .into_any_element(),
        )
    }
}

/// The sidebar's share of the heap census.
///
/// Worth measuring because almost nothing here is shared: the sidebar keeps its
/// own `Vec` of every branch, tag, stash, worktree and changed file, copied out
/// of the project's snapshot rather than `Arc`d from it. On a repository with
/// thousands of refs that is a second full copy, and a report that walked only
/// the project would show half of it.
#[cfg(feature = "perf")]
mod census {
    use rgitui_perf::{Census, HeapSize};

    use super::{FileTreeNode, FlatFileItem, Sidebar, SidebarItem, SidebarSection};

    /// A section marker is a fieldless enum.
    impl HeapSize for SidebarSection {
        fn heap_size(&self, _census: &mut Census) -> usize {
            0
        }
    }

    /// A directory row owns its collapse key and its display label; a file row
    /// is an index and an indent, and owns nothing.
    impl HeapSize for FlatFileItem {
        fn heap_size(&self, census: &mut Census) -> usize {
            match self {
                FlatFileItem::File { .. } => 0,
                FlatFileItem::Dir { dir_key, label, .. } => {
                    dir_key.heap_size(census) + label.heap_size(census)
                }
            }
        }
    }

    /// Only the two directory variants own anything; the rest are indices into
    /// lists this walk charges elsewhere.
    impl HeapSize for SidebarItem {
        fn heap_size(&self, census: &mut Census) -> usize {
            match self {
                SidebarItem::StagedDir(key) | SidebarItem::UnstagedDir(key) => {
                    key.heap_size(census)
                }
                _ => 0,
            }
        }
    }

    /// The tree is recursive, and its cost is the path segment stored at every
    /// node rather than the indices at the leaves — a deep source tree pays for
    /// its directory names once per level.
    impl HeapSize for FileTreeNode {
        fn heap_size(&self, census: &mut Census) -> usize {
            self.file_indices.heap_size(census) + self.children.heap_size(census)
        }

        fn heap_count(&self) -> Option<usize> {
            Some(self.file_count)
        }
    }

    impl Sidebar {
        /// Records the sidebar's retained lists under the current census path.
        pub(crate) fn census(&self, census: &mut Census) -> usize {
            census.enter("files", &Files(self))
                + census.enter("branches", &Branches(self))
                + census.enter("refs", &Refs(self))
                + census.enter("trees", &Trees(self))
                + census.enter("nav", &Nav(self))
        }
    }

    /// The changed-file lists, copied from the project's status snapshot.
    struct Files<'a>(&'a Sidebar);

    impl HeapSize for Files<'_> {
        fn heap_size(&self, census: &mut Census) -> usize {
            self.0.staged.heap_size(census) + self.0.unstaged.heap_size(census)
        }

        fn heap_count(&self) -> Option<usize> {
            Some(self.0.staged.len() + self.0.unstaged.len())
        }
    }

    /// Local and remote branches, pre-partitioned into two owned vectors.
    struct Branches<'a>(&'a Sidebar);

    impl HeapSize for Branches<'_> {
        fn heap_size(&self, census: &mut Census) -> usize {
            self.0.local_branches.heap_size(census) + self.0.remote_branches.heap_size(census)
        }

        fn heap_count(&self) -> Option<usize> {
            Some(self.0.local_branches.len() + self.0.remote_branches.len())
        }
    }

    /// Tags, remotes, stashes and worktrees, likewise copied.
    struct Refs<'a>(&'a Sidebar);

    impl HeapSize for Refs<'_> {
        fn heap_size(&self, census: &mut Census) -> usize {
            self.0.tags.heap_size(census)
                + self.0.remotes.heap_size(census)
                + self.0.stashes.heap_size(census)
                + self.0.worktrees.heap_size(census)
        }

        fn heap_count(&self) -> Option<usize> {
            Some(
                self.0.tags.len()
                    + self.0.remotes.len()
                    + self.0.stashes.len()
                    + self.0.worktrees.len(),
            )
        }
    }

    /// The derived render state: two directory trees and the flattened row
    /// lists built from them. Rebuilt whenever status changes, so this is the
    /// node to watch if the sidebar ever starts growing without bound.
    struct Trees<'a>(&'a Sidebar);

    impl HeapSize for Trees<'_> {
        fn heap_size(&self, census: &mut Census) -> usize {
            self.0.cached_staged_tree.heap_size(census)
                + self.0.cached_unstaged_tree.heap_size(census)
                + self.0.flattened_staged.heap_size(census)
                + self.0.flattened_unstaged.heap_size(census)
        }

        fn heap_count(&self) -> Option<usize> {
            Some(self.0.flattened_staged.len() + self.0.flattened_unstaged.len())
        }
    }

    /// Keyboard navigation and collapse state: index vectors and the directory
    /// keys the collapsed set holds as owned strings.
    struct Nav<'a>(&'a Sidebar);

    impl HeapSize for Nav<'_> {
        fn heap_size(&self, census: &mut Census) -> usize {
            self.0.cached_nav_items.heap_size(census)
                + self.0.collapsed_dirs.heap_size(census)
                + self.0.flattened_local_branches.heap_size(census)
                + self.0.flattened_remote_branches.heap_size(census)
                + self.0.flattened_tags.heap_size(census)
                + self.0.flattened_stashes.heap_size(census)
                + self.0.flattened_worktrees.heap_size(census)
                + self.0.flattened_remotes.heap_size(census)
                + self.0.expanded_sections.heap_size(census)
        }

        fn heap_count(&self) -> Option<usize> {
            Some(self.0.cached_nav_items.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_git::{BranchInfo, FileChangeKind, FileStatus};
    use std::path::PathBuf;

    #[test]
    fn the_panel_scrollbar_ignores_a_rounding_sliver() {
        assert!(!panel_overflows(px(0.)));
        assert!(!panel_overflows(px(0.25)));
        assert!(panel_overflows(px(1.)));
        assert!(panel_overflows(px(240.)));
    }

    #[test]
    fn list_heights_stay_content_sized_when_everything_fits() {
        let heights = distribute_sidebar_list_heights(500.0, &[72.0, 0.0, 120.0], 72.0);
        assert_eq!(heights, vec![72.0, 0.0, 120.0]);
    }

    #[test]
    fn a_single_long_list_fills_the_available_space() {
        let heights = distribute_sidebar_list_heights(400.0, &[0.0, 14040.0, 0.0], 72.0);
        assert_eq!(heights, vec![0.0, 400.0, 0.0]);
    }

    #[test]
    fn short_lists_keep_their_content_height_and_release_the_rest() {
        // 48px of content plus a list that wants far more: the short list keeps
        // its two rows and the long one takes everything that is left.
        let heights = distribute_sidebar_list_heights(400.0, &[48.0, 4800.0], 72.0);
        assert_eq!(heights, vec![48.0, 352.0]);
    }

    #[test]
    fn competing_long_lists_split_the_space_evenly() {
        let heights = distribute_sidebar_list_heights(400.0, &[4800.0, 4800.0], 72.0);
        assert_eq!(heights, vec![200.0, 200.0]);
    }

    #[test]
    fn every_list_keeps_a_usable_viewport_when_space_runs_out() {
        // Six tall sections in a short sidebar: each keeps the minimum viewport
        // and the sidebar itself scrolls.
        let heights = distribute_sidebar_list_heights(120.0, &[4800.0; 6], 72.0);
        assert_eq!(heights, vec![72.0; 6]);
    }

    #[test]
    fn collapsed_sections_are_left_at_zero() {
        let heights = distribute_sidebar_list_heights(100.0, &[0.0, 0.0, 4800.0], 72.0);
        assert_eq!(heights, vec![0.0, 0.0, 100.0]);
    }

    // --- file_change_symbol tests ---

    #[test]
    fn ahead_behind_text_names_only_the_directions_that_drifted() {
        assert_eq!(ahead_behind_text(0, 0), None);
        assert_eq!(ahead_behind_text(2, 0).as_deref(), Some("↑2"));
        assert_eq!(ahead_behind_text(0, 3).as_deref(), Some("↓3"));
        assert_eq!(ahead_behind_text(2, 3).as_deref(), Some("↑2 ↓3"));
    }

    #[test]
    fn the_current_branch_menu_offers_no_checkout_merge_or_delete() {
        let items = RowMenuTarget::Branch {
            name: "main".into(),
            is_head: true,
        }
        .items();
        let events: Vec<SidebarEvent> = items.into_iter().flatten().map(|i| i.event).collect();
        assert_eq!(
            events,
            vec![
                SidebarEvent::BranchReview("main".into()),
                SidebarEvent::BranchRename("main".into()),
                SidebarEvent::BranchCopyName("main".into()),
            ]
        );
    }

    #[test]
    fn a_worktree_menu_offers_what_applies_to_that_worktree() {
        let events = |items: Vec<Option<RowMenuItem>>| -> Vec<Option<SidebarEvent>> {
            items
                .into_iter()
                .map(|item| item.map(|item| item.event))
                .collect()
        };
        assert_eq!(
            events(worktree_menu_items(2, false, true, false, true)),
            vec![Some(SidebarEvent::WorktreePrune)],
            "a missing worktree can only be pruned"
        );

        let current = events(worktree_menu_items(0, true, true, false, false));
        assert!(current.contains(&Some(SidebarEvent::WorktreeReview(0))));
        assert!(!current
            .iter()
            .flatten()
            .any(|event| matches!(event, SidebarEvent::WorktreeRemove(_))));

        let agent = worktree_menu_items(3, false, true, true, false);
        let destructive: Vec<SidebarEvent> = agent
            .iter()
            .flatten()
            .filter(|item| item.destructive)
            .map(|item| item.event.clone())
            .collect();
        assert_eq!(
            destructive,
            vec![
                SidebarEvent::WorktreeRemove(3),
                SidebarEvent::WorktreeRemoveWithBranch(3)
            ]
        );
        assert!(events(agent).contains(&Some(SidebarEvent::WorktreeSetLocked(3, false))));

        let detached = events(worktree_menu_items(4, false, false, false, false));
        assert!(!detached.contains(&Some(SidebarEvent::WorktreeRemoveWithBranch(4))));
        assert!(!detached.contains(&Some(SidebarEvent::WorktreeCreatePr(4))));
    }

    #[test]
    fn the_current_branch_is_the_one_of_the_checkout_in_view() {
        let worktree = |name: &str, branch: Option<&str>, is_current| WorktreeInfo {
            name: name.into(),
            path: PathBuf::from(name),
            branch: branch.map(str::to_owned),
            is_current,
            is_locked: false,
            head_detached: branch.is_none(),
            head_oid: None,
            status: None,
            state: rgitui_git::RepoState::Clean,
            last_modified: None,
            is_missing: false,
        };
        let worktrees = [
            worktree("repo", Some("main"), true),
            worktree("agent", Some("topic"), false),
            worktree("detached", None, false),
        ];
        let branch = |name: &str| BranchInfo {
            is_head: name == "main",
            ..make_branch(name)
        };
        let branches = [branch("main"), branch("topic"), branch("free")];
        let marks = |selected| {
            let checkouts = BranchCheckouts::new(&worktrees, selected);
            branches
                .iter()
                .map(|branch| {
                    (
                        checkouts.is_current(branch),
                        checkouts.elsewhere(branch).map(str::to_owned),
                    )
                })
                .collect::<Vec<_>>()
        };
        let in_repo = vec![(true, None), (false, Some("agent".into())), (false, None)];
        assert_eq!(marks(None), in_repo);
        assert_eq!(marks(Some(0)), in_repo);
        assert_eq!(
            marks(Some(1)),
            [(false, Some("repo".into())), (true, None), (false, None)]
        );
        assert_eq!(
            marks(Some(2)),
            [
                (false, Some("repo".into())),
                (false, Some("agent".into())),
                (false, None)
            ],
            "nothing is current on a detached HEAD"
        );
        assert!(BranchCheckouts::new(&worktrees, None).head_is_in_view(&branches));
        assert!(!BranchCheckouts::new(&worktrees, Some(1)).head_is_in_view(&branches));
        assert!(BranchCheckouts::new(&[], None).is_current(&branches[0]));
    }

    #[test]
    fn destructive_menu_entries_come_last_behind_a_separator() {
        for target in [
            RowMenuTarget::Branch {
                name: "topic".into(),
                is_head: false,
            },
            RowMenuTarget::Stash(git2::Oid::ZERO_SHA1),
        ] {
            let items = target.items();
            let last = items
                .last()
                .and_then(|item| item.as_ref())
                .expect("an entry");
            assert!(last.destructive, "{target:?} ends with a destructive entry");
            assert!(items[items.len() - 2].is_none(), "{target:?} separates it");
            let destructive = items.iter().flatten().filter(|i| i.destructive).count();
            assert_eq!(destructive, 1, "{target:?} has one destructive entry");
        }
    }

    #[test]
    fn a_menu_is_measured_from_its_entries_and_separators() {
        let items = RowMenuTarget::Stash(git2::Oid::ZERO_SHA1).items();
        let size = row_menu_size(&items);
        let expected = 4.0 * ROW_MENU_ITEM_HEIGHT
            + ROW_MENU_SEPARATOR_HEIGHT
            + 2.0 * ROW_MENU_VERTICAL_PADDING
            + 2.0;
        assert_eq!(size.height, px(expected));
    }

    #[test]
    fn conflicted_unstaged_files_open_the_resolver() {
        assert_eq!(
            Sidebar::file_selection_event(
                "src/conflicted.rs".to_string(),
                false,
                FileChangeKind::Conflicted,
            ),
            SidebarEvent::ConflictFileSelected("src/conflicted.rs".to_string())
        );
    }

    #[test]
    fn ordinary_and_staged_files_keep_the_normal_diff_route() {
        assert_eq!(
            Sidebar::file_selection_event(
                "src/modified.rs".to_string(),
                false,
                FileChangeKind::Modified,
            ),
            SidebarEvent::FileSelected {
                path: "src/modified.rs".to_string(),
                staged: false,
            }
        );
        assert_eq!(
            Sidebar::file_selection_event(
                "src/staged.rs".to_string(),
                true,
                FileChangeKind::Conflicted,
            ),
            SidebarEvent::FileSelected {
                path: "src/staged.rs".to_string(),
                staged: true,
            }
        );
    }

    // --- file_kind_counts tests ---

    #[test]
    fn test_file_kind_counts_empty() {
        let files: Vec<FileStatus> = vec![];
        let counts = Sidebar::file_kind_counts(&files);
        assert!(counts.is_empty());
    }

    #[test]
    fn test_file_kind_counts_single_kind() {
        let files = vec![
            make_file("src/main.rs", FileChangeKind::Modified),
            make_file("src/lib.rs", FileChangeKind::Modified),
        ];
        let counts = Sidebar::file_kind_counts(&files);
        assert_eq!(*counts.get(&FileChangeKind::Modified).unwrap(), 2);
        assert_eq!(counts.len(), 1);
    }

    #[test]
    fn test_file_kind_counts_multiple_kinds() {
        let files = vec![
            make_file("src/main.rs", FileChangeKind::Added),
            make_file("src/lib.rs", FileChangeKind::Modified),
            make_file("README.md", FileChangeKind::Added),
            make_file("Cargo.toml", FileChangeKind::Deleted),
        ];
        let counts = Sidebar::file_kind_counts(&files);
        assert_eq!(*counts.get(&FileChangeKind::Added).unwrap(), 2);
        assert_eq!(*counts.get(&FileChangeKind::Modified).unwrap(), 1);
        assert_eq!(*counts.get(&FileChangeKind::Deleted).unwrap(), 1);
        assert_eq!(counts.len(), 3);
    }

    #[test]
    fn test_file_kind_counts_all_kinds() {
        let files = vec![
            make_file("added.rs", FileChangeKind::Added),
            make_file("modified.rs", FileChangeKind::Modified),
            make_file("deleted.rs", FileChangeKind::Deleted),
            make_file("renamed.rs", FileChangeKind::Renamed),
            make_file("copied.rs", FileChangeKind::Copied),
            make_file("typechange.rs", FileChangeKind::TypeChange),
            make_file("untracked.rs", FileChangeKind::Untracked),
            make_file("conflicted.rs", FileChangeKind::Conflicted),
        ];
        let counts = Sidebar::file_kind_counts(&files);
        for kind in [
            FileChangeKind::Added,
            FileChangeKind::Modified,
            FileChangeKind::Deleted,
            FileChangeKind::Renamed,
            FileChangeKind::Copied,
            FileChangeKind::TypeChange,
            FileChangeKind::Untracked,
            FileChangeKind::Conflicted,
        ] {
            assert_eq!(*counts.get(&kind).unwrap(), 1, "kind {kind:?}");
        }
        assert_eq!(counts.len(), 8);
    }

    // --- build_file_tree tests ---

    #[test]
    fn test_build_file_tree_empty() {
        let files: Vec<FileStatus> = vec![];
        let tree = Sidebar::build_file_tree(&files, &HashSet::new());
        assert!(tree.file_indices.is_empty());
        assert!(tree.children.is_empty());
    }

    #[test]
    fn test_build_file_tree_flat_files() {
        // Files with no directory component go directly to root
        let files = vec![
            make_file("a.rs", FileChangeKind::Modified),
            make_file("b.rs", FileChangeKind::Added),
        ];
        let tree = Sidebar::build_file_tree(&files, &HashSet::new());
        // Root-level files are indexed at root with empty parent path
        assert_eq!(tree.file_indices.len(), 2);
    }

    #[test]
    fn test_build_file_tree_nested_files() {
        let files = vec![
            make_file("src/main.rs", FileChangeKind::Modified),
            make_file("src/lib.rs", FileChangeKind::Added),
            make_file("src/foo/bar.rs", FileChangeKind::Deleted),
            make_file("tests/integration_test.rs", FileChangeKind::Added),
        ];
        let tree = Sidebar::build_file_tree(&files, &HashSet::new());
        assert!(tree.children.contains_key("src"));
        assert!(tree.children.contains_key("tests"));
        // src/foo/bar.rs: parent is src/foo, so "foo" is a child of "src" with bar.rs as a file
        let foo_node = tree
            .children
            .get("src")
            .unwrap()
            .children
            .get("foo")
            .unwrap();
        assert_eq!(foo_node.file_indices.len(), 1); // bar.rs
                                                    // tests/integration_test.rs: parent is tests
        assert_eq!(tree.children.get("tests").unwrap().file_indices.len(), 1); // integration_test.rs
    }

    #[test]
    fn test_build_file_tree_deep_nesting() {
        let files = vec![make_file("a/b/c/d/e.rs", FileChangeKind::Modified)];
        let tree = Sidebar::build_file_tree(&files, &HashSet::new());
        let node = tree
            .children
            .get("a")
            .unwrap()
            .children
            .get("b")
            .unwrap()
            .children
            .get("c")
            .unwrap()
            .children
            .get("d")
            .unwrap();
        assert_eq!(node.file_indices.len(), 1);
    }

    #[test]
    fn test_build_file_tree_no_hidden_includes_all() {
        let files = vec![
            make_file("a.rs", FileChangeKind::Modified),
            make_file("b.rs", FileChangeKind::Untracked),
        ];
        // An empty hidden set means "show all" — every file is retained.
        let tree = Sidebar::build_file_tree(&files, &HashSet::new());
        assert_eq!(tree.file_indices.len(), 2);
    }

    #[test]
    fn test_build_file_tree_hidden_kind_is_excluded() {
        // Hiding the untracked kind (clicking the `?` chip) removes untracked
        // files and keeps everything else.
        let files = vec![
            make_file("a.rs", FileChangeKind::Modified),
            make_file("b.rs", FileChangeKind::Untracked),
            make_file("c.rs", FileChangeKind::Modified),
        ];
        let hidden = HashSet::from([FileChangeKind::Untracked]);
        let tree = Sidebar::build_file_tree(&files, &hidden);
        // The untracked file (original index 1) is dropped, and the retained
        // files keep their original indices into the unfiltered slice.
        assert_eq!(tree.file_indices, vec![0, 2]);
        assert_eq!(Sidebar::file_tree_file_count(&tree), 2);
    }

    #[test]
    fn test_build_file_tree_multiple_hidden_kinds_combine() {
        // Hiding several kinds removes all of them, leaving the rest.
        let files = vec![
            make_file("a.rs", FileChangeKind::Added),
            make_file("b.rs", FileChangeKind::Modified),
            make_file("c.rs", FileChangeKind::Untracked),
        ];
        let hidden = HashSet::from([FileChangeKind::Added, FileChangeKind::Modified]);
        let tree = Sidebar::build_file_tree(&files, &hidden);
        assert_eq!(tree.file_indices, vec![2]);
    }

    // --- file_name_color tests ---

    #[test]
    fn test_file_name_color_untracked_is_dimmed() {
        assert_eq!(
            Sidebar::file_name_color(FileChangeKind::Untracked),
            Color::Muted
        );
    }

    #[test]
    fn test_file_name_color_tracked_kinds_use_status_color() {
        for kind in [
            FileChangeKind::Added,
            FileChangeKind::Modified,
            FileChangeKind::Deleted,
            FileChangeKind::Renamed,
            FileChangeKind::Copied,
            FileChangeKind::TypeChange,
            FileChangeKind::Conflicted,
        ] {
            assert_eq!(
                Sidebar::file_name_color(kind),
                Sidebar::file_change_color(kind)
            );
        }
    }

    // --- file_tree_file_count tests ---

    #[test]
    fn test_file_tree_file_count_empty() {
        let node = FileTreeNode::default();
        assert_eq!(Sidebar::file_tree_file_count(&node), 0);
    }

    #[test]
    fn test_file_tree_file_count_only_root_files() {
        let files = vec![
            make_file("a.rs", FileChangeKind::Added),
            make_file("b.rs", FileChangeKind::Modified),
        ];
        let tree = Sidebar::build_file_tree(&files, &HashSet::new());
        assert_eq!(Sidebar::file_tree_file_count(&tree), 2);
    }

    #[test]
    fn test_file_tree_file_count_nested() {
        let files = vec![
            make_file("src/main.rs", FileChangeKind::Modified),
            make_file("src/lib.rs", FileChangeKind::Added),
            make_file("tests/test.rs", FileChangeKind::Modified),
        ];
        let tree = Sidebar::build_file_tree(&files, &HashSet::new());
        assert_eq!(Sidebar::file_tree_file_count(&tree), 3);
    }

    #[test]
    fn test_file_tree_file_count_deep() {
        let files = vec![
            make_file("a/b/c.rs", FileChangeKind::Added),
            make_file("a/d.rs", FileChangeKind::Modified),
        ];
        let tree = Sidebar::build_file_tree(&files, &HashSet::new());
        // a/b/c.rs and a/d.rs = 2 files total
        assert_eq!(Sidebar::file_tree_file_count(&tree), 2);
    }

    // --- filtered_local_indices tests ---
    // Requires Sidebar struct with nav_items set up — testing the pure helper logic.

    #[test]
    fn test_file_tree_node_default() {
        let node = FileTreeNode::default();
        assert!(node.file_indices.is_empty());
        assert!(node.children.is_empty());
    }

    // --- filter_local_branch_indices tests ---

    fn make_branch(name: &str) -> BranchInfo {
        BranchInfo {
            name: name.to_string(),
            is_head: false,
            is_remote: false,
            upstream: None,
            ahead: None,
            behind: None,
            tip_oid: None,
            author_email: None,
            last_commit_time: None,
            is_merged_into_main: None,
            is_merged_into_head: None,
        }
    }

    #[test]
    fn test_filter_branches_empty_filter_returns_all() {
        let branches = vec![
            make_branch("main"),
            make_branch("feature/login"),
            make_branch("feature/logout"),
            make_branch("bugfix/123"),
        ];
        let result = filter_local_branch_indices(&branches, "", false, None);
        assert_eq!(result, vec![0, 1, 2, 3]);
    }

    #[test]
    fn a_press_outside_closes_the_open_popover() {
        let staged = SidebarPopover::ChangeListOptions(ChangeList::Staged);
        let local = SidebarPopover::BranchFilter(BranchFilterTarget::Local);

        // Anywhere else in the window, including other panels.
        assert!(outside_press_closes_popover(Some(staged), None));
        // Another header's button: close this one; that button opens its own.
        assert!(outside_press_closes_popover(Some(staged), Some(local)));
        // Nothing open, nothing to close.
        assert!(!outside_press_closes_popover(None, Some(local)));
    }

    /// The open popover's own button toggles it closed on click. Closing it on
    /// the press as well would let that click reopen it.
    #[test]
    fn a_press_on_the_open_popovers_own_button_is_left_to_the_button() {
        let unstaged = SidebarPopover::ChangeListOptions(ChangeList::Unstaged);
        assert!(!outside_press_closes_popover(
            Some(unstaged),
            Some(unstaged)
        ));
    }

    /// Twenty branches in a tall sidebar used to stop at ten rows and scroll
    /// above a quarter of the sidebar left empty.
    #[test]
    fn a_branch_list_that_fits_shows_every_branch() {
        let row = 24.0;
        let heights =
            distribute_sidebar_list_heights(700.0, &[20.0 * row, 1.0 * row, 0.0], 3.0 * row);
        assert_eq!(heights, vec![20.0 * row, row, 0.0]);
    }

    #[test]
    fn saved_sections_round_trip_and_unknown_ids_are_skipped() {
        for section in SidebarSection::ALL {
            assert_eq!(SidebarSection::from_id(section.id()), Some(section));
        }
        let ids: Vec<String> = ["tags", "nonsense", "staged", "tags"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            sections_from_ids(&ids),
            vec![SidebarSection::Tags, SidebarSection::StagedChanges]
        );
    }

    #[test]
    fn remote_rows_name_the_owner_and_repository() {
        for url in [
            "https://github.com/noahbclarkson/rgitui.git",
            "https://github.com/noahbclarkson/rgitui/",
            "git@github.com:noahbclarkson/rgitui.git",
            "ssh://git@github.com:22/noahbclarkson/rgitui",
        ] {
            assert_eq!(remote_short_name(url), "noahbclarkson/rgitui", "{url}");
        }
        assert_eq!(remote_short_name("https://example.com/repo.git"), "repo");
        assert_eq!(remote_short_name("/srv/git/project.git"), "git/project");
    }

    #[test]
    fn branch_age_filter_uses_last_commit_time() {
        let now = 2_000_000_000;
        let mut recent = make_branch("recent");
        recent.last_commit_time = Some(now - 6 * 24 * 60 * 60);
        let mut old = make_branch("old");
        old.last_commit_time = Some(now - 8 * 24 * 60 * 60);
        let unknown = make_branch("unknown");

        let result = filter_branch_indices(
            &[recent, old, unknown],
            "",
            BranchAgeFilter::SevenDays,
            false,
            None,
            now,
        );

        assert_eq!(result, vec![0]);
    }

    #[test]
    fn test_filter_branches_case_insensitive() {
        let branches = vec![
            make_branch("main"),
            make_branch("feature/login"),
            make_branch("Feature/Logout"),
            make_branch("FEATURE/DASHBOARD"),
        ];
        let result = filter_local_branch_indices(&branches, "feature", false, None);
        assert_eq!(result, vec![1, 2, 3]);
    }

    #[test]
    fn test_filter_branches_substring_match() {
        let branches = vec![
            make_branch("main"),
            make_branch("feature/login"),
            make_branch("hotfix/urgent"),
            make_branch("release/1.0"),
        ];
        // "log" matches feature/login
        let result = filter_local_branch_indices(&branches, "log", false, None);
        assert_eq!(result, vec![1]);
    }

    #[test]
    fn test_filter_branches_no_match_returns_empty() {
        let branches = vec![make_branch("main"), make_branch("feature/login")];
        let result = filter_local_branch_indices(&branches, "xyz", false, None);
        assert!(result.is_empty());
    }

    #[test]
    fn test_filter_branches_empty_branches() {
        let branches: Vec<BranchInfo> = vec![];
        let result = filter_local_branch_indices(&branches, "main", false, None);
        assert!(result.is_empty());
    }

    #[test]
    fn test_filter_branches_single_match() {
        let branches = vec![
            make_branch("main"),
            make_branch("develop"),
            make_branch("feature/xyz"),
        ];
        let result = filter_local_branch_indices(&branches, "develop", false, None);
        assert_eq!(result, vec![1]);
    }

    #[test]
    fn test_filter_branches_matches_prefix_and_suffix() {
        let branches = vec![
            make_branch("main"),
            make_branch("feature/main-auth"),
            make_branch("release/main-v2"),
        ];
        // "main" appears in all three
        let result = filter_local_branch_indices(&branches, "main", false, None);
        assert_eq!(result, vec![0, 1, 2]);
    }

    #[test]
    fn test_filter_branches_special_chars() {
        let branches = vec![
            make_branch("feature/login"),
            make_branch("feature/logout"),
            make_branch("release/v1"),
        ];
        // "/" and digits should work as normal filter characters
        let result = filter_local_branch_indices(&branches, "release/v1", false, None);
        assert_eq!(result, vec![2]);
    }

    #[test]
    fn test_filter_branches_exact_match() {
        let branches = vec![
            make_branch("main"),
            make_branch("release/1.0"),
            make_branch("release/1.1"),
        ];
        let result = filter_local_branch_indices(&branches, "release/1.0", false, None);
        assert_eq!(result, vec![1]);
    }

    // --- Helper ---
    fn make_file(path: &str, kind: FileChangeKind) -> FileStatus {
        FileStatus {
            path: PathBuf::from(path),
            kind,
            old_path: None,
            additions: 0,
            deletions: 0,
        }
    }
}

/// Drives a real `Sidebar` in a headless window to check that its header
/// popovers close on a press anywhere outside them, not only inside the sidebar.
#[cfg(test)]
mod popover_view_tests {
    use gpui::prelude::*;
    use gpui::{div, point, px, Context, Entity, MouseButton, Render, Window};
    use rgitui_git::{FileChangeKind, FileStatus, StashEntry};
    use rgitui_test_support::ViewTest;

    use super::{ChangeList, RowMenuTarget, Sidebar, SidebarItem, SidebarPopover};

    const SIDEBAR_WIDTH: f32 = 400.0;

    /// The sidebar beside an empty panel standing in for the commit graph.
    struct Host {
        sidebar: Entity<Sidebar>,
    }

    impl Host {
        fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
            rgitui_settings::init_test(cx);
            let sidebar = cx.new(Sidebar::new);
            sidebar.update(cx, |sidebar, cx| {
                let file = FileStatus {
                    path: "src/main.rs".into(),
                    kind: FileChangeKind::Modified,
                    old_path: None,
                    additions: 3,
                    deletions: 1,
                };
                sidebar.update_status(vec![file.clone()], vec![file], cx);
            });
            Self { sidebar }
        }
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_row()
                .child(
                    div()
                        .w(px(SIDEBAR_WIDTH))
                        .h_full()
                        .child(self.sidebar.clone()),
                )
                .child(div().id("graph-stand-in").flex_1().h_full())
        }
    }

    fn open_popover(host: &ViewTest<Host>) -> Option<SidebarPopover> {
        host.read(|host, cx| host.sidebar.read(cx).open_popover)
    }

    fn open_staged_options(host: &mut ViewTest<Host>) {
        host.update(|host, window, cx| {
            host.sidebar.update(cx, |sidebar, cx| {
                sidebar.toggle_popover(
                    SidebarPopover::ChangeListOptions(ChangeList::Staged),
                    window,
                    cx,
                );
            });
        });
        host.draw();
        assert_eq!(
            open_popover(host),
            Some(SidebarPopover::ChangeListOptions(ChangeList::Staged))
        );
    }

    #[test]
    fn a_click_in_another_panel_closes_the_popover() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        open_staged_options(&mut host);

        host.simulate_click(point(px(SIDEBAR_WIDTH + 300.), px(300.)), MouseButton::Left);

        assert_eq!(open_popover(&host), None);
    }

    #[test]
    fn a_click_elsewhere_in_the_sidebar_closes_the_popover() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        open_staged_options(&mut host);

        host.simulate_click(point(px(40.), px(900.)), MouseButton::Left);

        assert_eq!(open_popover(&host), None);
    }

    /// A click on a row moves the keyboard cursor to it, so the arrow keys
    /// carry on from the row the user picked.
    #[test]
    fn clicking_a_file_row_moves_the_keyboard_cursor_there() {
        let mut host = ViewTest::open(Host::new);
        host.draw();

        // The eight section headers: Branches and Remotes are open and empty
        // (a placeholder row each), the separator, then the Staged header and
        // its "src/" directory row; the file row is next.
        let item_h = 24.0;
        let file_row_top = item_h
            + super::SIDEBAR_EMPTY_ROW_HEIGHT
            + item_h
            + super::SIDEBAR_EMPTY_ROW_HEIGHT
            + 4.0 * item_h
            + super::SIDEBAR_SEPARATOR_HEIGHT
            + 2.0 * item_h;
        host.simulate_click(
            point(px(120.), px(file_row_top + item_h / 2.)),
            MouseButton::Left,
        );

        // Headers 0-5, Staged header 6, its directory 7, the file 8.
        let (cursor, selected) = host.read(|host, cx| {
            let sidebar = host.sidebar.read(cx);
            (sidebar.keyboard_index, sidebar.selected_file.clone())
        });
        assert_eq!(cursor, Some(8));
        assert_eq!(selected.map(|(_, staged)| staged), Some(true));
    }

    fn status(path: &str) -> FileStatus {
        FileStatus {
            path: path.into(),
            kind: FileChangeKind::Modified,
            old_path: None,
            additions: 1,
            deletions: 0,
        }
    }

    /// The path of the unstaged file under the keyboard cursor.
    fn cursor_file(host: &ViewTest<Host>) -> Option<String> {
        host.read(|host, cx| {
            let sidebar = host.sidebar.read(cx);
            match sidebar.selected_nav_item()? {
                SidebarItem::UnstagedFile(i) => {
                    Some(sidebar.unstaged.get(i)?.path.display().to_string())
                }
                _ => None,
            }
        })
    }

    fn put_cursor_on_unstaged(host: &mut ViewTest<Host>, path: &str) {
        host.update(|host, _, cx| {
            host.sidebar.update(cx, |sidebar, _| {
                let index = sidebar
                    .cached_nav_items
                    .iter()
                    .position(|item| match item {
                        SidebarItem::UnstagedFile(i) => {
                            sidebar.unstaged[*i].path == std::path::Path::new(path)
                        }
                        _ => false,
                    })
                    .expect("the file has a row");
                sidebar.set_cursor(index);
            });
        });
    }

    fn set_unstaged(host: &mut ViewTest<Host>, paths: &[&str]) {
        let files: Vec<FileStatus> = paths.iter().map(|path| status(path)).collect();
        host.update(|host, _, cx| {
            host.sidebar.update(cx, |sidebar, cx| {
                sidebar.update_status(Vec::new(), files, cx)
            });
        });
    }

    #[test]
    fn the_keyboard_cursor_follows_its_file_through_a_refresh() {
        let mut host = ViewTest::open(Host::new);
        set_unstaged(&mut host, &["m.rs", "z.rs"]);
        put_cursor_on_unstaged(&mut host, "z.rs");

        set_unstaged(&mut host, &["a.rs", "m.rs", "z.rs"]);

        assert_eq!(cursor_file(&host).as_deref(), Some("z.rs"));
    }

    #[test]
    fn the_cursor_stays_in_place_when_its_file_leaves_the_list() {
        let mut host = ViewTest::open(Host::new);
        set_unstaged(&mut host, &["a.rs", "b.rs", "c.rs"]);
        put_cursor_on_unstaged(&mut host, "b.rs");

        set_unstaged(&mut host, &["a.rs", "c.rs"]);
        assert_eq!(cursor_file(&host).as_deref(), Some("c.rs"));

        set_unstaged(&mut host, &["a.rs"]);
        assert_eq!(cursor_file(&host).as_deref(), Some("a.rs"));
    }

    #[test]
    fn a_stash_menu_closes_when_the_stash_list_changes() {
        let mut host = ViewTest::open(Host::new);
        let stash = |index: usize, id: u8| StashEntry {
            index,
            message: format!("WIP {id}"),
            oid: git2::Oid::from_bytes(&[id; 20]).expect("an oid"),
        };
        host.update(|host, _, cx| {
            host.sidebar.update(cx, |sidebar, cx| {
                sidebar.update_stashes(vec![stash(0, 1)], cx);
                sidebar.show_row_menu(
                    RowMenuTarget::Stash(git2::Oid::ZERO_SHA1),
                    point(px(40.), px(200.)),
                    cx,
                );
                sidebar.update_stashes(vec![stash(0, 2), stash(1, 1)], cx);
                assert!(sidebar.row_menu.is_none());
            });
        });
    }

    #[test]
    fn a_click_in_another_panel_closes_the_stash_menu() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        host.update(|host, _, cx| {
            host.sidebar.update(cx, |sidebar, cx| {
                sidebar.show_row_menu(
                    RowMenuTarget::Stash(git2::Oid::ZERO_SHA1),
                    point(px(40.), px(200.)),
                    cx,
                );
            });
        });
        host.draw();

        host.simulate_click(point(px(SIDEBAR_WIDTH + 300.), px(300.)), MouseButton::Left);

        assert!(host.read(|host, cx| host.sidebar.read(cx).row_menu.is_none()));
    }
}
