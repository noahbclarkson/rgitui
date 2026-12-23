//! The home screen: recent repositories and saved workspaces, filtered as you
//! type.
//!
//! Home is a view over the window rather than the absence of tabs. The
//! workspace shows it on top of whatever is open and returns to that on
//! Escape. The facts beside each repository (branch, changes, divergence,
//! last commit) are read in the background when home opens, a few
//! repositories at a time, and kept for the session, so rows draw at once and
//! fill in.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use gpui::prelude::*;
use gpui::{
    anchored, canvas, deferred, div, px, relative, Anchor, Bounds, ClickEvent, Context, ElementId,
    Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, MouseButton, MouseDownEvent,
    Pixels, Render, ScrollHandle, SharedString, Window,
};
use rgitui_git::RepoGlance;
use rgitui_i18n::{key, t, tp};
use rgitui_settings::{SettingsState, StoredWorkspace};
use rgitui_theme::{rems_from_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, EnterFrom, Icon, IconButton, IconName, IconSize, KeyBinding,
    Label, LabelSize, MotionDuration, MotionExt, Scrollbar, Spinner, SpinnerSize, TextInput,
    TextInputEvent, Tooltip,
};

use crate::folder_picker::{pick_folder, FolderPick};
use crate::keymap;
use crate::CommandId;

/// Widest the home screen's content grows; wider windows centre it.
const HOME_MAX_WIDTH: f32 = 880.0;
/// Widest the first-run card grows.
const FIRST_RUN_MAX_WIDTH: f32 = 640.0;
/// Narrowest a workspace card is before it takes a line of its own.
const CARD_MIN_WIDTH: f32 = 240.0;
/// Repositories read at the same time when home opens.
const GLANCE_WORKERS: usize = 4;

/// The commands the home screen lists a keystroke for. Home itself is not
/// one of them: it is where the user already is.
const HOME_SHORTCUTS: &[CommandId] = &[
    CommandId::OpenRepo,
    CommandId::SwitchWorkspace,
    CommandId::CommandPalette,
    CommandId::Settings,
];

#[derive(Debug, Clone)]
pub enum WorkspaceHomeEvent {
    OpenRepo(PathBuf),
    OpenWorkspace(String),
    RenameWorkspace(String),
    DuplicateWorkspace(String),
    SetWorkspacePinned(String, bool),
    DeleteWorkspace(String),
    NewWorkspace,
    RemoveRecent(PathBuf),
    /// A recent repository that moved, found again at the second path.
    RelocateRecent(PathBuf, PathBuf),
    RevealRecent(PathBuf),
    /// Create a repository in this folder and open it.
    InitRepository(PathBuf),
    CloneRepository,
    /// There is no folder dialog to pick with: ask for the path to be typed,
    /// of a repository to open or of a folder to create one in.
    TypePath {
        creating: bool,
    },
    /// Escape, with something open to go back to.
    Dismissed,
}

/// What is known about a recent repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Glance {
    Ready(RepoGlance),
    /// Nothing is at the path any more.
    Missing,
    /// Something is there, but not a repository git can read.
    Unreadable,
}

/// What a repository's row says about its HEAD: the branch, which may have no
/// commits yet, or that it is on none.
fn glance_head(glance: &RepoGlance) -> SharedString {
    match &glance.branch {
        Some(branch) if glance.last_commit_time.is_none() => {
            t!("workspace.home.repo.no_commits", branch = branch)
        }
        Some(branch) => branch.clone().into(),
        None => t!("workspace.home.repo.detached"),
    }
}

/// Reads what the home screen shows for `path`. Runs off the UI thread.
fn load_glance(path: &Path) -> Glance {
    if !path.exists() {
        return Glance::Missing;
    }
    match rgitui_git::repo_glance(path) {
        Ok(glance) => Glance::Ready(glance),
        Err(error) => {
            log::debug!("home: could not read {}: {error:#}", path.display());
            Glance::Unreadable
        }
    }
}

/// A row the filter kept, in the order rows are shown and navigated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HomeEntry {
    Repo(usize),
    Workspace(usize),
}

/// The text a repository is found by: its folder name and its whole path.
fn repo_haystack(path: &Path) -> String {
    format!("{} {}", folder_name(path), path.display()).to_lowercase()
}

/// The text a workspace is found by: its name and its repositories' names.
fn workspace_haystack(workspace: &StoredWorkspace) -> String {
    let mut text = workspace.name.to_lowercase();
    for repo in &workspace.repos {
        text.push(' ');
        text.push_str(&folder_name(repo).to_lowercase());
    }
    text
}

/// The rows matching `query`: repositories first, then workspaces, each in
/// the order given. Every word of the query has to appear, in any order.
pub(crate) fn filter_home(
    query: &str,
    repos: &[PathBuf],
    workspaces: &[StoredWorkspace],
) -> Vec<HomeEntry> {
    let words: Vec<String> = query
        .split_whitespace()
        .map(|word| word.to_lowercase())
        .collect();
    let matches = |haystack: String| words.iter().all(|word| haystack.contains(word.as_str()));
    let repos = repos
        .iter()
        .enumerate()
        .filter(|(_, path)| matches(repo_haystack(path)))
        .map(|(index, _)| HomeEntry::Repo(index));
    let workspaces = workspaces
        .iter()
        .enumerate()
        .filter(|(_, workspace)| matches(workspace_haystack(workspace)))
        .map(|(index, _)| HomeEntry::Workspace(index));
    repos.chain(workspaces).collect()
}

