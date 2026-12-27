use gpui::prelude::*;
use gpui::{
    canvas, div, px, App, ClickEvent, Context, CursorStyle, DragMoveEvent, ElementId, MouseButton,
    MouseDownEvent, Render, SharedString, StyleRefinement, Window,
};
use rgitui_i18n::{t, tp};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    resize_handle, Button, ButtonSize, ButtonStyle, ContextMenu, ContextMenuItem, Icon, IconButton,
    IconName, IconSize, Label, LabelSize, Tab, TabBar, Tooltip,
};

use crate::keymap;
use crate::{CommandId, PanelToggles, StatusBar, TitleBar, ToastKind};

use super::{
    BottomPanelMode, CommitInputResize, DetailPanelResize, DiffViewerResize, FocusedPanel,
    RightPanelMode, SidebarResize, ViewAvailability, Workspace,
};

/// Key context identifier for the workspace root.
///
/// Global bindings are scoped to it (see `commands!` in
/// [`crate::keymap::registry`]); `WORKSPACE_MODAL_KEY_CONTEXT` adds `modal` so
/// `Workspace && !modal` bindings stand down while an overlay is up.
pub(super) const WORKSPACE_KEY_CONTEXT: &str = "Workspace";
/// Key context for the workspace root while an overlay or dialog is open.
const WORKSPACE_MODAL_KEY_CONTEXT: &str = "Workspace modal";

/// Narrowest the right column may be, shared by the drag handle and the
/// Ctrl+[ / Ctrl+] keyboard shortcuts so both input paths clamp identically.
/// Its widest is a share of the window; see [`clamp_side_panel_width`].
pub(super) const MIN_DETAIL_PANEL_WIDTH: f32 = 180.0;

/// Height range the commit panel's resize handle allows.
const MIN_COMMIT_PANEL_HEIGHT: f32 = 300.0;
const MAX_COMMIT_PANEL_HEIGHT: f32 = 500.0;

/// Shortest the view above the commit panel (details, issues, stashes...) is
/// left when the window is short and the commit panel gives up height.
const MIN_RIGHT_PANEL_CONTENT_HEIGHT: f32 = 140.0;

/// Shortest the bottom diff viewer can be made.
const MIN_DIFF_VIEWER_HEIGHT: f32 = 100.0;

/// Shortest the commit graph is left when the diff viewer grows. The diff
/// viewer has no fixed ceiling: on a tall window it may take everything but
/// this. Hiding the graph outright is `ToggleGraph`'s job.
const MIN_GRAPH_HEIGHT: f32 = 120.0;

/// Clamps a bottom panel height to what a center column `available_height`
/// tall has room for. Shared by the drag handle and the Ctrl+Up / Ctrl+Down
/// shortcuts so both input paths store the same values; rendering enforces
/// the same two minimums through flex constraints instead. Before the first
/// frame has measured the column (`available_height` is zero) only the minimum
/// applies, so a saved height is not cut down to nothing.
fn clamp_diff_viewer_height(height: f32, available_height: f32) -> f32 {
    if available_height <= 0.0 {
        return height.max(MIN_DIFF_VIEWER_HEIGHT);
    }
    let max = (available_height - MIN_GRAPH_HEIGHT).max(MIN_DIFF_VIEWER_HEIGHT);
    height.clamp(MIN_DIFF_VIEWER_HEIGHT, max)
}

/// What the title and status bars call a checkout's HEAD: its branch, or the
/// short id of the commit a detached HEAD sits on, so the bars say where HEAD
/// is rather than only that it has left every branch. Empty until HEAD is read.
fn head_display_name(branch: Option<&str>, head_oid: Option<git2::Oid>) -> String {
    match (branch, head_oid) {
        (Some(branch), _) => branch.to_owned(),
        (None, Some(oid)) => format!("{oid:.7}"),
        (None, None) => String::new(),
    }
}

/// Smallest width the center column (commit graph + diff viewer) is allowed to
/// keep when the window is narrow. The side panels are fitted at render time
/// so the primary view never collapses below this width.
///
/// Wide enough for the graph to keep its message column: at 320 a 1300px
/// window left the graph with hash and author only, while the two side panels
/// kept their full width.
pub(super) const MIN_CENTER_WIDTH: f32 = 480.0;

/// The most of the content area one side panel may take. A share rather than
/// a pixel cap, so a wide monitor can give a panel room.
const MAX_SIDE_PANEL_SHARE: f32 = 0.45;

/// The widest a side panel can be dragged in a content area `available`
/// wide, with the other side panel `other` wide: its share of the area, and
/// never so wide that the center drops below [`MIN_CENTER_WIDTH`]. Before
/// the area is measured only the minimum applies.
pub(super) fn clamp_side_panel_width(requested: f32, min: f32, available: f32, other: f32) -> f32 {
    if available <= 0.0 {
        return requested.max(min);
    }
    let max = (available * MAX_SIDE_PANEL_SHARE)
        .min(available - MIN_CENTER_WIDTH - other)
        .max(min);
    requested.clamp(min, max)
}

/// The widths the sidebar and the right column are drawn at in a content
/// area `available` wide, given the widths the user set; `None` for a panel
/// that is hidden or that there is no room for.
///
/// When the center column would drop below [`MIN_CENTER_WIDTH`] both panels
/// give up the space they have above their minimums, in proportion. When even
/// the minimums do not fit, the sidebar collapses before the right column,
/// which holds the commit panel, rather than either being drawn too narrow to
/// read. The stored widths are left alone, so the panels come back to full
/// size when the window grows. An unmeasured area (`available` zero, on the
/// first frame) leaves them as set.
fn fit_side_panels(
    available: f32,
    sidebar: Option<f32>,
    detail: Option<f32>,
) -> (Option<f32>, Option<f32>) {
    if available <= 0.0 {
        return (sidebar, detail);
    }
    let min_sidebar = super::MIN_SIDEBAR_WIDTH;
    let min_detail = MIN_DETAIL_PANEL_WIDTH;
    let budget = (available - MIN_CENTER_WIDTH).max(0.0);
    let share_cap = available * MAX_SIDE_PANEL_SHARE;
    let sidebar = sidebar.map(|width| width.min(share_cap).max(min_sidebar));
    let detail = detail.map(|width| width.min(share_cap).max(min_detail));
    let floor = sidebar.map_or(0.0, |_| min_sidebar) + detail.map_or(0.0, |_| min_detail);
    if floor > budget {
        // Not even both minimums fit: give up the sidebar first.
        return match (sidebar, detail) {
            (Some(_), Some(_)) => fit_side_panels(available, None, detail),
            (Some(_), None) | (None, Some(_)) => (None, None),
            (None, None) => (None, None),
        };
    }
    let requested = sidebar.unwrap_or(0.0) + detail.unwrap_or(0.0);
    if requested <= budget {
        return (sidebar, detail);
    }
    let excess = requested - budget;
    let slack = requested - floor;
    let shrink = |width: f32, min: f32| width - (width - min) * excess / slack;
    (
        sidebar.map(|width| shrink(width, min_sidebar)),
        detail.map(|width| shrink(width, min_detail)),
    )
}

/// The `font_size` setting's default, and the size at which the interface
/// renders exactly as it did before the setting was wired up.
const DEFAULT_UI_FONT_SIZE: u32 = 14;

/// GPUI's default rem size, which the component library's `rems()` values were
/// authored against.
const BASELINE_REM_SIZE: f32 = 16.0;

/// Bounds matching the settings UI, so a hand-edited settings file cannot make
/// the interface unusable.
const MIN_UI_FONT_SIZE: u32 = 8;
const MAX_UI_FONT_SIZE: u32 = 24;

impl Workspace {
    /// `width` for the sidebar, clamped to what the content area, as last
    /// measured, has room for beside the right column.
    pub(super) fn clamp_sidebar_width(&self, width: f32) -> f32 {
        let other = if self.layout.visibility.right_panel_hidden {
            0.0
        } else {
            self.layout.detail_panel_width
        };
        clamp_side_panel_width(
            width,
            super::MIN_SIDEBAR_WIDTH,
            f32::from(self.layout.content_bounds.size.width),
            other,
        )
    }

    /// The open workspace's name, if one is open.
    pub(super) fn active_workspace_name(&self, cx: &App) -> Option<SharedString> {
        let id = self.active_workspace_id.as_deref()?;
        cx.try_global::<rgitui_settings::SettingsState>()?
            .workspace(id)
            .map(|workspace| workspace.name.clone().into())
    }

