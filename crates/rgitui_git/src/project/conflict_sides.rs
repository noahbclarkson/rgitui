//! What the two sides of a conflict are called: the branch or commit each one
//! came from. "Ours" and "theirs" swap meaning between a merge and a rebase,
//! so the resolver names them instead.

use git2::{Oid, Repository, RepositoryState};

use super::sequencer::{cherry_pick_head, merge_heads};
use crate::types::{ConflictSide, ConflictSides};

/// Name both sides of the operation `repo` is stopped in, as far as its state
/// says. A side that cannot be named, as when a stash was applied, is left
/// empty.
pub(super) fn conflict_sides(repo: &Repository) -> ConflictSides {
    let head = repo.head().ok();
    let head_oid = head.as_ref().and_then(|head| head.target());
    let head_name = head
        .as_ref()
        .filter(|head| head.is_branch())
        .and_then(|head| head.shorthand().ok())
        .map(str::to_string);
    match repo.state() {
        RepositoryState::Rebase
        | RepositoryState::RebaseInteractive
        | RepositoryState::RebaseMerge => rebase_sides(repo, head_oid),
        state => ConflictSides {
            current: side(head_name, head_oid),
            incoming: match state {
                RepositoryState::Merge => merge_heads(repo)
                    .ok()
                    .and_then(|heads| heads.first().copied())
                    .map(|oid| side(merged_name(repo, oid), Some(oid)))
                    .unwrap_or_default(),
                RepositoryState::CherryPick | RepositoryState::CherryPickSequence => {
                    side(None, cherry_pick_head(repo).map(|commit| commit.id()))
                }
                _ => ConflictSide::default(),
            },
        },
    }
}

fn side(name: Option<String>, oid: Option<Oid>) -> ConflictSide {
    ConflictSide { name, oid }
}

/// During a rebase "ours" is what the commits are being replayed onto, and
/// "theirs" is the commit of the user's own branch being replayed.
fn rebase_sides(repo: &Repository, head: Option<Oid>) -> ConflictSides {
    let read = |name: &str| {
        ["rebase-merge", "rebase-apply"]
            .iter()
            .find_map(|dir| std::fs::read_to_string(repo.path().join(dir).join(name)).ok())
            .map(|text| text.trim().to_string())
    };
    let onto = read("onto").and_then(|text| Oid::from_str(&text).ok());
    let replayed = repo
        .find_reference("REBASE_HEAD")
        .ok()
        .and_then(|reference| reference.target());
    ConflictSides {
        current: side(onto.and_then(|oid| branch_at(repo, oid)), onto.or(head)),
        incoming: side(
            read("head-name").and_then(|name| name.strip_prefix("refs/heads/").map(str::to_string)),
            replayed,
        ),
    }
}

/// The name `oid` was merged under: the one the merge message gives, as long
/// as it still names that commit, or a branch at it.
fn merged_name(repo: &Repository, oid: Oid) -> Option<String> {
    let message = std::fs::read(repo.path().join("MERGE_MSG")).unwrap_or_default();
    let message = String::from_utf8_lossy(&message);
    let quoted = message
        .lines()
        .next()
        .and_then(|line| line.split('\'').nth(1));
    quoted
        .filter(|name| {
            repo.revparse_single(name)
                .and_then(|object| object.peel_to_commit())
                .is_ok_and(|commit| commit.id() == oid)
        })
        .map(str::to_string)
        .or_else(|| branch_at(repo, oid))
}

/// A branch whose tip is `oid`, a local one before a remote one.
fn branch_at(repo: &Repository, oid: Oid) -> Option<String> {
    [git2::BranchType::Local, git2::BranchType::Remote]
        .into_iter()
        .find_map(|kind| {
            repo.branches(Some(kind))
                .ok()?
                .flatten()
                .find(|(branch, _)| branch.get().target() == Some(oid))
                .and_then(|(branch, _)| branch.name().ok().flatten().map(str::to_string))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    /// Run git, whether it succeeds or stops on a conflict.
    fn git(repo: &TempRepo, args: &[&str]) {
        super::super::git_command()
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(repo.path())
            .output()
            .unwrap();
    }

    /// `main` and `topic` each change the same line of `file.txt`.
    fn diverged() -> (TempRepo, Oid, Oid) {
        let repo = TempRepo::init();
        repo.commit_file("file.txt", "base\n", "base");
        git(&repo, &["branch", "-M", "main"]);
        git(&repo, &["checkout", "-q", "-b", "topic"]);
        let topic = repo.commit_file("file.txt", "topic\n", "topic change");
        git(&repo, &["checkout", "-q", "main"]);
        let main = repo.commit_file("file.txt", "main\n", "main change");
        (repo, main, topic)
    }

    fn sides(repo: &TempRepo) -> ConflictSides {
        conflict_sides(&Repository::open(repo.path()).unwrap())
    }

    #[test]
    fn a_merge_names_both_branches() {
        let (repo, main, topic) = diverged();
        git(&repo, &["merge", "topic"]);
        assert_eq!(
            sides(&repo),
            ConflictSides {
                current: side(Some("main".into()), Some(main)),
                incoming: side(Some("topic".into()), Some(topic)),
            }
        );
    }

    #[test]
    fn a_rebase_names_what_it_replays_onto_as_the_current_side() {
        let (repo, main, topic) = diverged();
        git(&repo, &["checkout", "-q", "topic"]);
        git(&repo, &["rebase", "main"]);
        assert_eq!(
            sides(&repo),
            ConflictSides {
                current: side(Some("main".into()), Some(main)),
                incoming: side(Some("topic".into()), Some(topic)),
            }
        );
    }

    #[test]
    fn a_cherry_pick_names_the_commit() {
        let (repo, main, topic) = diverged();
        git(&repo, &["cherry-pick", "topic"]);
        assert_eq!(
            sides(&repo),
            ConflictSides {
                current: side(Some("main".into()), Some(main)),
                incoming: side(None, Some(topic)),
            }
        );
    }
}
