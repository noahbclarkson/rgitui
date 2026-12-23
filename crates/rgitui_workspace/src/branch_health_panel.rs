//! Branch Health Panel — shows unmerged, stale, and diverged branches.
//!
//! Displays statistics and a filterable list of local branches that need attention:
//! - **Unmerged**: branches not yet merged into main/master
//! - **Stale**: branches with no new commits in 30+ days
//! - **Diverged**: branches ahead AND behind their upstream

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, uniform_list, App, ClickEvent, Context, ElementId, FocusHandle, Render, SharedString,
    UniformListScrollHandle, WeakEntity, Window,
};
use rgitui_git::{BranchInfo, GitProject, GitProjectEvent};
use rgitui_i18n::t;
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{Icon, IconName, IconSize, Label, LabelSize, Scrollbar};

use crate::time::format_relative_time_full;

const STALE_DAYS: i64 = 30;
const STALE_SECONDS: i64 = STALE_DAYS * 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq)]
pub enum BranchHealthFilter {
    All,
    Unmerged,
    Stale,
    Diverged,
}

impl BranchHealthFilter {
    fn label(&self) -> &'static str {
        match self {
            BranchHealthFilter::All => "All",
            BranchHealthFilter::Unmerged => "Unmerged",
            BranchHealthFilter::Stale => "Stale",
            BranchHealthFilter::Diverged => "Diverged",
        }
    }
}

pub struct BranchHealthPanel {
    filter: BranchHealthFilter,
    branches: Vec<BranchInfo>,
    filtered_branches: Arc<Vec<BranchInfo>>,
    stats: (usize, usize, usize, usize),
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

        let stats = compute_branch_stats(&branches);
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
        self.stats = compute_branch_stats(&self.branches);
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
        cx.notify();
    }
}

impl gpui::Focusable for BranchHealthPanel {
    fn focus_handle(&self, _: &gpui::App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BranchHealthPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let filtered = self.filtered_branches.clone();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let hover_bg = colors.ghost_element_hover;
        let selected_bg = colors.ghost_element_selected;

        div()
            .id("branch-health-panel")
            .track_focus(&self.focus_handle)
            .v_flex()
            .size_full()
            .bg(colors.panel_background)
            .child(self.render_toolbar(cx))
            .child(
                uniform_list(
                    "branch-health-list",
                    filtered.len(),
                    move |range: std::ops::Range<usize>, _window: &mut Window, _cx: &mut App| {
                        range
                            .map(|ix| {
                                let branch = &filtered[ix];
                                let is_head = branch.is_head;
                                let name: SharedString = branch.name.clone().into();
                                let relative: SharedString = branch
                                    .last_commit_time
                                    .map(format_relative_time_full)
                                    .unwrap_or_else(|| t!("branch_health.unknown_age"));
                                let is_stale = !is_head
                                    && branch
                                        .last_commit_time
                                        .is_some_and(|time| now - time > STALE_SECONDS);

                                // What the branch needs, in words rather than in
                                // colour alone; only "unmerged" asks for action.
                                let state: Option<(SharedString, Color)> = if is_head {
                                    None
                                } else {
                                    match branch.is_merged_into_main {
                                        Some(true) => {
                                            Some((t!("branch_health.merged"), Color::Muted))
                                        }
                                        Some(false) => {
                                            Some((t!("branch_health.unmerged"), Color::Warning))
                                        }
                                        None => None,
                                    }
                                };

                                // Second line: where it tracks, how far it has
                                // drifted, and when it last moved.
                                let mut meta = Vec::new();
                                if let Some(upstream) = &branch.upstream {
                                    meta.push(upstream.clone());
                                }
                                meta.extend(crate::sidebar::ahead_behind_text(
                                    branch.ahead_count(),
                                    branch.behind_count(),
                                ));
                                meta.push(relative.to_string());

                                div()
                                    .id(ElementId::NamedInteger("bh-row".into(), ix as u64))
                                    .h_flex()
                                    .w_full()
                                    .h(px(44.))
                                    .pl_3()
                                    .pr_3()
                                    .gap_2()
                                    .when(is_head, |el| el.bg(selected_bg))
                                    .hover(move |s| {
                                        s.bg(if is_head { selected_bg } else { hover_bg })
                                    })
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .w(px(12.))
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
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .gap_2()
                                                    .min_w_0()
                                                    .child(
                                                        div().min_w_0().child(
                                                            Label::new(name)
                                                                .size(LabelSize::Small)
                                                                .truncate(),
                                                        ),
                                                    )
                                                    .when_some(state, |el, (text, color)| {
                                                        el.child(
                                                            div().flex_shrink_0().child(
                                                                Label::new(text)
                                                                    .size(LabelSize::XSmall)
                                                                    .color(color),
                                                            ),
                                                        )
                                                    })
                                                    .when(is_stale, |el| {
                                                        el.child(
                                                            div().flex_shrink_0().child(
                                                                Label::new(t!(
                                                                    "branch_health.stale"
                                                                ))
                                                                .size(LabelSize::XSmall)
                                                                .color(Color::Muted),
                                                            ),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                Label::new(SharedString::from(meta.join(" · ")))
                                                    .size(LabelSize::XSmall)
                                                    .color(Color::Muted)
                                                    .truncate(),
                                            ),
                                    )
                                    .into_any_element()
                            })
                            .collect()
                    },
                )
                .flex_1()
                .size_full()
                .with_sizing_behavior(gpui::ListSizingBehavior::Auto)
                .track_scroll(&self.scroll_handle),
            )
            .child(
                Scrollbar::vertical("branch-health-scrollbar", self.scroll_handle.clone())
                    .overlay(),
            )
            .into_any_element()
    }
}

/// Filter branches by the given filter.
fn filter_branches<'a>(
    branches: &'a [BranchInfo],
    filter: &'a BranchHealthFilter,
) -> Vec<&'a BranchInfo> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    branches
        .iter()
        .filter(|b| {
            if b.is_remote {
                return false;
            }
            match filter {
                BranchHealthFilter::All => true,
                BranchHealthFilter::Unmerged => b.is_merged_into_main == Some(false) && !b.is_head,
                BranchHealthFilter::Stale => {
                    if let Some(time) = b.last_commit_time {
                        (now - time) > STALE_SECONDS
                    } else {
                        false
                    }
                }
                BranchHealthFilter::Diverged => b.ahead_count() > 0 && b.behind_count() > 0,
            }
        })
        .collect()
}

