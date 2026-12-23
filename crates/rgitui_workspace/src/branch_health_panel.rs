//! Branch Health Panel — the local branches, and which of them could be tidied
//! up: checked out, revealed in the graph or deleted from here.
//!
//! - **Unmerged**: branches not yet merged into main/master
//! - **Merged**: branches whose work is in main/master, safe to delete
//! - **Stale**: branches with no new commits in 30+ days
//! - **Diverged**: branches ahead AND behind their upstream

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, relative, uniform_list, App, ClickEvent, Context, ElementId, EventEmitter,
    FocusHandle, Render, ScrollStrategy, SharedString, UniformListScrollHandle, WeakEntity, Window,
};
use rgitui_git::{trunk_branch, BranchInfo, GitProject, GitProjectEvent};
use rgitui_i18n::t;
use rgitui_theme::{rems_from_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    ButtonSize, EmptyState, Icon, IconButton, IconName, IconSize, Label, LabelSize, Scrollbar,
    Tooltip,
};

use crate::keymap;
use crate::row_actions::{before_destructive, row_actions};
use crate::time::format_relative_time_full;
use crate::CommandId;

const STALE_DAYS: i64 = 30;
const STALE_SECONDS: i64 = STALE_DAYS * 24 * 60 * 60;
const ROW_GROUP: &str = "branch-health-row";

/// What a row asks for, naming the local branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchHealthEvent {
    /// Bring its tip up in the graph.
    Reveal(String),
    Checkout(String),
    Delete(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BranchHealthFilter {
    All,
    Unmerged,
    Merged,
    Stale,
    Diverged,
}

impl BranchHealthFilter {
    const ALL: [Self; 5] = [
        Self::All,
        Self::Unmerged,
        Self::Merged,
        Self::Stale,
        Self::Diverged,
    ];

    /// Its name in element ids.
    fn label(&self) -> &'static str {
        match self {
            BranchHealthFilter::All => "All",
            BranchHealthFilter::Unmerged => "Unmerged",
            BranchHealthFilter::Merged => "Merged",
            BranchHealthFilter::Stale => "Stale",
            BranchHealthFilter::Diverged => "Diverged",
        }
    }

    fn title(self) -> SharedString {
        match self {
            Self::All => t!("common.filter.all"),
            Self::Unmerged => t!("branch_health.unmerged"),
            Self::Merged => t!("branch_health.merged"),
            Self::Stale => t!("branch_health.stale"),
            Self::Diverged => t!("branch_health.diverged"),
        }
    }

    fn tooltip(self) -> SharedString {
        match self {
            Self::All => t!("branch_health.all.tooltip"),
            Self::Unmerged => t!("branch_health.unmerged.tooltip"),
            Self::Merged => t!("branch_health.merged.tooltip"),
            Self::Stale => t!("branch_health.stale.tooltip", days = STALE_DAYS),
            Self::Diverged => t!("branch_health.diverged.tooltip"),
        }
    }

    /// What the list says when this matches nothing.
    fn nothing_found(self) -> SharedString {
        match self {
            Self::All => t!("sidebar.no_local_branches"),
            Self::Unmerged => t!("branch_health.none_unmerged"),
            Self::Merged => t!("branch_health.none_merged"),
            Self::Stale => t!("branch_health.none_stale"),
            Self::Diverged => t!("branch_health.none_diverged"),
        }
    }
}

/// How many local branches each filter lists.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct BranchCounts([usize; BranchHealthFilter::ALL.len()]);

impl BranchCounts {
    fn of(branches: &[BranchInfo]) -> Self {
        Self(BranchHealthFilter::ALL.map(|filter| filter_branches(branches, &filter).len()))
    }
}

pub struct BranchHealthPanel {
    filter: BranchHealthFilter,
    branches: Vec<BranchInfo>,
    filtered_branches: Arc<Vec<BranchInfo>>,
    stats: BranchCounts,
    /// Name of the local branch the work is merged into. It is measured
    /// against itself, so none of the labels apply to it.
    trunk: Option<String>,
    /// The branch the keys act on.
    selected: Option<String>,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    project: WeakEntity<GitProject>,
}