    /// What every title bar of the main window carries: the workspace
    /// switcher, Home and Open Repository, and the Commands and Help hints.
    fn title_bar_chrome(&self, title: TitleBar, cx: &Context<Self>) -> TitleBar {
        title
            .workspace(
                self.active_workspace_name(cx),
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_workspace_switcher(cx)),
            )
            .navigation(
                !self.home_shown(),
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_home(cx)),
                cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.dispatch_command(CommandId::OpenRepo, window, cx)
                }),
            )
            .on_hints(
                cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.dispatch_command(CommandId::CommandPalette, window, cx)
                }),
                cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.dispatch_command(CommandId::Shortcuts, window, cx)
                }),
            )
    }

    /// `width` for the right column, clamped like [`Self::clamp_sidebar_width`].
    pub(super) fn clamp_detail_panel_width(&self, width: f32) -> f32 {
        let other = if self.layout.visibility.sidebar_hidden {
            0.0
        } else {
            self.layout.sidebar_width
        };
        clamp_side_panel_width(
            width,
            MIN_DETAIL_PANEL_WIDTH,
            f32::from(self.layout.content_bounds.size.width),
            other,
        )
    }

    /// Translate the configured base font size into a window rem size.
    ///
    /// Components render body text at `rems(0.875)`, so against GPUI's 16px
    /// default rem the interface already had a 14px base — the setting's own
    /// default. Scaling relative to that keeps the default pixel-identical to
    /// the previous behaviour while making the label literally true: body text
    /// lands at exactly `font_size` pixels.
    pub(super) fn rem_size_for_font_size(font_size: u32) -> gpui::Pixels {
        let clamped = font_size.clamp(MIN_UI_FONT_SIZE, MAX_UI_FONT_SIZE);
        px(clamped as f32 * BASELINE_REM_SIZE / DEFAULT_UI_FONT_SIZE as f32)
    }

    /// The rem size every window uses, from the interface font size setting.
    pub(crate) fn rem_size(cx: &gpui::App) -> gpui::Pixels {
        Self::rem_size_for_font_size(
            cx.try_global::<rgitui_settings::SettingsState>()
                .map(|s| s.settings().font_size)
                .unwrap_or(DEFAULT_UI_FONT_SIZE),
        )
    }

    /// `height` clamped to what the content area, as last measured, has room
    /// for in the bottom panel.
    ///
    /// For input only. Rendering must not size from `content_bounds`: it is
    /// measured while the previous frame paints, and nothing redraws when it
    /// changes, so after a resize a height derived from it stays one window
    /// size behind until something else happens to repaint.
    pub(super) fn fit_diff_viewer_height(&self, height: f32) -> f32 {
        clamp_diff_viewer_height(height, f32::from(self.layout.content_bounds.size.height))
    }

    /// Key context for the workspace root element.
    ///
    /// `modal` is added while any overlay or dialog is open. Deriving it here
    /// rather than from the overlays' own contexts means `!modal` holds even for
    /// dialogs that do not take focus.
    fn workspace_key_context(&self, cx: &Context<Self>) -> &'static str {
        if self.any_overlay_active(cx) {
            WORKSPACE_MODAL_KEY_CONTEXT
        } else {
            WORKSPACE_KEY_CONTEXT
        }
    }

    /// Every overlay and dialog, lowest first, for the home screen and the open
    /// tabs alike: one missing here would open without being seen. The palette
    /// and the pickers come last because their shortcuts work over a dialog.
    fn overlay_layers(&self) -> Vec<gpui::AnyView> {
        vec![
            self.overlays.interactive_rebase.clone().into(),
            self.overlays.theme_editor.clone().into(),
            self.dialogs.branch_dialog.clone().into(),
            self.dialogs.tag_dialog.clone().into(),
            self.dialogs.commit_message_dialog.clone().into(),
            self.dialogs.worktree_dialog.clone().into(),
            self.dialogs.rename_dialog.clone().into(),
            self.dialogs.stash_save_dialog.clone().into(),
            self.dialogs.stash_branch_dialog.clone().into(),
            self.dialogs.repo_clone_dialog.clone().into(),
            self.dialogs.create_pr_dialog.clone().into(),
            self.dialogs.confirm_dialog.clone().into(),
            self.dialogs.workspace_dialog.clone().into(),
            self.overlays.workspace_switcher.clone().into(),
            self.overlays.ref_picker.clone().into(),
            self.overlays.repo_opener.clone().into(),
            self.overlays.shortcuts_help.clone().into(),
            self.overlays.command_palette.clone().into(),
        ]
    }

    /// The workspace root element, carrying the `Workspace` key context and one
    /// `on_action` handler per command in the `Workspace`, `GraphView` and
    /// `DiffViewer` blocks of `commands!`.
    ///
    /// Being on the root means the handlers are in the dispatch path of whatever
    /// child holds focus, so a global shortcut works from any panel. The last two
    /// blocks are bound here rather than on those views' own elements because
    /// they live in crates that cannot name the generated actions (see
    /// [`crate::keymap::registry`]); their bindings are still scoped to the
    /// `GraphView` and `DiffViewer` key contexts, so they only fire when those
    /// panels hold focus.
    fn workspace_root(
        &self,
        cx: &mut Context<Self>,
        ui_font: gpui::Font,
        background: gpui::Hsla,
    ) -> gpui::Stateful<gpui::Div> {
        let mut root = div()
            .id("workspace-root")
            .map(rgitui_ui::track_presses)
            .key_context(self.workspace_key_context(cx))
            .size_full()
            .font(ui_font)
            // gpui's default text colour is black; text anywhere below that
            // sets none of its own must still read on the theme's background.
            .text_color(cx.colors().text)
            .bg(background);

        // Escape that nothing inside took: leave focus mode, or go back from
        // the home screen to the open tabs.
        root = root.on_action(
            cx.listener(|workspace, _: &keymap::actions::Cancel, _, cx| {
                if !workspace.escape_layout(cx) {
                    cx.propagate();
                }
            }),
        );
        root = keymap::attach_actions(root, "Workspace", cx, |workspace, cmd, window, cx| {
            workspace.dispatch_command(cmd, window, cx);
        });
        root = keymap::attach_actions(root, "GraphView", cx, |workspace, cmd, window, cx| {
            workspace.dispatch_graph_command(cmd, window, cx);
        });
        keymap::attach_actions(root, "DiffViewer", cx, |workspace, cmd, window, cx| {
            workspace.dispatch_diff_command(cmd, window, cx);
        })
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        log::trace!(
            "Workspace::render: tabs={} active={}",
            self.tabs.len(),
            self.active_tab
        );

        // Distinguishes a vsync tick that redrew from one that only ticked,
        // which is what makes an idle repaint visible in the perf report.
        crate::perf::note_render(cx);
        // Stamped onto every command recorded from here on, so a session across
        // two repositories does not read as though it happened in one.
        crate::perf::note_active_tab(self.active_tab, cx);

        // The first render with commits to show is the moment the app stops
        // looking empty, and it is the startup number worth quoting. Cheap
        // enough to test every frame: a length check on the active tab, and the
        // harness itself ignores every call after the first.
        if self
            .tabs
            .get(self.active_tab)
            .is_some_and(|tab| tab.project.read(cx).loaded_commit_count() > 0)
        {
            crate::perf::note_first_content(cx);
        }

        self.track_focus(window, cx);
        self.track_network_activity(window, cx);

        // Nothing holds focus on a fresh launch. gpui dispatches an action
        // along the path from the focused node up to the root, so with no focus
        // at all every shortcut resolves against the dispatch-tree root — above
        // the handlers this workspace attaches — and silently does nothing
        // until the user clicks a panel. Giving the default panel focus as soon
        // as there is a tab to focus makes the keyboard work from the first
        // frame. Overlays are left alone: one that does not take focus itself
        // would otherwise have it pulled out from under it.
        if !self.focus.initial_focus_taken && !self.home_shown() && !self.any_overlay_active(cx) {
            self.focus.initial_focus_taken = true;
            log::debug!(
                "workspace: taking initial focus (was {:?})",
                window.focused(cx)
            );
            self.focus_panel(FocusedPanel::Graph, window, cx);
        }

        // Leaving the home screen leaves focus on it, and it is no longer
        // drawn; hand it to the graph as a fresh launch would.
        if !self.home_shown()
            && (self.focus.home_focus.is_focused(window)
                || self.home.read(cx).is_focused(window, cx))
            && !self.any_overlay_active(cx)
        {
            self.focus_panel(FocusedPanel::Graph, window, cx);
        }

        // A hidden panel is not in the element tree, so focus left inside it
        // (on the graph or its search field, say) sits outside every dispatch
        // path and strands the keyboard just as having no focus does. Hand it
        // to the bottom panel, which is always drawn. This happens here rather
        // than where the panel is hidden because the command palette hides
        // panels without a `Window`, and containment is resolved against the
        // previous frame: the last one in which the panel was there to hold it.
        let hidden = self.layout.visibility;
        if self.tabs.get(self.active_tab).is_some_and(|tab| {
            (hidden.graph_hidden && tab.graph.read(cx).contains_focus(window, cx))
                || (hidden.sidebar_hidden && tab.sidebar.read(cx).is_focused(window))
                || (hidden.right_panel_hidden && tab.right_view_with_focus(window, cx).is_some())
        }) {
            self.focus_panel(FocusedPanel::DiffViewer, window, cx);
        }

        // The bottom panel draws one of its views at a time. Switching view
        // while the old one holds focus (the diff, then the worktrees
        // overview) would strand the keyboard the same way; the view now
        // showing takes it.
        if !self.any_overlay_active(cx)
            && self
                .tabs
                .get(self.active_tab)
                .is_some_and(|tab| tab.bottom_focus_stranded(window, cx))
        {
            self.focus_panel(FocusedPanel::DiffViewer, window, cx);
        }

        // The right column draws one view at a time as well.
        if !self.any_overlay_active(cx)
            && self
                .tabs
                .get(self.active_tab)
                .is_some_and(|tab| tab.right_focus_stranded(window, cx))
        {
            self.focus_panel(FocusedPanel::DetailPanel, window, cx);
        }

        // Every route that changes the right column's view ends in a render,
        // so the choice is remembered for the workspace here.
        if let Some(mode) = self
            .tabs
            .get(self.active_tab)
            .map(|tab| tab.right_panel_mode)
        {
            if mode.to_settings() != self.layout.right_panel_tab {
                self.layout.right_panel_tab = mode.to_settings();
                self.schedule_layout_save(cx);
            }
        }

        // Apply the configured UI font size. Every `rgitui_ui` component sizes
        // itself in `rems`, so setting the window's rem size scales the whole
        // interface from this one call.
        window.set_rem_size(Self::rem_size(cx));

        let colors = cx.colors().clone();

        let ui_font = self.cached_ui_font.font(cx);
        // Tooltips are roots of their own and read the font from here. Set
        // only when it changes, never as a matter of course each frame.
        if cx
            .try_global::<rgitui_theme::UiFont>()
            .is_none_or(|published| published.0 != ui_font)
        {
            cx.set_global(rgitui_theme::UiFont(ui_font.clone()));
        }

        // The home screen: with no tabs, or over them on request.
        if self.home_shown() {
            // Focus stays wherever it is inside the home screen; it is only
            // claimed when nothing here has it. An overlay that has just
            // opened is left alone: the field it focused is not in the last
            // drawn frame yet, so it would read as focus held elsewhere.
            if !self.any_overlay_active(cx) && !self.focus.home_focus.contains_focused(window, cx) {
                window.focus(&self.focus.home_focus, cx);
            }
            let root = self
                .workspace_root(cx, ui_font.clone(), colors.background)
                .track_focus(&self.focus.home_focus);
            let body = div()
                .id("workspace-body")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.home.clone())
                .child(self.toast_layer.clone())
                .children(self.overlay_layers());
            let title_bar = self
                .title_bar_chrome(TitleBar::home(), cx)
                .on_settings(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.dispatch_command(CommandId::Settings, window, cx)
                }));
            return root
                .v_flex()
                .child(title_bar)
                .child(body)
                .into_any_element();
        }

        let Some(active_tab) = self.tabs.get(self.active_tab) else {
            self.active_tab = 0;
            cx.notify();
            return div().into_any_element();
        };
        // While the overview is on screen every worktree is watched, whatever
        // the setting says, so its rows stay live. A no-op once in step.
        let overview_open = active_tab.bottom_panel_mode == BottomPanelMode::Worktrees;
        active_tab.project.update(cx, |project, _| {
            project.set_watch_all_worktrees_requested(overview_open)
        });
        let project = active_tab.project.read(cx);
        // While a worktree is being inspected the whole window shows *that*
        // checkout, so the title bar has to name it too. Reporting the main
        // repository's branch here put the header in direct contradiction with
        // the inspection banner sitting right underneath it.
        let inspected = active_tab
            .inspecting_worktree
            .as_ref()
            .and_then(|inspecting| project.worktree_at(&inspecting.path));
        let repo_name: SharedString = match inspected {
            Some(worktree) => worktree.name.clone().into(),
            None => project.repo_name().to_string().into(),
        };
        let head_detached = match inspected {
            Some(worktree) => worktree.head_detached,
            None => project.is_head_detached(),
        };
        let branch_name: SharedString = match inspected {
            Some(worktree) => head_display_name(worktree.branch.as_deref(), worktree.head_oid),
            None => head_display_name(project.head_branch(), project.head_oid()),
        }
        .into();
        let (has_changes, staged_count, unstaged_count) = match active_tab.inspecting_worktree {
            // An inspected worktree whose status has not been computed yet
            // reports no changes rather than borrowing the main checkout's
            // counts, which would belong to a different set of files entirely.
            Some(_) => inspected
                .and_then(|worktree| worktree.status.as_ref())
                .map(|status| {
                    (
                        !status.staged.is_empty() || !status.unstaged.is_empty(),
                        status.staged.len(),
                        status.unstaged.len(),
                    )
                })
                .unwrap_or((false, 0, 0)),
            None => (
                project.has_changes(),
                project.status().staged.len(),
                project.status().unstaged.len(),
            ),
        };
        // Built from the live snapshot rather than from what was captured when
        // the worktree was clicked, so switching branches inside the inspected
        // worktree updates the banner instead of freezing the old branch there.
        let inspecting_banner_label: Option<SharedString> =
            active_tab.inspecting_worktree.as_ref().map(|inspecting| {
                let name = &inspecting.name;
                match inspected {
                    Some(worktree) => match &worktree.branch {
                        Some(branch) => {
                            t!("workspace.inspecting.branch", name = name, branch = branch)
                        }
                        None if worktree.head_detached => {
                            t!("workspace.inspecting.detached", name = name)
                        }
                        None => t!("workspace.inspecting.plain", name = name),
                    },
                    None => t!("workspace.inspecting.plain", name = name),
                }
            });
        // A conflicted merge inside a linked worktree records itself under
        // `.git/worktrees/<name>/`, so the project's own state stays clean and
        // the banner would hide conflicts the user is looking straight at.
        let repo_state = match inspected {
            Some(worktree) => worktree.state,
            None => project.repo_state(),
        };
        let first_bad_commit = project
            .first_bad_commit_at(&active_tab.effective_repo_path(cx))
            .cloned();
        // From the same checkout `repo_state` came from. Counting the main
        // repository's conflicts while the banner is up because a linked
        // worktree is mid-merge would announce "all conflicts resolved" over
        // the top of conflicts, and offer a Continue that `ContinueMerge` then
        // refuses.
        let conflicts = match inspected {
            Some(worktree) => project.conflicted_files_at(&worktree.path),
            None => project.conflicted_files(),
        };
        let conflict_count = conflicts.len();
        let first_conflict = conflicts
            .first()
            .map(|file| file.path.display().to_string());
        // Only the main checkout's detached HEAD gets this banner. An inspected
        // worktree's is already named by the inspection banner, and a rebase or
        // bisect detaches HEAD as part of an operation its own banner covers.
        let detached_head = (active_tab.inspecting_worktree.is_none()
            && project.is_head_detached()
            && repo_state.is_clean())
        .then(|| DetachedHead {
            commit: branch_name.clone(),
            summary: project
                .head_commit()
                .map(|commit| commit.summary.clone().into()),
            previous_branch: project
                .previous_branch()
                .map(|branch| branch.to_owned().into()),
        });
        let stash_count = project.stashes().len();
        let repo_path_display: SharedString = match inspected {
            Some(worktree) => worktree.path.display().to_string(),
            None => project.repo_path().display().to_string(),
        }
        .into();
        let overlays_active = self.any_overlay_active(cx);

        // Detect which panel has keyboard focus for visual indicators
        let sidebar_focused = active_tab.sidebar.read(cx).is_focused(window);
        let graph_focused = active_tab.graph.read(cx).is_focused(window);
        let detail_focused = active_tab.detail_panel.read(cx).is_focused(window);
        let diff_focused = active_tab.bottom_panel_focused(window, cx);
        let focus_accent = colors.border_focused;
        let bottom_panel_mode = active_tab.bottom_panel_mode;
        let graph_hidden = self.layout.visibility.graph_hidden;
        let diff_viewer_height = self.layout.diff_viewer_height;
        let current_view_key = active_tab.current_view_cache_key(cx);
        let (history_availability, blame_availability) = current_view_key
            .as_ref()
            .map(|key| {
                (
                    active_tab.caches.history_availability(key),
                    active_tab.caches.blame_availability(key),
                )
            })
            .unwrap_or((ViewAvailability::Unavailable, ViewAvailability::Unavailable));

        // The same lookup the toolbar uses. `is_head` is the main checkout's
        // branch, which would print one branch's name beside another branch's
        // divergence counts whenever a worktree is being inspected.
        let (ahead, behind) = super::events::active_branch_ahead_behind(active_tab, project);

        // The repository tabs. One tab is already named by the title bar, so
        // the strip only appears once there is a second to switch to; Home
        // and Open Repository live in the title bar either way.
        let show_tab_bar = self.tabs.len() > 1;
        let tab_scroll = &self.layout.project_tab_scroll;
        if show_tab_bar && tab_scroll.bounds().size.width == px(0.) {
            // A scroll asked for before the strip was first drawn is lost.
            let tab_scroll = tab_scroll.clone();
            let active = self.active_tab;
            cx.on_next_frame(window, move |_, _, cx| {
                tab_scroll.scroll_to_item(active);
                cx.notify();
            });
        }
        let mut tab_bar = TabBar::new().track_scroll(tab_scroll);
        let workspace_handle = cx.entity().downgrade();
        for (i, tab) in self.tabs.iter().enumerate() {
            let tab_name: SharedString = tab.name.clone().into();
            let ws = workspace_handle.clone();
            let ws_close = workspace_handle.clone();
            tab_bar = tab_bar.tab(
                Tab::new(
                    ElementId::NamedInteger("project-tab".into(), i as u64),
                    tab_name,
                )
                .active(i == self.active_tab)
                // The same mark the title bar puts beside the branch: this
                // repository has uncommitted changes.
                .dirty(tab.project.read(cx).has_changes())
                // A worktree changed since the user last looked at it.
                .unseen(!tab.unseen_worktrees.is_empty())
                // The full path tells two repositories with the same folder
                // name apart.
                .tooltip(tab.effective_repo_path(cx).display().to_string())
                .closeable(true)
                .on_click(move |_event, _window, cx| {
                    ws.update(cx, |ws, cx| ws.set_active_tab(i, cx)).ok();
                })
                .on_secondary_click({
                    let ws = workspace_handle.clone();
                    let project = tab.project.entity_id();
                    move |event, _window, cx| {
                        ws.update(cx, |ws, cx| {
                            ws.overlays.tab_menu = Some((project, event.position));
                            cx.notify();
                        })
                        .ok();
                    }
                })
                .on_close(move |_event, _window, cx| {
                    ws_close
                        .update(cx, |ws, cx| {
                            ws.close_tab(i, cx);
                        })
                        .ok();
                }),
            );
        }

        // Status bar with operation message and state indicators
        let path_to_copy = repo_path_display.clone();
        let operations = &active_tab.operations;
        let mut status_bar = StatusBar::new()
            .ahead_behind(ahead, behind)
            .last_fetched(self.last_fetched(&active_tab.project))
            .changes(staged_count, unstaged_count)
            .stash_count(stash_count)
            .repo_path(repo_path_display)
            .on_path_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(path_to_copy.to_string()));
                this.show_toast(t!("status_bar.path_copied"), ToastKind::Info, cx);
            }))
            .loading(!operations.active_operations.is_empty())
            .error(
                operations.active_operations.is_empty()
                    && self
                        .status_message
                        .as_ref()
                        .is_some_and(|message| message.is_error),
            );

        // A running operation is reported here, in the status bar, for as long
        // as it runs; the transient status message expires after a few seconds
        // and would leave a slow fetch with nothing saying it is still going.
        // Nothing else in the window changes size while it runs.
        let running_label = operations.active_operations.last().map(|op| {
            let label = op.label.translated();
            let elapsed = op.started_at.elapsed().as_secs();
            if elapsed >= 2 {
                SharedString::from(format!("{} ({}s)", label, elapsed))
            } else {
                label
            }
        });
        // The operation named here can be stopped from here while it waits for
        // a commit's hooks or for a remote.
        if let Some(id) = operations
            .active_operations
            .last()
            .map(|op| op.id)
            .filter(|id| active_tab.project.read(cx).can_cancel_operation(*id))
        {
            let project = active_tab.project.downgrade();
            status_bar = status_bar.on_cancel(move |_, _, cx| {
                project
                    .update(cx, |project, _| project.cancel_operation(id))
                    .ok();
            });
        }
        if let Some(label) = running_label {
            status_bar = status_bar.operation_message(label.to_string());
        } else if !operations.active_operations.is_empty() {
            status_bar = status_bar.operation_message(t!("workspace.loading").to_string());
        } else if let Some(msg) = &self.status_message {
            status_bar = status_bar.operation_message(msg.text.translated().to_string());
        }

        // Only a failure gets a banner: it has a retry to offer and has to stay
        // until dealt with. Progress lives in the status bar and the toolbar,
        // where it does not push the panels down and back up again. The banner
        // steps aside while another operation, such as its own retry, runs.
        let operation_banner = if let Some(update) = operations
            .last_failed_git_operation
            .clone()
            .filter(|_| operations.active_git_operation.is_none())
        {
            let raw_details = update
                .details
                .as_ref()
                .map(|details| details.translated())
                .unwrap_or_default();
            let text = super::outcome::FailureText::of(update.failure.as_ref(), &raw_details);
            let details_open = operations.failure_details_open;
            let failure_action = update
                .failure
                .as_ref()
                .and_then(crate::accounts::banner_action);
            let recoveries = super::operations::recoveries(&update);
            let project = active_tab.project.clone();

            let summary_row = div()
                .h_flex()
                .w_full()
                .min_h(rgitui_theme::rems_from_px(30.))
                .px(px(10.))
                .py(px(4.))
                .gap(px(6.))
                .child(
                    Icon::new(IconName::XCircle)
                        .size(IconSize::Small)
                        .color(Color::Error),
                )
                .child(
                    div()
                        .v_flex()
                        .min_w_0()
                        .flex_1()
                        .child(
                            Label::new(update.summary.translated())
                                .size(LabelSize::Small)
                                .weight(gpui::FontWeight::SEMIBOLD)
                                .truncate(),
                        )
                        .when(!text.reason.is_empty(), |el| {
                            // Two lines hold a sentence in a narrow
                            // window; the whole of a longer one is behind
                            // Show details.
                            el.child(
                                div().line_clamp(2).child(
                                    Label::new(text.reason)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                ),
                            )
                        }),
                )
                .when_some(failure_action, |el, action| {
                    let retry = (project.downgrade(), update.clone());
                    let project = project.clone();
                    let label = action.label();
                    el.child(
                        Button::new("operation-failure-action", label)
                            .size(ButtonSize::Compact)
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                                match &action {
                                    crate::accounts::BannerAction::SignIn { host } => this
                                        .open_accounts_settings(
                                            host.clone(),
                                            Some(retry.clone()),
                                            cx,
                                        ),
                                    crate::accounts::BannerAction::StashAndSwitch(target) => this
                                        .stash_and_checkout(&project, &retry.1, target.clone(), cx),
                                    crate::accounts::BannerAction::OpenWorktree(path) => {
                                        this.dismiss_failed_operation(&project);
                                        this.inspect_worktree_at(path, cx);
                                    }
                                    crate::accounts::BannerAction::SshKeys
                                    | crate::accounts::BannerAction::SetUpIdentity => {
                                        this.open_accounts_settings(None, None, cx)
                                    }
                                }
                            })),
                    )
                })
                // Repeating an operation that something is in the way of
                // fails the same way however often it is tried, so the
                // banner leads with what gets past it.
                .children(recoveries.iter().enumerate().map(|(index, recovery)| {
                    let recovery = *recovery;
                    let project = project.clone();
                    let failed = update.clone();
                    Button::new(("operation-recovery", index), recovery.label())
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Filled)
                        .when_some(recovery.tooltip(), |button, tooltip| {
                            button.tooltip(tooltip)
                        })
                        .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                            this.recover_git_operation(&project, &failed, recovery, cx);
                        }))
                }))
                .when(update.retryable, |el| {
                    let project = project.clone();
                    let retry_update = update.clone();
                    let leads = recoveries.is_empty() && update.failure.is_none();
                    el.child(
                        Button::new("operation-retry", t!("common.retry"))
                            .size(ButtonSize::Compact)
                            .style(if !leads {
                                ButtonStyle::Outlined
                            } else {
                                ButtonStyle::Filled
                            })
                            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                                this.retry_git_operation(&project, &retry_update, cx);
                            })),
                    )
                })
                .when(text.full.is_some(), |el| {
                    el.child(
                        Button::new(
                            "operation-details",
                            if details_open {
                                t!("workspace.operation.hide_details")
                            } else {
                                t!("workspace.operation.show_details")
                            },
                        )
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.listener(
                            |this, _: &gpui::ClickEvent, _, cx| {
                                if let Some(operations) = this.active_operations_mut() {
                                    operations.failure_details_open =
                                        !operations.failure_details_open;
                                }
                                cx.notify();
                            },
                        )),
                    )
                })
                .when(!raw_details.is_empty(), |el| {
                    el.child(
                        IconButton::new("operation-copy-details", IconName::Copy)
                            .size(ButtonSize::Compact)
                            .color(Color::Muted)
                            .tooltip(t!("workspace.operation.copy_details"))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    raw_details.to_string(),
                                ));
                            }),
                    )
                })
                .child(
                    IconButton::new("operation-dismiss", IconName::X)
                        .size(ButtonSize::Compact)
                        .color(Color::Muted)
                        .tooltip(t!("common.dismiss"))
                        .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                            if let Some(operations) = this.active_operations_mut() {
                                operations.clear_failure();
                            }
                            cx.notify();
                        })),
                );
            Some(
                div()
                    .v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .map(|el| {
                        banner_ground(el, cx.status().error, cx.status().error_background, cx)
                    })
                    .child(summary_row)
                    .when_some(text.full.filter(|_| details_open), |el, full| {
                        el.child(super::operations::render_git_output(
                            "operation-failure-output",
                            full.into(),
                            cx,
                        ))
                    }),
            )
        } else {
            None
        };

        let operation_output_bar = self.render_operation_output_bar(cx);
        let update_banner = self.render_update_banner(cx);
        let detached_head_banner =
            detached_head.map(|head| self.render_detached_head_banner(head, cx));

        let root = self.workspace_root(cx, ui_font, colors.background).v_flex();

        let title_bar = {
            let title = TitleBar::new(repo_name.clone(), branch_name.clone())
                .has_changes(has_changes)
                .head_detached(head_detached)
                .on_repo_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.overlays
                        .repo_opener
                        .update(cx, |opener, cx| opener.toggle(window, cx));
                }));
            // A detached HEAD has no branch to find in the sidebar, so its
            // pill shows HEAD's commit in the graph instead.
            let mut title = if detached_head_banner.is_some() {
                title.on_branch_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.reveal_head(window, cx);
                }))
            } else {
                title.on_branch_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.open_ref_picker(crate::ref_picker::RefPickerMode::Switch, cx);
                }))
            };
            if !repo_state.is_clean() {
                title = title.repo_state(repo_state.label().translated());
            }
            // A workspace named after its one repository would name it twice.
            let workspace_name = self.active_workspace_name(cx);
            if self.tabs.len() == 1 && workspace_name.as_deref() == Some(repo_name.as_ref()) {
                title = title.hide_repo_name();
            }
            let title = title.panel_toggles(
                PanelToggles {
                    sidebar_hidden: self.layout.visibility.sidebar_hidden,
                    right_panel_hidden: self.layout.visibility.right_panel_hidden,
                },
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_sidebar(cx)),
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_right_panel(cx)),
            );
            self.title_bar_chrome(title, cx)
        };

        // Everything below the title bar. Overlays are positioned against this
        // rather than the window, so a dialog's backdrop leaves the title bar —
        // which is the window caption on Windows — free to drag, and its
        // caption buttons usable.
        let body = div()
            .id("workspace-body")
            .relative()
            .v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            // Toolbar
            .child(active_tab.toolbar.clone())
            .when_some(update_banner, |el, banner| el.child(banner))
            .when_some(operation_banner, |el, banner| el.child(banner))
            .when_some(operation_output_bar, |el, bar| el.child(bar))
            // In-progress banner: merge, rebase, cherry-pick, revert, patch
            // application or bisect.
            .when(!repo_state.is_clean(), |el| {
                let tone = InProgressTone::of(repo_state, conflict_count);
                let has_conflicts = tone == InProgressTone::Conflicts;
                let state_label = repo_state.label().translated();
                let bisecting = tone == InProgressTone::Bisecting;
                let first_bad = first_bad_commit;
                let detail_msg = match &first_bad {
                    Some(commit) => t!(
                        "workspace.in_progress.bisect_found",
                        commit = &commit.sha[..commit.sha.len().min(7)],
                        subject = commit.subject.as_deref().unwrap_or_default(),
                    ),
                    None => in_progress_detail(repo_state, conflict_count),
                };
                // Ending a bisect loses nothing, so it asks for no confirmation.
                let (abort_label, abort_command) = if bisecting {
                    (t!("bisect.end"), CommandId::BisectReset)
                } else {
                    (t!("common.abort"), CommandId::AbortOperation)
                };
                let show_first_bad = first_bad.map(|commit| {
                    Button::new("bisect-show", t!("workspace.bisect.show"))
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                            this.show_commit_in_graph(&commit.sha, cx);
                        }))
                });
                // Once the commit is found there is nothing left to judge.
                let judge = bisecting && show_first_bad.is_none();

                el.child(
                    div()
                        .h_flex()
                        .w_full()
                        .min_h(px(32.))
                        .px(px(10.))
                        .py(px(4.))
                        .gap(px(6.))
                        .items_center()
                        .map(|el| {
                            let status = cx.status();
                            let (color, tint) = match tone {
                                InProgressTone::Conflicts => {
                                    (status.warning, status.warning_background)
                                }
                                InProgressTone::Ready => {
                                    (status.success, status.success_background)
                                }
                                InProgressTone::Bisecting => (status.info, status.info_background),
                            };
                            banner_ground(el, color, tint, cx)
                        })
                        .child(
                            Icon::new(match tone {
                                InProgressTone::Conflicts => IconName::FileConflict,
                                InProgressTone::Ready => IconName::Check,
                                InProgressTone::Bisecting => IconName::Search,
                            })
                            .size(IconSize::Small)
                            .color(match tone {
                                InProgressTone::Conflicts => Color::Warning,
                                InProgressTone::Ready => Color::Success,
                                InProgressTone::Bisecting => Color::Info,
                            }),
                        )
                        .child(
                            div()
                                .v_flex()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    Label::new(state_label)
                                        .size(LabelSize::Small)
                                        .weight(gpui::FontWeight::SEMIBOLD)
                                        .truncate(),
                                )
                                .child(
                                    Label::new(detail_msg)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                        )
                        // Bisect has no continuation: it advances by judging
                        // the checked-out commit.
                        .children(
                            judge
                                .then(|| {
                                    [
                                        (
                                            "bisect-good",
                                            t!("workspace.bisect.good"),
                                            Color::Success,
                                            CommandId::BisectGood,
                                        ),
                                        (
                                            "bisect-bad",
                                            t!("workspace.bisect.bad"),
                                            Color::Error,
                                            CommandId::BisectBad,
                                        ),
                                        (
                                            "bisect-skip",
                                            t!("workspace.conflict.skip"),
                                            Color::Default,
                                            CommandId::BisectSkip,
                                        ),
                                    ]
                                    .map(
                                        |(id, label, color, command)| {
                                            Button::new(id, label)
                                                .size(ButtonSize::Compact)
                                                .style(ButtonStyle::Filled)
                                                .color(color)
                                                .on_click(cx.listener(
                                                    move |this, _: &gpui::ClickEvent, _, cx| {
                                                        this.execute_command(command, cx);
                                                    },
                                                ))
                                        },
                                    )
                                })
                                .into_iter()
                                .flatten(),
                        )
                        .children(show_first_bad)
                        .when_some(first_conflict, |el, path| {
                            let sidebar = active_tab.sidebar.clone();
                            el.child(
                                Button::new("conflict-resolve", t!("workspace.conflict.resolve"))
                                    .size(ButtonSize::Compact)
                                    .style(ButtonStyle::Primary)
                                    .tooltip(t!("workspace.conflict.resolve.tooltip"))
                                    .on_click(move |_: &gpui::ClickEvent, _, cx| {
                                        sidebar.update(cx, |sidebar, cx| {
                                            sidebar.select_file(&path, false, cx)
                                        });
                                    }),
                            )
                        })
                        .when(repo_state.continue_subcommand().is_some(), |el| {
                            el.child(
                                Button::new("conflict-continue", t!("workspace.conflict.continue"))
                                    .size(ButtonSize::Compact)
                                    // One next step at a time.
                                    .style(if has_conflicts {
                                        ButtonStyle::Filled
                                    } else {
                                        ButtonStyle::Primary
                                    })
                                    .disabled(has_conflicts)
                                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                                        this.execute_command(CommandId::ContinueMerge, cx);
                                    })),
                            )
                        })
                        .when(repo_state.skip_subcommand().is_some(), |el| {
                            el.child(
                                Button::new("conflict-skip", t!("workspace.conflict.skip"))
                                    .size(ButtonSize::Compact)
                                    .style(ButtonStyle::Subtle)
                                    .tooltip(t!("workspace.conflict.skip.tooltip"))
                                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                                        let worktree_path = this.effective_worktree_path(cx);
                                        if let Some(project) = this.active_project().cloned() {
                                            project.update(cx, |proj, cx| {
                                                proj.skip_operation_at(&worktree_path, cx).detach();
                                            });
                                        }
                                    })),
                            )
                        })
                        .child(
                            Button::new("conflict-abort", abort_label)
                                .size(ButtonSize::Compact)
                                .style(ButtonStyle::Subtle)
                                .color(Color::Error)
                                .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                                    this.execute_command(abort_command, cx);
                                })),
                        ),
                )
            })
            .when_some(inspecting_banner_label, |el, label| {
                el.child(
                    div()
                        .h_flex()
                        .w_full()
                        .min_h(px(32.))
                        .px(px(10.))
                        .py(px(4.))
                        .gap(px(6.))
                        .items_center()
                        // Looking at another worktree is nothing to be warned
                        // about.
                        .map(|el| {
                            banner_ground(el, cx.status().info, cx.status().info_background, cx)
                        })
                        .child(
                            Icon::new(IconName::GitBranch)
                                .size(IconSize::Small)
                                .color(Color::Info),
                        )
                        .child(
                            Label::new(label)
                                .size(LabelSize::Small)
                                .weight(gpui::FontWeight::SEMIBOLD)
                                .truncate(),
                        )
                        .child(div().flex_1())
                        .child(
                            // Not "back to main": leaving inspection returns to
                            // whichever checkout rgitui was opened on, which may
                            // be on any branch — or be a linked worktree itself.
                            Button::new("exit-worktree-inspection", t!("workspace.worktree.exit"))
                                .size(ButtonSize::Compact)
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                                    this.exit_inspected_worktree(cx);
                                })),
                        ),
                )
            })
            .when_some(detached_head_banner, |el, banner| el.child(banner))
            .when(show_tab_bar, |el| el.child(tab_bar))
            .children(self.render_tab_menu(cx))
            // Main content area — drag_move listeners live here so they fire globally
            .child({
                let entity = cx.entity();

                let hidden = self.layout.visibility;
                let (sidebar_width, detail_panel_width) = fit_side_panels(
                    f32::from(self.layout.content_bounds.size.width),
                    (!hidden.sidebar_hidden).then_some(self.layout.sidebar_width),
                    (!hidden.right_panel_hidden).then_some(self.layout.detail_panel_width),
                );

                div()
                    .id("main-content")
                    .h_flex()
                    .flex_1()
                    .min_h_0()
                    // Capture content area bounds each frame for use in resize calculations
                    .child(
                        canvas(
                            {
                                let entity = entity.clone();
                                move |bounds, _, cx| {
                                    entity
                                        .update(cx, |this, _| this.layout.content_bounds = bounds);
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    // Global resize drag listeners
                    .on_drag_move::<SidebarResize>(cx.listener(
                        |this, e: &DragMoveEvent<SidebarResize>, _, cx| {
                            let new_w = this.clamp_sidebar_width(f32::from(
                                e.event.position.x - this.layout.content_bounds.left(),
                            ));
                            this.layout.sidebar_width = new_w;
                            this.schedule_layout_save(cx);
                            cx.notify();
                        },
                    ))
                    .on_drag_move::<DetailPanelResize>(cx.listener(
                        |this, e: &DragMoveEvent<DetailPanelResize>, _, cx| {
                            let new_w = this.clamp_detail_panel_width(f32::from(
                                this.layout.content_bounds.right() - e.event.position.x,
                            ));
                            this.layout.detail_panel_width = new_w;
                            this.schedule_layout_save(cx);
                            cx.notify();
                        },
                    ))
                    .on_drag_move::<DiffViewerResize>(cx.listener(
                        |this, e: &DragMoveEvent<DiffViewerResize>, _, cx| {
                            let new_h = this.fit_diff_viewer_height(f32::from(
                                this.layout.content_bounds.bottom() - e.event.position.y,
                            ));
                            this.layout.diff_viewer_height = new_h;
                            this.schedule_layout_save(cx);
                            cx.notify();
                        },
                    ))
                    .on_drag_move::<CommitInputResize>(cx.listener(
                        |this, e: &DragMoveEvent<CommitInputResize>, _, cx| {
                            let new_h = f32::from(
                                this.layout.right_panel_bounds.bottom() - e.event.position.y,
                            )
                            .clamp(MIN_COMMIT_PANEL_HEIGHT, MAX_COMMIT_PANEL_HEIGHT);
                            this.layout.commit_input_height = new_h;
                            this.schedule_layout_save(cx);
                            cx.notify();
                        },
                    ))
                    // Left sidebar — branches
                    .when_some(sidebar_width, |el, sidebar_width| {
                        el.child(
                            div()
                                .relative()
                                .w(px(sidebar_width))
                                .h_full()
                                .flex_shrink_0()
                                .child(active_tab.sidebar.clone().cached(fill_container()))
                                .children(sidebar_focused.then(|| focus_rail(focus_accent)))
                                // Resize handle straddles the right border
                                .child(
                                    resize_handle(
                                        "sidebar-resize-handle",
                                        gpui::Axis::Horizontal,
                                        6.,
                                        None,
                                        colors.border_focused,
                                    )
                                    .absolute()
                                    .top_0()
                                    .right(px(-3.))
                                    .when(
                                        !overlays_active,
                                        |el| {
                                            el.on_drag(SidebarResize, |val, _, _, cx| {
                                                cx.stop_propagation();
                                                cx.new(|_| val.clone())
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    |this, event: &MouseDownEvent, _, cx| {
                                                        cx.stop_propagation();
                                                        if event.click_count == 2 {
                                                            this.reset_panel_size(
                                                                PanelSize::Sidebar,
                                                                cx,
                                                            );
                                                        }
                                                    },
                                                ),
                                            )
                                        },
                                    ),
                                ),
                        )
                    })
                    // Center: loading indicator + graph (flex) + resize strip + diff viewer (fixed height)
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            // Graph view and the drag-to-resize strip below it,
                            // both gone while the graph is hidden
                            .when(!graph_hidden, |el| {
                                el.child(
                                    div()
                                        .relative()
                                        .flex_1()
                                        .min_h(px(MIN_GRAPH_HEIGHT))
                                        .child(active_tab.graph.clone().cached(fill_container()))
                                        .children(graph_focused.then(|| focus_rail(focus_accent))),
                                )
                                .child(
                                    resize_handle(
                                        "diff-resize-handle",
                                        gpui::Axis::Vertical,
                                        5.,
                                        Some(colors.border_variant),
                                        colors.border_focused,
                                    )
                                    .when(
                                        !overlays_active,
                                        |el| {
                                            el.on_drag(DiffViewerResize, |val, _, _, cx| {
                                                cx.stop_propagation();
                                                cx.new(|_| val.clone())
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    |this, event: &MouseDownEvent, _, cx| {
                                                        cx.stop_propagation();
                                                        if event.click_count == 2 {
                                                            this.reset_panel_size(
                                                                PanelSize::DiffViewer,
                                                                cx,
                                                            );
                                                        }
                                                    },
                                                ),
                                            )
                                        },
                                    ),
                                )
                            })
                            // Bottom panel tabs + content
                            .child({
                                let tab_bar_bg = colors.toolbar_background;
                                let tab_border = colors.border_variant;

                                let make_tab =
                                    |id: &'static str,
                                     label: SharedString,
                                     mode: BottomPanelMode,
                                     current: BottomPanelMode,
                                     enabled: bool,
                                     tooltip: SharedString| {
                                        panel_tab(id, label, mode == current, enabled, &colors)
                                            .tooltip(Tooltip::text(tooltip))
                                    };

                                let history_enabled =
                                    history_availability == ViewAvailability::Available;
                                let history_tooltip = match history_availability {
                                    ViewAvailability::Loading => {
                                        t!("workspace.bottom.history_loading")
                                    }
                                    ViewAvailability::Available => {
                                        t!("workspace.bottom.history.tooltip")
                                    }
                                    ViewAvailability::Unavailable => {
                                        t!("workspace.bottom.history_unavailable")
                                    }
                                };
                                let blame_enabled =
                                    blame_availability == ViewAvailability::Available;
                                let blame_tooltip = match blame_availability {
                                    ViewAvailability::Loading => {
                                        t!("workspace.bottom.blame_loading")
                                    }
                                    ViewAvailability::Available => {
                                        t!("workspace.bottom.blame.tooltip")
                                    }
                                    ViewAvailability::Unavailable => {
                                        t!("workspace.bottom.blame_unavailable")
                                    }
                                };

                                // This bar stays on screen whichever way the
                                // graph is toggled, so the one control for both
                                // directions lives here rather than on the graph.
                                let graph_toggle = div().h_full().flex().items_center().child(
                                    IconButton::new(
                                        "toggle-commit-graph",
                                        if graph_hidden {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronUp
                                        },
                                    )
                                    .size(ButtonSize::Compact)
                                    .color(Color::Muted)
                                    .tooltip_fn(keymap::command_tooltip(
                                        if graph_hidden {
                                            t!("workspace.graph.show.tooltip")
                                        } else {
                                            t!("workspace.graph.hide.tooltip")
                                        },
                                        CommandId::ToggleGraph,
                                    ))
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.execute_command(CommandId::ToggleGraph, cx);
                                        },
                                    )),
                                );

                                let ws = cx.entity().downgrade();
                                let ws2 = cx.entity().downgrade();
                                let ws3 = cx.entity().downgrade();

                                let tab_bar = div()
                                    .h_flex()
                                    .w_full()
                                    .h(rgitui_theme::rems_from_px(26.))
                                    .bg(tab_bar_bg)
                                    .border_b_1()
                                    .border_color(tab_border)
                                    .gap(px(2.))
                                    .px(px(6.))
                                    .child(
                                        make_tab(
                                            "bottom-tab-diff",
                                            t!("workspace.bottom.diff"),
                                            BottomPanelMode::Diff,
                                            bottom_panel_mode,
                                            true,
                                            t!("workspace.bottom.diff.tooltip"),
                                        )
                                        .on_click(
                                            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                                ws.update(cx, |this, cx| {
                                                    if let Some(tab) =
                                                        this.tabs.get_mut(this.active_tab)
                                                    {
                                                        tab.bottom_panel_mode =
                                                            BottomPanelMode::Diff;
                                                    }
                                                    cx.notify();
                                                })
                                                .ok();
                                            },
                                        ),
                                    )
                                    .child(
                                        make_tab(
                                            "bottom-tab-history",
                                            t!("workspace.bottom.history"),
                                            BottomPanelMode::FileHistory,
                                            bottom_panel_mode,
                                            history_enabled,
                                            history_tooltip,
                                        )
                                        .when(
                                            history_enabled,
                                            |tab_element| {
                                                tab_element.on_click(
                                                move |_: &ClickEvent,
                                                      _: &mut Window,
                                                      cx: &mut App| {
                                                    ws2.update(cx, |this, cx| {
                                                        if let Some(tab) =
                                                            this.tabs.get_mut(this.active_tab)
                                                        {
                                                            if tab.bottom_panel_mode
                                                                == BottomPanelMode::FileHistory
                                                            {
                                                                tab.bottom_panel_mode =
                                                                    BottomPanelMode::Diff;
                                                            } else {
                                                                this.execute_command(
                                                                    crate::CommandId::FileHistory,
                                                                    cx,
                                                                );
                                                            }
                                                        }
                                                        cx.notify();
                                                    })
                                                    .ok();
                                                },
                                            )
                                            },
                                        ),
                                    )
                                    .child(
                                        make_tab(
                                            "bottom-tab-blame",
                                            t!("common.blame"),
                                            BottomPanelMode::Blame,
                                            bottom_panel_mode,
                                            blame_enabled,
                                            blame_tooltip,
                                        )
                                        .when(
                                            blame_enabled,
                                            |tab_element| {
                                                tab_element.on_click(
                                                move |_: &ClickEvent,
                                                      _: &mut Window,
                                                      cx: &mut App| {
                                                    ws3.update(cx, |this, cx| {
                                                        if let Some(tab) =
                                                            this.tabs.get_mut(this.active_tab)
                                                        {
                                                            if tab.bottom_panel_mode
                                                                == BottomPanelMode::Blame
                                                            {
                                                                tab.bottom_panel_mode =
                                                                    BottomPanelMode::Diff;
                                                            } else {
                                                                this.execute_command(
                                                                    crate::CommandId::Blame,
                                                                    cx,
                                                                );
                                                            }
                                                        }
                                                        cx.notify();
                                                    })
                                                    .ok();
                                                },
                                            )
                                            },
                                        ),
                                    )
                                    .child(
                                        make_tab(
                                            "bottom-tab-worktrees",
                                            t!("workspace.bottom.worktrees"),
                                            BottomPanelMode::Worktrees,
                                            bottom_panel_mode,
                                            true,
                                            t!("workspace.bottom.worktrees.tooltip"),
                                        )
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.toggle_worktrees_overview(cx);
                                        }))
                                        // The overview counts what changed
                                        // since the user last looked.
                                        .when(
                                            !active_tab.unseen_worktrees.is_empty(),
                                            |tab| {
                                                tab.child(rgitui_ui::Indicator::dot(Color::Accent))
                                            },
                                        ),
                                    )
                                    .children(self.render_extra_bottom_tab(bottom_panel_mode, cx))
                                    .child(div().flex_1())
                                    .child(graph_toggle);

                                div()
                                    .v_flex()
                                    // Hidden graph: take the whole column. Otherwise
                                    // the stored height is a preference the panel
                                    // shrinks from when the column is too short, down
                                    // to its own minimum, while the graph's minimum
                                    // holds its ground above it. The layout engine
                                    // resolves that every frame, so a window resize
                                    // is reflected in the same frame it happens.
                                    .map(|el| {
                                        if graph_hidden {
                                            el.flex_1().min_h_0()
                                        } else {
                                            el.h(px(diff_viewer_height))
                                                .min_h(px(MIN_DIFF_VIEWER_HEIGHT))
                                        }
                                    })
                                    .relative()
                                    .child(tab_bar)
                                    .when(bottom_panel_mode == BottomPanelMode::Diff, |el| {
                                        el.child(
                                            active_tab
                                                .diff_viewer
                                                .clone()
                                                .cached(fill_rest_of_column()),
                                        )
                                    })
                                    .when(bottom_panel_mode == BottomPanelMode::Blame, |el| {
                                        el.child(active_tab.blame_view.clone())
                                    })
                                    .when(bottom_panel_mode == BottomPanelMode::FileHistory, |el| {
                                        el.child(active_tab.file_history_view.clone())
                                    })
                                    .when(bottom_panel_mode == BottomPanelMode::Reflog, |el| {
                                        el.child(active_tab.reflog_view.clone())
                                    })
                                    .when(bottom_panel_mode == BottomPanelMode::Submodules, |el| {
                                        el.child(active_tab.submodule_view.clone())
                                    })
                                    .when(
                                        bottom_panel_mode == BottomPanelMode::GlobalSearch,
                                        |el| el.child(active_tab.global_search_view.clone()),
                                    )
                                    .when(bottom_panel_mode == BottomPanelMode::Bisect, |el| {
                                        el.child(active_tab.bisect_view.clone())
                                    })
                                    .when(bottom_panel_mode == BottomPanelMode::Worktrees, |el| {
                                        el.child(active_tab.worktrees_panel.clone())
                                    })
                                    .children(diff_focused.then(|| focus_rail(focus_accent)))
                            }),
                    )
                    // Right panel: detail + resize handle + commit input
                    .when_some(detail_panel_width, |el, detail_panel_width| {
                        el.child({
                            let commit_panel_collapsed =
                                active_tab.commit_panel.read(cx).is_collapsed();
                            let commit_input_height = crate::commit_panel::commit_panel_height(
                                self.layout.commit_input_height,
                                commit_panel_collapsed,
                                window.rem_size(),
                            );
                            div()
                                .relative()
                                .w(px(detail_panel_width))
                                .h_full()
                                .flex_shrink_0()
                                .v_flex()
                                .border_l_1()
                                .border_color(colors.border_variant)
                                // Bounds tracking canvas for commit input resize
                                .child(
                                    canvas(
                                        {
                                            let entity = entity.clone();
                                            move |bounds, _, cx| {
                                                entity.update(cx, |this, _| {
                                                    this.layout.right_panel_bounds = bounds
                                                });
                                            }
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .size_full(),
                                )
                                // Right panel tab bar (Details / Issues / PRs / ...)
                                .child(self.render_right_tab_bar(
                                    active_tab.right_panel_mode,
                                    px(detail_panel_width),
                                    window,
                                    cx,
                                ))
                                // Panel content area — shows either details or issues
                                .child(
                                    div()
                                        .id("right-panel-content")
                                        .flex_1()
                                        .relative()
                                        .min_h(px(MIN_RIGHT_PANEL_CONTENT_HEIGHT))
                                        .overflow_hidden()
                                        .when(
                                            active_tab.right_panel_mode == RightPanelMode::Details,
                                            |el| {
                                                el.child(
                                                    active_tab
                                                        .detail_panel
                                                        .clone()
                                                        .cached(fill_container()),
                                                )
                                            },
                                        )
                                        .when(
                                            active_tab.right_panel_mode == RightPanelMode::Issues,
                                            |el| el.child(active_tab.issues_panel.clone()),
                                        )
                                        .when(
                                            active_tab.right_panel_mode
                                                == RightPanelMode::PullRequests,
                                            |el| el.child(active_tab.prs_panel.clone()),
                                        )
                                        .when(
                                            active_tab.right_panel_mode
                                                == RightPanelMode::BranchHealth,
                                            |el| el.child(active_tab.branch_health_panel.clone()),
                                        )
                                        .when(
                                            active_tab.right_panel_mode == RightPanelMode::Stashes,
                                            |el| el.child(active_tab.stashes_panel.clone()),
                                        ),
                                )
                                // Resize handle between detail and commit input
                                .when(!commit_panel_collapsed, |el| {
                                    el.child(
                                        resize_handle(
                                            "commit-input-resize-handle",
                                            gpui::Axis::Vertical,
                                            5.,
                                            Some(colors.border_variant),
                                            colors.border_focused,
                                        )
                                        .when(
                                            !overlays_active,
                                            |el| {
                                                el.on_drag(CommitInputResize, |val, _, _, cx| {
                                                    cx.stop_propagation();
                                                    cx.new(|_| val.clone())
                                                })
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(
                                                        |this, event: &MouseDownEvent, _, cx| {
                                                            cx.stop_propagation();
                                                            if event.click_count == 2 {
                                                                this.reset_panel_size(
                                                                    PanelSize::CommitPanel,
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    ),
                                                )
                                            },
                                        ),
                                    )
                                })
                                // Commit panel at bottom. On a short window it gives
                                // up height, down to the smallest its resize handle
                                // allows, before the view above it is squeezed below
                                // a few rows.
                                .child(
                                    div()
                                        .h(px(commit_input_height))
                                        .map(|el| {
                                            if commit_panel_collapsed {
                                                el.flex_shrink_0()
                                            } else {
                                                el.min_h(px(MIN_COMMIT_PANEL_HEIGHT))
                                            }
                                        })
                                        .child(
                                            active_tab
                                                .commit_panel
                                                .clone()
                                                .cached(fill_container()),
                                        ),
                                )
                                // Width resize handle on left edge
                                .child(
                                    resize_handle(
                                        "detail-panel-resize-handle",
                                        gpui::Axis::Horizontal,
                                        6.,
                                        None,
                                        colors.border_focused,
                                    )
                                    .absolute()
                                    .top_0()
                                    .left(px(-3.))
                                    .when(
                                        !overlays_active,
                                        |el| {
                                            el.on_drag(DetailPanelResize, |val, _, _, cx| {
                                                cx.stop_propagation();
                                                cx.new(|_| val.clone())
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    |this, event: &MouseDownEvent, _, cx| {
                                                        cx.stop_propagation();
                                                        if event.click_count == 2 {
                                                            this.reset_panel_size(
                                                                PanelSize::DetailPanel,
                                                                cx,
                                                            );
                                                        }
                                                    },
                                                ),
                                            )
                                        },
                                    ),
                                )
                                // Across the top of the column, over its tab strip,
                                // as the bottom panel's sits over its own strip.
                                .children(detail_focused.then(|| focus_rail(focus_accent)))
                        })
                    })
            })
            // Status bar
            .child(status_bar)
            .child(self.toast_layer.clone())
            .children(self.overlay_layers());

        root.child(title_bar).child(body).into_any_element()
    }
}

