//! Failures as typed values.
//!
//! Every error this crate raises carries a translatable [`Message`] and, when
//! a provider answered with an HTTP error, its status. Callers read both from
//! [`failure_of`] instead of searching the English text for "401" or "429".

use std::fmt;

use rgitui_i18n::Message;

/// What kind of failure it was, for a caller that reacts differently to each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The provider answered with this HTTP status.
    Status(u16),
    /// The provider could not be reached at all.
    Unreachable,
    Other,
}

/// An error with the sentence to show for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiFailure {
    pub kind: FailureKind,
    pub message: Message,
}

impl AiFailure {
    pub fn new(kind: FailureKind, message: Message) -> Self {
        Self { kind, message }
    }

    /// The HTTP status the provider answered with, if it answered.
    pub fn status(&self) -> Option<u16> {
        match self.kind {
            FailureKind::Status(status) => Some(status),
            _ => None,
        }
    }
}

impl fmt::Display for AiFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}

impl std::error::Error for AiFailure {}

/// An [`anyhow::Error`] carrying `message`.
pub(crate) fn fail(message: Message) -> anyhow::Error {
    anyhow::Error::new(AiFailure::new(FailureKind::Other, message))
}

/// An [`anyhow::Error`] for an HTTP error status.
pub(crate) fn fail_status(status: u16, message: Message) -> anyhow::Error {
    anyhow::Error::new(AiFailure::new(FailureKind::Status(status), message))
}

/// The outermost [`AiFailure`] in `error`'s chain, or one wrapping its text
/// when the error came from somewhere else.
pub fn failure_of(error: &anyhow::Error) -> AiFailure {
    // `anyhow`'s own downcast looks through context layers outermost first;
    // the chain catches a failure that became some other error's source.
    error
        .downcast_ref::<AiFailure>()
        .or_else(|| {
            error
                .chain()
                .find_map(|cause| cause.downcast_ref::<AiFailure>())
        })
        .cloned()
        .unwrap_or_else(|| AiFailure::new(FailureKind::Other, Message::verbatim(error.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use rgitui_i18n::msg;

    #[test]
    fn the_status_survives_being_wrapped_in_context() {
        let error = Err::<(), _>(fail_status(
            429,
            msg!("ai.error.rate_limited", provider = "X"),
        ))
        .context("while testing")
        .unwrap_err();
        assert_eq!(failure_of(&error).status(), Some(429));
    }

    #[test]
    fn the_outermost_failure_wins() {
        let inner = fail_status(401, msg!("ai.error.rate_limited", provider = "X"));
        let outer = inner.context(AiFailure::new(
            FailureKind::Unreachable,
            Message::verbatim("outer"),
        ));
        assert_eq!(failure_of(&outer).kind, FailureKind::Unreachable);
    }

    #[test]
    fn a_foreign_error_keeps_its_text() {
        let failure = failure_of(&anyhow::anyhow!("disk full"));
        assert_eq!(failure.kind, FailureKind::Other);
        assert_eq!(failure.message.english(), "disk full");
    }
}
