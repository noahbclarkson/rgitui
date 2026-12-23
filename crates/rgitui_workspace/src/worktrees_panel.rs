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
    canvas, div, px, App, Bounds, ClickEvent, Context, ElementId, EventEmitter, FocusHandle,
    Pixels, Render, ScrollHandle, SharedString, Window,
};
use rgitui_git::{ChangeSummary, CommitInfo, RepoState, WorktreeInfo};
use rgitui_i18n::{t, tp};
use rgitui_theme::{rems_from_px, scaled_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Badge, Button, ButtonSize, ButtonStyle, DiffStat, EmptyState, IconButton, IconName, Indicator,
    Label, LabelSize, Scrollbar, Tooltip,
};

use crate::keymap;
use crate::row_actions::{before_destructive, row_actions};
use crate::time::format_relative_time_abbreviated;
use crate::CommandId;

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

/// A column's width and the least it shrinks to, at the default UI font size.
#[derive(Clone, Copy)]
struct Column {
    width: f32,
    min: f32,
}

const NAME: Column = Column {
    width: 170.0,
    min: 90.0,
};
const BRANCH: Column = Column {
    width: 180.0,
    min: 80.0,
};
const DRIFT: Column = Column {
    width: 80.0,
    min: 80.0,
};
const CHANGES: Column = Column {
    width: 170.0,
    min: 100.0,
};
const EDITED: Column = Column {
    width: 72.0,
    min: 72.0,
};
const STATE: Column = Column {
    width: 110.0,
    min: 80.0,
};
/// The last commit takes what the others leave, and is dropped below this.
const LAST_COMMIT_MIN: f32 = 140.0;
const ROW_HEIGHT: f32 = 30.0;
const COLUMN_GAP: f32 = 8.0;
/// Space around the rows, and inside each one.
const LIST_PADDING: f32 = 4.0;
const ROW_PADDING: f32 = 8.0;
/// The slot of the unseen mark, before the name and before its header.
const MARK_WIDTH: f32 = 8.0;
const MARK_GAP: f32 = 6.0;
const ROW_GROUP: &str = "overview-row";

/// Which of the columns that can go are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Columns {
    drift: bool,
    edited: bool,
    last_commit: bool,
    /// Only while a worktree has an operation in progress.
    state: bool,
}

impl Columns {
    /// The columns that fit in `width`, at the default UI font size. What the
    /// worktree is and what changed in it stay; how far it has drifted goes
    /// first, then when it was edited, then its last commit.
    fn fitting(width: f32, state: bool) -> Self {
        let mut needed = 2.0 * (LIST_PADDING + ROW_PADDING)
            + NAME.width
            + BRANCH.width
            + CHANGES.width
            + 2.0 * COLUMN_GAP;
        if state {
            needed += STATE.width + COLUMN_GAP;
        }
        let mut fits = |column: f32| {
            needed += column + COLUMN_GAP;
            needed <= width
        };
        let last_commit = fits(LAST_COMMIT_MIN);
        let edited = fits(EDITED.width);
        let drift = fits(DRIFT.width);
        Self {
            drift,
            edited,
            last_commit,
            state,
        }
    }
}

pub(crate) struct WorktreesPanel {
    rows: Vec<OverviewRow>,
    /// The branch drift is counted against, for the column header.
    trunk: Option<SharedString>,
    /// The row the keys act on, by path: worktrees come and go.
    selected: Option<PathBuf>,
    /// The panel's width when last drawn.
    width: Pixels,
    scroll: ScrollHandle,
    focus_handle: FocusHandle,
}

impl EventEmitter<WorktreesPanelEvent> for WorktreesPanel {}