/// When the repository at `path` was last opened: the most recent opening of
/// a workspace that holds it.
pub(crate) fn repo_last_opened(
    path: &Path,
    workspaces: &[StoredWorkspace],
) -> Option<DateTime<Utc>> {
    workspaces
        .iter()
        .filter(|workspace| workspace.repos.iter().any(|repo| repo == path))
        .map(|workspace| workspace.last_opened_at)
        .max()
}

/// Whether `workspace` is no more than the one repository it holds, which
/// `repos` already lists: opening a repository by itself saves a workspace too.
fn is_only_a_repository(workspace: &StoredWorkspace, repos: &[PathBuf]) -> bool {
    match workspace.repos.as_slice() {
        [repo] => !workspace.pinned && !workspace.named_by_user && repos.contains(repo),
        _ => false,
    }
}

/// How far to move content scrolled to `offset` so that `row` lies within
/// `view`, both in window coordinates.
fn scroll_into_view(offset: Pixels, view: Bounds<Pixels>, row: Bounds<Pixels>) -> Pixels {
    if row.top() < view.top() {
        offset + (view.top() - row.top())
    } else if row.bottom() > view.bottom() {
        offset - (row.bottom() - view.bottom())
    } else {
        offset
    }
}

/// The highlighted row after moving `delta` rows from `current` in a list of
/// `count`, stopping at either end.
pub(crate) fn step_selection(current: Option<usize>, delta: isize, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let next = match current {
        Some(index) => (index as isize + delta).clamp(0, count as isize - 1),
        None if delta < 0 => count as isize - 1,
        None => 0,
    };
    Some(next as usize)
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// The home screen.
pub struct WorkspaceHome {
    filter: Entity<TextInput>,
    repos: Vec<PathBuf>,
    workspaces: Vec<StoredWorkspace>,
    /// When each recent repository was last opened.
    last_opened: HashMap<PathBuf, DateTime<Utc>>,
    entries: Vec<HomeEntry>,
    selected: Option<usize>,
    scroll: ScrollHandle,
    /// Set when the keyboard moved the highlight, until the row it is on has
    /// been brought into view.
    reveal_selected: Rc<Cell<bool>>,
    /// What is known about each repository, kept for the session.
    glances: HashMap<PathBuf, Glance>,
    /// Repositories whose glance is from an earlier visit and is to be read
    /// again.
    stale_glances: HashSet<PathBuf>,
    /// Repositories waiting to be read, shared with the readers.
    glance_queue: Arc<Mutex<VecDeque<PathBuf>>>,
    /// Whether any reader is still working through the queue.
    glance_readers: usize,
    /// The workspace whose "…" menu is open.
    menu_open: Option<String>,
    /// The repository or workspace being opened, for its row's spinner.
    opening: Option<HomeEntry>,
    /// Whether there are tabs behind home that Escape returns to.
    can_dismiss: bool,
    focus_requested: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<WorkspaceHomeEvent> for WorkspaceHome {}

impl WorkspaceHome {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            let mut input = TextInput::new(cx);
            input.set_placeholder_message(key!("workspace.home.filter.placeholder"));
            input.set_clear_on_escape(true);
            input.set_clearable(true);
            input.set_leading_icon(IconName::Search);
            input
        });
        cx.subscribe(
            &filter,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed(_) => {
                    this.refilter(cx);
                    this.selected = (!this.entries.is_empty()).then_some(0);
                    cx.notify();
                }
                TextInputEvent::Submit => this.open_selected(cx),
                TextInputEvent::Blurred => {}
            },
        )
        .detach();

        Self {
            filter,
            repos: Vec::new(),
            workspaces: Vec::new(),
            last_opened: HashMap::new(),
            entries: Vec::new(),
            selected: None,
            scroll: ScrollHandle::new(),
            reveal_selected: Rc::new(Cell::new(false)),
            glances: HashMap::new(),
            stale_glances: HashSet::new(),
            glance_queue: Arc::new(Mutex::new(VecDeque::new())),
            glance_readers: 0,
            menu_open: None,
            opening: None,
            can_dismiss: false,
            focus_requested: false,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Reloads the lists from settings, clears the filter and focuses it,
    /// and starts reading every recent repository again. What was read last
    /// time stays on screen until the new reading lands.
    pub fn open(&mut self, can_dismiss: bool, cx: &mut Context<Self>) {
        self.can_dismiss = can_dismiss;
        self.menu_open = None;
        self.opening = None;
        self.filter.update(cx, |filter, cx| filter.clear(cx));
        self.stale_glances = self.glances.keys().cloned().collect();
        self.reload(cx);
        self.selected = None;
        self.focus_requested = true;
        cx.notify();
    }

    /// Picks the lists up from settings again after a workspace or a recent
    /// repository changed.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let (repos, workspaces) = cx
            .try_global::<SettingsState>()
            .map(|state| {
                (
                    state.settings().recent_repos.clone(),
                    state.listed_workspaces(),
                )
            })
            .unwrap_or_default();
        self.last_opened = repos
            .iter()
            .filter_map(|path| Some((path.clone(), repo_last_opened(path, &workspaces)?)))
            .collect();
        self.workspaces = workspaces
            .into_iter()
            .filter(|workspace| !is_only_a_repository(workspace, &repos))
            .collect();
        self.repos = repos;
        self.refilter(cx);
        self.read_glances(cx);
        cx.notify();
    }

    /// Forgets what was read about `path`, so it is read again; for a
    /// repository the user just located or initialised.
    pub fn forget_glance(&mut self, path: &Path) {
        self.glances.remove(path);
        self.stale_glances.remove(path);
    }

    /// Marks a row as opening, or clears the mark.
    pub(crate) fn set_opening(&mut self, entry: Option<HomeEntry>, cx: &mut Context<Self>) {
        self.opening = entry;
        cx.notify();
    }

    pub fn is_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).text().to_string();
        self.entries = filter_home(&query, &self.repos, &self.workspaces);
        self.selected = self.selected.filter(|index| *index < self.entries.len());
    }

    /// Queues every recent repository with no fresh glance and starts readers
    /// for them, at most [`GLANCE_WORKERS`] at once.
    fn read_glances(&mut self, cx: &mut Context<Self>) {
        {
            let mut queue = self.glance_queue.lock().unwrap_or_else(|e| e.into_inner());
            for path in &self.repos {
                let fresh = self.glances.contains_key(path) && !self.stale_glances.contains(path);
                if !fresh && !queue.contains(path) {
                    queue.push_back(path.clone());
                }
            }
            self.stale_glances.clear();
            if queue.is_empty() {
                return;
            }
        }
        while self.glance_readers < GLANCE_WORKERS {
            self.glance_readers += 1;
            let queue = self.glance_queue.clone();
            cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
                loop {
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                    let Some(path) = next else {
                        break;
                    };
                    let read_path = path.clone();
                    let glance = cx
                        .background_executor()
                        .spawn(async move { load_glance(&read_path) })
                        .await;
                    let stored = this.update(cx, |home, cx| {
                        home.glances.insert(path, glance);
                        cx.notify();
                    });
                    if stored.is_err() {
                        return;
                    }
                }
                this.update(cx, |home, _| home.glance_readers -= 1).ok();
            })
            .detach();
        }
    }

    fn open_entry(&mut self, entry: HomeEntry, cx: &mut Context<Self>) {
        match entry {
            HomeEntry::Repo(index) => {
                let Some(path) = self.repos.get(index).cloned() else {
                    return;
                };
                if matches!(self.glances.get(&path), Some(Glance::Missing)) {
                    self.locate(path, cx);
                    return;
                }
                self.opening = Some(entry);
                cx.emit(WorkspaceHomeEvent::OpenRepo(path));
            }
            HomeEntry::Workspace(index) => {
                let Some(id) = self.workspaces.get(index).map(|w| w.id.clone()) else {
                    return;
                };
                self.opening = Some(entry);
                cx.emit(WorkspaceHomeEvent::OpenWorkspace(id));
            }
        }
        cx.notify();
    }

    fn nothing_saved(&self) -> bool {
        self.repos.is_empty() && self.workspaces.is_empty()
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        if self.nothing_saved() {
            self.pick_folder_to_open(cx);
            return;
        }
        let entry = self
            .selected
            .or_else(|| (self.entries.len() == 1).then_some(0))
            .and_then(|index| self.entries.get(index).copied());
        if let Some(entry) = entry {
            self.open_entry(entry, cx);
        }
    }

    fn select(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.selected = step_selection(self.selected, delta, self.entries.len());
        self.reveal_selected.set(true);
        cx.notify();
    }

    fn select_index(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        self.selected = index.filter(|index| *index < self.entries.len());
        self.reveal_selected.set(true);
        cx.notify();
    }

    /// Asks where a moved repository went, and swaps the new path in.
    fn locate(&mut self, old: PathBuf, cx: &mut Context<Self>) {
        self.ask_for_folder(t!("workspace.home.locate.title"), false, cx, move |new| {
            WorkspaceHomeEvent::RelocateRecent(old, new)
        });
    }

    /// Asks for a folder and opens the repository in it.
    fn pick_folder_to_open(&mut self, cx: &mut Context<Self>) {
        self.ask_for_folder(
            t!("repo_opener.browse.title"),
            false,
            cx,
            WorkspaceHomeEvent::OpenRepo,
        );
    }

    /// Asks for a folder to create a repository in.
    fn pick_folder_to_init(&mut self, cx: &mut Context<Self>) {
        self.ask_for_folder(
            t!("workspace.home.init.title"),
            true,
            cx,
            WorkspaceHomeEvent::InitRepository,
        );
    }

    /// Shows the system's folder dialog and emits what `picked` makes of the
    /// folder, or asks for a typed path where the system has no dialog.
    fn ask_for_folder(
        &mut self,
        title: SharedString,
        creating: bool,
        cx: &mut Context<Self>,
        picked: impl FnOnce(PathBuf) -> WorkspaceHomeEvent + 'static,
    ) {
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let event = match pick_folder(title).await {
                FolderPick::Picked(path) => picked(path),
                FolderPick::Unavailable => WorkspaceHomeEvent::TypePath { creating },
                FolderPick::Cancelled => return,
            };
            this.update(cx, |home, cx| {
                if let WorkspaceHomeEvent::RelocateRecent(_, new) = &event {
                    home.glances.remove(new);
                }
                cx.emit(event);
            })
            .ok();
        })
        .detach();
    }

    /// Runs a keyboard command scoped to the home screen or the shared
    /// `List` group. Enter is left to the filter field, whose submission
    /// opens the highlighted row once.
    fn dispatch_command(&mut self, cmd: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::SelectNext => self.select(1, cx),
            CommandId::SelectPrev => self.select(-1, cx),
            CommandId::SelectFirst => self.select_index(Some(0), cx),
            CommandId::SelectLast => self.select_index(self.entries.len().checked_sub(1), cx),
            CommandId::Cancel => {
                if self.menu_open.take().is_some() {
                    cx.notify();
                } else if self.can_dismiss {
                    cx.emit(WorkspaceHomeEvent::Dismissed);
                }
            }
            CommandId::Confirm => {
                if self.filter.focus_handle(cx).contains_focused(window, cx) {
                    cx.propagate();
                } else {
                    self.open_selected(cx);
                }
            }
            _ => cx.propagate(),
        }
    }
}