/// Puts a banner on a wash of its status colour. The wash lies on the toolbar's
/// background: on the window's own, the darkest a theme has, it turns muddy.
pub(super) fn banner_ground<E: Styled>(
    banner: E,
    color: gpui::Hsla,
    tint: gpui::Hsla,
    cx: &App,
) -> E {
    banner
        .bg(cx.colors().toolbar_background.blend(tint))
        .border_b_1()
        .border_color(color.opacity(0.4))
}

/// How the in-progress banner presents a repository state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InProgressTone {
    /// Files still have conflicts; nothing can continue yet.
    Conflicts,
    /// Nothing left to resolve; the operation can continue.
    Ready,
    /// A bisect, which has no conflicts and no continue step: it moves on when
    /// the checked-out commit is marked good or bad.
    Bisecting,
}

impl InProgressTone {
    fn of(state: rgitui_git::RepoState, conflicts: usize) -> Self {
        if state == rgitui_git::RepoState::Bisect {
            Self::Bisecting
        } else if conflicts > 0 {
            Self::Conflicts
        } else {
            Self::Ready
        }
    }
}

/// The in-progress banner's second line: what is true now and what to do
/// next, in the terms of the operation that is running. A bisect used to be
/// told "All conflicts resolved -- ready to continue", which it never has.
fn in_progress_detail(state: rgitui_git::RepoState, conflicts: usize) -> SharedString {
    use rgitui_git::RepoState;
    let operation = state.operation().translated();
    match InProgressTone::of(state, conflicts) {
        InProgressTone::Bisecting => t!("workspace.in_progress.bisect"),
        InProgressTone::Conflicts => {
            tp!(
                "workspace.in_progress.conflicts",
                conflicts,
                operation = operation
            )
        }
        InProgressTone::Ready => match state {
            RepoState::Rebase | RepoState::RebaseInteractive | RepoState::RebaseMerge => {
                t!("workspace.in_progress.ready_rebase")
            }
            RepoState::ApplyMailbox | RepoState::ApplyMailboxOrRebase => {
                t!("workspace.in_progress.ready_patches")
            }
            _ => t!("workspace.in_progress.ready_commit", operation = operation),
        },
    }
}

