//! Account and credential decisions shared by the Accounts page and the
//! operation-failure banner, kept free of GPUI so they can be tested.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use gpui::SharedString;
use rgitui_git::{
    AuthFailure, AuthFailureReason, AuthTransport, CheckoutTarget, GitOperationUpdate,
    OperationFailure,
};
use rgitui_i18n::t;
use rgitui_settings::{TokenKind, VerifiedAccount};

use crate::github_api::AccountCheck;

/// The host whose credentials an operation was refused for.
pub(crate) fn failure_host(update: &GitOperationUpdate) -> Option<String> {
    match &update.failure {
        Some(OperationFailure::Auth(AuthFailure { host, .. })) => host.clone(),
        _ => None,
    }
}

/// What the failure banner offers for a failure it understands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BannerAction {
    /// Sign in to (or re-authorise an account on) `host`, then retry.
    SignIn { host: Option<String> },
    /// Open the SSH part of the Accounts page.
    SshKeys,
    /// Set `user.name` and `user.email`.
    SetUpIdentity,
    /// Stash the changes that stopped the checkout of this, then check it out.
    StashAndSwitch(CheckoutTarget),
    /// Look at the worktree that has the branch open.
    OpenWorktree(PathBuf),
}

impl BannerAction {
    pub(crate) fn label(&self) -> SharedString {
        match self {
            BannerAction::SignIn { host: Some(host) } => {
                t!("workspace.auth.sign_in_to", host = host)
            }
            BannerAction::SignIn { host: None } => t!("workspace.auth.sign_in"),
            BannerAction::SshKeys => t!("workspace.auth.ssh_keys"),
            BannerAction::SetUpIdentity => t!("workspace.auth.set_up_identity"),
            BannerAction::StashAndSwitch(_) => t!("workspace.checkout.stash_and_switch"),
            BannerAction::OpenWorktree(_) => t!("workspace.checkout.open_worktree"),
        }
    }
}

pub(crate) fn banner_action(failure: &OperationFailure) -> Option<BannerAction> {
    match failure {
        // No sign-in helps while the address itself is the obstacle.
        OperationFailure::Auth(auth) if auth.reason == AuthFailureReason::InsecureTransport => None,
        OperationFailure::Auth(auth) => Some(match (auth.transport, auth.reason) {
            (AuthTransport::Ssh, _)
            | (_, AuthFailureReason::PublicKeyDenied | AuthFailureReason::HostKeyUnknown) => {
                BannerAction::SshKeys
            }
            _ => BannerAction::SignIn {
                host: auth.host.clone(),
            },
        }),
        OperationFailure::IdentityMissing => Some(BannerAction::SetUpIdentity),
        // Offered as pulls by `workspace::operations::recoveries`.
        OperationFailure::PushRejected | OperationFailure::PullDiverged => None,
        OperationFailure::HookRejected { .. } | OperationFailure::StoppedOnConflict => None,
        OperationFailure::LocalChangesInTheWay { checkout, .. } => {
            checkout.clone().map(BannerAction::StashAndSwitch)
        }
        OperationFailure::BranchInOtherWorktree { path, .. } => {
            Some(BannerAction::OpenWorktree(path.clone()))
        }
    }
}

/// A sentence saying what went wrong with the credentials.
pub(crate) fn auth_failure_message(failure: &AuthFailure) -> SharedString {
    let host = failure
        .host
        .clone()
        .unwrap_or_else(|| t!("workspace.auth.the_remote").to_string());
    match failure.reason {
        AuthFailureReason::NoCredentials => t!("workspace.auth.no_credentials", host = host),
        AuthFailureReason::InsecureTransport => t!("workspace.auth.insecure", host = host),
        AuthFailureReason::Rejected => t!("workspace.auth.rejected", host = host),
        AuthFailureReason::MissingWorkflowScope => {
            t!("workspace.auth.missing_workflow_scope", host = host)
        }
        AuthFailureReason::SsoRequired => t!("workspace.auth.sso_required", host = host),
        AuthFailureReason::PublicKeyDenied => t!("workspace.auth.public_key_denied", host = host),
        AuthFailureReason::HostKeyUnknown => t!("workspace.auth.host_key_unknown", host = host),
    }
}

