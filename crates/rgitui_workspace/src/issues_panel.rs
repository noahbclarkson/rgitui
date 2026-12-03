use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, uniform_list, App, ClickEvent, Context, ElementId, EventEmitter, FocusHandle, Render,
    ScrollStrategy, SharedString, UniformListScrollHandle, Window,
};

use crate::github_api::GithubCollectionError;
use crate::github_data_service::{
    GithubCollectionPayload, GithubDataKey, GithubDataService, GithubFetchPolicy,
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
    Label, LabelSize, Scrollbar, TextInput, TextInputEvent,
};

use crate::keymap;
use crate::CommandId;

#[derive(Clone, Debug)]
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

#[derive(Clone, Debug, PartialEq)]
pub enum IssueState {
    Open,
    Closed,
}

#[derive(Clone, Debug)]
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct IssueCommentsRequestKey {
    identity: GithubRequestIdentity,
    issue_number: u64,
}

fn issue_list_key_is_loaded(
    loaded: Option<&IssueListRequestKey>,
    current: Option<&IssueListRequestKey>,
) -> bool {
    loaded.is_some() && loaded == current
}

fn request_is_current<K: PartialEq>(active: Option<&(u64, K)>, generation: u64, key: &K) -> bool {
    active.is_some_and(|(active_generation, active_key)| {
        *active_generation == generation && active_key == key
    })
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
    issues: Arc<[Issue]>,
    selected_index: Option<usize>,
    is_loading: bool,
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
    last_fetched: Option<std::time::Instant>,
    loaded_list_key: Option<IssueListRequestKey>,
    active_list_request: Option<(u64, IssueListRequestKey)>,
    list_request_generation: u64,
    active_comments_request: Option<(u64, IssueCommentsRequestKey)>,
    comments_request_generation: u64,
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
            selected_index: None,
            is_loading: false,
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
            last_fetched: None,
            loaded_list_key: None,
            active_list_request: None,
            list_request_generation: 0,
            active_comments_request: None,
            comments_request_generation: 0,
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

    pub fn has_issues_loaded(&self) -> bool {
        let current = self.current_display_key();
        issue_list_key_is_loaded(self.loaded_list_key.as_ref(), current.as_ref())
    }

    pub fn is_loading(&self) -> bool {
        self.active_list_request.is_some()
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
        self.list_request_generation = self.list_request_generation.wrapping_add(1);
        self.comments_request_generation = self.comments_request_generation.wrapping_add(1);
        self.active_list_request = None;
        self.active_comments_request = None;
        self.is_loading = false;
        self.comments_loading = false;
        self.issues = Vec::new().into();
        self.loaded_list_key = None;
        self.last_fetched = None;
        self.selected_index = None;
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
        // (it loads asynchronously after the tab opens). The panel fetches
        // lazily when next viewed.
        if now_configured {
            self.error = None;
            self.auth_required = false;
        }
        cx.notify();
    }

    pub fn fetch_issues(&mut self, cx: &mut Context<Self>) {
        self.fetch_issues_with_policy(false, cx);
    }

    fn force_fetch_issues(&mut self, cx: &mut Context<Self>) {
        self.fetch_issues_with_policy(true, cx);
    }

    fn retry_current_request(&mut self, cx: &mut Context<Self>) {
        if let Some(query) = self.search_query.clone() {
            self.do_search(query, cx);
        } else {
            self.force_fetch_issues(cx);
        }
    }

    fn fetch_issues_with_policy(&mut self, force: bool, cx: &mut Context<Self>) {
        // Without a GitHub remote there is nothing to ask for; the panel says
        // so as an empty state rather than as an error with a Retry that
        // cannot help.
        if self.github_owner.is_empty() || self.github_repo.is_empty() {
            cx.notify();
            return;
        }

        // Public repositories are readable without a token, so attempt the
        // fetch unauthenticated when none is configured; auth failures are
        // reported through `auth_required` below.
        let token = self.github_token.clone().filter(|t| !t.is_empty());
        let key = IssueListRequestKey {
            identity: self.request_identity().expect("configured GitHub identity"),
            mode: IssueListMode::Filter(self.filter.clone()),
        };

        if self
            .active_list_request
            .as_ref()
            .is_some_and(|(_, active_key)| active_key == &key)
        {
            return;
        }

        // Skip refetch if data was loaded recently (within 60 seconds).
        if !force && self.loaded_list_key.as_ref() == Some(&key) {
            if let Some(last) = self.last_fetched {
                if last.elapsed() < std::time::Duration::from_secs(60) {
                    log::debug!(
                        "fetch_issues: cached, skipping (loaded {:.0}s ago)",
                        last.elapsed().as_secs_f32()
                    );
                    return;
                }
            }
        }

        self.is_loading = true;
        self.error = None;
        self.auth_required = false;
        cx.notify();

        let owner = self.github_owner.clone();
        let repo = self.github_repo.clone();
        let state = self.filter.api_value().to_string();
        log::info!("fetch_issues: {}/{} filter={}", owner, repo, state);
        let http = cx.http_client();
        let url = github_issues_url(&owner, &repo, &state);
        let data_key = GithubDataKey::new(&owner, &repo, &url, token.as_deref());
        let fetch_task = self.github_data.update(cx, |service, cx| {
            service.fetch_collection(
                data_key,
                url,
                token,
                http,
                if force {
                    GithubFetchPolicy::Revalidate
                } else {
                    GithubFetchPolicy::UseFresh
                },
                cx,
            )
        });
        self.list_request_generation = self.list_request_generation.wrapping_add(1);
        let request_generation = self.list_request_generation;
        self.active_list_request = Some((request_generation, key.clone()));

        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result = match fetch_task.await {
                Ok(payload) => {
                    log_payload_metadata("issues", &payload);
                    let bodies = payload.bodies;
                    cx.background_executor()
                        .spawn(async move { parse_github_issues(&bodies) })
                        .await
                }
                Err(error) => Err(error),
            };
            cx.update(|cx| {
                this.update(cx, |panel, cx| {
                    if !request_is_current(
                        panel.active_list_request.as_ref(),
                        request_generation,
                        &key,
                    ) {
                        return;
                    }
                    panel.is_loading = false;
                    panel.active_list_request = None;
                    match result {
                        Ok(issues) => {
                            panel.issues = issues.into();
                            panel.selected_index = None;
                            panel.last_fetched = Some(std::time::Instant::now());
                            panel.loaded_list_key = Some(key);
                            log::info!("fetch_issues complete: {} issues", panel.issues.len());
                        }
                        Err(e) => {
                            let no_token = panel.github_token.as_deref().unwrap_or("").is_empty();
                            panel.auth_required = e.auth_required && no_token;
                            panel.error = Some(LoadError::from_collection(&e));
                        }
                    }
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();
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
        self.comments_loading = true;
        self.view_mode = IssuesPanelView::Detail;
        cx.notify();

        let token = self.github_token.clone().filter(|t| !t.is_empty());

        let owner = self.github_owner.clone();
        let repo = self.github_repo.clone();
        let issue_number = issue.number;
        let Some(identity) = self.request_identity() else {
            return;
        };
        let request_key = IssueCommentsRequestKey {
            identity,
            issue_number,
        };
        if self
            .active_comments_request
            .as_ref()
            .is_some_and(|(_, active_key)| active_key == &request_key)
        {
            return;
        }
        self.comments_request_generation = self.comments_request_generation.wrapping_add(1);
        let request_generation = self.comments_request_generation;
        self.active_comments_request = Some((request_generation, request_key.clone()));
        let http = cx.http_client();
        let url = github_comments_url(&owner, &repo, issue_number);
        let data_key = GithubDataKey::new(&owner, &repo, &url, token.as_deref());
        let fetch_task = self.github_data.update(cx, |service, cx| {
            service.fetch_collection(data_key, url, token, http, GithubFetchPolicy::UseFresh, cx)
        });
        let issue_for_event = issue;

        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result = match fetch_task.await {
                Ok(payload) => {
                    log_payload_metadata("issue comments", &payload);
                    let bodies = payload.bodies;
                    cx.background_executor()
                        .spawn(async move { parse_github_comments(&bodies) })
                        .await
                }
                Err(error) => Err(error.message),
            };
            cx.update(|cx| {
                this.update(cx, |panel, cx| {
                    let is_current = request_is_current(
                        panel.active_comments_request.as_ref(),
                        request_generation,
                        &request_key,
                    ) && panel.selected_issue.as_ref().map(|issue| issue.number)
                        == Some(issue_number);
                    if !is_current {
                        return;
                    }
                    panel.active_comments_request = None;
                    panel.comments_loading = false;
                    match result {
                        Ok(comments) => {
                            panel.selected_comments = comments.clone();
                            cx.emit(IssuesPanelEvent::IssueSelected(issue_for_event, comments));
                        }
                        Err(e) => {
                            panel.comments_error = Some(e);
                        }
                    }
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        self.selection.clear();
        self.comments_request_generation = self.comments_request_generation.wrapping_add(1);
        self.active_comments_request = None;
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
            self.force_fetch_issues(cx);
        }
    }

    fn toggle_search(&mut self, cx: &mut Context<Self>) {
        let had_query = self.search_query.is_some();
        self.is_searching = !self.is_searching;
        if !self.is_searching {
            self.search_query = None;
            // Exiting search must restore the normal filtered list. Search
            // results may have replaced `issues`, so force a refetch by
            // clearing the cache timestamp rather than relying on the list
            // being empty.
            if had_query || self.issues.is_empty() {
                self.last_fetched = None;
                self.fetch_issues(cx);
            }
        }
        cx.notify();
    }

    fn submit_search(&mut self, query: String, cx: &mut Context<Self>) {
        let query = query.trim();
        if query.is_empty() {
            self.is_searching = false;
            self.search_query = None;
            self.force_fetch_issues(cx);
            return;
        }
        self.search_query = Some(query.to_string());
        self.is_searching = false;
        self.do_search(query.to_string(), cx);
    }

    fn do_search(&mut self, query: String, cx: &mut Context<Self>) {
        // Without a GitHub remote there is nothing to ask for; the panel says
        // so as an empty state rather than as an error with a Retry that
        // cannot help.
        if self.github_owner.is_empty() || self.github_repo.is_empty() {
            cx.notify();
            return;
        }
        let token = self.github_token.clone().filter(|t| !t.is_empty());
        let request_key = IssueListRequestKey {
            identity: self.request_identity().expect("configured GitHub identity"),
            mode: IssueListMode::Search(query.clone()),
        };
        if self
            .active_list_request
            .as_ref()
            .is_some_and(|(_, active_key)| active_key == &request_key)
        {
            return;
        }
        self.is_loading = true;
        self.error = None;
        self.auth_required = false;
        cx.notify();
        let owner = self.github_owner.clone();
        let repo = self.github_repo.clone();
        let http = cx.http_client();
        let url = github_issue_search_url(&owner, &repo, &query);
        let data_key = GithubDataKey::new(&owner, &repo, &url, token.as_deref());
        let fetch_task = self.github_data.update(cx, |service, cx| {
            service.fetch_collection(
                data_key,
                url,
                token,
                http,
                GithubFetchPolicy::Revalidate,
                cx,
            )
        });
        self.list_request_generation = self.list_request_generation.wrapping_add(1);
        let request_generation = self.list_request_generation;
        self.active_list_request = Some((request_generation, request_key.clone()));
        log::info!("search_issues: {}/{} query='{}'", owner, repo, query);
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result = match fetch_task.await {
                Ok(payload) => {
                    log_payload_metadata("issue search", &payload);
                    let bodies = payload.bodies;
                    cx.background_executor()
                        .spawn(async move { parse_github_issue_search(&bodies) })
                        .await
                }
                Err(error) => Err(error),
            };
            cx.update(|cx| {
                let _ = this.update(cx, |panel, cx| {
                    let is_current = request_is_current(
                        panel.active_list_request.as_ref(),
                        request_generation,
                        &request_key,
                    );
                    if !is_current {
                        return;
                    }
                    panel.active_list_request = None;
                    panel.is_loading = false;
                    match result {
                        Ok(issues) => {
                            panel.issues = issues.into();
                            panel.selected_index = None;
                            panel.last_fetched = Some(std::time::Instant::now());
                            panel.loaded_list_key = Some(request_key);
                            log::info!("search_issues complete: {} results", panel.issues.len());
                        }
                        Err(e) => {
                            let no_token = panel.github_token.as_deref().unwrap_or("").is_empty();
                            panel.auth_required = e.auth_required && no_token;
                            panel.error = Some(LoadError::from_collection(&e));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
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
            .h(px(32.))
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
                        .h(px(22.))
                        .rounded(px(6.))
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
                        .h(px(24.))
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
            .child(
                IconButton::new("issues-refresh", IconName::Refresh)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .tooltip(t!("common.refresh"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        // Force a fresh fetch even within the cache window, and
                        // discard any active search so Refresh always restores
                        // the normal filtered list.
                        this.is_searching = false;
                        this.search_query = None;
                        this.force_fetch_issues(cx);
                    })),
            )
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
            .h(px(32.))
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

        if self.is_loading {
            return panel
                .child(loading_rows("issues-loading", cx))
                .into_any_element();
        }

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

        if self.issues.is_empty() {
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
                                comments: issue.comments_count,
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

fn parse_github_issues(bodies: &[String]) -> Result<Vec<Issue>, GithubCollectionError> {
    let mut issues = Vec::new();
    for body in bodies {
        let json: serde_json::Value = serde_json::from_str(body)
            .map_err(|e| GithubCollectionError::transport(e.to_string()))?;
        let items = json
            .as_array()
            .ok_or_else(|| GithubCollectionError::transport("Expected JSON array".into()))?;
        issues.extend(items.iter().filter_map(parse_issue_item));
    }
    Ok(issues)
}

fn github_issue_search_url(owner: &str, repo: &str, query: &str) -> String {
    format!(
        "https://api.github.com/search/issues?q={}+repo:{}/{}&per_page=100&sort=updated",
        urlencoding::encode(query),
        owner,
        repo
    )
}

fn parse_github_issue_search(bodies: &[String]) -> Result<Vec<Issue>, GithubCollectionError> {
    let mut issues = Vec::new();
    for body in bodies {
        let json: serde_json::Value = serde_json::from_str(body)
            .map_err(|e| GithubCollectionError::transport(e.to_string()))?;
        let items = json
            .get("items")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                GithubCollectionError::transport("Expected 'items' array in search response".into())
            })?;
        issues.extend(items.iter().filter_map(parse_issue_item));
    }
    Ok(issues)
}

pub(crate) fn github_comments_url(owner: &str, repo: &str, issue_number: u64) -> String {
    format!(
        "https://api.github.com/repos/{}/{}/issues/{}/comments?per_page=100",
        owner, repo, issue_number
    )
}

fn parse_github_comments(bodies: &[String]) -> Result<Vec<IssueComment>, String> {
    let mut comments = Vec::new();
    for body in bodies {
        let json: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
        let items = json.as_array().ok_or("Expected JSON array")?;

        for item in items {
            let author = item
                .get("user")
                .and_then(|u| u.get("login"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let author_avatar = item
                .get("user")
                .and_then(|u| u.get("avatar_url"))
                .and_then(|v| v.as_str())
                .map(small_avatar_url);
            let body_text = item
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let created = item
                .get("created_at")
                .and_then(|v| v.as_str())
                .and_then(parse_github_timestamp);

            comments.push(IssueComment {
                author,
                author_avatar,
                body: body_text,
                created,
            });
        }
    }

    Ok(comments)
}

fn log_payload_metadata(resource: &str, payload: &GithubCollectionPayload) {
    log::debug!(
        "GitHub {resource} response: cache={}, remaining={:?}, reset={:?}",
        payload.from_cache,
        payload.rate_limit.remaining,
        payload.rate_limit.reset_epoch_seconds
    );
}

fn token_fingerprint(token: Option<&str>) -> Option<u64> {
    token.filter(|token| !token.is_empty()).map(|token| {
        let mut hasher = DefaultHasher::new();
        token.hash(&mut hasher);
        hasher.finish()
    })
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
    fn loaded_state_depends_on_request_key_not_row_count() {
        let key = IssueListRequestKey {
            identity: GithubRequestIdentity {
                owner: "owner".into(),
                repo: "empty-repo".into(),
                auth_fingerprint: None,
            },
            mode: IssueListMode::Filter(IssueFilter::Open),
        };

        assert!(issue_list_key_is_loaded(Some(&key), Some(&key)));
        assert!(!issue_list_key_is_loaded(None, Some(&key)));
    }

    #[test]
    fn current_request_requires_matching_generation_and_key() {
        let key = IssueListRequestKey {
            identity: GithubRequestIdentity {
                owner: "owner".into(),
                repo: "repo".into(),
                auth_fingerprint: None,
            },
            mode: IssueListMode::Filter(IssueFilter::Open),
        };
        let other_key = IssueListRequestKey {
            mode: IssueListMode::Filter(IssueFilter::Closed),
            ..key.clone()
        };
        let active = (7, key.clone());

        assert!(request_is_current(Some(&active), 7, &key));
        assert!(!request_is_current(Some(&active), 6, &key));
        assert!(!request_is_current(Some(&active), 7, &other_key));
        assert!(!request_is_current(None, 7, &key));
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
        let issues = parse_github_issues(&[body.to_string()]).expect("parses");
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