impl WorktreesPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            rows: Vec::new(),
            trunk: None,
            selected: None,
            width: px(0.),
            scroll: ScrollHandle::new(),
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

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.rows.iter().position(|row| row.path == *selected)
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(index) {
            self.selected = Some(row.path.clone());
            self.scroll.scroll_to_item(index);
            cx.notify();
        }
    }

    fn dispatch_command(&mut self, cmd: CommandId, _: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.rows.len().checked_sub(1) else {
            cx.propagate();
            return;
        };
        let selected = self.selected_index();
        match cmd {
            CommandId::SelectNext => self.select(selected.map_or(0, |i| (i + 1).min(last)), cx),
            CommandId::SelectPrev => {
                self.select(selected.map_or(last, |i| i.saturating_sub(1)), cx)
            }
            CommandId::SelectFirst => self.select(0, cx),
            CommandId::SelectLast => self.select(last, cx),
            CommandId::Confirm => {
                let row = selected.and_then(|index| self.rows.get(index));
                if let Some(row) = row.filter(|row| !row.is_missing) {
                    cx.emit(WorktreesPanelEvent::Inspect(row.path.clone()));
                }
            }
            _ => cx.propagate(),
        }
    }

    /// The header and every row are this same strip of cells, so the columns
    /// line up however far they have shrunk.
    fn strip() -> gpui::Div {
        div()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .px(px(ROW_PADDING))
            .gap(px(COLUMN_GAP))
    }

    fn cell(column: Column) -> gpui::Div {
        div()
            .w(rems_from_px(column.width))
            .min_w(rems_from_px(column.min))
            .flex_shrink(1.)
            .overflow_hidden()
    }

    fn header(&self, columns: Columns) -> gpui::Div {
        let title = |text: SharedString| {
            Label::new(text)
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .truncate()
        };
        let drift = match &self.trunk {
            Some(trunk) => t!("worktrees.column.drift", trunk = trunk),
            None => t!("worktrees.column.drift_no_trunk"),
        };
        Self::strip()
            .h(rems_from_px(26.))
            .child(
                Self::cell(NAME)
                    .pl(px(MARK_WIDTH + MARK_GAP))
                    .child(title(t!("worktrees.column.worktree"))),
            )
            .child(Self::cell(BRANCH).child(title(t!("worktrees.column.branch"))))
            .when(columns.drift, |el| {
                el.child(Self::cell(DRIFT).child(title(drift)))
            })
            .child(Self::cell(CHANGES).child(title(t!("worktrees.column.changes"))))
            .when(columns.edited, |el| {
                el.child(Self::cell(EDITED).child(title(t!("worktrees.column.edited"))))
            })
            .when(columns.state, |el| {
                el.child(Self::cell(STATE).child(title(t!("worktrees.column.state"))))
            })
            .when(columns.last_commit, |el| {
                el.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(title(t!("worktrees.column.last_commit"))),
                )
            })
    }

    /// What can be done with a worktree. The two that look at its work are in
    /// words.
    fn actions(
        &self,
        index: usize,
        row: &OverviewRow,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let button = |id: &'static str,
                      label: SharedString,
                      tooltip: SharedString,
                      event: WorktreesPanelEvent,
                      cx: &mut Context<Self>| {
            Button::new(ElementId::NamedInteger(id.into(), index as u64), label)
                .size(ButtonSize::Compact)
                .style(ButtonStyle::Subtle)
                .tooltip(tooltip)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(event.clone());
                }))
                .into_any_element()
        };
        let icon = |id: &'static str,
                    icon: IconName,
                    color: Color,
                    tooltip: SharedString,
                    event: WorktreesPanelEvent,
                    cx: &mut Context<Self>| {
            IconButton::new(ElementId::NamedInteger(id.into(), index as u64), icon)
                .size(ButtonSize::Compact)
                .color(color)
                .tooltip(tooltip)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(event.clone());
                }))
                .into_any_element()
        };
        let path = || row.path.clone();
        if row.is_missing {
            return vec![button(
                "overview-prune",
                t!("worktrees.prune"),
                t!("sidebar.worktree.prune_tooltip"),
                WorktreesPanelEvent::Prune,
                cx,
            )];
        }
        let mut actions = vec![
            button(
                "overview-inspect",
                t!("sidebar.worktree.inspect"),
                t!("worktrees.inspect.tooltip"),
                WorktreesPanelEvent::Inspect(path()),
                cx,
            ),
            button(
                "overview-review",
                t!("worktrees.review"),
                t!("sidebar.review_changes"),
                WorktreesPanelEvent::Review(path()),
                cx,
            ),
            icon(
                "overview-terminal",
                IconName::Terminal,
                Color::Muted,
                t!("sidebar.worktree.open_terminal"),
                WorktreesPanelEvent::OpenTerminal(path()),
                cx,
            ),
            icon(
                "overview-editor",
                IconName::ExternalLink,
                Color::Muted,
                t!("sidebar.worktree.open_editor"),
                WorktreesPanelEvent::OpenEditor(path()),
                cx,
            ),
        ];
        if row.branch.is_some() {
            actions.push(icon(
                "overview-pr",
                IconName::GitPullRequest,
                Color::Muted,
                t!("sidebar.worktree.create_pr"),
                WorktreesPanelEvent::CreatePr(path()),
                cx,
            ));
        }
        if !row.is_current {
            actions.push(before_destructive());
            actions.push(icon(
                "overview-remove",
                IconName::Trash,
                Color::Deleted,
                t!("sidebar.remove_worktree.tooltip"),
                WorktreesPanelEvent::Remove(path()),
                cx,
            ));
        }
        actions
    }

    fn row(
        &self,
        index: usize,
        row: &OverviewRow,
        columns: Columns,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let actions = self.actions(index, row, cx);
        let colors = cx.colors();
        let hover = colors.ghost_element_hover;
        let background = colors.panel_background;
        let selected = self.selected.as_ref() == Some(&row.path);
        let selected_background = colors.ghost_element_selected;

        let muted = |text: SharedString| {
            Label::new(text)
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .truncate()
        };
        let none = || muted(SharedString::new_static("—"));

        let name = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(MARK_GAP))
            .child(
                div()
                    .id(ElementId::NamedInteger(
                        "overview-unseen".into(),
                        index as u64,
                    ))
                    .w(px(MARK_WIDTH))
                    .flex_shrink_0()
                    .when(row.unseen, |slot| {
                        slot.tooltip(Tooltip::text(t!("sidebar.worktree.unseen")))
                            .child(Indicator::dot(Color::Accent))
                    }),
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
            None => none(),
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
                .child(div().min_w_0().child(if row.changes.files == 0 {
                    muted(t!("sidebar.worktree.clean"))
                } else {
                    Label::new(tp!("sidebar.worktree.files", row.changes.files))
                        .size(LabelSize::XSmall)
                        .truncate()
                }))
                .when(row.changes.additions + row.changes.deletions > 0, |el| {
                    el.child(div().flex_shrink_0().child(
                        DiffStat::new(row.changes.additions, row.changes.deletions).count_changes(
                            ElementId::NamedInteger("overview-stat".into(), index as u64),
                        ),
                    ))
                })
        };

        let edited = match row.last_modified {
            Some(time) => muted(format_relative_time_abbreviated(time)),
            None => none(),
        };

        let last_commit = match &row.last_commit {
            Some((subject, time)) => div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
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
            None => div().child(none()),
        };

        let path = row.path.clone();
        let missing = row.is_missing;
        Self::strip()
            .id(ElementId::NamedInteger("overview-row".into(), index as u64))
            .group(ROW_GROUP)
            .relative()
            .flex_shrink_0()
            .h(rems_from_px(ROW_HEIGHT))
            .rounded_medium()
            .overflow_hidden()
            .map(|el| {
                if selected {
                    el.bg(selected_background)
                } else {
                    el.hover(move |style| style.bg(hover))
                }
            })
            .tooltip(Tooltip::text(row.path.display().to_string()))
            .cursor_pointer()
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.selected = Some(path.clone());
                this.focus_handle.focus(window, cx);
                cx.notify();
                if event.click_count() == 2 && !missing {
                    cx.emit(WorktreesPanelEvent::Inspect(path.clone()));
                }
            }))
            .child(Self::cell(NAME).child(name))
            .child(Self::cell(BRANCH).child(branch))
            .when(columns.drift, |el| el.child(Self::cell(DRIFT).child(drift)))
            .child(Self::cell(CHANGES).child(changes))
            .when(columns.edited, |el| {
                el.child(Self::cell(EDITED).child(edited))
            })
            .when(columns.state, |el| {
                el.child(Self::cell(STATE).when(!row.state.is_clean(), |cell| {
                    cell.flex()
                        .child(Badge::new(row.state.label().translated()).color(Color::Warning))
                }))
            })
            .when(columns.last_commit, |el| {
                el.child(div().flex_1().min_w_0().child(last_commit))
            })
            .child(row_actions(
                ROW_GROUP,
                background,
                if selected { selected_background } else { hover },
                actions,
            ))
            .into_any_element()
    }
}

