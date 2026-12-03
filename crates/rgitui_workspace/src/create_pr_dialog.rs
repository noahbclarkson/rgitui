use std::path::PathBuf;
use std::sync::Arc;

use futures::AsyncReadExt;
use gpui::http_client::AsyncBody;
use gpui::prelude::*;
use gpui::{
    div, px, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Render,
    SharedString, Task, Window,
};
use http_client::HttpClient;
use rgitui_ai::{AiEvent, AiGenerator, AiOutput, AiRequest, AiTask, GenerationId, PullRequestTask};
use rgitui_i18n::{key, msg, t, Message};
use rgitui_theme::Color;
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, CheckState, Checkbox, IconButton, IconName, Label, LabelSize,
    Spinner, SpinnerSize, TextInput, TextInputEvent,
};

use crate::dialog_frame::{context_line, field, field_note, Dialog, DIALOG_WIDTH_WIDE};
use crate::CommandId;

/// Events emitted by the PR creation dialog.
#[derive(Debug, Clone)]
pub enum CreatePrDialogEvent {
    /// PR was created successfully — contains the new PR number and URL.
    PrCreated {
        number: u64,
        url: String,
    },
    Dismissed,
}

/// Why the pull request could not be created. Translated when drawn; the
/// message GitHub returned is shown as it came.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PrError {
    TitleMissing,
    NoToken,
    NoRemote,
    Api(String),
}

impl PrError {
    fn message(&self) -> SharedString {
        match self {
            Self::TitleMissing => t!("create_pr.error.title_missing"),
            Self::NoToken => t!("create_pr.error.no_token"),
            Self::NoRemote => t!("create_pr.error.no_remote"),
            Self::Api(message) => message.clone().into(),
        }
    }
}

/// Where drafting the title and description with AI stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AiDraft {
    Idle,
    /// Reading the branch, then waiting on the model.
    Drafting {
        progress: Option<Message>,
    },
    Failed(Message),
}

/// Why drafting cannot start, or `None` when it can. Pure.
fn ai_draft_blocker(enabled: bool, credentials_ready: bool, has_repo: bool) -> Option<Message> {
    if !enabled {
        Some(msg!("create_pr.ai.disabled"))
    } else if !credentials_ready {
        Some(msg!("create_pr.ai.no_key"))
    } else if !has_repo {
        Some(msg!("create_pr.ai.no_repo"))
    } else {
        None
    }
}

/// The largest pull request template read, in bytes. A template is a page of
/// headings and checkboxes; anything far larger is not one.
const MAX_TEMPLATE_BYTES: u64 = 64 * 1024;

/// Which of `files` — paths relative to the worktree, with `/` separators —
/// is the repository's pull request template, looked for where GitHub looks
/// and in its order: `.github/`, the root, `docs/`, then the single file in
/// `.github/PULL_REQUEST_TEMPLATE/`. Names match in any case. A template
/// directory holding several files offers a choice GitHub asks about in its
/// URL, so none of them is taken. Pure.
pub(crate) fn pick_pr_template(files: &[String]) -> Option<&str> {
    const SINGLE_FILES: [&str; 3] = [
        ".github/pull_request_template.md",
        "pull_request_template.md",
        "docs/pull_request_template.md",
    ];
    let lower: Vec<String> = files.iter().map(|file| file.to_lowercase()).collect();
    for wanted in SINGLE_FILES {
        if let Some(index) = lower.iter().position(|file| file == wanted) {
            return Some(&files[index]);
        }
    }
    let mut in_directory = lower.iter().enumerate().filter(|(_, file)| {
        file.strip_prefix(".github/pull_request_template/")
            .is_some_and(|name| !name.is_empty() && !name.contains('/'))
    });
    match (in_directory.next(), in_directory.next()) {
        (Some((index, _)), None) => Some(&files[index]),
        _ => None,
    }
}

/// The files in the places a pull request template can be, relative to
/// `worktree`. Reads the disk: call it off the UI thread.
fn pr_template_candidates(worktree: &std::path::Path) -> Vec<String> {
    fn files_in(dir: &std::path::Path, prefix: &str, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                out.push(format!("{prefix}{}", entry.file_name().to_string_lossy()));
            }
        }
    }
    let mut files = Vec::new();
    files_in(worktree, "", &mut files);
    for dir in [".github", "docs"] {
        files_in(&worktree.join(dir), &format!("{dir}/"), &mut files);
    }
    if let Ok(entries) = std::fs::read_dir(worktree.join(".github")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && name.eq_ignore_ascii_case("pull_request_template")
            {
                files_in(&entry.path(), &format!(".github/{name}/"), &mut files);
            }
        }
    }
    files
}