/// Compute branch health statistics: (total, unmerged, stale, diverged).
fn compute_branch_stats(branches: &[BranchInfo]) -> (usize, usize, usize, usize) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let local: Vec<&BranchInfo> = branches.iter().filter(|b| !b.is_remote).collect();
    let total = local.len();
    let unmerged = local
        .iter()
        .filter(|b| b.is_merged_into_main == Some(false) && !b.is_head)
        .count();
    let stale = local
        .iter()
        .filter(|b| {
            if let Some(time) = b.last_commit_time {
                (now - time) > STALE_SECONDS
            } else {
                false
            }
        })
        .count();
    let diverged = local
        .iter()
        .filter(|b| b.ahead_count() > 0 && b.behind_count() > 0)
        .count();
    (total, unmerged, stale, diverged)
}

impl BranchHealthPanel {
    /// The filters, each carrying its own count, so the counts and the
    /// controls that act on them are one row rather than two.
    fn render_toolbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let colors = cx.colors();
        let hover_bg = colors.ghost_element_hover;
        let pressed_bg = colors.ghost_element_active;
        let selected_bg = colors.ghost_element_selected;
        let (total, unmerged, stale, diverged) = self.stats;
        let filters = [
            (BranchHealthFilter::All, t!("common.filter.all"), total),
            (
                BranchHealthFilter::Unmerged,
                t!("branch_health.unmerged"),
                unmerged,
            ),
            (BranchHealthFilter::Stale, t!("branch_health.stale"), stale),
            (
                BranchHealthFilter::Diverged,
                t!("branch_health.diverged"),
                diverged,
            ),
        ];

        div()
            .id("branch-health-toolbar")
            .h_flex()
            .w_full()
            .h(px(32.))
            .px_1p5()
            .gap_0p5()
            .flex_shrink_0()
            .border_b_1()
            .border_color(colors.border_variant)
            .children(filters.into_iter().map(|(filter, label, count)| {
                let active = self.filter == filter;
                div()
                    .id(ElementId::Name(
                        format!("bh-filter-{}", filter.label()).into(),
                    ))
                    .h_flex()
                    .h(rgitui_theme::rems_from_px(22.))
                    .px_1p5()
                    .gap_1()
                    .rounded_medium()
                    .cursor_pointer()
                    .when(active, |el| el.bg(selected_bg))
                    .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                    .active(move |s| s.bg(pressed_bg))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_filter(filter.clone(), cx);
                    }))
                    .child(Label::new(label).size(LabelSize::XSmall).color(if active {
                        Color::Default
                    } else {
                        Color::Muted
                    }))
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

        let (total, unmerged, stale, diverged) = compute_branch_stats(&branches);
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
        let (total, unmerged, stale, diverged) = compute_branch_stats(&[]);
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

        let (total, unmerged, _, _) = compute_branch_stats(&branches);
        assert_eq!(total, 2, "HEAD counts in total");
        assert_eq!(unmerged, 1, "HEAD excluded from unmerged");
    }
}
