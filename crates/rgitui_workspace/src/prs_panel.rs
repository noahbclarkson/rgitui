use std::collections::HashMap;
use std::ops::Range;
use std::str::FromStr;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, http_client::AsyncBody, px, uniform_list, App, ClickEvent, Context, ElementId, Entity,
    EventEmitter, FocusHandle, Render, ScrollStrategy, SharedString, Task, UniformListScrollHandle,
    WeakEntity, Window,
};
use http_client::HttpClient;
use serde::{Deserialize, Serialize};

use crate::github_api::{
    format_github_detail_error, page_url, send_to_github, unreachable_message,
};
use crate::github_data_service::{
    now_secs, token_fingerprint, GithubDataService, GithubLoad, GithubRequest, GithubSnapshot,
    GithubUpdate, GithubUpdates, Pagination,
};
use crate::github_feed::{
    feed_notice, load_more_footer, prefetch_candidates, retained_selection, DetailPrefetcher,
    PagedRows, POLL_INTERVAL,
};
use crate::github_remote::{
    repository_row, repository_select, update_repository_select, GithubRemote, GithubRemotes,
    GithubRepo,
};
use crate::github_view::{
    comment_thread, error_state, github_item_url, loading_rows, open_on_github_tooltip,
    parse_github_timestamp, sign_in_state, small_avatar_url, CommentView, DetailHeader,
    GithubLabel, ItemRow, ItemState, LoadError,
};
use crate::markdown_view::{
    render_markdown_with, GithubRepoRef, MarkdownFlavor, MarkdownOptions, MarkdownSelection,
};
use rgitui_i18n::{key, t, tp, Message};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    scrollable, Button, ButtonSize, ButtonStyle, EmptyState, Icon, IconButton, IconName, IconSize,
    Label, LabelSize, Scrollbar, Select, SelectEvent, Spinner, SpinnerSize, TextInput,
    TextInputEvent, TintColor,
};

use crate::keymap;
use crate::CommandId;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub body: Option<String>,
    pub state: PrState,
    pub author: String,
    pub author_avatar: Option<String>,
    /// When it was opened, in seconds since the epoch.
    pub created: Option<i64>,
    pub labels: Vec<GithubLabel>,
    pub head_branch: String,
    /// The repository the head branch lives in, as `owner/name`. `None` when
    /// GitHub no longer knows it (a deleted fork) or for a list stored before
    /// it was recorded.
    #[serde(default)]
    pub head_repo: Option<String>,
    pub base_branch: String,
    pub draft: bool,
}

/// The open pull request a branch of this repository has, as the branch list
/// and the toolbar show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchPullRequest {
    pub number: u64,
    pub title: String,
    pub state: PrState,
    pub draft: bool,
}

/// Each branch of `owner/repo` that has an open pull request, keyed by branch
/// name. Pure.
///
/// A pull request from a fork has a head branch of the same name as one of
/// ours only by chance — every fork has a `main` — so only pull requests whose
/// head is in this repository count. One whose head repository is unknown is
/// trusted on its name. The list comes most recently updated first, and that
/// one wins when a branch has more than one.
pub(crate) fn branch_pull_requests(
    prs: &[PullRequest],
    owner: &str,
    repo: &str,
) -> HashMap<String, BranchPullRequest> {
    let this_repo = format!("{owner}/{repo}");
    let mut branches = HashMap::new();
    for pr in prs {
        let ours = pr
            .head_repo
            .as_deref()
            .is_none_or(|head_repo| head_repo.eq_ignore_ascii_case(&this_repo));
        if pr.state != PrState::Open || !ours || pr.head_branch.is_empty() {
            continue;
        }
        branches
            .entry(pr.head_branch.clone())
            .or_insert_with(|| BranchPullRequest {
                number: pr.number,
                title: pr.title.clone(),
                state: pr.state.clone(),
                draft: pr.draft,
            });
    }
    branches
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

impl std::fmt::Display for PrState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PrState::Open => write!(f, "open"),
            PrState::Closed => write!(f, "closed"),
            PrState::Merged => write!(f, "merged"),
        }
    }
}

impl FromStr for PrState {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "open" => Ok(PrState::Open),
            "closed" => Ok(PrState::Closed),
            "merged" => Ok(PrState::Merged),
            _ => Err(()),
        }
    }
}

impl PullRequest {
    fn item_state(&self) -> ItemState {
        match self.state {
            PrState::Open if self.draft => ItemState::PullDraft,
            PrState::Open => ItemState::PullOpen,
            PrState::Closed => ItemState::PullClosed,
            PrState::Merged => ItemState::PullMerged,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PrComment {
    pub author: String,
    pub author_avatar: Option<String>,
    pub body: String,
    pub created: Option<i64>,
}

#[derive(Debug, Clone)]
pub enum PrsPanelEvent {
    PrSelected(Box<PullRequest>, Vec<PrComment>),
    ReviewSubmitted {
        number: u64,
        action: String,
    },
    /// What [`PrsPanel::branch_pull_requests`] answers has changed.
    BranchPullRequestsChanged,
    /// The user asked for a new pull request from the panel. The workspace
    /// opens the dialog, since it reads this panel to do so.
    CreatePrRequested,
    /// The user asked to sign in to GitHub from the panel.
    SignInRequested,
}

/// The type of review action to submit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReviewAction {
    Approve,
    RequestChanges,
    Comment,
}

impl ReviewAction {
    /// Whether GitHub refuses this review without a comment.
    fn needs_text(self) -> bool {
        match self {
            ReviewAction::Approve => false,
            ReviewAction::RequestChanges | ReviewAction::Comment => true,
        }
    }
}

/// A pull request someone may be reviewing: its repository, as `owner/name`,
/// and its number.
type ReviewKey = (String, u64);

/// A review as far as the user has got with it.
#[derive(Debug, Default)]
struct Review {
    text: String,
    submitting: bool,
    /// How the last submission ended: what was sent, or why it was not.
    result: Option<Result<ReviewAction, Message>>,
}

impl Review {
    fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }
}

impl FromStr for ReviewAction {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "APPROVE" => Ok(ReviewAction::Approve),
            "REQUEST_CHANGES" => Ok(ReviewAction::RequestChanges),
            "COMMENT" => Ok(ReviewAction::Comment),
            _ => Err(()),
        }
    }
}

impl EventEmitter<PrsPanelEvent> for PrsPanel {}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PrFilter {
    Open,
    Closed,
    All,
}

impl PrFilter {
    fn api_value(&self) -> &str {
        match self {
            PrFilter::Open => "open",
            PrFilter::Closed => "closed",
            PrFilter::All => "all",
        }
    }