impl Render for WorkspaceHome {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let nothing_saved = self.nothing_saved();
        if std::mem::take(&mut self.focus_requested) {
            if nothing_saved {
                self.focus_handle.focus(window, cx);
            } else {
                self.filter
                    .update(cx, |filter, cx| filter.focus(window, cx));
            }
        }
        let colors = cx.colors().clone();

        let body = if nothing_saved {
            self.render_first_run(window, cx).into_any_element()
        } else {
            self.render_lists(cx).into_any_element()
        };

        let shortcuts = div()
            .h_flex()
            .flex_wrap()
            .justify_center()
            .gap_4()
            .pt_4()
            .children(HOME_SHORTCUTS.iter().filter_map(|command| {
                let keystroke = keymap::shortcut(*command, cx)?;
                Some(
                    div()
                        .h_flex()
                        .gap_1p5()
                        .child(KeyBinding::new(keystroke).chip())
                        .child(
                            Label::new(home_shortcut_name(*command))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                )
            }));

        let content = div()
            .v_flex()
            .w_full()
            .max_w(px(if nothing_saved {
                FIRST_RUN_MAX_WIDTH
            } else {
                HOME_MAX_WIDTH
            }))
            .gap_5()
            .child(body)
            .child(shortcuts);

        div()
            .id("workspace-home")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "WorkspaceHome List",
                    &["Menu"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .size_full()
            .bg(colors.background)
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(colors.ghost_element_hover))
            .on_drop(cx.listener(|_, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    cx.emit(WorkspaceHomeEvent::OpenRepo(path.clone()));
                }
            }))
            .relative()
            .child(
                div()
                    .id("workspace-home-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .w_full()
                            .px_6()
                            .py_8()
                            .child(content),
                    ),
            )
            .child(Scrollbar::vertical("workspace-home-scrollbar", self.scroll.clone()).overlay())
    }
}

