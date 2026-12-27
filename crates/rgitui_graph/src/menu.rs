//! What the commit graph's right-click menu offers for a commit.
//!
//! The entries follow the commit and the checkout they would act on: a branch
//! on the commit is offered by name, so checking it out does not detach HEAD,
//! and what could only fail or do nothing there is left out.

use gpui::SharedString;
use rgitui_git::{CommitInfo, RefLabel, ResetMode};
use rgitui_i18n::t;
use rgitui_ui::IconName;

use crate::refs::RowRef;
use crate::GraphViewEvent;

/// How many of the branches on one commit are offered. A commit rarely has
/// more, and the sidebar lists them all.
const MAX_BRANCHES: usize = 3;
/// Longest branch name an entry spells out, so a generated name does not make
/// the menu as wide as the window.
const MAX_NAME_CHARS: usize = 36;
/// Smallest selection a squash can meld: fewer commits than this and there is
/// nothing to squash into.
const MIN_SQUASH_SELECTION: usize = 2;

/// What a menu entry does when clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GraphMenuAction {
    CheckoutBranch(String),
    MergeBranch(String),
    Checkout,
    CreateBranch,
    CreateTag,
    CherryPick,
    Revert,
    BisectGood,
    BisectBad,
    Reset(ResetMode),
    InteractiveRebase,
    ChangeMessage,
    SquashSelected,
    CopySha,
    CopyMessage,
    CopyAuthor,
    CopyDate,
    ViewOnGithub,
}

impl GraphMenuAction {
    /// The event the entry emits, bound to the commit the menu was opened on.
    pub(crate) fn event(self, commit: &CommitInfo) -> GraphViewEvent {
        let oid = commit.oid;
        match self {
            Self::CheckoutBranch(branch) => GraphViewEvent::CheckoutBranch(branch),
            Self::MergeBranch(branch) => GraphViewEvent::MergeBranch(branch),
            Self::Checkout => GraphViewEvent::CheckoutCommit(oid),
            Self::CreateBranch => GraphViewEvent::CreateBranchAtCommit(oid),
            Self::CreateTag => GraphViewEvent::CreateTagAtCommit(oid),
            Self::CherryPick => GraphViewEvent::CherryPick(oid),
            Self::Revert => GraphViewEvent::RevertCommit(oid),
            Self::BisectGood => GraphViewEvent::BisectGood(oid),
            Self::BisectBad => GraphViewEvent::BisectBad(oid),
            Self::Reset(mode) => GraphViewEvent::ResetToCommit(oid, mode),
            Self::InteractiveRebase => GraphViewEvent::InteractiveRebase(oid),
            Self::ChangeMessage => GraphViewEvent::ChangeCommitMessage(oid),
            Self::SquashSelected => GraphViewEvent::SquashSelected,
            Self::CopySha => GraphViewEvent::CopyCommitSha(oid.to_string()),
            Self::CopyMessage => GraphViewEvent::CopyCommitMessage(commit.message.clone()),
            Self::CopyAuthor => GraphViewEvent::CopyAuthorName(commit.author.name.clone()),
            Self::CopyDate => GraphViewEvent::CopyDate(copied_date(&commit.time)),
            Self::ViewOnGithub => GraphViewEvent::ViewOnGithub(oid),
        }
    }
}

/// `time` in the user's time zone, as the graph shows it, with the zone's
/// offset so that it still names one moment once pasted elsewhere.
fn copied_date(time: &chrono::DateTime<chrono::Utc>) -> String {
    time.with_timezone(&chrono::Local)
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// One entry of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GraphMenuItem {
    pub(crate) label: SharedString,
    pub(crate) icon: IconName,
    pub(crate) action: GraphMenuAction,
    /// Drawn in the error colour, because it discards work or, for a bisect,
    /// condemns the commit.
    pub(crate) destructive: bool,
}

fn item(label: SharedString, icon: IconName, action: GraphMenuAction) -> GraphMenuItem {
    GraphMenuItem {
        label,
        icon,
        action,
        destructive: false,
    }
}

fn destructive(label: SharedString, icon: IconName, action: GraphMenuAction) -> GraphMenuItem {
    GraphMenuItem {
        destructive: true,
        ..item(label, icon, action)
    }
}