    /// The filter's label in the active language.
    fn label(&self) -> SharedString {
        match self {
            PrFilter::Open => t!("common.filter.open"),
            PrFilter::Closed => t!("common.filter.closed"),
            PrFilter::All => t!("common.filter.all"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum PrsPanelView {
    List,
    Detail,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct GithubRequestIdentity {
    owner: String,
    repo: String,
    auth_fingerprint: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PrListRequestKey {
    identity: GithubRequestIdentity,
    filter: PrFilter,
}

pub struct PrsPanel {
    github_data: Entity<GithubDataService>,
    /// The rows shown: the first page (every page, for open pull requests)
    /// followed by the pages fetched with Load more.
    prs: Arc<[PullRequest]>,
    pages: PagedRows<PullRequest>,
    selected_index: Option<usize>,
    /// GitHub is being asked whether the list changed. The rows stay on
    /// screen meanwhile; only an empty list shows placeholders.
    list_loading: bool,
    error: Option<LoadError>,
    /// Set when a fetch failed with 401/403/404 and no token is configured —
    /// drives a "sign in" empty state instead of a raw error.
    auth_required: bool,
    filter: PrFilter,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    github_token: Option<String>,
    github_owner: String,
    github_repo: String,
    /// The GitHub repositories the remotes point at; `github_owner` and
    /// `github_repo` name the one shown.
    remotes: GithubRemotes,
    /// The repository picked in the panel, for as long as the tab is open.
    chosen_repo: Option<GithubRepo>,
    repo_select: Entity<Select>,
    view_mode: PrsPanelView,
    selected_pr: Option<PullRequest>,
    selected_comments: Vec<PrComment>,
    comments_loading: bool,
    /// Detail-scoped error surfaced when a PR's comments fail to load. Kept
    /// separate from `error` so a transient comment-fetch failure
    /// renders inside the detail view instead of leaking into the list view.
    comments_error: Option<LoadError>,
    /// The list the rows belong to.
    loaded_list_key: Option<PrListRequestKey>,
    /// When GitHub last confirmed the rows, in seconds since the epoch.
    fetched_at: Option<u64>,
    loading_more: bool,
    /// Requests are held back for the rate limit until then.
    paused_until: Option<u64>,
    /// The active tab's right panel is showing this panel. Only then does it
    /// talk to GitHub.
    visible: bool,
    window_active: bool,
    /// Something happened while the panel was hidden — a push, a new pull
    /// request — that makes the rows worth asking about the moment it shows.
    revalidate_on_show: bool,
    list_task: Option<Task<()>>,
    more_task: Option<Task<()>>,
    comments_task: Option<Task<()>>,
    poll_task: Option<Task<()>>,
    prefetch: DetailPrefetcher,
    /// The comment of the review on screen.
    review_comment_input: Entity<TextInput>,
    /// Every review started, so going back to the list, or to another pull
    /// request, keeps what was written.
    reviews: HashMap<ReviewKey, Review>,
    /// Selection across the open pull request's title, body and comments.
    selection: MarkdownSelection,
    /// When the description was last copied, for the button's check mark.
    body_copied_at: Option<std::time::Instant>,
    /// Each branch's open pull request, from the stored or fetched open list.
    branch_prs: Arc<HashMap<String, BranchPullRequest>>,
    /// When GitHub sent the list `branch_prs` was read from.
    branch_prs_fetched_at: Option<u64>,
    branch_prs_task: Option<Task<()>>,
    /// A pull request asked for by number before the list holding it was on
    /// screen; opened once it is.
    pending_open: Option<u64>,
}

impl PrsPanel {
    pub(crate) fn new(cx: &mut Context<Self>, github_data: Entity<GithubDataService>) -> Self {
        let repo_select = repository_select("prs-repository", cx);
        cx.subscribe(&repo_select, |this, _, event: &SelectEvent, cx| {
            if let SelectEvent::Changed(repo) = event {
                this.choose_repository(repo, cx);
            }
        })
        .detach();
        let review_comment_input = cx.new(|cx| {
            let mut ti = TextInput::new(cx).multiline();
            ti.set_placeholder_message(key!("prs.review.comment.placeholder"));
            ti
        });
        cx.subscribe(
            &review_comment_input,
            |this, input, event: &TextInputEvent, cx| {
                if let (TextInputEvent::Changed(_), Some(key)) = (event, this.review_key()) {
                    let text = input.read(cx).text().to_string();
                    this.reviews.entry(key).or_default().text = text;
                    cx.notify();
                }
            },
        )
        .detach();
        Self {
            github_data,
            prs: Vec::new().into(),
            pages: PagedRows::new(),
            selected_index: None,
            list_loading: false,
            error: None,
            auth_required: false,
            filter: PrFilter::Open,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            github_token: None,
            github_owner: String::new(),
            github_repo: String::new(),
            remotes: GithubRemotes::default(),
            chosen_repo: None,
            repo_select,
            view_mode: PrsPanelView::List,
            selected_pr: None,
            selected_comments: Vec::new(),
            comments_loading: false,
            comments_error: None,
            loaded_list_key: None,
            fetched_at: None,
            loading_more: false,
            paused_until: None,
            visible: false,
            window_active: true,
            revalidate_on_show: false,
            list_task: None,
            more_task: None,
            comments_task: None,
            poll_task: None,
            prefetch: DetailPrefetcher::default(),
            review_comment_input,
            reviews: HashMap::new(),
            selection: MarkdownSelection::new(cx),
            body_copied_at: None,
            branch_prs: Arc::default(),
            branch_prs_fetched_at: None,
            branch_prs_task: None,
            pending_open: None,
        }
    }

    /// Each branch's open pull request, keyed by branch name.
    ///
    /// Answered from the open pull requests already loaded or stored, never by
    /// asking GitHub, so it is safe to call for a hidden panel or a background
    /// tab; it is empty until a list has been loaded once. A change is
    /// announced with [`PrsPanelEvent::BranchPullRequestsChanged`].
    pub fn branch_pull_requests(&self) -> Arc<HashMap<String, BranchPullRequest>> {
        self.branch_prs.clone()
    }

    /// The open pull request of local branch `branch`, if it has one. See
    /// [`Self::branch_pull_requests`].
    pub fn pull_request_for_branch(&self, branch: &str) -> Option<&BranchPullRequest> {
        self.branch_prs.get(branch)
    }

    /// Replaces the branch lookup with one read from `prs`, the open list as
    /// GitHub sent it at `fetched_at`, unless what it holds is newer.
    fn set_branch_prs(&mut self, prs: &[PullRequest], fetched_at: u64, cx: &mut Context<Self>) {
        if self
            .branch_prs_fetched_at
            .is_some_and(|current| current > fetched_at)
        {
            return;
        }
        self.branch_prs_fetched_at = Some(fetched_at);
        // The list may be the upstream project's while the branches are
        // pushed to a fork.
        let branch_prs = self
            .remotes
            .own()
            .map(|own| branch_pull_requests(prs, &own.repo.owner, &own.repo.name))
            .unwrap_or_default();
        if *self.branch_prs != branch_prs {
            self.branch_prs = Arc::new(branch_prs);
            cx.emit(PrsPanelEvent::BranchPullRequestsChanged);
        }
    }

    fn clear_branch_prs(&mut self, cx: &mut Context<Self>) {
        self.branch_prs_task = None;
        self.branch_prs_fetched_at = None;
        if !self.branch_prs.is_empty() {
            self.branch_prs = Arc::default();
            cx.emit(PrsPanelEvent::BranchPullRequestsChanged);
        }
    }

    /// Reads the open list stored from an earlier session into the branch
    /// lookup. Reads memory and disk only: nothing is asked of GitHub.
    fn read_stored_branch_prs(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.list_request_for(&PrFilter::Open, 1) else {
            return;
        };
        let identity = self.request_identity();
        let stored = self
            .github_data
            .update(cx, |service, cx| service.stored(&request, cx));
        self.branch_prs_task = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let Some(snapshot) = stored.await else {
                return;
            };
            this.update(cx, |panel, cx| {
                if panel.request_identity() == identity {
                    panel.set_branch_prs(&snapshot.items, snapshot.fetched_at, cx);
                }
            })
            .ok();
        }));
    }

    /// Shows pull request `number`, switching to the open list when the
    /// closed one is showing. A list not yet loaded opens it when it arrives.
    pub fn open_pull_request(&mut self, number: u64, cx: &mut Context<Self>) {
        self.pending_open = Some(number);
        if self.filter == PrFilter::Closed {
            self.set_filter(PrFilter::Open, cx);
        }
        self.open_pending(cx);
        cx.notify();
    }

    /// Opens the pull request [`Self::open_pull_request`] asked for, once
    /// the panel is on screen and the list holds it.
    fn open_pending(&mut self, cx: &mut Context<Self>) {
        let Some(number) = self.pending_open.filter(|_| self.visible) else {
            return;
        };
        if let Some(index) = self.prs.iter().position(|pr| pr.number == number) {
            self.pending_open = None;
            if self.selected_number() != Some(number) || self.view_mode != PrsPanelView::Detail {
                self.select_pr(index, cx);
            }
        }
    }

    pub fn github_token(&self) -> Option<&str> {
        self.github_token.as_deref()
    }

    /// The remote whose repository the panel shows.
    pub(crate) fn shown_remote(&self) -> Option<&GithubRemote> {
        self.remotes.shown(self.chosen_repo.as_ref())
    }

    fn request_identity(&self) -> Option<GithubRequestIdentity> {
        if self.github_owner.is_empty() || self.github_repo.is_empty() {
            return None;
        }
        Some(GithubRequestIdentity {
            owner: self.github_owner.clone(),
            repo: self.github_repo.clone(),
            auth_fingerprint: token_fingerprint(self.github_token.as_deref()),
        })
    }

    fn current_list_key(&self) -> Option<PrListRequestKey> {
        Some(PrListRequestKey {
            identity: self.request_identity()?,
            filter: self.filter.clone(),
        })
    }

    fn invalidate_requests_and_data(&mut self, cx: &mut Context<Self>) {
        self.list_task = None;
        self.comments_task = None;
        self.list_loading = false;
        self.comments_loading = false;
        self.clear_rows();
        self.paused_until = None;
        self.selected_pr = None;
        self.selected_comments.clear();
        self.comments_error = None;
        self.view_mode = PrsPanelView::List;
        self.review_comment_input
            .update(cx, |input, cx| input.clear(cx));
        self.pending_open = None;
        self.clear_branch_prs(cx);
    }

    /// Points the panel at the GitHub repositories among the remotes, or at
    /// none. It shows the one picked in the panel, else the first.
    pub(crate) fn configure(
        &mut self,
        token: Option<String>,
        remotes: GithubRemotes,
        cx: &mut Context<Self>,
    ) {
        let token = token.filter(|_| !remotes.is_empty());
        // Idempotent: a repository refresh fires on every working-tree change,
        // so skip the notify churn when nothing actually changed.
        if self.github_token == token && self.remotes == remotes {
            return;
        }
        self.remotes = remotes;
        self.show_repository(token, cx);
    }

    fn choose_repository(&mut self, full_name: &str, cx: &mut Context<Self>) {
        self.chosen_repo = self.remotes.named(full_name).cloned();
        self.show_repository(self.github_token.clone(), cx);
    }

    fn show_repository(&mut self, token: Option<String>, cx: &mut Context<Self>) {
        let shown = self
            .remotes
            .shown(self.chosen_repo.as_ref())
            .map(|remote| remote.repo.clone());
        update_repository_select(&self.repo_select, &self.remotes, shown.as_ref(), cx);
        let (owner, repo) = shown
            .map(|repo| (repo.owner, repo.name))
            .unwrap_or_default();
        if self.github_token == token && self.github_owner == owner && self.github_repo == repo {
            // Which branches are the user's own may have changed with `origin`.
            self.clear_branch_prs(cx);
            self.read_stored_branch_prs(cx);
            cx.notify();
            return;
        }
        let now_configured = !owner.is_empty();
        self.invalidate_requests_and_data(cx);
        self.github_token = token;
        self.github_owner = owner;
        self.github_repo = repo;
        // An error from the previous repository says nothing about this one.
        self.error = None;
        self.auth_required = false;
        if now_configured {
            self.read_stored_branch_prs(cx);
            self.load_list(false, cx);
        }
        cx.notify();
    }

    /// Shows or hides the panel. Only a panel on screen talks to GitHub: it
    /// paints what is stored the moment it shows, and asks whether that
    /// changed once it is older than the freshness window.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            let force = std::mem::take(&mut self.revalidate_on_show);
            self.revalidate(force, cx);
            self.open_pending(cx);
        } else {
            self.prefetch.reset();
        }
        self.update_polling(cx);
    }

    /// The window came to the front, or went behind another.
    pub fn set_window_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.window_active == active {
            return;
        }
        self.window_active = active;
        if active && self.visible {
            self.revalidate(false, cx);
        }
        self.update_polling(cx);
    }

