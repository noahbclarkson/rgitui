//! The Accounts page of the settings window: forge accounts, git identity,
//! commit signing, SSH keys and how credentials reach git.
//!
//! Everything shown here that lives outside the settings file — git config,
//! `~/.ssh`, the GPG keyring, a forge's API — is read off the UI thread when
//! the page is shown and kept in [`AccountsState`] until it is shown again.
//! An account counts as connected only once its forge has confirmed the
//! token; what it said is stored on the account (never the token, which stays
//! in the keychain).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{div, px, ClickEvent, Context, Entity, FontWeight, SharedString, Task, Window};
use rgitui_git::{
    GitSigningConfig, GpgSecretKey, Identity, IdentityInfo, SignatureFormat, SshPublicKey,
};
use rgitui_i18n::{key, t};
use rgitui_settings::{GitProviderSettings, SettingsState, SigningMode, VerifiedAccount};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, CheckState, Checkbox, Disclosure, Icon, IconName, IconSize,
    Label, LabelSize, TextInput, TextInputEvent,
};

use super::view::{relative_age, sanitize_pasted_secret, SettingsSection, SettingsView};
use super::{SettingsWindowAction, SettingsWindowActionGlobal};
use crate::accounts::{
    account_status, countdown, default_host, default_username, expiry_is_near, expiry_label,
    lacks_workflow_scope, next_account_id, reusable_account, token_creation_url, token_kind_label,
    AccountStatus,
};
use crate::github_api::{check_github_account, AccountCheck};
use crate::github_device_flow::{self, supports_device_flow, DeviceFlowError, PollResult};
use crate::settings_problems::secret_error_text;

/// An account as the page edits it.
#[derive(Debug, Clone)]
pub(super) struct EditableAccount {
    id: String,
    kind: String,
    display_name: String,
    host: String,
    /// The HTTPS username override; empty uses the forge's default.
    username: String,
    has_token: bool,
    use_for_https: bool,
    verified: Option<VerifiedAccount>,
}

impl EditableAccount {
    fn from_settings(provider: &GitProviderSettings) -> Self {
        Self {
            id: provider.id.clone(),
            kind: provider.kind.clone(),
            display_name: provider.display_name.clone(),
            host: provider.host.clone(),
            username: if provider.username == default_username(&provider.kind) {
                String::new()
            } else {
                provider.username.clone()
            },
            has_token: provider.has_token,
            use_for_https: provider.use_for_https,
            verified: provider.verified.clone(),
        }
    }

    fn to_settings(&self) -> GitProviderSettings {
        GitProviderSettings {
            id: self.id.clone(),
            kind: self.kind.clone(),
            display_name: if self.display_name.trim().is_empty() {
                self.host.trim().to_string()
            } else {
                self.display_name.trim().to_string()
            },
            host: self.host.trim().to_string(),
            username: self.username.trim().to_string(),
            legacy_token: None,
            has_token: self.has_token,
            use_for_https: self.use_for_https,
            verified: self.verified.clone(),
        }
    }

    /// Whether rgitui can ask this account's forge who the token belongs to.
    fn can_verify(&self) -> bool {
        self.kind == "github"
    }
}

/// Where the GitHub browser sign-in is.
#[derive(Debug, Clone)]
enum DeviceFlow {
    Idle,
    Requesting {
        account_id: String,
    },
    Waiting {
        account_id: String,
        user_code: String,
        /// Where GitHub said to enter the code.
        verification_uri: String,
        expires_at: Instant,
    },
    Failed {
        account_id: String,
        error: DeviceFlowError,
    },
}

impl DeviceFlow {
    fn account_id(&self) -> Option<&str> {
        match self {
            DeviceFlow::Idle => None,
            DeviceFlow::Requesting { account_id }
            | DeviceFlow::Waiting { account_id, .. }
            | DeviceFlow::Failed { account_id, .. } => Some(account_id),
        }
    }
}

/// What the page last read from git config, `~/.ssh` and GPG.
#[derive(Debug, Clone, Default)]
struct Environment {
    identity: Option<IdentityInfo>,
    identity_error: Option<String>,
    signing: GitSigningConfig,
    gpg_keys: Option<Result<Vec<GpgSecretKey>, SharedString>>,
    ssh_keys: Vec<SshPublicKey>,
    /// The private key ssh offers first when nothing chooses one.
    ssh_default: Option<PathBuf>,
    /// The key the settings choose for SSH remotes, with `~` expanded.
    ssh_override: Option<PathBuf>,
    credential_helpers: Vec<String>,
}

/// The Accounts page's state, held by [`SettingsView`].
pub(super) struct AccountsState {
    accounts: Vec<EditableAccount>,
    /// The last answer from each account's forge this session.
    checks: BTreeMap<String, AccountCheck>,
    verifying: BTreeSet<String>,
    verify_tasks: BTreeMap<String, Task<()>>,
    /// The account whose Advanced settings are open; the editors below hold
    /// its values.
    advanced_open: Option<String>,
    label_editor: Entity<TextInput>,
    host_editor: Entity<TextInput>,
    username_editor: Entity<TextInput>,
    /// The host a failed operation sent the user here for.
    highlight_host: Option<String>,

    device_flow: DeviceFlow,
    device_task: Option<Task<()>>,
    ticker: Option<Task<()>>,
    /// The account the browser sign-in created, removed again if it is
    /// cancelled or fails.
    created_for_sign_in: Option<String>,

    repository: Option<PathBuf>,
    environment: Environment,
    environment_task: Option<Task<()>>,
    /// Accounts were checked with their forge once since the page opened.
    verified_on_show: bool,

    global_name_editor: Entity<TextInput>,
    global_email_editor: Entity<TextInput>,
    repo_name_editor: Entity<TextInput>,
    repo_email_editor: Entity<TextInput>,
    repo_override: bool,

    signing_mode: SigningMode,
    signing_key_editor: Entity<TextInput>,
    key_picker_open: bool,
    signing_test: Option<Result<SharedString, SharedString>>,
    signing_test_task: Option<Task<()>>,
    skip_commit_hooks: bool,

    how_open: bool,
}

fn editor(cx: &mut Context<SettingsView>, placeholder: &'static str) -> Entity<TextInput> {
    cx.new(|cx| {
        let mut input = TextInput::new(cx);
        input.set_placeholder_message(placeholder);
        input
    })
}

/// Commit a text field on Enter or when focus leaves it.
fn on_commit(
    cx: &mut Context<SettingsView>,
    input: &Entity<TextInput>,
    commit: impl Fn(&mut SettingsView, &mut Context<SettingsView>) + 'static,
) {
    cx.subscribe(input, move |this, _, event: &TextInputEvent, cx| {
        if matches!(event, TextInputEvent::Submit | TextInputEvent::Blurred) {
            commit(this, cx);
        }
    })
    .detach();
}

impl AccountsState {
    pub(super) fn new(cx: &mut Context<SettingsView>) -> Self {
        let settings = cx.global::<SettingsState>().settings().git.clone();

        let label_editor = editor(cx, key!("settings.accounts.label.placeholder"));
        let host_editor = editor(cx, key!("settings.accounts.host.placeholder"));
        let username_editor = editor(cx, key!("settings.accounts.username.placeholder"));
        on_commit(cx, &label_editor, |this, cx| this.commit_advanced(cx));
        on_commit(cx, &host_editor, |this, cx| this.commit_advanced(cx));
        on_commit(cx, &username_editor, |this, cx| this.commit_advanced(cx));

        let global_name_editor = editor(cx, key!("settings.accounts.identity.name.placeholder"));
        let global_email_editor = editor(cx, key!("settings.accounts.identity.email.placeholder"));
        let repo_name_editor = editor(cx, key!("settings.accounts.identity.name.placeholder"));
        let repo_email_editor = editor(cx, key!("settings.accounts.identity.email.placeholder"));
        on_commit(cx, &global_name_editor, |this, cx| {
            this.commit_global_identity(cx)
        });
        on_commit(cx, &global_email_editor, |this, cx| {
            this.commit_global_identity(cx)
        });
        on_commit(cx, &repo_name_editor, |this, cx| {
            this.commit_repo_identity(cx)
        });
        on_commit(cx, &repo_email_editor, |this, cx| {
            this.commit_repo_identity(cx)
        });

        let signing_key_editor = editor(cx, key!("settings.accounts.signing.key.placeholder"));
        if let Some(key) = settings.signing_key.as_deref() {
            signing_key_editor.update(cx, |input, cx| input.set_text(key, cx));
        }
        on_commit(cx, &signing_key_editor, |this, cx| {
            this.accounts.signing_test = None;
            this.save_accounts(cx);
        });

        Self {
            accounts: settings
                .providers
                .iter()
                .map(EditableAccount::from_settings)
                .collect(),
            checks: BTreeMap::new(),
            verifying: BTreeSet::new(),
            verify_tasks: BTreeMap::new(),
            advanced_open: None,
            label_editor,
            host_editor,
            username_editor,
            highlight_host: None,
            device_flow: DeviceFlow::Idle,
            device_task: None,
            ticker: None,
            created_for_sign_in: None,
            repository: None,
            environment: Environment::default(),
            environment_task: None,
            verified_on_show: false,
            global_name_editor,
            global_email_editor,
            repo_name_editor,
            repo_email_editor,
            repo_override: false,
            signing_mode: settings.signing_mode(),
            signing_key_editor,
            key_picker_open: false,
            signing_test: None,
            signing_test_task: None,
            skip_commit_hooks: settings.skip_commit_hooks,
            how_open: false,
        }
    }
}