/// What the detached HEAD banner shows.
struct DetachedHead {
    /// Short id of the commit HEAD is detached at.
    commit: SharedString,
    /// That commit's summary, when it is among the loaded commits.
    summary: Option<SharedString>,
    /// The branch "Return to" checks out, when there is one to go back to.
    previous_branch: Option<SharedString>,
}

impl Workspace {
    /// Banner shown while the main checkout's HEAD is detached. Double-clicking
    /// a commit is all it takes to get there, and without it nothing says where
    /// HEAD went or how to get back onto a branch.
    fn render_detached_head_banner(
        &self,
        head: DetachedHead,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let title = t!("workspace.detached.title", commit = head.commit);
        let consequence = t!("workspace.detached.consequence");
        let detail: SharedString = match head.summary {
            Some(summary) => format!("{summary} · {consequence}").into(),
            None => consequence,
        };
        let way_back = match head.previous_branch {
            Some(branch) => Button::new(
                "detached-head-return",
                t!("workspace.detached.return", branch = branch),
            )
            .tooltip(t!("workspace.detached.return.tooltip", branch = branch))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.switch_to_previous_branch(cx);
            })),
            None => Button::new(
                "detached-head-switch",
                t!("workspace.detached.switch_branch"),
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.open_ref_picker(crate::ref_picker::RefPickerMode::Switch, cx);
            })),
        }
        .size(ButtonSize::Compact)
        .style(ButtonStyle::Filled)
        .color(Color::Accent);

        div()
            .id("detached-head-banner")
            .h_flex()
            .w_full()
            .min_h(px(32.))
            .px(px(10.))
            .py(px(4.))
            .gap(px(6.))
            .items_center()
            .map(|el| banner_ground(el, cx.status().warning, cx.status().warning_background, cx))
            .child(
                Icon::new(IconName::GitCommit)
                    .size(IconSize::Small)
                    .color(Color::Warning),
            )
            .child(
                div()
                    .v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(
                        Label::new(title)
                            .size(LabelSize::Small)
                            .weight(gpui::FontWeight::SEMIBOLD)
                            .truncate(),
                    )
                    .child(
                        Label::new(detail)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    ),
            )
            .child(
                Button::new("detached-head-show", t!("workspace.detached.show_in_graph"))
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.reveal_head(window, cx);
                    })),
            )
            .child(way_back)
            .into_any_element()
    }

    /// Persistent banner shown when the update checker has found a newer
    /// release. Contains a "Download" button that opens the release URL and
    /// an "X" button to dismiss for the remainder of the session.
    pub(super) fn render_update_banner(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let update = self.update_notification.as_ref()?.clone();
        let release_url = SharedString::from(update.release_url.clone());
        let message = t!(
            "workspace.update.available",
            latest = update.latest_version,
            current = update.current_version
        );

        let url_for_open = update.release_url.clone();

        Some(
            div()
                .h_flex()
                .w_full()
                .min_h(px(30.))
                .px(px(10.))
                .py(px(4.))
                .gap(px(8.))
                .items_center()
                .map(|el| banner_ground(el, cx.status().info, cx.status().info_background, cx))
                .child(
                    Icon::new(IconName::Info)
                        .size(IconSize::Small)
                        .color(Color::Info),
                )
                .child(
                    div()
                        .v_flex()
                        .min_w_0()
                        .flex_1()
                        .child(
                            Label::new(message)
                                .size(LabelSize::Small)
                                .weight(gpui::FontWeight::SEMIBOLD)
                                .truncate(),
                        )
                        .child(
                            Label::new(release_url)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                )
                .child(
                    Button::new("update-download", t!("workspace.update.download"))
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(move |_this, _: &ClickEvent, _, cx| {
                            cx.open_url(&url_for_open);
                        })),
                )
                .child(
                    IconButton::new("update-dismiss", IconName::X)
                        .size(ButtonSize::Compact)
                        .color(Color::Muted)
                        .tooltip(t!("common.dismiss"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.dismiss_update_notification(cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// Schedule a debounced layout save (avoids writing to disk on every resize pixel).
    /// Cancels any previously scheduled save task to prevent task queue buildup.
    pub(super) fn schedule_layout_save(&mut self, cx: &mut Context<Self>) {
        // Drop the previous task (cancels it) before spawning a new one
        self.layout_save_task = None;

        let task = cx.spawn(
            async move |this: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
                this.update(cx, |this, cx| {
                    this.layout_save_task = None;
                    this.save_layout(cx);
                })
                .ok();
            },
        );
        self.layout_save_task = Some(task);
    }

    /// Persist current layout dimensions, and which tab is in front, to
    /// settings.
    pub(super) fn save_layout(&self, cx: &mut App) {
        if let Some(settings) = self.write_layout(cx) {
            if let Err(e) = settings.save() {
                log::error!("Failed to save layout: {}", e);
            }
        }
    }

    /// Writes a layout save the debounce is still holding back, and waits for
    /// it to reach disk.
    ///
    /// Runs as the app quits and as the workspace is dropped. Quitting within
    /// the debounce of a resize would otherwise cancel the only save of it, and
    /// the next launch would restore the old sizes. Blocking because the process
    /// is about to exit, which would cut short the settings writer thread.
    pub(super) fn flush_pending_layout_save(&mut self, cx: &mut App) {
        if self.layout_save_task.take().is_none() {
            return;
        }
        if let Some(settings) = self.write_layout(cx) {
            if let Err(e) = settings.save_blocking() {
                log::error!("Failed to save layout: {}", e);
            }
        }
    }

    /// Copies the current layout into the settings, returning them to be saved.
    fn write_layout<'a>(&self, cx: &'a mut App) -> Option<&'a mut rgitui_settings::SettingsState> {
        cx.try_global::<rgitui_settings::SettingsState>()?;
        let layout = self.current_layout_settings();
        let in_front = self
            .active_project()
            .map(|project| project.read(cx).repo_path().to_path_buf());
        let settings = cx.global_mut::<rgitui_settings::SettingsState>();
        settings.set_layout(self.active_workspace_id.as_deref(), layout);
        if let Some((id, path)) = self.active_workspace_id.as_deref().zip(in_front) {
            settings.set_active_repo(id, &path);
        }
        Some(settings)
    }
}

pub(crate) fn open_file_explorer(path: &std::path::Path) {
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        #[cfg(target_os = "windows")]
        {
            let canonical = path.canonicalize().unwrap_or(path.to_path_buf());
            let _ = std::process::Command::new("explorer.exe")
                .arg(canonical)
                .spawn();
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(&path).spawn();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
        }
    });
}

