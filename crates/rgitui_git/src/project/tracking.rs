//! Where a branch pulls from and pushes to.
//!
//! Read from the branch's own config (`branch.<name>.remote` and `.merge`),
//! not from the name of its remote-tracking ref: a branch may track another
//! *local* branch, whose name can contain a slash, and a remote's own name can
//! too, so a ref name cannot be split into the two reliably.

use std::collections::HashMap;

use anyhow::Result;
use git2::{Config, Repository};
use rgitui_i18n::msg;

use crate::types::PushTarget;

use super::argsafe::{validate_branch_name, validate_remote_name};
use super::head_branch_name;
use super::messages::error;

/// The remote name git gives a branch that tracks another branch of the same
/// repository.
pub(super) const LOCAL_REMOTE: &str = ".";

/// What a branch is configured to follow.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Upstream {
    /// A configured remote, or [`LOCAL_REMOTE`].
    remote: String,
    /// The branch on that remote. A ref outside `refs/heads/`, such as a pull
    /// request's, is kept whole.
    branch: String,
}

/// The parts of a repository's config that decide where branches pull from and
/// push to, read once so every branch can be looked up in it.
pub(super) struct Tracking {
    config: Config,
    remotes: Vec<String>,
}

impl Tracking {
    pub(super) fn of(repo: &Repository) -> Result<Self> {
        Ok(Self {
            config: repo.config()?.snapshot()?,
            remotes: repo
                .remotes()?
                .iter()
                .filter_map(|name| name.ok().flatten().map(str::to_string))
                .collect(),
        })
    }

    fn string(&self, key: &str) -> Option<String> {
        self.config
            .get_string(key)
            .ok()
            .filter(|value| !value.is_empty())
    }

    /// A configured remote's name from `key`; anything else, such as a URL,
    /// is not something an operation here can name.
    fn remote_from(&self, key: &str) -> Option<String> {
        self.string(key)
            .filter(|remote| self.remotes.contains(remote))
    }

    fn upstream(&self, branch: &str) -> Option<Upstream> {
        let remote = self
            .string(&format!("branch.{branch}.remote"))
            .filter(|remote| remote == LOCAL_REMOTE || self.remotes.contains(remote))?;
        let merge = self.string(&format!("branch.{branch}.merge"))?;
        let branch = merge
            .strip_prefix("refs/heads/")
            .unwrap_or(&merge)
            .to_string();
        Some(Upstream { remote, branch })
    }

    /// The remote `branch` works with: the one it tracks, else `origin`, else
    /// the first. A branch tracking a local one has no remote of its own.
    fn remote_for(&self, branch: Option<&str>) -> Result<String> {
        let tracked = branch
            .and_then(|branch| self.upstream(branch))
            .map(|upstream| upstream.remote)
            .filter(|remote| remote != LOCAL_REMOTE);
        let remote = match tracked {
            Some(remote) => remote,
            None if self.remotes.is_empty() => {
                return Err(error(msg!("git.error.no_remotes")));
            }
            None => self
                .remotes
                .iter()
                .find(|name| *name == "origin")
                .unwrap_or(&self.remotes[0])
                .clone(),
        };
        // Read straight out of .git/config, which git does not validate.
        validate_remote_name(&remote)?;
        Ok(remote)
    }

    fn pull_target(
        &self,
        branch: &str,
        preferred_remote: Option<&str>,
    ) -> Result<(String, String)> {
        let upstream = self
            .upstream(branch)
            .filter(|upstream| preferred_remote.is_none_or(|remote| remote == upstream.remote));
        let (remote, branch) = match upstream {
            Some(upstream) => (upstream.remote, upstream.branch),
            None => (
                match preferred_remote {
                    Some(remote) => remote.to_string(),
                    None => self.remote_for(Some(branch))?,
                },
                branch.to_string(),
            ),
        };
        validate_remote_name(&remote)?;
        validate_branch_name(&branch)?;
        Ok((remote, branch))
    }

