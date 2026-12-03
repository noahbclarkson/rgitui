//! The workspace's side of the network work nobody asked for in the moment:
//! which GitHub panel is on screen, whether the window is in front, and the
//! automatic fetch.
//!
//! GitHub panels talk to GitHub only while they are shown, so the workspace
//! tells them when that changes. The automatic fetch runs on the interval the
//! settings name, for the active tab only, and stays quiet: it raises no
//! success toast, reports a failure once rather than every interval, and stops
//! asking once git says the credentials were refused.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{Context, Entity, EntityId, Subscription, Task, Window};
use rgitui_git::{GitOperationKind, GitOperationState, GitOperationUpdate, GitProject};
use rgitui_settings::AutoFetchInterval;

use super::{RightPanelMode, Workspace};

/// How often to fetch for `interval`, or `None` when it is off.
pub(super) fn auto_fetch_period(interval: AutoFetchInterval) -> Option<Duration> {
    let minutes = match interval {
        AutoFetchInterval::Disabled => return None,
        AutoFetchInterval::OneMinute => 1,
        AutoFetchInterval::FiveMinutes => 5,
        AutoFetchInterval::FifteenMinutes => 15,
        AutoFetchInterval::ThirtyMinutes => 30,
    };
    Some(Duration::from_secs(minutes * 60))
}

/// Why a tick of the automatic fetch did nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AutoFetchSkip {
    /// The repository has no remote to fetch from.
    NoRemote,
    /// Something is already running on the repository.
    OperationRunning,
    /// Nobody has looked at the window since the last fetch.
    WindowIdle,
    /// The last automatic fetch was refused for its credentials; asking
    /// again with the same ones would only be refused again.
    CredentialsRejected,
}

/// What a tick of the automatic fetch knows about the active repository.
#[derive(Debug, Clone, Copy)]
pub(super) struct AutoFetchInputs {
    pub has_remote: bool,
    pub operation_running: bool,
    pub window_active_since_last_fetch: bool,
    pub credentials_rejected: bool,
}

/// Whether this tick should fetch.
pub(super) fn auto_fetch_decision(inputs: AutoFetchInputs) -> Result<(), AutoFetchSkip> {
    if !inputs.has_remote {
        Err(AutoFetchSkip::NoRemote)
    } else if inputs.credentials_rejected {
        Err(AutoFetchSkip::CredentialsRejected)
    } else if inputs.operation_running {
        Err(AutoFetchSkip::OperationRunning)
    } else if !inputs.window_active_since_last_fetch {
        Err(AutoFetchSkip::WindowIdle)
    } else {
        Ok(())
    }
}

/// Whether git's own report of a failed fetch says the remote refused the
/// credentials. This reads git's output because that is all git gives: the
/// exit status is the same for a refused token and a dropped connection.
pub(super) fn is_credential_failure(git_output: &str) -> bool {
    const SIGNS: &[&str] = &[
        "authentication failed",
        "invalid username or password",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "permission denied (publickey",
        "host key verification failed",
        "http basic: access denied",
        "the requested url returned error: 401",
        "the requested url returned error: 403",
    ];
    let output = git_output.to_lowercase();
    SIGNS.iter().any(|sign| output.contains(sign))
}

/// What the workspace should do with an operation update as far as the
/// automatic fetch is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Observation {
    /// Show it as usual: a toast and the output panel. False for an
    /// automatic fetch that succeeded, or failed the same way as before.
    pub announce: bool,
}

/// The network operations of one repository, as the automatic fetch sees them.
#[derive(Debug, Default)]
pub(super) struct RepoNetworkState {
    running: HashSet<u64>,
    /// An automatic fetch was asked for and has not reported starting yet.
    awaiting_auto_fetch: bool,
    auto_fetch_id: Option<u64>,
    credentials_rejected: bool,
    /// A failure of the automatic fetch has been shown since the last
    /// network operation that worked.
    failure_reported: bool,
}

impl RepoNetworkState {
    pub(super) fn begin_auto_fetch(&mut self) {
        self.awaiting_auto_fetch = true;
    }

    pub(super) fn has_running_operation(&self) -> bool {
        !self.running.is_empty()
    }

    pub(super) fn credentials_rejected(&self) -> bool {
        self.credentials_rejected
    }

