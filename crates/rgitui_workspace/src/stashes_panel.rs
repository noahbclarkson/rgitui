//! Stashes Panel — shows all git stash entries with Apply/Pop/Drop/Branch actions.
//!
//! Mirrors the design language of `branch_health_panel.rs` and `prs_panel.rs`.
//! Stash operations delegate to `GitProject` stash methods.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, relative, uniform_list, App, ClickEvent, Context, ElementId, FocusHandle, Render,
    ScrollStrategy, SharedString, UniformListScrollHandle, WeakEntity, Window,
};
use rgitui_git::{GitProject, GitProjectEvent, StashEntry};
use rgitui_i18n::{t, tp};
use rgitui_theme::{rems_from_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, EmptyState, IconButton, IconName, Label, LabelSize, Scrollbar,
    Tooltip,
};

use crate::keymap;
use crate::row_actions::{before_destructive, row_actions};
use crate::sidebar::stash_details;
use crate::workspace::Workspace;
use crate::CommandId;

const ROW_GROUP: &str = "stash-panel-row";

/// The main stashes panel.
pub struct StashesPanel {
    stashes: Arc<Vec<StashEntry>>,
    /// The stash the keys act on.
    selected: Option<git2::Oid>,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    project: WeakEntity<GitProject>,
    workspace: WeakEntity<Workspace>,
}

impl StashesPanel {
    pub fn new(
        cx: &mut Context<Self>,
        project: WeakEntity<GitProject>,
        workspace: WeakEntity<Workspace>,
    ) -> Self {
        let stashes = project
            .upgrade()
            .map(|proj| proj.read(cx).stashes().to_vec())
            .unwrap_or_default();

        if let Some(proj) = project.upgrade() {
            cx.subscribe(&proj, |this, project, event: &GitProjectEvent, cx| {
                if matches!(
                    event,
                    GitProjectEvent::RepositoryChanged
                        | GitProjectEvent::StatusChanged
                        | GitProjectEvent::RefsChanged
                ) {
                    let stashes = project.read(cx).stashes().to_vec();
                    if stashes.as_slice() != this.stashes.as_slice() {
                        this.stashes = Arc::new(stashes);
                        cx.notify();
                    }
                }
            })
            .detach();
        }

        Self {
            stashes: Arc::new(stashes),
            selected: None,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            project,
            workspace,
        }
    }

    /// Refresh the stash list from the project.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(proj) = self.project.upgrade() else {
            return;
        };
        let project = proj.read(cx);
        let stashes = project.stashes().to_vec();
        if stashes.as_slice() != self.stashes.as_slice() {
            self.stashes = Arc::new(stashes);
            cx.notify();
        }
    }

    /// Selects a stash and shows what it holds.
    fn show_stash(&mut self, stash: &StashEntry, cx: &mut Context<Self>) {
        self.selected = Some(stash.oid);
        cx.notify();
        let oid = stash.oid;
        if let Some(sidebar) = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).active_sidebar())
        {
            sidebar.update(cx, |sidebar, cx| sidebar.select_stash(oid, cx));
        }
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = self.stashes.get(index).map(|stash| stash.oid);
        self.scroll_handle
            .scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn dispatch_command(&mut self, cmd: CommandId, _: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.stashes.len().checked_sub(1) else {
            cx.propagate();
            return;
        };
        let selected = self
            .selected
            .and_then(|oid| self.stashes.iter().position(|stash| stash.oid == oid));
        match cmd {
            CommandId::SelectNext => self.select(selected.map_or(0, |i| (i + 1).min(last)), cx),
            CommandId::SelectPrev => {
                self.select(selected.map_or(last, |i| i.saturating_sub(1)), cx)
            }
            CommandId::SelectFirst => self.select(0, cx),
            CommandId::SelectLast => self.select(last, cx),
            CommandId::Confirm => {
                if let Some(stash) = selected.and_then(|i| self.stashes.get(i)).cloned() {
                    self.show_stash(&stash, cx);
                }
            }
            _ => cx.propagate(),
        }
    }

    /// Which checkout a stash should be applied into.
    ///
    /// Stashes live in the repository, shared by every worktree, but applying
    /// one writes files — so it has to write them where the user is looking.
    /// Falling back to the project's own path keeps a detached panel working.
    fn target_worktree(&self, cx: &App) -> PathBuf {
        self.workspace
            .upgrade()
            .map(|ws| ws.read(cx).effective_worktree_path(cx))
            .or_else(|| {
                self.project
                    .upgrade()
                    .map(|proj| proj.read(cx).repo_path().to_path_buf())
            })
            .unwrap_or_default()
    }

    fn apply_stash(&self, stash: &StashEntry, cx: &mut Context<Self>) {
        let Some(proj) = self.project.upgrade() else {
            return;
        };
        let worktree_path = self.target_worktree(cx);
        proj.update(cx, |proj, cx| {
            proj.stash_apply_at(stash.oid, &worktree_path, cx).detach();
        });
    }

    fn pop_stash(&self, stash: &StashEntry, cx: &mut Context<Self>) {
        let Some(proj) = self.project.upgrade() else {
            return;
        };
        let worktree_path = self.target_worktree(cx);
        proj.update(cx, |proj, cx| {
            // `pop` removes the entry from a list every worktree shares, so
            // applying it to the wrong one loses it for all of them.
            proj.stash_pop_at(stash.oid, &worktree_path, cx).detach();
        });
    }

    fn drop_stash(&self, stash: &StashEntry, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.upgrade() else {
            return;
        };
        ws.update(cx, |ws, cx| {
            ws.dialogs.confirm_dialog.update(cx, |cd, cx| {
                cd.show_visible(crate::ConfirmAction::drop_stash(stash), cx);
            });
        });
    }

    /// Open the branch-from-stash dialog for the given stash entry.
    fn branch_stash(&self, stash: &StashEntry, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.upgrade() else {
            return;
        };
        ws.update(cx, |ws, cx| {
            let taken = ws.local_branch_names(cx);
            ws.dialogs.stash_branch_dialog.update(cx, |d, cx| {
                d.show_visible(stash.clone(), taken, cx);
            });
        });
    }
}

