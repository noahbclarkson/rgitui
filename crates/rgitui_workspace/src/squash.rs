//! Turning the graph's selection into an interactive-rebase plan: the range an
//! interactive rebase rewrites ([`plan_rebase`]), and the plan that squashes a
//! multi-selection together ([`plan_squash`]).
//!
//! [`GitProject::rebase_interactive_at`](rgitui_git::GitProject::rebase_interactive_at)
//! accepts a plan only when its commit set is *exactly* HEAD's contiguous
//! first-parent range `base..HEAD`, and hard-fails otherwise — it derives the
//! range from HEAD itself rather than from the plan, so a cross-branch or stale
//! plan cannot replay commits from an unrelated branch. The commit graph, on the
//! other hand, lists every ref in date order, so a plausible-looking selection
//! can easily straddle two branches.
//!
//! Everything here is therefore validated *before* anything is executed, and the
//! rejection carries an actionable message. It is all pure — no gpui, no git2
//! repository — so the rules are unit-tested without a display or a fixture repo.

use git2::Oid;
use gpui::SharedString;
use rgitui_git::{CommitInfo, RebaseEntryAction, RebasePlanEntry, RefLabel};
use rgitui_i18n::t;

use crate::interactive_rebase::{RebaseAction, RebaseEntry};

/// Most commits an interactive rebase offers when nothing is selected and no
/// branch point stops the walk sooner.
const DEFAULT_REBASE_LIMIT: usize = 20;

/// The commits an interactive rebase will rewrite, ready for the dialog.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RebasePlan {
    /// The rewritten commits, newest first, all `pick`.
    pub entries: Vec<RebaseEntry>,
    /// Short id of the commit they are replayed onto, which stays untouched.
    pub base_label: String,
}

/// Why no interactive rebase can be offered for the selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RebaseRejection {
    /// The selected commit is HEAD, so nothing comes after it.
    NothingAfterHead,
    /// The selected commit is not on HEAD's first-parent line, or not loaded.
    NotOnHeadChain(String),
    /// A merge commit sits between the selected commit and HEAD.
    CrossesMerge(String),
    /// The range would have to rewrite the repository's first commit.
    ReachesRootCommit,
    /// HEAD is not among the loaded commits.
    HeadNotLoaded,
}

impl RebaseRejection {
    /// An actionable explanation for a toast.
    pub(crate) fn message(&self) -> SharedString {
        match self {
            RebaseRejection::NothingAfterHead => t!("rebase.reject.nothing_after_head"),
            RebaseRejection::NotOnHeadChain(short_id) => {
                t!("rebase.reject.not_on_branch", commit = short_id.clone())
            }
            RebaseRejection::CrossesMerge(short_id) => {
                t!("rebase.reject.crosses_merge", commit = short_id.clone())
            }
            RebaseRejection::ReachesRootCommit => t!("rebase.reject.root"),
            RebaseRejection::HeadNotLoaded => t!("rebase.reject.head_not_loaded"),
        }
    }
}

/// Whether a commit carries a ref that marks where another line of work starts:
/// any branch, local or remote, or a tag. HEAD's own branch does not count.
fn starts_other_work(commit: &CommitInfo, head_branch: Option<&str>) -> bool {
    commit.refs.iter().any(|label| match label {
        RefLabel::Head => false,
        RefLabel::LocalBranch(name) => Some(name.as_str()) != head_branch,
        RefLabel::RemoteBranch(_) | RefLabel::Tag(_) => true,
    })
}