impl SettingsView {
    /// Show the Accounts page, at the account for `host` when one is given:
    /// a failed operation sends the user here to sign in.
    pub fn show_accounts_section(&mut self, host: Option<String>, cx: &mut Context<Self>) {
        self.active_section = SettingsSection::Auth;
        if let Some(host) = host.as_deref() {
            let exists = self
                .accounts
                .accounts
                .iter()
                .any(|account| account.host.trim().eq_ignore_ascii_case(host));
            if !exists {
                let kind = if host.contains("gitlab") {
                    "gitlab"
                } else if host.contains("github") {
                    "github"
                } else {
                    "custom"
                };
                self.add_account(kind, Some(host.to_string()), cx);
            }
        }
        self.accounts.highlight_host = host;
        self.on_accounts_shown(cx);
        cx.notify();
    }

    /// Tell the page which checkout the workspace has in front, for the
    /// repository's own identity and git config.
    pub fn set_repository(&mut self, repository: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.accounts.repository != repository {
            self.accounts.repository = repository;
            if self.active_section == SettingsSection::Auth {
                self.refresh_environment(cx);
            }
        }
    }

    /// The page came into view: read what it shows from disk and check
    /// accounts with their forge, once per opening.
    pub(super) fn on_accounts_shown(&mut self, cx: &mut Context<Self>) {
        self.refresh_environment(cx);
        if !self.accounts.verified_on_show {
            self.accounts.verified_on_show = true;
            let ids: Vec<String> = self
                .accounts
                .accounts
                .iter()
                .filter(|account| account.has_token && account.can_verify())
                .map(|account| account.id.clone())
                .collect();
            for id in ids {
                self.verify_account(&id, false, cx);
            }
        }
    }

    /// Re-read the accounts from settings, dropping anything unsaved.
    pub(super) fn reload_accounts(&mut self, cx: &mut Context<Self>) {
        let git = cx.global::<SettingsState>().settings().git.clone();
        self.accounts.accounts = git
            .providers
            .iter()
            .map(EditableAccount::from_settings)
            .collect();
        self.accounts.signing_mode = git.signing_mode();
        self.accounts.skip_commit_hooks = git.skip_commit_hooks;
        let key = git.signing_key.unwrap_or_default();
        self.accounts
            .signing_key_editor
            .update(cx, |input, cx| input.set_text(key, cx));
        self.accounts.advanced_open = None;
        if self.active_section == SettingsSection::Auth {
            self.on_accounts_shown(cx);
        }
    }