/// Console-based terminals need `CREATE_NEW_CONSOLE` so Windows allocates a
/// visible console window.  GUI terminal emulators (wt, alacritty, …) create
/// their own windows and should be spawned with `DETACHED_PROCESS` instead.
#[cfg(target_os = "windows")]
fn is_console_terminal(program: &str) -> bool {
    matches!(
        program.to_ascii_lowercase().as_str(),
        "cmd" | "cmd.exe" | "command.com" | "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
    )
}

/// Builds the terminal command arguments from a custom command string and repo path.
/// Returns `(program, args)` where `args` does NOT include the path — callers
/// that need `current_dir` use it directly, callers that pass the path as an
/// argument construct the final args list accordingly.
///
/// This is a pure function to enable unit testing.
///
/// Only the Windows terminal-spawning path (`open_terminal`) calls this at
/// runtime; the non-Windows path parses the command inline. It is therefore
/// gated to the configurations that actually reference it — Windows builds and
/// test builds on any platform — so it never compiles as dead code.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn build_terminal_args(
    custom_command: &str,
    path: &std::path::Path,
) -> (String, Vec<String>) {
    let path_str = path.to_string_lossy().to_string();
    let parts: Vec<&str> = custom_command.split_whitespace().collect();

    if let Some((program, rest)) = parts.split_first() {
        // For known single-word commands, apply terminal-specific argument conventions.
        // For multi-word commands (e.g. "wt -d"), treat all parts after the program
        // as the initial args to pass through.
        match program.to_ascii_lowercase().as_str() {
            #[cfg(target_os = "windows")]
            "wt" | "wt.exe" => {
                // Windows Terminal: `-d <path>` — the -d flag is mandatory for wt
                let mut args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                args.extend(["-d".to_string(), path_str]);
                (program.to_string(), args)
            }
            #[cfg(target_os = "windows")]
            "powershell" | "pwsh" | "pwsh.exe" | "powershell.exe" => {
                // PowerShell: `-NoExit -Command "cd '<path>'"`
                let mut args = vec!["-NoExit".to_string(), "-Command".to_string()];
                args.push(format!("cd '{}'", path_str.replace('\'', "''")));
                (program.to_string(), args)
            }
            #[cfg(target_os = "windows")]
            "cmd" | "cmd.exe" | "command.com" => {
                // Command Prompt: `/K cd /d <path>`
                // This explicitly changes directory, unlike current_dir() which may not
                // be respected when cmd.exe is spawned as a detached process from a GUI app.
                let args = vec![
                    "/K".to_string(),
                    "cd".to_string(),
                    "/d".to_string(),
                    path_str,
                ];
                (program.to_string(), args)
            }
            #[cfg(target_os = "windows")]
            "alacritty" | "alacritty.exe" => {
                // Alacritty: `--working-directory <path>`
                let mut args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                args.push("--working-directory".to_string());
                args.push(path_str);
                (program.to_string(), args)
            }
            #[cfg(target_os = "windows")]
            "wezterm" | "wezterm.exe" | "wezterm-mux-server" | "wezterm-cli" => {
                // WezTerm: `--cwd <path>`
                let mut args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                args.push("--cwd".to_string());
                args.push(path_str);
                (program.to_string(), args)
            }
            #[cfg(target_os = "windows")]
            "kitty" | "kitty.exe" => {
                // Kitty: `--directory <path>`
                let mut args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                args.push("--directory".to_string());
                args.push(path_str);
                (program.to_string(), args)
            }
            #[cfg(target_os = "windows")]
            "macos" | "terminal" | "terminal.app" | "iterm" | "iterm2" => {
                // These are handled by macOS-specific code paths; pass path as bare arg.
                let mut args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                args.push(path_str);
                (program.to_string(), args)
            }
            #[cfg(target_os = "windows")]
            _ => {
                // Unknown command on Windows: for console programs, use cmd-style /K cd /d
                // since current_dir() may not propagate correctly to console processes spawned
                // from a GUI app. For GUI programs, current_dir() alone is sufficient.
                let mut args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                if is_console_terminal(program) && args.is_empty() {
                    // Use /K (keep running) with cd /d (change drive + dir)
                    args.extend([
                        "/K".to_string(),
                        "cd".to_string(),
                        "/d".to_string(),
                        path_str,
                    ]);
                } else {
                    args.push(path_str);
                }
                (program.to_string(), args)
            }
            #[cfg(not(target_os = "windows"))]
            _ => {
                // Non-Windows: path is set via current_dir(), pass as bare arg.
                let mut args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                args.push(path_str);
                (program.to_string(), args)
            }
        }
    } else {
        // Empty command — fall back to default terminal detection.
        ("cmd.exe".to_string(), vec![])
    }
}

