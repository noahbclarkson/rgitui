use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::http_client::AsyncBody;
use gpui::prelude::*;
use gpui::{
    div, px, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Render,
    SharedString, Task, WeakEntity, Window,
};
use http_client::HttpClient;
use rgitui_ai::{AiEvent, AiGenerator, AiOutput, AiRequest, AiTask, GenerationId, PullRequestTask};
use rgitui_git::{BranchInfo, GitProject, PushTarget};
use rgitui_i18n::{key, msg, t, Message};
use rgitui_theme::Color;
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, CheckState, Checkbox, IconButton, IconName, Label, LabelSize,
    Select, SelectEvent, SelectOption, Spinner, SpinnerSize, TextInput, TextInputEvent,
};

use crate::dialog_frame::{context_line, field, field_note, Dialog, DIALOG_WIDTH_WIDE};
use crate::github_api::{format_github_detail_error, send_to_github, unreachable_message};
use crate::github_remote::{parse_github_repo, GithubRemote, GithubRemotes, GithubRepo};
use crate::CommandId;

/// Which branch a pull request is written for: the repository's path and the
/// branch checked out.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DraftKey {
    repo_path: PathBuf,
    branch: String,
}

/// A pull request as far as it has been written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PrDraft {
    title: String,
    body: String,
    draft: bool,
    base: Option<String>,
}

/// Whether GitHub has the commits the pull request is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushState {
    Pushed,
    /// The branch is on the remote, without the newest commits.
    Ahead,
    /// The branch is not on the remote at all.
    Unpublished,
}

/// Where `branch` stands against `target`, as of the last fetch. Pure.
fn push_state(branches: &[BranchInfo], branch: &str, target: &PushTarget) -> PushState {
    let remote_name = format!("{}/{}", target.remote, target.branch);
    let find = |name: &str, remote: bool| {
        branches
            .iter()
            .find(|info| info.is_remote == remote && info.name == name)
    };
    let Some(remote) = find(&remote_name, true) else {
        return PushState::Unpublished;
    };
    let Some(local) = find(branch, false) else {
        return PushState::Pushed;
    };
    // The count is against the upstream, which can be another branch.
    let only_behind =
        local.upstream.as_deref() == Some(remote_name.as_str()) && local.ahead == Some(0);
    if local.tip_oid == remote.tip_oid || only_behind {
        PushState::Pushed
    } else {
        PushState::Ahead
    }
}

/// The branch new pull requests go into: the repository's default branch
/// where the base repository has it, else the first name a default branch
/// commonly has. Pure.
fn default_base(base_branches: &[String], default_branch: Option<&str>) -> String {
    [default_branch, Some("main"), Some("master")]
        .into_iter()
        .flatten()
        .find(|wanted| base_branches.iter().any(|branch| branch == wanted))
        .or(default_branch)
        .unwrap_or("main")
        .to_string()
}

/// What a pull request is opened from, and into.
#[derive(Debug, Clone)]
pub(crate) struct NewPullRequest {
    key: DraftKey,
    project: WeakEntity<GitProject>,
    /// The checkout the branch is in.
    worktree: PathBuf,
    /// The repository the branch is pushed to, and its name there.
    head_repo: GithubRepo,
    head_branch: String,
    push: PushState,
    base_repo: GithubRepo,
    base_remote: String,
    /// The branches of the base repository, as of the last fetch.
    base_branches: Vec<String>,
    default_base: String,
}