/// The short name a home-screen shortcut is listed under.
fn home_shortcut_name(command: CommandId) -> SharedString {
    match command {
        CommandId::OpenRepo => t!("workspace.home.shortcut.open_repo"),
        CommandId::SwitchWorkspace => t!("workspace.home.shortcut.switch_workspace"),
        CommandId::CommandPalette => t!("workspace.home.shortcut.command_palette"),
        CommandId::Settings => t!("workspace.home.shortcut.settings"),
        other => SharedString::from(other.description()),
    }
}

fn no_match_line(query: &str) -> impl IntoElement {
    div().px_2().py_2().child(
        Label::new(t!("workspace.home.no_matches", query = query))
            .size(LabelSize::Small)
            .color(Color::Muted),
    )
}

/// A heading over one of the lists.
fn section_heading(title: SharedString) -> gpui::Div {
    div()
        .h_flex()
        .justify_between()
        .gap_2()
        .px_1()
        .min_h(rems_from_px(28.))
        .child(Label::new(title).title())
}

impl WorkspaceHome {
    fn render_lists(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let query = self.filter.read(cx).text().trim().to_string();
        let mut repo_rows = Vec::new();
        let mut cards = Vec::new();
        for (position, entry) in self.entries.iter().enumerate() {
            match entry {
                HomeEntry::Repo(index) => {
                    repo_rows.push(self.render_repo_row(position, *index, cx))
                }
                HomeEntry::Workspace(index) => {
                    cards.push(self.render_workspace_card(position, *index, cx))
                }
            }
        }
        let filtering = !query.is_empty();
        let nothing_found = repo_rows.is_empty() && cards.is_empty();

        let top = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(rems_from_px(260.))
                    .child(self.filter.clone()),
            )
            .child(self.render_actions(cx));

        let repos = div()
            .v_flex()
            .gap_1p5()
            .child(section_heading(t!("common.recent_repositories")))
            .child(
                div()
                    .v_flex()
                    .p_1()
                    .rounded_large()
                    .border_1()
                    .border_color(colors.border_variant)
                    .bg(colors.surface_background)
                    .children(repo_rows),
            );