/// The state the menu is built from: the commit it was opened on, and the
/// checkout in view, which is what its entries act on.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct MenuContext<'a> {
    /// The refs on the commit, as its row shows them.
    pub(crate) refs: &'a [RowRef],
    /// The branch the checkout is on, `None` while HEAD is detached.
    pub(crate) current_branch: Option<&'a str>,
    /// Whether the checkout is on this commit.
    pub(crate) is_head: bool,
    pub(crate) selected_commits: usize,
    /// Judging a commit is only offered while a bisect is asking about one.
    pub(crate) bisecting: bool,
    /// Whether a remote is on GitHub, where the commit can be looked at.
    pub(crate) on_github: bool,
    /// Whether no remote-tracking branch reaches this commit, so rewriting
    /// its message has not changed anything remote side.
    pub(crate) unpushed: bool,
}

impl MenuContext<'_> {
    /// The branches on the commit other than the one checked out.
    fn branches(&self) -> impl Iterator<Item = &str> {
        self.refs
            .iter()
            .filter_map(|row_ref| match &row_ref.label.label {
                RefLabel::LocalBranch(name) | RefLabel::RemoteBranch(name) => Some(name.as_str()),
                RefLabel::Head | RefLabel::Tag(_) => None,
            })
            .filter(|name| Some(*name) != self.current_branch)
            .take(MAX_BRANCHES)
    }

    /// The menu's groups, top to bottom, with a separator between each. None
    /// of them is empty.
    ///
    /// "Squash selected commits" appears once there are two commits to meld;
    /// the rest of its rules — a contiguous run on HEAD's own first-parent
    /// chain, no merge commit in the way — belong to the workspace, which
    /// refuses a selection that breaks them in the same words the
    /// `graph::SquashSelected` keystroke does.
    pub(crate) fn groups(&self) -> Vec<Vec<GraphMenuItem>> {
        let current = shorten(self.current_branch.unwrap_or("HEAD"));
        let mut branches = Vec::new();
        for branch in self.branches() {
            branches.push(item(
                t!("graph.menu.checkout_branch", branch = shorten(branch)),
                IconName::Check,
                GraphMenuAction::CheckoutBranch(branch.to_owned()),
            ));
            // A branch on HEAD's own commit has nothing to bring in.
            if !self.is_head {
                branches.push(item(
                    t!(
                        "graph.menu.merge_branch",
                        branch = shorten(branch),
                        current = current.clone()
                    ),
                    IconName::GitMerge,
                    GraphMenuAction::MergeBranch(branch.to_owned()),
                ));
            }
        }

        let mut start_here = Vec::new();
        if !self.is_head {
            start_here.push(item(
                t!("graph.menu.checkout"),
                IconName::Check,
                GraphMenuAction::Checkout,
            ));
        }
        start_here.push(item(
            t!("graph.menu.create_branch"),
            IconName::GitBranch,
            GraphMenuAction::CreateBranch,
        ));
        start_here.push(item(
            t!("graph.menu.create_tag"),
            IconName::Tag,
            GraphMenuAction::CreateTag,
        ));

        let mut apply = Vec::new();
        if !self.is_head {
            apply.push(item(
                t!("graph.menu.cherry_pick"),
                IconName::GitCommit,
                GraphMenuAction::CherryPick,
            ));
        }
        apply.push(item(
            t!("graph.menu.revert"),
            IconName::Undo,
            GraphMenuAction::Revert,
        ));

        let mut judge = Vec::new();
        if self.bisecting {
            judge.push(item(
                t!("graph.menu.bisect_good"),
                IconName::Check,
                GraphMenuAction::BisectGood,
            ));
            judge.push(destructive(
                t!("graph.menu.bisect_bad"),
                IconName::X,
                GraphMenuAction::BisectBad,
            ));
        }

        let mut rewrite = Vec::new();
        if self.unpushed {
            rewrite.push(item(
                t!("graph.menu.change_message"),
                IconName::Edit,
                GraphMenuAction::ChangeMessage,
            ));
        }
        if self.selected_commits >= MIN_SQUASH_SELECTION {
            rewrite.push(item(
                t!("graph.menu.squash"),
                IconName::GitMerge,
                GraphMenuAction::SquashSelected,
            ));
        }
        if !self.is_head {
            rewrite.push(item(
                t!("graph.menu.rebase_from_here"),
                IconName::GitMerge,
                GraphMenuAction::InteractiveRebase,
            ));
            // On HEAD itself this moves nothing and keeps everything.
            rewrite.push(item(
                t!("graph.menu.reset_soft", branch = current.clone()),
                IconName::Undo,
                GraphMenuAction::Reset(ResetMode::Soft),
            ));
        }
        rewrite.push(item(
            t!("graph.menu.reset_mixed", branch = current.clone()),
            IconName::Undo,
            GraphMenuAction::Reset(ResetMode::Mixed),
        ));
        rewrite.push(destructive(
            t!("graph.menu.reset_hard", branch = current),
            IconName::Trash,
            GraphMenuAction::Reset(ResetMode::Hard),
        ));

        let mut look = vec![
            item(
                t!("graph.menu.copy_sha"),
                IconName::Copy,
                GraphMenuAction::CopySha,
            ),
            item(
                t!("graph.menu.copy_msg"),
                IconName::Edit,
                GraphMenuAction::CopyMessage,
            ),
            item(
                t!("graph.menu.copy_author"),
                IconName::User,
                GraphMenuAction::CopyAuthor,
            ),
            item(
                t!("graph.menu.copy_date"),
                IconName::Clock,
                GraphMenuAction::CopyDate,
            ),
        ];
        if self.on_github {
            look.push(item(
                t!("graph.menu.view_github"),
                IconName::ExternalLink,
                GraphMenuAction::ViewOnGithub,
            ));
        }

        [branches, start_here, apply, judge, rewrite, look]
            .into_iter()
            .filter(|group| !group.is_empty())
            .collect()
    }
}