    /// Where pushing `branch` goes, following git's `push.default = simple`: a
    /// branch of its own name, even when it was started from (and so tracks)
    /// another one. Only `push.default = upstream` sends it to the branch it
    /// tracks.
    pub(super) fn push_target(
        &self,
        branch: &str,
        preferred_remote: Option<&str>,
    ) -> Result<PushTarget> {
        let upstream = self.upstream(branch);
        let remote = match preferred_remote {
            Some(remote) => remote.to_string(),
            None => match self
                .remote_from(&format!("branch.{branch}.pushRemote"))
                .or_else(|| self.remote_from("remote.pushDefault"))
            {
                Some(remote) => remote,
                None => self.remote_for(Some(branch))?,
            },
        };
        let tracked_there = upstream
            .as_ref()
            .filter(|upstream| upstream.remote == remote)
            .map(|upstream| upstream.branch.as_str());
        let to_upstream = self.string("push.default").is_some_and(|mode| {
            mode.eq_ignore_ascii_case("upstream") || mode.eq_ignore_ascii_case("tracking")
        });
        let target = match tracked_there {
            Some(tracked) if to_upstream => tracked,
            _ => branch,
        };
        // Pushed under its own name, a branch started from `origin/main`
        // follows that new branch from then on. One pushed to a remote other
        // than its upstream's keeps the upstream it has.
        let set_upstream = match (&upstream, tracked_there) {
            (None, _) => self.string(&format!("branch.{branch}.merge")).is_none(),
            (Some(_), Some(tracked)) => tracked != target,
            (Some(_), None) => false,
        };
        validate_remote_name(&remote)?;
        validate_branch_name(target)?;
        Ok(PushTarget {
            remote,
            branch: target.to_string(),
            set_upstream,
        })
    }

    /// [`Self::push_target`] for each of `branches` that has one.
    pub(super) fn push_targets<'a>(
        &self,
        branches: impl Iterator<Item = &'a str>,
    ) -> HashMap<String, PushTarget> {
        branches
            .filter_map(|branch| {
                let target = self.push_target(branch, None).ok()?;
                Some((branch.to_string(), target))
            })
            .collect()
    }
}

/// The remote a fetch in this checkout uses.
pub(super) fn default_remote_name(repo: &Repository) -> Result<String> {
    let branch = head_branch_name(repo).ok();
    Tracking::of(repo)?.remote_for(branch.as_deref())
}

/// The remote and branch a pull in this checkout integrates, from
/// `preferred_remote` when one is given. A branch tracking another local
/// branch pulls that one, from the remote [`LOCAL_REMOTE`].
pub(super) fn pull_target(
    repo: &Repository,
    preferred_remote: Option<&str>,
) -> Result<(String, String)> {
    let branch = head_branch_name(repo)?;
    Tracking::of(repo)?.pull_target(&branch, preferred_remote)
}