impl BranchHealthPanel {
    pub fn new(cx: &mut Context<Self>, project: WeakEntity<GitProject>) -> Self {
        let branches = project
            .upgrade()
            .map(|proj| proj.read(cx).branches().to_vec())
            .unwrap_or_default();

        if let Some(proj) = project.upgrade() {
            cx.subscribe(&proj, |this, project, event: &GitProjectEvent, cx| {
                if matches!(
                    event,
                    GitProjectEvent::RepositoryChanged
                        | GitProjectEvent::StatusChanged
                        | GitProjectEvent::HeadChanged
                        | GitProjectEvent::RefsChanged
                        | GitProjectEvent::AheadBehindRefreshed
                ) {
                    let branches = project.read(cx).branches().to_vec();
                    if branches != this.branches {
                        this.branches = branches;
                        this.rebuild_view_data();
                        cx.notify();
                    }
                }
            })
            .detach();
        }

        let stats = BranchCounts::of(&branches);
        let trunk = local_trunk(&branches);
        let filtered_branches = Arc::new(
            filter_branches(&branches, &BranchHealthFilter::All)
                .into_iter()
                .cloned()
                .collect(),
        );

        Self {
            filter: BranchHealthFilter::All,
            branches,
            filtered_branches,
            stats,
            trunk,
            selected: None,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            project,
        }
    }

    /// Refresh the branch list from the project.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(proj) = self.project.upgrade() else {
            return;
        };
        let project = proj.read(cx);
        let branches = project.branches().to_vec();
        if branches != self.branches {
            self.branches = branches;
            self.rebuild_view_data();
            cx.notify();
        }
    }

    fn rebuild_view_data(&mut self) {
        self.stats = BranchCounts::of(&self.branches);
        self.trunk = local_trunk(&self.branches);
        self.filtered_branches = Arc::new(
            filter_branches(&self.branches, &self.filter)
                .into_iter()
                .cloned()
                .collect(),
        );
    }

    fn set_filter(&mut self, filter: BranchHealthFilter, cx: &mut Context<Self>) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        self.rebuild_view_data();
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = self
            .filtered_branches
            .get(index)
            .map(|branch| branch.name.clone());
        self.scroll_handle
            .scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn dispatch_command(&mut self, cmd: CommandId, _: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.filtered_branches.len().checked_sub(1) else {
            cx.propagate();
            return;
        };
        let selected = self.selected.as_ref().and_then(|name| {
            self.filtered_branches
                .iter()
                .position(|branch| branch.name == *name)
        });
        match cmd {
            CommandId::SelectNext => self.select(selected.map_or(0, |i| (i + 1).min(last)), cx),
            CommandId::SelectPrev => {
                self.select(selected.map_or(last, |i| i.saturating_sub(1)), cx)
            }
            CommandId::SelectFirst => self.select(0, cx),
            CommandId::SelectLast => self.select(last, cx),
            CommandId::Confirm => {
                if let Some(branch) = selected.and_then(|i| self.filtered_branches.get(i)) {
                    cx.emit(BranchHealthEvent::Reveal(branch.name.clone()));
                }
            }
            _ => cx.propagate(),
        }
    }
}

impl EventEmitter<BranchHealthEvent> for BranchHealthPanel {}

/// The trunk, when it is a local branch.
fn local_trunk(branches: &[BranchInfo]) -> Option<String> {
    trunk_branch(branches)
        .filter(|branch| !branch.is_remote)
        .map(|branch| branch.name.clone())
}

/// What a branch's row says about it, in words rather than in colour alone.
/// Only unmerged work asks for care.
fn branch_labels(branch: &BranchInfo, is_trunk: bool, now: i64) -> Vec<(SharedString, Color)> {
    if branch.is_head || is_trunk {
        return Vec::new();
    }
    let merged = branch.is_merged_into_main.map(|merged| {
        if merged {
            (t!("branch_health.merged"), Color::Muted)
        } else {
            (t!("branch_health.unmerged"), Color::Warning)
        }
    });
    let stale = is_stale(branch, now).then(|| (t!("branch_health.stale"), Color::Muted));
    merged.into_iter().chain(stale).collect()
}

