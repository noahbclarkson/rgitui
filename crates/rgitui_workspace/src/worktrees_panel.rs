//! The worktrees overview: one row per worktree of the repository, with what
//! an AI agent working in it has been doing — its branch, how far it has
//! drifted from the trunk, its uncommitted changes, when a file was last
//! edited, its last commit and any operation in progress.
//!
//! A mode of the bottom panel, beside Diff, History and Blame, because it
//! needs the width. While it is shown, every worktree is watched.

use std::collections::HashSet;
use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{
    div, px, ClickEvent, Context, ElementId, EventEmitter, FocusHandle, Render, SharedString,
    Window,
};
use rgitui_git::{ChangeSummary, CommitInfo, RepoState, WorktreeInfo};
use rgitui_i18n::{t, tp};
use rgitui_theme::{rems_from_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    scrollable, Badge, ButtonSize, DiffStat, IconButton, IconName, Indicator, Label, LabelSize,
    Tooltip,
};

use crate::time::format_relative_time_abbreviated;

/// One worktree as the overview shows it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OverviewRow {
    pub path: PathBuf,
    pub name: SharedString,
    /// The checked-out branch; `None` when HEAD is detached.
    pub branch: Option<SharedString>,
    pub is_current: bool,
    pub is_missing: bool,
    pub is_locked: bool,
    /// Commits ahead of and behind the trunk, once counted.
    pub divergence: Option<(usize, usize)>,
    pub changes: ChangeSummary,
    pub last_modified: Option<i64>,
    /// The HEAD commit's subject and time, when it is among the loaded commits.
    pub last_commit: Option<(SharedString, i64)>,
    pub state: RepoState,
    /// Changed since the user last inspected or reviewed it.
    pub unseen: bool,
}

/// The overview's rows for `worktrees`, in their order. `divergence` answers
/// how far one has drifted from the trunk; `commits` are the loaded commits,
/// searched for each HEAD's subject.
pub(crate) fn overview_rows(
    worktrees: &[WorktreeInfo],
    divergence: impl Fn(&WorktreeInfo) -> Option<(usize, usize)>,
    commits: &[CommitInfo],
    unseen: &HashSet<PathBuf>,
) -> Vec<OverviewRow> {
    worktrees
        .iter()
        .map(|worktree| OverviewRow {
            path: worktree.path.clone(),
            name: worktree.name.clone().into(),
            branch: worktree.branch.clone().map(SharedString::from),
            is_current: worktree.is_current,
            is_missing: worktree.is_missing,
            is_locked: worktree.is_locked,
            divergence: divergence(worktree),
            changes: worktree
                .status
                .as_ref()
                .map(|status| status.summary())
                .unwrap_or_default(),
            last_modified: worktree.last_modified,
            last_commit: worktree.head_oid.and_then(|head| {
                commits
                    .iter()
                    .find(|commit| commit.oid == head)
                    .map(|commit| (commit.summary.clone().into(), commit.time.timestamp()))
            }),
            state: worktree.state,
            unseen: unseen.contains(&worktree.path),
        })
        .collect()
}

/// What a row's buttons ask for, naming the worktree by its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorktreesPanelEvent {
    Inspect(PathBuf),
    Review(PathBuf),
    OpenTerminal(PathBuf),
    OpenEditor(PathBuf),
    CreatePr(PathBuf),
    Remove(PathBuf),
    Prune,
}

/// Column widths, at the default UI font size.
const NAME_WIDTH: f32 = 160.0;
const BRANCH_WIDTH: f32 = 180.0;
const DRIFT_WIDTH: f32 = 80.0;
const CHANGES_WIDTH: f32 = 170.0;
const EDITED_WIDTH: f32 = 72.0;
const STATE_WIDTH: f32 = 110.0;
const ROW_HEIGHT: f32 = 30.0;

pub(crate) struct WorktreesPanel {
    rows: Vec<OverviewRow>,
    /// The branch drift is counted against, for the column header.
    trunk: Option<SharedString>,
    focus_handle: FocusHandle,
}

impl EventEmitter<WorktreesPanelEvent> for WorktreesPanel {}