/// The text of the repository's pull request template, if it has one. Reads
/// the disk: call it off the UI thread.
fn read_pr_template(worktree: &std::path::Path) -> Option<String> {
    use std::io::Read as _;
    let files = pr_template_candidates(worktree);
    let path = worktree.join(pick_pr_template(&files)?);
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_TEMPLATE_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    let text = text.trim_end().to_string();
    (!text.trim().is_empty()).then_some(text)
}

/// A modal dialog for creating a GitHub pull request.
pub struct CreatePrDialog {
    title_input: Entity<TextInput>,
    body_input: Entity<TextInput>,
    head_branch: String,
    base_branch: String,
    /// The checkout the branches belong to, read when drafting with AI.
    repo_path: Option<PathBuf>,
    /// The dialog's own generator, so a draft never competes with the commit
    /// panel's and its events need no routing.
    ai: Entity<AiGenerator>,
    ai_draft: AiDraft,
    /// The generation this dialog is waiting on.
    ai_generation: Option<GenerationId>,
    draft: bool,
    visible: bool,
    /// True while the request is in flight. The dialog stays open, says so in
    /// place of the error line, and ignores further submits so a second
    /// Shift+Enter cannot open a second pull request.
    is_loading: bool,
    error: Option<PrError>,
    github_token: Option<String>,
    github_owner: String,
    github_repo: String,
    /// Set when the dialog is opened without a `Window`, so the next render can
    /// take focus. gpui dispatches actions only along the focus path, so a
    /// dialog that never focuses cannot receive `menu::Cancel` (Esc).
    pending_focus: bool,
    focus_handle: FocusHandle,
    /// Reading the pull request template for the branch the dialog shows.
    template_task: Option<Task<()>>,
}

impl EventEmitter<CreatePrDialogEvent> for CreatePrDialog {}