/// Builds the editor command arguments from a custom command string and a file path.
/// Unlike terminal commands which can use `current_dir()`, editors need the path
/// passed as a proper argument in a way the specific editor understands.
///
/// Returns `(program, args)` where the file path is NOT included — callers
/// construct the final command by appending the path appropriately per-editor.
pub(crate) fn build_editor_args(
    custom_command: &str,
    _path: &std::path::Path,
) -> (String, Vec<String>, bool) {
    // Returns (program, base_args, path_is_bare_arg)
    // path_is_bare_arg = true means append <path> as a bare final argument
    // path_is_bare_arg = false means the path is incorporated into args already
    let parts: Vec<&str> = custom_command.split_whitespace().collect();

    if let Some((program, rest)) = parts.split_first() {
        match program.to_ascii_lowercase().as_str() {
            // VS Code: path appended as bare arg by caller via path_is_bare_arg
            "code" => {
                let args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                (program.to_string(), args, true)
            }
            // JetBrains IDEs: path as bare arg
            "idea" | "idea64" | "idea.exe" | "pycharm" | "pycharm64" | "pycharm.exe"
            | "webstorm" | "webstorm.exe" | "rider" | "rider.exe" | "goland" | "goland.exe"
            | "datagrip" | "datagrip.exe" | "phpstorm" | "phpstorm.exe" | "rubymine"
            | "rubymine.exe" | "clion" | "clion.exe" | "fleet" | "fleet.exe" => {
                let args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                (program.to_string(), args, true)
            }
            // Vim/Neovim: path as bare arg (vim file, nvim file)
            "vim" | "vim.exe" | "vi" | "nvim" | "nvim.exe" | "gvim" | "gvim.exe" => {
                let args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                (program.to_string(), args, true)
            }
            // Emacs: path as bare arg (emacs file) or --directory for folder
            "emacs" | "emacs.exe" | "emacsclient" | "emacsclient.exe" => {
                let args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                (program.to_string(), args, true)
            }
            // Sublime Text: path as bare arg
            "subl" | "sublime" | "sublime_text" | "sublime_text.exe" => {
                let args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                (program.to_string(), args, true)
            }
            // Atom: path as bare arg
            "atom" | "atom.exe" => {
                let args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                (program.to_string(), args, true)
            }
            // Notepad++: path as bare arg
            "notepad++" | "notepad++.exe" => {
                let args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                (program.to_string(), args, true)
            }
            _ => {
                // Unknown editor: treat as bare-arg (most editors accept path as final arg)
                let args = rest.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                (program.to_string(), args, true)
            }
        }
    } else {
        ("code".to_string(), vec![], true)
    }
}

pub(crate) fn open_terminal(path: &std::path::Path, custom_command: &str) {
    let path = path.to_path_buf();
    let custom_command = custom_command.to_string();
    std::thread::spawn(move || {
        if !custom_command.is_empty() {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                const DETACHED_PROCESS: u32 = 0x00000008;
                const CREATE_NEW_CONSOLE: u32 = 0x00000010;
                const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;

                let (program, args) = build_terminal_args(&custom_command, &path);
                let mut cmd = std::process::Command::new(&program);
                cmd.args(&args).current_dir(&path);

                if is_console_terminal(&program) {
                    cmd.creation_flags(CREATE_NEW_CONSOLE | CREATE_NEW_PROCESS_GROUP);
                } else {
                    cmd.stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
                }

                if let Err(e) = cmd.spawn() {
                    eprintln!(
                        "[rgitui] Failed to open terminal '{}' with args {:?} in '{}': {}",
                        program,
                        args,
                        path.display(),
                        e
                    );
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                if !path.is_dir() {
                    eprintln!(
                        "[rgitui] Cannot open terminal: directory '{}' does not exist",
                        path.display()
                    );
                    return;
                }
                let parts: Vec<&str> = custom_command.split_whitespace().collect();
                if let Some((program, args)) = parts.split_first() {
                    if let Err(e) = std::process::Command::new(program)
                        .args(args)
                        .current_dir(&path)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                    {
                        eprintln!(
                            "[rgitui] Failed to open terminal '{}' in '{}': {}",
                            program,
                            path.display(),
                            e
                        );
                    }
                }
            }
        } else {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                const DETACHED_PROCESS: u32 = 0x00000008;
                const CREATE_NEW_CONSOLE: u32 = 0x00000010;
                const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;

                let result = std::process::Command::new("wt.exe")
                    .arg("-d")
                    .arg(&path)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
                    .spawn();

                if let Err(wt_err) = result {
                    eprintln!(
                        "[rgitui] Failed to open Windows Terminal in '{}': {} — trying cmd.exe",
                        path.display(),
                        wt_err
                    );
                    let fallback = std::process::Command::new("cmd.exe")
                        .args(["/K", "cd", "/d", &path.to_string_lossy()])
                        .creation_flags(CREATE_NEW_CONSOLE | CREATE_NEW_PROCESS_GROUP)
                        .spawn();

                    if let Err(cmd_err) = fallback {
                        eprintln!(
                            "[rgitui] Failed to open cmd.exe in '{}': {}",
                            path.display(),
                            cmd_err
                        );
                    }
                }
            }
            #[cfg(target_os = "macos")]
            {
                if let Err(e) = std::process::Command::new("open")
                    .arg("-a")
                    .arg("Terminal")
                    .arg(&path)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    eprintln!(
                        "[rgitui] Failed to open Terminal.app in '{}': {}",
                        path.display(),
                        e
                    );
                }
            }
            #[cfg(target_os = "linux")]
            {
                if !path.is_dir() {
                    eprintln!(
                        "[rgitui] Cannot open terminal: directory '{}' does not exist",
                        path.display()
                    );
                    return;
                }
                // Try terminals in preference order. $TERMINAL env, then common
                // emulators. x-terminal-emulator is Debian-specific and missing
                // on NixOS and other distros.
                let candidates: Vec<String> = std::env::var("TERMINAL")
                    .into_iter()
                    .chain(
                        [
                            "kitty",
                            "alacritty",
                            "wezterm",
                            "foot",
                            "gnome-terminal",
                            "konsole",
                            "xfce4-terminal",
                            "x-terminal-emulator",
                            "xterm",
                        ]
                        .into_iter()
                        .map(String::from),
                    )
                    .collect();
                let mut launched = false;
                for term in &candidates {
                    let result = std::process::Command::new(term)
                        .current_dir(&path)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn();
                    if result.is_ok() {
                        launched = true;
                        break;
                    }
                }
                if !launched {
                    eprintln!(
                        "[rgitui] Failed to open terminal emulator in '{}': none of {:?} found",
                        path.display(),
                        candidates
                    );
                }
            }
        }
    });
}

pub(crate) fn open_editor(path: &std::path::Path, custom_command: &str) {
    let path = path.to_path_buf();
    let custom_command = custom_command.to_string();
    std::thread::spawn(move || {
        if !custom_command.is_empty() {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x08000000;

                let (program, base_args, path_is_bare_arg) =
                    build_editor_args(&custom_command, &path);
                let mut cmd = std::process::Command::new(&program);
                cmd.args(&base_args).creation_flags(CREATE_NO_WINDOW);
                if path_is_bare_arg {
                    cmd.arg(&path);
                }
                if let Err(e) = cmd.spawn() {
                    eprintln!(
                        "[rgitui] Failed to open editor '{}' for '{}': {}",
                        program,
                        path.display(),
                        e
                    );
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                let (program, base_args, path_is_bare_arg) =
                    build_editor_args(&custom_command, &path);
                if !program.is_empty() {
                    let cwd = path.parent().unwrap_or(&path);
                    let mut cmd = std::process::Command::new(&program);
                    cmd.args(&base_args).current_dir(cwd);
                    if path_is_bare_arg {
                        cmd.arg(&path);
                    }
                    if let Err(e) = cmd.spawn() {
                        eprintln!(
                            "[rgitui] Failed to open editor '{}' in '{}': {}",
                            program,
                            cwd.display(),
                            e
                        );
                    }
                }
            }
        } else {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x08000000;

                if let Err(e) = std::process::Command::new("code")
                    .arg(&path)
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                {
                    eprintln!(
                        "[rgitui] Failed to open VS Code in '{}': {}",
                        path.display(),
                        e
                    );
                }
            }
            #[cfg(target_os = "macos")]
            {
                if let Err(e) = std::process::Command::new("code")
                    .arg(&path)
                    .spawn()
                    .or_else(|_| {
                        std::process::Command::new("open")
                            .arg("-a")
                            .arg("TextEdit")
                            .arg(&path)
                            .spawn()
                    })
                {
                    eprintln!(
                        "[rgitui] Failed to open editor in '{}': {}",
                        path.display(),
                        e
                    );
                }
            }
            #[cfg(target_os = "linux")]
            {
                if let Err(e) = std::process::Command::new("code")
                    .arg(&path)
                    .spawn()
                    .or_else(|_| std::process::Command::new("xdg-open").arg(&path).spawn())
                {
                    eprintln!(
                        "[rgitui] Failed to open editor in '{}': {}",
                        path.display(),
                        e
                    );
                }
            }
        }
    });
}

#[cfg(target_os = "windows")]
#[cfg(test)]
mod terminal_args_tests {
    use super::*;

    fn winpath(s: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(s)
    }

    #[test]
    fn cmd_custom_command_uses_cd_args() {
        let path = winpath("C:\\Projects\\myrepo");
        let (program, args) = build_terminal_args("cmd", &path);
        assert_eq!(program, "cmd");
        assert_eq!(args, &["/K", "cd", "/d", "C:\\Projects\\myrepo"]);
    }