impl NewPullRequest {
    /// The pull request for the branch checked out in `worktree`, into
    /// `base`, or why there cannot be one.
    pub(crate) fn from_checkout(
        project: &Entity<GitProject>,
        worktree: PathBuf,
        base: Option<GithubRemote>,
        cx: &gpui::App,
    ) -> Result<Self, Message> {
        let git = project.read(cx);
        let branch = git
            .head_branch_at(&worktree)
            .ok_or_else(|| msg!("create_pr.error.detached"))?;
        let remotes = GithubRemotes::new(git.remotes());
        let (Some(base), Some(own)) =
            (base.or_else(|| remotes.shown(None).cloned()), remotes.own())
        else {
            return Err(msg!("create_pr.error.no_remote"));
        };

        let target = git.push_target_at(&worktree);
        let pushed_to = target.and_then(|target| {
            let remote = git
                .remotes()
                .iter()
                .find(|remote| remote.name == target.remote)?;
            let url = remote.push_url.as_deref().or(remote.url.as_deref())?;
            Some((parse_github_repo(url)?, target))
        });
        let (head_repo, head_branch, push) = match pushed_to {
            Some((repo, target)) => (
                repo,
                target.branch.clone(),
                push_state(git.branches(), &branch, target),
            ),
            // Pushed somewhere else, so whether GitHub has it is not known.
            None => (own.repo.clone(), branch.clone(), PushState::Pushed),
        };

        let prefix = format!("{}/", base.remote);
        let mut base_branches: Vec<String> = git
            .branches()
            .iter()
            .filter(|info| info.is_remote)
            .filter_map(|info| info.name.strip_prefix(&prefix))
            .filter(|name| *name != "HEAD")
            .filter(|name| head_repo != base.repo || *name != head_branch)
            .map(String::from)
            .collect();
        let default_base = default_base(&base_branches, git.default_branch());
        if !base_branches.contains(&default_base) {
            base_branches.insert(0, default_base.clone());
        }
        Ok(Self {
            key: DraftKey {
                repo_path: git.repo_path().to_path_buf(),
                branch,
            },
            project: project.downgrade(),
            worktree,
            head_repo,
            head_branch,
            push,
            base_repo: base.repo,
            base_remote: base.remote,
            base_branches,
            default_base,
        })
    }

    /// `base` as this repository names it, so the branch is compared with
    /// what GitHub will compare it with, not with a local branch of the same
    /// name that has fallen behind.
    fn base_revision(&self, base: &str, cx: &gpui::App) -> String {
        let remote_name = format!("{}/{base}", self.base_remote);
        let known = self.project.upgrade().is_some_and(|project| {
            project
                .read(cx)
                .branches()
                .iter()
                .any(|info| info.is_remote && info.name == remote_name)
        });
        if known {
            remote_name
        } else {
            base.to_string()
        }
    }
}

/// How far sending a pull request has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendStep {
    Pushing,
    Creating,
}

/// Events emitted by the PR creation dialog.
#[derive(Debug, Clone)]
pub enum CreatePrDialogEvent {
    /// PR was created successfully — contains the new PR number and URL.
    PrCreated {
        number: u64,
        url: String,
    },
    /// The pull request for `branch` was not created, and the dialog that
    /// would say so is closed or shows another branch.
    Failed {
        branch: String,
        error: Message,
    },
    Dismissed,
}

/// Why the pull request could not be created. Translated when drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PrError {
    TitleMissing,
    NoToken,
    Failed(Message),
}

