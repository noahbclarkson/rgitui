mod bottom_views;
#[cfg(feature = "perf")]
mod census;
mod commands;
mod events;
mod file_actions;
mod focus;
mod key_handler;
mod layout;
mod network_activity;
mod operations;
mod outcome;
mod shown_file;
mod state;
mod tabs;
mod undo;
mod update_checker;
#[cfg(test)]
mod view_tests;
mod workspaces;
mod worktrees;

pub(crate) use bottom_views::ReflogSource;
pub(crate) use layout::open_editor;
pub(crate) use state::*;
pub(crate) use undo::{UndoAction, UndoStack};

use std::path::PathBuf;
use std::time::Instant;

use gpui::prelude::*;
use gpui::{div, Bounds, Context, Entity, EventEmitter, Focusable, Render, Window, WindowHandle};
use rgitui_ai::AiGenerator;
use rgitui_git::GitProject;
use rgitui_i18n::{t, Message};

use crate::{ToastKind, ToastLayer};

/// Marker types for drag-resize handles — each implements Render to serve as the drag ghost view.
#[derive(Clone)]
pub(super) struct SidebarResize;
impl Render for SidebarResize {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Clone)]
pub(super) enum SettingsWindowRequest {
    Default,
    Ai,
    Accounts { host: Option<String> },
}

fn apply_settings_window_request(
    view: &mut crate::SettingsView,
    request: &SettingsWindowRequest,
    cx: &mut Context<crate::SettingsView>,
) {
    match request {
        SettingsWindowRequest::Default => {}
        SettingsWindowRequest::Ai => view.show_ai_section(cx),
        SettingsWindowRequest::Accounts { host } => {
            view.show_accounts_section(host.clone(), cx);
        }
    }
}

#[derive(Clone)]
pub(super) struct DetailPanelResize;
impl Render for DetailPanelResize {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Clone)]
pub(super) struct DiffViewerResize;
impl Render for DiffViewerResize {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Clone)]
pub(super) struct CommitInputResize;
impl Render for CommitInputResize {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Which view is active in the bottom panel (diff viewer area).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BottomPanelMode {
    Diff,
    Blame,
    FileHistory,
    Reflog,
    Submodules,
    GlobalSearch,
    Bisect,
    /// Every worktree of the repository, one row each.
    Worktrees,
}

/// Which view is active in the right panel column above the commit panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RightPanelMode {
    Details,
    Issues,
    PullRequests,
    BranchHealth,
    Stashes,
}

impl RightPanelMode {
    pub(super) fn from_settings(tab: rgitui_settings::RightPanelTab) -> Self {
        use rgitui_settings::RightPanelTab;
        match tab {
            RightPanelTab::Details => Self::Details,
            RightPanelTab::Issues => Self::Issues,
            RightPanelTab::PullRequests => Self::PullRequests,
            RightPanelTab::BranchHealth => Self::BranchHealth,
            RightPanelTab::Stashes => Self::Stashes,
        }
    }

    pub(super) fn to_settings(self) -> rgitui_settings::RightPanelTab {
        use rgitui_settings::RightPanelTab;
        match self {
            Self::Details => RightPanelTab::Details,
            Self::Issues => RightPanelTab::Issues,
            Self::PullRequests => RightPanelTab::PullRequests,
            Self::BranchHealth => RightPanelTab::BranchHealth,
            Self::Stashes => RightPanelTab::Stashes,
        }
    }
}

/// Identifies the exact diff selection whose auxiliary views are cached.
///
/// Working-tree content can change without its path changing, so the diff
/// viewer generation is part of the key. The repository path also distinguishes
/// the main checkout from an inspected worktree in the same project tab.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ViewCacheKey {
    pub repo_path: PathBuf,
    pub file_path: String,
    pub commit_id: Option<String>,
    pub diff_generation: u64,
}

