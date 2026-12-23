use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, uniform_list, App, ClickEvent, Context, ElementId, EventEmitter, FocusHandle, Render,
    ScrollStrategy, SharedString, Task, UniformListScrollHandle, Window,
};
use serde::{Deserialize, Serialize};

use crate::github_api::page_url;
use crate::github_data_service::{
    now_secs, token_fingerprint, GithubDataService, GithubLoad, GithubRequest, GithubSnapshot,
    GithubUpdate, GithubUpdates, Pagination,
};
use crate::github_feed::{
    feed_notice, load_more_footer, prefetch_candidates, retained_selection, DetailPrefetcher,
    PagedRows, POLL_INTERVAL,
};
use crate::github_view::{
    comment_thread, comments_loading, error_state, github_item_url, loading_rows,
    open_on_github_tooltip, parse_github_timestamp, small_avatar_url, CommentView, DetailHeader,
    GithubLabel, ItemRow, ItemState, LoadError,
};
use crate::markdown_view::{
    render_markdown_with, GithubRepoRef, MarkdownOptions, MarkdownSelection,
};
use gpui::Entity;
use rgitui_i18n::{key, t, tp};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    scrollable, Button, ButtonSize, ButtonStyle, EmptyState, Icon, IconButton, IconName, IconSize,
    Label, LabelSize, Scrollbar, Spinner, SpinnerSize, TextInput, TextInputEvent,
};

use crate::keymap;
use crate::CommandId;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub body: Option<String>,
    pub state: IssueState,
    pub author: String,
    pub author_avatar: Option<String>,
    /// When it was opened, in seconds since the epoch.
    pub created: Option<i64>,
    pub labels: Vec<GithubLabel>,
    pub comments_count: u32,
}