/// The range an interactive rebase rewrites, as `git rebase -i <base>` would.
///
/// With `target`, the commits *after* it on HEAD's first-parent line: the
/// selected commit is the base and stays as it is. Without one, the commits
/// that belong to this branch alone — HEAD back to, not including, the first
/// commit another branch, a remote branch or a tag points at (where the branch
/// left its parent, or what was already pushed) — capped at
/// [`DEFAULT_REBASE_LIMIT`] and at the first merge.
///
/// The plan is built from HEAD's first-parent chain, never from the graph's
/// date-ordered list of every ref: the rebase layer accepts only that exact
/// range, so a list taken from the graph used to fail as soon as another
/// branch's commit was interleaved.
pub(crate) fn plan_rebase(
    commits: &[CommitInfo],
    head_oid: Oid,
    head_branch: Option<&str>,
    target: Option<Oid>,
) -> Result<RebasePlan, RebaseRejection> {
    let chain = first_parent_chain(commits, head_oid);
    if chain.is_empty() {
        return Err(RebaseRejection::HeadNotLoaded);
    }

    let covered: &[&CommitInfo] = match target {
        Some(target) => {
            let Some(position) = chain.iter().position(|commit| commit.oid == target) else {
                let short_id = commits
                    .iter()
                    .find(|commit| commit.oid == target)
                    .map(|commit| commit.short_id.clone())
                    .unwrap_or_else(|| target.to_string()[..7].to_owned());
                return Err(RebaseRejection::NotOnHeadChain(short_id));
            };
            if position == 0 {
                return Err(RebaseRejection::NothingAfterHead);
            }
            let covered = &chain[..position];
            if let Some(merge) = covered.iter().find(|commit| commit.parent_oids.len() > 1) {
                return Err(RebaseRejection::CrossesMerge(merge.short_id.clone()));
            }
            covered
        }
        None => {
            if chain[0].parent_oids.len() > 1 {
                return Err(RebaseRejection::CrossesMerge(chain[0].short_id.clone()));
            }
            let end = chain
                .iter()
                .enumerate()
                .skip(1)
                .take(DEFAULT_REBASE_LIMIT - 1)
                .find(|(_, commit)| {
                    commit.parent_oids.len() > 1 || starts_other_work(commit, head_branch)
                })
                .map_or(chain.len().min(DEFAULT_REBASE_LIMIT), |(index, _)| index);
            // The repository's first commit has nothing to be replayed onto;
            // when the range runs down to it, it is the base instead.
            let end = if end > 1 && chain[end - 1].parent_oids.is_empty() {
                end - 1
            } else {
                end
            };
            &chain[..end]
        }
    };

    let Some(base_oid) = covered
        .last()
        .and_then(|commit| commit.parent_oids.first())
        .copied()
    else {
        return Err(RebaseRejection::ReachesRootCommit);
    };
    let base_label = commits
        .iter()
        .find(|commit| commit.oid == base_oid)
        .map(|commit| commit.short_id.clone())
        .unwrap_or_else(|| base_oid.to_string()[..7].to_owned());

    Ok(RebasePlan {
        entries: covered
            .iter()
            .map(|commit| RebaseEntry {
                oid: commit.oid.to_string(),
                original_message: commit.summary.clone(),
                author: commit.author.name.clone(),
                action: RebaseAction::Pick,
            })
            .collect(),
        base_label,
    })
}

/// The rebase plan that replaces the message of `target_oid` on HEAD's
/// first-parent line, rewriting it and every commit after it.
///
/// The range must be replayable by the same interactive rebase the dialog
/// uses: no merge commit inside it, and the oldest covered commit needs a
/// parent to replay onto. Other commits are picked unchanged; only the target
/// gets the new message.
pub(crate) fn plan_reword(
    commits: &[CommitInfo],
    head_oid: Oid,
    target_oid: Oid,
    message: &str,
) -> Result<Vec<RebasePlanEntry>, RebaseRejection> {
    let chain = first_parent_chain(commits, head_oid);
    if chain.is_empty() {
        return Err(RebaseRejection::HeadNotLoaded);
    }
    let Some(position) = chain.iter().position(|commit| commit.oid == target_oid) else {
        let short_id = commits
            .iter()
            .find(|commit| commit.oid == target_oid)
            .map(|commit| commit.short_id.clone())
            .unwrap_or_else(|| target_oid.to_string()[..7].to_owned());
        return Err(RebaseRejection::NotOnHeadChain(short_id));
    };
    let covered = &chain[..=position];
    if let Some(merge) = covered.iter().find(|commit| commit.parent_oids.len() > 1) {
        return Err(RebaseRejection::CrossesMerge(merge.short_id.clone()));
    }
    if covered
        .last()
        .and_then(|commit| commit.parent_oids.first())
        .is_none()
    {
        return Err(RebaseRejection::ReachesRootCommit);
    }
    Ok(covered
        .iter()
        .map(|commit| RebasePlanEntry {
            oid: commit.oid.to_string(),
            message: commit.summary.clone(),
            action: if commit.oid == target_oid {
                RebaseEntryAction::RewordMessage(message.to_string())
            } else {
                RebaseEntryAction::Pick
            },
        })
        .collect())
}