impl gpui::Focusable for StashesPanel {
    fn focus_handle(&self, _: &gpui::App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for StashesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();

        let panel_bg = colors.panel_background;
        let stashes = self.stashes.clone();

        let empty = stashes.is_empty();

        div()
            .id("stashes-panel")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "StashesPanel List",
                    &["Menu"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(panel_bg)
            .child(self.render_toolbar(cx, empty))
            .child({
                if empty {
                    self.render_empty_state()
                } else {
                    self.render_stash_list(stashes, cx)
                }
            })
            .children((!empty).then(|| {
                Scrollbar::vertical("stashes-scrollbar", self.scroll_handle.clone()).overlay()
            }))
            .into_any_element()
    }
}

impl StashesPanel {
    /// The strip above the list. The tab above it already says "Stashes", so
    /// the strip carries only the count and the refresh.
    fn render_toolbar(&self, cx: &mut Context<Self>, empty: bool) -> gpui::AnyElement {
        let colors = cx.colors();

        div()
            .id("stashes-toolbar")
            .h_flex()
            .w_full()
            .h(rems_from_px(32.))
            .pl_3()
            .pr_1p5()
            .gap_1()
            .flex_shrink_0()
            .border_b_1()
            .border_color(colors.border_variant)
            .when(!empty, |el| {
                el.child(
                    Label::new(tp!("status_bar.stashes", self.stashes.len()))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .child(div().flex_1())
            .child(
                IconButton::new("stashes-refresh", IconName::Refresh)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip(t!("stashes.refresh.tooltip"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.refresh(cx);
                    })),
            )
            .into_any_element()
    }

    fn render_empty_state(&self) -> gpui::AnyElement {
        div()
            .flex_1()
            .p_4()
            .child(EmptyState::new(t!("common.no_stashes")).description(t!("stashes.empty_hint")))
            .into_any_element()
    }

    fn render_stash_list(
        &self,
        stashes: Arc<Vec<StashEntry>>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = cx.colors();
        let hover_bg = colors.ghost_element_hover;
        let selected_bg = colors.ghost_element_selected;
        let panel_bg = colors.panel_background;
        let selected = self.selected;
        let weak = cx.weak_entity();

        uniform_list(
            "stashes-list",
            stashes.len(),
            move |range: std::ops::Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|i| {
                        let stash = &stashes[i];
                        let name: SharedString = stash.name().into();
                        let selected = selected == Some(stash.oid);

                        type Run = fn(&StashesPanel, &StashEntry, &mut Context<StashesPanel>);
                        let run = |run: Run| {
                            let w = weak.clone();
                            let stash = stash.clone();
                            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                cx.stop_propagation();
                                w.update(cx, |this, cx| run(this, &stash, cx)).ok();
                            }
                        };
                        let button = |id: &'static str, label: SharedString, tooltip, action| {
                            Button::new(ElementId::NamedInteger(id.into(), i as u64), label)
                                .size(ButtonSize::Compact)
                                .style(ButtonStyle::Subtle)
                                .tooltip(tooltip)
                                .on_click(run(action))
                                .into_any_element()
                        };
                        let icon =
                            |id: &'static str, icon, color, tooltip: SharedString, action| {
                                IconButton::new(ElementId::NamedInteger(id.into(), i as u64), icon)
                                    .size(ButtonSize::Compact)
                                    .color(color)
                                    .tooltip(tooltip)
                                    .on_click(run(action))
                                    .into_any_element()
                            };
                        // The same actions and order as the sidebar's stash
                        // rows.
                        let actions = [
                            button(
                                "apply-stash",
                                t!("stashes.apply"),
                                t!("stashes.apply_keep.tooltip"),
                                StashesPanel::apply_stash as Run,
                            ),
                            button(
                                "pop-stash",
                                t!("stashes.pop"),
                                t!("stashes.pop_remove.tooltip"),
                                StashesPanel::pop_stash,
                            ),
                            icon(
                                "branch-stash",
                                IconName::GitBranch,
                                Color::Muted,
                                t!("common.stash_branch.tooltip"),
                                StashesPanel::branch_stash as Run,
                            ),
                            before_destructive(),
                            icon(
                                "drop-stash",
                                IconName::Trash,
                                Color::Deleted,
                                t!("common.drop_stash.tooltip"),
                                StashesPanel::drop_stash,
                            ),
                        ];

                        let w_click = weak.clone();
                        let click_stash = stash.clone();
                        div()
                            .id(ElementId::NamedInteger("stash-item".into(), i as u64))
                            .group(ROW_GROUP)
                            .relative()
                            .h_flex()
                            .w_full()
                            .h(rems_from_px(48.))
                            .px_3()
                            .cursor_pointer()
                            .map(|el| {
                                if selected {
                                    el.bg(selected_bg)
                                } else {
                                    el.hover(move |s| s.bg(hover_bg))
                                }
                            })
                            .tooltip(Tooltip::text(name.clone()))
                            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                w_click
                                    .update(cx, |this, cx| {
                                        this.focus_handle.focus(window, cx);
                                        this.show_stash(&click_stash, cx);
                                    })
                                    .ok();
                            })
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .line_height(relative(1.4))
                                    .child(Label::new(name).size(LabelSize::Small).truncate())
                                    .child(
                                        Label::new(stash_details(stash))
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted)
                                            .truncate(),
                                    ),
                            )
                            .child(row_actions(
                                ROW_GROUP,
                                panel_bg,
                                if selected { selected_bg } else { hover_bg },
                                actions,
                            ))
                            .into_any_element()
                    })
                    .collect()
            },
        )
        .flex_1()
        .size_full()
        .with_sizing_behavior(gpui::ListSizingBehavior::Auto)
        .track_scroll(&self.scroll_handle)
        .into_any_element()
    }
}