    /// Read identity, signing config, SSH keys, GPG keys and the credential
    /// helper, off the UI thread.
    fn refresh_environment(&mut self, cx: &mut Context<Self>) {
        let repository = self.accounts.repository.clone();
        let ssh_override = cx
            .global::<SettingsState>()
            .settings()
            .git
            .ssh_key_path
            .clone();
        let task = cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let environment = cx
                .background_executor()
                .spawn(async move { read_environment(repository.as_deref(), ssh_override) })
                .await;
            this.update(cx, |this, cx| this.apply_environment(environment, cx))
                .ok();
        });
        self.accounts.environment_task = Some(task);
    }

    fn apply_environment(&mut self, environment: Environment, cx: &mut Context<Self>) {
        if let Some(identity) = &environment.identity {
            let set =
                |input: &Entity<TextInput>, value: &Option<String>, cx: &mut Context<Self>| {
                    let value = value.clone().unwrap_or_default();
                    input.update(cx, |input, cx| input.set_text(value, cx));
                };
            set(&self.accounts.global_name_editor, &identity.global.name, cx);
            set(
                &self.accounts.global_email_editor,
                &identity.global.email,
                cx,
            );
            let repo = identity.repository.clone().unwrap_or_default();
            self.accounts.repo_override = !repo.is_empty();
            set(&self.accounts.repo_name_editor, &repo.name, cx);
            set(&self.accounts.repo_email_editor, &repo.email, cx);
        }
        self.accounts.environment = environment;
        cx.notify();
    }

    /// Write the accounts, signing and SSH choices to the settings file.
    /// Tokens are written separately, as they change.
    fn save_accounts(&mut self, cx: &mut Context<Self>) {
        let providers: Vec<GitProviderSettings> = self
            .accounts
            .accounts
            .iter()
            .filter(|account| !account.host.trim().is_empty())
            .map(EditableAccount::to_settings)
            .collect();
        let signing_mode = self.accounts.signing_mode;
        let signing_key = Some(
            self.accounts
                .signing_key_editor
                .read(cx)
                .text()
                .trim()
                .to_string(),
        )
        .filter(|key| !key.is_empty());
        let skip_commit_hooks = self.accounts.skip_commit_hooks;
        let (removed, result) = cx.update_global::<SettingsState, _>(|state, _| {
            let removed = state.replace_git_providers(providers);
            let git = &mut state.settings_mut().git;
            git.stored_signing_mode = Some(signing_mode);
            git.signing_key = signing_key;
            git.skip_commit_hooks = skip_commit_hooks;
            (removed, state.save())
        });
        if let Err(error) = removed {
            // The account is gone, but its token is still in the keyring.
            log::error!("Failed to delete the token of a removed account: {error}");
            self.set_feedback(secret_error_text(&error), true, cx);
        }
        match result {
            Ok(()) => {
                SettingsWindowActionGlobal::try_send(cx, SettingsWindowAction::SettingsChanged)
            }
            Err(error) => self.set_feedback(error.to_string(), true, cx),
        }
        cx.notify();
    }

    fn account_index(&self, id: &str) -> Option<usize> {
        self.accounts
            .accounts
            .iter()
            .position(|account| account.id == id)
    }

    /// Add an account of `kind`, on `host` or the forge's own, and open its
    /// Advanced settings so the host can be checked. Returns its id.
    fn add_account(&mut self, kind: &str, host: Option<String>, cx: &mut Context<Self>) -> String {
        let id = next_account_id(
            self.accounts
                .accounts
                .iter()
                .map(|account| account.id.as_str()),
            kind,
        );
        let host = host.unwrap_or_else(|| default_host(kind).to_string());
        self.accounts.accounts.push(EditableAccount {
            id: id.clone(),
            kind: kind.to_string(),
            display_name: host.clone(),
            host,
            username: String::new(),
            has_token: false,
            use_for_https: true,
            verified: None,
        });
        self.save_accounts(cx);
        id
    }

    fn remove_account(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.accounts.device_flow.account_id() == Some(id) {
            self.accounts.device_flow = DeviceFlow::Idle;
            self.accounts.device_task = None;
            self.accounts.ticker = None;
        }
        if self.accounts.created_for_sign_in.as_deref() == Some(id) {
            self.accounts.created_for_sign_in = None;
        }
        if self.accounts.advanced_open.as_deref() == Some(id) {
            self.accounts.advanced_open = None;
        }
        self.accounts.accounts.retain(|account| account.id != id);
        self.accounts.checks.remove(id);
        self.accounts.verifying.remove(id);
        self.accounts.verify_tasks.remove(id);
        // Removing the account from the settings deletes its token from the
        // keychain as well.
        self.save_accounts(cx);
    }

    /// Store `token` for the account and check it with the forge. `announce`
    /// tells the workspace a sign-in finished, so an operation refused for
    /// credentials can be retried. Returns whether the token was stored; when
    /// it was not, the reason is shown.
    fn set_account_token(
        &mut self,
        id: &str,
        token: Option<&str>,
        announce: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let stored = cx
            .update_global::<SettingsState, _>(|state, _| state.set_git_provider_token(id, token));
        let Some(index) = self.account_index(id) else {
            return false;
        };
        match stored {
            Ok(()) => {
                let account = &mut self.accounts.accounts[index];
                account.has_token = token.is_some_and(|token| !token.trim().is_empty());
                account.verified = None;
                self.accounts.checks.remove(id);
                self.save_accounts(cx);
                let account = self.accounts.accounts[index].clone();
                if account.has_token && account.can_verify() {
                    self.verify_account(id, announce, cx);
                } else if account.has_token && announce {
                    SettingsWindowActionGlobal::try_send(
                        cx,
                        SettingsWindowAction::AccountConnected { host: account.host },
                    );
                }
                true
            }
            Err(error) => {
                log::error!("Failed to change an account's token: {error}");
                self.set_feedback(secret_error_text(&error), true, cx);
                false
            }
        }
    }

    fn paste_token(&mut self, id: &str, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|clipboard| clipboard.text())
            .unwrap_or_default();
        match sanitize_pasted_secret(&text) {
            Ok(token) => {
                if self.set_account_token(id, Some(&token), true, cx) {
                    self.set_feedback(t!("settings.accounts.token_saved").to_string(), false, cx);
                }
            }
            Err(reason) => self.set_feedback(reason, true, cx),
        }
    }

    fn sign_out(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.set_account_token(id, None, false, cx) {
            self.set_feedback(t!("settings.accounts.signed_out").to_string(), false, cx);
        }
    }

    /// Ask the forge who the account's token belongs to and what it may do.
    fn verify_account(&mut self, id: &str, announce: bool, cx: &mut Context<Self>) {
        let Some(account) = self
            .account_index(id)
            .map(|index| self.accounts.accounts[index].clone())
        else {
            return;
        };
        if !account.can_verify() {
            return;
        }
        let Some(token) = cx.global::<SettingsState>().provider_token(id) else {
            return;
        };
        let http = cx.http_client();
        let id = id.to_string();
        self.accounts.verifying.insert(id.clone());
        let task_id = id.clone();
        let task = cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let check = check_github_account(&http, &account.host, &token).await;
            this.update(cx, |this, cx| {
                this.accounts.verifying.remove(&task_id);
                this.accounts.verify_tasks.remove(&task_id);
                if let AccountCheck::Verified(verified) = &check {
                    if let Some(index) = this.account_index(&task_id) {
                        let account = &mut this.accounts.accounts[index];
                        if account.display_name.trim().is_empty()
                            || account.display_name == account.host
                        {
                            account.display_name = verified.login.clone();
                        }
                        account.verified = Some(verified.clone());
                        let host = account.host.clone();
                        this.save_accounts(cx);
                        if announce {
                            SettingsWindowActionGlobal::try_send(
                                cx,
                                SettingsWindowAction::AccountConnected { host },
                            );
                        }
                    }
                }
                this.accounts.checks.insert(task_id.clone(), check);
                cx.notify();
            })
            .ok();
        });
        self.accounts.verify_tasks.insert(id, task);
        cx.notify();
    }

    /// Start the GitHub browser sign-in, filling a token-less github.com
    /// account if there is one rather than adding another.
    fn start_sign_in(&mut self, account_id: Option<String>, cx: &mut Context<Self>) {
        let existing: Vec<(String, String, bool)> = self
            .accounts
            .accounts
            .iter()
            .map(|account| {
                (
                    account.kind.clone(),
                    account.host.clone(),
                    account.has_token,
                )
            })
            .collect();
        let account_id = match account_id {
            Some(id) => id,
            None => {
                match reusable_account(&existing, "github", github_device_flow::DEVICE_FLOW_HOST) {
                    Some(index) => self.accounts.accounts[index].id.clone(),
                    None => {
                        let id = self.add_account("github", None, cx);
                        self.accounts.created_for_sign_in = Some(id.clone());
                        id
                    }
                }
            }
        };

        self.accounts.device_flow = DeviceFlow::Requesting {
            account_id: account_id.clone(),
        };
        let http = cx.http_client();
        // Held on the state so the polling is dropped, and so stops, when the
        // window closes or the sign-in is cancelled.
        let task = cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let response = match github_device_flow::request_device_code(http.clone()).await {
                Ok(response) => response,
                Err(error) => {
                    this.update(cx, |this, cx| this.finish_sign_in_with_error(error, cx))
                        .ok();
                    return;
                }
            };
            let expires_at = Instant::now() + Duration::from_secs(response.expires_in);
            let mut interval = Duration::from_secs(response.interval.max(5));
            let code = response.user_code.clone();
            let shown = this.update(cx, |this, cx| {
                this.accounts.device_flow = DeviceFlow::Waiting {
                    account_id: account_id.clone(),
                    user_code: code.clone(),
                    verification_uri: response.verification_uri.clone(),
                    expires_at,
                };
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(code.clone()));
                this.start_countdown(cx);
                cx.notify();
            });
            if shown.is_err() {
                return;
            }

            loop {
                cx.background_executor().timer(interval).await;
                if Instant::now() > expires_at {
                    this.update(cx, |this, cx| {
                        this.finish_sign_in_with_error(DeviceFlowError::Expired, cx)
                    })
                    .ok();
                    return;
                }
                match github_device_flow::poll_for_token(http.clone(), &response.device_code).await
                {
                    Ok(PollResult::Pending) => {}
                    Ok(PollResult::SlowDown) => interval += Duration::from_secs(5),
                    Ok(PollResult::Token(token)) => {
                        this.update(cx, |this, cx| {
                            this.accounts.device_flow = DeviceFlow::Idle;
                            this.accounts.ticker = None;
                            if this.set_account_token(&account_id, Some(&token), true, cx) {
                                this.accounts.created_for_sign_in = None;
                                this.set_feedback(
                                    t!("settings.accounts.sign_in.done").to_string(),
                                    false,
                                    cx,
                                );
                            } else {
                                this.drop_created_account(cx);
                            }
                        })
                        .ok();
                        return;
                    }
                    Err(error) => {
                        this.update(cx, |this, cx| this.finish_sign_in_with_error(error, cx))
                            .ok();
                        return;
                    }
                }
            }
        });
        self.accounts.device_task = Some(task);
        cx.notify();
    }

    /// Redraw once a second while a device code is showing, so its
    /// countdown ticks.
    fn start_countdown(&mut self, cx: &mut Context<Self>) {
        self.accounts.ticker = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let waiting = this.update(cx, |this, cx| {
                cx.notify();
                matches!(this.accounts.device_flow, DeviceFlow::Waiting { .. })
            });
            if !matches!(waiting, Ok(true)) {
                break;
            }
        }));
    }

    fn finish_sign_in_with_error(&mut self, error: DeviceFlowError, cx: &mut Context<Self>) {
        let account_id = self
            .accounts
            .device_flow
            .account_id()
            .unwrap_or_default()
            .to_string();
        self.accounts.ticker = None;
        self.drop_created_account(cx);
        // The account the sign-in created is gone, and its card with it, so
        // the reason is also shown where it cannot disappear.
        self.set_feedback(device_flow_error_message(&error).to_string(), true, cx);
        self.accounts.device_flow = DeviceFlow::Failed { account_id, error };
        cx.notify();
    }

    fn cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        self.accounts.device_task = None;
        self.accounts.ticker = None;
        self.accounts.device_flow = DeviceFlow::Idle;
        self.drop_created_account(cx);
        self.set_feedback(
            t!("settings.accounts.sign_in.cancelled").to_string(),
            false,
            cx,
        );
    }

    /// Remove the account a sign-in created, so a cancelled or failed
    /// sign-in leaves no empty account behind.
    fn drop_created_account(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.accounts.created_for_sign_in.take() {
            let still_empty = self
                .account_index(&id)
                .is_some_and(|index| !self.accounts.accounts[index].has_token);
            if still_empty {
                self.accounts.accounts.retain(|account| account.id != id);
                self.save_accounts(cx);
            }
        }
    }

    fn toggle_advanced(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.accounts.advanced_open.as_deref() == Some(id) {
            self.commit_advanced(cx);
            self.accounts.advanced_open = None;
            cx.notify();
            return;
        }
        self.commit_advanced(cx);
        let Some(account) = self
            .account_index(id)
            .map(|index| self.accounts.accounts[index].clone())
        else {
            return;
        };
        self.accounts.advanced_open = Some(id.to_string());
        self.accounts
            .label_editor
            .update(cx, |input, cx| input.set_text(account.display_name, cx));
        self.accounts
            .host_editor
            .update(cx, |input, cx| input.set_text(account.host.clone(), cx));
        self.accounts
            .username_editor
            .update(cx, |input, cx| input.set_text(account.username, cx));
        if account.host.trim().is_empty() {
            self.accounts
                .host_editor
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Copy the open Advanced editors back to their account and save.
    pub(super) fn commit_advanced(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self
            .accounts
            .advanced_open
            .clone()
            .and_then(|id| self.account_index(&id))
        else {
            return;
        };
        let label = self
            .accounts
            .label_editor
            .read(cx)
            .text()
            .trim()
            .to_string();
        let host = self.accounts.host_editor.read(cx).text().trim().to_string();
        let username = self
            .accounts
            .username_editor
            .read(cx)
            .text()
            .trim()
            .to_string();
        let account = &mut self.accounts.accounts[index];
        let host_changed = !account.host.eq_ignore_ascii_case(&host);
        if account.display_name == label && !host_changed && account.username == username {
            return;
        }
        account.display_name = label;
        account.username = username;
        if host_changed {
            account.host = host;
            // What the old host said about the token says nothing about
            // the new one.
            account.verified = None;
            let id = account.id.clone();
            self.accounts.checks.remove(&id);
        }
        self.save_accounts(cx);
    }

    /// Use the account for HTTPS remotes on its host, and stop using the
    /// others there, so exactly one account answers for a host.
    fn set_use_for_https(&mut self, id: &str, use_it: bool, cx: &mut Context<Self>) {
        let Some(index) = self.account_index(id) else {
            return;
        };
        let host = self.accounts.accounts[index].host.trim().to_lowercase();
        for (position, account) in self.accounts.accounts.iter_mut().enumerate() {
            if position == index {
                account.use_for_https = use_it;
            } else if use_it && account.host.trim().eq_ignore_ascii_case(&host) {
                account.use_for_https = false;
            }
        }
        self.save_accounts(cx);
    }

    /// Move the token saved without a host into a github.com account.
    fn adopt_unscoped_token(&mut self, cx: &mut Context<Self>) {
        let Some(token) = cx.global::<SettingsState>().unscoped_https_token() else {
            return;
        };
        let existing: Vec<(String, String, bool)> = self
            .accounts
            .accounts
            .iter()
            .map(|account| {
                (
                    account.kind.clone(),
                    account.host.clone(),
                    account.has_token,
                )
            })
            .collect();
        let id = match reusable_account(&existing, "github", "github.com") {
            Some(index) => self.accounts.accounts[index].id.clone(),
            None => self.add_account("github", None, cx),
        };
        // The token without a host is the only copy until the move succeeded.
        if self.set_account_token(&id, Some(&token), true, cx) {
            self.delete_unscoped_token(cx);
        }
    }

    fn delete_unscoped_token(&mut self, cx: &mut Context<Self>) {
        let result = cx.update_global::<SettingsState, _>(|state, _| {
            if let Err(error) = state.set_git_https_token(None) {
                return Err(secret_error_text(&error).to_string());
            }
            state.save().map_err(|error| error.to_string())
        });
        if let Err(error) = result {
            self.set_feedback(error, true, cx);
        }
        cx.notify();
    }

    fn commit_global_identity(&mut self, cx: &mut Context<Self>) {
        let Some(identity) = self.accounts.environment.identity.clone() else {
            return;
        };
        let name = self
            .accounts
            .global_name_editor
            .read(cx)
            .text()
            .trim()
            .to_string();
        let email = self
            .accounts
            .global_email_editor
            .read(cx)
            .text()
            .trim()
            .to_string();
        // Only a real change is written: blurring a field must not rewrite the
        // user's global git config.
        if identity.global.name.clone().unwrap_or_default() == name
            && identity.global.email.clone().unwrap_or_default() == email
        {
            return;
        }
        self.write_identity(
            move || {
                rgitui_git::write_global_identity(rgitui_git::GlobalConfig::User, &name, &email)
            },
            cx,
        );
    }

    fn commit_repo_identity(&mut self, cx: &mut Context<Self>) {
        let (Some(repository), Some(identity)) = (
            self.accounts.repository.clone(),
            self.accounts.environment.identity.clone(),
        ) else {
            return;
        };
        let current = identity.repository.unwrap_or_default();
        let wanted = if self.accounts.repo_override {
            Identity {
                name: Some(
                    self.accounts
                        .repo_name_editor
                        .read(cx)
                        .text()
                        .trim()
                        .to_string(),
                )
                .filter(|name| !name.is_empty()),
                email: Some(
                    self.accounts
                        .repo_email_editor
                        .read(cx)
                        .text()
                        .trim()
                        .to_string(),
                )
                .filter(|email| !email.is_empty()),
            }
        } else {
            Identity::default()
        };
        if wanted == current || (self.accounts.repo_override && wanted.is_empty()) {
            return;
        }
        self.write_identity(
            move || {
                let name = wanted.name.clone().unwrap_or_default();
                let email = wanted.email.clone().unwrap_or_default();
                rgitui_git::write_repository_identity(
                    &repository,
                    (!wanted.is_empty()).then_some((name.as_str(), email.as_str())),
                )
            },
            cx,
        );
    }

    /// Run an identity write off the UI thread, then read everything back.
    fn write_identity(
        &mut self,
        write: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result = cx.background_executor().spawn(async move { write() }).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => this.set_feedback(
                        t!("settings.accounts.identity.saved").to_string(),
                        false,
                        cx,
                    ),
                    Err(error) => this.set_feedback(error.to_string(), true, cx),
                }
                this.refresh_environment(cx);
            })
            .ok();
        })
        .detach();
    }

    fn use_noreply_email(&mut self, email: String, cx: &mut Context<Self>) {
        let target = if self.accounts.repo_override {
            &self.accounts.repo_email_editor
        } else {
            &self.accounts.global_email_editor
        };
        target.update(cx, |input, cx| input.set_text(email, cx));
        if self.accounts.repo_override {
            self.commit_repo_identity(cx);
        } else {
            self.commit_global_identity(cx);
        }
    }

    fn set_signing_mode(&mut self, mode: SigningMode, cx: &mut Context<Self>) {
        self.accounts.signing_mode = mode;
        self.accounts.signing_test = None;
        self.accounts.key_picker_open = false;
        self.save_accounts(cx);
    }

    fn choose_signing_key(&mut self, key: String, cx: &mut Context<Self>) {
        self.accounts
            .signing_key_editor
            .update(cx, |input, cx| input.set_text(key, cx));
        self.accounts.key_picker_open = false;
        self.accounts.signing_test = None;
        self.save_accounts(cx);
    }

    fn test_signing(&mut self, cx: &mut Context<Self>) {
        let repository = self.accounts.repository.clone();
        let mode = self.accounts.signing_mode;
        let key = Some(
            self.accounts
                .signing_key_editor
                .read(cx)
                .text()
                .trim()
                .to_string(),
        )
        .filter(|key| !key.is_empty());
        self.accounts.signing_test = None;
        self.accounts.signing_test_task =
            Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        rgitui_git::test_signing(repository.as_deref(), mode, key.as_deref())
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.accounts.signing_test_task = None;
                    this.accounts.signing_test = Some(match result {
                        Ok(Some(plan)) => Ok(match plan.key {
                            Some(key) => t!(
                                "settings.accounts.signing.test_ok_key",
                                program = plan.program,
                                key = key
                            ),
                            None => t!("settings.accounts.signing.test_ok", program = plan.program),
                        }),
                        Ok(None) => Ok(t!("settings.accounts.signing.test_off")),
                        Err(message) => Err(message.translated()),
                    });
                    cx.notify();
                })
                .ok();
            }));
        cx.notify();
    }

    fn set_ssh_key(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        let result = cx.update_global::<SettingsState, _>(|state, _| {
            state.settings_mut().git.ssh_key_path = path;
            state.save()
        });
        if let Err(error) = result {
            self.set_feedback(error.to_string(), true, cx);
        }
        SettingsWindowActionGlobal::try_send(cx, SettingsWindowAction::SettingsChanged);
        self.refresh_environment(cx);
        cx.notify();
    }

    // ── Rendering ──────────────────────────────────────────────────────

    pub(super) fn render_accounts_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .v_flex()
            .w_full()
            .min_w_0()
            .gap(px(16.))
            .child(self.render_accounts_card(cx))
            .when(
                cx.global::<SettingsState>().settings().git.has_https_token,
                |el| el.child(self.render_unscoped_token_card(cx)),
            )
            .child(self.render_identity_card(cx))
            .child(self.render_signing_card(cx))
            .child(self.render_ssh_card(cx))
            .child(self.render_transport_card(cx))
    }

    fn render_accounts_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut card = Self::setting_card(cx).child(Self::setting_label(
            t!("settings.accounts.accounts.title"),
            t!("settings.accounts.accounts.description"),
        ));

        if self.accounts.accounts.is_empty() {
            card = card.child(
                Label::new(t!("settings.accounts.accounts.empty"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );
        }
        for account in &self.accounts.accounts {
            card = card.child(self.render_account(account, cx));
        }

        card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    Button::new(
                        "accounts-sign-in-github",
                        t!("settings.accounts.add.github"),
                    )
                    .style(ButtonStyle::Filled)
                    .size(ButtonSize::Compact)
                    .icon(IconName::Plus)
                    .disabled(!matches!(
                        self.accounts.device_flow,
                        DeviceFlow::Idle | DeviceFlow::Failed { .. }
                    ))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.start_sign_in(None, cx);
                    })),
                )
                .child(
                    Button::new(
                        "accounts-add-ghe",
                        t!("settings.accounts.add.github_enterprise"),
                    )
                    .style(ButtonStyle::Outlined)
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            let id = this.add_account("github", Some(String::new()), cx);
                            this.toggle_advanced(&id, window, cx);
                        },
                    )),
                )
                .child(
                    Button::new("accounts-add-gitlab", t!("settings.accounts.add.gitlab"))
                        .style(ButtonStyle::Outlined)
                        .size(ButtonSize::Compact)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            let id = this.add_account("gitlab", None, cx);
                            this.toggle_advanced(&id, window, cx);
                        })),
                )
                .child(
                    Button::new("accounts-add-other", t!("settings.accounts.add.custom"))
                        .style(ButtonStyle::Outlined)
                        .size(ButtonSize::Compact)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            let id = this.add_account("custom", None, cx);
                            this.toggle_advanced(&id, window, cx);
                        })),
                ),
        )
    }

    fn render_account(
        &self,
        account: &EditableAccount,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.colors().clone();
        let id = account.id.clone();
        let signing_in = self.accounts.device_flow.account_id() == Some(id.as_str());
        let status = account_status(
            account.has_token,
            signing_in
                && matches!(
                    self.accounts.device_flow,
                    DeviceFlow::Requesting { .. } | DeviceFlow::Waiting { .. }
                ),
            self.accounts.verifying.contains(&id),
            self.accounts.checks.get(&id),
            account.verified.as_ref(),
        );
        let highlighted = self
            .accounts
            .highlight_host
            .as_deref()
            .is_some_and(|host| account.host.trim().eq_ignore_ascii_case(host));
        let browser_sign_in = account.kind == "github" && supports_device_flow(&account.host);
        let advanced_open = self.accounts.advanced_open.as_deref() == Some(id.as_str());
        let now = chrono::Utc::now();

        let title: SharedString = match &account.verified {
            Some(verified) => format!("@{}", verified.login).into(),
            None if account.display_name.trim().is_empty() => account.host.clone().into(),
            None => account.display_name.clone().into(),
        };
        let subtitle = account
            .verified
            .as_ref()
            .and_then(|verified| verified.name.clone());

        let mut facts: Vec<SharedString> = vec![if account.host.trim().is_empty() {
            t!("settings.accounts.no_host")
        } else {
            account.host.clone().into()
        }];
        if let Some(verified) = &account.verified {
            facts.push(token_kind_label(verified.token_kind));
            facts.push(t!(
                "settings.accounts.verified_ago",
                age = relative_age(
                    now.signed_duration_since(verified.verified_at)
                        .to_std()
                        .unwrap_or_default()
                )
            ));
        }

        let (status_color, status_text) = status_line(&status);
        let mut card = div()
            .id(SharedString::from(format!("account-{id}")))
            .v_flex()
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .p(px(12.))
            .rounded_large()
            .bg(colors.element_background)
            .border_1()
            .border_color(if highlighted {
                colors.border_focused
            } else {
                colors.border_variant
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .w_full()
                    .gap(px(10.))
                    .items_start()
                    .child(crate::github_view::avatar(
                        account
                            .verified
                            .as_ref()
                            .and_then(|verified| verified.avatar_url.as_deref()),
                        title.trim_start_matches('@'),
                        gpui::rems(2.),
                        cx,
                    ))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        Label::new(title.clone())
                                            .size(LabelSize::Small)
                                            .weight(FontWeight::SEMIBOLD),
                                    )
                                    .when_some(subtitle, |el, name| {
                                        el.child(
                                            Label::new(name)
                                                .size(LabelSize::XSmall)
                                                .color(Color::Muted),
                                        )
                                    }),
                            )
                            .child(
                                Label::new(SharedString::from(
                                    facts
                                        .iter()
                                        .map(|fact| fact.to_string())
                                        .collect::<Vec<_>>()
                                        .join(" · "),
                                ))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .size(px(8.))
                                            .rounded_full()
                                            .bg(status_color.color(cx)),
                                    )
                                    .child(
                                        Label::new(status_text)
                                            .size(LabelSize::XSmall)
                                            .color(status_color),
                                    ),
                            ),
                    ),
            );

        if let Some(verified) = &account.verified {
            let mut chips = div().flex().flex_row().flex_wrap().gap(px(4.));
            if let Some(scopes) = &verified.scopes {
                for scope in scopes {
                    chips = chips.child(chip(scope.clone().into(), Color::Muted, cx));
                }
            }
            if account.kind == "github" && lacks_workflow_scope(verified) {
                chips = chips.child(chip(
                    t!("settings.accounts.scope.workflow_missing"),
                    Color::Warning,
                    cx,
                ));
            }
            if let Some(expires_at) = verified.expires_at {
                chips = chips.child(chip(
                    expiry_label(expires_at, now),
                    if expiry_is_near(expires_at, now) {
                        Color::Warning
                    } else {
                        Color::Muted
                    },
                    cx,
                ));
            }
            card = card.child(chips);
        }

        if signing_in {
            card = card.child(self.render_device_flow(cx));
        } else if account.kind == "github" && !browser_sign_in && !account.has_token {
            card = card.child(
                Label::new(t!("settings.accounts.enterprise_paste_hint"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        }

        let sign_in_label = if account.has_token {
            t!("settings.accounts.reauthenticate")
        } else {
            t!("settings.accounts.sign_in")
        };
        let mut actions = div().flex().flex_row().flex_wrap().gap(px(6.));
        if browser_sign_in {
            let id = id.clone();
            actions = actions.child(
                Button::new(
                    SharedString::from(format!("account-sign-in-{id}")),
                    sign_in_label,
                )
                .style(if account.has_token {
                    ButtonStyle::Outlined
                } else {
                    ButtonStyle::Filled
                })
                .size(ButtonSize::Compact)
                .icon(IconName::ExternalLink)
                .disabled(signing_in)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.start_sign_in(Some(id.clone()), cx);
                })),
            );
        } else if let Some(url) = token_creation_url(&account.kind, &account.host) {
            actions = actions.child(
                Button::new(
                    SharedString::from(format!("account-create-token-{id}")),
                    t!("settings.accounts.create_token"),
                )
                .style(ButtonStyle::Outlined)
                .size(ButtonSize::Compact)
                .icon(IconName::ExternalLink)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.open_url(&url))),
            );
        }
        {
            let id = id.clone();
            actions = actions.child(
                Button::new(
                    SharedString::from(format!("account-paste-{id}")),
                    t!("settings.accounts.paste_token"),
                )
                .style(ButtonStyle::Outlined)
                .size(ButtonSize::Compact)
                .icon(IconName::Copy)
                .tooltip(t!("settings.accounts.paste_token.tooltip"))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.paste_token(&id, cx);
                })),
            );
        }
        if account.has_token && account.can_verify() {
            let id = id.clone();
            actions = actions.child(
                Button::new(
                    SharedString::from(format!("account-test-{id}")),
                    t!("settings.accounts.test"),
                )
                .style(ButtonStyle::Subtle)
                .size(ButtonSize::Compact)
                .icon(IconName::Refresh)
                .disabled(self.accounts.verifying.contains(&id))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.verify_account(&id, false, cx);
                })),
            );
        }
        if account.has_token {
            let id = id.clone();
            actions = actions.child(
                Button::new(
                    SharedString::from(format!("account-sign-out-{id}")),
                    t!("settings.accounts.sign_out"),
                )
                .style(ButtonStyle::Subtle)
                .size(ButtonSize::Compact)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.sign_out(&id, cx);
                })),
            );
        }
        {
            let id = id.clone();
            actions = actions.child(
                Disclosure::new(
                    SharedString::from(format!("account-advanced-{id}")),
                    t!("settings.accounts.advanced"),
                    advanced_open,
                )
                .on_toggle(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.toggle_advanced(&id, window, cx);
                })),
            );
        }
        card = card.child(actions);

        if advanced_open {
            card = card.child(self.render_advanced(account, cx));
        }
        card
    }

    fn render_advanced(
        &self,
        account: &EditableAccount,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = account.id.clone();
        let remove_id = id.clone();
        let use_for_https = account.use_for_https;
        div()
            .v_flex()
            .w_full()
            .gap(px(8.))
            .pt(px(4.))
            .child(field(
                t!("settings.accounts.label"),
                &self.accounts.label_editor,
            ))
            .child(field(
                t!("settings.accounts.host"),
                &self.accounts.host_editor,
            ))
            .child(field(
                t!("settings.accounts.username"),
                &self.accounts.username_editor,
            ))
            .child(
                Checkbox::new(
                    SharedString::from(format!("account-https-{id}")),
                    if use_for_https {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    },
                )
                .label(t!("settings.accounts.use_for_https"))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_use_for_https(&id, !use_for_https, cx);
                })),
            )
            .child(
                Label::new(t!("settings.accounts.use_for_https.description"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                div().child(
                    Button::new(
                        SharedString::from(format!("account-remove-{remove_id}")),
                        t!("settings.accounts.remove"),
                    )
                    .style(ButtonStyle::Subtle)
                    .size(ButtonSize::Compact)
                    .icon(IconName::Trash)
                    .color(Color::Deleted)
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.remove_account(&remove_id, cx);
                        },
                    )),
                ),
            )
    }

    fn render_device_flow(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let panel = div()
            .v_flex()
            .w_full()
            .gap(px(8.))
            .p(px(12.))
            .rounded_large()
            .bg(colors.surface_background)
            .border_1()
            .border_color(colors.border_focused);
        match &self.accounts.device_flow {
            DeviceFlow::Idle => panel,
            DeviceFlow::Requesting { .. } => panel.child(
                Label::new(t!("settings.accounts.sign_in.requesting"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            ),
            DeviceFlow::Waiting {
                user_code,
                verification_uri,
                expires_at,
                ..
            } => {
                let remaining = expires_at.saturating_duration_since(Instant::now());
                let code = user_code.clone();
                let verification_uri = verification_uri.clone();
                panel
                    .child(
                        Label::new(t!("settings.accounts.sign_in.instructions"))
                            .size(LabelSize::Small),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .px(px(14.))
                                    .py(px(6.))
                                    .rounded_medium()
                                    .bg(colors.element_background)
                                    .border_1()
                                    .border_color(colors.border_variant)
                                    .child(
                                        Label::new(user_code.clone())
                                            .size(LabelSize::Large)
                                            .weight(FontWeight::BOLD),
                                    ),
                            )
                            .child(
                                Label::new(t!("settings.accounts.sign_in.copied"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                Button::new(
                                    "device-flow-open",
                                    t!("settings.accounts.sign_in.open"),
                                )
                                .style(ButtonStyle::Filled)
                                .size(ButtonSize::Compact)
                                .icon(IconName::ExternalLink)
                                .on_click(cx.listener(
                                    move |_, _: &ClickEvent, _, cx| {
                                        cx.open_url(&verification_uri);
                                    },
                                )),
                            )
                            .child(
                                Button::new(
                                    "device-flow-copy",
                                    t!("settings.accounts.sign_in.copy"),
                                )
                                .style(ButtonStyle::Outlined)
                                .size(ButtonSize::Compact)
                                .icon(IconName::Copy)
                                .on_click(cx.listener(
                                    move |_, _: &ClickEvent, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            code.clone(),
                                        ));
                                    },
                                )),
                            )
                            .child(
                                Button::new("device-flow-cancel", t!("common.cancel"))
                                    .style(ButtonStyle::Subtle)
                                    .size(ButtonSize::Compact)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.cancel_sign_in(cx);
                                    })),
                            )
                            .child(
                                Label::new(t!(
                                    "settings.accounts.sign_in.expires",
                                    time = countdown(remaining)
                                ))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                            ),
                    )
            }
            DeviceFlow::Failed { error, account_id } => {
                let account_id = account_id.clone();
                let message = device_flow_error_message(error);
                panel
                    .border_color(cx.status().error)
                    .child(
                        Label::new(message)
                            .size(LabelSize::Small)
                            .color(Color::Error),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.))
                            .child(
                                Button::new("device-flow-retry", t!("common.retry"))
                                    .style(ButtonStyle::Filled)
                                    .size(ButtonSize::Compact)
                                    .icon(IconName::Refresh)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        let id = this
                                            .account_index(&account_id)
                                            .map(|_| account_id.clone());
                                        this.start_sign_in(id, cx);
                                    })),
                            )
                            .child(
                                Button::new("device-flow-dismiss", t!("common.dismiss"))
                                    .style(ButtonStyle::Subtle)
                                    .size(ButtonSize::Compact)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.accounts.device_flow = DeviceFlow::Idle;
                                        cx.notify();
                                    })),
                            ),
                    )
            }
        }
    }

    fn render_unscoped_token_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Self::setting_card(cx)
            .child(Self::setting_label(
                t!("settings.accounts.unscoped.title"),
                t!("settings.accounts.unscoped.description"),
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        Button::new("unscoped-adopt", t!("settings.accounts.unscoped.adopt"))
                            .style(ButtonStyle::Filled)
                            .size(ButtonSize::Compact)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.adopt_unscoped_token(cx);
                            })),
                    )
                    .child(
                        Button::new("unscoped-delete", t!("settings.accounts.unscoped.delete"))
                            .style(ButtonStyle::Subtle)
                            .size(ButtonSize::Compact)
                            .icon(IconName::Trash)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.delete_unscoped_token(cx);
                            })),
                    ),
            )
    }

    fn render_identity_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let environment = &self.accounts.environment;
        let mut card = Self::setting_card(cx).child(Self::setting_label(
            t!("settings.accounts.identity.title"),
            t!("settings.accounts.identity.description"),
        ));
        if let Some(error) = &environment.identity_error {
            return card.child(
                Label::new(SharedString::from(error.clone()))
                    .size(LabelSize::XSmall)
                    .color(Color::Error),
            );
        }
        let Some(identity) = &environment.identity else {
            return card.child(
                Label::new(t!("settings.accounts.loading"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        };
        if identity.global.name.is_none() || identity.global.email.is_none() {
            card = card.child(
                Label::new(t!("settings.accounts.identity.unset"))
                    .size(LabelSize::XSmall)
                    .color(Color::Warning),
            );
        }
        card = card
            .child(field(
                t!("settings.accounts.identity.name"),
                &self.accounts.global_name_editor,
            ))
            .child(field(
                t!("settings.accounts.identity.email"),
                &self.accounts.global_email_editor,
            ));

        let noreply = self.accounts.accounts.iter().find_map(|account| {
            let verified = account.verified.as_ref()?;
            (account.kind == "github" && supports_device_flow(&account.host))
                .then(|| rgitui_git::github_noreply_email(&verified.login, verified.user_id))
        });
        if let Some(email) = noreply {
            card = card.child(
                div().child(
                    Button::new(
                        "identity-noreply",
                        t!(
                            "settings.accounts.identity.use_noreply",
                            email = email.clone()
                        ),
                    )
                    .style(ButtonStyle::Subtle)
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.use_noreply_email(email.clone(), cx);
                        },
                    )),
                ),
            );
        }

        if let Some(repository) = &self.accounts.repository {
            let repo_name = repository
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| repository.display().to_string());
            let overriding = self.accounts.repo_override;
            card = card.child(Self::section_divider(cx)).child(
                Checkbox::new(
                    "identity-repo-override",
                    if overriding {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    },
                )
                .label(t!(
                    "settings.accounts.identity.repo_override",
                    repository = repo_name
                ))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.accounts.repo_override = !overriding;
                    if overriding {
                        this.commit_repo_identity(cx);
                    }
                    cx.notify();
                })),
            );
            card = if overriding {
                card.child(field(
                    t!("settings.accounts.identity.name"),
                    &self.accounts.repo_name_editor,
                ))
                .child(field(
                    t!("settings.accounts.identity.email"),
                    &self.accounts.repo_email_editor,
                ))
            } else {
                card.child(
                    Label::new(t!("settings.accounts.identity.repo_inherits"))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            };
        }
        card
    }

    fn render_signing_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.accounts.signing_mode;
        let git = &self.accounts.environment.signing;
        let options: Vec<(SigningMode, SharedString)> = SigningMode::ALL
            .iter()
            .map(|mode| (*mode, signing_mode_label(*mode)))
            .collect();
        let format_shown = match mode {
            SigningMode::Gpg => Some(SignatureFormat::OpenPgp),
            SigningMode::Ssh => Some(SignatureFormat::Ssh),
            SigningMode::FollowGitConfig if git.sign_commits => {
                rgitui_git::resolve_sign_plan(mode, None, git).map(|plan| plan.format)
            }
            _ => None,
        };

        let mut card = Self::setting_card(cx)
            .child(Self::setting_label(
                t!("settings.accounts.signing.title"),
                t!("settings.accounts.signing.description"),
            ))
            .child(self.pill_group(
                "signing-mode",
                &options,
                mode,
                |this, mode, cx| this.set_signing_mode(mode, cx),
                cx,
            ))
            .child(
                Label::new(git_signing_summary(git))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );

        if format_shown.is_some() {
            card = card
                .child(field(
                    t!("settings.accounts.signing.key"),
                    &self.accounts.signing_key_editor,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(
                            Button::new(
                                "signing-choose-key",
                                t!("settings.accounts.signing.choose_key"),
                            )
                            .style(ButtonStyle::Outlined)
                            .size(ButtonSize::Compact)
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.accounts.key_picker_open = !this.accounts.key_picker_open;
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            Button::new("signing-test", t!("settings.accounts.signing.test"))
                                .style(ButtonStyle::Outlined)
                                .size(ButtonSize::Compact)
                                .disabled(self.accounts.signing_test_task.is_some())
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.test_signing(cx);
                                })),
                        ),
                );
        }
        if self.accounts.key_picker_open {
            card = card.child(self.render_key_picker(format_shown, cx));
        }
        if self.accounts.signing_test_task.is_some() {
            card = card.child(
                Label::new(t!("settings.accounts.signing.testing"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        } else if let Some(result) = &self.accounts.signing_test {
            card = card.child(match result {
                Ok(message) => Label::new(message.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Success),
                Err(message) => Label::new(message.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Error),
            });
        }

        let skip = self.accounts.skip_commit_hooks;
        card.child(Self::section_divider(cx)).child(
            Checkbox::new(
                "skip-commit-hooks",
                if skip {
                    CheckState::Checked
                } else {
                    CheckState::Unchecked
                },
            )
            .label(t!("settings.accounts.hooks.skip_default"))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.accounts.skip_commit_hooks = !skip;
                this.save_accounts(cx);
            })),
        )
    }

    fn render_key_picker(
        &self,
        format: Option<SignatureFormat>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut list = div().v_flex().w_full().gap(px(4.));
        match format {
            Some(SignatureFormat::Ssh) => {
                if self.accounts.environment.ssh_keys.is_empty() {
                    list = list.child(muted(t!("settings.accounts.ssh.none")));
                }
                for (index, key) in self.accounts.environment.ssh_keys.iter().enumerate() {
                    let path = key.path.display().to_string();
                    list = list.child(key_choice(
                        ("ssh-key-choice", index),
                        format!(
                            "{} {}",
                            key.key_type,
                            key.comment.clone().unwrap_or_else(|| path.clone())
                        ),
                        key.fingerprint.clone().unwrap_or_default(),
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.choose_signing_key(path.clone(), cx);
                        }),
                    ));
                }
            }
            _ => match &self.accounts.environment.gpg_keys {
                None => list = list.child(muted(t!("settings.accounts.loading"))),
                Some(Err(error)) => list = list.child(muted(error.clone())),
                Some(Ok(keys)) if keys.is_empty() => {
                    list = list.child(muted(t!("settings.accounts.signing.no_gpg_keys")))
                }
                Some(Ok(keys)) => {
                    for (index, key) in keys.iter().enumerate().filter(|(_, key)| !key.unusable) {
                        let key_id = key.key_id.clone();
                        list = list.child(key_choice(
                            ("gpg-key-choice", index),
                            key.user_id.clone().unwrap_or_else(|| key.key_id.clone()),
                            key.key_id.clone(),
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.choose_signing_key(key_id.clone(), cx);
                            }),
                        ));
                    }
                }
            },
        }
        list
    }

    fn render_ssh_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let environment = &self.accounts.environment;
        let override_path = cx
            .global::<SettingsState>()
            .settings()
            .git
            .ssh_key_path
            .clone();
        let in_use: Option<PathBuf> = environment
            .ssh_override
            .clone()
            .or_else(|| environment.ssh_default.clone());
        let in_use_line = match (&override_path, &environment.ssh_default) {
            (Some(path), _) => t!("settings.accounts.ssh.uses_override", path = path.clone()),
            (None, Some(path)) => t!(
                "settings.accounts.ssh.uses_default",
                path = path.display().to_string()
            ),
            (None, None) => t!("settings.accounts.ssh.uses_agent"),
        };

        let mut card = Self::setting_card(cx)
            .child(Self::setting_label(
                t!("settings.accounts.ssh.title"),
                t!("settings.accounts.ssh.description"),
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Label::new(in_use_line)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .when(override_path.is_some(), |el| {
                        el.child(
                            Button::new("ssh-use-default", t!("settings.accounts.ssh.use_default"))
                                .style(ButtonStyle::Subtle)
                                .size(ButtonSize::Compact)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.set_ssh_key(None, cx);
                                })),
                        )
                    }),
            );
        if environment.ssh_keys.is_empty() {
            card = card.child(muted(t!("settings.accounts.ssh.none")));
        }
        for (index, key) in environment.ssh_keys.iter().enumerate() {
            let private = key.path.with_extension("");
            let used = in_use.as_ref().is_some_and(|path| *path == private);
            let public_key = key.public_key.clone();
            let private_path = private.display().to_string();
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w(px(200.))
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(chip(key.key_type.clone().into(), Color::Muted, cx))
                                    .child(
                                        Label::new(SharedString::from(
                                            key.comment
                                                .clone()
                                                .unwrap_or_else(|| key.path.display().to_string()),
                                        ))
                                        .size(LabelSize::Small),
                                    )
                                    .when(used, |el| {
                                        el.child(chip(
                                            t!("settings.accounts.ssh.in_use"),
                                            Color::Success,
                                            cx,
                                        ))
                                    }),
                            )
                            .child(
                                Label::new(SharedString::from(format!(
                                    "{} · {}",
                                    key.fingerprint.clone().unwrap_or_default(),
                                    key.path.display()
                                )))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .truncate(),
                            ),
                    )
                    .child(
                        Button::new(("ssh-copy", index), t!("settings.accounts.ssh.copy"))
                            .style(ButtonStyle::Outlined)
                            .size(ButtonSize::Compact)
                            .icon(IconName::Copy)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    public_key.clone(),
                                ));
                                this.set_feedback(
                                    t!("settings.accounts.ssh.copied").to_string(),
                                    false,
                                    cx,
                                );
                            })),
                    )
                    .when(key.has_private_key && !used, |el| {
                        el.child(
                            Button::new(("ssh-use", index), t!("settings.accounts.ssh.use"))
                                .style(ButtonStyle::Subtle)
                                .size(ButtonSize::Compact)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_ssh_key(Some(private_path.clone()), cx);
                                })),
                        )
                    }),
            );
        }
        card
    }

    fn render_transport_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let helpers = &self.accounts.environment.credential_helpers;
        let helper_line = if helpers.is_empty() {
            t!("settings.accounts.transport.no_helper")
        } else {
            t!(
                "settings.accounts.transport.helper",
                helper = helpers.join(", ")
            )
        };
        let how_open = self.accounts.how_open;
        Self::setting_card(cx)
            .child(Self::setting_label(
                t!("settings.accounts.transport.title"),
                helper_line,
            ))
            .child(
                Disclosure::new(
                    "accounts-how-it-works",
                    t!("settings.accounts.transport.how"),
                    how_open,
                )
                .on_toggle(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.accounts.how_open = !this.accounts.how_open;
                    cx.notify();
                })),
            )
            .when(how_open, |el| {
                el.child(muted(t!("settings.accounts.transport.how_https")))
                    .child(muted(t!("settings.accounts.transport.how_ssh")))
                    .child(muted(t!("settings.accounts.transport.how_fallback")))
            })
    }
}