/// A validated squash, ready to pre-fill the interactive rebase dialog.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SquashPlan {
    /// Every commit that will be replayed, newest first — the order the dialog
    /// lists them in. Covers HEAD down to the oldest selected commit inclusive.
    pub entries: Vec<RebaseEntry>,
    /// Short id of the commit the range is replayed onto, for the dialog's title.
    pub base_label: String,
}

/// Why a selection cannot be squashed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SquashRejection {
    /// Fewer than two distinct commits are selected.
    TooFewSelected(usize),
    /// At least one selected commit is not on HEAD's first-parent chain.
    NotOnHeadChain,
    /// The selected commits are all on HEAD's chain but skip one in between.
    NotContiguous,
    /// A merge commit sits inside the range that would be rewritten.
    CrossesMerge(String),
    /// The range reaches the first commit in the repository, which has no parent
    /// to rebase onto.
    ReachesRootCommit,
}

impl SquashRejection {
    /// An actionable, user-facing explanation for a toast.
    pub(crate) fn message(&self) -> SharedString {
        match self {
            SquashRejection::TooFewSelected(_) => t!("squash.reject.too_few"),
            SquashRejection::NotOnHeadChain => t!("squash.reject.other_branch"),
            SquashRejection::NotContiguous => t!("squash.reject.gap"),
            SquashRejection::CrossesMerge(short_id) => {
                t!("squash.reject.merge", commit = short_id)
            }
            SquashRejection::ReachesRootCommit => t!("squash.reject.first_commit"),
        }
    }
}

/// HEAD's first-parent chain, newest first, restricted to the loaded commits.
///
/// Stops at the first commit the graph has not loaded: the plan may only name
/// commits that are actually on screen, and the rebase layer would reject a plan
/// referring to anything else anyway.
fn first_parent_chain(commits: &[CommitInfo], head_oid: Oid) -> Vec<&CommitInfo> {
    let mut chain: Vec<&CommitInfo> = Vec::new();
    let mut next = Some(head_oid);
    while let Some(oid) = next {
        let Some(commit) = commits.iter().find(|commit| commit.oid == oid) else {
            break;
        };
        chain.push(commit);
        // A history longer than the list it is drawn from means the parent links
        // loop; bail rather than spinning on the UI thread.
        if chain.len() > commits.len() {
            break;
        }
        next = commit.parent_oids.first().copied();
    }
    chain
}