#[derive(Clone, Debug)]
pub(super) enum ViewCacheEntry<T> {
    Loading,
    Ready(T),
    Unavailable(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ViewAvailability {
    Loading,
    Available,
    Unavailable,
}

impl<T> ViewCacheEntry<T> {
    fn availability(&self) -> ViewAvailability {
        match self {
            Self::Loading => ViewAvailability::Loading,
            Self::Ready(_) => ViewAvailability::Available,
            Self::Unavailable(_) => ViewAvailability::Unavailable,
        }
    }
}

/// Shared single-flight caches for blame and file history. Entries are reserved
/// as `Loading` before background work starts, which prevents a fast click from
/// launching the same Git command a second time. Failed or empty results are
/// retained as `Unavailable` so the matching tab can stay disabled.
#[derive(Clone)]
pub(super) struct ViewCaches {
    pub blame: std::sync::Arc<
        std::sync::Mutex<
            crate::cache::LruCache<ViewCacheKey, ViewCacheEntry<Vec<rgitui_git::BlameLine>>>,
        >,
    >,
    pub history: std::sync::Arc<
        std::sync::Mutex<
            crate::cache::LruCache<ViewCacheKey, ViewCacheEntry<Vec<rgitui_git::FileHistoryEntry>>>,
        >,
    >,
    /// Commit diffs by commit and the options they were computed under.
    pub diff: std::sync::Arc<std::sync::Mutex<events::CommitDiffCache>>,
}

/// The most the commit-diff cache of one tab may hold, in bytes.
///
/// It holds the commits the cursor visited and the few either side of it that
/// are fetched ahead. A typical commit's diff is tens to a few hundred
/// kilobytes, so 64 MiB keeps a long walk through history warm; a vendored
/// dependency bump can be tens of megabytes alone, and the budget is what stops
/// two hundred of those from staying resident.
const COMMIT_DIFF_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// The most the file-history cache of one tab may hold, in bytes. An entry is
/// at most fifty commits, a few kilobytes each even with long messages, so
/// this holds every entry the count allows unless messages run to pages.
const FILE_HISTORY_CACHE_BYTES: usize = 4 * 1024 * 1024;

/// Roughly what a file history entry holds on the heap.
fn file_history_bytes(entry: &ViewCacheEntry<Vec<rgitui_git::FileHistoryEntry>>) -> usize {
    let signature =
        |signature: &rgitui_git::Signature| signature.name.capacity() + signature.email.capacity();
    match entry {
        ViewCacheEntry::Loading => 0,
        ViewCacheEntry::Unavailable(reason) => reason.capacity(),
        ViewCacheEntry::Ready(entries) => entries
            .iter()
            .map(|entry| {
                let commit = &entry.commit;
                std::mem::size_of::<rgitui_git::FileHistoryEntry>()
                    + entry.path.as_os_str().len()
                    + commit.short_id.capacity()
                    + commit.summary.capacity()
                    + commit.message.capacity()
                    + signature(&commit.author)
                    + signature(&commit.committer)
                    + commit.co_authors.iter().map(signature).sum::<usize>()
                    + commit.parent_oids.capacity() * std::mem::size_of::<git2::Oid>()
                    + commit.refs.capacity() * std::mem::size_of::<rgitui_git::RefLabel>()
            })
            .sum(),
    }
}

impl ViewCaches {
    fn new() -> Self {
        Self {
            blame: std::sync::Arc::new(std::sync::Mutex::new(crate::cache::LruCache::new(24))),
            history: std::sync::Arc::new(std::sync::Mutex::new(
                crate::cache::LruCache::with_budget(
                    24,
                    FILE_HISTORY_CACHE_BYTES,
                    file_history_bytes,
                ),
            )),
            diff: std::sync::Arc::new(std::sync::Mutex::new(crate::cache::LruCache::with_budget(
                200,
                COMMIT_DIFF_CACHE_BYTES,
                |diff: &std::sync::Arc<rgitui_git::CommitDiff>| diff.approx_heap_bytes(),
            ))),
        }
    }

    fn blame_availability(&self, key: &ViewCacheKey) -> ViewAvailability {
        self.blame
            .lock()
            .ok()
            .and_then(|cache| cache.peek(key).map(ViewCacheEntry::availability))
            .unwrap_or(ViewAvailability::Loading)
    }

    fn history_availability(&self, key: &ViewCacheKey) -> ViewAvailability {
        self.history
            .lock()
            .ok()
            .and_then(|cache| cache.peek(key).map(ViewCacheEntry::availability))
            .unwrap_or(ViewAvailability::Loading)
    }
}

#[derive(Clone)]
pub(super) struct ProjectTab {
    pub name: String,
    pub project: Entity<GitProject>,
    pub graph: Entity<rgitui_graph::GraphView>,
    pub diff_viewer: Entity<rgitui_diff::DiffViewer>,
    pub blame_view: Entity<crate::BlameView>,
    pub file_history_view: Entity<crate::FileHistoryView>,
    pub reflog_view: Entity<crate::ReflogView>,
    pub bisect_view: Entity<crate::BisectView>,
    pub submodule_view: Entity<crate::SubmoduleView>,
    pub detail_panel: Entity<crate::DetailPanel>,
    pub sidebar: Entity<crate::Sidebar>,
    pub commit_panel: Entity<crate::CommitPanel>,
    pub toolbar: Entity<crate::Toolbar>,
    pub issues_panel: Entity<crate::IssuesPanel>,
    pub prs_panel: Entity<crate::PrsPanel>,
    pub branch_health_panel: Entity<crate::BranchHealthPanel>,
    pub stashes_panel: Entity<crate::StashesPanel>,
    pub global_search_view: Entity<crate::GlobalSearchView>,
    pub right_panel_mode: RightPanelMode,
    pub bottom_panel_mode: BottomPanelMode,
    pub caches: ViewCaches,
    pub inspecting_worktree: Option<InspectingWorktree>,
    pub operations: state::TabOperations,
    /// The change open in the diff pane, while it is one of a list.
    pub shown_change: Option<shown_file::ShownChange>,
    /// The file to open that commit on, once its diff is there.
    pub wanted_file: Option<(git2::Oid, PathBuf)>,
    /// What each worktree looked like when the user last inspected or
    /// reviewed it, and which have changed since.
    pub seen_worktrees: crate::worktree_seen::SeenWorktrees,
    pub unseen_worktrees: std::collections::HashSet<PathBuf>,
    pub worktrees_panel: Entity<crate::worktrees_panel::WorktreesPanel>,
    /// The workspace's listeners on the entities above. They hold strong
    /// handles to one another's entities, so they go with the tab: left
    /// behind, they would keep a closed repository open and watched.
    pub _subscriptions: std::rc::Rc<[gpui::Subscription]>,
}

impl ProjectTab {
    pub(super) fn effective_repo_path(&self, cx: &gpui::App) -> PathBuf {
        self.inspecting_worktree
            .as_ref()
            .map(|worktree| worktree.path.clone())
            .unwrap_or_else(|| self.project.read(cx).repo_path().to_path_buf())
    }

    /// Whether one of the views that take turns filling the bottom panel holds
    /// focus.
    pub(super) fn bottom_panel_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.bottom_view_with_focus(window, cx).is_some()
    }

    /// Which of the bottom panel's views holds focus, whether or not it is
    /// the one being drawn.
    fn bottom_view_with_focus(&self, window: &Window, cx: &gpui::App) -> Option<BottomPanelMode> {
        let views = [
            (
                BottomPanelMode::Diff,
                self.diff_viewer.read(cx).is_focused(window),
            ),
            (
                BottomPanelMode::Blame,
                self.blame_view.read(cx).is_focused(window),
            ),
            (
                BottomPanelMode::FileHistory,
                self.file_history_view.read(cx).is_focused(window),
            ),
            (
                BottomPanelMode::Reflog,
                self.reflog_view.read(cx).is_focused(window),
            ),
            (
                BottomPanelMode::Submodules,
                self.submodule_view.read(cx).is_focused(window),
            ),
            (
                BottomPanelMode::GlobalSearch,
                self.global_search_view.read(cx).is_focused(window),
            ),
            (
                BottomPanelMode::Bisect,
                self.bisect_view.read(cx).is_focused(window),
            ),
            (
                BottomPanelMode::Worktrees,
                self.worktrees_panel.read(cx).is_focused(window),
            ),
        ];
        views
            .into_iter()
            .find_map(|(mode, focused)| focused.then_some(mode))
    }

    /// Whether focus sits in a bottom-panel view other than the one being
    /// drawn. Only the view showing is in the element tree, so focus left in
    /// another is outside every dispatch path and no command reaches the
    /// workspace until something is clicked.
    pub(super) fn bottom_focus_stranded(&self, window: &Window, cx: &gpui::App) -> bool {
        self.bottom_view_with_focus(window, cx)
            .is_some_and(|focused| focused != self.bottom_panel_mode)
    }

    /// Which of the right column's views holds focus, whether or not it is the
    /// one being drawn.
    pub(super) fn right_view_with_focus(
        &self,
        window: &Window,
        cx: &gpui::App,
    ) -> Option<RightPanelMode> {
        let views = [
            (
                RightPanelMode::Details,
                self.detail_panel.read(cx).is_focused(window),
            ),
            (
                RightPanelMode::Issues,
                self.issues_panel
                    .focus_handle(cx)
                    .contains_focused(window, cx),
            ),
            (
                RightPanelMode::PullRequests,
                self.prs_panel.focus_handle(cx).contains_focused(window, cx),
            ),
            (
                RightPanelMode::BranchHealth,
                self.branch_health_panel
                    .focus_handle(cx)
                    .contains_focused(window, cx),
            ),
            (
                RightPanelMode::Stashes,
                self.stashes_panel
                    .focus_handle(cx)
                    .contains_focused(window, cx),
            ),
        ];
        views
            .into_iter()
            .find_map(|(mode, focused)| focused.then_some(mode))
    }

    /// Whether the right column's view changed while the one before it held
    /// focus.
    pub(super) fn right_focus_stranded(&self, window: &Window, cx: &gpui::App) -> bool {
        self.right_view_with_focus(window, cx)
            .is_some_and(|focused| focused != self.right_panel_mode)
    }

    /// Focus the view the right column shows. Only that one is drawn; focusing
    /// another would strand focus.
    fn focus_right_panel(&self, window: &mut Window, cx: &mut gpui::App) {
        let handle = match self.right_panel_mode {
            RightPanelMode::Details => {
                self.detail_panel
                    .update(cx, |panel, cx| panel.focus(window, cx));
                return;
            }
            RightPanelMode::Issues => self.issues_panel.focus_handle(cx),
            RightPanelMode::PullRequests => self.prs_panel.focus_handle(cx),
            RightPanelMode::BranchHealth => self.branch_health_panel.focus_handle(cx),
            RightPanelMode::Stashes => self.stashes_panel.focus_handle(cx),
        };
        window.focus(&handle, cx);
    }

    pub(super) fn current_view_cache_key(&self, cx: &gpui::App) -> Option<ViewCacheKey> {
        let diff_viewer = self.diff_viewer.read(cx);
        let file_path = diff_viewer.file_path()?.to_string();
        let commit_id = diff_viewer.commit_id().map(str::to_string);
        Some(ViewCacheKey {
            repo_path: self.effective_repo_path(cx),
            file_path,
            commit_id,
            diff_generation: diff_viewer.generation(),
        })
    }
}

/// The linked worktree the active tab is inspecting.
///
/// Deliberately holds no branch: the branch is read live from the project
/// snapshot at render time. A copy taken when the worktree was clicked went
/// stale the moment anything switched branches inside that checkout.
#[derive(Clone, Debug)]
pub(super) struct InspectingWorktree {
    pub name: String,
    pub path: PathBuf,
}

/// Events from the workspace.
#[derive(Debug, Clone)]
pub enum WorkspaceEvent {
    OpenRepo(String),
}

/// A panel keyboard focus can be moved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FocusedPanel {
    Sidebar,
    Graph,
    DetailPanel,
    DiffViewer,
}