/// Read everything the page shows from outside the settings file. Runs on a
/// background thread.
fn read_environment(
    repository: Option<&std::path::Path>,
    ssh_override: Option<String>,
) -> Environment {
    let (identity, identity_error) =
        match rgitui_git::read_identity(rgitui_git::GlobalConfig::User, repository) {
            Ok(identity) => (Some(identity), None),
            Err(error) => (None, Some(error.to_string())),
        };
    let signing = GitSigningConfig::load(repository).unwrap_or_default();
    let gpg_program = rgitui_git::resolve_sign_plan(SigningMode::Gpg, None, &signing)
        .map(|plan| plan.program)
        .unwrap_or_else(|| "gpg".to_string());
    let gpg_keys = Some(
        rgitui_git::list_gpg_secret_keys(&gpg_program).map_err(|message| message.translated()),
    );
    let ssh_dir = rgitui_git::default_ssh_dir();
    Environment {
        identity,
        identity_error,
        signing,
        gpg_keys,
        ssh_keys: ssh_dir
            .as_deref()
            .map(rgitui_git::list_ssh_public_keys)
            .unwrap_or_default(),
        ssh_default: ssh_dir
            .as_deref()
            .and_then(rgitui_git::default_ssh_identity),
        ssh_override: ssh_override.as_deref().map(rgitui_git::expand_home),
        credential_helpers: rgitui_git::credential_helpers(repository).unwrap_or_default(),
    }
}

