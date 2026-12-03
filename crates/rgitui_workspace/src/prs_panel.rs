use std::hash::{DefaultHasher, Hash, Hasher};
use std::str::FromStr;
use std::sync::Arc;

use futures::AsyncReadExt;
use gpui::prelude::*;
use gpui::{
    div, http_client::AsyncBody, px, uniform_list, App, ClickEvent, Context, ElementId, Entity,
    EventEmitter, FocusHandle, Render, ScrollStrategy, SharedString, UniformListScrollHandle,
    WeakEntity, Window,
};
use http_client::HttpClient;

use crate::github_api::{format_github_detail_error, GithubCollectionError};
use crate::github_data_service::{
    GithubCollectionPayload, GithubDataKey, GithubDataService, GithubFetchPolicy,
};
use crate::github_view::{
    comment_thread, error_state, github_item_url, loading_rows, open_on_github_tooltip,
    parse_github_timestamp, small_avatar_url, CommentView, DetailHeader, GithubLabel, ItemRow,
    ItemState, LoadError,
};
use crate::markdown_view::{
    render_markdown_with, GithubRepoRef, MarkdownOptions, MarkdownSelection,
};
use crate::Workspace;
use rgitui_i18n::{key, t, tp};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    scrollable, Button, ButtonSize, ButtonStyle, EmptyState, Icon, IconButton, IconName, IconSize,
    Label, LabelSize, Scrollbar, TextInput, TintColor,
};

use crate::keymap;
use crate::CommandId;

#[derive(Clone, Debug)]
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
    pub base_branch: String,
    pub draft: bool,
    pub comments_count: u32,
}

#[derive(Clone, Debug, PartialEq)]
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

#[derive(Clone, Debug)]
pub struct PrComment {
    pub author: String,
    pub author_avatar: Option<String>,
    pub body: String,
    pub created: Option<i64>,
}

#[derive(Debug, Clone)]
pub enum PrsPanelEvent {
    PrSelected(PullRequest, Vec<PrComment>),
    ReviewSubmitted { number: u64, action: String },
}

/// The type of review action to submit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReviewAction {
    Approve,
    RequestChanges,
    Comment,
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PrCommentsRequestKey {
    identity: GithubRequestIdentity,
    pr_number: u64,
}

fn pr_list_key_is_loaded(
    loaded: Option<&PrListRequestKey>,
    current: Option<&PrListRequestKey>,
) -> bool {
    loaded.is_some() && loaded == current
}

fn request_is_current<K: PartialEq>(active: Option<&(u64, K)>, generation: u64, key: &K) -> bool {
    active.is_some_and(|(active_generation, active_key)| {
        *active_generation == generation && active_key == key
    })
}

pub struct PrsPanel {
    github_data: Entity<GithubDataService>,
    prs: Arc<[PullRequest]>,
    selected_index: Option<usize>,
    is_loading: bool,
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
    view_mode: PrsPanelView,
    selected_pr: Option<PullRequest>,
    selected_comments: Vec<PrComment>,
    comments_loading: bool,
    /// Detail-scoped error surfaced when a PR's comments fail to load. Kept
    /// separate from `error` so a transient comment-fetch failure
    /// renders inside the detail view instead of leaking into the list view.
    comments_error: Option<String>,
    workspace: WeakEntity<Workspace>,
    last_fetched: Option<std::time::Instant>,
    loaded_list_key: Option<PrListRequestKey>,
    active_list_request: Option<(u64, PrListRequestKey)>,
    list_request_generation: u64,
    active_comments_request: Option<(u64, PrCommentsRequestKey)>,
    comments_request_generation: u64,
    review_submitting: bool,
    review_comment_input: Entity<TextInput>,
    review_result: Option<String>,
    /// Selection across the open pull request's title, body and comments.
    selection: MarkdownSelection,
    /// When the description was last copied, for the button's check mark.
    body_copied_at: Option<std::time::Instant>,
}

impl PrsPanel {
    pub(crate) fn new(
        cx: &mut Context<Self>,
        workspace: WeakEntity<Workspace>,
        github_data: Entity<GithubDataService>,
    ) -> Self {
        Self {
            github_data,
            prs: Vec::new().into(),
            selected_index: None,
            is_loading: false,
            error: None,
            auth_required: false,
            filter: PrFilter::Open,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            github_token: None,
            github_owner: String::new(),
            github_repo: String::new(),
            view_mode: PrsPanelView::List,
            selected_pr: None,
            selected_comments: Vec::new(),
            comments_loading: false,
            comments_error: None,
            workspace,
            last_fetched: None,
            loaded_list_key: None,
            active_list_request: None,
            list_request_generation: 0,
            active_comments_request: None,
            comments_request_generation: 0,
            review_submitting: false,
            review_comment_input: cx.new(|cx| {
                let mut ti = TextInput::new(cx).multiline();
                ti.set_placeholder_message(key!("prs.review.comment.placeholder"));
                ti
            }),
            review_result: None,
            selection: MarkdownSelection::new(cx),
            body_copied_at: None,
        }
    }