impl FocusedPanel {
    /// The panel after this one in Tab order.
    fn next(self) -> Self {
        match self {
            Self::Sidebar => Self::Graph,
            Self::Graph => Self::DetailPanel,
            Self::DetailPanel => Self::DiffViewer,
            Self::DiffViewer => Self::Sidebar,
        }
    }

    /// The panel before this one in Tab order.
    fn prev(self) -> Self {
        match self {
            Self::Sidebar => Self::DiffViewer,
            Self::Graph => Self::Sidebar,
            Self::DetailPanel => Self::Graph,
            Self::DiffViewer => Self::DetailPanel,
        }
    }

    fn is_hidden(self, hidden: PanelVisibility) -> bool {
        match self {
            Self::Sidebar => hidden.sidebar_hidden,
            Self::Graph => hidden.graph_hidden,
            Self::DetailPanel => hidden.right_panel_hidden,
            Self::DiffViewer => false,
        }
    }

    /// The panel that takes a focus request made for this one. A hidden panel
    /// has no element to hold focus, so its requests go to the bottom panel,
    /// which is always drawn and fills the space the others gave up.
    fn available(self, hidden: PanelVisibility) -> Self {
        if self.is_hidden(hidden) {
            Self::DiffViewer
        } else {
            self
        }
    }

    /// Where Tab (`forward`) or Shift+Tab moves focus from `current`, stepping
    /// over hidden panels. With nothing focused the cycle starts at the graph,
    /// which [`Self::available`] then resolves.
    fn cycle(current: Option<Self>, forward: bool, hidden: PanelVisibility) -> Self {
        let step = |panel: Self| if forward { panel.next() } else { panel.prev() };
        let Some(current) = current else {
            return Self::Graph;
        };
        let mut target = step(current);
        // The diff viewer is never hidden, so this ends within a lap.
        while target.is_hidden(hidden) {
            target = step(target);
        }
        target
    }
}

/// Tracks a long-running git operation in progress.
#[derive(Clone)]
pub(super) struct ActiveOperation {
    pub id: u64,
    pub label: Message,
    pub started_at: Instant,
}

/// What git printed for an operation that succeeded, once asked for.
#[derive(Clone)]
pub(super) struct OperationOutput {
    pub operation: Message,
    pub output: gpui::SharedString,
}

/// What the status bar says for a few seconds after something happened.
#[derive(Clone)]
pub(super) struct StatusMessage {
    pub text: Message,
    pub is_error: bool,
}

/// A pending "new release available" banner shown above the status bar.
#[derive(Debug, Clone)]
pub(super) struct UpdateNotification {
    pub latest_version: String,
    pub current_version: String,
    pub release_url: String,
}