/// Whether a verified GitHub token lacks the `workflow` scope, so pushes that
/// touch `.github/workflows` will be refused. Tokens that report no scopes
/// (fine-grained ones) are scoped per repository and are not judged here.
pub(crate) fn lacks_workflow_scope(account: &VerifiedAccount) -> bool {
    account
        .scopes
        .as_ref()
        .is_some_and(|scopes| !scopes.iter().any(|scope| scope == "workflow"))
}

/// Where an account stands, for its card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AccountStatus {
    /// No token is saved.
    NotConnected,
    /// The browser sign-in for this account is waiting for the user.
    SigningIn,
    Verifying,
    Connected {
        login: String,
    },
    /// Connected, but without a scope rgitui needs.
    MissingScope {
        login: String,
    },
    Rejected,
    SsoRequired,
    /// The forge could not be reached; `last_verified` is when it last
    /// confirmed the token.
    Offline {
        last_verified: Option<DateTime<Utc>>,
    },
    /// The forge answered with something other than yes or no.
    CheckFailed(String),
    /// A token is saved but its forge has not confirmed it: the host
    /// cannot be asked, or has not been yet.
    Unchecked,
}

pub(crate) fn account_status(
    has_token: bool,
    signing_in: bool,
    verifying: bool,
    last_check: Option<&AccountCheck>,
    verified: Option<&VerifiedAccount>,
) -> AccountStatus {
    if signing_in {
        return AccountStatus::SigningIn;
    }
    if !has_token {
        return AccountStatus::NotConnected;
    }
    if verifying {
        return AccountStatus::Verifying;
    }
    match last_check {
        Some(AccountCheck::Rejected) => return AccountStatus::Rejected,
        Some(AccountCheck::SsoRequired) => return AccountStatus::SsoRequired,
        Some(AccountCheck::Offline(_)) => {
            return AccountStatus::Offline {
                last_verified: verified.map(|account| account.verified_at),
            }
        }
        Some(AccountCheck::Failed(message)) => return AccountStatus::CheckFailed(message.clone()),
        Some(AccountCheck::Verified(_)) | None => {}
    }
    match verified {
        Some(account) if lacks_workflow_scope(account) => AccountStatus::MissingScope {
            login: account.login.clone(),
        },
        Some(account) => AccountStatus::Connected {
            login: account.login.clone(),
        },
        None => AccountStatus::Unchecked,
    }
}

/// "expires in 12 days", "expires today", "expired" for a token's expiry.
pub(crate) fn expiry_label(expires_at: DateTime<Utc>, now: DateTime<Utc>) -> SharedString {
    let remaining = expires_at.signed_duration_since(now);
    if remaining.num_seconds() <= 0 {
        t!("settings.accounts.expired")
    } else if remaining.num_days() == 0 {
        t!("settings.accounts.expires_today")
    } else {
        rgitui_i18n::tp!("settings.accounts.expires_in_days", remaining.num_days())
    }
}

/// Whether an expiry is close enough to warn about.
pub(crate) fn expiry_is_near(expires_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    expires_at.signed_duration_since(now).num_days() < 7
}

pub(crate) fn token_kind_label(kind: TokenKind) -> SharedString {
    match kind {
        TokenKind::OAuth => t!("settings.accounts.token.oauth"),
        TokenKind::ClassicPat => t!("settings.accounts.token.classic"),
        TokenKind::FineGrainedPat => t!("settings.accounts.token.fine_grained"),
        TokenKind::Other => t!("settings.accounts.token.unknown"),
    }
}