impl Render for WorktreesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors();
        let background = colors.panel_background;
        let rule = colors.border_variant;
        let scale = f32::from(scaled_px(1., window.rem_size()));
        let columns = Columns::fitting(
            f32::from(self.width) / scale,
            self.rows.iter().any(|row| !row.state.is_clean()),
        );
        let rows: Vec<gpui::AnyElement> = self
            .rows
            .clone()
            .iter()
            .enumerate()
            .map(|(index, row)| self.row(index, row, columns, cx))
            .collect();
        let panel = cx.weak_entity();
        let width_tracker = canvas(
            move |bounds: Bounds<Pixels>, _: &mut Window, cx: &mut App| {
                panel
                    .update(cx, |this, cx| {
                        if this.width != bounds.size.width {
                            this.width = bounds.size.width;
                            cx.notify();
                        }
                    })
                    .ok();
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        div()
            .id("worktrees-panel")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "WorktreesPanel List",
                    &["Menu"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .relative()
            .v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(background)
            .child(width_tracker)
            .when(!rows.is_empty(), |el| {
                el.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .px(px(LIST_PADDING))
                        .border_b_1()
                        .border_color(rule)
                        .child(self.header(columns)),
                )
            })
            .child(if rows.is_empty() {
                div()
                    .flex_1()
                    .child(EmptyState::new(t!("sidebar.no_worktrees")).icon(IconName::Folder))
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("worktrees-overview-rows")
                            .v_flex()
                            .size_full()
                            .p(px(LIST_PADDING))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .children(rows),
                    )
                    .child(Scrollbar::vertical("worktrees-overview", self.scroll.clone()).overlay())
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

    /// The columns that say least about the work go first as the panel narrows.
    #[test]
    fn columns_are_dropped_as_the_panel_narrows() {
        let dropped = |width| {
            let columns = Columns::fitting(width, false);
            (columns.drift, columns.edited, columns.last_commit)
        };
        assert_eq!(dropped(960.0), (true, true, true));
        assert_eq!(dropped(800.0), (false, true, true));
        assert_eq!(dropped(740.0), (false, false, true));
        assert_eq!(dropped(500.0), (false, false, false));
    }

    #[test]
    fn a_state_column_takes_its_width_from_the_others() {
        assert!(Columns::fitting(880.0, false).drift);
        let with_state = Columns::fitting(880.0, true);
        assert!(with_state.state && !with_state.drift && with_state.last_commit);
    }
}

#[cfg(test)]
mod view_tests {
    use rgitui_test_support::ViewTest;

    use super::*;

    fn row(name: &str) -> OverviewRow {
        OverviewRow {
            path: PathBuf::from(name),
            name: name.to_string().into(),
            branch: None,
            is_current: false,
            is_missing: name == "gone",
            is_locked: false,
            divergence: None,
            changes: ChangeSummary::default(),
            last_modified: None,
            last_commit: None,
            state: RepoState::Clean,
            unseen: false,
        }
    }

    /// The arrow keys pick a row and Enter inspects it, unless its folder is
    /// gone.
    #[test]
    fn the_keyboard_picks_a_worktree_and_opens_it() {
        let mut view = ViewTest::open(|_, cx| {
            rgitui_settings::init_test(cx);
            let mut panel = WorktreesPanel::new(cx);
            panel.set_rows(vec![row("a"), row("gone"), row("b")], None, cx);
            panel
        });
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = opened.clone();
        view.update(|_, _, cx| {
            let panel = cx.entity();
            cx.subscribe(&panel, move |_, _, event: &WorktreesPanelEvent, _| {
                seen.borrow_mut().push(event.clone());
            })
            .detach();
        });
        for command in [
            CommandId::Confirm,
            CommandId::SelectNext,
            CommandId::SelectNext,
            CommandId::Confirm,
            CommandId::SelectNext,
            CommandId::SelectNext,
            CommandId::Confirm,
        ] {
            view.update(|panel, window, cx| panel.dispatch_command(command, window, cx));
        }
        assert_eq!(
            *opened.borrow(),
            [WorktreesPanelEvent::Inspect(PathBuf::from("b"))]
        );
    }
}