    /// Open the GitHub PR creation dialog via the workspace.
    fn open_create_pr_dialog(&self, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.upgrade() else {
            return;
        };
        ws.update(cx, |ws, cx| {
            ws.open_create_pr_dialog(cx);
        });
    }

    pub fn has_prs_loaded(&self) -> bool {
        let current = self.current_list_key();
        pr_list_key_is_loaded(self.loaded_list_key.as_ref(), current.as_ref())
    }

    pub fn is_loading(&self) -> bool {
        self.active_list_request.is_some()
    }

    pub fn github_token(&self) -> Option<&str> {
        self.github_token.as_deref()
    }

    pub fn github_owner(&self) -> &str {
        &self.github_owner
    }

    pub fn github_repo(&self) -> &str {
        &self.github_repo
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
        self.list_request_generation = self.list_request_generation.wrapping_add(1);
        self.comments_request_generation = self.comments_request_generation.wrapping_add(1);
        self.active_list_request = None;
        self.active_comments_request = None;
        self.is_loading = false;
        self.comments_loading = false;
        self.prs = Vec::new().into();
        self.loaded_list_key = None;
        self.last_fetched = None;
        self.selected_index = None;
        self.selected_pr = None;
        self.selected_comments.clear();
        self.comments_error = None;
        self.view_mode = PrsPanelView::List;
        self.review_submitting = false;
        self.review_result = None;
        self.review_comment_input
            .update(cx, |input, cx| input.clear(cx));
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

    /// Fetch the PR list, bypassing the freshness cache. Used after creating a PR
    /// so the new entry shows immediately instead of after the 60s cache expires.
    pub fn force_fetch_prs(&mut self, cx: &mut Context<Self>) {
        self.fetch_prs_with_policy(true, cx);
    }

    pub fn fetch_prs(&mut self, cx: &mut Context<Self>) {
        self.fetch_prs_with_policy(false, cx);
    }

    fn fetch_prs_with_policy(&mut self, force: bool, cx: &mut Context<Self>) {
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
        let key = self.current_list_key().expect("configured GitHub identity");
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
                    log::debug!("fetch_prs: cached, skipping");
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
        log::info!("fetch_prs: {}/{} filter={}", owner, repo, state);
        let http = cx.http_client();
        let url = github_prs_url(&owner, &repo, &state);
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
                    log_payload_metadata("pull requests", &payload);
                    let bodies = payload.bodies;
                    cx.background_executor()
                        .spawn(async move { parse_github_prs(&bodies) })
                        .await
                }
                Err(error) => Err(error),
            };
            cx.update(|cx| {
                this.update(cx, |panel, cx| {
                    let is_current = request_is_current(
                        panel.active_list_request.as_ref(),
                        request_generation,
                        &key,
                    );
                    if !is_current {
                        return;
                    }
                    panel.active_list_request = None;
                    panel.is_loading = false;
                    match result {
                        Ok(prs) => {
                            panel.prs = prs.into();
                            panel.selected_index = None;
                            panel.last_fetched = Some(std::time::Instant::now());
                            panel.loaded_list_key = Some(key);
                            log::info!("fetch_prs complete: {} PRs", panel.prs.len());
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
        self.comments_loading = true;
        self.view_mode = PrsPanelView::Detail;
        cx.notify();

        let token = self.github_token.clone().filter(|t| !t.is_empty());

        let owner = self.github_owner.clone();
        let repo = self.github_repo.clone();
        let pr_number = pr.number;
        let Some(identity) = self.request_identity() else {
            return;
        };
        let request_key = PrCommentsRequestKey {
            identity,
            pr_number,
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
        let url = crate::issues_panel::github_comments_url(&owner, &repo, pr_number);
        let data_key = GithubDataKey::new(&owner, &repo, &url, token.as_deref());
        let fetch_task = self.github_data.update(cx, |service, cx| {
            service.fetch_collection(data_key, url, token, http, GithubFetchPolicy::UseFresh, cx)
        });
        let pr_for_event = pr;

        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result = match fetch_task.await {
                Ok(payload) => {
                    log_payload_metadata("pull request comments", &payload);
                    let bodies = payload.bodies;
                    cx.background_executor()
                        .spawn(async move { parse_pr_comments(&bodies) })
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
                    ) && panel.selected_pr.as_ref().map(|pr| pr.number)
                        == Some(pr_number);
                    if !is_current {
                        return;
                    }
                    panel.active_comments_request = None;
                    panel.comments_loading = false;
                    match result {
                        Ok(comments) => {
                            panel.selected_comments = comments.clone();
                            cx.emit(PrsPanelEvent::PrSelected(pr_for_event, comments));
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
        self.view_mode = PrsPanelView::List;
        self.selected_pr = None;
        self.selected_comments = Vec::new();
        self.comments_error = None;
        self.review_result = None;
        self.review_comment_input.update(cx, |ti, cx| ti.clear(cx));
        cx.notify();
    }

    fn set_filter(&mut self, filter: PrFilter, cx: &mut Context<Self>) {
        if self.filter != filter {
            self.filter = filter;
            self.last_fetched = None;
            self.fetch_prs(cx);
        }
    }

    fn submit_review(&mut self, action: ReviewAction, cx: &mut Context<Self>) {
        let Some(pr) = self.selected_pr.clone() else {
            return;
        };
        let token = match &self.github_token {
            Some(t) if !t.is_empty() => t.clone(),
            _ => return,
        };
        let owner = self.github_owner.clone();
        let repo = self.github_repo.clone();
        let pr_number = pr.number;
        let http = cx.http_client();
        let body = self.review_comment_input.read(cx).text().to_string();

        self.review_submitting = true;
        self.review_result = None;
        cx.notify();

        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result =
                submit_pr_review(&http, &token, &owner, &repo, pr_number, action, &body).await;
            cx.update(|cx| {
                this.update(cx, |panel, cx| {
                    panel.review_submitting = false;
                    match result {
                        Ok(()) => {
                            let action_label = match action {
                                ReviewAction::Approve => "approved",
                                ReviewAction::RequestChanges => "requested changes on",
                                ReviewAction::Comment => "reviewed",
                            };
                            panel.review_result =
                                Some(format!("✓ Review submitted: {action_label} #{}", pr_number));
                            panel.review_comment_input.update(cx, |ti, cx| ti.clear(cx));
                            cx.emit(PrsPanelEvent::ReviewSubmitted {
                                number: pr_number,
                                action: action.to_string(),
                            });
                        }
                        Err(e) => {
                            panel.review_result = Some(format!("✗ {e}"));
                        }
                    }
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();
    }

    fn render_review_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut el = div().v_flex().w_full().gap(px(8.));

        // Review comment input
        let comment_input = self.review_comment_input.clone();
        el = el.child(comment_input);

        // Review action buttons
        let mut buttons = div().h_flex().gap_2();

        let submitting = self.review_submitting;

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
            .disabled(submitting)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.submit_review(ReviewAction::RequestChanges, cx);
            })),
        );

        buttons = buttons.child(
            Button::new("pr-review-comment", t!("prs.review.comment"))
                .style(ButtonStyle::Subtle)
                .size(ButtonSize::Compact)
                .disabled(submitting)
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
        if let Some(msg) = &self.review_result {
            let is_success = msg.starts_with('✓');
            el =
                el.child(
                    div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .rounded(px(6.))
                        .bg(if is_success {
                            cx.status().success_background
                        } else {
                            cx.status().error_background
                        })
                        .child(Label::new(msg.clone()).size(LabelSize::Small).color(
                            if is_success {
                                Color::Success
                            } else {
                                Color::Error
                            },
                        )),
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
            .h(px(32.))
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
                    .h(px(22.))
                    .rounded(px(6.))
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
                    .tooltip(t!("prs.new"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.open_create_pr_dialog(cx);
                    })),
            )
            .child(
                IconButton::new("prs-refresh", IconName::Refresh)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .tooltip(t!("common.refresh"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.force_fetch_prs(cx);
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
            .h(px(32.))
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

        let mut content = div().v_flex().w_full().p_3().gap_3().child(text);
        // Reviews need a token; without one the buttons could only fail.
        if matches!(pr.state, PrState::Open) && self.has_token() {
            content = content.child(self.render_review_actions(cx));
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
                .child(self.render_empty_state(
                    IconName::Settings,
                    t!("prs.sign_in"),
                    t!("common.github_auth.description"),
                ))
                .into_any_element();
        }

        if self.is_loading {
            return panel
                .child(loading_rows("prs-loading", cx))
                .into_any_element();
        }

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

        if self.prs.is_empty() {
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
                                comments: pr.comments_count,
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

        panel.into_any_element()
    }
}

pub(crate) fn github_prs_url(owner: &str, repo: &str, state: &str) -> String {
    format!(
        "https://api.github.com/repos/{}/{}/pulls?state={}&per_page=100&sort=updated",
        owner, repo, state
    )
}

fn parse_github_prs(bodies: &[String]) -> Result<Vec<PullRequest>, GithubCollectionError> {
    let mut prs = Vec::new();
    for body in bodies {
        let json: serde_json::Value = serde_json::from_str(body)
            .map_err(|e| GithubCollectionError::transport(e.to_string()))?;
        let items = json
            .as_array()
            .ok_or_else(|| GithubCollectionError::transport("Expected JSON array".into()))?;

        for item in items {
            let number = item.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
            let title = item
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let body_text = item
                .get("body")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let state_str = item.get("state").and_then(|v| v.as_str()).unwrap_or("open");
            let merged_at = item.get("merged_at").and_then(|v| v.as_str());
            let state = if merged_at.is_some() {
                PrState::Merged
            } else if state_str == "closed" {
                PrState::Closed
            } else {
                PrState::Open
            };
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
            let created = item
                .get("created_at")
                .and_then(|v| v.as_str())
                .and_then(parse_github_timestamp);
            let draft = item.get("draft").and_then(|v| v.as_bool()).unwrap_or(false);
            let comments_count = item.get("comments").and_then(|v| v.as_u64()).unwrap_or(0) as u32;

            let head_branch = item
                .get("head")
                .and_then(|h| h.get("ref"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let base_branch = item
                .get("base")
                .and_then(|b| b.get("ref"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let mut labels = Vec::new();
            if let Some(label_array) = item.get("labels").and_then(|v| v.as_array()) {
                for label_item in label_array {
                    let name = label_item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let color = label_item
                        .get("color")
                        .and_then(|v| v.as_str())
                        .unwrap_or("cccccc")
                        .to_string();
                    labels.push(GithubLabel { name, color });
                }
            }

            prs.push(PullRequest {
                number,
                title,
                body: body_text,
                state,
                author,
                author_avatar,
                created,
                labels,
                head_branch,
                base_branch,
                draft,
                comments_count,
            });
        }
    }

    Ok(prs)
}

fn parse_pr_comments(bodies: &[String]) -> Result<Vec<PrComment>, String> {
    // Use the issues comments endpoint — works for PRs since they're also issues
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

            comments.push(PrComment {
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
) -> Result<(), String> {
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
        .header("Content-Type", "application/json")
        .body(AsyncBody::from(
            serde_json::to_string(&json_body).map_err(|e| e.to_string())?,
        ))
        .map_err(|e| e.to_string())?;

    let response = http.send(request).await.map_err(|e| e.to_string())?;
    let status = response.status();
    let mut body_str = String::new();
    let mut reader = response.into_body();
    reader
        .read_to_string(&mut body_str)
        .await
        .map_err(|e| e.to_string())?;

    if !status.is_success() {
        return Err(format_github_detail_error(status, &body_str));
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
    fn loaded_state_depends_on_request_key_not_row_count() {
        let key = PrListRequestKey {
            identity: GithubRequestIdentity {
                owner: "owner".into(),
                repo: "empty-repo".into(),
                auth_fingerprint: None,
            },
            filter: PrFilter::Open,
        };

        assert!(pr_list_key_is_loaded(Some(&key), Some(&key)));
        assert!(!pr_list_key_is_loaded(None, Some(&key)));
    }

    #[test]
    fn current_request_requires_matching_generation_and_key() {
        let key = PrListRequestKey {
            identity: GithubRequestIdentity {
                owner: "owner".into(),
                repo: "repo".into(),
                auth_fingerprint: None,
            },
            filter: PrFilter::Open,
        };
        let other_key = PrListRequestKey {
            filter: PrFilter::Closed,
            ..key.clone()
        };
        let active = (11, key.clone());

        assert!(request_is_current(Some(&active), 11, &key));
        assert!(!request_is_current(Some(&active), 10, &key));
        assert!(!request_is_current(Some(&active), 11, &other_key));
        assert!(!request_is_current(None, 11, &key));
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
            base_branch: "main".into(),
            draft: false,
            comments_count: 3,
        };
        assert_eq!(pr.number, 42);
        assert_eq!(pr.title, "Add feature");
        assert!(pr.body.is_some());
        assert_eq!(pr.state, PrState::Open);
        assert_eq!(pr.labels.len(), 1);
        assert!(!pr.draft);
        assert_eq!(pr.comments_count, 3);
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
    use gpui::{div, point, px, Context, Entity, MouseButton, Render, WeakEntity, Window};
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
            base_branch: "main".into(),
            draft: false,
            comments_count: 1,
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
                let mut panel = PrsPanel::new(cx, WeakEntity::new_invalid(), github_data);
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
}