impl CreatePrDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let title_input = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("create_pr.pr_title.placeholder"));
            ti
        });

        let body_input = cx.new(|cx| {
            let mut ti = TextInput::new(cx).multiline();
            ti.set_placeholder_message(key!("create_pr.description.placeholder"));
            ti
        });

        cx.subscribe(
            &title_input,
            |this: &mut Self, input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit if input.read(cx).text().trim().is_empty() => {
                    this.error = Some(PrError::TitleMissing);
                    cx.notify();
                }
                TextInputEvent::Changed(_) if this.error == Some(PrError::TitleMissing) => {
                    this.error = None;
                    cx.notify();
                }
                _ => {}
            },
        )
        .detach();

        let ai = cx.new(|_cx| AiGenerator::new());
        cx.subscribe(&ai, |this: &mut Self, _, event: &AiEvent, cx| {
            this.on_ai_event(event, cx);
        })
        .detach();

        Self {
            title_input,
            body_input,
            head_branch: String::new(),
            base_branch: String::new(),
            repo_path: None,
            ai,
            ai_draft: AiDraft::Idle,
            ai_generation: None,
            draft: false,
            visible: false,
            pending_focus: false,
            is_loading: false,
            error: None,
            github_token: None,
            github_owner: String::new(),
            github_repo: String::new(),
            focus_handle: cx.focus_handle(),
            template_task: None,
        }
    }

    /// Configure the dialog with GitHub credentials.
    pub fn configure(
        &mut self,
        token: Option<String>,
        owner: String,
        repo: String,
        cx: &mut Context<Self>,
    ) {
        self.github_token = token;
        self.github_owner = owner;
        self.github_repo = repo;
        cx.notify();
    }

    /// Show the dialog for `head_branch` into `base_branch`, focusing the
    /// title on the next render.
    pub fn show_visible(
        &mut self,
        head_branch: String,
        base_branch: String,
        repo_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.visible = true;
        self.pending_focus = true;
        self.head_branch = head_branch;
        self.base_branch = base_branch;
        self.repo_path = Some(repo_path);
        self.ai.update(cx, |ai, cx| ai.cancel(cx));
        self.ai_draft = AiDraft::Idle;
        self.ai_generation = None;
        self.is_loading = false;
        self.error = None;
        self.title_input.update(cx, |e, cx| e.clear(cx));
        self.body_input.update(cx, |e, cx| e.clear(cx));
        self.draft = false;
        self.load_template(cx);
        cx.notify();
    }

    /// Starts the description with the repository's pull request template,
    /// read off the UI thread. Anything typed before it arrives is kept.
    fn load_template(&mut self, cx: &mut Context<Self>) {
        let Some(repo_path) = self.repo_path.clone() else {
            self.template_task = None;
            return;
        };
        self.template_task = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let read_path = repo_path.clone();
            let template = cx
                .background_executor()
                .spawn(async move { read_pr_template(&read_path) })
                .await;
            let Some(template) = template else {
                return;
            };
            this.update(cx, |this, cx| {
                let same_dialog = this.visible && this.repo_path.as_ref() == Some(&repo_path);
                if same_dialog && this.body_input.read(cx).text().is_empty() {
                    this.body_input
                        .update(cx, |input, cx| input.set_text(template, cx));
                }
            })
            .ok();
        }));
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        // A draft nobody will see is not worth paying for.
        self.ai.update(cx, |ai, cx| ai.cancel(cx));
        cx.emit(CreatePrDialogEvent::Dismissed);
        cx.notify();
    }

    /// Draft the title and description from the branch's commits and diff.
    fn draft_with_ai(&mut self, cx: &mut Context<Self>) {
        if matches!(self.ai_draft, AiDraft::Drafting { .. }) {
            return;
        }
        let (enabled, credentials_ready) = cx
            .try_global::<rgitui_settings::SettingsState>()
            .map(|state| {
                let ai = &state.settings().ai;
                (
                    ai.enabled,
                    rgitui_ai::ai_credentials_ready(ai, state.has_ai_api_key()),
                )
            })
            .unwrap_or((false, false));
        if let Some(reason) = ai_draft_blocker(enabled, credentials_ready, self.repo_path.is_some())
        {
            self.ai_draft = AiDraft::Failed(reason);
            cx.notify();
            return;
        }
        let Some(repo_path) = self.repo_path.clone() else {
            return;
        };
        self.ai_draft = AiDraft::Drafting { progress: None };
        cx.notify();

        let base = self.base_branch.clone();
        let head = self.head_branch.clone();
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let range_repo = repo_path.clone();
            let range_base = base.clone();
            let range_head = head.clone();
            let range = cx
                .background_executor()
                .spawn(async move {
                    rgitui_git::compute_range_prompt(&range_repo, &range_base, &range_head)
                })
                .await;
            this.update(cx, |this, cx| {
                // Closed, or reopened for other branches, while the branch
                // was being read.
                if this.ai_draft != (AiDraft::Drafting { progress: None })
                    || this.head_branch != head
                    || this.base_branch != base
                {
                    return;
                }
                let range = match range {
                    Ok(range) => range,
                    Err(error) => {
                        this.ai_draft = AiDraft::Failed(msg!(
                            "create_pr.ai.range_failed",
                            error = error.to_string()
                        ));
                        cx.notify();
                        return;
                    }
                };
                let started = this.ai.update(cx, |ai, cx| {
                    ai.generate(
                        AiRequest {
                            task: AiTask::PullRequest(PullRequestTask { base, head, range }),
                            repo_path,
                            use_tools: false,
                            bypass_cooldown: true,
                        },
                        cx,
                    )
                });
                if started.is_none() {
                    this.ai_draft = AiDraft::Idle;
                }
                this.ai_generation = started;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn cancel_ai_draft(&mut self, cx: &mut Context<Self>) {
        self.ai.update(cx, |ai, cx| ai.cancel(cx));
        self.ai_draft = AiDraft::Idle;
        cx.notify();
    }

    fn on_ai_event(&mut self, event: &AiEvent, cx: &mut Context<Self>) {
        let id = match event {
            AiEvent::GenerationStarted(id)
            | AiEvent::ToolCallStarted(id, _)
            | AiEvent::GenerationCompleted(id, _)
            | AiEvent::GenerationFailed(id, _)
            | AiEvent::GenerationCancelled(id) => id,
            AiEvent::RateLimited { .. } => return,
        };
        if self.ai_generation.as_ref() != Some(id) {
            return;
        }
        match event {
            AiEvent::ToolCallStarted(_, progress) => {
                self.ai_draft = AiDraft::Drafting {
                    progress: Some(progress.clone()),
                };
            }
            AiEvent::GenerationCompleted(_, result) => {
                self.ai_generation = None;
                self.ai_draft = AiDraft::Idle;
                if let AiOutput::PullRequest { title, body } = &result.output {
                    let (title, body) = (title.clone(), body.clone());
                    // Undoable, so Ctrl+Z gets back whatever was typed.
                    self.title_input
                        .update(cx, |input, cx| input.set_text_undoable(title, cx));
                    self.body_input
                        .update(cx, |input, cx| input.set_text_undoable(body, cx));
                    if self.error == Some(PrError::TitleMissing) {
                        self.error = None;
                    }
                }
            }
            AiEvent::GenerationFailed(_, failure) => {
                self.ai_generation = None;
                self.ai_draft = AiDraft::Failed(failure.message.clone());
            }
            AiEvent::GenerationCancelled(_) => {
                self.ai_generation = None;
                self.ai_draft = AiDraft::Idle;
            }
            AiEvent::GenerationStarted(_) | AiEvent::RateLimited { .. } => {}
        }
        cx.notify();
    }

    /// The "Draft with AI" row: the button, or progress and a way to stop,
    /// or what went wrong.
    fn render_ai_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let status: Option<gpui::AnyElement> = match &self.ai_draft {
            AiDraft::Idle => None,
            AiDraft::Drafting { progress } => Some(
                Spinner::new()
                    .size(SpinnerSize::Small)
                    .label(match progress {
                        Some(progress) => progress.translated(),
                        None => t!("create_pr.ai.drafting"),
                    })
                    .into_any_element(),
            ),
            AiDraft::Failed(message) => Some(
                Label::new(message.translated())
                    .size(LabelSize::XSmall)
                    .color(Color::Error)
                    .into_any_element(),
            ),
        };
        let drafting = matches!(self.ai_draft, AiDraft::Drafting { .. });

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .w_full()
            .min_w_0()
            .child(
                Button::new("create-pr-ai-draft", t!("create_pr.ai.draft"))
                    .icon(IconName::Sparkle)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Outlined)
                    .color(Color::Accent)
                    .disabled(drafting)
                    .tooltip(t!("create_pr.ai.draft.tooltip"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.draft_with_ai(cx);
                    })),
            )
            .when_some(status, |el, status| {
                el.child(div().flex_1().min_w_0().overflow_hidden().child(status))
            })
            .when(drafting, |el| {
                el.child(
                    IconButton::new("create-pr-ai-cancel", IconName::X)
                        .size(ButtonSize::Compact)
                        .color(Color::Muted)
                        .tooltip(t!("commit.ai.stop.tooltip"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.cancel_ai_draft(cx);
                        })),
                )
            })
            .into_any_element()
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.is_loading {
            return;
        }
        let title = self.title_input.read(cx).text().trim().to_string();
        if title.is_empty() {
            self.error = Some(PrError::TitleMissing);
            cx.notify();
            return;
        }

        let token = match &self.github_token {
            Some(t) if !t.is_empty() => t.clone(),
            _ => {
                self.error = Some(PrError::NoToken);
                cx.notify();
                return;
            }
        };

        if self.github_owner.is_empty() || self.github_repo.is_empty() {
            self.error = Some(PrError::NoRemote);
            cx.notify();
            return;
        }

        self.is_loading = true;
        self.error = None;
        cx.notify();

        let owner = self.github_owner.clone();
        let repo = self.github_repo.clone();
        let head = self.head_branch.clone();
        let base = self.base_branch.clone();
        let body = self.body_input.read(cx).text().trim().to_string();
        let draft = self.draft;
        let http = cx.http_client();
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result = create_github_pr(CreatePrRequest {
                http: &http,
                token: &token,
                owner: &owner,
                repo: &repo,
                title: &title,
                body: if body.is_empty() { None } else { Some(&body) },
                head: &head,
                base: &base,
                draft,
            })
            .await;

            cx.update(|cx| {
                this.update(cx, |dialog, cx| {
                    dialog.is_loading = false;
                    match result {
                        Ok(pr) => {
                            dialog.visible = false;
                            cx.emit(CreatePrDialogEvent::PrCreated {
                                number: pr.0,
                                url: pr.1,
                            });
                        }
                        Err(e) => {
                            dialog.error = Some(PrError::Api(e));
                        }
                    }
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();
    }

    /// Runs a keyboard command scoped to `CreatePrDialog`.
    ///
    /// Plain Enter is propagated so it inserts a newline in the multi-line body;
    /// submitting is `shift-enter`.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.cancel(cx),
            CommandId::SubmitPullRequest => self.submit(cx),
            _ => cx.propagate(),
        }
    }

    fn set_draft(&mut self, draft: bool, cx: &mut Context<Self>) {
        self.draft = draft;
        cx.notify();
    }
}