/// The stashes panel's share of the heap census.
#[cfg(feature = "perf")]
impl StashesPanel {
    /// Records the stash list this panel copied out of the project.
    pub(crate) fn census(&self, census: &mut rgitui_perf::Census) -> usize {
        census.enter("stashes", &self.stashes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stash_entry_clone_equal() {
        let entry = StashEntry {
            index: 0,
            message: "WIP on main: abc1234".into(),
            oid: git2::Oid::ZERO_SHA1,
            time: None,
        };
        let clone = entry.clone();
        assert_eq!(entry, clone);
    }

    #[test]
    fn stash_entry_index_different() {
        let e0 = StashEntry {
            index: 0,
            message: "stash 0".into(),
            oid: git2::Oid::ZERO_SHA1,
            time: None,
        };
        let e1 = StashEntry {
            index: 1,
            message: "stash 0".into(),
            oid: git2::Oid::ZERO_SHA1,
            time: None,
        };
        assert_ne!(e0.index, e1.index);
        assert_ne!(e0, e1);
    }

    #[test]
    fn stash_entry_message_different() {
        let e0 = StashEntry {
            index: 0,
            message: "WIP on main".into(),
            oid: git2::Oid::ZERO_SHA1,
            time: None,
        };
        let e1 = StashEntry {
            index: 0,
            message: "WIP on feature".into(),
            oid: git2::Oid::ZERO_SHA1,
            time: None,
        };
        assert_ne!(e0.message, e1.message);
        assert_ne!(e0, e1);
    }

    #[test]
    fn stash_entry_oid_different() {
        let e0 = StashEntry {
            index: 0,
            message: "stash 0".into(),
            oid: git2::Oid::ZERO_SHA1,
            time: None,
        };
        let e1 = StashEntry {
            index: 0,
            message: "stash 0".into(),
            oid: git2::Oid::from_str("a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2").unwrap(),
            time: None,
        };
        assert_ne!(e0.oid, e1.oid);
        assert_ne!(e0, e1);
    }

    #[test]
    fn stash_entry_debug() {
        let entry = StashEntry {
            index: 3,
            message: "test".into(),
            oid: git2::Oid::ZERO_SHA1,
            time: None,
        };
        let debug = format!("{:?}", entry);
        assert!(debug.contains("3"));
        assert!(debug.contains("test"));
    }
}
