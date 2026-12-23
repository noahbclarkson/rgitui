//! Stashes Panel — shows all git stash entries with Apply/Pop/Drop/Branch actions.
//!
//! Mirrors the design language of `branch_health_panel.rs` and `prs_panel.rs`.
//! Stash operations delegate to `GitProject` stash methods.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, uniform_list, App, ClickEvent, Context, ElementId, FocusHandle, Render, SharedString,
    UniformListScrollHandle, WeakEntity, Window,
};
use rgitui_git::{GitProject, GitProjectEvent, StashEntry};
use rgitui_i18n::{t, tp};
use rgitui_theme::{rems_from_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{ButtonSize, EmptyState, IconButton, IconName, Label, LabelSize, Scrollbar};

use crate::workspace::Workspace;

/// The main stashes panel.
pub struct StashesPanel {
    stashes: Arc<Vec<StashEntry>>,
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
        let active_bg = colors.ghost_element_active;
        let weak = cx.weak_entity();

        uniform_list(
            "stashes-list",
            stashes.len(),
            move |range: std::ops::Range<usize>, _window: &mut Window, cx: &mut App| {
                range
                    .map(|i| {
                        let stash = &stashes[i];
                        let msg: SharedString = stash.message.clone().into();
                        let meta: SharedString =
                            format!("stash@{{{}}} · {:.7}", stash.index, stash.oid).into();

                        // The same actions, icons and order as the sidebar's
                        // stash rows, quiet until needed; Drop stands apart.
                        let action = |id: &'static str,
                                      icon: IconName,
                                      color: Color,
                                      tooltip: SharedString,
                                      run: fn(
                            &StashesPanel,
                            &StashEntry,
                            &mut Context<StashesPanel>,
                        )| {
                            let w = weak.clone();
                            let stash = stash.clone();
                            IconButton::new(ElementId::NamedInteger(id.into(), i as u64), icon)
                                .size(ButtonSize::Compact)
                                .color(color)
                                .tooltip(tooltip)
                                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    w.update(cx, |this: &mut StashesPanel, cx| {
                                        run(this, &stash, cx)
                                    })
                                    .ok();
                                })
                        };

                        div()
                            .id(ElementId::NamedInteger("stash-item".into(), i as u64))
                            .h_flex()
                            .w_full()
                            .h(rems_from_px(48.))
                            .pl_3()
                            .pr_1p5()
                            .gap_2()
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(active_bg))
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(Label::new(msg).size(LabelSize::Small).truncate())
                                    .child(
                                        div().min_w_0().code_font_family(cx).child(
                                            Label::new(meta)
                                                .size(LabelSize::XSmall)
                                                .color(Color::Muted)
                                                .truncate(),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .flex_shrink_0()
                                    .gap_0p5()
                                    .child(action(
                                        "apply-stash",
                                        IconName::Check,
                                        Color::Default,
                                        t!("stashes.apply_keep.tooltip"),
                                        StashesPanel::apply_stash,
                                    ))
                                    .child(action(
                                        "pop-stash",
                                        IconName::Undo,
                                        Color::Muted,
                                        t!("stashes.pop_remove.tooltip"),
                                        StashesPanel::pop_stash,
                                    ))
                                    .child(action(
                                        "branch-stash",
                                        IconName::GitBranch,
                                        Color::Muted,
                                        t!("common.stash_branch.tooltip"),
                                        StashesPanel::branch_stash,
                                    ))
                                    .child(div().w_1p5())
                                    .child(action(
                                        "drop-stash",
                                        IconName::Trash,
                                        Color::Deleted,
                                        t!("common.drop_stash.tooltip"),
                                        StashesPanel::drop_stash,
                                    )),
                            )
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