impl Render for CreatePrDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("create-pr-dialog").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            self.title_input.update(cx, |e, cx| e.focus(window, cx));
        }

        let tab_order = vec![
            self.title_input.focus_handle(cx),
            self.body_input.focus_handle(cx),
        ];
        let can_submit = !self.is_loading && !self.title_input.read(cx).text().trim().is_empty();
        let ai_row = self.render_ai_row(cx);

        let draft = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                Checkbox::new(
                    "pr-draft-checkbox",
                    if self.draft {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    },
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.set_draft(!this.draft, cx);
                })),
            )
            .child(Label::new(t!("create_pr.draft_toggle")).size(LabelSize::Small));

        // Progress and failure share one line under the form: the request runs
        // with the dialog open, and a failure keeps everything the user typed.
        let status = if self.is_loading {
            div()
                .min_h(px(18.))
                .child(
                    Spinner::new()
                        .size(SpinnerSize::Small)
                        .label(t!("create_pr.creating")),
                )
                .into_any_element()
        } else {
            // Plain Enter is a new line in the description, so how to submit is
            // not obvious; the line says so until there is an error to show.
            field_note(
                Some(t!("create_pr.hint")),
                self.error.as_ref().map(PrError::message),
            )
            .into_any_element()
        };

        Dialog::new("create-pr-dialog", t!("create_pr.title"))
            .icon(IconName::GitPullRequest)
            .width(DIALOG_WIDTH_WIDE)
            .tab_order(tab_order)
            .child(context_line(
                t!("create_pr.branches"),
                IconName::GitBranch,
                t!(
                    "create_pr.head_into_base",
                    head = self.head_branch.clone(),
                    base = self.base_branch.clone()
                ),
            ))
            .child(ai_row)
            .child(field(t!("create_pr.pr_title"), self.title_input.clone()))
            .child(field(
                t!("common.description"),
                div().min_h(px(96.)).child(self.body_input.clone()),
            ))
            .child(draft)
            .child(status)
            .button(
                Button::new("create-pr-cancel", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.cancel(cx);
                    })),
            )
            .button(
                Button::new("create-pr-submit", t!("create_pr.submit"))
                    .icon(IconName::GitPullRequest)
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Primary)
                    .disabled(!can_submit)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.submit(cx);
                    })),
            )
            .render(
                &self.focus_handle,
                "CreatePrDialog",
                &["Menu", "CreatePrDialog"],
                Self::dispatch_command,
                Self::cancel,
                cx,
            )
    }
}