    /// Ask GitHub about the list whatever its age: something just changed
    /// it, such as a push or a new pull request. A hidden panel asks as soon
    /// as it is shown instead.
    pub fn force_fetch_prs(&mut self, cx: &mut Context<Self>) {
        if self.visible {
            self.revalidate(true, cx);
        } else {
            self.revalidate_on_show = true;
        }
    }

    /// The list, and the open pull request's comments, revalidated when
    /// older than the freshness window or when `force` is set.
    fn revalidate(&mut self, force: bool, cx: &mut Context<Self>) {
        self.load_list(force, cx);
        if self.view_mode == PrsPanelView::Detail {
            if let Some(number) = self.selected_number() {
                self.load_comments(number, force, cx);
            }
        }
    }

    /// Ask again every few minutes, while the panel is on screen and the
    /// window is in front.
    fn update_polling(&mut self, cx: &mut Context<Self>) {
        if !(self.visible && self.window_active) {
            self.poll_task = None;
            return;
        }
        if self.poll_task.is_some() {
            return;
        }
        self.poll_task = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| loop {
            cx.background_executor().timer(POLL_INTERVAL).await;
            if this
                .update(cx, |panel, cx| panel.revalidate(false, cx))
                .is_err()
            {
                break;
            }
        }));
    }

    fn selected_number(&self) -> Option<u64> {
        self.selected_pr.as_ref().map(|pr| pr.number)
    }

    /// Public repositories are readable without a token, so requests go out
    /// unauthenticated when none is configured; auth failures are reported
    /// through `auth_required`.
    fn request_token(&self) -> Option<String> {
        self.github_token.clone().filter(|token| !token.is_empty())
    }

    /// Page `page` of the current list. Open pull requests are few enough to
    /// fetch whole; closed ones grow without end, so they come a page at a
    /// time.
    fn list_request(&self, page: usize) -> Option<GithubRequest<PullRequest>> {
        self.list_request_for(&self.filter, page)
    }

    /// Page `page` of the list `filter` shows.
    fn list_request_for(
        &self,
        filter: &PrFilter,
        page: usize,
    ) -> Option<GithubRequest<PullRequest>> {
        self.request_identity()?;
        let first = github_prs_url(&self.github_owner, &self.github_repo, filter.api_value());
        Some(GithubRequest {
            owner: self.github_owner.clone(),
            repo: self.github_repo.clone(),
            url: page_url(&first, page),
            token: self.request_token(),
            pagination: if *filter == PrFilter::Open && page == 1 {
                Pagination::All
            } else {
                Pagination::FirstPage
            },
            parse: parse_github_prs,
        })
    }

    fn comments_request(&self, number: u64) -> Option<GithubRequest<PrComment>> {
        self.request_identity()?;
        Some(GithubRequest {
            owner: self.github_owner.clone(),
            repo: self.github_repo.clone(),
            url: crate::issues_panel::github_comments_url(
                &self.github_owner,
                &self.github_repo,
                number,
            ),
            token: self.request_token(),
            pagination: Pagination::All,
            parse: parse_pr_comments,
        })
    }

    fn load_list(&mut self, force: bool, cx: &mut Context<Self>) {
        if !self.visible {
            self.revalidate_on_show |= force;
            return;
        }
        // Without a GitHub remote there is nothing to ask for; the panel says
        // so as an empty state rather than as an error with a Retry that
        // cannot help.
        let (Some(key), Some(request)) = (self.current_list_key(), self.list_request(1)) else {
            cx.notify();
            return;
        };
        if self.loaded_list_key.as_ref() != Some(&key) {
            // Another filter's rows must not stand in for this one's.
            self.clear_rows();
            self.error = None;
            self.auth_required = false;
        }
        log::debug!(
            "load_prs: {}/{} filter={} force={}",
            self.github_owner,
            self.github_repo,
            self.filter.api_value(),
            force
        );
        let http = cx.http_client();
        let GithubLoad {
            updates,
            requesting,
        } = self
            .github_data
            .update(cx, |service, cx| service.load(request, force, http, cx));
        self.list_loading = requesting;
        cx.notify();
        self.list_task = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            while let Some(update) = updates.next().await {
                if this
                    .update(cx, |panel, cx| panel.apply_list_update(&key, update, cx))
                    .is_err()
                {
                    return;
                }
            }
            this.update(cx, |panel, cx| {
                panel.list_loading = false;
                cx.notify();
            })
            .ok();
        }));
    }

    fn apply_list_update(
        &mut self,
        key: &PrListRequestKey,
        update: GithubUpdate<PullRequest>,
        cx: &mut Context<Self>,
    ) {
        if self.current_list_key().as_ref() != Some(key) {
            return;
        }
        if let GithubUpdate::Cached(snapshot) | GithubUpdate::Fresh(snapshot) = &update {
            // Only the open list holds every open pull request: the others
            // are fetched a page at a time.
            if key.filter == PrFilter::Open {
                self.set_branch_prs(&snapshot.items, snapshot.fetched_at, cx);
            }
        }
        match update {
            GithubUpdate::Cached(snapshot) => {
                let already_newer = self.loaded_list_key.as_ref() == Some(key)
                    && self
                        .fetched_at
                        .is_some_and(|fetched_at| fetched_at >= snapshot.fetched_at);
                if !already_newer {
                    self.show_first_pages(key, snapshot, cx);
                    self.queue_prefetch(None, cx);
                }
            }
            GithubUpdate::Fresh(snapshot) => {
                log::debug!("load_prs complete: {} rows", snapshot.items.len());
                self.show_first_pages(key, snapshot, cx);
                self.error = None;
                self.auth_required = false;
                self.paused_until = None;
                self.prefetch.reset();
                self.queue_prefetch(None, cx);
            }
            GithubUpdate::Paused { until } => self.paused_until = Some(until),
            GithubUpdate::Failed(error) => {
                self.auth_required = error.auth_required && !self.has_token();
                if error.invalidates_cache() || self.auth_required {
                    self.clear_rows();
                }
                self.error = Some(LoadError::from_collection(&error));
            }
        }
        self.open_pending(cx);
        cx.notify();
    }

    fn show_first_pages(
        &mut self,
        key: &PrListRequestKey,
        snapshot: GithubSnapshot<PullRequest>,
        cx: &mut Context<Self>,
    ) {
        let in_doubt =
            self.pages
                .set_first(snapshot.items, snapshot.pages, snapshot.has_more, |pr| {
                    pr.number
                });
        self.fetched_at = Some(snapshot.fetched_at);
        self.loaded_list_key = Some(key.clone());
        self.rebuild_rows();
        if !in_doubt.is_empty() {
            self.confirm_later_pages(in_doubt, cx);
        }
    }

    /// Rebuild the rows from the pages, keeping the selection on the pull
    /// request it was on wherever that has moved.
    fn rebuild_rows(&mut self) {
        let selected = self
            .selected_index
            .and_then(|index| self.prs.get(index))
            .map(|pr| pr.number);
        self.prs = self.pages.rows(|pr| pr.number).into();
        self.selected_index = retained_selection(selected, &self.prs, |pr| pr.number);
    }

    fn clear_rows(&mut self) {
        self.prs = Vec::new().into();
        self.pages.clear();
        self.more_task = None;
        self.loading_more = false;
        self.selected_index = None;
        self.loaded_list_key = None;
        self.fetched_at = None;
        self.prefetch.reset();
    }

    /// The updates for `page` of the current list, or `None` when the panel
    /// may not ask: it is hidden, or has no repository to ask about.
    fn page_updates(
        &mut self,
        page: usize,
        force: bool,
        cx: &mut Context<Self>,
    ) -> Option<GithubUpdates<PullRequest>> {
        if !self.visible {
            return None;
        }
        let request = self.list_request(page)?;
        let http = cx.http_client();
        let GithubLoad { updates, .. } = self
            .github_data
            .update(cx, |service, cx| service.load(request, force, http, cx));
        Some(updates)
    }

    /// Fetch the page after the last one shown.
    fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.loading_more || !self.pages.has_more() {
            return;
        }
        let page = self.pages.next_page();
        let (Some(key), Some(updates)) =
            (self.current_list_key(), self.page_updates(page, false, cx))
        else {
            return;
        };
        self.loading_more = true;
        cx.notify();
        self.more_task = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            while let Some(update) = updates.next().await {
                if this
                    .update(cx, |panel, cx| {
                        panel.apply_more_update(&key, page, update, cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
            this.update(cx, |panel, cx| {
                panel.loading_more = false;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Ask GitHub again for the later pages a changed first page put in
    /// doubt, in order. The rows held stay on screen meanwhile. A page GitHub
    /// does not answer for — the panel was hidden, the rate limit is nearly
    /// spent, the request failed — is dropped with every page after it, and
    /// Load more fetches it again.
    fn confirm_later_pages(&mut self, pages: Range<usize>, cx: &mut Context<Self>) {
        let Some(key) = self.current_list_key() else {
            return;
        };
        self.loading_more = true;
        self.more_task = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let mut unconfirmed = None;
            for page in pages {
                let Ok(updates) = this.update(cx, |panel, cx| {
                    if panel.loaded_list_key.as_ref() != Some(&key)
                        || !panel.pages.holds_later_page(page)
                    {
                        return None;
                    }
                    panel.page_updates(page, true, cx)
                }) else {
                    return;
                };
                let mut confirmed = false;
                if let Some(updates) = updates {
                    while let Some(update) = updates.next().await {
                        confirmed |= matches!(update, GithubUpdate::Fresh(_));
                        if this
                            .update(cx, |panel, cx| {
                                panel.apply_more_update(&key, page, update, cx)
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                if !confirmed {
                    unconfirmed = Some(page);
                    break;
                }
            }
            this.update(cx, |panel, cx| {
                if let Some(page) = unconfirmed {
                    if panel.loaded_list_key.as_ref() == Some(&key) {
                        panel.pages.drop_from(page);
                        panel.rebuild_rows();
                    }
                }
                panel.loading_more = false;
                cx.notify();
            })
            .ok();
        }));
    }

    fn apply_more_update(
        &mut self,
        key: &PrListRequestKey,
        page: usize,
        update: GithubUpdate<PullRequest>,
        cx: &mut Context<Self>,
    ) {
        if self.loaded_list_key.as_ref() != Some(key) {
            return;
        }
        match update {
            GithubUpdate::Cached(snapshot) | GithubUpdate::Fresh(snapshot) => {
                self.pages.set_page(page, snapshot.items, snapshot.has_more);
                self.rebuild_rows();
            }
            GithubUpdate::Paused { until } => self.paused_until = Some(until),
            GithubUpdate::Failed(error) => self.error = Some(LoadError::from_collection(&error)),
        }
        self.open_pending(cx);
        cx.notify();
    }

    fn load_comments(&mut self, number: u64, force: bool, cx: &mut Context<Self>) {
        let Some(request) = self.comments_request(number) else {
            return;
        };
        let http = cx.http_client();
        let GithubLoad { updates, .. } = self
            .github_data
            .update(cx, |service, cx| service.load(request, force, http, cx));
        if self.selected_comments.is_empty() {
            self.comments_loading = true;
        }
        self.comments_task = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            while let Some(update) = updates.next().await {
                if this
                    .update(cx, |panel, cx| {
                        panel.apply_comments_update(number, update, cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
            this.update(cx, |panel, cx| {
                if panel.selected_number() == Some(number) {
                    panel.comments_loading = false;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn apply_comments_update(
        &mut self,
        number: u64,
        update: GithubUpdate<PrComment>,
        cx: &mut Context<Self>,
    ) {
        if self.selected_number() != Some(number) {
            return;
        }
        match update {
            GithubUpdate::Cached(snapshot) | GithubUpdate::Fresh(snapshot) => {
                self.selected_comments = snapshot.items.to_vec();
                self.comments_loading = false;
                self.comments_error = None;
                if let Some(pr) = self.selected_pr.clone() {
                    cx.emit(PrsPanelEvent::PrSelected(
                        Box::new(pr),
                        self.selected_comments.clone(),
                    ));
                }
            }
            GithubUpdate::Paused { until } => {
                self.paused_until = Some(until);
                self.comments_loading = false;
            }
            GithubUpdate::Failed(error) => {
                self.comments_loading = false;
                if self.selected_comments.is_empty() {
                    self.comments_error = Some(LoadError::from_collection(&error));
                }
            }
        }
        cx.notify();
    }

    /// Fetch ahead the comments of the first rows and of the row under the
    /// keyboard, so opening one shows them at once. Only with a token: an
    /// authenticated request for something unchanged is free, an anonymous
    /// one spends a sixtieth of the hour's allowance.
    fn queue_prefetch(&mut self, focused: Option<u64>, cx: &mut Context<Self>) {
        let paused = self
            .github_data
            .read(cx)
            .paused_until(self.github_token.as_deref(), "core", now_secs())
            .is_some();
        if !self.visible || !self.has_token() || paused {
            return;
        }
        self.prefetch.enqueue(prefetch_candidates(
            self.prs.iter().map(|pr| pr.number),
            focused,
        ));
        self.pump_prefetch(cx);
    }

    fn pump_prefetch(&mut self, cx: &mut Context<Self>) {
        while let Some((number, generation)) = self.prefetch.start_next() {
            let Some(request) = self.comments_request(number) else {
                self.prefetch.finished(generation);
                continue;
            };
            let http = cx.http_client();
            let GithubLoad { updates, .. } = self
                .github_data
                .update(cx, |service, cx| service.load(request, false, http, cx));
            cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
                while updates.next().await.is_some() {}
                this.update(cx, |panel, cx| {
                    panel.prefetch.finished(generation);
                    if panel.visible {
                        panel.pump_prefetch(cx);
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    fn select_pr(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(pr) = self.prs.get(index).cloned() else {
            return;
        };
        self.selected_index = Some(index);
        self.selected_pr = Some(pr.clone());
        self.selection.clear();
        self.body_copied_at = None;
        self.selected_comments = Vec::new();
        self.comments_error = None;
        self.view_mode = PrsPanelView::Detail;
        let review = self.review_key().and_then(|key| self.reviews.get(&key));
        let draft = review.map(|review| review.text.clone()).unwrap_or_default();
        self.review_comment_input
            .update(cx, |input, cx| input.set_text(draft, cx));
        self.load_comments(pr.number, false, cx);
        cx.notify();
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What was written is kept; how it went has been read.
        if let Some(review) = self.review_key().and_then(|key| self.reviews.get_mut(&key)) {
            review.result = None;
        }
        self.focus_handle.focus(window, cx);
        self.selection.clear();
        self.comments_task = None;
        self.comments_loading = false;
        self.view_mode = PrsPanelView::List;
        self.selected_pr = None;
        self.selected_comments = Vec::new();
        self.comments_error = None;
        cx.notify();
    }

    fn set_filter(&mut self, filter: PrFilter, cx: &mut Context<Self>) {
        if self.filter != filter {
            self.filter = filter;
            self.load_list(false, cx);
        }
    }

    /// The review of the pull request on screen.
    fn review_key(&self) -> Option<ReviewKey> {
        Some((self.github_repository()?, self.selected_number()?))
    }

    fn github_repository(&self) -> Option<String> {
        self.request_identity()
            .map(|identity| format!("{}/{}", identity.owner, identity.repo))
    }

    fn submit_review(&mut self, action: ReviewAction, cx: &mut Context<Self>) {
        let (Some(key), Some(token)) = (self.review_key(), self.request_token()) else {
            return;
        };
        let (owner, repo) = (self.github_owner.clone(), self.github_repo.clone());
        let http = cx.http_client();
        let review = self.reviews.entry(key.clone()).or_default();
        if review.submitting || (action.needs_text() && review.is_blank()) {
            return;
        }
        review.submitting = true;
        review.result = None;
        let body = review.text.clone();
        cx.notify();

        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result = submit_pr_review(&http, &token, &owner, &repo, key.1, action, &body).await;
            this.update(cx, |panel, cx| {
                panel.finish_review(&key, action, &body, result, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Records how sending `sent` as a review of pull request `key` ended.
    /// Another one may be on screen by now, with a comment of its own.
    fn finish_review(
        &mut self,
        key: &ReviewKey,
        action: ReviewAction,
        sent: &str,
        result: Result<(), Message>,
        cx: &mut Context<Self>,
    ) {
        let on_screen = self.review_key().as_ref() == Some(key);
        let review = self.reviews.entry(key.clone()).or_default();
        review.submitting = false;
        let submitted = result.is_ok();
        review.result = Some(result.map(|()| action));
        if submitted {
            if review.text == sent {
                review.text.clear();
                if on_screen {
                    self.review_comment_input
                        .update(cx, |input, cx| input.clear(cx));
                }
            }
            cx.emit(PrsPanelEvent::ReviewSubmitted {
                number: key.1,
                action: action.to_string(),
            });
            self.force_fetch_prs(cx);
        }
        cx.notify();
    }

    fn render_review_actions(&self, number: u64, cx: &mut Context<Self>) -> impl IntoElement {
        let mut el = div().v_flex().w_full().gap(px(8.));

        // Review comment input
        let comment_input = self.review_comment_input.clone();
        el = el.child(comment_input);

        // Review action buttons
        let mut buttons = div().h_flex().gap_2();

        let review = self.review_key().and_then(|key| self.reviews.get(&key));
        let submitting = review.is_some_and(|review| review.submitting);
        let blank = review.is_none_or(Review::is_blank);

        buttons = buttons.child(
            Button::new("pr-review-approve", t!("prs.review.approve"))
                .style(ButtonStyle::Tinted(TintColor::Success))
                .size(ButtonSize::Compact)
                .disabled(submitting)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.submit_review(ReviewAction::Approve, cx);
                })),
        );

        buttons = buttons.child(
            Button::new(
                "pr-review-request-changes",
                t!("prs.review.request_changes"),
            )
            .style(ButtonStyle::Tinted(TintColor::Error))
            .size(ButtonSize::Compact)
            .disabled(submitting || blank)
            .when(blank, |button| {
                button.tooltip(t!("prs.review.needs_comment"))
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.submit_review(ReviewAction::RequestChanges, cx);
            })),
        );

        buttons = buttons.child(
            Button::new("pr-review-comment", t!("prs.review.comment"))
                .style(ButtonStyle::Subtle)
                .size(ButtonSize::Compact)
                .disabled(submitting || blank)
                .when(blank, |button| {
                    button.tooltip(t!("prs.review.needs_comment"))
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.submit_review(ReviewAction::Comment, cx);
                })),
        );

        if submitting {
            buttons = buttons.child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(IconName::Refresh)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(t!("prs.review.submitting"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            );
        }

        el = el.child(div().v_flex().w_full().gap_2().child(buttons));

        // Result message
        if let Some(result) = review.and_then(|review| review.result.as_ref()) {
            let is_success = result.is_ok();
            let msg = match result {
                Ok(ReviewAction::Approve) => {
                    t!("prs.review.done.approve", number = number)
                }
                Ok(ReviewAction::RequestChanges) => {
                    t!("prs.review.done.request_changes", number = number)
                }
                Ok(ReviewAction::Comment) => {
                    t!("prs.review.done.comment", number = number)
                }
                Err(error) => t!("prs.review.failed", error = error.translated()),
            };
            el = el.child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_medium()
                    .bg(if is_success {
                        cx.status().success_background
                    } else {
                        cx.status().error_background
                    })
                    .child(Label::new(msg).size(LabelSize::Small).color(if is_success {
                        Color::Success
                    } else {
                        Color::Error
                    })),
            );
        }

        div()
            .w_full()
            .px(px(2.))
            .py_3()
            .border_t_1()
            .border_color(cx.colors().border_variant)
            .child(
                Label::new(t!("prs.review.title"))
                    .size(LabelSize::XSmall)
                    .weight(gpui::FontWeight::SEMIBOLD)
                    .color(Color::Muted),
            )
            .child(el)
    }

    /// Runs a keyboard command scoped to the shared `List` group.
    fn dispatch_command(&mut self, cmd: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        if self.view_mode == PrsPanelView::Detail {
            if cmd == CommandId::Cancel {
                self.go_back(window, cx);
            }
            return;
        }

        let count = self.prs.len();
        if count == 0 {
            cx.propagate();
            return;
        }

        match cmd {
            CommandId::SelectNext => self.select_row(
                self.selected_index.map_or(0, |i| (i + 1).min(count - 1)),
                cx,
            ),
            CommandId::SelectPrev => {
                self.select_row(self.selected_index.map_or(0, |i| i.saturating_sub(1)), cx)
            }
            CommandId::SelectFirst => self.select_row(0, cx),
            CommandId::SelectLast => self.select_row(count - 1, cx),
            CommandId::Confirm => {
                if let Some(index) = self.selected_index {
                    self.select_pr(index, cx);
                }
            }
            // A command this view does not own falls through to the next handler
            // out, and finally to the focused text field.
            _ => cx.propagate(),
        }
    }

    /// Moves the keyboard selection and scrolls it into view.
    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.selected_index = Some(row);
        self.scroll_handle
            .scroll_to_item(row, ScrollStrategy::Nearest);
        if let Some(number) = self.prs.get(row).map(|pr| pr.number) {
            self.queue_prefetch(Some(number), cx);
        }
        cx.notify();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.view_mode == PrsPanelView::Detail {
            return self.render_detail_toolbar(cx);
        }

        let is_open = self.filter == PrFilter::Open;
        let is_closed = self.filter == PrFilter::Closed;
        let is_all = self.filter == PrFilter::All;

        let pr_count = self.prs.len();

        div()
            .h_flex()
            .w_full()
            .h(rgitui_theme::rems_from_px(32.))
            .px(px(12.))
            .gap(px(6.))
            .items_center()
            .bg(cx.colors().surface_background)
            .border_b_1()
            .border_color(cx.colors().border_variant)
            // The tab already names the panel, so the strip says how many are
            // listed; it gives way first in a narrow panel so the filter and
            // the actions are never clipped.
            .child(div().flex_1().min_w_0().when(pr_count > 0, |el| {
                el.child(
                    Label::new(tp!("prs.count", pr_count))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                )
            }))
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .h(rgitui_theme::rems_from_px(22.))
                    .rounded_medium()
                    .border_1()
                    .border_color(cx.colors().border_variant)
                    .overflow_hidden()
                    .child(
                        Button::new("pr-filter-open", PrFilter::Open.label())
                            .size(ButtonSize::Compact)
                            .style(if is_open {
                                ButtonStyle::Filled
                            } else {
                                ButtonStyle::Transparent
                            })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.set_filter(PrFilter::Open, cx);
                            })),
                    )
                    .child(
                        Button::new("pr-filter-closed", PrFilter::Closed.label())
                            .size(ButtonSize::Compact)
                            .style(if is_closed {
                                ButtonStyle::Filled
                            } else {
                                ButtonStyle::Transparent
                            })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.set_filter(PrFilter::Closed, cx);
                            })),
                    )
                    .child(
                        Button::new("pr-filter-all", PrFilter::All.label())
                            .size(ButtonSize::Compact)
                            .style(if is_all {
                                ButtonStyle::Filled
                            } else {
                                ButtonStyle::Transparent
                            })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.set_filter(PrFilter::All, cx);
                            })),
                    ),
            )
            .child(
                IconButton::new("prs-new", IconName::Plus)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .disabled(!self.has_token())
                    .tooltip(if self.has_token() {
                        t!("prs.new")
                    } else if self.remotes.is_empty() {
                        t!("prs.no_remote")
                    } else {
                        t!("toolbar.create_pr.signed_out.tooltip")
                    })
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(PrsPanelEvent::CreatePrRequested);
                    })),
            )
            .child(if self.list_loading && !self.prs.is_empty() {
                // The rows stay put while GitHub is asked whether they
                // changed; the refresh button turning is all that says so.
                div()
                    .flex_none()
                    .px_1()
                    .child(
                        Spinner::new()
                            .size(SpinnerSize::Small)
                            .delayed_from(IconName::Refresh, Color::Muted),
                    )
                    .into_any_element()
            } else {
                IconButton::new("prs-refresh", IconName::Refresh)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .tooltip(t!("common.refresh"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.force_fetch_prs(cx);
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }

    fn github_ref(&self) -> Option<GithubRepoRef> {
        (!self.github_owner.is_empty() && !self.github_repo.is_empty()).then(|| GithubRepoRef {
            owner: self.github_owner.clone(),
            repo: self.github_repo.clone(),
        })
    }

    fn has_token(&self) -> bool {
        self.github_token
            .as_deref()
            .is_some_and(|token| !token.is_empty())
    }

    fn body_recently_copied(&self) -> bool {
        self.body_copied_at
            .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(1500))
    }

    fn copy_body(&mut self, cx: &mut Context<Self>) {
        let Some(body) = self.selected_pr.as_ref().and_then(|pr| pr.body.clone()) else {
            return;
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(body));
        self.body_copied_at = Some(std::time::Instant::now());
        cx.notify();
        cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1500))
                    .await;
                this.update(cx, |_, cx| cx.notify()).ok();
            },
        )
        .detach();
    }

    /// Back, then the item's own actions: copy its description, open it on
    /// GitHub. The title lives in the header below, where it can wrap.
    fn render_detail_toolbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let colors = cx.colors();
        let pr = self.selected_pr.as_ref();
        let url =
            pr.map(|pr| github_item_url(&self.github_owner, &self.github_repo, "pull", pr.number));
        let has_body = pr
            .and_then(|pr| pr.body.as_deref())
            .is_some_and(|body| !body.trim().is_empty());
        let copied = self.body_recently_copied();
        div()
            .h_flex()
            .w_full()
            .h(rgitui_theme::rems_from_px(32.))
            .px_1p5()
            .gap_1()
            .bg(colors.surface_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                IconButton::new("prs-back", IconName::ChevronLeft)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .tooltip_fn(keymap::command_tooltip(
                        t!("github.back"),
                        CommandId::Cancel,
                    ))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.go_back(window, cx);
                    })),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(t!("prs.detail"))
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .when(has_body, |el| {
                el.child(
                    IconButton::new(
                        "prs-copy-body",
                        if copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        },
                    )
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .color(if copied { Color::Success } else { Color::Muted })
                    .tooltip(t!("github.copy_body"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_body(cx))),
                )
            })
            .when_some(url, |el, url| {
                let tooltip_url = url.clone();
                el.child(
                    IconButton::new("prs-open-on-github", IconName::ExternalLink)
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Subtle)
                        .color(Color::Muted)
                        .tooltip_fn(open_on_github_tooltip(&tooltip_url))
                        .on_click(move |_: &ClickEvent, _, cx| cx.open_url(&url)),
                )
            })
            .into_any_element()
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(pr) = &self.selected_pr else {
            return div().into_any_element();
        };
        let colors = cx.colors();
        let github = self.github_ref();

        let mut text = self
            .selection
            .container("pr-detail-text")
            .v_flex()
            .w_full()
            .gap_3()
            .child(
                DetailHeader {
                    title: &pr.title,
                    number: pr.number,
                    state: pr.item_state(),
                    author: &pr.author,
                    author_avatar: pr.author_avatar.as_deref(),
                    created: pr.created,
                    branches: Some((&pr.head_branch, &pr.base_branch)),
                    labels: &pr.labels,
                }
                .render(&self.selection, cx),
            );

        if let Some(body) = pr.body.as_deref().filter(|body| !body.trim().is_empty()) {
            let options = MarkdownOptions {
                flavor: MarkdownFlavor::Comment,
                github: github.clone(),
                load_remote_images: crate::markdown_view::remote_images_enabled_in(cx),
                selection: Some(self.selection.scope(1)),
                ..MarkdownOptions::default()
            };
            text = text.child(
                div()
                    .w_full()
                    .pt_3()
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .child(render_markdown_with(body, &options, cx)),
            );
        }

        if self.comments_loading {
            text = text.child(crate::github_view::comments_loading());
        } else if let Some(err) = &self.comments_error {
            text = text.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Icon::new(IconName::AlertTriangle)
                            .size(IconSize::XSmall)
                            .color(Color::Error),
                    )
                    .child(
                        Label::new(t!(
                            "common.comments.failed",
                            error = err.description(self.has_token())
                        ))
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                    ),
            );
        } else if !self.selected_comments.is_empty() {
            let comments: Vec<CommentView> = self
                .selected_comments
                .iter()
                .map(|comment| CommentView {
                    author: &comment.author,
                    author_avatar: comment.author_avatar.as_deref(),
                    created: comment.created,
                    body: &comment.body,
                })
                .collect();
            text = text.child(
                div()
                    .v_flex()
                    .w_full()
                    .pt_2()
                    .child(
                        Label::new(tp!("common.comments.count", comments.len()))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(div().pt_2().child(comment_thread(
                        &comments,
                        &self.selection,
                        github,
                        cx,
                    ))),
            );
        }

        let mut content = div().v_flex().w_full().p_3().gap_3().child(text);
        // Reviews need a token; without one the buttons could only fail.
        if matches!(pr.state, PrState::Open) && self.has_token() {
            content = content.child(self.render_review_actions(pr.number, cx));
        }

        scrollable(
            "pr-detail-scroll",
            div()
                .id("pr-detail-scroll")
                .flex_1()
                .min_h_0()
                .child(content),
        )
        .into_any_element()
    }

    /// A quiet empty state: what is missing and, when there is one, what to
    /// do about it. No card behind it, and the description wraps within the
    /// panel instead of running past both edges of a narrow one.
    fn render_empty_state(
        &self,
        icon: IconName,
        title: SharedString,
        subtitle: SharedString,
    ) -> gpui::AnyElement {
        div()
            .flex_1()
            .flex()
            .child(EmptyState::new(title).icon(icon).description(subtitle))
            .into_any_element()
    }
}