impl WorktreesPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            rows: Vec::new(),
            trunk: None,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Takes keyboard focus, so that commands keep reaching the workspace
    /// while the overview is the view the bottom panel draws.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    pub fn set_rows(
        &mut self,
        rows: Vec<OverviewRow>,
        trunk: Option<SharedString>,
        cx: &mut Context<Self>,
    ) {
        if self.rows != rows || self.trunk != trunk {
            self.rows = rows;
            self.trunk = trunk;
            cx.notify();
        }
    }

    fn header(&self) -> gpui::Div {
        let cell = |width: f32, text: SharedString| {
            div()
                .w(rems_from_px(width))
                .flex_shrink_0()
                .child(Label::new(text).size(LabelSize::XSmall).color(Color::Muted))
        };
        let drift = match &self.trunk {
            Some(trunk) => t!("worktrees.column.drift", trunk = trunk),
            None => t!("worktrees.column.drift_no_trunk"),
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(rems_from_px(24.))
            .px(px(10.))
            .gap(px(8.))
            .child(cell(NAME_WIDTH, t!("worktrees.column.worktree")))
            .child(cell(BRANCH_WIDTH, t!("worktrees.column.branch")))
            .child(cell(DRIFT_WIDTH, drift))
            .child(cell(CHANGES_WIDTH, t!("worktrees.column.changes")))
            .child(cell(EDITED_WIDTH, t!("worktrees.column.edited")))
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(t!("worktrees.column.last_commit"))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .child(cell(STATE_WIDTH, t!("worktrees.column.state")))
    }

    fn row(&self, index: usize, row: &OverviewRow, cx: &mut Context<Self>) -> gpui::AnyElement {
        let colors = cx.colors();
        let hover = colors.ghost_element_hover;
        let action = |id: &'static str,
                      icon: IconName,
                      tooltip: SharedString,
                      event: WorktreesPanelEvent,
                      cx: &mut Context<Self>| {
            IconButton::new(ElementId::NamedInteger(id.into(), index as u64), icon)
                .size(ButtonSize::Compact)
                .color(Color::Muted)
                .tooltip(tooltip)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(event.clone());
                }))
                .into_any_element()
        };

        let mut actions: Vec<gpui::AnyElement> = Vec::new();
        if row.is_missing {
            actions.push(action(
                "overview-prune",
                IconName::Trash,
                t!("sidebar.worktree.prune"),
                WorktreesPanelEvent::Prune,
                cx,
            ));
        } else {
            actions.extend([
                action(
                    "overview-inspect",
                    IconName::Eye,
                    t!("sidebar.worktree.inspect"),
                    WorktreesPanelEvent::Inspect(row.path.clone()),
                    cx,
                ),
                action(
                    "overview-review",
                    IconName::GitCompare,
                    t!("sidebar.review_changes"),
                    WorktreesPanelEvent::Review(row.path.clone()),
                    cx,
                ),
                action(
                    "overview-terminal",
                    IconName::Terminal,
                    t!("sidebar.worktree.open_terminal"),
                    WorktreesPanelEvent::OpenTerminal(row.path.clone()),
                    cx,
                ),
                action(
                    "overview-editor",
                    IconName::ExternalLink,
                    t!("sidebar.worktree.open_editor"),
                    WorktreesPanelEvent::OpenEditor(row.path.clone()),
                    cx,
                ),
            ]);
            if row.branch.is_some() {
                actions.push(action(
                    "overview-pr",
                    IconName::GitPullRequest,
                    t!("sidebar.worktree.create_pr"),
                    WorktreesPanelEvent::CreatePr(row.path.clone()),
                    cx,
                ));
            }
            if !row.is_current {
                actions.push(action(
                    "overview-remove",
                    IconName::Trash,
                    t!("sidebar.remove_worktree.tooltip"),
                    WorktreesPanelEvent::Remove(row.path.clone()),
                    cx,
                ));
            }
        }

        let muted = |text: SharedString| {
            Label::new(text)
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .truncate()
        };
        let cell = |width: f32| div().w(rems_from_px(width)).flex_shrink_0().min_w_0();

        let name = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .w(px(7.))
                    .flex_shrink_0()
                    .when(row.unseen, |slot| slot.child(Indicator::dot(Color::Accent))),
            )
            .child(
                div().min_w_0().child(
                    Label::new(row.name.clone())
                        .size(LabelSize::Small)
                        .when(row.is_current, |label| {
                            label.weight(gpui::FontWeight::SEMIBOLD)
                        })
                        .truncate(),
                ),
            );

        let branch = match &row.branch {
            Some(branch) => Label::new(branch.clone())
                .size(LabelSize::XSmall)
                .truncate(),
            None => muted(t!("sidebar.worktree.detached")),
        };

        let drift = match row.divergence {
            Some((0, 0)) => muted(t!("worktrees.level")),
            Some((ahead, behind)) => muted(
                crate::sidebar::ahead_behind_text(ahead, behind)
                    .unwrap_or_default()
                    .into(),
            ),
            None => muted(SharedString::new_static("—")),
        };

        let changes = if row.is_missing {
            div().child(
                Label::new(t!("sidebar.worktree.missing"))
                    .size(LabelSize::XSmall)
                    .color(Color::Warning)
                    .truncate(),
            )
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(muted(if row.changes.files == 0 {
                    t!("sidebar.worktree.clean")
                } else {
                    tp!("sidebar.worktree.files", row.changes.files)
                }))
                .when(row.changes.additions + row.changes.deletions > 0, |el| {
                    el.child(
                        DiffStat::new(row.changes.additions, row.changes.deletions).count_changes(
                            ElementId::NamedInteger("overview-stat".into(), index as u64),
                        ),
                    )
                })
        };

        let edited = muted(
            row.last_modified
                .map(format_relative_time_abbreviated)
                .unwrap_or_else(|| SharedString::new_static("—")),
        );

        let last_commit = match &row.last_commit {
            Some((subject, time)) => div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .child(
                    div().min_w_0().child(
                        Label::new(subject.clone())
                            .size(LabelSize::XSmall)
                            .truncate(),
                    ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .child(muted(format_relative_time_abbreviated(*time))),
                ),
            None => div().child(muted(SharedString::new_static("—"))),
        };

        let state = if row.state.is_clean() {
            div()
        } else {
            div().child(Badge::new(row.state.label().translated()).color(Color::Warning))
        };

        let path = row.path.clone();
        div()
            .id(ElementId::NamedInteger("overview-row".into(), index as u64))
            .group("overview-row")
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(rems_from_px(ROW_HEIGHT))
            .px(px(10.))
            .gap(px(8.))
            .rounded_medium()
            .hover(move |style| style.bg(hover))
            .tooltip(Tooltip::text(row.path.display().to_string()))
            .when(!row.is_missing, |el| {
                el.cursor_pointer()
                    .on_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                        if event.click_count() >= 2 {
                            cx.emit(WorktreesPanelEvent::Inspect(path.clone()));
                        }
                    }))
            })
            .child(cell(NAME_WIDTH).child(name))
            .child(cell(BRANCH_WIDTH).child(branch))
            .child(cell(DRIFT_WIDTH).child(drift))
            .child(cell(CHANGES_WIDTH).child(changes))
            .child(cell(EDITED_WIDTH).child(edited))
            .child(div().flex_1().min_w_0().child(last_commit))
            .child(cell(STATE_WIDTH).child(state))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(2.))
                    .children(actions),
            )
            .into_any_element()
    }
}