    /// The user changed their credentials, so a refusal no longer predicts
    /// the next answer.
    pub(super) fn credentials_changed(&mut self) {
        self.credentials_rejected = false;
    }

    /// Record an operation update; `details` is git's report of a failure.
    pub(super) fn observe(
        &mut self,
        id: u64,
        kind: GitOperationKind,
        state: GitOperationState,
        details: Option<&str>,
    ) -> Observation {
        let starts_auto_fetch = self.awaiting_auto_fetch && kind == GitOperationKind::Fetch;
        match state {
            GitOperationState::Running => {
                self.running.insert(id);
                if starts_auto_fetch {
                    self.awaiting_auto_fetch = false;
                    self.auto_fetch_id = Some(id);
                }
                Observation { announce: true }
            }
            GitOperationState::Succeeded => {
                self.running.remove(&id);
                let automatic = self.auto_fetch_id == Some(id);
                if automatic {
                    self.auto_fetch_id = None;
                }
                if matches!(kind, GitOperationKind::Fetch | GitOperationKind::Pull)
                    || kind.is_push()
                {
                    self.credentials_rejected = false;
                    self.failure_reported = false;
                }
                Observation {
                    announce: !automatic,
                }
            }
            GitOperationState::Failed => {
                self.running.remove(&id);
                // A fetch that fails before it starts reports only this.
                let automatic = self.auto_fetch_id == Some(id) || starts_auto_fetch;
                if !automatic {
                    return Observation { announce: true };
                }
                self.auto_fetch_id = None;
                self.awaiting_auto_fetch = false;
                if details.is_some_and(is_credential_failure) {
                    self.credentials_rejected = true;
                }
                let announce = !self.failure_reported;
                self.failure_reported = true;
                Observation { announce }
            }
        }
    }
}

/// The workspace's network bookkeeping.
pub(crate) struct NetworkActivity {
    window_subscription: Option<Subscription>,
    window_active: bool,
    active_since_last_fetch: bool,
    /// The GitHub panel last told it is on screen.
    visible_panel: Option<EntityId>,
    repos: HashMap<EntityId, RepoNetworkState>,
    auto_fetch: Option<(Duration, Task<()>)>,
}

impl Default for NetworkActivity {
    fn default() -> Self {
        Self {
            window_subscription: None,
            window_active: true,
            active_since_last_fetch: true,
            visible_panel: None,
            repos: HashMap::new(),
            auto_fetch: None,
        }
    }
}

impl Workspace {
    /// Called on every render: keeps the GitHub panels told whether they are
    /// on screen, watches the window come and go, and keeps the automatic
    /// fetch on the interval the settings name.
    pub(super) fn track_network_activity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.network.window_subscription.is_none() {
            let active = window.is_window_active();
            self.network.window_subscription =
                Some(cx.observe_window_activation(window, |this, window, cx| {
                    this.on_window_activation(window.is_window_active(), cx);
                }));
            cx.defer_in(window, move |this, _, cx| {
                this.on_window_activation(active, cx)
            });
        }

        let visible = self
            .tabs
            .get(self.active_tab)
            .and_then(|tab| match tab.right_panel_mode {
                RightPanelMode::Issues => Some(tab.issues_panel.entity_id()),
                RightPanelMode::PullRequests => Some(tab.prs_panel.entity_id()),
                _ => None,
            });
        if visible != self.network.visible_panel {
            self.network.visible_panel = visible;
            cx.defer_in(window, |this, _, cx| this.sync_github_panel_visibility(cx));
        }

