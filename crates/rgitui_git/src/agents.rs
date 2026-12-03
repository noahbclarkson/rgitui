//! Recognising commits written by AI coding agents.
//!
//! An agent shows up in a commit in one of three places: as its author (a
//! cloud agent committing under its own account), as its committer, or in a
//! `Co-authored-by` trailer (a local agent committing as the user). Each is
//! matched against a small table of name and email patterns: the user's own
//! patterns from the `agent_patterns` setting first, then [`BUILTIN_AGENTS`].

use rgitui_settings::AgentPattern;

use crate::types::Signature;

/// A built-in pattern: a case-insensitive substring of the name and/or the
/// email, and the label shown for a match. Empty means "any".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinAgent {
    pub label: &'static str,
    pub name: &'static str,
    pub email: &'static str,
}

/// The agents recognised without any configuration, each from an identity
/// the agent is documented or observed to commit with:
///
/// - Claude Code: `Co-Authored-By: Claude … <noreply@anthropic.com>`.
/// - Codex: the `Co-authored-by: Codex <noreply@openai.com>` trailer, or the
///   `codex@openai.com` identity it can be configured to commit as.
/// - Copilot coding agent: authored by
///   `copilot-swe-agent[bot] <198982749+Copilot@users.noreply.github.com>`.
/// - Cursor: `Cursor <cursoragent@cursor.com>`, as author (cloud agents) or
///   co-author.
/// - Devin: the `devin-ai-integration[bot]` account.
/// - Aider: appends ` (aider)` to the author and committer name.
pub const BUILTIN_AGENTS: &[BuiltinAgent] = &[
    BuiltinAgent {
        label: "Claude",
        name: "",
        email: "noreply@anthropic.com",
    },
    BuiltinAgent {
        label: "Codex",
        name: "",
        email: "noreply@openai.com",
    },
    BuiltinAgent {
        label: "Codex",
        name: "",
        email: "codex@openai.com",
    },
    BuiltinAgent {
        label: "Copilot",
        name: "",
        email: "+copilot@users.noreply.github.com",
    },
    BuiltinAgent {
        label: "Copilot",
        name: "copilot-swe-agent",
        email: "",
    },
    BuiltinAgent {
        label: "Cursor",
        name: "",
        email: "cursoragent@cursor.com",
    },
    BuiltinAgent {
        label: "Devin",
        name: "",
        email: "devin-ai-integration",
    },
    BuiltinAgent {
        label: "Aider",
        name: "(aider)",
        email: "",
    },
];

/// Whether `haystack` contains `needle`, ignoring ASCII case, without
/// allocating. An empty needle matches anything.
fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    needle.is_empty()
        || haystack
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Whether a pattern of `name` and `email` substrings matches `signature`. A
/// pattern with neither set matches nothing.
fn pattern_matches(name: &str, email: &str, signature: &Signature) -> bool {
    (!name.is_empty() || !email.is_empty())
        && contains_ignore_case(&signature.name, name)
        && contains_ignore_case(&signature.email, email)
}

/// The label of the first pattern, user patterns before built-in ones, that
/// matches `signature`.
fn identify(signature: &Signature, user: &[AgentPattern]) -> Option<String> {
    user.iter()
        .find(|pattern| pattern_matches(&pattern.name, &pattern.email, signature))
        .map(|pattern| pattern.label.clone())
        .or_else(|| {
            BUILTIN_AGENTS
                .iter()
                .find(|agent| pattern_matches(agent.name, agent.email, signature))
                .map(|agent| agent.label.to_string())
        })
}

/// The AI agent that wrote or co-wrote a commit, by its label, or `None` for a
/// commit with no agent in it. The author is looked at first, then the
/// committer, then the co-authors in trailer order.
pub fn agent_identity(
    author: &Signature,
    committer: &Signature,
    co_authors: &[Signature],
    user_patterns: &[AgentPattern],
) -> Option<String> {
    std::iter::once(author)
        .chain(std::iter::once(committer))
        .chain(co_authors)
        .find_map(|signature| identify(signature, user_patterns))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(name: &str, email: &str) -> Signature {
        Signature {
            name: name.into(),
            email: email.into(),
        }
    }

    fn human() -> Signature {
        sig("Ada Lovelace", "ada@example.com")
    }

    #[test]
    fn a_human_commit_has_no_agent() {
        assert_eq!(agent_identity(&human(), &human(), &[], &[]), None);
    }

    #[test]
    fn a_co_author_trailer_names_the_agent() {
        let co = [sig("Claude Opus 5.5", "noreply@anthropic.com")];
        assert_eq!(
            agent_identity(&human(), &human(), &co, &[]).as_deref(),
            Some("Claude")
        );
        let co = [sig("Codex", "noreply@openai.com")];
        assert_eq!(
            agent_identity(&human(), &human(), &co, &[]).as_deref(),
            Some("Codex")
        );
    }

    #[test]
    fn an_agent_author_is_recognised_ignoring_case() {
        let copilot = sig(
            "copilot-swe-agent[bot]",
            "198982749+Copilot@users.noreply.github.com",
        );
        assert_eq!(
            agent_identity(&copilot, &copilot, &[], &[]).as_deref(),
            Some("Copilot")
        );
        let cursor = sig("Cursor Agent", "CursorAgent@Cursor.com");
        assert_eq!(
            agent_identity(&cursor, &human(), &[], &[]).as_deref(),
            Some("Cursor")
        );
    }

    #[test]
    fn aider_is_recognised_by_its_name_suffix_on_the_committer() {
        let committer = sig("Ada Lovelace (aider)", "ada@example.com");
        assert_eq!(
            agent_identity(&human(), &committer, &[], &[]).as_deref(),
            Some("Aider")
        );
    }

    #[test]
    fn user_patterns_come_first_and_need_every_field_they_set() {
        let user = vec![AgentPattern {
            label: "Robo".into(),
            name: "robot".into(),
            email: "@bots.example".into(),
        }];
        let partial = sig("Robot", "robot@example.com");
        assert_eq!(agent_identity(&partial, &partial, &[], &user), None);
        let full = sig("Robot", "robot@bots.example");
        assert_eq!(
            agent_identity(&full, &full, &[], &user).as_deref(),
            Some("Robo")
        );
        let relabel = vec![AgentPattern {
            label: "Claude Code".into(),
            name: String::new(),
            email: "noreply@anthropic.com".into(),
        }];
        let co = [sig("Claude", "noreply@anthropic.com")];
        assert_eq!(
            agent_identity(&human(), &human(), &co, &relabel).as_deref(),
            Some("Claude Code")
        );
    }

    #[test]
    fn an_empty_pattern_matches_nothing() {
        let user = vec![AgentPattern {
            label: "Everyone".into(),
            name: String::new(),
            email: String::new(),
        }];
        assert_eq!(agent_identity(&human(), &human(), &[], &user), None);
    }
}