/// Inputs for creating a GitHub pull request, grouped so `create_github_pr`
/// stays under the argument-count lint without an allow attribute.
struct CreatePrRequest<'a> {
    http: &'a Arc<dyn HttpClient>,
    token: &'a str,
    owner: &'a str,
    repo: &'a str,
    title: &'a str,
    body: Option<&'a str>,
    head: &'a str,
    base: &'a str,
    draft: bool,
}

/// Create a GitHub pull request via the API.
/// Returns (pr_number, pr_url) on success.
async fn create_github_pr(req: CreatePrRequest<'_>) -> Result<(u64, String), String> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/pulls",
        req.owner, req.repo
    );

    let mut request_body = serde_json::json!({
        "title": req.title,
        "head": req.head,
        "base": req.base,
        "draft": req.draft,
    });
    if let Some(b) = req.body {
        request_body["body"] = serde_json::json!(b);
    }

    let request = http_client::http::Request::builder()
        .uri(&url)
        .method(http_client::http::Method::POST)
        .header("Authorization", format!("Bearer {}", req.token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "rgitui")
        .header("Content-Type", "application/json")
        .body(AsyncBody::from(
            serde_json::to_vec(&request_body).map_err(|e| e.to_string())?,
        ))
        .map_err(|e| e.to_string())?;

    let response = req.http.send(request).await.map_err(|e| e.to_string())?;

    let status = response.status();
    let mut body = String::new();
    let mut reader = response.into_body();
    reader
        .read_to_string(&mut body)
        .await
        .map_err(|e| e.to_string())?;

    if !status.is_success() {
        let detail = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(String::from));
        return Err(detail.unwrap_or_else(|| {
            let snippet: String = body.chars().take(200).collect();
            format!("GitHub API error {}: {}", status, snippet)
        }));
    }

    let json: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let number = json
        .get("number")
        .and_then(|v| v.as_u64())
        .ok_or("Response missing PR number")?;
    let url_str = json
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    Ok((number, url_str))
}