fn device_flow_error_message(error: &DeviceFlowError) -> SharedString {
    match error {
        DeviceFlowError::Expired => t!("settings.accounts.sign_in.expired"),
        DeviceFlowError::Denied => t!("settings.accounts.sign_in.denied"),
        DeviceFlowError::Github(code) => t!("settings.accounts.sign_in.github_error", error = code),
        DeviceFlowError::Transport(error) => {
            t!("settings.accounts.sign_in.unreachable", error = error)
        }
    }
}

fn signing_mode_label(mode: SigningMode) -> SharedString {
    match mode {
        SigningMode::Off => t!("settings.accounts.signing.mode.off"),
        SigningMode::FollowGitConfig => t!("settings.accounts.signing.mode.git"),
        SigningMode::Gpg => t!("settings.accounts.signing.mode.gpg"),
        SigningMode::Ssh => t!("settings.accounts.signing.mode.ssh"),
    }
}

/// What git's own config says about signing, in a line.
fn git_signing_summary(config: &GitSigningConfig) -> SharedString {
    let format = config
        .format
        .clone()
        .unwrap_or_else(|| "openpgp".to_string());
    let key = config
        .signing_key
        .clone()
        .unwrap_or_else(|| t!("settings.accounts.signing.default_key").to_string());
    if config.sign_commits {
        t!(
            "settings.accounts.signing.git_signs",
            format = format,
            key = key
        )
    } else {
        t!("settings.accounts.signing.git_does_not_sign")
    }
}