impl Issue {
    fn item_state(&self) -> ItemState {
        match self.state {
            IssueState::Open => ItemState::IssueOpen,
            IssueState::Closed => ItemState::IssueClosed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum IssueState {
    Open,
    Closed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IssueComment {
    pub author: String,
    pub author_avatar: Option<String>,
    pub body: String,
    pub created: Option<i64>,
}

#[derive(Debug, Clone)]
pub enum IssuesPanelEvent {
    IssueSelected(Issue, Vec<IssueComment>),
}

impl EventEmitter<IssuesPanelEvent> for IssuesPanel {}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum IssueFilter {
    Open,
    Closed,
    All,
}

impl IssueFilter {
    fn api_value(&self) -> &str {
        match self {
            IssueFilter::Open => "open",
            IssueFilter::Closed => "closed",
            IssueFilter::All => "all",
        }
    }

    /// The filter's label in the active language.
    fn label(&self) -> SharedString {
        match self {
            IssueFilter::Open => t!("common.filter.open"),
            IssueFilter::Closed => t!("common.filter.closed"),
            IssueFilter::All => t!("common.filter.all"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum IssuesPanelView {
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
enum IssueListMode {
    Filter(IssueFilter),
    Search(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct IssueListRequestKey {
    identity: GithubRequestIdentity,
    mode: IssueListMode,
}

/// The open issue as the refreshed `rows` have it, and whether its comments
/// are to be asked for again: GitHub counts a different number of them than
/// the copy on screen was opened with. `None` when the rows no longer list it,
/// which leaves the copy on screen as it is.
fn refreshed_open_issue(open: &Issue, rows: &[Issue]) -> Option<(Issue, bool)> {
    let row = rows.iter().find(|row| row.number == open.number)?;
    Some((row.clone(), row.comments_count != open.comments_count))
}

fn filter_change_requires_fetch(
    current_filter: &IssueFilter,
    next_filter: &IssueFilter,
    had_search: bool,
) -> bool {
    had_search || current_filter != next_filter
}

pub struct IssuesPanel {
    github_data: Entity<GithubDataService>,
    /// The rows shown: the first page (every page, for open issues) followed
    /// by the pages fetched with Load more.
    issues: Arc<[Issue]>,
    pages: PagedRows<Issue>,
    selected_index: Option<usize>,
    /// GitHub is being asked whether the list changed. The rows stay on
    /// screen meanwhile; only an empty list shows placeholders.
    list_loading: bool,
    error: Option<LoadError>,
    /// Set when a fetch failed with 401/403/404 and no token is configured —
    /// drives a "sign in" empty state instead of a raw error.
    auth_required: bool,
    filter: IssueFilter,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    github_token: Option<String>,
    github_owner: String,
    github_repo: String,
    view_mode: IssuesPanelView,
    selected_issue: Option<Issue>,
    selected_comments: Vec<IssueComment>,
    comments_loading: bool,
    /// Detail-scoped error surfaced when an issue's comments fail to load. Kept
    /// separate from `error` so a transient comment-fetch failure
    /// renders inside the detail view instead of leaking into the list view.
    comments_error: Option<String>,
    /// The list the rows belong to.
    loaded_list_key: Option<IssueListRequestKey>,
    /// When GitHub last confirmed the rows, in seconds since the epoch.
    fetched_at: Option<u64>,
    loading_more: bool,
    /// Requests are held back for the rate limit until then.
    paused_until: Option<u64>,
    /// The active tab's right panel is showing this panel. Only then does it
    /// talk to GitHub.
    visible: bool,
    window_active: bool,
    /// Something happened while the panel was hidden that makes the rows
    /// worth asking about the moment it shows.
    revalidate_on_show: bool,
    list_task: Option<Task<()>>,
    more_task: Option<Task<()>>,
    comments_task: Option<Task<()>>,
    poll_task: Option<Task<()>>,
    prefetch: DetailPrefetcher,
    search_query: Option<String>,
    is_searching: bool,
    query_input: Entity<TextInput>,
    /// Selection across the open issue's title, body and comments.
    selection: MarkdownSelection,
    /// When the description was last copied, for the button's check mark.
    body_copied_at: Option<std::time::Instant>,
}

impl IssuesPanel {
    pub(crate) fn new(cx: &mut Context<Self>, github_data: Entity<GithubDataService>) -> Self {
        Self {
            github_data,
            issues: Vec::new().into(),
            pages: PagedRows::new(),
            selected_index: None,
            list_loading: false,
            error: None,
            selection: MarkdownSelection::new(cx),
            body_copied_at: None,
            auth_required: false,
            filter: IssueFilter::Open,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            github_token: None,
            github_owner: String::new(),
            github_repo: String::new(),
            view_mode: IssuesPanelView::List,
            selected_issue: None,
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
            search_query: None,
            is_searching: false,
            query_input: {
                let query_input = cx.new(|cx| {
                    let mut ti = TextInput::new(cx);
                    ti.set_placeholder_message(key!("issues.search.placeholder"));
                    ti
                });
                let input = query_input.clone();
                cx.subscribe(
                    &query_input,
                    move |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                        TextInputEvent::Submit => {
                            let query = input.read(cx).text().to_string();
                            this.submit_search(query, cx);
                        }
                        TextInputEvent::Blurred => {}
                        TextInputEvent::Changed(_) => {}
                    },
                )
                .detach();
                query_input
            },
        }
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

    fn current_display_key(&self) -> Option<IssueListRequestKey> {
        let identity = self.request_identity()?;
        let mode = self
            .search_query
            .as_ref()
            .map(|query| IssueListMode::Search(query.clone()))
            .unwrap_or_else(|| IssueListMode::Filter(self.filter.clone()));
        Some(IssueListRequestKey { identity, mode })
    }

    fn invalidate_requests_and_data(&mut self, cx: &mut Context<Self>) {
        self.list_task = None;
        self.comments_task = None;
        self.list_loading = false;
        self.comments_loading = false;
        self.clear_rows();
        self.paused_until = None;
        self.selected_issue = None;
        self.selected_comments.clear();
        self.comments_error = None;
        self.view_mode = IssuesPanelView::List;
        self.search_query = None;
        self.is_searching = false;
        self.query_input.update(cx, |input, cx| input.clear(cx));
    }

    pub fn clear_configuration(&mut self, cx: &mut Context<Self>) {
        if self.github_token.is_none()
            && self.github_owner.is_empty()
            && self.github_repo.is_empty()
        {
            return;
        }
        self.invalidate_requests_and_data(cx);
        self.github_token = None;
        self.github_owner.clear();
        self.github_repo.clear();
        self.error = None;
        self.auth_required = false;
        cx.notify();
    }

    pub fn configure(
        &mut self,
        token: Option<String>,
        owner: String,
        repo: String,
        cx: &mut Context<Self>,
    ) {
        // Idempotent: a repository refresh fires on every working-tree change,
        // so skip the notify churn when nothing actually changed.
        if self.github_token == token && self.github_owner == owner && self.github_repo == repo {
            return;
        }
        let now_configured = !owner.is_empty() && !repo.is_empty();
        self.invalidate_requests_and_data(cx);
        self.github_token = token;
        self.github_owner = owner;
        self.github_repo = repo;
        // Clear an error from the previous remote once a valid one is known
        // (it loads asynchronously after the tab opens).
        if now_configured {
            self.error = None;
            self.auth_required = false;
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

    fn force_fetch_issues(&mut self, cx: &mut Context<Self>) {
        self.revalidate(true, cx);
    }

    fn retry_current_request(&mut self, cx: &mut Context<Self>) {
        self.force_fetch_issues(cx);
    }

    /// The list, and the open issue's comments, revalidated when older than
    /// the freshness window or when `force` is set.
    fn revalidate(&mut self, force: bool, cx: &mut Context<Self>) {
        self.load_list(force, cx);
        if self.view_mode == IssuesPanelView::Detail {
            if let Some(issue) = self.selected_issue.clone() {
                self.load_comments(&issue, force, cx);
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
        self.selected_issue.as_ref().map(|issue| issue.number)
    }

    /// Public repositories are readable without a token, so requests go out
    /// unauthenticated when none is configured; auth failures are reported
    /// through `auth_required`.
    fn request_token(&self) -> Option<String> {
        self.github_token.clone().filter(|token| !token.is_empty())
    }

    /// Page `page` of the current list or search. Open issues are few enough
    /// to fetch whole; closed ones and search results come a page at a time.
    fn list_request(&self, page: usize) -> Option<GithubRequest<Issue>> {
        self.request_identity()?;
        let owner = self.github_owner.clone();
        let repo = self.github_repo.clone();
        let request = match &self.search_query {
            Some(query) => GithubRequest {
                url: page_url(&github_issue_search_url(&owner, &repo, query), page),
                pagination: Pagination::FirstPage,
                parse: parse_github_issue_search,
                token: self.request_token(),
                owner,
                repo,
            },
            None => GithubRequest {
                url: page_url(
                    &github_issues_url(&owner, &repo, self.filter.api_value()),
                    page,
                ),
                pagination: if self.filter == IssueFilter::Open && page == 1 {
                    Pagination::All
                } else {
                    Pagination::FirstPage
                },
                parse: parse_github_issues,
                token: self.request_token(),
                owner,
                repo,
            },
        };
        Some(request)
    }

    fn comments_request(&self, number: u64) -> Option<GithubRequest<IssueComment>> {
        self.request_identity()?;
        Some(GithubRequest {
            owner: self.github_owner.clone(),
            repo: self.github_repo.clone(),
            url: github_comments_url(&self.github_owner, &self.github_repo, number),
            token: self.request_token(),
            pagination: Pagination::All,
            parse: parse_github_comments,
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
        let (Some(key), Some(request)) = (self.current_display_key(), self.list_request(1)) else {
            cx.notify();
            return;
        };
        if self.loaded_list_key.as_ref() != Some(&key) {
            // Another filter's or search's rows must not stand in for these.
            self.clear_rows();
            self.error = None;
            self.auth_required = false;
        }
        log::debug!(
            "load_issues: {}/{} mode={:?} force={}",
            self.github_owner,
            self.github_repo,
            key.mode,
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
        key: &IssueListRequestKey,
        update: GithubUpdate<Issue>,
        cx: &mut Context<Self>,
    ) {
        if self.current_display_key().as_ref() != Some(key) {
            return;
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
                log::debug!("load_issues complete: {} rows", snapshot.items.len());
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
        cx.notify();
    }

    fn show_first_pages(
        &mut self,
        key: &IssueListRequestKey,
        snapshot: GithubSnapshot<Issue>,
        cx: &mut Context<Self>,
    ) {
        let in_doubt =
            self.pages
                .set_first(snapshot.items, snapshot.pages, snapshot.has_more, |issue| {
                    issue.number
                });
        self.fetched_at = Some(snapshot.fetched_at);
        self.loaded_list_key = Some(key.clone());
        self.rebuild_rows(cx);
        if !in_doubt.is_empty() {
            self.confirm_later_pages(in_doubt, cx);
        }
    }

    /// Rebuild the rows from the pages, keeping the selection on the issue it
    /// was on wherever that has moved, and the open issue in step with its
    /// row.
    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let selected = self
            .selected_index
            .and_then(|index| self.issues.get(index))
            .map(|issue| issue.number);
        self.issues = self.pages.rows(|issue| issue.number).into();
        self.selected_index = retained_selection(selected, &self.issues, |issue| issue.number);
        self.follow_open_issue(cx);
    }

    /// The issue open in the detail view is a copy of its row from when it
    /// was opened, and only the list is asked about again. Without this the
    /// copy went stale: an issue opened with no comments kept saying so, and
    /// since an issue nobody has commented on is never asked for comments,
    /// its first comment could not arrive until it was opened again.
    fn follow_open_issue(&mut self, cx: &mut Context<Self>) {
        let Some((issue, comments_changed)) = self
            .selected_issue
            .as_ref()
            .and_then(|open| refreshed_open_issue(open, &self.issues))
        else {
            return;
        };
        // A selection is offsets into the text that was on screen.
        if self
            .selected_issue
            .as_ref()
            .is_some_and(|open| open.title != issue.title || open.body != issue.body)
        {
            self.selection.clear();
        }
        self.selected_issue = Some(issue.clone());
        // The count is GitHub saying the thread is not the one stored, so the
        // stored copy's age does not excuse it from being asked about.
        if comments_changed && self.view_mode == IssuesPanelView::Detail {
            self.load_comments(&issue, true, cx);
        }
    }

    fn clear_rows(&mut self) {
        self.issues = Vec::new().into();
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
    ) -> Option<GithubUpdates<Issue>> {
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
        let (Some(key), Some(updates)) = (
            self.current_display_key(),
            self.page_updates(page, false, cx),
        ) else {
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
        let Some(key) = self.current_display_key() else {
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
                        panel.rebuild_rows(cx);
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
        key: &IssueListRequestKey,
        page: usize,
        update: GithubUpdate<Issue>,
        cx: &mut Context<Self>,
    ) {
        if self.loaded_list_key.as_ref() != Some(key) {
            return;
        }
        match update {
            GithubUpdate::Cached(snapshot) | GithubUpdate::Fresh(snapshot) => {
                self.pages.set_page(page, snapshot.items, snapshot.has_more);
                self.rebuild_rows(cx);
            }
            GithubUpdate::Paused { until } => self.paused_until = Some(until),
            GithubUpdate::Failed(error) => self.error = Some(LoadError::from_collection(&error)),
        }
        cx.notify();
    }

    /// Load `issue`'s comments. An issue the list says nobody has commented
    /// on needs no request at all.
    fn load_comments(&mut self, issue: &Issue, force: bool, cx: &mut Context<Self>) {
        if issue.comments_count == 0 && !force {
            self.comments_task = None;
            self.comments_loading = false;
            return;
        }
        let number = issue.number;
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
        update: GithubUpdate<IssueComment>,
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
                if let Some(issue) = self.selected_issue.clone() {
                    cx.emit(IssuesPanelEvent::IssueSelected(
                        issue,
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
                    self.comments_error = Some(error.message);
                }
            }
        }
        cx.notify();
    }

    /// Fetch ahead the comments of the first rows and of the row under the
    /// keyboard, so opening one shows them at once. Only with a token: an
    /// authenticated request for something unchanged is free, an anonymous
    /// one spends a sixtieth of the hour's allowance. Issues nobody has
    /// commented on are skipped; there is nothing to fetch.
    fn queue_prefetch(&mut self, focused: Option<u64>, cx: &mut Context<Self>) {
        let paused = self
            .github_data
            .read(cx)
            .paused_until(self.github_token.as_deref(), "core", now_secs())
            .is_some();
        if !self.visible || !self.has_token() || paused {
            return;
        }
        let commented = |number: &u64| {
            self.issues
                .iter()
                .any(|issue| issue.number == *number && issue.comments_count > 0)
        };
        let candidates: Vec<u64> =
            prefetch_candidates(self.issues.iter().map(|issue| issue.number), focused)
                .into_iter()
                .filter(commented)
                .collect();
        self.prefetch.enqueue(candidates);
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

    fn select_issue(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(issue) = self.issues.get(index).cloned() else {
            return;
        };
        self.selected_index = Some(index);
        self.selected_issue = Some(issue.clone());
        self.selection.clear();
        self.body_copied_at = None;
        self.selected_comments = Vec::new();
        self.comments_error = None;
        self.view_mode = IssuesPanelView::Detail;
        self.load_comments(&issue, false, cx);
        cx.notify();
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        self.selection.clear();
        self.comments_task = None;
        self.comments_loading = false;
        self.view_mode = IssuesPanelView::List;
        self.selected_issue = None;
        self.selected_comments = Vec::new();
        self.comments_error = None;
        cx.notify();
    }

    fn set_filter(&mut self, filter: IssueFilter, cx: &mut Context<Self>) {
        self.is_searching = false;
        let had_search = self.search_query.is_some();
        self.search_query = None;
        if had_search {
            self.query_input.update(cx, |input, cx| input.clear(cx));
        }
        if filter_change_requires_fetch(&self.filter, &filter, had_search) {
            self.filter = filter;
            self.load_list(false, cx);
        }
    }

    fn toggle_search(&mut self, cx: &mut Context<Self>) {
        let had_query = self.search_query.is_some();
        self.is_searching = !self.is_searching;
        if !self.is_searching {
            self.search_query = None;
            // Leaving a search restores the filtered list it replaced.
            if had_query || self.issues.is_empty() {
                self.load_list(false, cx);
            }
        }
        cx.notify();
    }

    fn submit_search(&mut self, query: String, cx: &mut Context<Self>) {
        let query = query.trim();
        self.is_searching = false;
        self.search_query = (!query.is_empty()).then(|| query.to_string());
        self.load_list(false, cx);
    }

    /// Runs a keyboard command scoped to the shared `List` group.
    fn dispatch_command(&mut self, cmd: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        if self.view_mode == IssuesPanelView::Detail {
            if cmd == CommandId::Cancel {
                self.go_back(window, cx);
            }
            return;
        }

        // While the search field is open it owns Enter; propagating lets the
        // field's own submission run the search instead of opening a row.
        if self.is_searching && cmd == CommandId::Confirm {
            cx.propagate();
            return;
        }

        let count = self.issues.len();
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
                    self.select_issue(index, cx);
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
        if let Some(number) = self.issues.get(row).map(|issue| issue.number) {
            self.queue_prefetch(Some(number), cx);
        }
        cx.notify();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors();

        if self.view_mode == IssuesPanelView::Detail {
            return self.render_detail_toolbar(cx);
        }

        let is_open = self.filter == IssueFilter::Open;
        let is_closed = self.filter == IssueFilter::Closed;
        let is_all = self.filter == IssueFilter::All;

        let issue_count = self.issues.len();
        let search_query = self.search_query.clone();

        div()
            .h_flex()
            .w_full()
            .h(rgitui_theme::rems_from_px(32.))
            .px(px(12.))
            .gap(px(6.))
            .items_center()
            .bg(colors.surface_background)
            .border_b_1()
            .border_color(colors.border_variant)
            // The tab already names the panel, so the strip says how many are
            // listed, or what was searched for; it gives way first in a narrow
            // panel so the filter and the actions are never clipped.
            .child(div().flex_1().min_w_0().map(|el| {
                match search_query {
                    Some(query) => el.child(
                        Label::new(t!("issues.search.active", query = query))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    ),
                    None if issue_count > 0 => el.child(
                        Label::new(tp!("issues.count", issue_count))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    ),
                    None => el,
                }
            }))
            .when(!self.is_searching, |el| {
                el.child(
                    div()
                        .h_flex()
                        .flex_none()
                        .h(rgitui_theme::rems_from_px(22.))
                        .rounded_medium()
                        .border_1()
                        .border_color(colors.border_variant)
                        .overflow_hidden()
                        .child(
                            Button::new("filter-open", IssueFilter::Open.label())
                                .size(ButtonSize::Compact)
                                .style(if is_open {
                                    ButtonStyle::Filled
                                } else {
                                    ButtonStyle::Transparent
                                })
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.set_filter(IssueFilter::Open, cx);
                                })),
                        )
                        .child(
                            Button::new("filter-closed", IssueFilter::Closed.label())
                                .size(ButtonSize::Compact)
                                .style(if is_closed {
                                    ButtonStyle::Filled
                                } else {
                                    ButtonStyle::Transparent
                                })
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.set_filter(IssueFilter::Closed, cx);
                                })),
                        )
                        .child(
                            Button::new("filter-all", IssueFilter::All.label())
                                .size(ButtonSize::Compact)
                                .style(if is_all {
                                    ButtonStyle::Filled
                                } else {
                                    ButtonStyle::Transparent
                                })
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.set_filter(IssueFilter::All, cx);
                                })),
                        ),
                )
            })
            .when(self.is_searching, |el| {
                el.child(
                    div()
                        .id("issues-search-input-container")
                        .h(rgitui_theme::rems_from_px(24.))
                        .flex_1()
                        .max_w(px(200.))
                        .child(self.query_input.clone()),
                )
            })
            .child(
                IconButton::new("issues-search", IconName::Search)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .tooltip(t!("issues.search.tooltip"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.toggle_search(cx);
                    })),
            )
            .child(if self.list_loading && !self.issues.is_empty() {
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
                IconButton::new("issues-refresh", IconName::Refresh)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .tooltip(t!("common.refresh"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        // Ask GitHub even within the freshness window, and
                        // discard any active search so Refresh always
                        // restores the normal filtered list.
                        this.is_searching = false;
                        this.search_query = None;
                        this.force_fetch_issues(cx);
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
        let Some(body) = self
            .selected_issue
            .as_ref()
            .and_then(|issue| issue.body.clone())
        else {
            return;
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(body));
        self.body_copied_at = Some(std::time::Instant::now());
        cx.notify();
        cx.spawn(
            async move |this: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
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
        let issue = self.selected_issue.as_ref();
        let url = issue.map(|issue| {
            github_item_url(
                &self.github_owner,
                &self.github_repo,
                "issues",
                issue.number,
            )
        });
        let has_body = issue
            .and_then(|issue| issue.body.as_deref())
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
                IconButton::new("issues-back", IconName::ChevronLeft)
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
                    Label::new(t!("issues.detail"))
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .when(has_body, |el| {
                el.child(
                    IconButton::new(
                        "issues-copy-body",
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
                    IconButton::new("issues-open-on-github", IconName::ExternalLink)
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
        let Some(issue) = &self.selected_issue else {
            return div().into_any_element();
        };
        let colors = cx.colors();
        let github = self.github_ref();

        let mut text = self
            .selection
            .container("issue-detail-text")
            .v_flex()
            .w_full()
            .gap_3()
            .child(
                DetailHeader {
                    title: &issue.title,
                    number: issue.number,
                    state: issue.item_state(),
                    author: &issue.author,
                    author_avatar: issue.author_avatar.as_deref(),
                    created: issue.created,
                    branches: None,
                    labels: &issue.labels,
                }
                .render(&self.selection, cx),
            );

        if let Some(body) = issue.body.as_deref().filter(|body| !body.trim().is_empty()) {
            let options = MarkdownOptions {
                github: github.clone(),
                load_remote_images: true,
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
            text = text.child(comments_loading());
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
                        Label::new(t!("common.comments.failed", error = err))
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

        scrollable(
            "issue-detail-scroll",
            div()
                .id("issue-detail-scroll")
                .flex_1()
                .min_h_0()
                .child(div().v_flex().w_full().p_3().child(text)),
        )
        .into_any_element()
    }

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

impl gpui::Focusable for IssuesPanel {
    fn focus_handle(&self, _: &gpui::App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for IssuesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel_bg = cx.colors().panel_background;

        let mut panel = div()
            .id("issues-panel")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "IssuesPanel List",
                    &["Menu"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(panel_bg);

        panel = panel.child(self.render_toolbar(cx));

        if self.view_mode == IssuesPanelView::Detail {
            panel = panel.child(self.render_detail(cx));
            return panel.into_any_element();
        }

        if self.github_owner.is_empty() || self.github_repo.is_empty() {
            return panel
                .child(self.render_empty_state(
                    IconName::Info,
                    t!("issues.no_remote"),
                    t!("issues.no_remote.description"),
                ))
                .into_any_element();
        }

        if self.auth_required && !self.has_token() {
            return panel
                .child(self.render_empty_state(
                    IconName::Settings,
                    t!("issues.sign_in"),
                    t!("common.github_auth.description"),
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
                        t!("github.load_failed.issues"),
                        error.description(self.has_token()),
                        "retry-issues",
                        cx.listener(|this, _: &ClickEvent, _, cx| this.retry_current_request(cx)),
                    ))
                    .into_any_element();
            }
        }
        if self.loaded_list_key.is_none() && paused_until.is_none() {
            return panel
                .child(loading_rows("issues-loading", cx))
                .into_any_element();
        }

        if let Some(notice) = feed_notice(
            paused_until,
            self.error.as_ref(),
            self.has_token(),
            "issues-notice-retry",
            cx.listener(|this, _: &ClickEvent, _, cx| this.retry_current_request(cx)),
            cx,
        ) {
            panel = panel.child(notice);
        }

        if self.issues.is_empty() {
            // Paused before anything was ever stored: the notice says why the
            // list is blank, and "nothing found" would not be true.
            if self.loaded_list_key.is_none() {
                return panel.into_any_element();
            }
            let empty_msg = match &self.filter {
                IssueFilter::Open => t!("issues.empty.open"),
                IssueFilter::Closed => t!("issues.empty.closed"),
                IssueFilter::All => t!("issues.empty.all"),
            };
            return panel
                .child(self.render_empty_state(
                    IconName::CheckCircle,
                    empty_msg,
                    t!("common.try_another_filter"),
                ))
                .into_any_element();
        }

        let issues_snapshot: Arc<[Issue]> = self.issues.clone();
        let selected_index = self.selected_index;
        let list_focused = self.focus_handle.contains_focused(window, cx);
        let weak = cx.weak_entity();

        panel = panel.child(
            uniform_list(
                "issues-list",
                issues_snapshot.len(),
                move |range: std::ops::Range<usize>, _window: &mut Window, cx: &mut App| {
                    range
                        .map(|ix| {
                            let issue = &issues_snapshot[ix];
                            let weak = weak.clone();
                            ItemRow {
                                id: ElementId::NamedInteger("issue-row".into(), ix as u64),
                                number: issue.number,
                                title: &issue.title,
                                state: issue.item_state(),
                                author: &issue.author,
                                created: issue.created,
                                labels: &issue.labels,
                                comments: Some(issue.comments_count),
                                selected: selected_index == Some(ix),
                                list_focused,
                            }
                            .render(
                                cx,
                                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                    weak.update(cx, |this, cx| {
                                        this.focus_handle.focus(window, cx);
                                        this.select_issue(ix, cx);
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
        panel = panel
            .child(Scrollbar::vertical("issues-scrollbar", self.scroll_handle.clone()).overlay());
        if self.pages.has_more() {
            panel = panel.child(load_more_footer(
                "issues-load-more",
                self.loading_more,
                cx.listener(|this, _: &ClickEvent, _, cx| this.load_more(cx)),
                cx,
            ));
        }

        panel.into_any_element()
    }
}

pub(crate) fn github_issues_url(owner: &str, repo: &str, state: &str) -> String {
    format!(
        "https://api.github.com/repos/{}/{}/issues?state={}&per_page=100&sort=updated",
        owner, repo, state
    )
}

/// One issue from the REST API, or `None` for a pull request, which the
/// issues endpoints also return.
fn parse_issue_item(item: &serde_json::Value) -> Option<Issue> {
    if item.get("pull_request").is_some() {
        return None;
    }
    let state = match item.get("state").and_then(|v| v.as_str()) {
        Some("closed") => IssueState::Closed,
        _ => IssueState::Open,
    };
    Some(Issue {
        number: item.get("number").and_then(|v| v.as_u64()).unwrap_or(0),
        title: item
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        body: item
            .get("body")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        state,
        author: item
            .get("user")
            .and_then(|u| u.get("login"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string(),
        author_avatar: item
            .get("user")
            .and_then(|u| u.get("avatar_url"))
            .and_then(|v| v.as_str())
            .map(small_avatar_url),
        created: item
            .get("created_at")
            .and_then(|v| v.as_str())
            .and_then(parse_github_timestamp),
        labels: item
            .get("labels")
            .and_then(|v| v.as_array())
            .map(|labels| {
                labels
                    .iter()
                    .map(|label| GithubLabel {
                        name: label
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        color: label
                            .get("color")
                            .and_then(|v| v.as_str())
                            .unwrap_or("cccccc")
                            .to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        comments_count: item.get("comments").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
    })
}

/// One page of the issue list, read into the fields the panel shows.
fn parse_github_issues(body: &str) -> Result<Vec<Issue>, String> {
    let json: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let items = json.as_array().ok_or("Expected JSON array")?;
    Ok(items.iter().filter_map(parse_issue_item).collect())
}

fn github_issue_search_url(owner: &str, repo: &str, query: &str) -> String {
    format!(
        "https://api.github.com/search/issues?q={}+repo:{}/{}&per_page=100&sort=updated",
        urlencoding::encode(query),
        owner,
        repo
    )
}

/// One page of issue search results.
fn parse_github_issue_search(body: &str) -> Result<Vec<Issue>, String> {
    let json: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let items = json
        .get("items")
        .and_then(|v| v.as_array())
        .ok_or("Expected 'items' array in search response")?;
    Ok(items.iter().filter_map(parse_issue_item).collect())
}

pub(crate) fn github_comments_url(owner: &str, repo: &str, issue_number: u64) -> String {
    format!(
        "https://api.github.com/repos/{}/{}/issues/{}/comments?per_page=100",
        owner, repo, issue_number
    )
}

/// One page of an issue's comments.
fn parse_github_comments(body: &str) -> Result<Vec<IssueComment>, String> {
    let json: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let items = json.as_array().ok_or("Expected JSON array")?;
    Ok(items
        .iter()
        .map(|item| {
            let text = |pointer: &str| item.pointer(pointer).and_then(|v| v.as_str());
            IssueComment {
                author: text("/user/login").unwrap_or("unknown").to_string(),
                author_avatar: text("/user/avatar_url").map(small_avatar_url),
                body: text("/body").unwrap_or("").to_string(),
                created: text("/created_at").and_then(parse_github_timestamp),
            }
        })
        .collect())
}

/// Parse GitHub owner/repo from a remote URL.
/// Handles:
///   https://github.com/owner/repo.git
///   git@github.com:owner/repo.git
///   ssh://git@github.com/owner/repo.git
pub fn parse_github_owner_repo(url: &str) -> Option<(String, String)> {
    let path = if let Some(rest) = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("http://github.com/"))
    {
        rest
    } else if url.contains("github.com:") {
        url.split("github.com:").nth(1)?
    } else {
        url.strip_prefix("ssh://")?.split("github.com/").nth(1)?
    };

    let path = path.trim_end_matches(".git").trim_end_matches('/');
    let mut parts = path.splitn(2, '/');
    let owner = parts.next()?.to_string();
    let repo = parts.next()?.to_string();

    if owner.is_empty() || repo.is_empty() {
        return None;
    }

    Some((owner, repo))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(number: u64, title: &str, comments_count: u32) -> Issue {
        Issue {
            number,
            title: title.into(),
            body: None,
            state: IssueState::Open,
            author: "ada".into(),
            author_avatar: None,
            created: None,
            labels: Vec::new(),
            comments_count,
        }
    }

    /// The issue open in the detail view follows its row. One opened with no
    /// comments is never asked for any, so its first comment arrives only
    /// because the refreshed row's count says there is one to fetch.
    #[test]
    fn the_open_issue_follows_its_refreshed_row() {
        let open = issue(7, "Crash on open", 0);

        let rows = [issue(3, "Other", 4), issue(7, "Crash on open", 1)];
        let (refreshed, comments_changed) =
            refreshed_open_issue(&open, &rows).expect("the row is listed");
        assert_eq!(refreshed.comments_count, 1);
        assert!(comments_changed, "the first comment is to be fetched");

        // The same count is the same thread: a retitled issue is shown under
        // its new title without asking for its comments again.
        let rows = [issue(7, "Crash when opening a bare repository", 0)];
        let (refreshed, comments_changed) =
            refreshed_open_issue(&open, &rows).expect("the row is listed");
        assert_eq!(refreshed.title, "Crash when opening a bare repository");
        assert!(!comments_changed);

        // A deleted comment changes the thread as well.
        let (_, comments_changed) = refreshed_open_issue(
            &issue(7, "Crash on open", 2),
            &[issue(7, "Crash on open", 1)],
        )
        .expect("the row is listed");
        assert!(comments_changed);

        // An issue that left the list stays on screen as it was.
        assert!(refreshed_open_issue(&open, &[issue(3, "Other", 4)]).is_none());
    }

    #[test]
    fn test_issue_filter_api_value() {
        assert_eq!(IssueFilter::Open.api_value(), "open");
        assert_eq!(IssueFilter::Closed.api_value(), "closed");
        assert_eq!(IssueFilter::All.api_value(), "all");
    }

    #[test]
    fn test_issue_filter_label() {
        assert_eq!(IssueFilter::Open.label().as_ref(), "Open");
        assert_eq!(IssueFilter::Closed.label().as_ref(), "Closed");
        assert_eq!(IssueFilter::All.label().as_ref(), "All");
    }

    #[test]
    fn request_keys_partition_repo_auth_and_mode() {
        let identity = GithubRequestIdentity {
            owner: "owner".into(),
            repo: "repo".into(),
            auth_fingerprint: token_fingerprint(Some("token-a")),
        };
        let open = IssueListRequestKey {
            identity: identity.clone(),
            mode: IssueListMode::Filter(IssueFilter::Open),
        };
        let closed = IssueListRequestKey {
            identity: identity.clone(),
            mode: IssueListMode::Filter(IssueFilter::Closed),
        };
        let search = IssueListRequestKey {
            identity: identity.clone(),
            mode: IssueListMode::Search("crash".into()),
        };
        let other_auth = IssueListRequestKey {
            identity: GithubRequestIdentity {
                auth_fingerprint: token_fingerprint(Some("token-b")),
                ..identity
            },
            mode: IssueListMode::Filter(IssueFilter::Open),
        };

        assert_ne!(open, closed);
        assert_ne!(open, search);
        assert_ne!(open, other_auth);
    }

    #[test]
    fn token_fingerprint_treats_empty_as_unauthenticated() {
        assert_eq!(token_fingerprint(None), None);
        assert_eq!(token_fingerprint(Some("")), None);
        assert_ne!(
            token_fingerprint(Some("token-a")),
            token_fingerprint(Some("token-b"))
        );
    }

    #[test]
    fn search_results_read_from_the_items_array() {
        let body = r#"{"total_count": 1, "items": [
            {"number": 3, "title": "Found", "state": "closed", "comments": 1}
        ]}"#;
        let issues = parse_github_issue_search(body).expect("parses");
        assert_eq!(issues[0].number, 3);
        assert_eq!(issues[0].state, IssueState::Closed);
        assert!(parse_github_issue_search("[]").is_err());
    }

    #[test]
    fn issue_comments_read_author_body_and_time() {
        let comments = parse_github_comments(
            r#"[{"user": {"login": "ada", "avatar_url": "https://a/u/1"}, "body": "Same here",
                 "created_at": "2026-10-15T09:34:31Z"}]"#,
        )
        .unwrap();
        assert_eq!(comments[0].author, "ada");
        assert_eq!(
            comments[0].author_avatar.as_deref(),
            Some("https://a/u/1?s=48")
        );
        assert_eq!(comments[0].body, "Same here");
    }

    #[test]
    fn selecting_active_filter_restores_normal_list_after_search() {
        assert!(filter_change_requires_fetch(
            &IssueFilter::Open,
            &IssueFilter::Open,
            true
        ));
        assert!(!filter_change_requires_fetch(
            &IssueFilter::Open,
            &IssueFilter::Open,
            false
        ));
        assert!(filter_change_requires_fetch(
            &IssueFilter::Open,
            &IssueFilter::Closed,
            false
        ));
    }

    #[test]
    fn issues_parse_with_avatar_time_and_labels_and_skip_pull_requests() {
        let body = r#"[
            {"number": 7, "title": "Crash", "state": "open", "body": "It **crashes**",
             "user": {"login": "ada", "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4"},
             "created_at": "2026-10-15T09:34:31Z", "comments": 2,
             "labels": [{"name": "bug", "color": "d73a4a"}]},
            {"number": 8, "title": "A PR", "state": "open", "pull_request": {}}
        ]"#;
        let issues = parse_github_issues(body).expect("parses");
        assert_eq!(issues.len(), 1);
        let issue = &issues[0];
        assert_eq!(issue.number, 7);
        assert_eq!(issue.created, Some(1_792_056_871));
        assert_eq!(
            issue.author_avatar.as_deref(),
            Some("https://avatars.githubusercontent.com/u/1?v=4&s=48")
        );
        assert_eq!(issue.labels[0].name, "bug");
        assert_eq!(issue.comments_count, 2);
    }

    #[test]
    fn test_parse_github_owner_repo_https() {
        assert_eq!(
            parse_github_owner_repo("https://github.com/owner/repo"),
            Some(("owner".to_string(), "repo".to_string()))
        );
        assert_eq!(
            parse_github_owner_repo("https://github.com/owner/repo.git"),
            Some(("owner".to_string(), "repo".to_string()))
        );
        assert_eq!(
            parse_github_owner_repo("http://github.com/owner/repo"),
            Some(("owner".to_string(), "repo".to_string()))
        );
    }

    #[test]
    fn test_parse_github_owner_repo_ssh() {
        assert_eq!(
            parse_github_owner_repo("git@github.com:owner/repo.git"),
            Some(("owner".to_string(), "repo".to_string()))
        );
        assert_eq!(
            parse_github_owner_repo("git@github.com:owner/repo"),
            Some(("owner".to_string(), "repo".to_string()))
        );
        assert_eq!(
            parse_github_owner_repo("ssh://git@github.com/owner/repo"),
            Some(("owner".to_string(), "repo".to_string()))
        );
        assert_eq!(
            parse_github_owner_repo("ssh://git@github.com/owner/repo.git"),
            Some(("owner".to_string(), "repo".to_string()))
        );
    }

    #[test]
    fn test_parse_github_owner_repo_invalid() {
        assert_eq!(parse_github_owner_repo("https://github.com/owner"), None);
        assert_eq!(parse_github_owner_repo("https://github.com/owner/"), None);
        assert_eq!(parse_github_owner_repo("git@github.com:owner"), None);
        assert_eq!(
            parse_github_owner_repo("https://gitlab.com/owner/repo"),
            None
        );
    }
}

#[cfg(test)]
mod view_tests {
    use gpui::{div, point, px, Context, Entity, MouseButton, Render, Window};
    use rgitui_test_support::ViewTest;

    use super::*;

    fn issue() -> Issue {
        Issue {
            number: 7,
            title: "Crash when opening a bare repository".into(),
            body: Some(
                "Steps:\n\n1. Open a bare repo\n2. See the crash\n\n```\npanic at src/lib.rs\n```"
                    .into(),
            ),
            state: IssueState::Open,
            author: "ada".into(),
            author_avatar: None,
            created: parse_github_timestamp("2026-10-15T09:34:31Z"),
            labels: vec![GithubLabel {
                name: "bug".into(),
                color: "d73a4a".into(),
            }],
            comments_count: 0,
        }
    }

    struct Host {
        panel: Entity<IssuesPanel>,
    }

    impl Host {
        fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
            rgitui_settings::init_test(cx);
            let bindings = crate::keymap::loader::load_from_content("", cx).bindings;
            cx.bind_keys(bindings);
            let github_data = cx.new(|_| GithubDataService::new());
            let panel = cx.new(|cx| {
                let mut panel = IssuesPanel::new(cx, github_data);
                panel.github_owner = "noahbclarkson".into();
                panel.github_repo = "rgitui".into();
                panel.issues = vec![issue()].into();
                panel.selected_index = Some(0);
                panel.selected_issue = Some(issue());
                panel.view_mode = IssuesPanelView::Detail;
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

    #[test]
    fn the_issue_body_is_selectable_and_escape_goes_back() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        host.simulate_click(point(px(24.), px(56.)), MouseButton::Left);
        host.simulate_keystroke("secondary-a");
        host.simulate_keystroke("secondary-c");
        let copied = host
            .read(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .expect("something was copied");
        assert!(
            copied.starts_with("Crash when opening a bare repository"),
            "{copied:?}"
        );
        assert!(copied.ends_with("panic at src/lib.rs"), "{copied:?}");

        host.simulate_keystroke("escape");
        host.simulate_keystroke("escape");
        let back = host.read(|host, cx| host.panel.read(cx).view_mode == IssuesPanelView::List);
        assert!(back);
    }
}