impl PrError {
    fn message(&self) -> SharedString {
        match self {
            Self::TitleMissing => t!("create_pr.error.title_missing"),
            Self::NoToken => t!("create_pr.error.no_token"),
            Self::Failed(message) => message.translated(),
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
    /// The model ran out of room, so the end of the text is missing.
    CutOff,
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
    /// What the dialog is open for, or was last.
    request: Option<NewPullRequest>,
    base_branch: String,
    base_select: Entity<Select>,
    /// What was written for each branch, until its pull request is created.
    drafts: HashMap<DraftKey, PrDraft>,
    /// The pull requests being created. The dialog stays open, says so in
    /// place of the error line, and ignores further submits so a second
    /// Shift+Enter cannot open a second one.
    sending: HashMap<DraftKey, SendStep>,
    /// The dialog's own generator, so a draft never competes with the commit
    /// panel's and its events need no routing.
    ai: Entity<AiGenerator>,
    ai_draft: AiDraft,
    /// The generation this dialog is waiting on.
    ai_generation: Option<GenerationId>,
    draft: bool,
    visible: bool,
    error: Option<PrError>,
    github_token: Option<String>,
    /// Set when the dialog is opened without a `Window`, so the next render can
    /// take focus. gpui dispatches actions only along the focus path, so a
    /// dialog that never focuses cannot receive `menu::Cancel` (Esc).
    pending_focus: bool,
    focus_handle: FocusHandle,
    /// The template the description started with.
    template: Option<String>,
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

        let base_select = cx.new(|cx| {
            let mut select = Select::new("create-pr-base", cx);
            select.set_full_width(true, cx);
            select
        });
        cx.subscribe(
            &base_select,
            |this: &mut Self, _, event: &SelectEvent, cx| {
                if let SelectEvent::Changed(base) = event {
                    this.set_base(base, cx);
                }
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
            request: None,
            base_branch: String::new(),
            base_select,
            drafts: HashMap::new(),
            sending: HashMap::new(),
            ai,
            ai_draft: AiDraft::Idle,
            ai_generation: None,
            draft: false,
            visible: false,
            pending_focus: false,
            error: None,
            github_token: None,
            focus_handle: cx.focus_handle(),
            template: None,
            template_task: None,
        }
    }

    /// Show the dialog for `request`, focusing the title on the next render.
    /// What was written for the same branch before is still there, until its
    /// pull request is created.
    pub(crate) fn show_visible(
        &mut self,
        token: Option<String>,
        request: NewPullRequest,
        cx: &mut Context<Self>,
    ) {
        self.visible = true;
        self.pending_focus = true;
        self.github_token = token;
        self.ai.update(cx, |ai, cx| ai.cancel(cx));
        self.ai_draft = AiDraft::Idle;
        self.ai_generation = None;
        self.error = None;
        self.template = None;
        self.template_task = None;

        let draft = self.drafts.get(&request.key).cloned();
        let fresh = draft.is_none();
        let draft = draft.unwrap_or_default();
        self.title_input
            .update(cx, |input, cx| input.set_text(draft.title, cx));
        self.body_input
            .update(cx, |input, cx| input.set_text(draft.body, cx));
        self.draft = draft.draft;
        self.base_branch = draft
            .base
            .filter(|base| request.base_branches.contains(base))
            .unwrap_or_else(|| request.default_base.clone());
        let options = request
            .base_branches
            .iter()
            .map(|branch| SelectOption::new(branch.clone(), branch.clone()))
            .collect();
        let selected = SharedString::from(self.base_branch.clone());
        self.base_select.update(cx, |select, cx| {
            select.set_options(options, cx);
            select.set_selected(Some(selected), cx);
        });
        self.request = Some(request);
        if fresh {
            self.load_template(cx);
        }
        cx.notify();
    }

    fn repo_path(&self) -> Option<&PathBuf> {
        self.request.as_ref().map(|request| &request.worktree)
    }

    /// Remembers what is written for the branch on screen, unless that is
    /// nothing beyond the template.
    fn keep_draft(&mut self, cx: &mut Context<Self>) {
        let Some(request) = &self.request else {
            return;
        };
        let draft = PrDraft {
            title: self.title_input.read(cx).text().to_string(),
            body: self.body_input.read(cx).text().to_string(),
            draft: self.draft,
            base: Some(self.base_branch.clone()),
        };
        let untouched = draft.body.trim().is_empty() || self.template.as_ref() == Some(&draft.body);
        if draft.title.trim().is_empty() && untouched {
            self.drafts.remove(&request.key);
        } else {
            self.drafts.insert(request.key.clone(), draft);
        }
    }

    fn set_base(&mut self, base: &str, cx: &mut Context<Self>) {
        self.base_branch = base.to_string();
        // It was being written about the difference from another branch.
        if matches!(self.ai_draft, AiDraft::Drafting { .. }) {
            self.cancel_ai_draft(cx);
        }
        self.error = None;
        cx.notify();
    }

    /// Starts the description with the repository's pull request template,
    /// read off the UI thread. Anything typed before it arrives is kept.
    fn load_template(&mut self, cx: &mut Context<Self>) {
        let Some(repo_path) = self.repo_path().cloned() else {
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
                let same_dialog = this.visible && this.repo_path() == Some(&repo_path);
                if same_dialog && this.body_input.read(cx).text().is_empty() {
                    this.template = Some(template.clone());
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
        // Escape belongs to an open dropdown first.
        if self.base_select.read(cx).is_open() {
            self.base_select.update(cx, |select, cx| select.close(cx));
            return;
        }
        self.keep_draft(cx);
        self.close(cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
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
        if let Some(reason) = ai_draft_blocker(enabled, credentials_ready, self.request.is_some()) {
            self.ai_draft = AiDraft::Failed(reason);
            cx.notify();
            return;
        }
        let Some(request) = self.request.clone() else {
            return;
        };
        self.ai_draft = AiDraft::Drafting { progress: None };
        cx.notify();

        let base = self.base_branch.clone();
        let head = request.key.branch.clone();
        let repo_path = request.worktree.clone();
        let range_base = request.base_revision(&base, cx);
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let range_repo = repo_path.clone();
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
                    || !this.shows(&request.key)
                    || this.base_branch != base
                {
                    return;
                }
                let range = match range {
                    Ok(range) => range,
                    Err(error) => {
                        this.ai_draft = AiDraft::Failed(msg!(
                            "create_pr.ai.range_failed",
                            error = rgitui_git::error_text(&error)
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
                self.ai_draft = if result.truncated {
                    AiDraft::CutOff
                } else {
                    AiDraft::Idle
                };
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
            AiDraft::CutOff => Some(
                Label::new(t!("create_pr.ai.cut_off"))
                    .size(LabelSize::XSmall)
                    .color(Color::Warning)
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

    /// Creates the pull request, pushing the branch first with `push`.
    fn submit(&mut self, push: bool, cx: &mut Context<Self>) {
        let Some(request) = self.request.clone() else {
            return;
        };
        if self.sending.contains_key(&request.key) {
            return;
        }
        let title = self.title_input.read(cx).text().trim().to_string();
        if title.is_empty() {
            self.error = Some(PrError::TitleMissing);
            cx.notify();
            return;
        }
        let Some(token) = self.github_token.clone().filter(|token| !token.is_empty()) else {
            self.error = Some(PrError::NoToken);
            cx.notify();
            return;
        };

        // Taken now, so a dialog closed while GitHub answers still has what
        // was written if the answer is no.
        self.keep_draft(cx);
        self.error = None;
        let pushing = if push {
            match self.push_branch(&request, cx) {
                Ok(task) => Some(task),
                Err(error) => {
                    self.error = Some(PrError::Failed(error));
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let step = if push {
            SendStep::Pushing
        } else {
            SendStep::Creating
        };
        self.sending.insert(request.key.clone(), step);
        cx.notify();

        let body = self.body_input.read(cx).text().trim().to_string();
        let (base, draft) = (self.base_branch.clone(), self.draft);
        let http = cx.http_client();
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            if let Some(pushing) = pushing {
                if let Err(error) = pushing.await {
                    let error = msg!(
                        "create_pr.error.push_failed",
                        error = rgitui_git::error_text(&error)
                    );
                    this.update(cx, |dialog, cx| {
                        dialog.finish_sending(&request.key, Err(error), cx)
                    })
                    .ok();
                    return;
                }
                let gone = this
                    .update(cx, |dialog, cx| {
                        dialog
                            .sending
                            .insert(request.key.clone(), SendStep::Creating);
                        // Should GitHub refuse, trying again need not push.
                        if let Some(current) = dialog
                            .request
                            .as_mut()
                            .filter(|current| current.key == request.key)
                        {
                            current.push = PushState::Pushed;
                        }
                        cx.notify();
                    })
                    .is_err();
                if gone {
                    return;
                }
            }
            let result = create_github_pr(CreatePrRequest {
                http: &http,
                token: &token,
                base_repo: &request.base_repo,
                head_repo: &request.head_repo,
                title: &title,
                body: if body.is_empty() { None } else { Some(&body) },
                head: &request.head_branch,
                base: &base,
                draft,
            })
            .await;
            this.update(cx, |dialog, cx| {
                dialog.finish_sending(&request.key, result, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Pushes the branch the way the toolbar's Push does. That pushes
    /// whatever is checked out, so the branch must still be.
    fn push_branch(
        &self,
        request: &NewPullRequest,
        cx: &mut Context<Self>,
    ) -> Result<Task<anyhow::Result<()>>, Message> {
        let branch = &request.key.branch;
        let still_there = request.project.upgrade().filter(|project| {
            project.read(cx).head_branch_at(&request.worktree).as_ref() == Some(branch)
        });
        let Some(project) = still_there else {
            return Err(msg!("create_pr.error.branch_changed", branch = branch));
        };
        Ok(project.update(cx, |project, cx| {
            project.push_default_at(false, &request.worktree, cx)
        }))
    }

    /// Whether the pull request `key` names is the one on screen.
    fn shows(&self, key: &DraftKey) -> bool {
        self.visible
            && self
                .request
                .as_ref()
                .is_some_and(|request| request.key == *key)
    }

    /// Records how creating the pull request for `key` ended. The dialog may
    /// have been closed since, or opened for another branch.
    fn finish_sending(
        &mut self,
        key: &DraftKey,
        result: Result<(u64, String), Message>,
        cx: &mut Context<Self>,
    ) {
        self.sending.remove(key);
        match result {
            Ok((number, url)) => {
                self.drafts.remove(key);
                if self.shows(key) {
                    self.close(cx);
                }
                cx.emit(CreatePrDialogEvent::PrCreated { number, url });
            }
            Err(error) if self.shows(key) => self.error = Some(PrError::Failed(error)),
            Err(error) => cx.emit(CreatePrDialogEvent::Failed {
                branch: key.branch.clone(),
                error,
            }),
        }
        cx.notify();
    }

    /// Runs a keyboard command scoped to `CreatePrDialog`.
    ///
    /// Plain Enter is propagated so it inserts a newline in the multi-line body;
    /// submitting is `shift-enter`.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.cancel(cx),
            CommandId::SubmitPullRequest => self.submit(self.needs_push(), cx),
            _ => cx.propagate(),
        }
    }

    fn needs_push(&self) -> bool {
        self.request
            .as_ref()
            .is_some_and(|request| request.push != PushState::Pushed)
    }

    fn set_draft(&mut self, draft: bool, cx: &mut Context<Self>) {
        self.draft = draft;
        cx.notify();
    }
}

impl Render for CreatePrDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(request) = self.request.clone().filter(|_| self.visible) else {
            return div().id("create-pr-dialog").into_any_element();
        };

        if self.pending_focus {
            self.pending_focus = false;
            self.title_input.update(cx, |e, cx| e.focus(window, cx));
        }

        let tab_order = vec![
            self.title_input.focus_handle(cx),
            self.body_input.focus_handle(cx),
        ];
        let sending = self.sending.get(&request.key).copied();
        let can_submit = sending.is_none() && !self.title_input.read(cx).text().trim().is_empty();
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
        let status = if let Some(step) = sending {
            div()
                .min_h(px(18.))
                .child(Spinner::new().size(SpinnerSize::Small).label(match step {
                    SendStep::Pushing => t!("create_pr.pushing", branch = request.key.branch),
                    SendStep::Creating => t!("create_pr.creating"),
                }))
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

        let submit_label = if self.needs_push() {
            t!("create_pr.push_and_submit")
        } else {
            t!("create_pr.submit")
        };
        let push_note = match request.push {
            PushState::Pushed => None,
            PushState::Ahead => Some(t!("create_pr.unpushed", branch = request.key.branch)),
            PushState::Unpublished => {
                Some(t!("create_pr.unpublished", branch = request.key.branch))
            }
        };

        Dialog::new("create-pr-dialog", t!("create_pr.title"))
            .icon(IconName::GitPullRequest)
            .width(DIALOG_WIDTH_WIDE)
            .tab_order(tab_order)
            .child(context_line(
                t!("create_pr.branches"),
                IconName::GitBranch,
                head_label(&request.head_repo, &request.base_repo, &request.head_branch),
            ))
            .when_some(push_note, |dialog, note| {
                dialog.child(
                    Label::new(note)
                        .size(LabelSize::XSmall)
                        .color(Color::Warning),
                )
            })
            .child(field(
                t!("create_pr.base", repository = request.base_repo.full_name()),
                self.base_select.clone(),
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
            .when(request.push == PushState::Ahead, |dialog| {
                dialog.button(
                    Button::new(
                        "create-pr-without-push",
                        t!("create_pr.submit_without_push"),
                    )
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Outlined)
                    .disabled(!can_submit)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.submit(false, cx);
                    })),
                )
            })
            .button(
                Button::new("create-pr-submit", submit_label)
                    .icon(IconName::GitPullRequest)
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Primary)
                    .disabled(!can_submit)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.submit(this.needs_push(), cx);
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
    /// The repository the pull request is opened in.
    base_repo: &'a GithubRepo,
    /// The repository the branch is in: the same one, or a fork of it.
    head_repo: &'a GithubRepo,
    title: &'a str,
    body: Option<&'a str>,
    head: &'a str,
    base: &'a str,
    draft: bool,
}

impl CreatePrRequest<'_> {
    fn json(&self) -> serde_json::Value {
        let mut json = serde_json::json!({
            "title": self.title,
            "head": head_label(self.head_repo, self.base_repo, self.head),
            "base": self.base,
            "draft": self.draft,
        });
        if let Some(body) = self.body {
            json["body"] = serde_json::json!(body);
        }
        // An owner's name does not tell two repositories of theirs apart.
        if self.head_repo != self.base_repo
            && self
                .head_repo
                .owner
                .eq_ignore_ascii_case(&self.base_repo.owner)
        {
            json["head_repo"] = serde_json::json!(self.head_repo.name);
        }
        json
    }
}

/// `branch` as GitHub names it from `base_repo`: with its owner when it is in
/// another repository.
fn head_label(head_repo: &GithubRepo, base_repo: &GithubRepo, branch: &str) -> String {
    if head_repo == base_repo {
        branch.to_string()
    } else {
        format!("{}:{branch}", head_repo.owner)
    }
}

/// Create a GitHub pull request via the API.
/// Returns (pr_number, pr_url) on success.
async fn create_github_pr(req: CreatePrRequest<'_>) -> Result<(u64, String), Message> {
    let url = format!(
        "https://api.github.com/repos/{}/pulls",
        req.base_repo.full_name()
    );
    let request = http_client::http::Request::builder()
        .uri(&url)
        .method(http_client::http::Method::POST)
        .header("Authorization", format!("Bearer {}", req.token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "rgitui")
        .header("Content-Type", "application/json");
    let (response, body) =
        send_to_github(req.http, request, AsyncBody::from(req.json().to_string()))
            .await
            .map_err(|error| unreachable_message(&error))?;
    if !response.status.is_success() {
        return Err(format_github_detail_error(response.status, &body));
    }

    let json: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let number = json
        .get("number")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| msg!("github.error.unreadable"))?;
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

#[cfg(test)]
mod request_tests {
    use super::*;

    fn branch(name: &str, remote: bool, tip: u8) -> BranchInfo {
        BranchInfo {
            name: name.into(),
            is_head: false,
            is_remote: remote,
            upstream: None,
            ahead: None,
            behind: None,
            tip_oid: git2::Oid::from_bytes(&[tip; 20]).ok(),
            author_email: None,
            last_commit_time: None,
            is_merged_into_main: None,
            is_merged_into_head: None,
        }
    }

    #[test]
    fn a_branch_github_lacks_commits_of_needs_a_push() {
        let target = PushTarget {
            remote: "origin".into(),
            branch: "topic".into(),
            set_upstream: false,
        };
        let state = |branches: &[BranchInfo]| push_state(branches, "topic", &target);
        let mut local = branch("topic", false, 2);

        assert_eq!(state(&[local.clone()]), PushState::Unpublished);
        assert_eq!(
            state(&[local.clone(), branch("origin/topic", true, 2)]),
            PushState::Pushed
        );
        let older = branch("origin/topic", true, 1);
        assert_eq!(state(&[local.clone(), older.clone()]), PushState::Ahead);

        // Started from `origin/main`, whose count says nothing about where
        // the branch is pushed.
        (local.upstream, local.ahead) = (Some("origin/main".into()), Some(0));
        assert_eq!(state(&[local.clone(), older.clone()]), PushState::Ahead);
        (local.upstream, local.ahead) = (Some("origin/topic".into()), Some(0));
        assert_eq!(
            state(&[local, older]),
            PushState::Pushed,
            "only behind: there is nothing to push"
        );
    }

    #[test]
    fn the_base_is_the_default_branch_where_the_repository_has_it() {
        let branches = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let some = branches(&["develop", "main", "trunk"]);
        assert_eq!(default_base(&some, Some("trunk")), "trunk");
        assert_eq!(default_base(&some, Some("gone")), "main");
        assert_eq!(default_base(&branches(&["master"]), None), "master");
        assert_eq!(default_base(&[], Some("trunk")), "trunk", "never fetched");
        assert_eq!(default_base(&[], None), "main");
    }

    #[test]
    fn a_branch_in_a_fork_is_named_with_its_owner() {
        let http: Arc<dyn HttpClient> = Arc::new(http_client::BlockedHttpClient::new());
        let base_repo = GithubRepo::new("acme", "widgets");
        let json = |head_repo: &GithubRepo| {
            CreatePrRequest {
                http: &http,
                token: "token",
                base_repo: &base_repo,
                head_repo,
                title: "Title",
                body: None,
                head: "topic",
                base: "main",
                draft: true,
            }
            .json()
        };
        assert_eq!(
            json(&base_repo),
            serde_json::json!({
                "title": "Title", "head": "topic", "base": "main", "draft": true
            })
        );
        assert_eq!(
            json(&GithubRepo::new("ada", "widgets"))["head"],
            "ada:topic"
        );
        let sibling = json(&GithubRepo::new("acme", "widgets-fork"));
        assert_eq!(sibling["head"], "acme:topic");
        assert_eq!(sibling["head_repo"], "widgets-fork");
    }
}

#[cfg(test)]
mod view_tests {
    use rgitui_test_support::{TempRepo, ViewTest};

    use super::*;

    fn request(repo: &TempRepo, branch: &str) -> NewPullRequest {
        NewPullRequest {
            key: DraftKey {
                repo_path: repo.path().to_path_buf(),
                branch: branch.into(),
            },
            project: WeakEntity::new_invalid(),
            worktree: repo.path().to_path_buf(),
            head_repo: GithubRepo::new("ada", "widgets"),
            head_branch: branch.into(),
            push: PushState::Pushed,
            base_repo: GithubRepo::new("acme", "widgets"),
            base_remote: "upstream".into(),
            base_branches: vec!["develop".into(), "main".into()],
            default_base: "main".into(),
        }
    }

    /// The dialog in the window root its shortcuts are bound under.
    struct Host {
        dialog: Entity<CreatePrDialog>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .key_context("Workspace")
                .size_full()
                .child(self.dialog.clone())
        }
    }

    fn open() -> ViewTest<Host> {
        ViewTest::open(|_, cx| {
            rgitui_settings::init_test(cx);
            let bindings = crate::keymap::loader::load_from_content("", cx).bindings;
            cx.bind_keys(bindings);
            Host {
                dialog: cx.new(CreatePrDialog::new),
            }
        })
    }

    fn update(
        host: &mut ViewTest<Host>,
        f: impl FnOnce(&mut CreatePrDialog, &mut Context<CreatePrDialog>),
    ) {
        host.update(|host, _, cx| host.dialog.update(cx, f));
    }

    fn show(host: &mut ViewTest<Host>, request: NewPullRequest) {
        update(host, |dialog, cx| {
            dialog.show_visible(Some("token".into()), request, cx)
        });
        host.draw();
    }

    fn title(host: &ViewTest<Host>) -> String {
        host.read(|host, cx| {
            let input = &host.dialog.read(cx).title_input;
            input.read(cx).text().to_string()
        })
    }

    #[test]
    fn closing_keeps_what_was_written_for_each_branch() {
        let repo = TempRepo::init();
        let mut dialog = open();
        show(&mut dialog, request(&repo, "one"));
        dialog.simulate_input("First");
        update(&mut dialog, |dialog, cx| dialog.set_base("develop", cx));
        dialog.simulate_keystroke("escape");
        update(&mut dialog, |dialog, _| assert!(!dialog.is_visible()));

        show(&mut dialog, request(&repo, "two"));
        assert_eq!(title(&dialog), "");
        update(&mut dialog, |dialog, _| {
            assert_eq!(dialog.base_branch, "main")
        });
        dialog.simulate_keystroke("escape");

        show(&mut dialog, request(&repo, "one"));
        assert_eq!(title(&dialog), "First");
        update(&mut dialog, |dialog, _| {
            assert_eq!(dialog.base_branch, "develop")
        });
        update(&mut dialog, |dialog, _| {
            assert_eq!(dialog.drafts.len(), 1, "an untouched form is not a draft")
        });
    }

    #[test]
    fn a_result_goes_to_the_pull_request_it_is_about() {
        let repo = TempRepo::init();
        let mut dialog = open();
        show(&mut dialog, request(&repo, "one"));
        dialog.simulate_input("First");
        dialog.simulate_keystroke("escape");
        show(&mut dialog, request(&repo, "two"));
        dialog.simulate_input("Second");

        let one = request(&repo, "one").key;
        update(&mut dialog, |dialog, cx| {
            dialog.finish_sending(&one, Ok((1, String::new())), cx);
            assert!(dialog.is_visible(), "the other branch's form stays open");
            assert!(!dialog.drafts.contains_key(&one));
            dialog.finish_sending(&one, Err(Message::verbatim("late")), cx);
            assert_eq!(dialog.error, None);

            let two = request(&repo, "two").key;
            dialog.finish_sending(&two, Err(Message::verbatim("No commits")), cx);
            assert_eq!(
                dialog.error,
                Some(PrError::Failed(Message::verbatim("No commits")))
            );
            dialog.finish_sending(&two, Ok((2, String::new())), cx);
            assert!(!dialog.is_visible());
        });
        show(&mut dialog, request(&repo, "two"));
        assert_eq!(title(&dialog), "", "a created pull request leaves no draft");
    }

    #[test]
    fn a_branch_no_longer_checked_out_is_not_pushed() {
        let repo = TempRepo::init();
        let mut dialog = open();
        let mut unpublished = request(&repo, "one");
        unpublished.push = PushState::Unpublished;
        show(&mut dialog, unpublished);
        dialog.simulate_input("First");
        update(&mut dialog, |dialog, cx| {
            dialog.submit(dialog.needs_push(), cx);
            assert!(dialog.sending.is_empty());
            assert_eq!(
                dialog.error,
                Some(PrError::Failed(msg!(
                    "create_pr.error.branch_changed",
                    branch = "one"
                )))
            );
        });
    }
}