    #[test]
    fn cmd_with_uppercase_variant() {
        let path = winpath("D:\\Work");
        let (program, args) = build_terminal_args("CMD", &path);
        assert_eq!(program, "CMD");
        assert_eq!(args, &["/K", "cd", "/d", "D:\\Work"]);
    }

    #[test]
    fn powershell_custom_command_uses_noexit_cd() {
        let path = winpath("C:\\Repos\\app");
        let (program, args) = build_terminal_args("powershell", &path);
        assert_eq!(program, "powershell");
        assert_eq!(args, &["-NoExit", "-Command", "cd 'C:\\Repos\\app'"]);
    }

    #[test]
    fn pwsh_short_name() {
        let path = winpath("C:\\test");
        let (program, args) = build_terminal_args("pwsh", &path);
        assert_eq!(program, "pwsh");
        assert!(args.starts_with(&["-NoExit".to_string(), "-Command".to_string()]));
    }

    #[test]
    fn wt_custom_command_uses_dash_d() {
        let path = winpath("E:\\Code\\rgitui");
        let (program, args) = build_terminal_args("wt", &path);
        assert_eq!(program, "wt");
        assert_eq!(args, &["-d", "E:\\Code\\rgitui"]);
    }

    #[test]
    fn wt_with_extra_flags() {
        let path = winpath("C:\\test");
        let (program, args) = build_terminal_args("wt --title MyTitle", &path);
        assert_eq!(program, "wt");
        assert_eq!(args, &["--title", "MyTitle", "-d", "C:\\test"]);
    }

    #[test]
    fn alacritty_uses_working_directory() {
        let path = winpath("C:\\AlacrittyTest");
        let (program, args) = build_terminal_args("alacritty", &path);
        assert_eq!(program, "alacritty");
        assert_eq!(args, &["--working-directory", "C:\\AlacrittyTest"]);
    }

    #[test]
    fn alacritty_with_profile_flag() {
        let path = winpath("C:\\test");
        let (program, args) = build_terminal_args("alacritty -o AlwaysUsePipeFrontend=true", &path);
        assert_eq!(program, "alacritty");
        assert_eq!(
            args,
            &[
                "-o",
                "AlwaysUsePipeFrontend=true",
                "--working-directory",
                "C:\\test"
            ]
        );
    }

    #[test]
    fn wezterm_uses_cwd() {
        let path = winpath("C:\\WeztermTest");
        let (program, args) = build_terminal_args("wezterm", &path);
        assert_eq!(program, "wezterm");
        assert_eq!(args, &["--cwd", "C:\\WeztermTest"]);
    }

    #[test]
    fn kitty_uses_directory() {
        let path = winpath("C:\\KittyTest");
        let (program, args) = build_terminal_args("kitty", &path);
        assert_eq!(program, "kitty");
        assert_eq!(args, &["--directory", "C:\\KittyTest"]);
    }

    #[test]
    fn unknown_terminal_appends_path_as_bare_arg() {
        let path = winpath("C:\\UnknownTerminal");
        let (program, args) = build_terminal_args("mystic_term", &path);
        assert_eq!(program, "mystic_term");
        assert_eq!(args, &["C:\\UnknownTerminal"]);
    }

    #[test]
    fn unknown_terminal_with_flags() {
        let path = winpath("C:\\test");
        let (program, args) = build_terminal_args("custom --flag value", &path);
        assert_eq!(program, "custom");
        assert_eq!(args, &["--flag", "value", "C:\\test"]);
    }

    #[test]
    fn path_with_single_quotes_escaped_in_powershell() {
        let path = winpath("C:\\O'Reilly\\Test");
        let (program, args) = build_terminal_args("powershell", &path);
        assert_eq!(program, "powershell");
        // Single quotes in path should be doubled: ' becomes ''
        assert!(args[2].contains("''"));
    }

    #[test]
    fn empty_command_returns_fallback() {
        let path = winpath("C:\\test");
        let (program, args) = build_terminal_args("", &path);
        assert_eq!(program, "cmd.exe");
        assert!(args.is_empty());
    }

    #[test]
    fn cmd_exe_explicit() {
        let path = winpath("C:\\test");
        let (program, args) = build_terminal_args("cmd.exe", &path);
        assert_eq!(program, "cmd.exe");
        assert_eq!(args, &["/K", "cd", "/d", "C:\\test"]);
    }

    // ─── build_editor_args tests ───────────────────────────────────────────────

    #[test]
    fn vscode_editor_appends_path_as_bare_arg() {
        let path = winpath("C:\\Projects\\myrepo");
        let (program, args, path_is_bare) = build_editor_args("code", &path);
        assert_eq!(program, "code");
        assert!(args.is_empty());
        assert!(path_is_bare);
    }

    #[test]
    fn vscode_editor_with_wait_flag() {
        let path = winpath("C:\\Projects\\myrepo");
        let (program, args, path_is_bare) = build_editor_args("code --wait", &path);
        assert_eq!(program, "code");
        assert_eq!(args, &["--wait"]);
        assert!(path_is_bare);
    }

    #[test]
    fn vscode_editor_unknown_flags_passed_through() {
        let path = winpath("C:\\test");
        let (program, args, path_is_bare) =
            build_editor_args("code --disable-extensions --new-window", &path);
        assert_eq!(program, "code");
        assert_eq!(args, &["--disable-extensions", "--new-window"]);
        assert!(path_is_bare);
    }

    #[test]
    fn jetbrains_idea_appends_path() {
        let path = winpath("C:\\Projects\\myrepo");
        let (program, args, path_is_bare) = build_editor_args("idea", &path);
        assert_eq!(program, "idea");
        assert!(args.is_empty());
        assert!(path_is_bare);
    }

    #[test]
    fn jetbrains_pycharm_with_project_flag() {
        let path = winpath("C:\\Projects\\myrepo");
        let (program, args, path_is_bare) = build_editor_args("pycharm --new-project", &path);
        assert_eq!(program, "pycharm");
        assert_eq!(args, &["--new-project"]);
        assert!(path_is_bare);
    }

    #[test]
    fn vim_editor_appends_path() {
        let path = winpath("C:\\test\\file.rs");
        let (program, args, path_is_bare) = build_editor_args("vim", &path);
        assert_eq!(program, "vim");
        assert!(args.is_empty());
        assert!(path_is_bare);
    }

    #[test]
    fn neovim_editor_appends_path() {
        let path = winpath("C:\\test\\file.txt");
        let (program, args, path_is_bare) = build_editor_args("nvim", &path);
        assert_eq!(program, "nvim");
        assert!(args.is_empty());
        assert!(path_is_bare);
    }

    #[test]
    fn sublime_editor_appends_path() {
        let path = winpath("C:\\test\\file.txt");
        let (program, args, path_is_bare) = build_editor_args("subl", &path);
        assert_eq!(program, "subl");
        assert!(args.is_empty());
        assert!(path_is_bare);
    }

    #[test]
    fn unknown_editor_appends_path_as_bare_arg() {
        let path = winpath("C:\\test\\file.txt");
        let (program, args, path_is_bare) = build_editor_args("fancy_editor", &path);
        assert_eq!(program, "fancy_editor");
        assert!(args.is_empty());
        assert!(path_is_bare);
    }

    #[test]
    fn unknown_editor_with_flags() {
        let path = winpath("C:\\test");
        let (program, args, path_is_bare) = build_editor_args("custom --flag value", &path);
        assert_eq!(program, "custom");
        assert_eq!(args, &["--flag", "value"]);
        assert!(path_is_bare);
    }

    #[test]
    fn empty_editor_returns_code_fallback() {
        let path = winpath("C:\\test");
        let (program, args, path_is_bare) = build_editor_args("", &path);
        assert_eq!(program, "code");
        assert!(args.is_empty());
        assert!(path_is_bare);
    }
}

// Cross-platform tests for build_terminal_args (runs on all platforms).
// On non-Windows, the known-terminal match arms are not available, so all
// custom commands fall through to the "append path as bare arg" behavior.
// This verifies that non-Windows platforms get a predictable, testable interface.
#[cfg(not(target_os = "windows"))]
#[cfg(test)]
mod terminal_args_cross_platform_tests {
    use super::*;

    fn path(s: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(s)
    }

    #[test]
    fn unknown_terminal_appends_path_as_bare_arg_on_linux() {
        // On Linux, all terminals go through the unknown-terminal path since
        // the Windows-specific match arms (wt, cmd, etc.) are cfg-gated out.
        let path = path("/home/user/repo");
        let (program, args) = build_terminal_args("gnome-terminal", &path);
        assert_eq!(program, "gnome-terminal");
        assert_eq!(args, &["/home/user/repo"]);
    }

    #[test]
    fn unknown_terminal_with_flags_appends_path() {
        let path = path("/home/user/repo");
        let (program, args) = build_terminal_args("konsole --workdir", &path);
        assert_eq!(program, "konsole");
        assert_eq!(args, &["--workdir", "/home/user/repo"]);
    }

    #[test]
    fn empty_command_returns_fallback_on_linux() {
        let path = path("/home/user/repo");
        let (program, args) = build_terminal_args("", &path);
        assert_eq!(program, "cmd.exe"); // fallback program (platform-neutral fallback)
        assert!(args.is_empty());
    }

    #[test]
    fn xterm_explicit_command() {
        let path = path("/tmp/test");
        let (program, args) = build_terminal_args("xterm", &path);
        assert_eq!(program, "xterm");
        assert_eq!(args, &["/tmp/test"]);
    }

    #[test]
    fn kitty_on_linux_appends_directory_flag() {
        // Kitty is only cfg-gated on Windows; on Linux it's treated as unknown.
        // This tests that Linux gets consistent unknown-terminal behavior.
        let path = path("/home/user/kitty-test");
        let (program, args) = build_terminal_args("kitty", &path);
        assert_eq!(program, "kitty");
        assert_eq!(args, &["/home/user/kitty-test"]);
    }

    /// The default must reproduce GPUI's 16px rem exactly, so wiring the
    /// setting up does not resize the interface for anyone who never changed it.
    #[test]
    fn default_font_size_keeps_the_baseline_rem_size() {
        assert_eq!(
            Workspace::rem_size_for_font_size(super::DEFAULT_UI_FONT_SIZE),
            gpui::px(16.0)
        );
    }

    #[test]
    fn rem_size_scales_with_font_size() {
        let small = Workspace::rem_size_for_font_size(10);
        let default = Workspace::rem_size_for_font_size(14);
        let large = Workspace::rem_size_for_font_size(20);
        assert!(small < default && default < large);
        // Body text renders at rems(0.875), which must land on the configured
        // size in pixels — that is what the setting's label promises.
        assert!((f32::from(large) * 0.875 - 20.0).abs() < 0.001);
    }

    #[test]
    fn rem_size_clamps_out_of_range_settings() {
        assert_eq!(
            Workspace::rem_size_for_font_size(0),
            Workspace::rem_size_for_font_size(super::MIN_UI_FONT_SIZE)
        );
        assert_eq!(
            Workspace::rem_size_for_font_size(9_999),
            Workspace::rem_size_for_font_size(super::MAX_UI_FONT_SIZE)
        );
    }
}

#[cfg(test)]
mod in_progress_banner_tests {
    use super::*;
    use rgitui_git::RepoState;

    #[test]
    fn a_bisect_is_never_told_about_conflicts_or_continuing() {
        let text = in_progress_detail(RepoState::Bisect, 0).to_string();
        assert!(!text.contains("conflict"), "{text}");
        assert!(!text.to_lowercase().contains("continue"), "{text}");
        assert!(text.contains("good") && text.contains("bad"), "{text}");
        assert_eq!(
            InProgressTone::of(RepoState::Bisect, 3),
            InProgressTone::Bisecting
        );
    }

    #[test]
    fn conflicts_name_the_operation_they_block() {
        let text = in_progress_detail(RepoState::CherryPick, 2).to_string();
        assert!(text.contains("2 files"), "{text}");
        assert!(text.contains("cherry-pick"), "{text}");
        let one = in_progress_detail(RepoState::Merge, 1).to_string();
        assert!(one.contains("1 file "), "{one}");
    }

    #[test]
    fn each_resolved_state_says_what_continuing_does() {
        assert!(in_progress_detail(RepoState::Merge, 0).contains("merge"));
        assert!(in_progress_detail(RepoState::RevertSequence, 0).contains("revert"));
        assert!(in_progress_detail(RepoState::CherryPick, 0).contains("cherry-pick"));
        assert!(in_progress_detail(RepoState::RebaseInteractive, 0).contains("commits"));
        assert!(in_progress_detail(RepoState::ApplyMailbox, 0).contains("patches"));
    }
}

#[cfg(test)]
mod side_panel_width_tests {
    use super::*;

    use crate::workspace::MIN_SIDEBAR_WIDTH;

    #[test]
    fn a_wide_window_keeps_the_widths_the_user_set() {
        assert_eq!(
            fit_side_panels(1800.0, Some(276.0), Some(352.0)),
            (Some(276.0), Some(352.0))
        );
    }

    #[test]
    fn a_narrow_window_shrinks_both_panels_but_not_below_their_minimums() {
        let (sidebar, detail) = fit_side_panels(1040.0, Some(276.0), Some(352.0));
        let (sidebar, detail) = (sidebar.unwrap(), detail.unwrap());
        assert!((sidebar + detail + MIN_CENTER_WIDTH - 1040.0).abs() < 0.01);
        assert!(sidebar >= MIN_SIDEBAR_WIDTH && detail >= MIN_DETAIL_PANEL_WIDTH);
        assert!(sidebar < 276.0 && detail < 352.0);
    }

    /// The narrow capture showed the sidebar squeezed below its own minimum,
    /// its counts clipped. Below the width both minimums need, the sidebar
    /// goes instead.
    #[test]
    fn a_window_too_narrow_for_both_collapses_the_sidebar() {
        let width = MIN_CENTER_WIDTH + MIN_SIDEBAR_WIDTH + MIN_DETAIL_PANEL_WIDTH - 10.0;
        let (sidebar, detail) = fit_side_panels(width, Some(276.0), Some(352.0));
        assert_eq!(sidebar, None);
        // The right column has the room the sidebar gave up.
        assert_eq!(detail, Some(352.0));
    }

    #[test]
    fn a_window_too_narrow_for_either_shows_only_the_center() {
        assert_eq!(
            fit_side_panels(500.0, Some(276.0), Some(352.0)),
            (None, None)
        );
    }