/// Builds the plan that squashes `selected` together, or explains why it cannot.
///
/// `commits` is the graph's display list (date-ordered, every ref), `head_oid`
/// the commit the branch is actually on. On success the plan replays HEAD down to
/// the oldest selected commit: the oldest selected commit stays a `pick` and the
/// rest of the selection becomes `squash`, because git melds a `squash` into the
/// todo line above it. Commits newer than the selection are replayed unchanged.
pub(crate) fn plan_squash(
    commits: &[CommitInfo],
    head_oid: Oid,
    selected: &[Oid],
) -> Result<SquashPlan, SquashRejection> {
    if selected.len() < 2 {
        return Err(SquashRejection::TooFewSelected(selected.len()));
    }

    let chain = first_parent_chain(commits, head_oid);
    let mut positions = Vec::with_capacity(selected.len());
    for oid in selected {
        let Some(position) = chain.iter().position(|commit| commit.oid == *oid) else {
            return Err(SquashRejection::NotOnHeadChain);
        };
        positions.push(position);
    }
    positions.sort_unstable();
    positions.dedup();
    if positions.len() < 2 {
        return Err(SquashRejection::TooFewSelected(positions.len()));
    }

    // The chain runs newest first, so the smallest position is the newest commit.
    let newest = positions[0];
    let oldest = positions[positions.len() - 1];
    if oldest - newest + 1 != positions.len() {
        return Err(SquashRejection::NotContiguous);
    }

    let covered = &chain[..=oldest];
    if let Some(merge) = covered
        .iter()
        .find(|commit| commit.parent_oids.len() > 1)
        .map(|commit| commit.short_id.clone())
    {
        return Err(SquashRejection::CrossesMerge(merge));
    }
    let base_oid = covered
        .last()
        .and_then(|commit| commit.parent_oids.first())
        .copied();
    let Some(base_oid) = base_oid else {
        return Err(SquashRejection::ReachesRootCommit);
    };

    let entries = covered
        .iter()
        .enumerate()
        .map(|(position, commit)| RebaseEntry {
            oid: commit.oid.to_string(),
            original_message: commit.summary.clone(),
            author: commit.author.name.clone(),
            // The oldest selected commit carries the squash, so it stays a pick.
            action: if position >= newest && position < oldest {
                RebaseAction::Squash
            } else {
                RebaseAction::Pick
            },
        })
        .collect();

    // The base itself is usually loaded, which gives a nicer label than an abbrev
    // of the raw OID; fall back to that when it is out of the loaded window.
    let base_label = commits
        .iter()
        .find(|commit| commit.oid == base_oid)
        .map(|commit| commit.short_id.clone())
        .unwrap_or_else(|| base_oid.to_string()[..7].to_owned());

    Ok(SquashPlan {
        entries,
        base_label,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rgitui_git::{RefLabel, Signature};

    fn oid(byte: u8) -> Oid {
        let mut bytes = [0_u8; 20];
        bytes[0] = byte;
        Oid::from_bytes(&bytes).unwrap()
    }

    fn commit(id: u8, parents: &[u8]) -> CommitInfo {
        CommitInfo {
            oid: oid(id),
            short_id: format!("{id:07x}"),
            summary: format!("Commit {id}"),
            message: format!("Commit {id}"),
            author: Signature {
                name: "Test".to_owned(),
                email: "test@example.com".to_owned(),
            },
            committer: Signature {
                name: "Test".to_owned(),
                email: "test@example.com".to_owned(),
            },
            co_authors: Vec::new(),
            time: Utc::now(),
            parent_oids: parents.iter().map(|parent| oid(*parent)).collect(),
            refs: Vec::new(),
            is_signed: false,
        }
    }

    /// A linear branch: 5 (HEAD) -> 4 -> 3 -> 2 -> 1, plus a root commit 0 so the
    /// range never runs off the end of history.
    fn linear_history() -> Vec<CommitInfo> {
        vec![
            commit(5, &[4]),
            commit(4, &[3]),
            commit(3, &[2]),
            commit(2, &[1]),
            commit(1, &[0]),
            commit(0, &[]),
        ]
    }

    fn actions(plan: &SquashPlan) -> Vec<(&str, &RebaseAction)> {
        plan.entries
            .iter()
            .map(|entry| (entry.oid.as_str(), &entry.action))
            .collect()
    }

    #[test]
    fn three_of_five_commits_squash_into_the_oldest_selected() {
        let commits = linear_history();
        // Select 4, 3 and 2 — the middle of the branch, with 5 newer than them.
        let plan = plan_squash(&commits, oid(5), &[oid(4), oid(3), oid(2)])
            .expect("a contiguous run on HEAD's chain is squashable");

        // The plan covers HEAD down to the oldest selected commit, newest first.
        assert_eq!(
            actions(&plan),
            vec![
                (oid(5).to_string().as_str(), &RebaseAction::Pick),
                (oid(4).to_string().as_str(), &RebaseAction::Squash),
                (oid(3).to_string().as_str(), &RebaseAction::Squash),
                // `squash` melds into the line above, so the oldest selected
                // commit stays the pick that carries the others.
                (oid(2).to_string().as_str(), &RebaseAction::Pick),
            ]
        );
        // Nothing older than the selection is replayed.
        assert_eq!(plan.entries.len(), 4);
        // Replayed onto the parent of the oldest covered commit.
        assert_eq!(plan.base_label, commits[4].short_id);
    }

    #[test]
    fn selecting_the_two_newest_commits_squashes_them_alone() {
        let commits = linear_history();
        let plan = plan_squash(&commits, oid(5), &[oid(5), oid(4)]).expect("squashable");
        assert_eq!(
            actions(&plan),
            vec![
                (oid(5).to_string().as_str(), &RebaseAction::Squash),
                (oid(4).to_string().as_str(), &RebaseAction::Pick),
            ]
        );
    }

    #[test]
    fn the_selection_order_does_not_matter() {
        let commits = linear_history();
        let ascending = plan_squash(&commits, oid(5), &[oid(2), oid(3), oid(4)]).unwrap();
        let descending = plan_squash(&commits, oid(5), &[oid(4), oid(3), oid(2)]).unwrap();
        assert_eq!(ascending, descending);
    }

    #[test]
    fn a_gap_in_the_selection_is_rejected() {
        let commits = linear_history();
        // 4 and 2 are on the chain but 3 sits between them.
        assert_eq!(
            plan_squash(&commits, oid(5), &[oid(4), oid(2)]),
            Err(SquashRejection::NotContiguous)
        );
    }

    #[test]
    fn fewer_than_two_commits_cannot_be_squashed() {
        let commits = linear_history();
        assert_eq!(
            plan_squash(&commits, oid(5), &[oid(4)]),
            Err(SquashRejection::TooFewSelected(1))
        );
        assert_eq!(
            plan_squash(&commits, oid(5), &[]),
            Err(SquashRejection::TooFewSelected(0))
        );
        // The same commit twice is still one commit.
        assert_eq!(
            plan_squash(&commits, oid(5), &[oid(4), oid(4)]),
            Err(SquashRejection::TooFewSelected(1))
        );
    }

    /// The graph is date-ordered across every ref, so a run of adjacent *rows*
    /// can easily include a commit from another branch.
    #[test]
    fn a_commit_from_another_branch_is_rejected() {
        // 5 (HEAD) -> 4 -> 1, and 9 -> 1 on a side branch that the date order
        // interleaves between 5 and 4.
        let commits = vec![
            commit(5, &[4]),
            commit(9, &[1]),
            commit(4, &[1]),
            commit(1, &[0]),
            commit(0, &[]),
        ];
        assert_eq!(
            plan_squash(&commits, oid(5), &[oid(5), oid(9)]),
            Err(SquashRejection::NotOnHeadChain)
        );
        // Its own two commits are fine, because both are on HEAD's chain.
        assert!(plan_squash(&commits, oid(5), &[oid(5), oid(4)]).is_ok());
    }

    #[test]
    fn a_commit_that_is_not_loaded_is_rejected() {
        let commits = linear_history();
        assert_eq!(
            plan_squash(&commits, oid(5), &[oid(4), oid(42)]),
            Err(SquashRejection::NotOnHeadChain)
        );
    }

    #[test]
    fn a_merge_inside_the_replayed_range_is_rejected() {
        // 5 (HEAD) is a merge of 4 and 9; squashing 3 into 2 would have to replay
        // it, which `git rebase -i` would flatten.
        let commits = vec![
            commit(5, &[4, 9]),
            commit(9, &[3]),
            commit(4, &[3]),
            commit(3, &[2]),
            commit(2, &[1]),
            commit(1, &[]),
        ];
        assert_eq!(
            plan_squash(&commits, oid(5), &[oid(3), oid(2)]),
            Err(SquashRejection::CrossesMerge(commits[0].short_id.clone()))
        );
    }

    #[test]
    fn a_range_reaching_the_root_commit_is_rejected() {
        let commits = vec![commit(3, &[2]), commit(2, &[1]), commit(1, &[])];
        assert_eq!(
            plan_squash(&commits, oid(3), &[oid(2), oid(1)]),
            Err(SquashRejection::ReachesRootCommit)
        );
    }

    /// The base is only a label, so an unloaded parent must not fail the plan.
    #[test]
    fn an_unloaded_base_falls_back_to_the_abbreviated_oid() {
        // The parent of commit 1 is not in the list.
        let commits = vec![commit(3, &[2]), commit(2, &[1]), commit(1, &[7])];
        let plan = plan_squash(&commits, oid(3), &[oid(2), oid(1)]).unwrap();
        assert_eq!(plan.base_label, oid(7).to_string()[..7]);
    }

    /// The plan must match what `rebase_interactive` recomputes from HEAD: exactly
    /// the last N first-parent commits, one entry each, no duplicates.
    #[test]
    fn the_plan_matches_heads_first_parent_range_exactly() {
        let commits = linear_history();
        let plan = plan_squash(&commits, oid(5), &[oid(3), oid(2)]).unwrap();

        let expected: Vec<String> = [5_u8, 4, 3, 2]
            .iter()
            .map(|id| oid(*id).to_string())
            .collect();
        let planned: Vec<String> = plan.entries.iter().map(|e| e.oid.clone()).collect();
        assert_eq!(planned, expected);
    }

    #[test]
    fn a_refs_label_on_head_does_not_affect_the_plan() {
        // The chain is walked from the OID, not from the HEAD ref label.
        let mut commits = linear_history();
        commits[2].refs = vec![RefLabel::Head];
        let plan = plan_squash(&commits, oid(5), &[oid(5), oid(4)]).unwrap();
        assert_eq!(plan.entries.len(), 2);
    }

    // ── plan_reword ──────────────────────────────────────────────

    #[test]
    fn rewording_head_rewrites_only_head() {
        let commits = linear_history();
        let plan = plan_reword(&commits, oid(5), oid(5), "new message").unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].oid, oid(5).to_string());
        assert!(matches!(
            &plan[0].action,
            RebaseEntryAction::RewordMessage(message) if message == "new message"
        ));
    }

    #[test]
    fn rewording_an_older_commit_picks_the_newer_ones() {
        let commits = linear_history();
        let plan = plan_reword(&commits, oid(5), oid(3), "new message").unwrap();
        let oids: Vec<_> = plan.iter().map(|entry| entry.oid.as_str()).collect();
        assert_eq!(
            oids,
            [
                oid(5).to_string().as_str(),
                oid(4).to_string().as_str(),
                oid(3).to_string().as_str(),
            ]
        );
        assert!(matches!(plan[0].action, RebaseEntryAction::Pick));
        assert!(matches!(plan[1].action, RebaseEntryAction::Pick));
        assert!(matches!(
            &plan[2].action,
            RebaseEntryAction::RewordMessage(_)
        ));
    }

    #[test]
    fn rewording_a_commit_off_the_branch_or_across_a_merge_is_refused() {
        let mut commits = linear_history();
        commits.insert(1, commit(9, &[3]));
        assert!(matches!(
            plan_reword(&commits, oid(5), oid(9), "x"),
            Err(RebaseRejection::NotOnHeadChain(_))
        ));

        let merge = vec![
            commit(5, &[4]),
            commit(4, &[3, 8]),
            commit(3, &[2]),
            commit(2, &[1]),
            commit(1, &[]),
        ];
        assert!(matches!(
            plan_reword(&merge, oid(5), oid(2), "x"),
            Err(RebaseRejection::CrossesMerge(_))
        ));
    }

    #[test]
    fn rewording_the_root_commit_is_refused() {
        let commits = vec![commit(1, &[])];
        assert!(matches!(
            plan_reword(&commits, oid(1), oid(1), "x"),
            Err(RebaseRejection::ReachesRootCommit)
        ));
    }

    // ── plan_rebase ──────────────────────────────────────────────

    fn oids(plan: &RebasePlan) -> Vec<String> {
        plan.entries.iter().map(|entry| entry.oid.clone()).collect()
    }

    #[test]
    fn a_selected_commit_is_the_base_and_only_newer_commits_are_rewritten() {
        let commits = linear_history();
        let plan = plan_rebase(&commits, oid(5), None, Some(oid(3))).unwrap();
        assert_eq!(oids(&plan), vec![oid(5).to_string(), oid(4).to_string()]);
        assert_eq!(plan.base_label, commits[2].short_id);
    }

    #[test]
    fn selecting_head_leaves_nothing_to_rebase() {
        let commits = linear_history();
        assert_eq!(
            plan_rebase(&commits, oid(5), None, Some(oid(5))),
            Err(RebaseRejection::NothingAfterHead)
        );
    }

    #[test]
    fn a_commit_on_another_branch_is_not_a_base() {
        // 9 is a side branch off 3; HEAD is 5.
        let mut commits = linear_history();
        commits.insert(1, commit(9, &[3]));
        assert_eq!(
            plan_rebase(&commits, oid(5), None, Some(oid(9))),
            Err(RebaseRejection::NotOnHeadChain(commits[1].short_id.clone()))
        );
    }

    /// The old palette route took the newest twenty commits of the date-ordered
    /// list, side branches included, which the rebase layer then refused.
    #[test]
    fn interleaved_commits_from_other_branches_never_enter_the_plan() {
        let mut commits = linear_history();
        commits.insert(1, commit(9, &[3]));
        let plan = plan_rebase(&commits, oid(5), None, Some(oid(2))).unwrap();
        assert_eq!(
            oids(&plan),
            vec![oid(5).to_string(), oid(4).to_string(), oid(3).to_string()]
        );
    }

    #[test]
    fn without_a_selection_the_branch_stops_at_the_next_ref() {
        let mut commits = linear_history();
        commits[0].refs = vec![RefLabel::Head, RefLabel::LocalBranch("topic".into())];
        commits[2].refs = vec![RefLabel::LocalBranch("main".into())];
        let plan = plan_rebase(&commits, oid(5), Some("topic"), None).unwrap();
        assert_eq!(oids(&plan), vec![oid(5).to_string(), oid(4).to_string()]);
        assert_eq!(plan.base_label, commits[2].short_id);
    }

    #[test]
    fn without_a_selection_already_pushed_commits_are_left_alone() {
        let mut commits = linear_history();
        commits[1].refs = vec![RefLabel::RemoteBranch("origin/topic".into())];
        let plan = plan_rebase(&commits, oid(5), Some("topic"), None).unwrap();
        assert_eq!(oids(&plan), vec![oid(5).to_string()]);
    }

    #[test]
    fn without_a_selection_the_default_is_capped() {
        let mut commits: Vec<CommitInfo> =
            (1..=40_u8).rev().map(|id| commit(id, &[id - 1])).collect();
        commits.push(commit(0, &[]));
        let plan = plan_rebase(&commits, oid(40), None, None).unwrap();
        assert_eq!(plan.entries.len(), DEFAULT_REBASE_LIMIT);
    }

    #[test]
    fn a_merge_between_the_selection_and_head_is_refused() {
        let commits = vec![
            commit(5, &[4]),
            commit(4, &[3, 8]),
            commit(3, &[2]),
            commit(2, &[1]),
            commit(1, &[]),
        ];
        assert_eq!(
            plan_rebase(&commits, oid(5), None, Some(oid(2))),
            Err(RebaseRejection::CrossesMerge(commits[1].short_id.clone()))
        );
        // The default stops short of the merge instead.
        let plan = plan_rebase(&commits, oid(5), None, None).unwrap();
        assert_eq!(oids(&plan), vec![oid(5).to_string()]);
    }

    #[test]
    fn rewriting_the_root_commit_is_refused() {
        let commits = vec![commit(1, &[])];
        assert_eq!(
            plan_rebase(&commits, oid(1), None, None),
            Err(RebaseRejection::ReachesRootCommit)
        );
    }

    #[test]
    fn a_branch_that_runs_down_to_the_first_commit_is_replayed_onto_it() {
        let commits = vec![commit(3, &[2]), commit(2, &[1]), commit(1, &[])];
        let plan = plan_rebase(&commits, oid(3), None, None).expect("a plan");
        assert_eq!(oids(&plan), vec![oid(3).to_string(), oid(2).to_string()]);
        assert_eq!(plan.base_label, commits[2].short_id);
    }

    #[test]
    fn every_rebase_rejection_explains_itself() {
        for rejection in [
            RebaseRejection::NothingAfterHead,
            RebaseRejection::NotOnHeadChain("abc1234".into()),
            RebaseRejection::CrossesMerge("abc1234".into()),
            RebaseRejection::ReachesRootCommit,
            RebaseRejection::HeadNotLoaded,
        ] {
            assert!(!rejection.message().is_empty(), "{rejection:?}");
        }
    }

    #[test]
    fn every_rejection_explains_itself() {
        for rejection in [
            SquashRejection::TooFewSelected(1),
            SquashRejection::NotOnHeadChain,
            SquashRejection::NotContiguous,
            SquashRejection::CrossesMerge("abc1234".to_owned()),
            SquashRejection::ReachesRootCommit,
        ] {
            let message = rejection.message();
            assert!(message.ends_with('.'), "{message}");
            assert!(!message.contains("  "), "double space in {message}");
        }
    }
}