/// Where a push of the branch checked out here goes, to `preferred_remote`
/// when one is given. See [`Tracking::push_target`].
pub(super) fn push_target(repo: &Repository, preferred_remote: Option<&str>) -> Result<PushTarget> {
    let branch = head_branch_name(repo)?;
    Tracking::of(repo)?.push_target(&branch, preferred_remote)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    /// A repository on `topic` with a remote for each of `remotes`, and
    /// `push.default` pinned to git's own default whatever the machine says.
    fn on_topic(remotes: &[&str]) -> TempRepo {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "a\n", "first");
        let head = repo.head_oid();
        {
            let git = repo.repo();
            git.branch("topic", &git.find_commit(head).unwrap(), false)
                .unwrap();
            git.set_head("refs/heads/topic").unwrap();
            for remote in remotes {
                git.remote(remote, "https://example.com/o/r.git").unwrap();
            }
        }
        set(&repo, "push.default", "simple");
        repo
    }

    fn set(repo: &TempRepo, key: &str, value: &str) {
        repo.repo().config().unwrap().set_str(key, value).unwrap();
    }

    fn track(repo: &TempRepo, remote: &str, branch: &str) {
        set(repo, "branch.topic.remote", remote);
        set(repo, "branch.topic.merge", &format!("refs/heads/{branch}"));
    }

    fn target(remote: &str, branch: &str, set_upstream: bool) -> PushTarget {
        PushTarget {
            remote: remote.into(),
            branch: branch.into(),
            set_upstream,
        }
    }

    #[test]
    fn a_push_goes_to_the_upstream_of_the_same_name() {
        let repo = on_topic(&["origin"]);
        track(&repo, "origin", "topic");
        assert_eq!(
            push_target(repo.repo(), None).unwrap(),
            target("origin", "topic", false)
        );
    }

    /// `git checkout -b topic origin/main` leaves `topic` tracking
    /// `origin/main`. Its commits must not land on main.
    #[test]
    fn a_branch_started_from_another_is_published_under_its_own_name() {
        let repo = on_topic(&["origin"]);
        track(&repo, "origin", "main");
        for preferred in [None, Some("origin")] {
            assert_eq!(
                push_target(repo.repo(), preferred).unwrap(),
                target("origin", "topic", true)
            );
        }
        assert_eq!(
            pull_target(repo.repo(), None).unwrap(),
            ("origin".to_string(), "main".to_string())
        );
    }

    #[test]
    fn push_default_upstream_pushes_to_the_tracked_branch() {
        let repo = on_topic(&["origin"]);
        track(&repo, "origin", "main");
        for mode in ["upstream", "tracking"] {
            set(&repo, "push.default", mode);
            assert_eq!(
                push_target(repo.repo(), None).unwrap(),
                target("origin", "main", false)
            );
        }
    }

    #[test]
    fn a_branch_without_an_upstream_is_published_to_origin_and_tracks_it() {
        let repo = on_topic(&["backup", "origin"]);
        assert_eq!(
            push_target(repo.repo(), None).unwrap(),
            target("origin", "topic", true)
        );
        assert_eq!(
            pull_target(repo.repo(), None).unwrap(),
            ("origin".to_string(), "topic".to_string())
        );
    }

    #[test]
    fn pushing_to_a_second_remote_keeps_the_upstream() {
        let repo = on_topic(&["origin", "backup"]);
        track(&repo, "origin", "topic");
        assert_eq!(
            push_target(repo.repo(), Some("backup")).unwrap(),
            target("backup", "topic", false)
        );
    }

    #[test]
    fn a_push_remote_of_its_own_is_used() {
        let repo = on_topic(&["origin", "fork"]);
        track(&repo, "origin", "main");
        set(&repo, "remote.pushDefault", "fork");
        assert_eq!(
            push_target(repo.repo(), None).unwrap(),
            target("fork", "topic", false)
        );
        set(&repo, "branch.topic.pushRemote", "origin");
        assert_eq!(
            push_target(repo.repo(), None).unwrap(),
            target("origin", "topic", true)
        );
    }

    /// A stacked branch tracks a local branch whose name may contain a slash;
    /// its first part is not a remote.
    #[test]
    fn a_branch_tracking_a_local_one_fetches_and_pushes_the_default_remote() {
        let repo = on_topic(&["origin"]);
        track(&repo, LOCAL_REMOTE, "feature/base");
        assert_eq!(default_remote_name(repo.repo()).unwrap(), "origin");
        assert_eq!(
            push_target(repo.repo(), None).unwrap(),
            target("origin", "topic", false)
        );
        assert_eq!(
            pull_target(repo.repo(), None).unwrap(),
            (LOCAL_REMOTE.to_string(), "feature/base".to_string())
        );
    }

    #[test]
    fn a_remote_name_with_a_slash_is_not_split() {
        let repo = on_topic(&["origin", "team/fork"]);
        track(&repo, "team/fork", "topic");
        assert_eq!(default_remote_name(repo.repo()).unwrap(), "team/fork");
        assert_eq!(
            push_target(repo.repo(), None).unwrap(),
            target("team/fork", "topic", false)
        );
    }

    #[test]
    fn an_upstream_on_an_unknown_remote_is_left_configured() {
        let repo = on_topic(&["origin"]);
        track(&repo, "https://example.com/fork.git", "topic");
        assert_eq!(
            push_target(repo.repo(), None).unwrap(),
            target("origin", "topic", false)
        );
    }

    #[test]
    fn no_remotes_is_an_error() {
        let repo = on_topic(&[]);
        assert!(default_remote_name(repo.repo()).is_err());
        assert!(push_target(repo.repo(), None).is_err());
        assert!(Tracking::of(repo.repo())
            .unwrap()
            .push_targets(["topic"].into_iter())
            .is_empty());
    }
}