impl gpui::Focusable for PrsPanel {
    fn focus_handle(&self, _: &gpui::App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PrsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel_bg = cx.colors().panel_background;

        let mut panel = div()
            .id("prs-panel")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(el, "PrsPanel List", &["Menu"], cx, Self::dispatch_command)
            })
            .v_flex()
            .size_full()
            .bg(panel_bg);

        panel = panel.child(self.render_toolbar(cx));

        if self.view_mode == PrsPanelView::Detail {
            panel = panel.child(self.render_detail(cx));
            return panel.into_any_element();
        }

        if self.remotes.len() > 1 {
            panel = panel.child(repository_row(&self.repo_select, cx));
        }

        if self.github_owner.is_empty() || self.github_repo.is_empty() {
            return panel
                .child(self.render_empty_state(
                    IconName::GitPullRequest,
                    t!("prs.no_remote"),
                    t!("prs.no_remote.description"),
                ))
                .into_any_element();
        }

        if self.auth_required && !self.has_token() {
            return panel
                .child(sign_in_state(
                    t!("prs.sign_in"),
                    "prs-sign-in",
                    cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(PrsPanelEvent::SignInRequested)),
                ))
                .into_any_element();
        }

        let paused_until = self.paused_until.filter(|until| *until > now_secs());
        // Placeholders only while there is nothing at all to show: a stored
        // list, even an empty one, is shown while GitHub is asked about it.
        if self.loaded_list_key.is_none() && !self.list_loading {
            if let Some(error) = &self.error {
                return panel
                    .child(error_state(
                        t!("github.load_failed.prs"),
                        error.description(self.has_token()),
                        "retry-prs",
                        cx.listener(|this, _: &ClickEvent, _, cx| this.force_fetch_prs(cx)),
                    ))
                    .into_any_element();
            }
        }
        if self.loaded_list_key.is_none() && paused_until.is_none() {
            return panel
                .child(loading_rows("prs-loading", cx))
                .into_any_element();
        }

        if let Some(notice) = feed_notice(
            paused_until,
            self.error.as_ref(),
            self.has_token(),
            "prs-notice-retry",
            cx.listener(|this, _: &ClickEvent, _, cx| this.force_fetch_prs(cx)),
            cx,
        ) {
            panel = panel.child(notice);
        }

        if self.prs.is_empty() {
            // Paused before anything was ever stored: the notice says why the
            // list is blank, and "nothing found" would not be true.
            if self.loaded_list_key.is_none() {
                return panel.into_any_element();
            }
            let empty_msg = match &self.filter {
                PrFilter::Open => t!("prs.empty.open"),
                PrFilter::Closed => t!("prs.empty.closed"),
                PrFilter::All => t!("prs.empty.all"),
            };
            return panel
                .child(self.render_empty_state(
                    IconName::CheckCircle,
                    empty_msg,
                    t!("common.try_another_filter"),
                ))
                .into_any_element();
        }

        let prs_snapshot: Arc<[PullRequest]> = self.prs.clone();
        let selected_index = self.selected_index;
        let list_focused = self.focus_handle.contains_focused(window, cx);
        let weak = cx.weak_entity();

        panel = panel.child(
            uniform_list(
                "prs-list",
                prs_snapshot.len(),
                move |range: std::ops::Range<usize>, _window: &mut Window, cx: &mut App| {
                    range
                        .map(|ix| {
                            let pr = &prs_snapshot[ix];
                            let weak = weak.clone();
                            ItemRow {
                                id: ElementId::NamedInteger("pr-row".into(), ix as u64),
                                number: pr.number,
                                title: &pr.title,
                                state: pr.item_state(),
                                author: &pr.author,
                                created: pr.created,
                                labels: &pr.labels,
                                // The pull request list carries no comment
                                // count, so the row shows none.
                                comments: None,
                                selected: selected_index == Some(ix),
                                list_focused,
                            }
                            .render(
                                cx,
                                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                    weak.update(cx, |this, cx| {
                                        this.focus_handle.focus(window, cx);
                                        this.select_pr(ix, cx);
                                    })
                                    .ok();
                                },
                            )
                        })
                        .collect()
                },
            )
            .flex_1()
            .size_full()
            .p_1()
            .with_sizing_behavior(gpui::ListSizingBehavior::Infer)
            .track_scroll(&self.scroll_handle),
        );
        panel =
            panel.child(Scrollbar::vertical("prs-scrollbar", self.scroll_handle.clone()).overlay());
        if self.pages.has_more() {
            panel = panel.child(load_more_footer(
                "prs-load-more",
                self.loading_more,
                cx.listener(|this, _: &ClickEvent, _, cx| this.load_more(cx)),
                cx,
            ));
        }

        panel.into_any_element()
    }
}

