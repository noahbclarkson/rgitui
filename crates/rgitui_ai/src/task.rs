//! What a generation is for: the prompt it sends, the turn that opens the
//! conversation, and how its reply is turned into something the UI can use.

use rgitui_git::{PromptFileDiff, RangePrompt};
use rgitui_i18n::msg;
use rgitui_settings::AiMessageOptions;

use crate::failure::fail;
use crate::prompt::{
    build_commit_prompt, build_pull_request_prompt, CommitPrompt, CommitStyle, PromptContext,
    ALTERNATIVE_SEPARATOR,
};

/// A commit message for the staged change.
#[derive(Debug, Clone)]
pub struct CommitTask {
    pub files: Vec<PromptFileDiff>,
    /// The message of the commit being amended.
    pub existing_message: Option<String>,
    /// Applies to this request only, leaving the saved preference alone.
    pub style_override: Option<CommitStyle>,
    /// Three alternatives to choose from instead of one message.
    pub alternatives: bool,
}

/// A pull request title and description for `head` into `base`.
#[derive(Debug, Clone)]
pub struct PullRequestTask {
    pub base: String,
    pub head: String,
    pub range: RangePrompt,
}

/// One kind of generation.
#[derive(Debug, Clone)]
pub enum AiTask {
    Commit(CommitTask),
    PullRequest(PullRequestTask),
}

/// What a finished generation produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiOutput {
    Message(String),
    Alternatives(Vec<String>),
    PullRequest { title: String, body: String },
}

impl AiTask {
    /// Whether the model may be offered the repository tools. They describe
    /// the staged change, so only a commit message uses them.
    pub(crate) fn allows_tools(&self) -> bool {
        matches!(self, AiTask::Commit(_))
    }

    /// Whether recent commit subjects are worth fetching as style examples.
    pub(crate) fn wants_style_examples(&self) -> bool {
        matches!(self, AiTask::Commit(_))
    }

    /// The system prompt.
    pub(crate) fn prompt(
        &self,
        saved_style: CommitStyle,
        options: &AiMessageOptions,
        context: PromptContext<'_>,
    ) -> String {
        match self {
            AiTask::Commit(task) => build_commit_prompt(
                CommitPrompt {
                    files: &task.files,
                    style: task.style_override.unwrap_or(saved_style),
                    existing_message: task.existing_message.as_deref(),
                    alternatives: task.alternatives,
                },
                options,
                context,
            ),
            AiTask::PullRequest(task) => build_pull_request_prompt(
                &task.base,
                &task.head,
                &task.range.commit_messages,
                &task.range.files,
                options,
                context,
            ),
        }
    }

    /// The user turn that opens the conversation.
    pub(crate) fn opening_turn(&self) -> &'static str {
        match self {
            AiTask::Commit(CommitTask {
                alternatives: true, ..
            }) => "Suggest three commit messages for these changes.",
            AiTask::Commit(_) => "Generate a commit message for these changes.",
            AiTask::PullRequest(_) => "Write the pull request title and description.",
        }
    }

    /// Turn the model's reply into this task's output.
    pub(crate) fn parse(&self, reply: &str) -> anyhow::Result<AiOutput> {
        match self {
            AiTask::Commit(CommitTask {
                alternatives: true, ..
            }) => {
                let options = split_alternatives(reply);
                if options.is_empty() {
                    return Err(fail(msg!("ai.error.empty_reply")));
                }
                Ok(AiOutput::Alternatives(options))
            }
            AiTask::Commit(_) => match clean_commit_message(reply) {
                message if message.is_empty() => Err(fail(msg!("ai.error.empty_reply"))),
                message => Ok(AiOutput::Message(message)),
            },
            AiTask::PullRequest(_) => {
                let (title, body) = parse_pull_request(reply);
                if title.is_empty() {
                    return Err(fail(msg!("ai.error.empty_reply")));
                }
                Ok(AiOutput::PullRequest { title, body })
            }
        }
    }
}

/// Strip what models wrap a commit message in: a leading reasoning block, a
/// preamble line such as "Here is the commit message:", and a code fence
/// around the whole reply. Pure.
pub fn clean_commit_message(reply: &str) -> String {
    let mut text = reply.trim().to_string();
    // Each step can expose another ("Here it is:" then a fence), so repeat
    // until nothing changes.
    for _ in 0..4 {
        let next = strip_code_fence(strip_preamble(strip_thinking(&text)))
            .trim()
            .to_string();
        if next == text {
            break;
        }
        text = next;
    }
    text
}

