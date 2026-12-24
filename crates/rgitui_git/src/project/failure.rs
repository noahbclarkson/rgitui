//! Why an operation failed, as data the UI can act on.
//!
//! A failure's text is for reading; what the workspace offers next (sign in,
//! set up an identity) follows from an [`OperationFailure`] carried beside it,
//! never from matching the text.

use rgitui_i18n::Message;
use std::fmt;
use std::path::PathBuf;

use crate::types::CheckoutTarget;

/// How git reached the remote that refused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthTransport {
    Https,
    Ssh,
}

/// What went wrong with the credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthFailureReason {
    /// Git had no credentials to send and was not allowed to ask.
    NoCredentials,
    /// The remote is on plain `http://` and wants credentials. Saved ones are
    /// not offered there.
    InsecureTransport,
    /// The remote refused the credentials it was given.
    Rejected,
    /// The token works but lacks the `workflow` scope a push touching
    /// `.github/workflows` needs.
    MissingWorkflowScope,
    /// The organisation requires the token to be authorised for SAML SSO.
    SsoRequired,
    /// The SSH server accepted none of the offered keys.
    PublicKeyDenied,
    /// SSH does not know the server's host key.
    HostKeyUnknown,
}

/// A network operation refused for its credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthFailure {
    /// The host that refused, when git's output or the remote URL names it.
    pub host: Option<String>,
    pub transport: AuthTransport,
    pub reason: AuthFailureReason,
}

/// A failure the workspace has a way forward for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationFailure {
    Auth(AuthFailure),
    /// `user.name` or `user.email` is not set, so there is no one to commit
    /// as.
    IdentityMissing,
    /// The remote branch has commits the pushed one does not, so git would not
    /// overwrite it. Pulling them first gets past it.
    PushRejected,
    /// Both sides of a pull have new commits and git was not told whether to
    /// merge or rebase, or was told only to fast-forward.
    PullDiverged,
    /// A git hook exited with an error and stopped the operation.
    HookRejected {
        hook: String,
    },
    /// Git would have had to overwrite uncommitted work, and touched nothing.
    LocalChangesInTheWay {
        files: Vec<String>,
        /// Some of `files` are untracked, so a plain stash would leave them.
        untracked: bool,
        /// What was being checked out, when it was a checkout: the same one
        /// goes through once the changes are stashed.
        checkout: Option<CheckoutTarget>,
    },
    /// The branch to check out is checked out in another worktree.
    BranchInOtherWorktree {
        branch: String,
        path: PathBuf,
    },
    /// Nothing went wrong: the merge, rebase, cherry-pick or revert waits for
    /// its conflicts to be resolved, and then goes on.
    StoppedOnConflict,
}

/// An error carrying its [`OperationFailure`]. Its text is `message`.
#[derive(Debug)]
pub(crate) struct FailureError {
    pub cause: OperationFailure,
    pub message: Message,
}

impl fmt::Display for FailureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}

impl std::error::Error for FailureError {}

/// An error whose text is `message` and whose cause is `cause`.
pub(crate) fn failure(cause: OperationFailure, message: Message) -> anyhow::Error {
    anyhow::Error::new(FailureError { cause, message })
}

/// The typed cause somewhere in `error`'s chain, if any.
pub(crate) fn failure_of(error: &anyhow::Error) -> Option<OperationFailure> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<FailureError>())
        .map(|failure| failure.cause.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;

    #[test]
    fn the_cause_survives_added_context() {
        let error = Err::<(), _>(failure(
            OperationFailure::IdentityMissing,
            Message::verbatim("no identity"),
        ))
        .context("Could not commit")
        .unwrap_err();
        assert_eq!(failure_of(&error), Some(OperationFailure::IdentityMissing));
        assert_eq!(failure_of(&anyhow::anyhow!("plain")), None);
    }

    #[test]
    fn the_text_is_the_message() {
        let error = failure(
            OperationFailure::HookRejected {
                hook: "pre-commit".into(),
            },
            Message::verbatim("lint failed"),
        );
        assert_eq!(error.to_string(), "lint failed");
    }
}