pub(crate) fn github_prs_url(owner: &str, repo: &str, state: &str) -> String {
    format!(
        "https://api.github.com/repos/{}/{}/pulls?state={}&per_page=100&sort=updated",
        owner, repo, state
    )
}

/// One page of the pull request list, read into the fields the panel shows.
fn parse_github_prs(body: &str) -> Result<Vec<PullRequest>, String> {
    let json: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let items = json.as_array().ok_or("Expected JSON array")?;
    Ok(items.iter().map(parse_pr_item).collect())
}

fn parse_pr_item(item: &serde_json::Value) -> PullRequest {
    fn text(value: Option<&serde_json::Value>) -> Option<&str> {
        value.and_then(|v| v.as_str())
    }
    let state = if text(item.get("merged_at")).is_some() {
        PrState::Merged
    } else if text(item.get("state")) == Some("closed") {
        PrState::Closed
    } else {
        PrState::Open
    };
    let labels = item
        .get("labels")
        .and_then(|v| v.as_array())
        .map(|labels| {
            labels
                .iter()
                .map(|label| GithubLabel {
                    name: text(label.get("name")).unwrap_or("").to_string(),
                    color: text(label.get("color")).unwrap_or("cccccc").to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    PullRequest {
        number: item.get("number").and_then(|v| v.as_u64()).unwrap_or(0),
        title: text(item.get("title")).unwrap_or("").to_string(),
        body: text(item.get("body")).map(String::from),
        state,
        author: text(item.pointer("/user/login"))
            .unwrap_or("unknown")
            .to_string(),
        author_avatar: text(item.pointer("/user/avatar_url")).map(small_avatar_url),
        created: text(item.get("created_at")).and_then(parse_github_timestamp),
        labels,
        head_branch: text(item.pointer("/head/ref")).unwrap_or("").to_string(),
        head_repo: text(item.pointer("/head/repo/full_name")).map(String::from),
        base_branch: text(item.pointer("/base/ref")).unwrap_or("").to_string(),
        draft: item.get("draft").and_then(|v| v.as_bool()).unwrap_or(false),
    }
}

/// One page of a pull request's comments. They come from the issues
/// endpoint: on GitHub every pull request is also an issue.
fn parse_pr_comments(body: &str) -> Result<Vec<PrComment>, String> {
    let json: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let items = json.as_array().ok_or("Expected JSON array")?;
    Ok(items
        .iter()
        .map(|item| {
            let text = |pointer: &str| item.pointer(pointer).and_then(|v| v.as_str());
            PrComment {
                author: text("/user/login").unwrap_or("unknown").to_string(),
                author_avatar: text("/user/avatar_url").map(small_avatar_url),
                body: text("/body").unwrap_or("").to_string(),
                created: text("/created_at").and_then(parse_github_timestamp),
            }
        })
        .collect())
}

impl std::fmt::Display for ReviewAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReviewAction::Approve => write!(f, "APPROVE"),
            ReviewAction::RequestChanges => write!(f, "REQUEST_CHANGES"),
            ReviewAction::Comment => write!(f, "COMMENT"),
        }
    }
}

/// Submit a review on a pull request.
/// POST /repos/{owner}/{repo}/pulls/{pull_number}/reviews
async fn submit_pr_review(
    http: &Arc<dyn HttpClient>,
    token: &str,
    owner: &str,
    repo: &str,
    pr_number: u64,
    action: ReviewAction,
    body: &str,
) -> Result<(), Message> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/pulls/{}/reviews",
        owner, repo, pr_number
    );

    let json_body = serde_json::json!({
        "body": body,
        "event": action.to_string(),
    });

    let request = http_client::http::Request::builder()
        .method(http_client::http::Method::POST)
        .uri(&url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "rgitui")
        .header("Content-Type", "application/json");
    let (response, answer) = send_to_github(http, request, AsyncBody::from(json_body.to_string()))
        .await
        .map_err(|error| unreachable_message(&error))?;

    if !response.status.is_success() {
        return Err(format_github_detail_error(response.status, &answer));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // PrFilter::api_value

    #[test]
    fn pr_filter_api_value_open() {
        assert_eq!(PrFilter::Open.api_value(), "open");
    }

    #[test]
    fn pr_filter_api_value_closed() {
        assert_eq!(PrFilter::Closed.api_value(), "closed");
    }

    #[test]
    fn pr_filter_api_value_all() {
        assert_eq!(PrFilter::All.api_value(), "all");
    }

    // PrFilter::label

    #[test]
    fn pr_filter_label_open() {
        assert_eq!(PrFilter::Open.label().as_ref(), "Open");
    }

    #[test]
    fn pr_filter_label_closed() {
        assert_eq!(PrFilter::Closed.label().as_ref(), "Closed");
    }

    #[test]
    fn pr_filter_label_all() {
        assert_eq!(PrFilter::All.label().as_ref(), "All");
    }

    #[test]
    fn request_keys_partition_filter_repo_and_auth() {
        let identity = GithubRequestIdentity {
            owner: "owner".into(),
            repo: "repo".into(),
            auth_fingerprint: token_fingerprint(Some("token-a")),
        };
        let open = PrListRequestKey {
            identity: identity.clone(),
            filter: PrFilter::Open,
        };
        let closed = PrListRequestKey {
            identity: identity.clone(),
            filter: PrFilter::Closed,
        };
        let other_auth = PrListRequestKey {
            identity: GithubRequestIdentity {
                auth_fingerprint: token_fingerprint(Some("token-b")),
                ..identity
            },
            filter: PrFilter::Open,
        };

        assert_ne!(open, closed);
        assert_ne!(open, other_auth);
    }

    #[test]
    fn a_page_of_pull_requests_reads_into_the_fields_shown() {
        let body = r#"[
            {"number": 12, "title": "Fix", "state": "closed", "merged_at": "2026-01-02T00:00:00Z",
             "user": {"login": "ada", "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4"},
             "created_at": "2026-10-15T09:34:31Z", "draft": false,
             "head": {"ref": "fix", "repo": {"huge": "object"}}, "base": {"ref": "main"},
             "labels": [{"name": "bug", "color": "d73a4a"}]},
            {"number": 13, "state": "open", "draft": true}
        ]"#;
        let prs = parse_github_prs(body).expect("parses");
        assert_eq!(prs.len(), 2);
        assert_eq!(prs[0].state, PrState::Merged);
        assert_eq!(prs[0].author, "ada");
        assert_eq!(prs[0].head_branch, "fix");
        assert_eq!(prs[0].base_branch, "main");
        assert_eq!(prs[0].labels[0].name, "bug");
        assert_eq!(prs[0].created, Some(1_792_056_871));
        assert_eq!(prs[1].author, "unknown");
        assert!(prs[1].draft);
        assert!(parse_github_prs(r#"{"message": "Not Found"}"#).is_err());
    }

    #[test]
    fn a_stored_pull_request_round_trips_through_json() {
        let prs = parse_github_prs(
            r#"[{"number": 1, "title": "T", "state": "open", "labels": [{"name": "x", "color": "fff"}]}]"#,
        )
        .unwrap();
        let json = serde_json::to_string(&prs).unwrap();
        let back: Vec<PullRequest> = serde_json::from_str(&json).unwrap();
        assert_eq!(back[0].number, 1);
        assert_eq!(back[0].labels, prs[0].labels);
    }

    #[test]
    fn comments_read_author_body_and_time() {
        let comments = parse_pr_comments(
            r#"[{"user": {"login": "bob"}, "body": "LGTM", "created_at": "2026-10-15T09:34:31Z"}]"#,
        )
        .unwrap();
        assert_eq!(comments[0].author, "bob");
        assert_eq!(comments[0].body, "LGTM");
        assert_eq!(comments[0].created, Some(1_792_056_871));
    }

    // ReviewAction::to_string

    #[test]
    fn review_action_to_string_approve() {
        assert_eq!(ReviewAction::Approve.to_string(), "APPROVE");
    }

    #[test]
    fn review_action_to_string_request_changes() {
        assert_eq!(ReviewAction::RequestChanges.to_string(), "REQUEST_CHANGES");
    }

    #[test]
    fn review_action_to_string_comment() {
        assert_eq!(ReviewAction::Comment.to_string(), "COMMENT");
    }

    // PrState

    #[test]
    fn pr_state_to_string_open() {
        assert_eq!(PrState::Open.to_string(), "open");
    }

    #[test]
    fn pr_state_to_string_closed() {
        assert_eq!(PrState::Closed.to_string(), "closed");
    }

    #[test]
    fn pr_state_to_string_merged() {
        assert_eq!(PrState::Merged.to_string(), "merged");
    }

    #[test]
    fn pr_state_from_str_open() {
        assert_eq!(PrState::from_str("open"), Ok(PrState::Open));
    }

    #[test]
    fn pr_state_from_str_closed() {
        assert_eq!(PrState::from_str("closed"), Ok(PrState::Closed));
    }

    #[test]
    fn pr_state_from_str_merged() {
        assert_eq!(PrState::from_str("merged"), Ok(PrState::Merged));
    }

    #[test]
    fn pr_state_from_str_unknown() {
        assert_eq!(PrState::from_str("banana"), Err(()));
    }

    // PullRequest

    #[test]
    fn pull_request_creation() {
        let pr = PullRequest {
            number: 42,
            title: "Add feature".into(),
            body: Some("Implementation details".into()),
            state: PrState::Open,
            author: "alice".into(),
            author_avatar: None,
            created: parse_github_timestamp("2024-01-15T10:30:00Z"),
            labels: vec![GithubLabel {
                name: "enhancement".into(),
                color: "00ff00".into(),
            }],
            head_branch: "feature-x".into(),
            head_repo: None,
            base_branch: "main".into(),
            draft: false,
        };
        assert_eq!(pr.number, 42);
        assert_eq!(pr.title, "Add feature");
        assert!(pr.body.is_some());
        assert_eq!(pr.state, PrState::Open);
        assert_eq!(pr.labels.len(), 1);
        assert!(!pr.draft);
    }

    fn listed(number: u64, branch: &str, state: PrState, head_repo: Option<&str>) -> PullRequest {
        PullRequest {
            number,
            title: format!("PR {number}"),
            body: None,
            state,
            author: "ada".into(),
            author_avatar: None,
            created: None,
            labels: Vec::new(),
            head_branch: branch.into(),
            head_repo: head_repo.map(String::from),
            base_branch: "main".into(),
            draft: false,
        }
    }

    #[test]
    fn a_branch_finds_its_open_pull_request() {
        let prs = [
            listed(7, "feature", PrState::Open, Some("acme/widgets")),
            listed(5, "old", PrState::Merged, Some("acme/widgets")),
            listed(4, "stored-before-repos", PrState::Open, None),
        ];
        let branches = branch_pull_requests(&prs, "acme", "widgets");
        assert_eq!(branches.get("feature").map(|pr| pr.number), Some(7));
        assert_eq!(
            branches.get("feature").map(|pr| pr.title.as_str()),
            Some("PR 7")
        );
        assert!(
            !branches.contains_key("old"),
            "a merged pull request is not open"
        );
        assert_eq!(
            branches.get("stored-before-repos").map(|pr| pr.number),
            Some(4)
        );
    }

    #[test]
    fn a_forks_branch_of_the_same_name_is_not_ours() {
        let prs = [
            listed(9, "main", PrState::Open, Some("stranger/widgets")),
            listed(8, "fix", PrState::Open, Some("ACME/Widgets")),
        ];
        let branches = branch_pull_requests(&prs, "acme", "widgets");
        assert!(!branches.contains_key("main"));
        assert_eq!(branches.get("fix").map(|pr| pr.number), Some(8));
    }

    #[test]
    fn the_most_recently_updated_pull_request_wins_a_branch() {
        let prs = [
            listed(12, "feature", PrState::Open, None),
            listed(3, "feature", PrState::Open, None),
        ];
        let branches = branch_pull_requests(&prs, "acme", "widgets");
        assert_eq!(branches.get("feature").map(|pr| pr.number), Some(12));
        assert!(branch_pull_requests(&[], "acme", "widgets").is_empty());
    }

    #[test]
    fn the_head_repository_is_read_from_the_list() {
        let prs = parse_github_prs(
            r#"[{"number": 1, "state": "open", "head": {"ref": "fix", "repo": {"full_name": "acme/widgets"}}},
                {"number": 2, "state": "open", "head": {"ref": "gone", "repo": null}}]"#,
        )
        .unwrap();
        assert_eq!(prs[0].head_repo.as_deref(), Some("acme/widgets"));
        assert_eq!(prs[1].head_repo, None);
    }

    // PrComment

    #[test]
    fn pr_comment_creation() {
        let comment = PrComment {
            body: "Looks good!".into(),
            author: "bob".into(),
            author_avatar: None,
            created: parse_github_timestamp("2024-02-01T12:00:00Z"),
        };
        assert_eq!(comment.body, "Looks good!");
        assert_eq!(comment.author, "bob");
    }
}