fn status_line(status: &AccountStatus) -> (Color, SharedString) {
    match status {
        AccountStatus::NotConnected => (Color::Muted, t!("settings.accounts.status.not_connected")),
        AccountStatus::SigningIn => (Color::Accent, t!("settings.accounts.status.signing_in")),
        AccountStatus::Verifying => (Color::Accent, t!("settings.accounts.status.verifying")),
        AccountStatus::Connected { login } => (
            Color::Success,
            t!("settings.accounts.status.connected", login = login.clone()),
        ),
        AccountStatus::MissingScope { login } => (
            Color::Warning,
            t!(
                "settings.accounts.status.missing_scope",
                login = login.clone()
            ),
        ),
        AccountStatus::Rejected => (Color::Error, t!("settings.accounts.status.rejected")),
        AccountStatus::SsoRequired => (Color::Warning, t!("settings.accounts.status.sso")),
        AccountStatus::Offline { last_verified } => (
            Color::Warning,
            match last_verified {
                Some(at) => t!(
                    "settings.accounts.status.offline_since",
                    age = relative_age(
                        chrono::Utc::now()
                            .signed_duration_since(*at)
                            .to_std()
                            .unwrap_or_default()
                    )
                ),
                None => t!("settings.accounts.status.offline"),
            },
        ),
        AccountStatus::CheckFailed(message) => (
            Color::Error,
            t!(
                "settings.accounts.status.check_failed",
                error = message.clone()
            ),
        ),
        AccountStatus::Unchecked => (Color::Muted, t!("settings.accounts.status.unchecked")),
    }
}