        self.sync_auto_fetch_timer(cx);
    }

    /// Tell every tab's GitHub panels whether they are the one on screen.
    fn sync_github_panel_visibility(&mut self, cx: &mut Context<Self>) {
        for (index, tab) in self.tabs.iter().enumerate() {
            let active = index == self.active_tab;
            let issues = active && tab.right_panel_mode == RightPanelMode::Issues;
            let prs = active && tab.right_panel_mode == RightPanelMode::PullRequests;
            tab.issues_panel
                .update(cx, |panel, cx| panel.set_visible(issues, cx));
            tab.prs_panel
                .update(cx, |panel, cx| panel.set_visible(prs, cx));
        }
    }

    fn on_window_activation(&mut self, active: bool, cx: &mut Context<Self>) {
        self.network.window_active = active;
        if active {
            self.network.active_since_last_fetch = true;
        }
        for tab in &self.tabs {
            tab.issues_panel
                .update(cx, |panel, cx| panel.set_window_active(active, cx));
            tab.prs_panel
                .update(cx, |panel, cx| panel.set_window_active(active, cx));
        }
    }

    fn sync_auto_fetch_timer(&mut self, cx: &mut Context<Self>) {
        let period = cx
            .try_global::<rgitui_settings::SettingsState>()
            .and_then(|state| auto_fetch_period(state.settings().auto_fetch_interval));
        if period == self.network.auto_fetch.as_ref().map(|(period, _)| *period) {
            return;
        }
        self.network.auto_fetch = period.map(|period| {
            let task = cx.spawn(async move |this, cx: &mut gpui::AsyncApp| loop {
                cx.background_executor().timer(period).await;
                if this
                    .update(cx, |workspace, cx| workspace.auto_fetch_tick(cx))
                    .is_err()
                {
                    break;
                }
            });
            (period, task)
        });
    }

    /// Fetch the active tab's repository, unless there is a reason not to.
    fn auto_fetch_tick(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let project = tab.project.clone();
        let worktree = tab.effective_repo_path(cx);
        let has_remote = !project.read(cx).remotes().is_empty();
        let window_active_since_last_fetch =
            self.network.active_since_last_fetch || self.network.window_active;
        let repo = self.network.repos.entry(project.entity_id()).or_default();
        let decision = auto_fetch_decision(AutoFetchInputs {
            has_remote,
            operation_running: repo.has_running_operation(),
            window_active_since_last_fetch,
            credentials_rejected: repo.credentials_rejected(),
        });
        if let Err(skip) = decision {
            log::debug!("auto-fetch skipped: {skip:?}");
            return;
        }
        log::info!("auto-fetch: {}", worktree.display());
        repo.begin_auto_fetch();
        self.network.active_since_last_fetch = self.network.window_active;
        project
            .update(cx, |project, cx| project.fetch_default_at(&worktree, cx))
            .detach();
    }

    /// Record an operation update from `project` and say whether to announce
    /// it. A push that worked also makes that repository's pull requests
    /// worth asking about again.
    pub(super) fn observe_network_operation(
        &mut self,
        project: &Entity<GitProject>,
        update: &GitOperationUpdate,
        cx: &mut Context<Self>,
    ) -> bool {
        let details = update.details.as_ref().map(|details| details.translated());
        let observation = self
            .network
            .repos
            .entry(project.entity_id())
            .or_default()
            .observe(
                update.id,
                update.kind,
                update.state,
                details.as_ref().map(|details| details.as_ref()),
            );
        if update.state == GitOperationState::Succeeded && update.kind.is_push() {
            if let Some(tab) = self.tabs.iter().find(|tab| &tab.project == project) {
                tab.prs_panel
                    .update(cx, |panel, cx| panel.force_fetch_prs(cx));
            }
        }
        observation.announce
    }

    /// Credentials were edited in settings: let a repository whose automatic
    /// fetch was refused try again.
    pub(super) fn network_credentials_changed(&mut self) {
        for repo in self.network.repos.values_mut() {
            repo.credentials_changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> AutoFetchInputs {
        AutoFetchInputs {
            has_remote: true,
            operation_running: false,
            window_active_since_last_fetch: true,
            credentials_rejected: false,
        }
    }

    #[test]
    fn the_intervals_are_the_ones_settings_offers() {
        assert_eq!(auto_fetch_period(AutoFetchInterval::Disabled), None);
        assert_eq!(
            auto_fetch_period(AutoFetchInterval::OneMinute),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            auto_fetch_period(AutoFetchInterval::ThirtyMinutes),
            Some(Duration::from_secs(1800))
        );
    }

    #[test]
    fn a_tick_fetches_only_when_nothing_stands_in_the_way() {
        assert_eq!(auto_fetch_decision(inputs()), Ok(()));
        assert_eq!(
            auto_fetch_decision(AutoFetchInputs {
                has_remote: false,
                ..inputs()
            }),
            Err(AutoFetchSkip::NoRemote)
        );
        assert_eq!(
            auto_fetch_decision(AutoFetchInputs {
                operation_running: true,
                ..inputs()
            }),
            Err(AutoFetchSkip::OperationRunning)
        );
        assert_eq!(
            auto_fetch_decision(AutoFetchInputs {
                window_active_since_last_fetch: false,
                ..inputs()
            }),
            Err(AutoFetchSkip::WindowIdle)
        );
        assert_eq!(
            auto_fetch_decision(AutoFetchInputs {
                credentials_rejected: true,
                ..inputs()
            }),
            Err(AutoFetchSkip::CredentialsRejected)
        );
    }

    #[test]
    fn refused_credentials_are_told_apart_from_a_dropped_connection() {
        assert!(is_credential_failure(
            "remote: Invalid username or password.\nfatal: Authentication failed for 'https://github.com/o/r.git/'"
        ));
        assert!(is_credential_failure(
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled"
        ));
        assert!(is_credential_failure(
            "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository."
        ));
        assert!(!is_credential_failure(
            "ssh: connect to host github.com port 22: Connection timed out\nfatal: Could not read from remote repository."
        ));
        assert!(!is_credential_failure(
            "fatal: unable to access 'https://github.com/o/r.git/': Could not resolve host: github.com"
        ));
    }

    const FETCH: GitOperationKind = GitOperationKind::Fetch;
    const RUNNING: GitOperationState = GitOperationState::Running;
    const DONE: GitOperationState = GitOperationState::Succeeded;
    const FAILED: GitOperationState = GitOperationState::Failed;

    #[test]
    fn an_automatic_fetch_that_works_raises_no_toast() {
        let mut repo = RepoNetworkState::default();
        repo.begin_auto_fetch();
        assert!(repo.observe(7, FETCH, RUNNING, None).announce);
        assert!(repo.has_running_operation());
        assert!(!repo.observe(7, FETCH, DONE, None).announce);
        assert!(!repo.has_running_operation());

        // The user's own fetch is announced as always.
        repo.observe(8, FETCH, RUNNING, None);
        assert!(repo.observe(8, FETCH, DONE, None).announce);
    }

    #[test]
    fn a_failing_automatic_fetch_is_reported_once_per_streak() {
        let mut repo = RepoNetworkState::default();
        let mut fail = |id| {
            repo.begin_auto_fetch();
            repo.observe(id, FETCH, RUNNING, None);
            repo.observe(id, FETCH, FAILED, Some("Could not resolve host"))
                .announce
        };
        assert!(fail(1));
        assert!(!fail(2));
        assert!(!fail(3));

        repo.observe(4, FETCH, RUNNING, None);
        repo.observe(4, FETCH, DONE, None);
        repo.begin_auto_fetch();
        repo.observe(5, FETCH, RUNNING, None);
        assert!(
            repo.observe(5, FETCH, FAILED, Some("Could not resolve host"))
                .announce,
            "a new failure after a success is news"
        );
    }

    #[test]
    fn refused_credentials_stop_the_automatic_fetch_until_something_works() {
        let mut repo = RepoNetworkState::default();
        repo.begin_auto_fetch();
        repo.observe(1, FETCH, RUNNING, None);
        repo.observe(1, FETCH, FAILED, Some("fatal: Authentication failed"));
        assert!(repo.credentials_rejected());

        repo.credentials_changed();
        assert!(!repo.credentials_rejected());

        repo.begin_auto_fetch();
        repo.observe(2, FETCH, RUNNING, None);
        repo.observe(2, FETCH, FAILED, Some("fatal: Authentication failed"));
        assert!(repo.credentials_rejected());
        repo.observe(3, GitOperationKind::Pull, RUNNING, None);
        repo.observe(3, GitOperationKind::Pull, DONE, None);
        assert!(
            !repo.credentials_rejected(),
            "a manual pull that worked clears it"
        );
    }

    #[test]
    fn a_fetch_that_fails_before_starting_still_counts_as_automatic() {
        let mut repo = RepoNetworkState::default();
        repo.begin_auto_fetch();
        assert!(repo.observe(9, FETCH, FAILED, Some("no remote")).announce);
        repo.begin_auto_fetch();
        assert!(!repo.observe(10, FETCH, FAILED, Some("no remote")).announce);
    }

    #[test]
    fn the_users_failures_are_always_announced() {
        let mut repo = RepoNetworkState::default();
        repo.observe(1, FETCH, RUNNING, None);
        assert!(repo.observe(1, FETCH, FAILED, Some("boom")).announce);
        repo.observe(2, FETCH, RUNNING, None);
        assert!(repo.observe(2, FETCH, FAILED, Some("boom")).announce);
    }
}