#[cfg(test)]
mod template_tests {
    use super::{pick_pr_template, read_pr_template};
    use rgitui_test_support::TempRepo;

    fn files(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| path.to_string()).collect()
    }

    #[test]
    fn the_github_folder_comes_first_then_the_root_then_docs() {
        let all = files(&[
            "docs/pull_request_template.md",
            "PULL_REQUEST_TEMPLATE.md",
            ".github/pull_request_template.md",
        ]);
        assert_eq!(
            pick_pr_template(&all),
            Some(".github/pull_request_template.md")
        );
        assert_eq!(
            pick_pr_template(&all[..2]),
            Some("PULL_REQUEST_TEMPLATE.md")
        );
        assert_eq!(
            pick_pr_template(&all[..1]),
            Some("docs/pull_request_template.md")
        );
    }

    #[test]
    fn names_match_in_any_case() {
        assert_eq!(
            pick_pr_template(&files(&["Docs/Pull_Request_Template.MD"])),
            Some("Docs/Pull_Request_Template.MD")
        );
    }

    #[test]
    fn a_template_folder_counts_only_when_it_holds_one_file() {
        assert_eq!(
            pick_pr_template(&files(&[".github/PULL_REQUEST_TEMPLATE/feature.md"])),
            Some(".github/PULL_REQUEST_TEMPLATE/feature.md")
        );
        assert_eq!(
            pick_pr_template(&files(&[
                ".github/PULL_REQUEST_TEMPLATE/feature.md",
                ".github/PULL_REQUEST_TEMPLATE/bugfix.md",
            ])),
            None
        );
        assert_eq!(
            pick_pr_template(&files(&["README.md", ".github/CODEOWNERS"])),
            None
        );
    }

    #[test]
    fn the_template_is_read_from_the_worktree() {
        let repo = TempRepo::init();
        assert_eq!(read_pr_template(repo.path()), None);
        repo.write_file(
            ".github/PULL_REQUEST_TEMPLATE/only.md",
            "## Summary\n\n- [ ] Tests\n\n",
        );
        assert_eq!(
            read_pr_template(repo.path()).as_deref(),
            Some("## Summary\n\n- [ ] Tests")
        );
        repo.write_file("docs/pull_request_template.md", "From docs\n");
        assert_eq!(read_pr_template(repo.path()).as_deref(), Some("From docs"));
        repo.write_file(".github/pull_request_template.md", "   \n");
        assert_eq!(
            read_pr_template(repo.path()),
            None,
            "a blank template starts nothing"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::ai_draft_blocker;

    #[test]
    fn drafting_says_what_is_missing_before_spending_anything() {
        assert_eq!(
            ai_draft_blocker(false, true, true).map(|m| m.english()),
            Some(rgitui_i18n::msg!("create_pr.ai.disabled").english())
        );
        assert_eq!(
            ai_draft_blocker(true, false, true).map(|m| m.english()),
            Some(rgitui_i18n::msg!("create_pr.ai.no_key").english())
        );
        assert!(ai_draft_blocker(true, true, false).is_some());
        assert_eq!(ai_draft_blocker(true, true, true), None);
    }

    #[test]
    fn create_pr_request_body_with_title_only() {
        // When body is None, only title/head/base/draft should be in JSON
        let request_body = serde_json::json!({ "title": "Test PR", "head": "feat-branch", "base": "main", "draft": false });
        assert_eq!(request_body["title"], "Test PR");
        assert_eq!(request_body["head"], "feat-branch");
        assert_eq!(request_body["base"], "main");
        assert_eq!(request_body["draft"], false);
        assert!(request_body.get("body").is_none());
    }

    #[test]
    fn create_pr_request_body_with_body() {
        let mut request_body = serde_json::json!({ "title": "Test PR", "head": "feat-branch", "base": "main", "draft": false });
        request_body["body"] = serde_json::json!("This is a description");
        assert_eq!(request_body["body"], "This is a description");
    }

    #[test]
    fn create_pr_request_body_draft_flag() {
        // Draft=true should serialize correctly
        let request_body =
            serde_json::json!({ "title": "WIP PR", "head": "wip", "base": "main", "draft": true });
        assert_eq!(request_body["draft"], true);
    }

    #[test]
    fn create_pr_response_parses_number_and_url() {
        let json: serde_json::Value = serde_json::from_str(
            r#"
            {"number": 42, "html_url": "https://github.com/owner/repo/pull/42"}
        "#,
        )
        .unwrap();
        let number = json.get("number").and_then(|v| v.as_u64()).unwrap();
        let url = json.get("html_url").and_then(|v| v.as_str()).unwrap();
        assert_eq!(number, 42);
        assert_eq!(url, "https://github.com/owner/repo/pull/42");
    }

    #[test]
    fn create_pr_error_response_parsing() {
        let body = r#"{"message": "Validation Failed", "errors": [{"resource": "PullRequest", "field": "head", "code": "invalid"}]}"#;
        let json: serde_json::Value = serde_json::from_str(body).unwrap();
        let detail = json.get("message").and_then(|m| m.as_str()).unwrap();
        assert_eq!(detail, "Validation Failed");
    }

    #[test]
    fn create_pr_error_response_missing_number_graceful() {
        // Response without "number" field — as_u64() returns None
        let json: serde_json::Value =
            serde_json::from_str(r#"{"html_url": "https://github.com/owner/repo/pull/999"}"#)
                .unwrap();
        let number = json.get("number").and_then(|v| v.as_u64());
        assert_eq!(number, None);
    }

    #[test]
    fn create_pr_error_response_missing_html_url() {
        // Response without "html_url" — should fall back to empty string
        let json: serde_json::Value = serde_json::from_str(r#"{"number": 7}"#).unwrap();
        let url = json.get("html_url").and_then(|v| v.as_str()).unwrap_or("");
        assert_eq!(url, "");
    }

    #[test]
    fn create_pr_dialog_event_pr_created_debug() {
        let event = super::CreatePrDialogEvent::PrCreated {
            number: 42,
            url: "https://github.com/owner/repo/pull/42".to_string(),
        };
        let debug = format!("{:?}", event);
        assert!(debug.contains("42"));
        assert!(debug.contains("PrCreated"));
    }

    #[test]
    fn create_pr_dialog_event_dismissed_debug() {
        let event = super::CreatePrDialogEvent::Dismissed;
        assert_eq!(format!("{:?}", event), "Dismissed");
    }

    #[test]
    fn create_pr_dialog_event_clone_pr_created() {
        let event = super::CreatePrDialogEvent::PrCreated {
            number: 99,
            url: "https://github.com/test/repo/pull/99".to_string(),
        };
        let cloned = event.clone();
        if let super::CreatePrDialogEvent::PrCreated { number, url } = cloned {
            assert_eq!(number, 99);
            assert_eq!(url, "https://github.com/test/repo/pull/99");
        } else {
            panic!("Clone should produce PrCreated variant");
        }
    }

    #[test]
    fn create_pr_dialog_event_clone_dismissed() {
        let event = super::CreatePrDialogEvent::Dismissed;
        let cloned = event.clone();
        assert_eq!(format!("{:?}", cloned), "Dismissed");
    }

    #[test]
    fn create_pr_dialog_event_pr_created_vs_dismissed() {
        let pr = super::CreatePrDialogEvent::PrCreated {
            number: 1,
            url: String::new(),
        };
        let dismissed = super::CreatePrDialogEvent::Dismissed;
        assert_ne!(format!("{:?}", pr), format!("{:?}", dismissed));
    }
}