/// The root workspace view.
pub struct Workspace {
    pub(super) tabs: Vec<ProjectTab>,
    pub(super) active_tab: usize,
    pub(super) ai: Entity<AiGenerator>,
    pub(super) github_data: Entity<crate::github_data_service::GithubDataService>,
    pub(super) layout: LayoutState,
    pub(super) dialogs: DialogState,
    pub(super) overlays: OverlayState,
    pub(super) operations: OperationState,
    pub(super) focus: FocusState,
    pub(super) toast_layer: Entity<ToastLayer>,
    pub(super) active_workspace_id: Option<String>,
    pub(super) status_message: Option<StatusMessage>,
    pub(super) status_message_gen: u64,
    pub(super) undo_stack: UndoStack,
    pub(super) layout_save_task: Option<gpui::Task<()>>,
    /// The UI font, shared with the settings window through [`crate::ui_font`].
    pub(super) cached_ui_font: crate::ui_font::UiFontCache,
    pub(super) update_notification: Option<UpdateNotification>,
    pub(super) settings_window: Option<WindowHandle<crate::SettingsWindow>>,
    pub(super) settings_window_opening: bool,
    pub(super) pending_settings_request: Option<SettingsWindowRequest>,
    pub(super) _settings_window_closed_subscription: Option<gpui::Subscription>,
    /// Keeps the [`crate::keymap::KeymapState`] observer alive so `keymap.json`
    /// reload problems are toasted as they happen.
    pub(super) _keymap_subscription: gpui::Subscription,
    /// Redraws every panel from scratch when the theme or settings change.
    ///
    /// The main panels are cached views (see `layout.rs`): gpui reuses their
    /// last frame until the panel itself is notified, and a global changing is
    /// not a notification. Both globals are read throughout render — colours,
    /// compactness, graph style — so a change to either refreshes the windows,
    /// which is the one thing that bypasses every cache.
    pub(super) _appearance_subscriptions: [gpui::Subscription; 2],
    /// GitHub panel visibility, window focus and the automatic fetch.
    pub(super) network: network_activity::NetworkActivity,
    /// The home screen. Shown while there are no tabs, and over them on
    /// request (`home_visible`), leaving them as they were.
    pub(super) home: Entity<crate::WorkspaceHome>,
    pub(super) home_visible: bool,
    /// Workspaces switched away from, most recent first, with their tabs
    /// still open.
    pub(super) parked_workspaces: Vec<(String, workspaces::ParkedWorkspace)>,
    /// Repositories of the open workspace that could not be opened.
    pub(super) unavailable_repos: Vec<tabs::UnavailableRepo>,
    /// When each project last fetched in this session, as a Unix timestamp.
    pub(super) last_fetched: std::collections::HashMap<gpui::EntityId, i64>,
}

/// Smallest width the left sidebar may take, whether reached by dragging the
/// resize handle or loaded from persisted settings. Keeps section headers like
/// the worktree controls readable instead of clipping their contents away.
pub(super) const MIN_SIDEBAR_WIDTH: f32 = 200.0;

impl EventEmitter<WorkspaceEvent> for Workspace {}