    #[test]
    fn a_hidden_panel_gives_its_room_to_the_other() {
        assert_eq!(
            fit_side_panels(1040.0, None, Some(352.0)),
            (None, Some(352.0))
        );
    }

    #[test]
    fn a_panel_takes_at_most_its_share_of_a_wide_window() {
        let (sidebar, _) = fit_side_panels(3000.0, Some(2000.0), None);
        assert_eq!(sidebar, Some(3000.0 * MAX_SIDE_PANEL_SHARE));
    }

    #[test]
    fn an_unmeasured_area_leaves_the_widths_alone() {
        assert_eq!(
            fit_side_panels(0.0, Some(276.0), Some(352.0)),
            (Some(276.0), Some(352.0))
        );
    }

    #[test]
    fn dragging_is_limited_by_the_share_and_the_other_panel() {
        // A wide monitor allows far more than the old 600px cap.
        assert_eq!(clamp_side_panel_width(1200.0, 200.0, 3440.0, 352.0), 1200.0);
        // But never so much that the center drops below its minimum.
        assert_eq!(
            clamp_side_panel_width(900.0, 200.0, 1400.0, 352.0),
            1400.0 - MIN_CENTER_WIDTH - 352.0
        );
        assert_eq!(clamp_side_panel_width(10.0, 200.0, 1400.0, 352.0), 200.0);
        assert_eq!(clamp_side_panel_width(900.0, 200.0, 0.0, 352.0), 900.0);
    }
}

#[cfg(test)]
mod diff_viewer_height_tests {
    use super::*;

    /// The old fixed 600px ceiling left most of a tall window to the graph.
    #[test]
    fn a_tall_column_lets_the_diff_viewer_past_the_old_ceiling() {
        assert_eq!(clamp_diff_viewer_height(900.0, 1_400.0), 900.0);
    }

    #[test]
    fn the_graph_keeps_its_minimum_height() {
        assert_eq!(
            clamp_diff_viewer_height(5_000.0, 1_000.0),
            1_000.0 - MIN_GRAPH_HEIGHT
        );
    }

    /// A column too short for both minimums keeps the diff viewer's, and the
    /// clamp range never inverts (which would panic).
    #[test]
    fn a_short_column_keeps_the_diff_viewer_minimum() {
        assert_eq!(
            clamp_diff_viewer_height(345.0, 150.0),
            MIN_DIFF_VIEWER_HEIGHT
        );
    }

    #[test]
    fn heights_below_the_minimum_are_raised() {
        assert_eq!(
            clamp_diff_viewer_height(10.0, 1_000.0),
            MIN_DIFF_VIEWER_HEIGHT
        );
    }

    /// Before the first frame has measured the column there is nothing to cap
    /// against, so a saved height has to survive untouched.
    #[test]
    fn an_unmeasured_column_only_applies_the_minimum() {
        assert_eq!(clamp_diff_viewer_height(900.0, 0.0), 900.0);
        assert_eq!(clamp_diff_viewer_height(10.0, 0.0), MIN_DIFF_VIEWER_HEIGHT);
    }
}

#[cfg(test)]
mod head_display_name_tests {
    use super::*;

    #[test]
    fn a_branch_is_named() {
        let oid = git2::Oid::from_str("1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d").unwrap();
        assert_eq!(head_display_name(Some("main"), Some(oid)), "main");
    }

    #[test]
    fn a_detached_head_is_named_by_its_commit() {
        let oid = git2::Oid::from_str("1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d").unwrap();
        assert_eq!(head_display_name(None, Some(oid)), "1a2b3c4");
    }

    #[test]
    fn a_branch_without_commits_is_named() {
        assert_eq!(head_display_name(Some("main"), None), "main");
    }

    #[test]
    fn nothing_known_says_nothing() {
        assert_eq!(head_display_name(None, None), "");
    }
}

// The main panels are embedded as cached views: gpui reuses a panel's last
// layout and paint until that panel is notified, so a hover or selection in one
// panel no longer re-renders, re-lays-out and re-paints every other. Without
// it, every frame rebuilt the whole window and taffy's layout pass alone was
// around a third of the main thread's frame time.
//
// A cached view is laid out from the style given here rather than measured
// from its contents, so each one sits in a container that already decides its
// size. Panels must `cx.notify()` whenever what they render changes, which
// gpui then propagates; globals they read are covered by
// `Workspace::_appearance_subscriptions`.

/// A panel filling the container the workspace sized for it.
impl Workspace {
    /// Shows `mode` in the right panel, loading what it needs the way its
    /// toggle command does. Choosing the tab that is already showing leaves it
    /// there; only the keyboard toggle goes back to Details.
    fn select_right_panel(&mut self, mode: RightPanelMode, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        if tab.right_panel_mode == mode {
            return;
        }
        let command = match mode {
            RightPanelMode::Details => {
                tab.right_panel_mode = RightPanelMode::Details;
                cx.notify();
                return;
            }
            RightPanelMode::Issues => CommandId::ToggleIssues,
            RightPanelMode::PullRequests => CommandId::TogglePullRequests,
            RightPanelMode::BranchHealth => CommandId::ToggleBranchHealth,
            RightPanelMode::Stashes => CommandId::ToggleStashes,
        };
        self.execute_command(command, cx);
    }

    /// The menu of the repository tab that was right-clicked.
    fn render_tab_menu(&self, cx: &mut Context<Self>) -> Option<gpui::Deferred> {
        let (project, position) = self.overlays.tab_menu?;
        self.tabs
            .iter()
            .find(|tab| tab.project.entity_id() == project)?;
        let entry = |label: SharedString, run: fn(&mut Self, usize, &mut Context<Self>)| {
            let workspace = cx.entity().downgrade();
            ContextMenuItem::new(label).on_click(move |_, _, cx| {
                workspace
                    .update(cx, |this, cx| {
                        this.overlays.tab_menu = None;
                        // Looked up again: a tab may have closed meanwhile.
                        if let Some(index) = this
                            .tabs
                            .iter()
                            .position(|tab| tab.project.entity_id() == project)
                        {
                            run(this, index, cx);
                        }
                        cx.notify();
                    })
                    .ok();
            })
        };
        let menu = ContextMenu::new()
            .item(entry(t!("common.close"), |this, index, cx| {
                this.close_tab(index, cx)
            }))
            .item(
                entry(t!("workspace.tab.close_others"), Self::close_other_tabs)
                    .disabled(self.tabs.len() < 2),
            )
            .separator()
            .item(entry(t!("diff.copy_path.tooltip"), |this, index, cx| {
                let path = this.tabs[index].effective_repo_path(cx);
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.display().to_string()));
                this.show_toast(t!("diff.copy_path.copied"), crate::ToastKind::Success, cx);
            }))
            .item(entry(
                t!("workspace.home.repo.reveal.tooltip"),
                |this, index, cx| open_file_explorer(&this.tabs[index].effective_repo_path(cx)),
            ));
        let workspace = cx.entity().downgrade();
        Some(menu.open_at(position, move |_, cx| {
            workspace
                .update(cx, |this, cx| {
                    this.overlays.tab_menu = None;
                    cx.notify();
                })
                .ok();
        }))
    }

    /// The right panel's tab strip. Every view the panel can show has a tab,
    /// so whichever one is up is always named and one click away from the rest.
    ///
    /// In a column `width` too narrow for every label only the open view keeps
    /// its own; the others are icons, named by their tooltips.
    fn render_right_tab_bar(
        &self,
        current: RightPanelMode,
        width: gpui::Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let labelled = width / window.rem_size() >= RIGHT_TABS_LABELLED_REMS;
        let colors = cx.colors().clone();
        let tabs = [
            (
                "right-tab-details",
                t!("common.details"),
                IconName::Info,
                RightPanelMode::Details,
                CommandId::FocusDetailPanel,
            ),
            (
                "right-tab-issues",
                t!("common.issues"),
                IconName::CheckCircle,
                RightPanelMode::Issues,
                CommandId::ToggleIssues,
            ),
            (
                "right-tab-prs",
                t!("workspace.prs_tab"),
                IconName::GitPullRequest,
                RightPanelMode::PullRequests,
                CommandId::TogglePullRequests,
            ),
            (
                "right-tab-branch-health",
                t!("workspace.branch_health_tab"),
                IconName::GitBranch,
                RightPanelMode::BranchHealth,
                CommandId::ToggleBranchHealth,
            ),
            (
                "right-tab-stashes",
                t!("common.stashes"),
                IconName::Stash,
                RightPanelMode::Stashes,
                CommandId::ToggleStashes,
            ),
        ];

        // A column too narrow even for the icons scrolls the strip sideways
        // rather than dropping or clipping the last ones. No scrollbar: there
        // is only room for one across the tabs themselves.
        let scroll = self.layout.right_tab_scroll.clone();
        div()
            .relative()
            .w_full()
            .h(rgitui_theme::rems_from_px(26.))
            .flex_shrink_0()
            .bg(colors.toolbar_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                div()
                    .id("right-tab-strip")
                    .flex()
                    .flex_row()
                    .h_full()
                    .w_full()
                    .px(px(6.))
                    .gap(px(2.))
                    .overflow_x_scroll()
                    .track_scroll(&scroll)
                    .children(tabs.into_iter().map(|(id, label, icon, mode, command)| {
                        let active = mode == current;
                        let shown = if labelled || active {
                            TabFace::Label(label.clone())
                        } else {
                            TabFace::Icon(icon)
                        };
                        panel_tab(id, shown, active, true, &colors)
                            .flex_shrink_0()
                            .tooltip(keymap::command_tooltip(label, command))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.select_right_panel(mode, cx);
                            }))
                    })),
            )
    }

    /// A tab for a bottom-panel view the strip has no permanent tab for (the
    /// reflog, submodules, search, bisect), shown while that view is up so the
    /// strip says what is showing and offers the way back to the diff.
    fn render_extra_bottom_tab(
        &self,
        mode: BottomPanelMode,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let label = match mode {
            BottomPanelMode::Diff
            | BottomPanelMode::Blame
            | BottomPanelMode::FileHistory
            | BottomPanelMode::Worktrees => return None,
            BottomPanelMode::Reflog => t!("reflog.title"),
            BottomPanelMode::Submodules => t!("submodules.title"),
            BottomPanelMode::GlobalSearch => t!("workspace.bottom.search"),
            BottomPanelMode::Bisect => t!("bisect.title"),
        };
        let colors = cx.colors().clone();
        Some(
            panel_tab("bottom-tab-extra", label, true, true, &colors)
                .gap(px(2.))
                .pr(px(4.))
                .child(
                    // Compact, as a repository tab's close button is: at 16px
                    // the target was smaller than the glyph's own padding.
                    IconButton::new("bottom-tab-extra-close", IconName::X)
                        .size(ButtonSize::Compact)
                        .color(Color::Muted)
                        .tooltip(t!("workspace.bottom.back_to_diff.tooltip"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                                tab.bottom_panel_mode = BottomPanelMode::Diff;
                            }
                            cx.notify();
                        })),
                ),
        )
    }
}

/// A panel whose size a resize handle controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelSize {
    Sidebar,
    DetailPanel,
    DiffViewer,
    CommitPanel,
}

impl Workspace {
    /// Puts a panel back at its default size; what double-clicking its
    /// resize handle does, as in most desktop apps.
    fn reset_panel_size(&mut self, panel: PanelSize, cx: &mut Context<Self>) {
        let defaults = rgitui_settings::LayoutSettings::default();
        match panel {
            PanelSize::Sidebar => self.layout.sidebar_width = defaults.sidebar_width,
            PanelSize::DetailPanel => self.layout.detail_panel_width = defaults.detail_panel_width,
            PanelSize::DiffViewer => {
                self.layout.diff_viewer_height =
                    self.fit_diff_viewer_height(defaults.diff_viewer_height)
            }
            PanelSize::CommitPanel => {
                self.layout.commit_input_height = defaults.commit_input_height
            }
        }
        self.schedule_layout_save(cx);
        cx.notify();
    }
}

/// The narrowest right column, in rems, whose tabs all fit with their labels.
const RIGHT_TABS_LABELLED_REMS: f32 = 20.;

/// What a panel tab shows of its view.
enum TabFace {
    Label(SharedString),
    Icon(IconName),
}

impl From<SharedString> for TabFace {
    fn from(label: SharedString) -> Self {
        Self::Label(label)
    }
}

/// A tab in a panel's header strip: the bottom panel's Diff, History and
/// Blame, and the right panel's Details, Issues and the rest. The active tab is
/// underlined in the accent colour, as the repository tabs are; the underline
/// is always laid out, transparent when inactive, so switching tabs moves
/// nothing.
fn panel_tab(
    id: &'static str,
    face: impl Into<TabFace>,
    active: bool,
    enabled: bool,
    colors: &rgitui_theme::ThemeColors,
) -> gpui::Stateful<gpui::Div> {
    let color = if !enabled {
        Color::Disabled
    } else if active {
        Color::Default
    } else {
        Color::Muted
    };
    let hover_bg = colors.ghost_element_hover;
    let focus_bg = colors.ghost_element_selected;
    div()
        .id(id)
        .h_flex()
        .h_full()
        .px(px(6.))
        .min_w_0()
        .border_b_2()
        .border_color(if active {
            colors.text_accent
        } else {
            colors.border_transparent
        })
        // A tab stop, so Tab reaches the strip and Enter or Space picks the
        // focused tab; the keyboard's place shows as a fill.
        .when(enabled, |el| {
            el.tab_index(0).focus_visible(move |s| s.bg(focus_bg))
        })
        .when(enabled && !active, |el| {
            el.cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(hover_bg))
        })
        .child(match face.into() {
            TabFace::Label(label) => Label::new(label)
                .size(LabelSize::XSmall)
                .color(color)
                .truncate()
                .into_any_element(),
            TabFace::Icon(icon) => Icon::new(icon)
                .size(IconSize::Small)
                .color(color)
                .into_any_element(),
        })
}

/// The 2px accent line across the top of the panel holding keyboard focus.
///
/// Drawn over the panel rather than as a border on it, so focus moving between
/// panels never shifts their contents.
fn focus_rail(color: gpui::Hsla) -> gpui::Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(2.))
        .bg(color)
}

fn fill_container() -> StyleRefinement {
    StyleRefinement::default().size_full()
}

/// A panel taking the rest of a column below a header.
fn fill_rest_of_column() -> StyleRefinement {
    StyleRefinement::default().flex_1().min_h_0().w_full()
}