/// Remove a leading `<think>…</think>` (or `<thinking>`) block. An unclosed
/// one means the reply is all reasoning and no message.
fn strip_thinking(text: &str) -> &str {
    let trimmed = text.trim_start();
    for (open, close) in [("<think>", "</think>"), ("<thinking>", "</thinking>")] {
        let Some(head) = trimmed.get(..open.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(open) {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        return match lower.find(close) {
            Some(end) => &trimmed[end + close.len()..],
            None => "",
        };
    }
    text
}

/// Remove a first line ending in ":" that is followed by a blank line or by
/// a code fence — the "Here is the commit message:" preamble.
fn strip_preamble(text: &str) -> &str {
    let text = text.trim_start();
    let Some((first, rest)) = text.split_once('\n') else {
        return text;
    };
    if !first.trim_end().ends_with(':') {
        return text;
    }
    let next = rest.lines().next().unwrap_or_default().trim();
    if next.is_empty() || next.starts_with("```") {
        rest
    } else {
        text
    }
}

/// Remove a code fence that wraps the whole text.
fn strip_code_fence(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(after_open) = trimmed.strip_prefix("```") else {
        return text;
    };
    let Some(inner) = after_open.strip_suffix("```") else {
        return text;
    };
    // The opening fence's line may name a language: ```text, ```git.
    match inner.split_once('\n') {
        Some((language, body)) if !language.trim().contains(' ') => body,
        _ => inner,
    }
}

/// Split a reply asking for several messages into the cleaned messages.
pub fn split_alternatives(reply: &str) -> Vec<String> {
    let cleaned = clean_commit_message(reply);
    let mut messages = Vec::new();
    let mut current = String::new();
    for line in cleaned.lines() {
        if line.trim() == ALTERNATIVE_SEPARATOR {
            messages.push(std::mem::take(&mut current));
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }
    messages.push(current);
    messages
        .iter()
        .map(|message| clean_commit_message(strip_numbering(message)))
        .filter(|message| !message.is_empty())
        .take(3)
        .collect()
}

/// Remove a leading "1." or "Option 2:" a model adds despite being told not
/// to.
fn strip_numbering(message: &str) -> &str {
    let trimmed = message.trim_start();
    let without_word = trimmed
        .strip_prefix("Option ")
        .or_else(|| trimmed.strip_prefix("option "))
        .unwrap_or(trimmed);
    let digits = without_word
        .chars()
        .take_while(char::is_ascii_digit)
        .count();
    if digits == 0 {
        return trimmed;
    }
    let rest = &without_word[digits..];
    match rest.strip_prefix(['.', ')', ':']) {
        Some(rest) => rest.trim_start_matches(' '),
        None => trimmed,
    }
}

/// Split a pull-request reply into its title and body. Pure.
pub fn parse_pull_request(reply: &str) -> (String, String) {
    let cleaned = clean_commit_message(reply);
    let (title, body) = match cleaned.split_once('\n') {
        Some((title, body)) => (title, body),
        None => (cleaned.as_str(), ""),
    };
    // Markdown a model adds around a title: "# ", "**Title:**".
    let title = title
        .trim()
        .trim_start_matches('#')
        .trim()
        .trim_matches('*');
    let title = title
        .strip_prefix("Title:")
        .or_else(|| title.strip_prefix("title:"))
        .unwrap_or(title)
        .trim()
        .trim_matches('*')
        .trim();
    (title.to_string(), body.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_message_is_left_alone() {
        assert_eq!(
            clean_commit_message("  feat: add x\n\nBecause.\n"),
            "feat: add x\n\nBecause."
        );
    }

    #[test]
    fn a_wrapping_code_fence_is_removed() {
        assert_eq!(clean_commit_message("```\nfix: y\n```"), "fix: y");
        assert_eq!(
            clean_commit_message("```text\nfix: y\n\nbody\n```"),
            "fix: y\n\nbody"
        );
    }

    #[test]
    fn a_leading_reasoning_block_is_removed() {
        assert_eq!(
            clean_commit_message("<think>\nThe diff adds x.\n</think>\n\nfeat: add x"),
            "feat: add x"
        );
        assert_eq!(clean_commit_message("<THINK>a</THINK>fix: z"), "fix: z");
        assert_eq!(clean_commit_message("<think>never finished"), "");
    }

    #[test]
    fn a_preamble_line_before_a_blank_line_is_removed() {
        assert_eq!(
            clean_commit_message("Here is the commit message:\n\nfeat: add x\n\nBody."),
            "feat: add x\n\nBody."
        );
    }

    #[test]
    fn preamble_fence_and_reasoning_together_all_come_off() {
        assert_eq!(
            clean_commit_message(
                "<think>hm</think>\nHere's a commit message:\n```\nrefactor: tidy\n```"
            ),
            "refactor: tidy"
        );
    }

    /// A subject that happens to end in a colon, followed directly by its
    /// body, is a message and not a preamble.
    #[test]
    fn a_colon_without_the_blank_line_is_not_a_preamble() {
        let message = "docs: list the steps:\n- one\n- two";
        assert_eq!(clean_commit_message(message), message);
    }

    #[test]
    fn three_alternatives_split_on_the_separator() {
        let reply = "feat: add x\n\nBody one.\n---\n2. fix: handle y\n---\nOption 3: chore: z\n";
        assert_eq!(
            split_alternatives(reply),
            vec![
                "feat: add x\n\nBody one.".to_string(),
                "fix: handle y".to_string(),
                "chore: z".to_string()
            ]
        );
    }

    #[test]
    fn empty_alternatives_are_dropped_and_at_most_three_kept() {
        let reply = "---\na\n---\n\n---\nb\n---\nc\n---\nd";
        assert_eq!(split_alternatives(reply), vec!["a", "b", "c"]);
    }

    #[test]
    fn a_pull_request_reply_splits_into_title_and_body() {
        assert_eq!(
            parse_pull_request("# Add word diffs\n\nShows changed words.\n\n- one"),
            (
                "Add word diffs".to_string(),
                "Shows changed words.\n\n- one".to_string()
            )
        );
        assert_eq!(
            parse_pull_request("**Title:** Fix x"),
            ("Fix x".to_string(), String::new())
        );
    }
}