fn chip(text: SharedString, color: Color, cx: &mut Context<SettingsView>) -> impl IntoElement {
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded_small()
        .bg(cx.colors().surface_background)
        .border_1()
        .border_color(cx.colors().border_variant)
        .child(Label::new(text).size(LabelSize::XSmall).color(color))
}

fn muted(text: SharedString) -> impl IntoElement {
    Label::new(text).size(LabelSize::XSmall).color(Color::Muted)
}

/// A labelled text field.
fn field(label: SharedString, input: &Entity<TextInput>) -> impl IntoElement {
    div()
        .v_flex()
        .w_full()
        .gap(px(4.))
        .child(
            Label::new(label)
                .size(LabelSize::XSmall)
                .weight(FontWeight::SEMIBOLD)
                .color(Color::Muted),
        )
        .child(input.clone())
}

fn key_choice(
    id: (&'static str, usize),
    title: String,
    detail: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_row()
        .w_full()
        .gap(px(8.))
        .px(px(8.))
        .py(px(4.))
        .rounded_medium()
        .cursor_pointer()
        .on_click(on_click)
        .child(
            Icon::new(IconName::Lock)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .child(Label::new(SharedString::from(title)).size(LabelSize::XSmall))
        .child(
            Label::new(SharedString::from(detail))
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .truncate(),
        )
}

#[cfg(test)]
mod headless_tests {
    use rgitui_test_support::ViewTest;

    use super::*;

    /// A settings page with one account that has no token yet.
    fn open(init: fn(&mut gpui::App)) -> (ViewTest<SettingsView>, String) {
        let mut view = ViewTest::open(move |_, cx| {
            init(cx);
            SettingsView::new(cx)
        });
        let id = view.update(|view, _, cx| view.add_account("gitlab", None, cx));
        (view, id)
    }

    #[test]
    fn a_token_that_could_not_be_stored_is_never_called_saved() {
        let (mut view, id) = open(rgitui_settings::init_test_without_keyring);
        view.update(|view, _, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("glpat-1".into()));
            view.paste_token(&id, cx);
            assert!(view.feedback_is_error);
            assert_eq!(
                view.feedback_message.as_deref(),
                Some(t!("settings.keyring.none").as_ref())
            );
            let index = view.account_index(&id).expect("the account is still there");
            assert!(!view.accounts.accounts[index].has_token);
        });
    }

    #[test]
    fn storing_and_removing_a_token_says_so() {
        let (mut view, id) = open(rgitui_settings::init_test);
        view.update(|view, _, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("glpat-1".into()));
            view.paste_token(&id, cx);
            assert!(!view.feedback_is_error);
            let index = view.account_index(&id).expect("the account is there");
            assert!(view.accounts.accounts[index].has_token);
            view.sign_out(&id, cx);
            assert!(!view.feedback_is_error);
            assert!(!view.accounts.accounts[index].has_token);
        });
    }
}