/// `name` cut in the middle when it is too long for an entry: the start says
/// whose branch it is and the end which.
fn shorten(name: &str) -> String {
    let count = name.chars().count();
    if count <= MAX_NAME_CHARS {
        return name.to_owned();
    }
    let kept = MAX_NAME_CHARS - 1;
    let start: String = name.chars().take(kept / 2).collect();
    let end: String = name.chars().skip(count - (kept - kept / 2)).collect();
    format!("{start}…{end}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refs::ordered_row_refs;

    fn actions(context: &MenuContext<'_>) -> Vec<GraphMenuAction> {
        context
            .groups()
            .into_iter()
            .flatten()
            .map(|item| item.action)
            .collect()
    }

    fn on_another_commit(refs: &[RowRef]) -> MenuContext<'_> {
        MenuContext {
            refs,
            current_branch: Some("main"),
            selected_commits: 1,
            ..Default::default()
        }
    }

    #[test]
    fn a_branch_on_the_commit_is_offered_by_name_before_the_commit() {
        let refs = ordered_row_refs(
            &[
                RefLabel::RemoteBranch("origin/feature".into()),
                RefLabel::Tag("v1".into()),
                RefLabel::LocalBranch("feature".into()),
                RefLabel::RemoteBranch("fork/other".into()),
            ],
            Some("main"),
            false,
        );
        let groups = on_another_commit(&refs).groups();
        let labels: Vec<_> = groups[0].iter().map(|item| item.label.as_ref()).collect();
        assert_eq!(
            labels,
            [
                "Checkout feature",
                "Merge feature into main",
                "Checkout fork/other",
                "Merge fork/other into main",
            ]
        );
        assert_eq!(groups[1][0].action, GraphMenuAction::Checkout);
    }

    #[test]
    fn nothing_that_would_do_nothing_is_offered_on_head() {
        let refs = ordered_row_refs(
            &[
                RefLabel::Head,
                RefLabel::LocalBranch("main".into()),
                RefLabel::LocalBranch("same-place".into()),
            ],
            Some("main"),
            false,
        );
        let context = MenuContext {
            is_head: true,
            ..on_another_commit(&refs)
        };
        let actions = actions(&context);
        assert_eq!(
            actions[0],
            GraphMenuAction::CheckoutBranch("same-place".into())
        );
        for action in [
            GraphMenuAction::Checkout,
            GraphMenuAction::CherryPick,
            GraphMenuAction::MergeBranch("same-place".into()),
            GraphMenuAction::CheckoutBranch("main".into()),
            GraphMenuAction::InteractiveRebase,
            GraphMenuAction::Reset(ResetMode::Soft),
        ] {
            assert!(!actions.contains(&action), "{action:?} offered on HEAD");
        }
        assert!(actions.contains(&GraphMenuAction::Revert));
    }

    #[test]
    fn changing_the_message_is_offered_only_for_unpushed_commits() {
        for unpushed in [false, true] {
            let context = MenuContext {
                unpushed,
                ..on_another_commit(&[])
            };
            assert_eq!(
                actions(&context).contains(&GraphMenuAction::ChangeMessage),
                unpushed
            );
        }
    }

    #[test]
    fn squash_is_offered_only_once_two_commits_are_selected() {
        for (selected_commits, offered) in [(0, false), (1, false), (2, true), (5, true)] {
            let context = MenuContext {
                selected_commits,
                ..on_another_commit(&[])
            };
            assert_eq!(
                actions(&context).contains(&GraphMenuAction::SquashSelected),
                offered,
                "{selected_commits} commit(s) selected"
            );
        }
    }

    #[test]
    fn commits_are_judged_only_while_bisecting() {
        let judging = |bisecting| {
            let context = MenuContext {
                bisecting,
                ..on_another_commit(&[])
            };
            let actions = actions(&context);
            [GraphMenuAction::BisectGood, GraphMenuAction::BisectBad]
                .iter()
                .all(|action| actions.contains(action))
        };
        assert!(!judging(false));
        assert!(judging(true));
    }

    #[test]
    fn github_is_offered_only_with_a_remote_there() {
        for on_github in [false, true] {
            let context = MenuContext {
                on_github,
                ..on_another_commit(&[])
            };
            assert_eq!(
                actions(&context).contains(&GraphMenuAction::ViewOnGithub),
                on_github
            );
        }
    }

    /// Only the reset that throws changes away is drawn as dangerous, and each
    /// says which branch moves.
    #[test]
    fn every_way_to_reset_names_the_branch_and_what_it_keeps() {
        let resets: Vec<_> = on_another_commit(&[])
            .groups()
            .into_iter()
            .flatten()
            .filter_map(|item| match item.action {
                GraphMenuAction::Reset(mode) => Some((mode, item.destructive, item.label)),
                _ => None,
            })
            .collect();
        let modes: Vec<_> = resets.iter().map(|reset| (reset.0, reset.1)).collect();
        assert_eq!(
            modes,
            [
                (ResetMode::Soft, false),
                (ResetMode::Mixed, false),
                (ResetMode::Hard, true),
            ]
        );
        assert!(resets.iter().all(|reset| reset.2.contains("main")));

        let detached = MenuContext {
            current_branch: None,
            ..on_another_commit(&[])
        };
        assert!(detached
            .groups()
            .into_iter()
            .flatten()
            .any(|item| item.label.contains("HEAD")));
    }

    #[test]
    fn no_entry_is_offered_twice() {
        let context = MenuContext {
            selected_commits: 3,
            bisecting: true,
            on_github: true,
            unpushed: true,
            ..on_another_commit(&[])
        };
        let mut seen = Vec::new();
        for action in actions(&context) {
            assert!(!seen.contains(&action), "{action:?} appears twice");
            seen.push(action);
        }
    }

    #[test]
    fn a_long_branch_name_keeps_both_ends() {
        assert_eq!(shorten("feature/short"), "feature/short");
        let long = format!("someone/{}-the-end", "x".repeat(60));
        let short = shorten(&long);
        assert_eq!(short.chars().count(), MAX_NAME_CHARS);
        assert!(short.starts_with("someone/") && short.ends_with("-the-end"));
    }

    #[test]
    fn a_copied_date_names_its_time_zone_and_the_same_moment() {
        let time = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let copied = copied_date(&time);
        let parsed = chrono::DateTime::parse_from_rfc3339(&copied).unwrap();
        assert_eq!(parsed, time);
    }
}