impl Workspace {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // Install the cross-window action channel before any child entity that
        // might want to send through it can be created. The settings window
        // lives in a separate OS window, so it can only reach us via this
        // App-scoped global. The receiver pumps actions back onto the
        // workspace entity until the entity is dropped.
        let (settings_action_tx, settings_action_rx) = crate::settings_window::channel();
        cx.set_global(crate::SettingsWindowActionGlobal(settings_action_tx));
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            while let Ok(action) = settings_action_rx.recv().await {
                if this.upgrade().is_none() {
                    break;
                }
                let weak = this.clone();
                cx.update(|app| {
                    if let Some(entity) = weak.upgrade() {
                        entity.update(app, |workspace, cx| {
                            workspace.handle_settings_window_action(action, cx);
                        });
                    }
                });
            }
        })
        .detach();

        // Both, because either can come first. Quitting from the keyboard or
        // the menu reaches `on_app_quit` with the workspace still alive; closing
        // the main window drops the workspace, possibly before the quit runs.
        cx.on_app_quit(|this, cx| {
            this.flush_pending_layout_save(cx);
            async {}
        })
        .detach();
        cx.on_release(|this, cx| this.flush_pending_layout_save(cx))
            .detach();

        let ai = cx.new(|_cx| AiGenerator::new());
        let github_data = cx.new(|_cx| crate::github_data_service::GithubDataService::new());
        let command_palette = cx.new(crate::CommandPalette::new);
        let interactive_rebase = cx.new(crate::InteractiveRebase::new);
        let theme_editor = cx.new(crate::ThemeEditorDialog::new_for_active_theme);
        let toast_layer = cx.new(ToastLayer::new);

        let branch_dialog = cx.new(crate::BranchDialog::new);
        let tag_dialog = cx.new(crate::TagDialog::new);
        let commit_message_dialog = cx.new(crate::CommitMessageDialog::new);
        let worktree_dialog = cx.new(crate::WorktreeDialog::new);
        let rename_dialog = cx.new(crate::RenameDialog::new);
        let confirm_dialog = cx.new(crate::ConfirmDialog::new);
        let stash_save_dialog = cx.new(crate::StashSaveDialog::new);
        let stash_branch_dialog = cx.new(crate::StashBranchDialog::new);
        let create_pr_dialog = cx.new(crate::CreatePrDialog::new);
        let repo_clone_dialog = cx.new(crate::RepoCloneDialog::new);
        let repo_opener = cx.new(crate::RepoOpener::new);
        let shortcuts_help = cx.new(crate::ShortcutsHelp::new);
        let workspace_switcher = cx.new(crate::WorkspaceSwitcher::new);
        let ref_picker = cx.new(crate::ref_picker::RefPicker::new);
        Self::subscribe_ref_picker(&ref_picker, cx);
        let workspace_dialog = cx.new(crate::WorkspaceDialog::new);
        let home = cx.new(crate::WorkspaceHome::new);
        // Until a repository opens, home is what the window shows.
        home.update(cx, |home, cx| home.open(false, cx));
        Self::subscribe_home(&home, cx);
        Self::subscribe_workspace_switcher(&workspace_switcher, cx);
        Self::subscribe_workspace_dialog(&workspace_dialog, cx);

        // Set up all event subscriptions
        events::subscribe_interactive_rebase(cx, &interactive_rebase);
        events::subscribe_ai(cx, &ai);
        events::subscribe_command_palette(cx, &command_palette);
        events::subscribe_branch_dialog(cx, &branch_dialog);
        events::subscribe_tag_dialog(cx, &tag_dialog);
        events::subscribe_commit_message_dialog(cx, &commit_message_dialog);
        events::subscribe_worktree_dialog(cx, &worktree_dialog);
        events::subscribe_rename_dialog(cx, &rename_dialog);
        events::subscribe_confirm_dialog(cx, &confirm_dialog);
        events::subscribe_stash_save_dialog(cx, &stash_save_dialog);
        events::subscribe_stash_branch_dialog(cx, &stash_branch_dialog);
        events::subscribe_create_pr_dialog(cx, &create_pr_dialog);
        events::subscribe_repo_opener(cx, &repo_opener);
        events::subscribe_repo_clone_dialog(cx, &repo_clone_dialog);
        events::subscribe_shortcuts_help(cx, &shortcuts_help);

        // Restore layout dimensions from saved settings
        let layout_settings = if let Some(state) = cx.try_global::<rgitui_settings::SettingsState>()
        {
            state.settings().layout.clone()
        } else {
            rgitui_settings::LayoutSettings::default()
        };
        let mut layout = LayoutState {
            sidebar_width: MIN_SIDEBAR_WIDTH,
            detail_panel_width: layout_settings.detail_panel_width,
            diff_viewer_height: layout_settings.diff_viewer_height,
            commit_input_height: layout_settings.commit_input_height,
            visibility: PanelVisibility::default(),
            focus_mode_restore: None,
            right_panel_tab: layout_settings.right_panel_tab,
            sidebar_sections: None,
            detail_metadata_height: None,
            content_bounds: Bounds::default(),
            right_panel_bounds: Bounds::default(),
            right_tab_scroll: gpui::ScrollHandle::new(),
            project_tab_scroll: gpui::ScrollHandle::new(),
        };
        layout.apply(&layout_settings);

        Self {
            tabs: Vec::new(),
            active_tab: 0,
            ai,
            github_data,
            layout,
            dialogs: DialogState {
                branch_dialog,
                tag_dialog,
                commit_message_dialog,
                rename_dialog,
                confirm_dialog,
                stash_save_dialog,
                worktree_dialog,
                stash_branch_dialog,
                create_pr_dialog,
                repo_clone_dialog,
                workspace_dialog,
                stash_target: None,
            },
            overlays: OverlayState {
                command_palette,
                interactive_rebase,
                repo_opener,
                tab_menu: None,
                shortcuts_help,
                theme_editor,
                workspace_switcher,
                ref_picker,
            },
            operations: OperationState {
                last_success: None,
                auth_retry: None,
                ai_target: None,
                partial_changes: Vec::new(),
            },
            focus: FocusState {
                overlay_focus: focus::OverlayFocus::default(),
                drawn_panels: focus::DrawnPanels::default(),
                initial_focus_taken: false,
                home_focus: cx.focus_handle(),
                crash_recovery_available: false,
                crash_recovery_shown: false,
            },
            toast_layer,
            active_workspace_id: None,
            status_message: None,
            status_message_gen: 0,
            undo_stack: UndoStack::new(),
            layout_save_task: None,
            cached_ui_font: Default::default(),
            update_notification: None,
            settings_window: None,
            settings_window_opening: false,
            pending_settings_request: None,
            _settings_window_closed_subscription: None,
            // Fires on every keymap.json reload, including ones long after startup.
            _keymap_subscription: cx.observe_global::<crate::keymap::KeymapState>(
                |workspace, cx| workspace.show_keymap_problems(cx),
            ),
            _appearance_subscriptions: [
                cx.observe_global::<rgitui_theme::ThemeState>(|_, cx| cx.refresh_windows()),
                cx.observe_global::<rgitui_settings::SettingsState>(|_, cx| cx.refresh_windows()),
            ],
            network: Default::default(),
            home,
            home_visible: false,
            parked_workspaces: Vec::new(),
            unavailable_repos: Vec::new(),
            last_fetched: Default::default(),
        }
    }

    /// Open the settings window, or focus it if one is already open.
    ///
    /// Maintains a single `WindowHandle<SettingsWindow>` on the workspace as a
    /// duplicate-window guard. Stale handles (a window that closed before the
    /// `on_window_closed` observer cleared the field) are detected and replaced.
    pub(crate) fn open_or_focus_settings(&mut self, cx: &mut Context<Self>) {
        self.open_or_focus_settings_with(SettingsWindowRequest::Default, cx);
    }

    fn open_or_focus_settings_with(
        &mut self,
        request: SettingsWindowRequest,
        cx: &mut Context<Self>,
    ) {
        // The Accounts page shows this checkout's identity override.
        let repository = (!self.tabs.is_empty()).then(|| self.effective_worktree_path(cx));
        if let Some(handle) = self.settings_window {
            let request_for_update = request.clone();
            match handle.update(cx, |settings_window, window, cx| {
                window.activate_window();
                settings_window.view().update(cx, |view, cx| {
                    view.set_repository(repository.clone(), cx);
                    apply_settings_window_request(view, &request_for_update, cx);
                });
            }) {
                Ok(()) => return,
                Err(_) => {
                    self.settings_window = None;
                }
            }
        }

        if self.settings_window_opening {
            if !matches!(request, SettingsWindowRequest::Default) {
                self.pending_settings_request = Some(request);
            }
            return;
        }
        self.settings_window_opening = true;

        let options = crate::settings_window_options(cx);
        let opened = cx.open_window(options, |window, cx| {
            cx.new(|cx| crate::SettingsWindow::new(window, cx))
        });

        cx.spawn(async move |weak, cx| {
            let result = opened.await;
            let _ = weak.update(cx, |this, cx| match result {
                Ok(handle) => {
                    this.settings_window_opening = false;
                    let request = this.pending_settings_request.take().unwrap_or(request);
                    this.finish_opening_settings(handle, repository, request, cx);
                }
                Err(error) => {
                    this.settings_window_opening = false;
                    this.pending_settings_request = None;
                    log::error!("failed to open settings window: {}", error);
                }
            });
        })
        .detach();
    }

    fn finish_opening_settings(
        &mut self,
        handle: WindowHandle<crate::SettingsWindow>,
        repository: Option<PathBuf>,
        request: SettingsWindowRequest,
        cx: &mut Context<Self>,
    ) {
        self.settings_window = Some(handle);
        let _ = handle.update(cx, |settings_window, _window, cx| {
            settings_window.view().update(cx, |view, cx| {
                view.set_repository(repository, cx);
                apply_settings_window_request(view, &request, cx);
            });
        });

        let target_id = handle.window_id();
        let weak = cx.entity().downgrade();
        let subscription = cx.on_window_closed(move |app, closed_id| {
            if closed_id != target_id {
                return;
            }
            // The window can be closed programmatically from within a Workspace
            // update (e.g. opening the theme editor calls `remove_window`, which
            // flushes close observers synchronously while this entity is leased).
            // Defer the cleanup so the entity is back on the stack before we
            // re-enter it, avoiding a reentrant-update panic.
            let weak = weak.clone();
            app.defer(move |app| {
                if let Some(this) = weak.upgrade() {
                    this.update(app, |this, _| {
                        if this
                            .settings_window
                            .map(|h| h.window_id() == target_id)
                            .unwrap_or(false)
                        {
                            this.settings_window = None;
                        }
                    });
                }
                // Flush in-memory bounds updates accumulated during the window's
                // lifetime to disk now that the window is gone.
                if app.has_global::<rgitui_settings::SettingsState>() {
                    app.update_global::<rgitui_settings::SettingsState, _>(|state, _| {
                        if let Err(error) = state.save() {
                            log::warn!("Failed to persist settings window bounds: {}", error);
                        }
                    });
                }
            });
        });
        self._settings_window_closed_subscription = Some(subscription);
    }

    /// Open (or focus) the settings window with the AI page already showing.
    ///
    /// Everything that reports an AI misconfiguration routes here, so the fix
    /// is always one click from the complaint rather than a dead end.
    pub(crate) fn open_ai_settings(&mut self, cx: &mut Context<Self>) {
        self.open_or_focus_settings_with(SettingsWindowRequest::Ai, cx);
    }

    /// Set a status bar message that auto-clears after 5 seconds. It is kept
    /// as a [`Message`] and translated when drawn, so it follows a language
    /// change.
    pub(super) fn set_status_message(&mut self, message: Message, cx: &mut Context<Self>) {
        self.set_status(message, false, cx);
    }

    /// [`Self::set_status_message`] for something that went wrong.
    pub(super) fn set_status_error(&mut self, message: Message, cx: &mut Context<Self>) {
        self.set_status(message, true, cx);
    }

    fn set_status(&mut self, text: Message, is_error: bool, cx: &mut Context<Self>) {
        self.status_message = Some(StatusMessage { text, is_error });
        self.status_message_gen += 1;
        let gen = self.status_message_gen;
        cx.spawn(
            async move |this: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(5))
                    .await;
                this.update(cx, |this, cx| {
                    if this.status_message_gen == gen {
                        this.status_message = None;
                        cx.notify();
                    }
                })
                .ok();
            },
        )
        .detach();
    }

    /// Start background tasks like update checking.
    pub fn start_background_tasks(&self, cx: &mut Context<Self>) {
        // Check for app updates in the background
        update_checker::check_for_updates(cx.entity().downgrade(), cx);
    }

    /// Called by the update checker when a newer release is detected.
    pub(super) fn set_update_notification(
        &mut self,
        notification: UpdateNotification,
        cx: &mut Context<Self>,
    ) {
        self.update_notification = Some(notification);
        cx.notify();
    }

    /// Dismiss the in-app update notification.
    pub(super) fn dismiss_update_notification(&mut self, cx: &mut Context<Self>) {
        if self.update_notification.take().is_some() {
            cx.notify();
        }
    }

    /// Dispatch a [`crate::SettingsWindowAction`] received from the settings
    /// window's cross-window channel.
    fn handle_settings_window_action(
        &mut self,
        action: crate::SettingsWindowAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            crate::SettingsWindowAction::OpenThemeEditor => {
                if let Some(handle) = self.settings_window.take() {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                self.overlays
                    .theme_editor
                    .update(cx, |te, cx| te.show_for_active_theme(cx));
            }
            crate::SettingsWindowAction::ThemeChanged(_) => {
                cx.notify();
            }
            crate::SettingsWindowAction::SettingsChanged => {
                // `ai_ready` comes from settings, so the palette and keymap
                // predicates go stale the moment AI is toggled or a key is
                // added.
                self.update_command_context(cx);
                self.on_settings_changed(cx);
            }
            crate::SettingsWindowAction::Toast(kind, message) => {
                self.show_toast(message, kind, cx);
            }
            crate::SettingsWindowAction::AccountConnected { host } => {
                self.on_settings_changed(cx);
                let retry = self.operations.auth_retry.take_if(|(_, update)| {
                    crate::accounts::failure_host(update).is_none_or(|failed| {
                        failed.eq_ignore_ascii_case(&host)
                            || failed.ends_with(&format!(".{}", host.to_lowercase()))
                    })
                });
                if let Some((project, update)) = retry {
                    if let Some(project) = project.upgrade() {
                        self.retry_git_operation(&project, &update, cx);
                    }
                }
            }
        }
    }

    /// Open (or focus) the settings window on the Accounts page, at the
    /// account for `host` when one is given.
    ///
    /// `retry` is an operation refused for its credentials, with its
    /// repository: it runs again once an account for its host connects.
    pub(crate) fn open_accounts_settings(
        &mut self,
        host: Option<String>,
        retry: Option<(gpui::WeakEntity<GitProject>, rgitui_git::GitOperationUpdate)>,
        cx: &mut Context<Self>,
    ) {
        self.operations.auth_retry = retry;
        self.open_or_focus_settings_with(SettingsWindowRequest::Accounts { host }, cx);
    }

    /// Re-configure issues and PR panels with the latest GitHub token after
    /// settings have been saved. Called when the settings window dispatches
    /// `SettingsWindowAction::SettingsChanged`.
    pub(super) fn on_settings_changed(&mut self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            self.configure_github_panels(&tab.project, &tab.issues_panel, &tab.prs_panel, cx);
        }
        self.network_credentials_changed();
        cx.notify();
    }

    /// Resolve the GitHub token for `project`'s GitHub remotes from the auth
    /// runtime and (re)configure its Issues/PRs panels. Shared by tab creation
    /// (`open_repo`), repository refreshes and `on_settings_changed` so all
    /// read the token from one place.
    ///
    /// Configures only: it never fetches. A panel fetches when it is shown,
    /// so a refresh of a repository whose panels are closed costs nothing.
    pub(super) fn configure_github_panels(
        &self,
        project: &Entity<GitProject>,
        issues_panel: &Entity<crate::IssuesPanel>,
        prs_panel: &Entity<crate::PrsPanel>,
        cx: &mut Context<Self>,
    ) {
        let remotes = crate::github_remote::GithubRemotes::new(project.read(cx).remotes());
        let token = crate::github_api::configured_github_token();
        issues_panel.update(cx, |ip, cx| {
            ip.configure(token.clone(), remotes.clone(), cx);
        });
        prs_panel.update(cx, |pp, cx| {
            pp.configure(token, remotes, cx);
        });
    }

    /// Whether the workspace has something worth showing yet.
    ///
    /// True once the active tab has finished its first refresh, or immediately
    /// when there is no repository to load — a welcome screen is as ready as it
    /// will ever be. Used to decide when the splash has finished being useful.
    ///
    /// Deliberately not "has commits": a repository that has just been
    /// initialised has none and never will until the first commit, and waiting
    /// for one held the splash up for its full timeout on exactly the repository
    /// that had the least to load.
    pub fn has_visible_content(&self, cx: &gpui::App) -> bool {
        match self.tabs.get(self.active_tab) {
            Some(tab) => tab.project.read(cx).has_loaded(),
            None => true,
        }
    }

    /// Set whether crash recovery is available (previous session didn't exit cleanly).
    pub fn set_crash_recovery_available(&mut self, available: bool) {
        self.focus.crash_recovery_available = available;
    }

    /// Show crash recovery toast if available. Called after workspace is fully loaded.
    pub fn show_crash_recovery_toast(&mut self, cx: &mut Context<Self>) {
        if self.focus.crash_recovery_available && !self.focus.crash_recovery_shown {
            self.focus.crash_recovery_shown = true;
            // The workspace was already restored, just inform the user
            self.show_toast(
                rgitui_i18n::t!("workspace.restore.after_crash"),
                ToastKind::Info,
                cx,
            );
        }
    }

    /// Surface anything wrong with the user's `keymap.json` as a toast.
    ///
    /// Drains the problems so each is shown once, whether it came from the
    /// startup load or from a later reload triggered by saving the file.
    pub fn show_keymap_problems(&mut self, cx: &mut Context<Self>) {
        // Read before writing. This runs as a `KeymapState` global observer, and
        // `update_global` notifies global observers on release — so taking the
        // problems unconditionally re-enters this method forever, pinning the UI
        // thread at 100% CPU on startup and on every keymap.json save. Bailing
        // out when there is nothing left to report ends the cycle after one pass.
        let has_problems = cx
            .try_global::<crate::keymap::KeymapState>()
            .is_some_and(crate::keymap::KeymapState::has_problems);
        if !has_problems {
            return;
        }
        let problems =
            cx.update_global::<crate::keymap::KeymapState, _>(|state, _| state.take_problems());
        for problem in problems {
            self.show_toast(problem, ToastKind::Error, cx);
        }
    }

    /// Open `keymap.json` in the user's editor, creating it first if it does not
    /// exist yet.
    ///
    /// The file is created with a commented starter (see
    /// [`crate::keymap::keymap_stub`]) rather than left absent, so the editor
    /// opens on something that explains the format instead of an empty buffer.
    /// The editor is the one configured in settings, falling back to the same
    /// detection the rest of the app uses; if none can be launched the path is
    /// toasted so it can still be found by hand.
    pub(crate) fn open_keymap_file(&mut self, cx: &mut Context<Self>) {
        let path = match crate::keymap::ensure_keymap_file() {
            Ok(path) => path,
            Err(error) => {
                self.show_toast(
                    rgitui_i18n::t!(
                        "workspace.keymap.create_failed",
                        path = crate::keymap::keymap_path().display().to_string(),
                        error = error.to_string()
                    )
                    .to_string(),
                    ToastKind::Error,
                    cx,
                );
                return;
            }
        };

        let editor_command = cx
            .try_global::<rgitui_settings::SettingsState>()
            .map(|settings| settings.settings().editor_command.clone())
            .unwrap_or_default();
        layout::open_editor(&path, &editor_command);
        self.show_toast(
            rgitui_i18n::t!(
                "workspace.keymap.opening",
                path = path.display().to_string()
            )
            .to_string(),
            ToastKind::Info,
            cx,
        );
    }

    /// Show a temporary toast notification.
    pub fn show_toast(&mut self, text: impl Into<String>, kind: ToastKind, cx: &mut Context<Self>) {
        let message = text.into();
        self.toast_layer
            .update(cx, |layer, cx| layer.show_toast(message.clone(), kind, cx));
    }

    /// Show a toast that carries a single action.
    ///
    /// An error that names the fix but does not offer it makes the user go
    /// find it; `[Open Settings]` and `[Retry]` belong on the toast itself.
    /// Returns the toast's id.
    pub(super) fn show_toast_with_action(
        &mut self,
        text: impl Into<String>,
        kind: ToastKind,
        action_label: impl Into<String>,
        on_action: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> usize {
        let message = text.into();
        let action_label = action_label.into();
        self.toast_layer.update(cx, |layer, cx| {
            layer.show_toast_with_action(message, kind, action_label, on_action, cx)
        })
    }

    pub fn active_project(&self) -> Option<&Entity<GitProject>> {
        self.tabs.get(self.active_tab).map(|t| &t.project)
    }

    pub(super) fn effective_worktree_path(&self, cx: &gpui::App) -> PathBuf {
        self.tabs
            .get(self.active_tab)
            .and_then(|tab| tab.inspecting_worktree.as_ref().map(|w| w.path.clone()))
            .unwrap_or_else(|| {
                self.tabs
                    .get(self.active_tab)
                    .map(|tab| tab.project.read(cx).repo_path().to_path_buf())
                    .unwrap_or_default()
            })
    }

    /// Open the GitHub PR creation dialog with the branch of the checkout in
    /// view as head — the inspected worktree's, while one is inspected, as
    /// the toolbar shows — into the repository the pull request panel shows.
    pub fn open_create_pr_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let panel = tab.prs_panel.read(cx);
        let token = panel.github_token().map(String::from);
        let request = crate::create_pr_dialog::NewPullRequest::from_checkout(
            &tab.project,
            self.effective_worktree_path(cx),
            panel.shown_remote().cloned(),
            cx,
        );
        match request {
            Ok(request) => self
                .dialogs
                .create_pr_dialog
                .update(cx, |dialog, cx| dialog.show_visible(token, request, cx)),
            Err(reason) => self.show_toast(reason.translated(), ToastKind::Warning, cx),
        }
    }

    /// Ask for a message and stash the changes of the checkout in view.
    pub(super) fn open_stash_save_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.active_project().map(Entity::downgrade) else {
            return;
        };
        let worktree_path = self.effective_worktree_path(cx);
        let nothing_to_stash = self.tabs.get(self.active_tab).is_some_and(|tab| {
            let project = tab.project.read(cx);
            let (status, _) = events::active_worktree_status(tab, project);
            project.has_loaded() && status.staged.is_empty() && status.unstaged.is_empty()
        });
        if nothing_to_stash {
            self.show_toast(t!("toolbar.stash.nothing.tooltip"), ToastKind::Info, cx);
            return;
        }
        self.dialogs.stash_target = Some((project, worktree_path));
        self.dialogs
            .stash_save_dialog
            .update(cx, |dialog, cx| dialog.show_visible(cx));
    }

    /// Detect which panel currently has focus.
    pub(super) fn current_focused_panel(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<FocusedPanel> {
        if let Some(tab) = self.tabs.get(self.active_tab) {
            if tab.sidebar.read(cx).is_focused(window) {
                return Some(FocusedPanel::Sidebar);
            }
            if tab.graph.read(cx).is_focused(window) {
                return Some(FocusedPanel::Graph);
            }
            if tab.right_view_with_focus(window, cx).is_some() {
                return Some(FocusedPanel::DetailPanel);
            }
            // Every view the bottom panel can show counts: with the graph hidden,
            // one left unrecognised would start the Tab cycle at the graph,
            // which resolves straight back to the bottom panel.
            if tab.bottom_panel_focused(window, cx) {
                return Some(FocusedPanel::DiffViewer);
            }
        }
        None
    }

    /// Cycle focus to the next panel in order.
    pub(super) fn focus_next_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current_focused_panel(window, cx);
        let next = FocusedPanel::cycle(current, true, self.layout.visibility);
        self.focus_panel(next, window, cx);
    }

    /// Cycle focus to the previous panel in order.
    pub(super) fn focus_prev_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current_focused_panel(window, cx);
        let prev = FocusedPanel::cycle(current, false, self.layout.visibility);
        self.focus_panel(prev, window, cx);
    }

    /// Focus a specific panel, or the diff viewer in place of a hidden graph.
    pub(super) fn focus_panel(
        &mut self,
        panel: FocusedPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.get(self.active_tab) {
            match panel.available(self.layout.visibility) {
                FocusedPanel::Sidebar => {
                    tab.sidebar.update(cx, |s, cx| s.focus(window, cx));
                }
                FocusedPanel::Graph => {
                    tab.graph.update(cx, |g, cx| g.focus(window, cx));
                }
                FocusedPanel::DetailPanel => tab.focus_right_panel(window, cx),
                // Only the view the bottom panel is showing is drawn; focusing
                // any other would strand focus on an element missing from the
                // frame.
                FocusedPanel::DiffViewer => match tab.bottom_panel_mode {
                    BottomPanelMode::Diff => {
                        tab.diff_viewer.update(cx, |d, cx| d.focus(window, cx));
                    }
                    BottomPanelMode::Blame => {
                        tab.blame_view.update(cx, |v, cx| v.focus(window, cx));
                    }
                    BottomPanelMode::FileHistory => {
                        tab.file_history_view
                            .update(cx, |v, cx| v.focus(window, cx));
                    }
                    BottomPanelMode::Reflog => {
                        tab.reflog_view.update(cx, |v, cx| v.focus(window, cx));
                    }
                    BottomPanelMode::Submodules => {
                        tab.submodule_view.update(cx, |v, cx| v.focus(window, cx));
                    }
                    BottomPanelMode::GlobalSearch => {
                        tab.global_search_view
                            .update(cx, |v, cx| v.focus(window, cx));
                    }
                    BottomPanelMode::Bisect => {
                        tab.bisect_view.update(cx, |v, cx| v.focus(window, cx));
                    }
                    BottomPanelMode::Worktrees => {
                        tab.worktrees_panel.update(cx, |v, cx| v.focus(window, cx));
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_workspace_event_debug() {
        let event = WorkspaceEvent::OpenRepo("/tmp/repo".to_string());
        assert_eq!(format!("{:?}", event), "OpenRepo(\"/tmp/repo\")");
    }

    #[test]
    fn test_workspace_event_match() {
        let event = WorkspaceEvent::OpenRepo("/tmp/repo".to_string());
        let WorkspaceEvent::OpenRepo(path) = &event;
        assert_eq!(*path, "/tmp/repo");
    }

    const SHOWN: PanelVisibility = PanelVisibility {
        sidebar_hidden: false,
        right_panel_hidden: false,
        graph_hidden: false,
    };
    const NO_GRAPH: PanelVisibility = PanelVisibility {
        graph_hidden: true,
        ..SHOWN
    };

    #[test]
    fn tab_order_is_unchanged_while_the_graph_shows() {
        use FocusedPanel::*;
        assert_eq!(FocusedPanel::cycle(Some(Sidebar), true, SHOWN), Graph);
        assert_eq!(FocusedPanel::cycle(Some(Graph), true, SHOWN), DetailPanel);
        assert_eq!(FocusedPanel::cycle(Some(DetailPanel), false, SHOWN), Graph);
        assert_eq!(FocusedPanel::cycle(Some(Sidebar), false, SHOWN), DiffViewer);
        assert_eq!(FocusedPanel::cycle(None, true, SHOWN), Graph);
        assert_eq!(FocusedPanel::cycle(None, false, SHOWN), Graph);
    }

    #[test]
    fn tab_order_steps_over_a_hidden_graph() {
        use FocusedPanel::*;
        assert_eq!(
            FocusedPanel::cycle(Some(Sidebar), true, NO_GRAPH),
            DetailPanel
        );
        assert_eq!(
            FocusedPanel::cycle(Some(DetailPanel), false, NO_GRAPH),
            Sidebar
        );

        let lap = |forward: bool| {
            let mut panel = Sidebar;
            (0..3)
                .map(|_| {
                    panel = FocusedPanel::cycle(Some(panel), forward, NO_GRAPH);
                    panel
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(lap(true), [DetailPanel, DiffViewer, Sidebar]);
        assert_eq!(lap(false), [DiffViewer, DetailPanel, Sidebar]);
    }

    /// Focus mode hides everything but the diff, which then holds every stop.
    #[test]
    fn tab_order_with_only_the_diff_shown_stays_on_the_diff() {
        use FocusedPanel::*;
        for current in [None, Some(Sidebar), Some(DiffViewer)] {
            let next = FocusedPanel::cycle(current, true, PanelVisibility::FOCUSED);
            assert_eq!(next.available(PanelVisibility::FOCUSED), DiffViewer);
        }
        assert_eq!(
            FocusedPanel::cycle(Some(DiffViewer), false, PanelVisibility::FOCUSED),
            DiffViewer
        );
    }

    /// Initial focus, focus restoration and Alt+2 all ask for the graph by
    /// name; while it is hidden each of them has to land somewhere real.
    #[test]
    fn a_hidden_graph_hands_its_focus_to_the_diff_viewer() {
        use FocusedPanel::*;
        assert_eq!(Graph.available(NO_GRAPH), DiffViewer);
        assert_eq!(Graph.available(SHOWN), Graph);
        for panel in [Sidebar, DetailPanel, DiffViewer] {
            assert_eq!(panel.available(NO_GRAPH), panel);
        }
        assert_eq!(
            FocusedPanel::cycle(None, true, NO_GRAPH).available(NO_GRAPH),
            DiffViewer
        );
    }
}