        let workspaces = div()
            .v_flex()
            .gap_1p5()
            .child(
                section_heading(t!("workspace.home.workspaces")).child(
                    Button::new(
                        "home-new-workspace",
                        t!("workspace.home.action.new_workspace"),
                    )
                    .icon(IconName::Plus)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(WorkspaceHomeEvent::NewWorkspace);
                    })),
                ),
            )
            .map(|el| {
                if self.workspaces.is_empty() {
                    el.child(
                        div().px_1().child(
                            Label::new(t!("workspace.home.workspaces.empty"))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                } else {
                    el.child(div().flex().flex_row().flex_wrap().gap_2().children(cards))
                }
            });

        // A list the filter emptied leaves, rather than saying so twice.
        let shows_repo = |entry: &HomeEntry| matches!(entry, HomeEntry::Repo(_));
        let show_repos = self.entries.iter().any(shows_repo);
        let show_workspaces = !filtering || !self.entries.iter().all(shows_repo);
        div()
            .v_flex()
            .w_full()
            .gap_6()
            .child(top)
            .when(show_repos, |el| el.child(repos))
            .when(nothing_found && filtering, |el| {
                el.child(no_match_line(&query))
            })
            .when(show_workspaces, |el| el.child(workspaces))
    }

    fn row_frame(
        &self,
        id: ElementId,
        position: usize,
        colors: &rgitui_theme::ThemeColors,
    ) -> gpui::Stateful<gpui::Div> {
        let selected = self.selected == Some(position);
        let hover = colors.ghost_element_hover;
        let focus = colors.border_focused;
        div()
            .id(id)
            .group("home-row")
            .relative()
            .h_flex()
            .w_full()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_medium()
            .border_1()
            .border_color(colors.border_transparent)
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(move |style| style.border_color(focus))
            .when(selected, |el| {
                let (scroll, reveal) = (self.scroll.clone(), self.reveal_selected.clone());
                el.bg(colors.ghost_element_selected).child(
                    canvas(
                        move |row, window, _| {
                            if !reveal.take() {
                                return;
                            }
                            let offset = scroll.offset();
                            let y = scroll_into_view(offset.y, scroll.bounds(), row);
                            if y != offset.y {
                                scroll.set_offset(gpui::point(offset.x, y));
                                window.refresh();
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
            })
            .when(!selected, |el| el.hover(move |style| style.bg(hover)))
    }

    fn render_repo_row(
        &self,
        position: usize,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = cx.colors().clone();
        let path = self.repos[index].clone();
        let name: SharedString = folder_name(&path).into();
        let shown_path: SharedString = crate::status_bar::abbreviate_home(
            &path.display().to_string(),
            dirs::home_dir().as_deref(),
        )
        .into();
        let glance = self.glances.get(&path);
        let missing = matches!(glance, Some(Glance::Missing));
        let opening = self.opening == Some(HomeEntry::Repo(index));
        let last_opened = self.last_opened.get(&path);
        let selected = self.selected == Some(position);

        let name_color = if missing {
            Color::Muted
        } else {
            Color::Default
        };
        let mut first_line = div().h_flex().gap_2().min_w_0().child(
            div().min_w_0().child(
                Label::new(name)
                    .size(LabelSize::Small)
                    .weight(gpui::FontWeight::MEDIUM)
                    .color(name_color)
                    .truncate(),
            ),
        );
        let mut second_line = div().h_flex().gap_2().min_w_0().child(
            div().min_w_0().flex_shrink(1.).child(
                Label::new(shown_path)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .truncate_start(),
            ),
        );

        match glance {
            Some(Glance::Ready(glance)) => {
                first_line = first_line
                    .child(
                        div()
                            .h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .child(
                                Icon::new(IconName::GitBranch)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new(glance_head(glance))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                    .when(glance.changed_files > 0, |el| {
                        el.child(
                            div()
                                .id(ElementId::NamedInteger(
                                    "home-repo-dirty".into(),
                                    index as u64,
                                ))
                                .h_flex()
                                .flex_shrink_0()
                                .gap_1()
                                .tooltip(Tooltip::text(tp!(
                                    "workspace.home.repo.changed",
                                    glance.changed_files
                                )))
                                .child(div().size(px(6.)).rounded_full().bg(colors.vc_modified))
                                .child(
                                    Label::new(SharedString::from(
                                        glance.changed_files.to_string(),
                                    ))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Modified),
                                ),
                        )
                    })
                    .when_some(
                        crate::sidebar::ahead_behind_text(glance.ahead, glance.behind),
                        |el, text| {
                            el.child(
                                Label::new(SharedString::from(text))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        },
                    );
                if let Some(subject) = &glance.last_commit_subject {
                    second_line = second_line
                        .child(
                            div().flex_shrink_0().pl_2().child(
                                Icon::new(IconName::GitCommit)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            ),
                        )
                        .child(
                            div().min_w_0().flex_shrink(1.).child(
                                Label::new(SharedString::from(subject.clone()))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                        );
                }
                if let Some(time) = glance.last_commit_time {
                    second_line = second_line.child(
                        div().flex_shrink_0().child(
                            Label::new(crate::time::format_relative_time_full(time))
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder),
                        ),
                    );
                }
            }
            Some(Glance::Missing) => {
                second_line = second_line.child(
                    Label::new(t!("workspace.home.repo.missing"))
                        .size(LabelSize::XSmall)
                        .color(Color::Warning),
                );
            }
            Some(Glance::Unreadable) => {
                second_line = second_line.child(
                    Label::new(t!("workspace.home.repo.unreadable"))
                        .size(LabelSize::XSmall)
                        .color(Color::Warning),
                );
            }
            None => {}
        }

        let actions = if missing {
            let locate_path = path.clone();
            let remove_path = path.clone();
            div()
                .h_flex()
                .flex_shrink_0()
                .gap_1()
                .child(
                    Button::new(
                        ElementId::NamedInteger("home-repo-locate".into(), index as u64),
                        t!("workspace.home.repo.locate"),
                    )
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.locate(locate_path.clone(), cx);
                        },
                    )),
                )
                .child(
                    Button::new(
                        ElementId::NamedInteger("home-repo-remove".into(), index as u64),
                        t!("workspace.home.repo.remove"),
                    )
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        cx.emit(WorkspaceHomeEvent::RemoveRecent(remove_path.clone()));
                    })),
                )
        } else {
            let reveal_path = path.clone();
            let remove_path = path.clone();
            // They take the place of the time while the row is pointed at or
            // highlighted, so the times line up with the edge of the list.
            div()
                .h_flex()
                .absolute()
                .right_2()
                .gap_0p5()
                .when(!selected, |el| {
                    el.invisible()
                        .group_hover("home-row", |style| style.visible())
                })
                .child(
                    IconButton::new(
                        ElementId::NamedInteger("home-repo-reveal".into(), index as u64),
                        IconName::Folder,
                    )
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip(t!("workspace.home.repo.reveal.tooltip"))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        cx.emit(WorkspaceHomeEvent::RevealRecent(reveal_path.clone()));
                    })),
                )
                .child(
                    IconButton::new(
                        ElementId::NamedInteger("home-repo-forget".into(), index as u64),
                        IconName::X,
                    )
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip(t!("workspace.home.repo.remove.tooltip"))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        cx.emit(WorkspaceHomeEvent::RemoveRecent(remove_path.clone()));
                    })),
                )
        };

        self.row_frame(
            ElementId::NamedInteger("home-repo".into(), index as u64),
            position,
            &colors,
        )
        .when(missing, |el| el.opacity(0.7))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.selected = Some(position);
            this.open_entry(HomeEntry::Repo(index), cx);
        }))
        .child(div().flex_shrink_0().child(if opening {
            Spinner::new().size(SpinnerSize::Small).into_any_element()
        } else {
            Icon::new(IconName::Folder)
                .size(IconSize::Small)
                .color(Color::Muted)
                .into_any_element()
        }))
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(first_line)
                .child(second_line),
        )
        .when_some(last_opened, |el, opened| {
            el.child(
                div()
                    .flex_shrink_0()
                    .when(!missing, |el| {
                        el.group_hover("home-row", |style| style.invisible())
                            .when(selected, |el| el.invisible())
                    })
                    .child(
                        Label::new(crate::time::format_relative_time_full(opened.timestamp()))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
        })
        .child(actions)
        .into_any_element()
    }

    fn render_workspace_card(
        &self,
        position: usize,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = cx.colors().clone();
        let workspace = &self.workspaces[index];
        let id = workspace.id.clone();
        let opening = self.opening == Some(HomeEntry::Workspace(index));
        let repos: SharedString = if workspace.repos.is_empty() {
            t!("workspace.home.workspace.empty")
        } else {
            workspace
                .repos
                .iter()
                .map(|repo| folder_name(repo))
                .collect::<Vec<_>>()
                .join(", ")
                .into()
        };
        let menu_open = self.menu_open.as_deref() == Some(id.as_str());
        let menu_id = id.clone();

        let menu_button = div()
            .flex_shrink_0()
            .when(!menu_open && self.selected != Some(position), |el| {
                el.invisible()
                    .group_hover("home-row", |style| style.visible())
            })
            .child(
                IconButton::new(
                    ElementId::NamedInteger("home-workspace-menu".into(), index as u64),
                    IconName::MoreHorizontal,
                )
                .size(ButtonSize::Compact)
                .color(Color::Muted)
                .tooltip(t!("workspace.home.workspace.menu.tooltip"))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.menu_open = if this.menu_open.as_deref() == Some(menu_id.as_str()) {
                        None
                    } else {
                        Some(menu_id.clone())
                    };
                    cx.notify();
                })),
            );

        self.row_frame(
            ElementId::NamedInteger("home-workspace".into(), index as u64),
            position,
            &colors,
        )
        .flex_1()
        .min_w(rems_from_px(CARD_MIN_WIDTH))
        .rounded_large()
        .border_color(colors.border_variant)
        .when(self.selected != Some(position), |el| {
            el.bg(colors.surface_background)
        })
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.selected = Some(position);
            this.open_entry(HomeEntry::Workspace(index), cx);
        }))
        .child(div().flex_shrink_0().child(if opening {
            Spinner::new().size(SpinnerSize::Small).into_any_element()
        } else {
            Icon::new(IconName::Workspace)
                .size(IconSize::Small)
                .color(Color::Muted)
                .into_any_element()
        }))
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .h_flex()
                        .gap_1p5()
                        .min_w_0()
                        .child(
                            div().min_w_0().child(
                                Label::new(SharedString::from(workspace.name.clone()))
                                    .size(LabelSize::Small)
                                    .weight(gpui::FontWeight::MEDIUM)
                                    .truncate(),
                            ),
                        )
                        .when(workspace.pinned, |el| {
                            el.child(
                                Icon::new(IconName::Pin)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                        }),
                )
                .child(
                    Label::new(repos)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                )
                .child(
                    Label::new(t!(
                        "workspace.home.opened",
                        when = crate::time::format_relative_time_full(
                            workspace.last_opened_at.timestamp()
                        )
                    ))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
                ),
        )
        .child(menu_button)
        .when(menu_open, |el| {
            el.child(
                div().absolute().top(relative(1.)).right_0().child(deferred(
                    anchored()
                        .anchor(Anchor::TopRight)
                        .snap_to_window_with_margin(px(8.))
                        .child(div().pt(px(4.)).child(
                            self.render_workspace_menu(workspace, cx).enter_from_with(
                                "home-workspace-menu-entrance",
                                EnterFrom::Above,
                                MotionDuration::Fast,
                            ),
                        )),
                )),
            )
        })
        .into_any_element()
    }

    fn render_workspace_menu(
        &self,
        workspace: &StoredWorkspace,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let colors = cx.colors().clone();
        let hover = colors.ghost_element_hover;
        let item = |id: &'static str,
                    label: SharedString,
                    destructive: bool,
                    event: WorkspaceHomeEvent,
                    cx: &mut Context<Self>| {
            div()
                .id(id)
                .h_flex()
                .w_full()
                .h_7()
                .px_2()
                .rounded_medium()
                .cursor_pointer()
                .tab_index(0)
                .hover(move |style| style.bg(hover))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.menu_open = None;
                    cx.emit(event.clone());
                    cx.notify();
                }))
                .child(
                    Label::new(label)
                        .size(LabelSize::Small)
                        .color(if destructive {
                            Color::Error
                        } else {
                            Color::Default
                        }),
                )
        };
        let id = workspace.id.clone();
        div()
            .id("home-workspace-menu")
            .occlude()
            .w(px(180.))
            .v_flex()
            .p_1()
            .elevation_2(cx)
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| {
                cx.stop_propagation()
            })
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.menu_open = None;
                cx.notify();
            }))
            .child(item(
                "home-menu-rename",
                t!("workspace.home.workspace.rename"),
                false,
                WorkspaceHomeEvent::RenameWorkspace(id.clone()),
                cx,
            ))
            .child(item(
                "home-menu-duplicate",
                t!("workspace.home.workspace.duplicate"),
                false,
                WorkspaceHomeEvent::DuplicateWorkspace(id.clone()),
                cx,
            ))
            .child(item(
                "home-menu-pin",
                if workspace.pinned {
                    t!("workspace.home.workspace.unpin")
                } else {
                    t!("workspace.home.workspace.pin")
                },
                false,
                WorkspaceHomeEvent::SetWorkspacePinned(id.clone(), !workspace.pinned),
                cx,
            ))
            .child(div().my_1().h(px(1.)).bg(colors.border_variant))
            .child(item(
                "home-menu-delete",
                t!("workspace.home.workspace.delete"),
                true,
                WorkspaceHomeEvent::DeleteWorkspace(id),
                cx,
            ))
    }

    /// Open Folder, Clone and New Repository: the ways to get a repository
    /// onto the list.
    fn render_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h_flex()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("home-open-folder", t!("workspace.home.action.open_folder"))
                    .icon(IconName::Folder)
                    .style(ButtonStyle::Primary)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.pick_folder_to_open(cx);
                    })),
            )
            .child(
                Button::new("home-clone", t!("workspace.home.action.clone"))
                    .icon(IconName::Fetch)
                    .style(ButtonStyle::Outlined)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(WorkspaceHomeEvent::CloneRepository);
                    })),
            )
            .child(
                Button::new("home-init", t!("workspace.home.action.init"))
                    .icon(IconName::Plus)
                    .style(ButtonStyle::Outlined)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.pick_folder_to_init(cx);
                    })),
            )
    }

    /// Nothing opened yet: the ways in, and the window as a drop target.
    fn render_first_run(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        div()
            .v_flex()
            .items_center()
            .gap_3()
            .w_full()
            .mt(window.viewport_size().height * 0.14)
            .px_6()
            .py_10()
            .rounded_large()
            .border_1()
            .border_color(colors.border_variant)
            .bg(colors.surface_background)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(rems_from_px(48.))
                    .rounded_large()
                    .bg(colors.accent.opacity(0.12))
                    .child(
                        Icon::new(IconName::GitBranch)
                            .size(IconSize::Large)
                            .color(Color::Accent),
                    ),
            )
            .child(Label::new(t!("workspace.home.empty.title")).heading())
            .child(
                div().text_center().child(
                    Label::new(t!("workspace.home.empty.description"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
            .child(div().pt_2().child(self.render_actions(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_settings::LayoutSettings;

    fn workspace(id: &str, name: &str, repos: &[&str], opened_secs: i64) -> StoredWorkspace {
        let opened = DateTime::from_timestamp(opened_secs, 0).expect("valid time");
        StoredWorkspace {
            id: id.into(),
            name: name.into(),
            repos: repos.iter().map(PathBuf::from).collect(),
            active_repo_index: 0,
            layout: LayoutSettings::default(),
            created_at: opened,
            last_opened_at: opened,
            pinned: false,
            named_by_user: true,
        }
    }

    fn repos() -> Vec<PathBuf> {
        ["/src/rgitui", "/src/zed", "/work/client-site"]
            .into_iter()
            .map(PathBuf::from)
            .collect()
    }

    #[test]
    fn a_repository_without_commits_names_its_branch() {
        let glance = |branch: Option<&str>, last_commit_time| RepoGlance {
            branch: branch.map(str::to_string),
            last_commit_time,
            ..RepoGlance::default()
        };
        let commit_time = Some(10);
        assert_eq!(glance_head(&glance(Some("main"), commit_time)), "main");
        assert_eq!(
            glance_head(&glance(Some("main"), None)),
            "main, no commits yet"
        );
        assert_eq!(glance_head(&glance(None, commit_time)), "Detached HEAD");
    }

    #[test]
    fn an_empty_filter_lists_repositories_then_workspaces() {
        let workspaces = [workspace("a", "Editors", &["/src/zed"], 10)];
        assert_eq!(
            filter_home("  ", &repos(), &workspaces),
            vec![
                HomeEntry::Repo(0),
                HomeEntry::Repo(1),
                HomeEntry::Repo(2),
                HomeEntry::Workspace(0)
            ]
        );
    }

    #[test]
    fn every_word_must_match_in_any_order_ignoring_case() {
        assert_eq!(
            filter_home("SITE work", &repos(), &[]),
            vec![HomeEntry::Repo(2)]
        );
        assert!(filter_home("site home", &repos(), &[]).is_empty());
    }

    #[test]
    fn a_workspace_is_found_by_its_repositories() {
        let workspaces = [
            workspace("a", "Editors", &["/src/zed"], 10),
            workspace("b", "Client", &["/work/client-site"], 20),
        ];
        assert_eq!(
            filter_home("zed", &repos(), &workspaces),
            vec![HomeEntry::Repo(1), HomeEntry::Workspace(0)]
        );
        assert_eq!(
            filter_home("client", &[], &workspaces),
            vec![HomeEntry::Workspace(1)]
        );
    }

    #[test]
    fn a_repository_was_last_opened_with_its_latest_workspace() {
        let workspaces = [
            workspace("a", "A", &["/src/zed"], 10),
            workspace("b", "B", &["/src/zed", "/src/rgitui"], 30),
            workspace("c", "C", &["/src/rgitui"], 20),
        ];
        assert_eq!(
            repo_last_opened(Path::new("/src/zed"), &workspaces).map(|t| t.timestamp()),
            Some(30)
        );
        assert_eq!(repo_last_opened(Path::new("/elsewhere"), &workspaces), None);
    }

    #[test]
    fn selection_moves_and_stops_at_the_ends() {
        assert_eq!(step_selection(None, 1, 3), Some(0));
        assert_eq!(step_selection(None, -1, 3), Some(2));
        assert_eq!(step_selection(Some(1), 1, 3), Some(2));
        assert_eq!(step_selection(Some(2), 1, 3), Some(2));
        assert_eq!(step_selection(Some(0), -1, 3), Some(0));
        assert_eq!(step_selection(Some(0), isize::MAX / 2, 3), Some(2));
        assert_eq!(step_selection(Some(1), 1, 0), None);
    }

    #[test]
    fn a_missing_folder_is_reported_rather_than_hidden() {
        let temp = std::env::temp_dir();
        let gone = temp.join(format!("rgitui-home-missing-{}", std::process::id()));
        assert_eq!(load_glance(&gone), Glance::Missing);
        assert_eq!(load_glance(&temp), Glance::Unreadable);
    }

    /// Opening a repository by itself saves a workspace of the same name, so
    /// home listed everything twice.
    #[test]
    fn a_workspace_that_is_only_a_recent_repository_is_left_out() {
        let repos = repos();
        let mut only = workspace("a", "zed", &["/src/zed"], 0);
        only.named_by_user = false;
        assert!(is_only_a_repository(&only, &repos));

        let named = workspace("b", "Editor", &["/src/zed"], 0);
        assert!(!is_only_a_repository(&named, &repos));
        let pinned = StoredWorkspace {
            pinned: true,
            ..only.clone()
        };
        assert!(!is_only_a_repository(&pinned, &repos));
        // Taken off the recent list, the workspace is the only way back to it.
        assert!(!is_only_a_repository(&only, &repos[..1]));
        let mut pair = workspace("c", "zed", &["/src/zed", "/src/rgitui"], 0);
        pair.named_by_user = false;
        assert!(!is_only_a_repository(&pair, &repos));
    }

    #[test]
    fn a_row_is_scrolled_to_only_as_far_as_needed() {
        let bounds = |top: f32, height: f32| {
            Bounds::new(
                gpui::point(px(0.), px(top)),
                gpui::size(px(100.), px(height)),
            )
        };
        let view = bounds(50., 200.);
        let scroll = |row| scroll_into_view(px(-30.), view, row);
        assert_eq!(scroll(bounds(100., 40.)), px(-30.));
        assert_eq!(scroll(bounds(40., 40.)), px(-20.));
        assert_eq!(scroll(bounds(230., 40.)), px(-50.));
    }
}