/// The index of an account that a new sign-in to `host` should fill rather
/// than adding another: one of `kind` on that host with no token saved.
pub(crate) fn reusable_account(
    accounts: &[(String, String, bool)],
    kind: &str,
    host: &str,
) -> Option<usize> {
    accounts
        .iter()
        .position(|(account_kind, account_host, has_token)| {
            account_kind == kind
                && account_host.trim().eq_ignore_ascii_case(host.trim())
                && !has_token
        })
}

/// An id for a new account of `kind` that no existing account has.
pub(crate) fn next_account_id<'a>(
    existing: impl IntoIterator<Item = &'a str>,
    kind: &str,
) -> String {
    let prefix = format!("{kind}-");
    let next = existing
        .into_iter()
        .filter_map(|id| id.strip_prefix(&prefix)?.parse::<usize>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    format!("{kind}-{next}")
}

/// The host a forge kind starts with.
pub(crate) fn default_host(kind: &str) -> &'static str {
    match kind {
        "github" => "github.com",
        "gitlab" => "gitlab.com",
        _ => "",
    }
}

/// The user a forge expects in front of a token when none is given.
pub(crate) fn default_username(kind: &str) -> &'static str {
    match kind {
        "github" => "x-access-token",
        "gitlab" => "oauth2",
        _ => "git",
    }
}

/// Where to create a token by hand for an account of `kind` on `host`.
pub(crate) fn token_creation_url(kind: &str, host: &str) -> Option<String> {
    let host = host.trim();
    match kind {
        "github" if !host.is_empty() => Some(format!(
            "https://{host}/settings/tokens/new?scopes=repo,workflow,read:org&description=rgitui"
        )),
        "gitlab" if !host.is_empty() => Some(format!(
            "https://{host}/-/user_settings/personal_access_tokens?name=rgitui&scopes=read_repository,write_repository,read_api"
        )),
        _ => None,
    }
}