#[cfg(test)]
mod view_tests {
    use gpui::{div, point, px, Context, Entity, MouseButton, Render, Window};
    use rgitui_test_support::ViewTest;

    use super::*;

    fn pull_request() -> PullRequest {
        PullRequest {
            number: 92,
            title: "feat(i18n): translate what git operations report".into(),
            body: Some(
                "## Verified\n\n- `cargo clippy --workspace --all-targets -D warnings`: clean.\n\
                 - Tests: all passing."
                    .into(),
            ),
            state: PrState::Merged,
            author: "noahbclarkson".into(),
            author_avatar: None,
            created: parse_github_timestamp("2026-10-15T09:34:31Z"),
            labels: vec![GithubLabel {
                name: "i18n".into(),
                color: "fbca04".into(),
            }],
            head_branch: "feat/i18n-git-messages".into(),
            head_repo: Some("noahbclarkson/rgitui".into()),
            base_branch: "main".into(),
            draft: false,
        }
    }

    /// The panel as the workspace mounts it, showing one pull request that
    /// was opened from the list, with a comment loaded.
    struct Host {
        panel: Entity<PrsPanel>,
    }

    impl Host {
        fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
            rgitui_settings::init_test(cx);
            let bindings = crate::keymap::loader::load_from_content("", cx).bindings;
            cx.bind_keys(bindings);
            let github_data = cx.new(|_| GithubDataService::new());
            let panel = cx.new(|cx| {
                let mut panel = PrsPanel::new(cx, github_data);
                panel.github_owner = "noahbclarkson".into();
                panel.github_repo = "rgitui".into();
                panel.prs = vec![pull_request()].into();
                panel.selected_index = Some(0);
                panel.selected_pr = Some(pull_request());
                panel.selected_comments = vec![PrComment {
                    author: "reviewer".into(),
                    author_avatar: None,
                    body: "Looks **good**.".into(),
                    created: parse_github_timestamp("2026-10-16T10:00:00Z"),
                }];
                panel.view_mode = PrsPanelView::Detail;
                panel
            });
            Self { panel }
        }
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .key_context("Workspace")
                .w(px(430.))
                .h(px(800.))
                .child(self.panel.clone())
        }
    }

    fn clipboard(host: &ViewTest<Host>) -> Option<String> {
        host.read(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }

    /// Title, description and comment are one selectable text: a click in the
    /// title, select all and copy takes all three, as they read.
    #[test]
    fn the_whole_pull_request_can_be_selected_and_copied() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        host.simulate_click(point(px(24.), px(56.)), MouseButton::Left);

        host.simulate_keystroke("secondary-a");
        host.simulate_keystroke("secondary-c");

        let copied = clipboard(&host).expect("something was copied");
        assert!(
            copied.starts_with("feat(i18n): translate what git operations report"),
            "{copied:?}"
        );
        assert!(copied.contains("Verified\n\ncargo clippy --workspace --all-targets -D warnings: clean.\nTests: all passing."), "{copied:?}");
        assert!(copied.ends_with("Looks good."), "{copied:?}");
    }

    /// Escape clears a selection first, and only then goes back to the list.
    #[test]
    fn escape_clears_the_selection_then_returns_to_the_list() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        host.simulate_click(point(px(24.), px(56.)), MouseButton::Left);
        host.simulate_keystroke("secondary-a");

        host.simulate_keystroke("escape");
        let still_detail =
            host.read(|host, cx| host.panel.read(cx).view_mode == PrsPanelView::Detail);
        assert!(still_detail, "the first Escape only clears the selection");

        host.simulate_keystroke("escape");
        let back = host.read(|host, cx| host.panel.read(cx).view_mode == PrsPanelView::List);
        assert!(back, "the second Escape goes back to the list");
    }

    fn github_remote(name: &str, repo: &str) -> rgitui_git::RemoteInfo {
        rgitui_git::RemoteInfo {
            name: name.into(),
            url: Some(format!("https://github.com/{repo}.git")),
            push_url: None,
        }
    }

    /// The panel on its list, with what it asked the workspace for.
    struct Listing {
        panel: Entity<PrsPanel>,
        events: Vec<PrsPanelEvent>,
    }

    impl Listing {
        fn new(token: Option<&str>, cx: &mut Context<Self>) -> Self {
            rgitui_settings::init_test(cx);
            let github_data = cx.new(|_| GithubDataService::new());
            let panel = cx.new(|cx| PrsPanel::new(cx, github_data));
            // As the workspace does: it reads the panel to answer.
            cx.subscribe(&panel, |this, panel, event: &PrsPanelEvent, cx| {
                let _ = panel.read(cx).shown_remote();
                this.events.push(event.clone());
            })
            .detach();
            let remotes = GithubRemotes::new(&[
                github_remote("origin", "ada/widgets"),
                github_remote("upstream", "acme/widgets"),
            ]);
            panel.update(cx, |panel, cx| {
                panel.configure(token.map(String::from), remotes, cx)
            });
            Self {
                panel,
                events: Vec::new(),
            }
        }
    }

    impl Render for Listing {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(430.)).h(px(600.)).child(self.panel.clone())
        }
    }

    /// The new-pull-request button opens the dialog through the workspace.
    /// Calling the workspace from inside the panel's own update is a crash.
    #[test]
    fn the_new_button_asks_the_workspace_for_the_dialog() {
        let mut signed_in = ViewTest::open(|_, cx| Listing::new(Some("token"), cx));
        signed_in.draw();
        // Second from the right in the 32px toolbar.
        for x in (330..420).step_by(6) {
            signed_in.simulate_click(point(px(x as f32), px(16.)), MouseButton::Left);
        }
        signed_in.read(|listing, _| {
            assert!(
                listing
                    .events
                    .iter()
                    .any(|event| matches!(event, PrsPanelEvent::CreatePrRequested)),
                "{:?}",
                listing.events
            )
        });

        let mut signed_out = ViewTest::open(|_, cx| Listing::new(None, cx));
        signed_out.draw();
        for x in (330..420).step_by(6) {
            signed_out.simulate_click(point(px(x as f32), px(16.)), MouseButton::Left);
        }
        signed_out.read(|listing, _| assert!(listing.events.is_empty(), "{:?}", listing.events));
    }

    #[test]
    fn a_repository_github_hides_offers_to_sign_in() {
        let mut signed_out = ViewTest::open(|_, cx| Listing::new(None, cx));
        signed_out.update(|listing, _, cx| {
            listing.panel.update(cx, |panel, cx| {
                panel.auth_required = true;
                cx.notify();
            })
        });
        signed_out.draw();
        for y in (120..560).step_by(10) {
            signed_out.simulate_click(point(px(215.), px(y as f32)), MouseButton::Left);
        }
        signed_out.read(|listing, _| {
            assert!(
                matches!(listing.events.first(), Some(PrsPanelEvent::SignInRequested)),
                "{:?}",
                listing.events
            )
        });
    }

    #[test]
    fn a_fork_lists_the_upstream_projects_pull_requests_and_can_switch() {
        let mut listing = ViewTest::open(|_, cx| Listing::new(Some("token"), cx));
        listing.update(|listing, _, cx| {
            listing.panel.update(cx, |panel, cx| {
                assert_eq!(panel.github_repository().as_deref(), Some("acme/widgets"));
                // A branch pushed to the fork is ours; upstream's own branch
                // of the same name is not.
                let mut ours = pull_request();
                ours.state = PrState::Open;
                ours.head_branch = "main".into();
                let mut theirs = ours.clone();
                (theirs.number, theirs.head_repo) = (7, Some("acme/widgets".into()));
                (ours.number, ours.head_repo) = (8, Some("ada/widgets".into()));
                panel.set_branch_prs(&[theirs, ours], 1, cx);
                assert_eq!(
                    panel.pull_request_for_branch("main").map(|pr| pr.number),
                    Some(8)
                );

                panel.choose_repository("ada/widgets", cx);
                assert_eq!(panel.github_repository().as_deref(), Some("ada/widgets"));
                let remotes = panel.remotes.clone();
                panel.configure(Some("another-token".into()), remotes, cx);
                assert_eq!(
                    panel.github_repository().as_deref(),
                    Some("ada/widgets"),
                    "the choice outlives a new token"
                );
            })
        });
    }

    /// Reviews are kept per pull request: going back, or on to another one
    /// while GitHub is still answering, loses nothing.
    #[test]
    fn a_late_review_result_leaves_another_draft_alone() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        let panel = host.read(|host, _| host.panel.clone());
        let write = |host: &mut ViewTest<Host>, text: &str| {
            panel_focus_review(host);
            host.simulate_input(text);
        };
        fn panel_focus_review(host: &mut ViewTest<Host>) {
            host.update(|host, window, cx| {
                let input = host.panel.read(cx).review_comment_input.clone();
                input.update(cx, |input, cx| input.focus(window, cx));
            });
        }
        host.update(|host, _, cx| {
            host.panel.update(cx, |panel, cx| {
                let mut second = pull_request();
                second.number = 93;
                let mut first = pull_request();
                first.state = PrState::Open;
                second.state = PrState::Open;
                panel.github_token = Some("token".into());
                panel.prs = vec![first, second].into();
                panel.select_pr(0, cx);
            })
        });
        host.draw();
        write(&mut host, "on the first");
        host.update(|host, _, cx| host.panel.update(cx, |panel, cx| panel.select_pr(1, cx)));
        host.draw();
        write(&mut host, "on the second");

        host.update(|host, window, cx| {
            host.panel.update(cx, |panel, cx| {
                let text = |panel: &PrsPanel, cx: &Context<PrsPanel>| {
                    panel.review_comment_input.read(cx).text().to_string()
                };
                let first = ("noahbclarkson/rgitui".to_string(), 92);
                assert_eq!(panel.reviews[&first].text, "on the first");
                assert_eq!(text(panel, cx), "on the second");

                panel.finish_review(&first, ReviewAction::Comment, "on the first", Ok(()), cx);
                assert_eq!(text(panel, cx), "on the second");
                assert!(panel.reviews[&panel.review_key().unwrap()].result.is_none());

                panel.go_back(window, cx);
                panel.select_pr(1, cx);
                assert_eq!(text(panel, cx), "on the second");
                panel.select_pr(0, cx);
                assert_eq!(text(panel, cx), "", "what was sent is not a draft any more");
                assert!(panel.reviews[&first].is_blank());
            })
        });
        drop(panel);
    }

    #[test]
    fn only_an_approval_can_go_without_a_comment() {
        assert!(!ReviewAction::Approve.needs_text());
        assert!(ReviewAction::RequestChanges.needs_text());
        assert!(ReviewAction::Comment.needs_text());
        let review = Review {
            text: " \n".into(),
            ..Review::default()
        };
        assert!(review.is_blank());
    }
}