fn is_stale(branch: &BranchInfo, now: i64) -> bool {
    branch
        .last_commit_time
        .is_some_and(|time| now - time > STALE_SECONDS)
}

fn now_seconds() -> i64 {
    chrono::Utc::now().timestamp()
}

impl gpui::Focusable for BranchHealthPanel {
    fn focus_handle(&self, _: &gpui::App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BranchHealthPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel_bg = cx.colors().panel_background;
        let filtered = self.filtered_branches.clone();
        let list = if filtered.is_empty() {
            div()
                .flex_1()
                .p_4()
                .child(EmptyState::new(self.filter.nothing_found()).icon(IconName::GitBranch))
                .into_any_element()
        } else {
            self.render_list(filtered.clone(), cx)
        };

        div()
            .id("branch-health-panel")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "BranchHealthPanel List",
                    &["Menu"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(panel_bg)
            .child(self.render_toolbar(cx))
            .child(list)
            .when(!filtered.is_empty(), |el| {
                el.child(
                    Scrollbar::vertical("branch-health-scrollbar", self.scroll_handle.clone())
                        .overlay(),
                )
            })
    }
}

/// Filter branches by the given filter.
fn filter_branches<'a>(
    branches: &'a [BranchInfo],
    filter: &BranchHealthFilter,
) -> Vec<&'a BranchInfo> {
    let now = now_seconds();
    let trunk = local_trunk(branches);

    branches
        .iter()
        .filter(|b| {
            if b.is_remote {
                return false;
            }
            // The trunk and the branch in use are not there to be tidied up.
            let in_use = b.is_head || trunk.as_deref() == Some(b.name.as_str());
            match filter {
                BranchHealthFilter::All => true,
                BranchHealthFilter::Unmerged => b.is_merged_into_main == Some(false) && !in_use,
                BranchHealthFilter::Merged => b.is_merged_into_main == Some(true) && !in_use,
                BranchHealthFilter::Stale => is_stale(b, now) && !in_use,
                BranchHealthFilter::Diverged => b.ahead_count() > 0 && b.behind_count() > 0,
            }
        })
        .collect()
}