impl Render for WorktreesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors();
        let background = colors.panel_background;
        let rule = colors.border_variant;
        let rows: Vec<gpui::AnyElement> = self
            .rows
            .clone()
            .iter()
            .enumerate()
            .map(|(index, row)| self.row(index, row, cx))
            .collect();
        div()
            .track_focus(&self.focus_handle)
            .v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(background)
            .child(div().border_b_1().border_color(rule).child(self.header()))
            .child(if rows.is_empty() {
                div()
                    .p(px(12.))
                    .child(
                        Label::new(t!("sidebar.no_worktrees"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .child(scrollable(
                        "worktrees-overview",
                        div()
                            .id("worktrees-overview-rows")
                            .v_flex()
                            .size_full()
                            .p(px(4.))
                            .children(rows),
                    ))
                    .into_any_element()
            })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rgitui_git::{FileChangeKind, FileStatus, Signature, WorkingTreeStatus};

    use super::*;

    fn oid(byte: u8) -> git2::Oid {
        git2::Oid::from_bytes(&[byte; 20]).unwrap()
    }

    fn worktree(name: &str, head: Option<u8>) -> WorktreeInfo {
        WorktreeInfo {
            name: name.into(),
            path: PathBuf::from(format!("/repos/{name}")),
            is_locked: false,
            is_current: false,
            branch: Some(name.into()),
            head_detached: false,
            head_oid: head.map(oid),
            status: Some(Arc::new(WorkingTreeStatus {
                staged: Vec::new(),
                unstaged: vec![FileStatus {
                    path: PathBuf::from("a.rs"),
                    kind: FileChangeKind::Modified,
                    old_path: None,
                    additions: 4,
                    deletions: 1,
                }],
                last_modified: Some(1_700_000_000),
            })),
            state: RepoState::Rebase,
            last_modified: Some(1_700_000_000),
            is_missing: false,
        }
    }

    fn commit(byte: u8, summary: &str) -> CommitInfo {
        let author = Signature {
            name: "Ada".into(),
            email: "ada@example.com".into(),
        };
        CommitInfo {
            oid: oid(byte),
            short_id: "abcdef1".into(),
            summary: summary.into(),
            message: summary.into(),
            author: author.clone(),
            committer: author,
            co_authors: Vec::new(),
            time: chrono::DateTime::from_timestamp(1_600_000_000, 0).unwrap(),
            parent_oids: Vec::new(),
            refs: Vec::new(),
            is_signed: false,
        }
    }

    #[test]
    fn a_row_carries_what_the_overview_shows() {
        let agent = worktree("agent", Some(7));
        let unseen: HashSet<PathBuf> = [agent.path.clone()].into_iter().collect();
        let rows = overview_rows(
            std::slice::from_ref(&agent),
            |_| Some((3, 1)),
            &[commit(7, "Add the parser")],
            &unseen,
        );
        let row = &rows[0];
        assert_eq!(row.name, "agent");
        assert_eq!(row.divergence, Some((3, 1)));
        assert_eq!(row.changes.files, 1);
        assert_eq!((row.changes.additions, row.changes.deletions), (4, 1));
        assert_eq!(
            row.last_commit,
            Some(("Add the parser".into(), 1_600_000_000))
        );
        assert_eq!(row.state, RepoState::Rebase);
        assert!(row.unseen);
    }

    #[test]
    fn a_head_outside_the_loaded_commits_has_no_last_commit() {
        let rows = overview_rows(
            &[worktree("agent", Some(9)), worktree("unborn", None)],
            |_| None,
            &[commit(7, "Something else")],
            &HashSet::new(),
        );
        assert!(rows.iter().all(|row| row.last_commit.is_none()));
        assert!(rows
            .iter()
            .all(|row| !row.unseen && row.divergence.is_none()));
    }
}