/// `mm:ss` left on a device code.
pub(crate) fn countdown(remaining: std::time::Duration) -> String {
    let seconds = remaining.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn verified(scopes: Option<&[&str]>) -> VerifiedAccount {
        VerifiedAccount {
            login: "octocat".into(),
            user_id: None,
            name: None,
            avatar_url: None,
            token_kind: TokenKind::OAuth,
            scopes: scopes.map(|scopes| scopes.iter().map(|s| s.to_string()).collect()),
            expires_at: None,
            verified_at: Utc::now(),
        }
    }

    fn auth(transport: AuthTransport, reason: AuthFailureReason) -> OperationFailure {
        OperationFailure::Auth(AuthFailure {
            host: Some("github.com".into()),
            transport,
            reason,
        })
    }

    #[test]
    fn https_refusals_offer_sign_in_and_ssh_ones_the_keys() {
        assert_eq!(
            banner_action(&auth(AuthTransport::Https, AuthFailureReason::Rejected)),
            Some(BannerAction::SignIn {
                host: Some("github.com".into())
            })
        );
        assert_eq!(
            banner_action(&auth(
                AuthTransport::Https,
                AuthFailureReason::MissingWorkflowScope
            )),
            Some(BannerAction::SignIn {
                host: Some("github.com".into())
            })
        );
        assert_eq!(
            banner_action(&auth(
                AuthTransport::Ssh,
                AuthFailureReason::PublicKeyDenied
            )),
            Some(BannerAction::SshKeys)
        );
        assert_eq!(
            banner_action(&auth(
                AuthTransport::Https,
                AuthFailureReason::InsecureTransport
            )),
            None
        );
        assert_eq!(
            banner_action(&OperationFailure::IdentityMissing),
            Some(BannerAction::SetUpIdentity)
        );
        assert_eq!(
            banner_action(&OperationFailure::HookRejected {
                hook: "pre-commit".into()
            }),
            None
        );
    }

    #[test]
    fn a_blocked_checkout_offers_the_way_past_it() {
        let target = CheckoutTarget::Branch("topic".into());
        let in_the_way = |checkout| OperationFailure::LocalChangesInTheWay {
            files: vec!["a.txt".into()],
            untracked: false,
            checkout,
        };
        assert_eq!(
            banner_action(&in_the_way(Some(target.clone()))),
            Some(BannerAction::StashAndSwitch(target))
        );
        assert_eq!(banner_action(&in_the_way(None)), None);
        assert_eq!(
            banner_action(&OperationFailure::BranchInOtherWorktree {
                branch: "topic".into(),
                path: "/work/topic".into(),
            }),
            Some(BannerAction::OpenWorktree("/work/topic".into()))
        );
    }

    #[test]
    fn connected_means_verified() {
        let account = verified(Some(&["repo", "workflow"]));
        assert_eq!(
            account_status(true, false, false, None, Some(&account)),
            AccountStatus::Connected {
                login: "octocat".into()
            }
        );
        // A token that has never been checked is not shown as connected.
        assert_eq!(
            account_status(true, false, false, None, None),
            AccountStatus::Unchecked
        );
        assert_eq!(
            account_status(true, false, true, None, None),
            AccountStatus::Verifying
        );
        assert_eq!(
            account_status(false, false, false, None, Some(&account)),
            AccountStatus::NotConnected
        );
    }

    #[test]
    fn a_missing_workflow_scope_is_called_out() {
        let account = verified(Some(&["repo"]));
        assert_eq!(
            account_status(true, false, false, None, Some(&account)),
            AccountStatus::MissingScope {
                login: "octocat".into()
            }
        );
        // Fine-grained tokens report no scopes and are not judged.
        assert!(!lacks_workflow_scope(&verified(None)));
    }

    #[test]
    fn the_last_check_outranks_the_stored_verification() {
        let account = verified(Some(&["repo", "workflow"]));
        assert_eq!(
            account_status(
                true,
                false,
                false,
                Some(&AccountCheck::Rejected),
                Some(&account)
            ),
            AccountStatus::Rejected
        );
        assert_eq!(
            account_status(
                true,
                false,
                false,
                Some(&AccountCheck::Offline("timeout".into())),
                Some(&account)
            ),
            AccountStatus::Offline {
                last_verified: Some(account.verified_at)
            }
        );
        assert_eq!(
            account_status(true, true, false, None, None),
            AccountStatus::SigningIn
        );
    }

    #[test]
    fn a_sign_in_fills_a_tokenless_account_on_the_same_host() {
        let accounts = vec![
            ("github".to_string(), "github.com".to_string(), true),
            ("gitlab".to_string(), "github.com".to_string(), false),
            ("github".to_string(), "GitHub.com".to_string(), false),
        ];
        assert_eq!(reusable_account(&accounts, "github", "github.com"), Some(2));
        assert_eq!(
            reusable_account(&accounts[..2], "github", "github.com"),
            None
        );
    }

    #[test]
    fn new_account_ids_never_collide() {
        assert_eq!(
            next_account_id(["github-1", "github-3", "gitlab-9"], "github"),
            "github-4"
        );
        assert_eq!(next_account_id(std::iter::empty(), "custom"), "custom-1");
    }

    #[test]
    fn the_countdown_reads_minutes_and_seconds() {
        assert_eq!(countdown(std::time::Duration::from_secs(899)), "14:59");
        assert_eq!(countdown(std::time::Duration::from_secs(5)), "0:05");
    }

    #[test]
    fn expiry_is_near_inside_a_week() {
        let now = Utc::now();
        assert!(expiry_is_near(now + Duration::days(3), now));
        assert!(!expiry_is_near(now + Duration::days(30), now));
        assert!(expiry_is_near(now - Duration::days(1), now));
    }

    #[test]
    fn token_pages_ask_for_the_scopes_rgitui_needs() {
        let url = token_creation_url("github", "github.acme.corp").unwrap();
        assert!(url.starts_with("https://github.acme.corp/settings/tokens/new"));
        assert!(url.contains("workflow"));
        assert_eq!(token_creation_url("custom", "git.example.com"), None);
    }
}