impl BranchHealthPanel {
    fn render_list(
        &self,
        branches: Arc<Vec<BranchInfo>>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = cx.colors();
        let panel_bg = colors.panel_background;
        let hover_bg = colors.ghost_element_hover;
        let selected_bg = colors.ghost_element_selected;
        let now = now_seconds();
        let trunk = self.trunk.clone();
        let selected = self.selected.clone();
        let panel = cx.weak_entity();

        uniform_list(
            "branch-health-list",
            branches.len(),
            move |range: std::ops::Range<usize>, _window: &mut Window, _cx: &mut App| {
                range
                    .map(|ix| {
                        let branch = &branches[ix];
                        let is_head = branch.is_head;
                        let is_trunk = trunk.as_ref() == Some(&branch.name);
                        let is_selected = selected.as_ref() == Some(&branch.name);
                        let name: SharedString = branch.name.clone().into();

                        // Second line: where it tracks, how far it has
                        // drifted, and when it last moved.
                        let mut meta = Vec::new();
                        meta.extend(branch.upstream.clone());
                        meta.extend(crate::sidebar::ahead_behind_text(
                            branch.ahead_count(),
                            branch.behind_count(),
                        ));
                        meta.push(
                            branch
                                .last_commit_time
                                .map(format_relative_time_full)
                                .unwrap_or_else(|| t!("branch_health.unknown_age"))
                                .to_string(),
                        );
                        let meta: SharedString = meta.join(" · ").into();

                        let action =
                            |id: &'static str,
                             icon: IconName,
                             color: Color,
                             tooltip: SharedString,
                             event: BranchHealthEvent| {
                                let panel = panel.clone();
                                IconButton::new(ElementId::NamedInteger(id.into(), ix as u64), icon)
                                    .size(ButtonSize::Compact)
                                    .color(color)
                                    .tooltip(tooltip)
                                    .on_click(
                                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                            cx.stop_propagation();
                                            let event = event.clone();
                                            panel.update(cx, |_, cx| cx.emit(event)).ok();
                                        },
                                    )
                                    .into_any_element()
                            };
                        let mut actions = Vec::new();
                        if !is_head {
                            actions.push(action(
                                "bh-checkout",
                                IconName::Check,
                                Color::Muted,
                                t!("sidebar.checkout_branch.tooltip"),
                                BranchHealthEvent::Checkout(branch.name.clone()),
                            ));
                        }
                        if !is_head && !is_trunk {
                            actions.push(before_destructive());
                            actions.push(action(
                                "bh-delete",
                                IconName::Trash,
                                Color::Deleted,
                                t!("sidebar.delete_branch.tooltip"),
                                BranchHealthEvent::Delete(branch.name.clone()),
                            ));
                        }

                        let click_panel = panel.clone();
                        let click_name = branch.name.clone();
                        div()
                            .id(ElementId::NamedInteger("bh-row".into(), ix as u64))
                            .group(ROW_GROUP)
                            .relative()
                            .h_flex()
                            .w_full()
                            .h(rems_from_px(44.))
                            .px_3()
                            .gap_2()
                            .cursor_pointer()
                            .map(|el| {
                                if is_selected {
                                    el.bg(selected_bg)
                                } else {
                                    el.hover(move |s| s.bg(hover_bg))
                                }
                            })
                            .tooltip(Tooltip::with_meta(name.clone(), meta.clone()))
                            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                let name = click_name.clone();
                                click_panel
                                    .update(cx, |this, cx| {
                                        this.focus_handle.focus(window, cx);
                                        this.selected = Some(name.clone());
                                        cx.notify();
                                        cx.emit(BranchHealthEvent::Reveal(name));
                                    })
                                    .ok();
                            })
                            .child(
                                // Beside the name rather than between the
                                // two lines.
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(12.))
                                    .h(rems_from_px(20.))
                                    .mb(rems_from_px(16.))
                                    .flex_shrink_0()
                                    .when(is_head, |el| {
                                        el.child(
                                            Icon::new(IconName::Check)
                                                .size(IconSize::XSmall)
                                                .color(Color::Accent),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .line_height(relative(1.4))
                                    .child(
                                        div()
                                            .h_flex()
                                            .gap_2()
                                            .min_w_0()
                                            .child(
                                                div().flex_1().min_w_0().child(
                                                    Label::new(name)
                                                        .size(LabelSize::Small)
                                                        .when(is_head, |label| {
                                                            label.weight(gpui::FontWeight::SEMIBOLD)
                                                        })
                                                        .truncate(),
                                                ),
                                            )
                                            .children(
                                                branch_labels(branch, is_trunk, now)
                                                    .into_iter()
                                                    .map(|(text, color)| {
                                                        div().flex_shrink_0().child(
                                                            Label::new(text)
                                                                .size(LabelSize::XSmall)
                                                                .color(color),
                                                        )
                                                    }),
                                            ),
                                    )
                                    .child(
                                        Label::new(meta)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted)
                                            .truncate(),
                                    ),
                            )
                            .when(!actions.is_empty(), |el| {
                                el.child(row_actions(
                                    ROW_GROUP,
                                    panel_bg,
                                    if is_selected { selected_bg } else { hover_bg },
                                    actions,
                                ))
                            })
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

    /// The filters, each carrying its own count, so the counts and the
    /// controls that act on them are one row rather than two.
    fn render_toolbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let colors = cx.colors();
        let hover_bg = colors.ghost_element_hover;
        let pressed_bg = colors.ghost_element_active;
        let selected_bg = colors.ghost_element_selected;
        let filters = BranchHealthFilter::ALL.into_iter().zip(self.stats.0);

        div()
            .id("branch-health-toolbar")
            .h_flex()
            .flex_wrap()
            .w_full()
            .min_h(rems_from_px(32.))
            .px_1p5()
            .py(px(4.))
            .gap_0p5()
            .flex_shrink_0()
            .border_b_1()
            .border_color(colors.border_variant)
            .children(filters.map(|(filter, count)| {
                let active = self.filter == filter;
                div()
                    .id(ElementId::Name(
                        format!("bh-filter-{}", filter.label()).into(),
                    ))
                    .h_flex()
                    .h(rems_from_px(22.))
                    .px_1p5()
                    .gap_1()
                    .rounded_medium()
                    .cursor_pointer()
                    .when(active, |el| el.bg(selected_bg))
                    .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                    .active(move |s| s.bg(pressed_bg))
                    .tooltip(Tooltip::text(filter.tooltip()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_filter(filter, cx);
                    }))
                    .child(
                        Label::new(filter.title())
                            .size(LabelSize::XSmall)
                            .color(if active { Color::Default } else { Color::Muted }),
                    )
                    .child(
                        Label::new(SharedString::from(count.to_string()))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_git::BranchInfo;

    fn make_branch(
        name: &str,
        is_head: bool,
        is_remote: bool,
        is_merged_into_main: Option<bool>,
        last_commit_time: Option<i64>,
        ahead: usize,
        behind: usize,
    ) -> BranchInfo {
        BranchInfo {
            name: name.to_string(),
            is_head,
            is_remote,
            upstream: None,
            ahead: Some(ahead),
            behind: Some(behind),
            tip_oid: None,
            author_email: None,
            last_commit_time,
            is_merged_into_main,
            is_merged_into_head: None,
        }
    }

    /// (total, unmerged, stale, diverged).
    fn stats(branches: &[BranchInfo]) -> (usize, usize, usize, usize) {
        let [total, unmerged, _, stale, diverged] = BranchCounts::of(branches).0;
        (total, unmerged, stale, diverged)
    }

    /// The branch everything is measured against is not itself merged, stale or
    /// a candidate for deletion, and neither is the one checked out.
    #[test]
    fn the_trunk_and_the_current_branch_carry_no_labels() {
        let mut main = make_branch("main", false, false, Some(true), Some(0), 0, 0);
        main.tip_oid = Some(git2::Oid::from_bytes(&[1; 20]).unwrap());
        let head = make_branch("head", true, false, Some(true), Some(0), 0, 0);
        let done = make_branch("done", false, false, Some(true), Some(0), 0, 0);
        let branches = [main, head, done];
        for filter in [BranchHealthFilter::Merged, BranchHealthFilter::Stale] {
            let listed: Vec<_> = filter_branches(&branches, &filter)
                .iter()
                .map(|branch| branch.name.as_str())
                .collect();
            assert_eq!(listed, ["done"], "{filter:?}");
        }
        assert_eq!(local_trunk(&branches).as_deref(), Some("main"));
        let labels = |branch, trunk| branch_labels(branch, trunk, now_seconds()).len();
        assert_eq!(labels(&branches[0], true), 0);
        assert_eq!(labels(&branches[1], false), 0);
        assert_eq!(labels(&branches[2], false), 2, "merged and stale");
    }

    // BranchHealthFilter::label

    #[test]
    fn branch_health_filter_label_all() {
        assert_eq!(BranchHealthFilter::All.label(), "All");
    }

    #[test]
    fn branch_health_filter_label_unmerged() {
        assert_eq!(BranchHealthFilter::Unmerged.label(), "Unmerged");
    }

    #[test]
    fn branch_health_filter_label_stale() {
        assert_eq!(BranchHealthFilter::Stale.label(), "Stale");
    }

    #[test]
    fn branch_health_filter_label_diverged() {
        assert_eq!(BranchHealthFilter::Diverged.label(), "Diverged");
    }

    // BranchHealthFilter equality

    #[test]
    fn branch_health_filter_eq() {
        assert_eq!(BranchHealthFilter::All, BranchHealthFilter::All);
        assert_eq!(BranchHealthFilter::Unmerged, BranchHealthFilter::Unmerged);
        assert_eq!(BranchHealthFilter::Stale, BranchHealthFilter::Stale);
        assert_eq!(BranchHealthFilter::Diverged, BranchHealthFilter::Diverged);
        assert_ne!(BranchHealthFilter::All, BranchHealthFilter::Unmerged);
    }

    // filtered_branches — All filter returns all local non-remote branches
    #[test]
    fn filtered_branches_all_includes_local_branches() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let branches = vec![
            make_branch("main", false, false, Some(true), Some(now - 100), 0, 0),
            make_branch("feature", false, false, Some(false), Some(now - 100), 0, 0),
            make_branch("origin/main", false, true, None, Some(now - 100), 0, 0), // remote — excluded
        ];

        let filtered: Vec<_> = filter_branches(&branches, &BranchHealthFilter::All);
        assert_eq!(filtered.len(), 2, "All filter returns only local branches");
        assert!(filtered.iter().all(|b| !b.is_remote));
    }

    // filtered_branches — Unmerged filter excludes HEAD
    #[test]
    fn filtered_branches_unmerged_excludes_head() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let branches = vec![
            make_branch("main", false, false, Some(false), Some(now - 100), 0, 0),
            make_branch("HEAD", true, false, Some(false), Some(now - 100), 0, 0), // is_head — excluded
        ];

        let filtered: Vec<_> = filter_branches(&branches, &BranchHealthFilter::Unmerged);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "main");
        assert!(!filtered[0].is_head);
    }

    // filtered_branches — Stale filter excludes recent branches
    #[test]
    fn filtered_branches_stale_excludes_recent() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        // 10 days ago — not stale (STALE_DAYS = 30)
        let recent_time = now - (10 * 24 * 60 * 60);
        // 40 days ago — stale
        let stale_time = now - (40 * 24 * 60 * 60);

        let branches = vec![
            make_branch("recent", false, false, Some(false), Some(recent_time), 0, 0),
            make_branch("old", false, false, Some(false), Some(stale_time), 0, 0),
        ];

        let filtered: Vec<_> = filter_branches(&branches, &BranchHealthFilter::Stale);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "old");
    }

    // filtered_branches — Diverged filter requires ahead AND behind
    #[test]
    fn filtered_branches_diverged_requires_ahead_and_behind() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let branches = vec![
            make_branch("ahead-only", false, false, Some(false), Some(now), 3, 0),
            make_branch("behind-only", false, false, Some(false), Some(now), 0, 2),
            make_branch("diverged", false, false, Some(false), Some(now), 3, 2),
            make_branch("clean", false, false, Some(false), Some(now), 0, 0),
        ];

        let filtered: Vec<_> = filter_branches(&branches, &BranchHealthFilter::Diverged);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "diverged");
    }

    // stats — counts match expected
    #[test]
    fn stats_counts_correctly() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let recent_time = now - (10 * 24 * 60 * 60);
        let stale_time = now - (40 * 24 * 60 * 60);

        let branches = vec![
            // main — merged, recent
            make_branch("main", false, false, Some(true), Some(recent_time), 0, 0),
            // feature — unmerged, not head, recent
            make_branch(
                "feature",
                false,
                false,
                Some(false),
                Some(recent_time),
                0,
                0,
            ),
            // stale-branch — stale, not merged
            make_branch("stale", false, false, Some(false), Some(stale_time), 0, 0),
            // origin/main — remote, excluded
            make_branch("origin/main", false, true, None, Some(stale_time), 0, 0),
            // diverged — diverged
            make_branch(
                "diverged",
                false,
                false,
                Some(false),
                Some(recent_time),
                2,
                1,
            ),
        ];

        let (total, unmerged, stale, diverged) = stats(&branches);
        assert_eq!(total, 4, "4 local branches");
        assert_eq!(
            unmerged, 3,
            "3 unmerged (feature, stale, diverged — HEAD excluded)"
        );
        assert_eq!(stale, 1, "1 stale (stale)");
        assert_eq!(diverged, 1, "1 diverged");
    }

    // stats — empty branch list
    #[test]
    fn stats_empty_branches() {
        let (total, unmerged, stale, diverged) = stats(&[]);
        assert_eq!(total, 0);
        assert_eq!(unmerged, 0);
        assert_eq!(stale, 0);
        assert_eq!(diverged, 0);
    }

    // stats — HEAD branch is counted in total but not in unmerged
    #[test]
    fn stats_head_not_in_unmerged() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let branches = vec![
            make_branch("HEAD", true, false, Some(false), Some(now), 0, 0),
            make_branch("other", false, false, Some(false), Some(now), 0, 0),
        ];

        let (total, unmerged, _, _) = stats(&branches);
        assert_eq!(total, 2, "HEAD counts in total");
        assert_eq!(unmerged, 1, "HEAD excluded from unmerged");
    }
}
